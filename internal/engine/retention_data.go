// Per-org batched data retention over catalog-configured history tables,
// honoring per-row legal holds and bounded batch caps per sweep.
package engine

import (
	"context"
	"encoding/json"
	"log/slog"
	"os"
	"time"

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
			return q.DeleteExpiredRunsBatch(ctx, store.DeleteExpiredRunsBatchParams{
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
	// Memory entries expire by whichever fires first: org age ceiling or
	// per-kind retain_until, honoring per-row legal holds.
	{"memory_entries", "retention.memoryEntriesDays",
		func(ctx context.Context, q *store.Queries, org string, cutoff time.Time, batch int32, _ orgRetention) (int64, error) {
			return q.DeleteExpiredMemoryEntriesBatch(ctx, store.DeleteExpiredMemoryEntriesBatchParams{
				TargetOrg: org, Cutoff: cutoff, BatchSize: batch,
			})
		}},
}

func resolveRetentionDays(key string, tenant map[string]json.RawMessage) (int, bool) {
	resolved, _ := orgconfig.ResolveValue(key, tenant, os.LookupEnv)
	v, ok := resolved.(float64)
	return int(v), ok && int(v) >= 1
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
	for _, orgID := range orgs {
		archivedVal, _ := orgconfig.ResolveValue("retention.archiveRunEvents", tenantRows[orgID], os.LookupEnv)
		archiveRunEvents, _ := archivedVal.(bool)
		scope := orgRetention{archiveRunEvents: archiveRunEvents}
		if v, ok := resolveRetentionDays("retention.runEventsDays", tenantRows[orgID]); ok {
			scope.eventsCutoff = e.now().UTC().AddDate(0, 0, -v)
		}
		for _, table := range dataRetentionTables {
			windowDays, ok := resolveRetentionDays(table.configKey, tenantRows[orgID])
			if !ok {
				continue // resolution degraded; skip rather than purge with a wrong window
			}
			cutoff := e.now().UTC().AddDate(0, 0, -windowDays)
			startedAt := time.Now()
			result := PurgeResult{CutoffAt: cutoff.Format(time.RFC3339)}
			// Archival replaces the plain delete for run events when the
			// tenant opted in: export first, delete exactly what was
			// exported, and stop the table's drain if the store refuses.
			archive := table.name == "run_events" && archiveRunEvents
			for batch := 0; batch < maxBatches; batch++ {
				var deleted int64
				var err error
				if archive {
					var archivedRows int
					archivedRows, err = e.archiveExpiredRunEvents(ctx, q, orgID, cutoff, int32(batchSize))
					deleted = int64(archivedRows)
				} else {
					deleted, err = table.deleteFn(ctx, q, orgID, cutoff, int32(batchSize), scope)
				}
				if err != nil {
					return results, err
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
			if result.RowsDeleted > 0 {
				results[orgID+"/"+table.name] = result
			}
		}
	}
	return results, nil
}

// runDataRetention is the hourly runner's tail step: log each non-empty
// per-org/table result so an operator can follow the drain.
func (e *Engine) runDataRetention(ctx context.Context, logger *slog.Logger) {
	results, err := e.ProcessDataRetentionSweep(ctx, 0, 0)
	if err != nil {
		if ctx.Err() == nil {
			logger.Error("data retention sweep failed", "error", err)
		}
		return
	}
	for scope, result := range results {
		logger.Info("retention purged expired rows", "scope", scope,
			"rows", result.RowsDeleted, "cutoff", result.CutoffAt,
			"runtimeMs", result.RuntimeMs, "capped", result.CappedByMaxBatches)
	}
}
