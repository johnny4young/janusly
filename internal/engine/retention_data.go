// Per-org batched data retention over catalog-configured history tables,
// honoring per-row legal holds and bounded batch caps per sweep.
package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
)

// Reference defaults: 10k rows per DELETE, hard 1k-batch runaway stop.
const (
	retentionBatchSizeDefault  = 10_000
	retentionMaxBatchesDefault = 1_000
)

// PurgeResult mirrors the contract's DeleteExpired*Result.
type PurgeResult struct {
	RowsDeleted        int    `json:"rowsDeleted"`
	CutoffAt           string `json:"cutoffAt"`
	RuntimeMs          int64  `json:"runtimeMs"`
	CappedByMaxBatches bool   `json:"cappedByMaxBatches"`
	Error              string `json:"error,omitempty"`
	err                error
}

// dataRetentionTable binds one table's catalog window to its batch delete.
type dataRetentionTable struct {
	name      string
	configKey string
	deleteFn  func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, scope orgRetention) (int64, error)
}

// orgRetention carries the org-wide settings a table's delete may need
// besides its own window.
type orgRetention struct {
	archiveRunEvents bool
	// eventsCutoff is the run_events window: a run keeps its history until
	// its events have aged out too. Zero keeps every run that has events.
	eventsCutoff time.Time
}

var dataRetentionTables = []dataRetentionTable{
	{"run_events", "retention.runEventsDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredRunEventsBatch(ctx, store.DeleteExpiredRunEventsBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
			})
		}},
	{"audit_logs", "retention.auditLogsDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredAuditLogsBatch(ctx, store.DeleteExpiredAuditLogsBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
			})
		}},
	{"usage_events", "retention.usageEventsDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredUsageEventsBatch(ctx, store.DeleteExpiredUsageEventsBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
			})
		}},
	// Settled dead letters only; the open queue is operator-owned and never
	// ages out.
	{"dead_letters", "retention.deadLettersDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredDeadLettersBatch(ctx, store.DeleteExpiredDeadLettersBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
			})
		}},
	// Terminal runs and their dependent history rows; active/paused runs, parent
	// runs with retained children, runs with unarchived events (when archival is
	// enabled), dead letters, active recovery/healing work, or legal holds stay.
	{"runs", "retention.runsDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, scope orgRetention) (int64, error) {
			return deleteExpiredRuns(ctx, q, store.LockExpiredRunsBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
				ProtectUnarchivedEvents: scope.archiveRunEvents, EventsCutoff: scope.eventsCutoff,
			})
		}},
	{"trigger_events", "retention.runsDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredOrphanTriggerEventsBatch(ctx, store.DeleteExpiredOrphanTriggerEventsBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
			})
		}},
	// A lapsed dedupe window blocks nothing, so it goes as soon as it expires.
	{"trigger_resource_dedupes", "retention.runsDays",
		func(ctx context.Context, q *store.Queries, org string, _ time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredTriggerResourceDedupesBatch(ctx, store.DeleteExpiredTriggerResourceDedupesBatchParams{
				TargetOrg: org, Cutoff: time.Now().UTC(), BatchSize: batch,
			})
		}},
	// Raw recovery feedback ages out by created_at; historical
	// recovery_feedback_health freshness aggregates persist.
	{"recovery_feedback", "retention.recoveryFeedbackDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredRecoveryFeedbackBatch(ctx, store.DeleteExpiredRecoveryFeedbackBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
			})
		}},
	// Memory entries expire by their per-kind retain_until, or earlier when the
	// org sets an age ceiling, honoring per-row legal holds.
	{"memory_entries", "retention.memoryEntriesDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			params := store.DeleteExpiredMemoryEntriesBatchParams{TargetOrg: org, BatchSize: batch}
			if !cutoff.IsZero() {
				params.Cutoff = &cutoff
			}
			return q.DeleteExpiredMemoryEntriesBatch(ctx, params)
		}},
}

// deleteExpiredRuns needs a transaction: the runs it locks must stay locked
// until they are deleted, so no other run can start from them in between. A run
// that got a child just before its lock stays and the next ones take its place,
// because the caller reads a short batch as the end of the backlog.
func deleteExpiredRuns(ctx context.Context, q *store.Queries, params store.LockExpiredRunsBatchParams) (total int64, err error) {
	for params.BatchSize > 0 {
		ids, err := q.LockExpiredRunsBatch(ctx, params)
		if err != nil || len(ids) == 0 {
			return total, err
		}
		deleted, err := q.DeleteLockedRuns(ctx, store.DeleteLockedRunsParams{TargetOrg: params.TargetOrg, Ids: ids})
		if err != nil {
			return total, err
		}
		total += deleted
		if deleted == 0 || len(ids) < int(params.BatchSize) {
			break
		}
		params.BatchSize -= int32(deleted)
	}
	return total, nil
}

// resolveRetentionDays returns 0 only for a key whose range allows it, where it
// means the org sets no age window.
func resolveRetentionDays(key string, tenant map[string]json.RawMessage) (int, bool) {
	resolved, _ := orgconfig.ResolveValue(key, tenant, os.LookupEnv)
	v, ok := resolved.(float64)
	def := orgconfig.Get(key)
	return int(v), ok && def.Min != nil && v >= *def.Min
}

// ProcessDataRetentionSweep purges expired rows across every org and
// table. batchSize/maxBatches <= 0 use the contract defaults; results
// come back keyed "<org>/<table>" for the caller's logging.
func (e *Engine) ProcessDataRetentionSweep(ctx context.Context, batchSize, maxBatches int) (map[string]PurgeResult, error) {
	if batchSize <= 0 {
		batchSize = retentionBatchSizeDefault
	}
	if maxBatches <= 0 {
		maxBatches = retentionMaxBatchesDefault
	}
	q := store.New(e.pool)
	orgs, err := q.ListOrgsWithRetainableData(ctx)
	if err != nil {
		return nil, err
	}
	configRows, err := q.ListRetentionConfigRows(ctx)
	if err != nil {
		return nil, err
	}
	tenantRows := map[string]map[string]json.RawMessage{}
	for _, row := range configRows {
		if tenantRows[row.OrgID] == nil {
			tenantRows[row.OrgID] = map[string]json.RawMessage{}
		}
		tenantRows[row.OrgID][row.Key] = row.ValueJson
	}
	results := map[string]PurgeResult{}
	var sweepErr error
	orgsSkipped := 0
	defer func() {
		metricRetentionOrgsSkipped.Set(float64(orgsSkipped))
	}()
	for _, orgID := range orgs {
		if ctxErr := ctx.Err(); ctxErr != nil {
			if !errors.Is(sweepErr, ctxErr) {
				sweepErr = errors.Join(sweepErr, ctxErr)
			}
			return results, sweepErr
		}
		skipped, orgErr := e.sweepOrgDataRetention(ctx, q, orgID, tenantRows[orgID], batchSize, maxBatches, results)
		if skipped {
			orgsSkipped++
		}
		if orgErr != nil {
			sweepErr = errors.Join(sweepErr, orgErr)
		}
		if ctxErr := ctx.Err(); ctxErr != nil {
			if !errors.Is(sweepErr, ctxErr) {
				sweepErr = errors.Join(sweepErr, ctxErr)
			}
			return results, sweepErr
		}
	}
	return results, sweepErr
}

func (e *Engine) sweepOrgDataRetention(
	ctx context.Context,
	q *store.Queries,
	orgID string,
	tenantConfig map[string]json.RawMessage,
	batchSize, maxBatches int,
	results map[string]PurgeResult,
) (bool, error) {
	archivedVal, _ := orgconfig.ResolveValue(orgconfig.RetentionArchiveRunEventsKey, tenantConfig, os.LookupEnv)
	archiveRunEvents, _ := archivedVal.(bool)
	scope := orgRetention{archiveRunEvents: archiveRunEvents}
	if v, ok := resolveRetentionDays("retention.runEventsDays", tenantConfig); ok {
		scope.eventsCutoff = e.now().UTC().AddDate(0, 0, -v)
	}
	var orgErr error
	skipped := false
	for _, table := range dataRetentionTables {
		if ctxErr := ctx.Err(); ctxErr != nil {
			if !errors.Is(orgErr, ctxErr) {
				orgErr = errors.Join(orgErr, ctxErr)
			}
			return skipped, orgErr
		}
		windowDays, ok := resolveRetentionDays(table.configKey, tenantConfig)
		if !ok {
			skipped = true
			continue // resolution degraded; skip rather than purge with a wrong window
		}
		result, err := e.sweepOrgTableRetention(ctx, q, orgID, table, windowDays, batchSize, maxBatches, scope)
		if table.name == "memory_entries" && result.RowsDeleted > 0 {
			// The memory policy promises that every purge is auditable. The rows
			// are gone even when a later batch failed, so this comes first.
			metadata := map[string]any{"entries": result.RowsDeleted, "reason": "retention"}
			if result.CutoffAt != "" {
				metadata["cutoffAt"] = result.CutoffAt
			}
			e.audit.Write(context.WithoutCancel(ctx), e.pool, &auth.Context{OrgID: orgID, UserID: "system:memory-purge"},
				"memory.bulk.purged", audit.Options{
					TargetType: "org", TargetID: orgID, Metadata: metadata,
				})
		}
		if err != nil {
			if ctxErr := ctx.Err(); ctxErr != nil {
				orgErr = errors.Join(orgErr, err)
				if !errors.Is(orgErr, ctxErr) {
					orgErr = errors.Join(orgErr, ctxErr)
				}
				return skipped, orgErr
			}
			skipped = true
			result.Error = err.Error()
			result.err = err
			metricRetentionFailures.WithLabelValues(table.name).Inc()
			orgErr = errors.Join(orgErr, fmt.Errorf("%s/%s: %w", orgID, table.name, err))
		}
		if result.RowsDeleted > 0 || result.Error != "" {
			results[orgID+"/"+table.name] = result
		}
	}
	return skipped, orgErr
}

func (e *Engine) sweepOrgTableRetention(
	ctx context.Context,
	q *store.Queries,
	orgID string,
	table dataRetentionTable,
	windowDays, batchSize, maxBatches int,
	scope orgRetention,
) (PurgeResult, error) {
	startedAt := time.Now()
	var cutoff time.Time
	var result PurgeResult
	if windowDays > 0 {
		cutoff = e.now().UTC().AddDate(0, 0, -windowDays)
		result.CutoffAt = cutoff.Format(time.RFC3339)
	}
	// Archival replaces plain deletion for run_events when opted in; never
	// fall back to plain deletion when export fails.
	archive := table.name == "run_events" && scope.archiveRunEvents
	for batch := range maxBatches {
		var deleted int64
		var err error
		if archive {
			var archivedRows int
			archivedRows, err = e.archiveExpiredRunEvents(ctx, q, orgID, cutoff, int32(batchSize))
			deleted = int64(archivedRows)
		} else {
			err = pgx.BeginFunc(ctx, e.pool, func(tx pgx.Tx) (err error) {
				deleted, err = table.deleteFn(ctx, store.New(e.wrapTx(tx)), orgID, cutoff, int32(batchSize), scope)
				return err
			})
		}
		if err != nil {
			result.RuntimeMs = time.Since(startedAt).Milliseconds()
			return result, err
		}
		result.RowsDeleted += int(deleted)
		if int(deleted) < batchSize {
			break
		}
		if batch == maxBatches-1 {
			result.CappedByMaxBatches = true
		}
	}
	result.RuntimeMs = time.Since(startedAt).Milliseconds()
	return result, nil
}

// runDataRetention is the hourly runner's tail step: log each non-empty
// per-org/table result so an operator can follow the drain.
func (e *Engine) runDataRetention(ctx context.Context, logger *slog.Logger) error {
	results, err := e.ProcessDataRetentionSweep(ctx, 0, 0)
	unconfiguredArchiveOrgs := 0
	loggedTableError := false
	for scope, result := range results {
		if result.Error != "" {
			if errors.Is(result.err, errArchiveObjectStoreUnconfigured) {
				unconfiguredArchiveOrgs++
				continue
			}
			if ctx.Err() == nil {
				loggedTableError = true
				logger.Error("retention table sweep failed", "scope", scope,
					"rows", result.RowsDeleted, "cutoff", result.CutoffAt,
					"runtimeMs", result.RuntimeMs, "error", result.Error)
			}
			continue
		}
		logger.Info("retention purged expired rows", "scope", scope,
			"rows", result.RowsDeleted, "cutoff", result.CutoffAt,
			"runtimeMs", result.RuntimeMs, "capped", result.CappedByMaxBatches)
	}
	if unconfiguredArchiveOrgs > 0 && ctx.Err() == nil {
		logger.Warn("skipping run_events deletion for organizations with archival enabled while object store is noop",
			"orgsSkipped", unconfiguredArchiveOrgs)
	}
	if err == nil {
		return nil
	}
	// A tenant setting waiting for an object store is reported by the Warn and
	// the retention metrics; failing the pass would hold the sweep-stall alerts
	// open although every other table drained.
	if ctx.Err() == nil && !loggedTableError {
		if unconfiguredArchiveOrgs > 0 {
			return nil
		}
		logger.Error("data retention sweep failed", "error", err)
	}
	return err
}
