//go:build integration

package engine

import (
	"context"
	"fmt"
	"os"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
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

func TestRecoveryFeedbackRetentionSweep(t *testing.T) {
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
	narrowOrg := fmt.Sprintf("org-rf-narrow-%d", stamp)
	wideOrg := fmt.Sprintf("org-rf-wide-%d", stamp)
	now := time.Now().UTC()
	old := now.AddDate(0, 0, -40)
	fresh := now.AddDate(0, 0, -5)
	activeHold := now.AddDate(0, 0, 30)
	lapsedHold := now.Add(-time.Hour)

	setWindow := func(org string, days int) {
		if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
			VALUES ($1, $2, 'retention.recoveryFeedbackDays', $3, 'retention', 'test', 'number')`,
			org+"-rf-days", org, fmt.Sprint(days)); err != nil {
			t.Fatalf("set window: %v", err)
		}
	}
	t.Cleanup(func() {
		for _, org := range []string{narrowOrg, wideOrg} {
			_, _ = pool.Exec(ctx, `DELETE FROM recovery_feedback WHERE org_id = $1`, org)
			_, _ = pool.Exec(ctx, `DELETE FROM recovery_feedback_health WHERE org_id = $1`, org)
			_, _ = pool.Exec(ctx, `DELETE FROM org_configs WHERE org_id = $1`, org)
		}
	})
	setWindow(narrowOrg, 30)
	setWindow(wideOrg, 60)

	seedFeedback := func(org, id string, at time.Time, hold *time.Time) {
		if _, err := pool.Exec(ctx, `INSERT INTO recovery_feedback
			(id, org_id, dead_letter_id, workflow_id, suggestion_mode, approach_label, accepted, created_at, hold_until)
			VALUES ($1, $2, $3, 'wf-rf', 'heuristic', 'retry_step', true, $4, $5)`,
			org+"-"+id, org, "dlq-"+id, at, hold); err != nil {
			t.Fatalf("seed recovery_feedback %s: %v", id, err)
		}
	}
	// Narrow org has ONLY recovery_feedback rows (no runs, audit, or usage rows)
	// so the test also verifies ListOrgsWithRetainableData discovery.
	for i := range 5 {
		seedFeedback(narrowOrg, fmt.Sprintf("old-%d", i), old, nil)
	}
	seedFeedback(narrowOrg, "lapsed-hold", old, &lapsedHold)
	seedFeedback(narrowOrg, "active-hold", old, &activeHold)
	seedFeedback(narrowOrg, "fresh-0", fresh, nil)
	seedFeedback(narrowOrg, "fresh-1", fresh, nil)
	seedFeedback(wideOrg, "old-0", old, nil)

	healthID := narrowOrg + "-health"
	if _, err := pool.Exec(ctx, `INSERT INTO recovery_feedback_health
		(id, org_id, workflow_id, approach_label, feedback_last_seen, accepted_fix_last_seen)
		VALUES ($1, $2, 'wf-rf', 'retry_step', $3, $3)`,
		healthID, narrowOrg, old); err != nil {
		t.Fatalf("seed recovery_feedback_health: %v", err)
	}

	// 6 eligible rows with batchSize=2 and maxBatches=2: first pass deletes 4 and caps.
	first, err := eng.ProcessDataRetentionSweep(ctx, 2, 2)
	if err != nil {
		t.Fatalf("capped sweep: %v", err)
	}
	if got := first[narrowOrg+"/recovery_feedback"]; got.RowsDeleted != 4 || !got.CappedByMaxBatches {
		t.Fatalf("first feedback sweep = %+v, want RowsDeleted=4 CappedByMaxBatches=true", got)
	}

	second, err := eng.ProcessDataRetentionSweep(ctx, 2, 0)
	if err != nil {
		t.Fatalf("drain sweep: %v", err)
	}
	if got := second[narrowOrg+"/recovery_feedback"]; got.RowsDeleted != 2 || got.CappedByMaxBatches {
		t.Fatalf("second feedback sweep = %+v, want RowsDeleted=2 CappedByMaxBatches=false", got)
	}

	remaining := map[string]bool{}
	rows, err := pool.Query(ctx, `SELECT id FROM recovery_feedback WHERE org_id = $1`, narrowOrg)
	if err != nil {
		t.Fatalf("query remaining: %v", err)
	}
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			rows.Close()
			t.Fatalf("scan remaining recovery_feedback: %v", err)
		}
		remaining[id] = true
	}
	if err := rows.Err(); err != nil {
		rows.Close()
		t.Fatalf("iterate remaining recovery_feedback: %v", err)
	}
	rows.Close()
	if len(remaining) != 3 || !remaining[narrowOrg+"-active-hold"] || !remaining[narrowOrg+"-fresh-0"] || !remaining[narrowOrg+"-fresh-1"] {
		t.Fatalf("unexpected narrowOrg survivors: %v", remaining)
	}

	var healthCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM recovery_feedback_health WHERE id = $1`, healthID).Scan(&healthCount); err != nil {
		t.Fatalf("query recovery_feedback_health: %v", err)
	}
	if healthCount != 1 {
		t.Fatalf("recovery_feedback_health aggregate must persist after raw feedback purge, got %d", healthCount)
	}

	var wideCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM recovery_feedback WHERE org_id = $1`, wideOrg).Scan(&wideCount); err != nil {
		t.Fatalf("query wideOrg: %v", err)
	}
	if wideCount != 1 {
		t.Fatalf("wideOrg row inside 60-day window must be kept, got %d", wideCount)
	}
}

func TestMemoryEntriesRetentionSweep(t *testing.T) {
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
	mainOrg := fmt.Sprintf("org-mem-main-%d", stamp)
	ttlOnlyOrg := fmt.Sprintf("org-mem-ttl-%d", stamp)
	wideOrg := fmt.Sprintf("org-mem-wide-%d", stamp)
	now := time.Now().UTC()
	old := now.AddDate(0, 0, -40)
	fresh := now.AddDate(0, 0, -2)
	recent := now.Add(-time.Hour)
	futureTTL := now.AddDate(0, 0, 60)
	expiredTTL := now.Add(-10 * time.Minute)
	activeHold := now.AddDate(0, 0, 30)
	lapsedHold := now.Add(-time.Hour)

	setWindow := func(org string, days int) {
		if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
			VALUES ($1, $2, 'retention.memoryEntriesDays', $3, 'retention', 'test', 'number')`,
			org+"-mem-days", org, fmt.Sprint(days)); err != nil {
			t.Fatalf("set window: %v", err)
		}
	}
	t.Cleanup(func() {
		for _, org := range []string{mainOrg, ttlOnlyOrg, wideOrg} {
			_, _ = pool.Exec(ctx, `DELETE FROM memory_entries WHERE org_id = $1`, org)
			_, _ = pool.Exec(ctx, `DELETE FROM org_configs WHERE org_id = $1`, org)
		}
	})
	setWindow(mainOrg, 30)
	setWindow(wideOrg, 60)

	seedMemory := func(org, id string, createdAt, retainUntil time.Time, hold *time.Time) {
		if _, err := pool.Exec(ctx, `INSERT INTO memory_entries
			(id, org_id, kind, content, embedding, embedding_provider, embedding_model, embedding_dimension, created_at, retain_until, hold_until)
			VALUES ($1, $2, 'workflow_vector', 'entry',
				(SELECT ('[1' || repeat(',0', 1023) || ']')::vector),
				'ollama', 'bge-m3', 1024, $3, $4, $5)`,
			org+"-"+id, org, createdAt, retainUntil, hold); err != nil {
			t.Fatalf("seed memory_entries %s: %v", id, err)
		}
	}

	// mainOrg has ONLY memory_entries rows: tests age cutoff, retain_until
	// expiry on recent rows, lapsed holds, active holds on both paths, and
	// fresh surviving rows.
	seedMemory(mainOrg, "old-future-ttl", old, futureTTL, nil)
	seedMemory(mainOrg, "recent-expired-ttl", recent, expiredTTL, nil)
	seedMemory(mainOrg, "old-lapsed-hold", old, futureTTL, &lapsedHold)
	seedMemory(mainOrg, "old-active-hold", old, futureTTL, &activeHold)
	seedMemory(mainOrg, "expired-ttl-active-hold", recent, expiredTTL, &activeHold)
	seedMemory(mainOrg, "fresh-future-ttl", fresh, futureTTL, nil)

	// ttlOnlyOrg has ONLY a single 1-hour-old row whose retain_until elapsed,
	// proving org discovery does not wait for the 7-day created_at floor.
	seedMemory(ttlOnlyOrg, "recent-expired-ttl", recent, expiredTTL, nil)

	// wideOrg keeps its 40-day-old row inside its 60-day window.
	seedMemory(wideOrg, "in-window", old, futureTTL, nil)

	results, err := eng.ProcessDataRetentionSweep(ctx, 2, 10)
	if err != nil {
		t.Fatalf("memory retention sweep: %v", err)
	}
	if got := results[mainOrg+"/memory_entries"]; got.RowsDeleted != 3 || got.CappedByMaxBatches {
		t.Fatalf("mainOrg memory sweep = %+v, want RowsDeleted=3 CappedByMaxBatches=false", got)
	}
	if got := results[ttlOnlyOrg+"/memory_entries"]; got.RowsDeleted != 1 || got.CappedByMaxBatches {
		t.Fatalf("ttlOnlyOrg memory sweep = %+v, want RowsDeleted=1 CappedByMaxBatches=false", got)
	}

	remaining := map[string]bool{}
	rows, err := pool.Query(ctx, `SELECT id FROM memory_entries WHERE org_id = $1`, mainOrg)
	if err != nil {
		t.Fatalf("query mainOrg remaining: %v", err)
	}
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			rows.Close()
			t.Fatalf("scan remaining memory_entries: %v", err)
		}
		remaining[id] = true
	}
	if err := rows.Err(); err != nil {
		rows.Close()
		t.Fatalf("iterate remaining memory_entries: %v", err)
	}
	rows.Close()
	if len(remaining) != 3 ||
		!remaining[mainOrg+"-old-active-hold"] ||
		!remaining[mainOrg+"-expired-ttl-active-hold"] ||
		!remaining[mainOrg+"-fresh-future-ttl"] {
		t.Fatalf("unexpected mainOrg memory survivors: %v", remaining)
	}

	var ttlOnlyCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM memory_entries WHERE org_id = $1`, ttlOnlyOrg).Scan(&ttlOnlyCount); err != nil {
		t.Fatalf("query ttlOnlyOrg: %v", err)
	}
	if ttlOnlyCount != 0 {
		t.Fatalf("ttlOnlyOrg expired memory entry must be purged, got %d remaining", ttlOnlyCount)
	}

	var wideCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM memory_entries WHERE org_id = $1`, wideOrg).Scan(&wideCount); err != nil {
		t.Fatalf("query wideOrg: %v", err)
	}
	if wideCount != 1 {
		t.Fatalf("wideOrg row inside 60-day window must be kept, got %d", wideCount)
	}
}
