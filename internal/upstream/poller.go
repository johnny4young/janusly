// Package upstream polls vendor status feeds and HTTP probes to pause and resume
// tagged workflows and drain buffered trigger events on recovery. Status-page
// feeds remain fail-open on transport/parse errors; http_probe pauses after
// failure_threshold consecutive transport, DNS, or non-2xx failures.
package upstream

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"runtime/debug"
	"slices"
	"time"

	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/observability"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	feedMaxBytes               = 256 * 1024
	feedTimeoutMs              = 10_000
	upstreamSweepLimit         = 200
	fetchConcurrency           = 20
	backfillSweepWorkflowLimit = 20
)

// Fetcher is the injectable network seam (tests drive parse/pause logic
// without the network). Default: the guarded FetchHTTPTarget GET.
type Fetcher func(ctx context.Context, kind, url string) (statusCode int, body string, err error)

// BackfillFunc starts one bounded page of a workflow's buffered trigger events.
type BackfillFunc func(ctx context.Context, orgID, workflowID, actor string) (engine.BackfillOutcome, error)

// BackfillCursor tracks round-robin progress across Sweep ticks so persistent
// backfill failures on a subset of workflows never starve healthy workflows.
type BackfillCursor struct {
	OrgID      string
	WorkflowID string
}

// DefaultFetcher rides the SSRF chokepoint.
func DefaultFetcher(ctx context.Context, kind, url string) (int, string, error) {
	result, err := executors.FetchHTTPTarget(ctx, url, executors.FetchOptions{
		Method:           "GET",
		TimeoutMs:        feedTimeoutMs,
		MaxResponseBytes: feedMaxBytes,
		DiscardBody:      kind == "http_probe",
	})
	if err != nil {
		return 0, "", err
	}
	return result.StatusCode, result.Body, nil
}

// PollOutcome reports one source poll for the Check-now route and tests.
type PollOutcome struct {
	Parse               ParseResult
	PausedWorkflowIDs   []string
	ResumedWorkflowIDs  []string
	FailedOpen          bool
	ConsecutiveFailures int32
	FailureThreshold    int32
}

// ExpectedComponents decodes the jsonb tag list leniently.
func ExpectedComponents(raw json.RawMessage) []string {
	var components []string
	_ = json.Unmarshal(raw, &components)
	return components
}

func systemActor(orgID string) *auth.Context {
	return &auth.Context{OrgID: orgID, UserID: "system:upstream-health"}
}

// SameTarget reports whether the source still watches the given target, so its
// recorded health stays valid.
func SameTarget(source store.UpstreamHealthSource, kind, url string, components json.RawMessage) bool {
	return source.Kind == kind && source.Url == url &&
		slices.Equal(ExpectedComponents(source.ExpectedComponents), ExpectedComponents(components))
}

// evaluateFetch maps one fetch onto a parse result. countFailure marks an
// http_probe failure that counts toward the source's threshold.
func evaluateFetch(source store.UpstreamHealthSource, statusCode int, body string, err error) (parse ParseResult, countFailure bool) {
	isProbe := source.Kind == "http_probe"
	switch {
	case executors.IsTargetBlocked(err):
		return failOpen("target_blocked"), false
	case err != nil:
		return failOpen("unreachable"), isProbe
	case isProbe && (statusCode < 200 || statusCode >= 300):
		return failOpen("http_status"), true
	}
	var document any
	_ = json.Unmarshal([]byte(body), &document)
	return ParseFeed(source.Kind, ExpectedComponents(source.ExpectedComponents), document, statusCode), false
}

// PollOneSource: fetch → parse → record → pause/resume tagged workflows.
// NEVER returns an error for feed problems — those are returned as PollOutcome.
// The next Sweep drains the events a resumed workflow buffered.
func PollOneSource(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, source store.UpstreamHealthSource, fetch Fetcher) PollOutcome {
	statusCode, body, err := fetch(ctx, source.Kind, source.Url)
	return recordPoll(ctx, pool, writer, source, statusCode, body, err)
}

func recordPoll(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, source store.UpstreamHealthSource, statusCode int, body string, fetchErr error) PollOutcome {
	parse, countFailure := evaluateFetch(source, statusCode, body, fetchErr)
	outcome := PollOutcome{
		Parse: parse, FailedOpen: !parse.OK && !countFailure,
		ConsecutiveFailures: source.ConsecutiveFailures, FailureThreshold: source.FailureThreshold,
	}
	// Shutdown or caller cancellation must never mutate failure state.
	if ctx.Err() != nil {
		return outcome
	}

	tx, err := pool.Begin(ctx)
	if err != nil {
		return outcome
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(tx)
	// The source may have been edited or deleted while the fetch was in flight.
	locked, err := q.LockUpstreamHealthSource(ctx, store.LockUpstreamHealthSourceParams{OrgID: source.OrgID, ID: source.ID})
	if err != nil || !locked.Enabled || locked.Name != source.Name ||
		!SameTarget(locked, source.Kind, source.Url, source.ExpectedComponents) {
		return outcome
	}
	outcome.ConsecutiveFailures, outcome.FailureThreshold = locked.ConsecutiveFailures, locked.FailureThreshold

	errorReason := pgtype.Text{String: parse.Reason, Valid: !parse.OK}
	if countFailure {
		counts, err := q.IncrementUpstreamProbeFailure(ctx, store.IncrementUpstreamProbeFailureParams{
			OrgID: locked.OrgID, ID: locked.ID, LastErrorReason: errorReason,
		})
		if err != nil {
			return outcome
		}
		outcome.ConsecutiveFailures, outcome.FailureThreshold = counts.ConsecutiveFailures, counts.FailureThreshold
		if counts.ConsecutiveFailures < counts.FailureThreshold {
			if err := tx.Commit(ctx); err != nil {
				outcome.ConsecutiveFailures = locked.ConsecutiveFailures
			}
			return outcome
		}
		parse = ParseResult{OK: true, Status: "major_outage", Degraded: true, Components: []ComponentStatus{}}
		outcome.Parse = parse
	}
	if !parse.OK {
		if q.RecordUpstreamPollError(ctx, store.RecordUpstreamPollErrorParams{
			OrgID: locked.OrgID, ID: locked.ID, LastErrorReason: errorReason,
		}) == nil {
			if err := tx.Commit(ctx); err != nil {
				outcome.ConsecutiveFailures = locked.ConsecutiveFailures
			}
		}
		return outcome
	}

	if err := q.RecordUpstreamStatus(ctx, store.RecordUpstreamStatusParams{
		OrgID: locked.OrgID, ID: locked.ID,
		LastStatus:   pgtype.Text{String: parse.Status, Valid: true},
		LastDegraded: parse.Degraded,
	}); err != nil {
		return outcome
	}
	var changed []string
	if parse.Degraded {
		changed, err = q.PauseWorkflowsForUpstream(ctx, store.PauseWorkflowsForUpstreamParams{
			OrgID: locked.OrgID, SourceName: locked.Name,
			PausedReason: pgtype.Text{String: "Upstream \"" + locked.Name + "\" degraded (" + parse.Status + ")", Valid: true},
		})
	} else {
		changed, err = q.ResumeUpstreamPausedWorkflows(ctx, store.ResumeUpstreamPausedWorkflowsParams{
			OrgID: locked.OrgID, SourceName: pgtype.Text{String: locked.Name, Valid: true},
		})
	}
	if err != nil || tx.Commit(ctx) != nil {
		return outcome
	}

	action, metadata := audit.Action("workflow.resumed.upstream"), map[string]any{
		"sourceName": locked.Name, "sourceKind": locked.Kind, "status": parse.Status,
	}
	if parse.Degraded {
		action, metadata["components"] = "workflow.paused.upstream", parse.Components
		outcome.PausedWorkflowIDs = changed
	} else {
		outcome.ConsecutiveFailures = 0
		outcome.ResumedWorkflowIDs = changed
	}
	for _, workflowID := range changed {
		writer.Write(ctx, pool, systemActor(locked.OrgID), action, audit.Options{
			TargetType: "workflow", TargetID: workflowID, Metadata: metadata,
		})
	}
	return outcome
}

// pollSources fetches in parallel but records one source at a time, so the
// sweep holds a single pooled connection and its pauses never deadlock.
func pollSources(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, sources []store.UpstreamHealthSource, fetch Fetcher) {
	results := make(chan func(), len(sources))
	slots := make(chan struct{}, fetchConcurrency)
	var panicked error
	for _, source := range sources {
		go func() {
			slots <- struct{}{}
			defer func() {
				<-slots
				if cause := recover(); cause != nil {
					err := fmt.Errorf("upstream fetch: %v\n%s", cause, debug.Stack())
					results <- func() { panicked = err }
				}
			}()
			if ctx.Err() != nil {
				results <- func() {}
				return
			}
			statusCode, body, err := fetch(ctx, source.Kind, source.Url)
			results <- func() { recordPoll(ctx, pool, writer, source, statusCode, body, err) }
		}()
	}
	for range sources {
		(<-results)()
	}
	// The supervised goroutine recovers it, once every other answer is recorded.
	if panicked != nil {
		panic(panicked)
	}
}

// Sweep polls every enabled + due source, then makes workflow pauses match the
// recorded health, and only then drains buffered trigger events, so no event
// starts against a source known to be down.
func Sweep(
	ctx context.Context,
	pool *pgxpool.Pool,
	writer audit.Writer,
	fetch Fetcher,
	backfill BackfillFunc,
	cursor *BackfillCursor,
	logger *slog.Logger,
) error {
	q := store.New(pool)
	sources, err := q.ClaimDueUpstreamHealthSources(ctx, upstreamSweepLimit)
	if err != nil {
		return fmt.Errorf("claim sources: %w", err)
	}
	pollSources(ctx, pool, writer, sources, fetch)
	if ctx.Err() != nil {
		return ctx.Err()
	}

	paused, err := q.PauseUnpausedUpstreamWorkflowsGlobal(ctx)
	if err != nil {
		return fmt.Errorf("reconcile missing pauses: %w", err)
	}
	for _, row := range paused {
		writer.Write(ctx, pool, systemActor(row.OrgID), "workflow.paused.upstream", audit.Options{
			TargetType: "workflow", TargetID: row.ID,
			Metadata: map[string]any{
				"via": "reconcile_sweep", "sourceName": row.SourceName, "sourceKind": row.SourceKind, "status": row.LastStatus,
			},
		})
	}
	orphans, orphanErr := q.ResumeOrphanedUpstreamPausedWorkflowsGlobal(ctx)
	if orphanErr != nil {
		orphanErr = fmt.Errorf("reconcile orphaned pauses: %w", orphanErr)
	}
	for _, row := range orphans {
		writer.Write(ctx, pool, systemActor(row.OrgID), "workflow.resumed.upstream", audit.Options{
			TargetType: "workflow", TargetID: row.ID,
			Metadata: map[string]any{"via": "orphan_reconcile_sweep"},
		})
	}
	return errors.Join(orphanErr, drainBufferedActiveWorkflows(ctx, pool, writer, backfill, cursor, logger))
}

func drainBufferedActiveWorkflows(
	ctx context.Context,
	pool *pgxpool.Pool,
	writer audit.Writer,
	backfill BackfillFunc,
	cursor *BackfillCursor,
	logger *slog.Logger,
) error {
	q := store.New(pool)
	list := func() ([]store.ListActiveWorkflowsWithBufferedTriggersRow, error) {
		return q.ListActiveWorkflowsWithBufferedTriggers(ctx, store.ListActiveWorkflowsWithBufferedTriggersParams{
			AfterOrgID: cursor.OrgID, AfterWorkflowID: cursor.WorkflowID, RowLimit: backfillSweepWorkflowLimit,
		})
	}
	rows, err := list()
	if err == nil && len(rows) == 0 && *cursor != (BackfillCursor{}) {
		*cursor = BackfillCursor{}
		rows, err = list()
	}
	if err != nil {
		return fmt.Errorf("list buffered workflows: %w", err)
	}
	var errs []error
	for _, row := range rows {
		if ctx.Err() != nil {
			return errors.Join(append(errs, ctx.Err())...)
		}
		outcome, err := backfill(ctx, row.OrgID, row.WorkflowID, "system:upstream-health")
		if err != nil {
			errs = append(errs, fmt.Errorf("backfill %s: %w", row.WorkflowID, err))
		}
		// Released events come back every tick, so only a settled one is audited.
		if outcome.Backfilled > 0 || outcome.Discarded > 0 {
			writer.Write(ctx, pool, systemActor(row.OrgID), "workflow.trigger_backfill", audit.Options{
				TargetType: "workflow", TargetID: row.WorkflowID,
				Metadata: outcome.AuditMetadata(),
			})
		}
		if outcome.Failed > 0 {
			logger.Warn("upstream-health: buffered trigger backfill had failures",
				"orgId", row.OrgID, "workflowId", row.WorkflowID, "backfilled", outcome.Backfilled,
				"failed", outcome.Failed, "discarded", outcome.Discarded, "remaining", outcome.Remaining)
		}
	}
	*cursor = BackfillCursor{}
	if len(rows) == backfillSweepWorkflowLimit {
		last := rows[len(rows)-1]
		*cursor = BackfillCursor{OrgID: last.OrgID, WorkflowID: last.WorkflowID}
	}
	return errors.Join(errs...)
}

// RunSweep loops the sweep on an interval until the context ends (wired
// from the API binary next to the retention sweep).
func RunSweep(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, backfill BackfillFunc, every time.Duration, logger *slog.Logger) {
	ticker := time.NewTicker(every)
	defer ticker.Stop()
	var cursor BackfillCursor
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
		started := time.Now()
		err := Sweep(ctx, pool, writer, DefaultFetcher, backfill, &cursor, logger)
		if err != nil && ctx.Err() == nil {
			logger.Error("upstream-health: sweep failed", "error", err)
		}
		observability.ObserveSweepPass(observability.SweepUpstreamHealth, started, err)
	}
}
