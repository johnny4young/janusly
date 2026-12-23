// Background poller for upstream status feeds and HTTP probes. A single sweep
// visits enabled due sources across all orgs on a fixed tick, fetches through
// the SSRF chokepoint, parses via pure feed helpers, and reconciles pauses:
//
//	DEGRADED  → pause active workflows tagged with the source's name
//	            (workflows.status = paused_upstream_degraded), audit
//	            `workflow.paused.upstream` once per actual flip.
//	RECOVERED → resume tagged workflows that have no other enabled degraded
//	            subscribed source, audit `workflow.resumed.upstream`, and
//	            drain buffered trigger events.
//
// Status-page feeds (statuspage_io, atlassian_statuspage, custom_feed) remain
// strictly FAIL-OPEN on unreachable/unparseable responses. HTTP probes
// (http_probe) count consecutive transport/DNS/non-2xx failures and pause once
// consecutive_failures reaches failure_threshold; SSRF blocks and shutdown
// cancellations never increment the failure counter.
package upstream

import (
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"slices"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/observability"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	feedMaxBytes               = 256 * 1024
	feedTimeoutMs              = 10_000
	upstreamSweepLimit         = 200
	backfillSweepWorkflowLimit = 20
)

// Fetcher is the injectable network seam (tests drive parse/pause logic
// without the network). Default: the guarded FetchHTTPTarget GET.
type Fetcher func(ctx context.Context, kind, url string) (statusCode int, body string, err error)

// BackfillFunc drains one bounded page of buffered trigger events for a
// newly active workflow without coupling internal/upstream to internal/engine.
type BackfillFunc func(ctx context.Context, orgID, workflowID, actor string) (backfilled, failed, remaining int)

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

func sameSourceIdentity(locked, original store.UpstreamHealthSource) bool {
	return locked.Enabled &&
		locked.Name == original.Name &&
		locked.Kind == original.Kind &&
		locked.Url == original.Url &&
		slices.Equal(ExpectedComponents(locked.ExpectedComponents), ExpectedComponents(original.ExpectedComponents))
}

func lockMatchingSource(ctx context.Context, pool *pgxpool.Pool, source store.UpstreamHealthSource) (pgx.Tx, *store.Queries, store.UpstreamHealthSource, bool) {
	tx, err := pool.Begin(ctx)
	if err != nil {
		return nil, nil, store.UpstreamHealthSource{}, false
	}
	txq := store.New(tx)
	locked, err := txq.LockUpstreamHealthSourceForPoll(ctx, store.LockUpstreamHealthSourceForPollParams{
		OrgID: source.OrgID, ID: source.ID,
	})
	if err != nil || !sameSourceIdentity(locked, source) {
		_ = tx.Rollback(ctx)
		return nil, nil, store.UpstreamHealthSource{}, false
	}
	return tx, txq, locked, true
}

func recordPollErrorLocked(ctx context.Context, pool *pgxpool.Pool, source store.UpstreamHealthSource, reason string) (int32, int32) {
	tx, txq, locked, ok := lockMatchingSource(ctx, pool, source)
	if !ok {
		return source.ConsecutiveFailures, source.FailureThreshold
	}
	defer func() { _ = tx.Rollback(ctx) }()
	if err := txq.RecordUpstreamPollError(ctx, store.RecordUpstreamPollErrorParams{
		OrgID:           locked.OrgID,
		ID:              locked.ID,
		LastErrorReason: pgtype.Text{String: reason, Valid: true},
	}); err != nil {
		return locked.ConsecutiveFailures, locked.FailureThreshold
	}
	_ = tx.Commit(ctx)
	return locked.ConsecutiveFailures, locked.FailureThreshold
}

func auditPaused(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, source store.UpstreamHealthSource, parse ParseResult, paused []string) {
	for _, workflowID := range paused {
		writer.Write(ctx, pool, systemActor(source.OrgID), "workflow.paused.upstream", audit.Options{
			TargetType: "workflow", TargetID: workflowID,
			Metadata: map[string]any{
				"sourceName": source.Name, "sourceKind": source.Kind,
				"status": parse.Status, "components": parse.Components,
			},
		})
	}
}

func auditResumedAndBackfill(
	ctx context.Context,
	pool *pgxpool.Pool,
	writer audit.Writer,
	source store.UpstreamHealthSource,
	status string,
	resumed []string,
	backfill BackfillFunc,
) {
	for _, workflowID := range resumed {
		writer.Write(ctx, pool, systemActor(source.OrgID), "workflow.resumed.upstream", audit.Options{
			TargetType: "workflow", TargetID: workflowID,
			Metadata: map[string]any{
				"sourceName": source.Name, "sourceKind": source.Kind, "status": status,
			},
		})
		if backfill == nil {
			continue
		}
		backfilled, failed, remaining := backfill(ctx, source.OrgID, workflowID, "system:upstream-health")
		if backfilled > 0 || failed > 0 {
			writer.Write(ctx, pool, systemActor(source.OrgID), "workflow.trigger_backfill", audit.Options{
				TargetType: "workflow", TargetID: workflowID,
				Metadata: map[string]any{
					"backfilled": backfilled, "failed": failed, "remaining": remaining,
				},
			})
		}
	}
}

// PollOneSource: fetch → parse → record → pause/resume tagged workflows.
// NEVER returns an error for feed problems — those are returned as PollOutcome.
func PollOneSource(
	ctx context.Context,
	pool *pgxpool.Pool,
	writer audit.Writer,
	source store.UpstreamHealthSource,
	fetch Fetcher,
	backfill BackfillFunc,
) PollOutcome {
	expected := ExpectedComponents(source.ExpectedComponents)

	statusCode, body, err := fetch(ctx, source.Kind, source.Url)
	// Shutdown or caller cancellation must never mutate failure state.
	if ctx.Err() != nil {
		return PollOutcome{
			Parse:               failOpen("unreachable"),
			FailedOpen:          true,
			ConsecutiveFailures: source.ConsecutiveFailures,
			FailureThreshold:    source.FailureThreshold,
		}
	}

	if source.Kind == "http_probe" {
		return pollHTTPProbe(ctx, pool, writer, source, statusCode, err, backfill)
	}

	if err != nil {
		reason := "unreachable"
		if executors.IsTargetBlocked(err) {
			reason = "target_blocked"
		}
		failures, threshold := recordPollErrorLocked(ctx, pool, source, reason)
		return PollOutcome{
			Parse:               failOpen(reason),
			FailedOpen:          true,
			ConsecutiveFailures: failures,
			FailureThreshold:    threshold,
		}
	}

	var document any
	_ = json.Unmarshal([]byte(body), &document)
	parse := ParseFeed(source.Kind, expected, document, statusCode)
	if !parse.OK {
		failures, threshold := recordPollErrorLocked(ctx, pool, source, parse.Reason)
		return PollOutcome{
			Parse:               parse,
			FailedOpen:          true,
			ConsecutiveFailures: failures,
			FailureThreshold:    threshold,
		}
	}

	return applyParsedOutcome(ctx, pool, writer, source, parse, pgtype.Text{}, backfill)
}

func pollHTTPProbe(
	ctx context.Context,
	pool *pgxpool.Pool,
	writer audit.Writer,
	source store.UpstreamHealthSource,
	statusCode int,
	fetchErr error,
	backfill BackfillFunc,
) PollOutcome {
	if fetchErr != nil && executors.IsTargetBlocked(fetchErr) {
		failures, threshold := recordPollErrorLocked(ctx, pool, source, "target_blocked")
		return PollOutcome{
			Parse:               failOpen("target_blocked"),
			FailedOpen:          true,
			ConsecutiveFailures: failures,
			FailureThreshold:    threshold,
		}
	}

	if fetchErr != nil || statusCode < 200 || statusCode >= 300 {
		reason := "http_status"
		if fetchErr != nil {
			reason = "unreachable"
		}
		tx, txq, locked, ok := lockMatchingSource(ctx, pool, source)
		if !ok {
			return PollOutcome{
				Parse:               failOpen(reason),
				ConsecutiveFailures: source.ConsecutiveFailures,
				FailureThreshold:    source.FailureThreshold,
			}
		}
		defer func() { _ = tx.Rollback(ctx) }()

		counts, err := txq.IncrementUpstreamProbeFailure(ctx, store.IncrementUpstreamProbeFailureParams{
			OrgID:           locked.OrgID,
			ID:              locked.ID,
			LastErrorReason: pgtype.Text{String: reason, Valid: true},
		})
		if err != nil {
			return PollOutcome{
				Parse:               failOpen(reason),
				ConsecutiveFailures: locked.ConsecutiveFailures,
				FailureThreshold:    locked.FailureThreshold,
			}
		}
		if counts.ConsecutiveFailures < counts.FailureThreshold {
			_ = tx.Commit(ctx)
			return PollOutcome{
				Parse:               failOpen(reason),
				FailedOpen:          false,
				ConsecutiveFailures: counts.ConsecutiveFailures,
				FailureThreshold:    counts.FailureThreshold,
			}
		}

		parse := ParseResult{OK: true, Status: "major_outage", Degraded: true, Components: []ComponentStatus{}}
		if err := txq.RecordUpstreamStatus(ctx, store.RecordUpstreamStatusParams{
			OrgID:           locked.OrgID,
			ID:              locked.ID,
			LastStatus:      pgtype.Text{String: parse.Status, Valid: true},
			LastDegraded:    true,
			LastErrorReason: pgtype.Text{String: reason, Valid: true},
		}); err != nil {
			return PollOutcome{
				Parse:               parse,
				ConsecutiveFailures: counts.ConsecutiveFailures,
				FailureThreshold:    counts.FailureThreshold,
			}
		}
		paused, err := txq.PauseWorkflowsForUpstream(ctx, store.PauseWorkflowsForUpstreamParams{
			OrgID:              locked.OrgID,
			SourceID:           locked.ID,
			SourceName:         locked.Name,
			SourceKind:         locked.Kind,
			SourceUrl:          locked.Url,
			ExpectedComponents: locked.ExpectedComponents,
			PausedReason:       pgtype.Text{String: "Upstream \"" + locked.Name + "\" degraded (" + parse.Status + ")", Valid: true},
		})
		if err != nil {
			return PollOutcome{
				Parse:               parse,
				ConsecutiveFailures: counts.ConsecutiveFailures,
				FailureThreshold:    counts.FailureThreshold,
			}
		}
		if err := tx.Commit(ctx); err != nil {
			return PollOutcome{
				Parse:               parse,
				ConsecutiveFailures: counts.ConsecutiveFailures,
				FailureThreshold:    counts.FailureThreshold,
			}
		}
		auditPaused(ctx, pool, writer, locked, parse, paused)
		return PollOutcome{
			Parse:               parse,
			PausedWorkflowIDs:   paused,
			ConsecutiveFailures: counts.ConsecutiveFailures,
			FailureThreshold:    counts.FailureThreshold,
		}
	}

	parse := ParseFeed(source.Kind, nil, nil, statusCode)
	return applyParsedOutcome(ctx, pool, writer, source, parse, pgtype.Text{}, backfill)
}

func applyParsedOutcome(
	ctx context.Context,
	pool *pgxpool.Pool,
	writer audit.Writer,
	source store.UpstreamHealthSource,
	parse ParseResult,
	errorReason pgtype.Text,
	backfill BackfillFunc,
) PollOutcome {
	tx, txq, locked, ok := lockMatchingSource(ctx, pool, source)
	if !ok {
		return PollOutcome{
			Parse:               parse,
			ConsecutiveFailures: source.ConsecutiveFailures,
			FailureThreshold:    source.FailureThreshold,
		}
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if err := txq.RecordUpstreamStatus(ctx, store.RecordUpstreamStatusParams{
		OrgID:           locked.OrgID,
		ID:              locked.ID,
		LastStatus:      pgtype.Text{String: parse.Status, Valid: true},
		LastDegraded:    parse.Degraded,
		LastErrorReason: errorReason,
	}); err != nil {
		return PollOutcome{
			Parse:               parse,
			ConsecutiveFailures: locked.ConsecutiveFailures,
			FailureThreshold:    locked.FailureThreshold,
		}
	}

	if parse.Degraded {
		paused, err := txq.PauseWorkflowsForUpstream(ctx, store.PauseWorkflowsForUpstreamParams{
			OrgID:              locked.OrgID,
			SourceID:           locked.ID,
			SourceName:         locked.Name,
			SourceKind:         locked.Kind,
			SourceUrl:          locked.Url,
			ExpectedComponents: locked.ExpectedComponents,
			PausedReason:       pgtype.Text{String: "Upstream \"" + locked.Name + "\" degraded (" + parse.Status + ")", Valid: true},
		})
		if err != nil || tx.Commit(ctx) != nil {
			return PollOutcome{
				Parse:               parse,
				ConsecutiveFailures: locked.ConsecutiveFailures,
				FailureThreshold:    locked.FailureThreshold,
			}
		}
		auditPaused(ctx, pool, writer, locked, parse, paused)
		return PollOutcome{
			Parse:               parse,
			PausedWorkflowIDs:   paused,
			ConsecutiveFailures: locked.ConsecutiveFailures,
			FailureThreshold:    locked.FailureThreshold,
		}
	}

	resumed, err := txq.ResumeWorkflowsForUpstream(ctx, store.ResumeWorkflowsForUpstreamParams{
		OrgID:      locked.OrgID,
		SourceName: locked.Name,
	})
	if err != nil || tx.Commit(ctx) != nil {
		return PollOutcome{
			Parse:               parse,
			ConsecutiveFailures: 0,
			FailureThreshold:    locked.FailureThreshold,
		}
	}
	auditResumedAndBackfill(ctx, pool, writer, locked, parse.Status, resumed, backfill)
	return PollOutcome{
		Parse:               parse,
		ResumedWorkflowIDs:  resumed,
		ConsecutiveFailures: 0,
		FailureThreshold:    locked.FailureThreshold,
	}
}

// Sweep polls every enabled + due source, reconciles orphaned upstream pauses,
// and drains buffered trigger events on active workflows using a round-robin cursor.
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
		if ctx.Err() == nil && logger != nil {
			logger.Error("upstream-health: failed to claim sources", "error", err)
		}
		return err
	}
	for _, source := range sources {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		PollOneSource(ctx, pool, writer, source, fetch, backfill)
	}

	// Safety net for concurrent source deletions/edits that raced across transactions.
	orphans, orphanErr := q.ResumeOrphanedUpstreamPausedWorkflowsGlobal(ctx)
	if orphanErr != nil {
		if ctx.Err() == nil && logger != nil {
			logger.Warn("upstream-health: failed to reconcile orphaned pauses", "error", orphanErr)
		}
	} else {
		for _, row := range orphans {
			writer.Write(ctx, pool, systemActor(row.OrgID), "workflow.resumed.upstream", audit.Options{
				TargetType: "workflow", TargetID: row.ID,
				Metadata: map[string]any{"via": "orphan_reconcile_sweep"},
			})
		}
	}

	if backfill == nil || ctx.Err() != nil {
		return nil
	}
	drainBufferedActiveWorkflows(ctx, pool, writer, backfill, cursor, logger)
	return nil
}

func drainBufferedActiveWorkflows(
	ctx context.Context,
	pool *pgxpool.Pool,
	writer audit.Writer,
	backfill BackfillFunc,
	cursor *BackfillCursor,
	logger *slog.Logger,
) {
	if cursor == nil {
		cursor = &BackfillCursor{}
	}
	q := store.New(pool)
	rows, err := q.ListActiveWorkflowsWithBufferedTriggers(ctx, store.ListActiveWorkflowsWithBufferedTriggersParams{
		AfterOrgID:      cursor.OrgID,
		AfterWorkflowID: cursor.WorkflowID,
		RowLimit:        backfillSweepWorkflowLimit,
	})
	if err != nil {
		if !errors.Is(err, context.Canceled) && ctx.Err() == nil && logger != nil {
			logger.Warn("upstream-health: failed to list active buffered workflows", "error", err)
		}
		return
	}
	if len(rows) == 0 && (cursor.OrgID != "" || cursor.WorkflowID != "") {
		cursor.OrgID, cursor.WorkflowID = "", ""
		rows, err = q.ListActiveWorkflowsWithBufferedTriggers(ctx, store.ListActiveWorkflowsWithBufferedTriggersParams{
			AfterOrgID:      "",
			AfterWorkflowID: "",
			RowLimit:        backfillSweepWorkflowLimit,
		})
		if err != nil {
			if !errors.Is(err, context.Canceled) && ctx.Err() == nil && logger != nil {
				logger.Warn("upstream-health: failed to list active buffered workflows after wrap", "error", err)
			}
			return
		}
	}
	for _, row := range rows {
		if ctx.Err() != nil {
			return
		}
		backfilled, failed, remaining := backfill(ctx, row.OrgID, row.WorkflowID, "system:upstream-health")
		if backfilled > 0 {
			writer.Write(ctx, pool, systemActor(row.OrgID), "workflow.trigger_backfill", audit.Options{
				TargetType: "workflow", TargetID: row.WorkflowID,
				Metadata: map[string]any{
					"backfilled": backfilled, "failed": failed, "remaining": remaining,
				},
			})
		}
		if failed > 0 && logger != nil {
			logger.Warn("upstream-health: buffered trigger backfill had failures",
				"orgId", row.OrgID, "workflowId", row.WorkflowID,
				"backfilled", backfilled, "failed", failed, "remaining", remaining)
		}
	}
	if len(rows) < backfillSweepWorkflowLimit {
		cursor.OrgID, cursor.WorkflowID = "", ""
	} else {
		last := rows[len(rows)-1]
		cursor.OrgID, cursor.WorkflowID = last.OrgID, last.WorkflowID
	}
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
		observability.ObserveSweepPass(observability.SweepUpstreamHealth, started, err)
	}
}
