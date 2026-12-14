//go:build integration

package engine

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/prometheus/client_golang/prometheus/testutil"

	"github.com/johnny4young/janusly/internal/store"
)

// The per-org batched data retention: each table purges only its own
// window and org, legal holds exempt rows, seeded volume drains across
// multiple bounded batches, and the runaway cap reports capped.
func TestDataRetentionSweepPerOrgBatched(t *testing.T) {
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	ctx := context.Background()
	pool, err := pgxpool.New(ctx, dsn)
	if err != nil {
		t.Fatalf("pool: %v", err)
	}
	defer pool.Close()
	eng := New(pool)

	stamp := time.Now().UnixNano()
	narrowOrg := fmt.Sprintf("org-ret-narrow-%d", stamp)
	wideOrg := fmt.Sprintf("org-ret-wide-%d", stamp)
	old := time.Now().UTC().AddDate(0, 0, -40)
	fresh := time.Now().UTC().AddDate(0, 0, -1)

	// Seed: one run per org; the narrow org gets 250 expired events, 5
	// fresh ones, and 1 expired-but-held; the wide org gets 50 expired.
	seedRun := func(org string) string {
		runID := "run-" + org
		if _, err := pool.Exec(ctx, `INSERT INTO runs (id, org_id, status, input_json, workflow_version_id)
			VALUES ($1, $2, 'succeeded', '{}', 'wv-ret')`, runID, org); err != nil {
			t.Fatalf("seed run: %v", err)
		}
		return runID
	}
	narrowRun, wideRun := seedRun(narrowOrg), seedRun(wideOrg)
	seedEvents := func(runID, tag string, count int, at time.Time, hold *time.Time) {
		for i := range count {
			if _, err := pool.Exec(ctx, `INSERT INTO run_events (id, run_id, type, payload, created_at, hold_until)
				VALUES ($1, $2, 'node.succeeded', '{}', $3, $4)`,
				fmt.Sprintf("%s-ev-%s-%d", runID, tag, i), runID, at, hold); err != nil {
				t.Fatalf("seed events: %v", err)
			}
		}
	}
	held := time.Now().UTC().AddDate(0, 0, 30)
	seedEvents(narrowRun, "old", 250, old, nil)
	seedEvents(narrowRun, "fresh", 5, fresh, nil)
	seedEvents(narrowRun, "held", 1, old, &held)
	seedEvents(wideRun, "old", 50, old, nil)

	// Windows: narrow org purges at 30 days; wide org at 60 keeps its
	// 40-day-old rows. usage_events for the narrow org: 30 expired rows.
	setWindow := func(org, key string, days int) {
		if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
			VALUES ($1, $2, $3, $4, 'retention', 'test', 'number')`,
			org+"-"+key, org, key, fmt.Sprint(days)); err != nil {
			t.Fatalf("set window: %v", err)
		}
	}
	setWindow(narrowOrg, "retention.runEventsDays", 30)
	setWindow(wideOrg, "retention.runEventsDays", 60)
	setWindow(narrowOrg, "retention.usageEventsDays", 30)
	for i := range 30 {
		if _, err := pool.Exec(ctx, `INSERT INTO usage_events (id, org_id, metric, quantity, created_at)
			VALUES ($1, $2, 'llm.completion', 1, $3)`,
			fmt.Sprintf("%s-use-%d", narrowOrg, i), narrowOrg, old); err != nil {
			t.Fatalf("seed usage: %v", err)
		}
	}

	// Tiny batches force the loop: 250 expired rows over batchSize 100
	// need 3 batches; maxBatches 2 caps the first sweep truthfully.
	capped, err := eng.ProcessDataRetentionSweep(ctx, 100, 2)
	if err != nil {
		t.Fatalf("capped sweep: %v", err)
	}
	first := capped[narrowOrg+"/run_events"]
	if first.RowsDeleted != 200 || !first.CappedByMaxBatches {
		t.Fatalf("capped sweep shape: %+v", first)
	}

	// The next fire drains the remainder and reports uncapped.
	rest, err := eng.ProcessDataRetentionSweep(ctx, 100, 0)
	if err != nil {
		t.Fatalf("drain sweep: %v", err)
	}
	second := rest[narrowOrg+"/run_events"]
	if second.RowsDeleted != 50 || second.CappedByMaxBatches {
		t.Fatalf("drain shape: %+v", second)
	}
	// usage_events (30 rows < one batch) drained already in sweep one.
	if usage := capped[narrowOrg+"/usage_events"]; usage.RowsDeleted != 30 {
		t.Fatalf("usage purge: %+v", usage)
	}

	// Survivors: fresh rows + the legal hold; the wide org untouched.
	countEvents := func(runID string) int {
		var n int
		_ = pool.QueryRow(ctx, `SELECT count(*) FROM run_events WHERE run_id = $1`, runID).Scan(&n)
		return n
	}
	if got := countEvents(narrowRun); got != 6 { // 5 fresh + 1 held
		t.Fatalf("narrow survivors: %d", got)
	}
	if got := countEvents(wideRun); got != 50 {
		t.Fatalf("wide org must keep its rows inside the 60-day window: %d", got)
	}
}

type captureLogHandler struct {
	mu      sync.Mutex
	records []slog.Record
}

func (h *captureLogHandler) Enabled(context.Context, slog.Level) bool { return true }

func (h *captureLogHandler) Handle(_ context.Context, r slog.Record) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.records = append(h.records, r.Clone())
	return nil
}

func (h *captureLogHandler) WithAttrs([]slog.Attr) slog.Handler { return h }
func (h *captureLogHandler) WithGroup(string) slog.Handler      { return h }

func TestDataRetentionSweepIsolatesPerOrgErrors(t *testing.T) {
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	ctx := context.Background()
	pool, err := pgxpool.New(ctx, dsn)
	if err != nil {
		t.Fatalf("pool: %v", err)
	}
	t.Cleanup(pool.Close)
	eng := New(pool)

	stamp := time.Now().UnixNano()
	// Lexicographical order puts org2 between org1 and org3 so org3 proves the
	// sweep continues past an earlier failing organization.
	org1 := fmt.Sprintf("org-ret-iso-%d-1", stamp)
	org2 := fmt.Sprintf("org-ret-iso-%d-2", stamp)
	org3 := fmt.Sprintf("org-ret-iso-%d-3", stamp)
	orgs := []string{org1, org2, org3}
	t.Cleanup(func() {
		for _, org := range orgs {
			_, _ = pool.Exec(ctx, `DELETE FROM run_events WHERE run_id = $1`, "run-"+org)
			_, _ = pool.Exec(ctx, `DELETE FROM runs WHERE org_id = $1`, org)
			_, _ = pool.Exec(ctx, `DELETE FROM audit_logs WHERE org_id = $1`, org)
			_, _ = pool.Exec(ctx, `DELETE FROM usage_events WHERE org_id = $1`, org)
			_, _ = pool.Exec(ctx, `DELETE FROM org_configs WHERE org_id = $1`, org)
		}
	})

	old := time.Now().UTC().AddDate(0, 0, -45)
	for _, org := range orgs {
		runID := "run-" + org
		if _, err := pool.Exec(ctx, `INSERT INTO runs (id, org_id, status, input_json, workflow_version_id, created_at)
			VALUES ($1, $2, 'succeeded', '{}', 'wv-iso', $3)`, runID, org, old); err != nil {
			t.Fatalf("seed run %s: %v", org, err)
		}
		for i := range 8 {
			if _, err := pool.Exec(ctx, `INSERT INTO run_events (id, run_id, org_id, type, payload, created_at)
				VALUES ($1, $2, $3, 'node.succeeded', '{}', $4)`,
				fmt.Sprintf("%s-ev-%d", runID, i), runID, org, old); err != nil {
				t.Fatalf("seed run_events %s: %v", org, err)
			}
		}
		for i := range 3 {
			if _, err := pool.Exec(ctx, `INSERT INTO audit_logs (id, org_id, user_id, action, created_at)
				VALUES ($1, $2, 'u-1', 'workflow.saved', $3)`,
				fmt.Sprintf("%s-aud-%d", org, i), org, old); err != nil {
				t.Fatalf("seed audit_logs %s: %v", org, err)
			}
			if _, err := pool.Exec(ctx, `INSERT INTO usage_events (id, org_id, metric, quantity, created_at)
				VALUES ($1, $2, 'llm.completion', 1, $3)`,
				fmt.Sprintf("%s-use-%d", org, i), org, old); err != nil {
				t.Fatalf("seed usage_events %s: %v", org, err)
			}
		}
		for _, cfg := range []struct {
			key, val, typ string
		}{
			{"retention.runEventsDays", "30", "number"},
			{"retention.auditLogsDays", "30", "number"},
			{"retention.usageEventsDays", "30", "number"},
			{"retention.runsDays", "30", "number"},
		} {
			if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
				VALUES ($1, $2, $3, $4::jsonb, 'retention', 'test', $5)`,
				org+"-"+cfg.key, org, cfg.key, cfg.val, cfg.typ); err != nil {
				t.Fatalf("seed config %s/%s: %v", org, cfg.key, err)
			}
		}
	}
	if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
		VALUES ($1, $2, 'retention.archiveRunEvents', 'true'::jsonb, 'retention', 'test', 'boolean')`,
		org2+"-archive", org2); err != nil {
		t.Fatalf("seed org2 archive flag: %v", err)
	}

	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "noop")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", "")
	t.Setenv("JANUSLY_OBJECT_STORE_BUCKET", "")
	t.Setenv("JANUSLY_RETENTION_ARCHIVE_RUN_EVENTS", "")

	runEventsFailuresBefore := testutil.ToFloat64(metricRetentionFailures.WithLabelValues("run_events"))
	usageFailuresBefore := testutil.ToFloat64(metricRetentionFailures.WithLabelValues("usage_events"))

	results, err := eng.ProcessDataRetentionSweep(ctx, 3, 10)
	if err == nil || !errors.Is(err, errArchiveObjectStoreUnconfigured) {
		t.Fatalf("expected unconfigured object store error, got %v", err)
	}
	if !strings.Contains(err.Error(), org2+"/run_events") {
		t.Fatalf("combined error must identify failing org/table, got %v", err)
	}
	if strings.Contains(err.Error(), org1) || strings.Contains(err.Error(), org3) {
		t.Fatalf("combined error must only report org2 failure, got %v", err)
	}

	count := func(query string, arg string) int {
		var n int
		if err := pool.QueryRow(ctx, query, arg).Scan(&n); err != nil {
			t.Fatalf("count %q: %v", query, err)
		}
		return n
	}

	// org1 and org3 purged all their expired rows normally.
	for _, org := range []string{org1, org3} {
		if got := count(`SELECT count(*) FROM run_events WHERE run_id = $1`, "run-"+org); got != 0 {
			t.Fatalf("%s run_events must purge: %d left", org, got)
		}
		if got := count(`SELECT count(*) FROM audit_logs WHERE org_id = $1`, org); got != 0 {
			t.Fatalf("%s audit_logs must purge: %d left", org, got)
		}
		if got := count(`SELECT count(*) FROM usage_events WHERE org_id = $1`, org); got != 0 {
			t.Fatalf("%s usage_events must purge: %d left", org, got)
		}
		if got := count(`SELECT count(*) FROM runs WHERE org_id = $1`, org); got != 0 {
			t.Fatalf("%s runs must purge: %d left", org, got)
		}
		if r := results[org+"/run_events"]; r.RowsDeleted != 8 || r.Error != "" {
			t.Fatalf("%s/run_events result unexpected: %+v", org, r)
		}
	}

	// org2 kept its unarchived run_events and their owning run, while its
	// independent tables (audit_logs, usage_events) still purged.
	if got := count(`SELECT count(*) FROM run_events WHERE run_id = $1`, "run-"+org2); got != 8 {
		t.Fatalf("org2 run_events must not be deleted without archival: %d left", got)
	}
	if got := count(`SELECT count(*) FROM runs WHERE org_id = $1`, org2); got != 1 {
		t.Fatalf("org2 run with unarchived events must be preserved: %d left", got)
	}
	if got := count(`SELECT count(*) FROM audit_logs WHERE org_id = $1`, org2); got != 0 {
		t.Fatalf("org2 audit_logs must still purge: %d left", got)
	}
	if got := count(`SELECT count(*) FROM usage_events WHERE org_id = $1`, org2); got != 0 {
		t.Fatalf("org2 usage_events must still purge: %d left", got)
	}
	if r := results[org2+"/run_events"]; r.RowsDeleted != 0 || r.Error == "" {
		t.Fatalf("org2/run_events must record the error with zero deletions: %+v", r)
	}
	if r := results[org2+"/usage_events"]; r.RowsDeleted != 3 || r.Error != "" {
		t.Fatalf("org2/usage_events result unexpected: %+v", r)
	}

	// Failure metrics reflect only the failed table and org.
	if got := testutil.ToFloat64(metricRetentionFailures.WithLabelValues("run_events")); got != runEventsFailuresBefore+1 {
		t.Fatalf("run_events failures = %v, want %v", got, runEventsFailuresBefore+1)
	}
	if got := testutil.ToFloat64(metricRetentionFailures.WithLabelValues("usage_events")); got != usageFailuresBefore {
		t.Fatalf("usage_events failures changed: %v -> %v", usageFailuresBefore, got)
	}
	if got := testutil.ToFloat64(metricRetentionOrgsSkipped); got != 1 {
		t.Fatalf("orgs skipped gauge = %v, want 1", got)
	}

	// runDataRetention logs the unconfigured-object-store warning once per pass
	// without Error logs or a failed pass, so the sweep-stall alerts stay quiet.
	handler := &captureLogHandler{}
	if err := eng.runDataRetention(ctx, slog.New(handler)); err != nil {
		t.Fatalf("an unconfigured archive alone must not fail the pass, got %v", err)
	}
	warnings := 0
	errorLogs := 0
	for _, rec := range handler.records {
		if rec.Level == slog.LevelWarn && strings.Contains(rec.Message, "object store is noop") {
			warnings++
		}
		if rec.Level == slog.LevelError {
			errorLogs++
		}
	}
	if warnings != 1 {
		t.Fatalf("expected exactly 1 noop-archive warning per pass, got %d", warnings)
	}
	if errorLogs != 0 {
		t.Fatalf("expected 0 Error logs when only noop archival skipped, got %d", errorLogs)
	}

	// A real table failure still fails the pass next to the tolerated one.
	originalTables := dataRetentionTables
	t.Cleanup(func() { dataRetentionTables = originalTables })
	boom := errors.New("boom")
	dataRetentionTables = append(slices.Clone(originalTables), dataRetentionTable{
		name: "usage_events", configKey: "retention.usageEventsDays",
		deleteFn: func(context.Context, *store.Queries, string, time.Time, int32, orgRetention) (int64, error) {
			return 0, boom
		},
	})
	if err := eng.runDataRetention(ctx, slog.New(&captureLogHandler{})); !errors.Is(err, boom) {
		t.Fatalf("a real table failure must fail the pass, got %v", err)
	}
	dataRetentionTables = originalTables

	// Canceled context must propagate context.Canceled instead of returning nil.
	canceledCtx, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := eng.ProcessDataRetentionSweep(canceledCtx, 3, 10); !errors.Is(err, context.Canceled) {
		t.Fatalf("canceled sweep must return context.Canceled, got %v", err)
	}
}
