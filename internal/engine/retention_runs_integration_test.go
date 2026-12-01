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

func TestRunRetentionPurgesExpiredTerminalRunsAndProtectsActiveOrHeld(t *testing.T) {
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	ctx := context.Background()
	pool, err := pgxpool.New(ctx, dsn)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()

	eng := New(pool)
	org := fmt.Sprintf("org-runs-ret-%d", time.Now().UnixNano())
	old := time.Now().UTC().AddDate(0, 0, -45)
	fresh := time.Now().UTC().AddDate(0, 0, -2)

	if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
		VALUES ($1, $2, 'retention.runsDays', '30', 'retention', 'test', 'number')`, org+"-runs-days", org); err != nil {
		t.Fatal(err)
	}

	seedRun := func(id, status string, at time.Time) {
		if _, err := pool.Exec(ctx, `INSERT INTO runs (id, org_id, status, input_json, workflow_version_id, created_at)
			VALUES ($1, $2, $3, '{}', 'wv-ret', $4)`, id, org, status, at); err != nil {
			t.Fatalf("seed run %s: %v", id, err)
		}
		if _, err := pool.Exec(ctx, `INSERT INTO run_nodes (id, run_id, org_id, node_id, status)
			VALUES ($1, $2, $3, 'n1', $4)`, id+"-node", id, org, status); err != nil {
			t.Fatalf("seed run_node %s: %v", id, err)
		}
		if _, err := pool.Exec(ctx, `INSERT INTO run_event_sequences (run_id, last_seq) VALUES ($1, 1)`, id); err != nil {
			t.Fatalf("seed seq %s: %v", id, err)
		}
		if _, err := pool.Exec(ctx, `INSERT INTO run_start_idempotency (org_id, idempotency_key, run_id, created_at)
			VALUES ($1, $2, $3, $4)`, org, "idem-"+id, id, at); err != nil {
			t.Fatalf("seed idem %s: %v", id, err)
		}
	}

	expiredID := org + "-expired"
	timedOutID := org + "-timed-out"
	runningID := org + "-running"
	freshID := org + "-fresh"
	dlqID := org + "-dlq"
	heldID := org + "-held"
	parentID := org + "-parent"
	childID := org + "-child"

	seedRun(expiredID, "succeeded", old)
	seedRun(timedOutID, "timed_out", old)
	seedRun(runningID, "running", old)
	seedRun(freshID, "succeeded", fresh)
	seedRun(dlqID, "failed", old)
	seedRun(heldID, "succeeded", old)
	seedRun(parentID, "succeeded", old)
	seedRun(childID, "succeeded", fresh)
	if _, err := pool.Exec(ctx, `UPDATE runs SET parent_run_id = $1 WHERE id = $2`, parentID, childID); err != nil {
		t.Fatal(err)
	}

	if _, err := pool.Exec(ctx, `INSERT INTO dead_letters (id, org_id, run_id, node_id, workflow_json, node_json, error_json, status, created_at)
		VALUES ($1, $2, $3, 'n1', '{}', '{}', '{"message":"err"}', 'open', $4)`, org+"-open-dlq", org, dlqID, old); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO run_events (id, run_id, org_id, type, payload, created_at, hold_until)
		VALUES ($1, $2, $3, 'run.completed', '{}', $4, $5)`, org+"-held-ev", heldID, org, old, time.Now().UTC().Add(24*time.Hour)); err != nil {
		t.Fatal(err)
	}
	orphanTriggerID := org + "-orphan-trigger"
	if _, err := pool.Exec(ctx, `INSERT INTO trigger_events (id, org_id, trigger_type, workflow_version_id, node_id, status, payload_json, created_at)
		VALUES ($1, $2, 'webhook', 'wv-ret', 'n1', 'skipped', '{}', $3)`, orphanTriggerID, org, old); err != nil {
		t.Fatal(err)
	}
	bufferedTriggerID := org + "-buffered-trigger"
	if _, err := pool.Exec(ctx, `INSERT INTO trigger_events (id, org_id, trigger_type, workflow_version_id, node_id, status, payload_json, created_at)
		VALUES ($1, $2, 'webhook', 'wv-ret', 'n1', 'buffered', '{}', $3)`, bufferedTriggerID, org, old); err != nil {
		t.Fatal(err)
	}

	results, err := eng.ProcessDataRetentionSweep(ctx, 100, 10)
	if err != nil {
		t.Fatalf("sweep: %v", err)
	}
	if results[org+"/runs"].RowsDeleted != 2 {
		t.Fatalf("expected 2 expired runs deleted (succeeded + timed_out), got %+v", results[org+"/runs"])
	}
	if results[org+"/trigger_events"].RowsDeleted != 1 {
		t.Fatalf("expected 1 skipped orphan trigger event deleted, got %+v", results[org+"/trigger_events"])
	}

	exists := func(table, col, val string) bool {
		var count int
		if err := pool.QueryRow(ctx, fmt.Sprintf("SELECT count(*) FROM %s WHERE %s = $1", table, col), val).Scan(&count); err != nil {
			t.Fatal(err)
		}
		return count > 0
	}
	if exists("runs", "id", expiredID) || exists("runs", "id", timedOutID) ||
		exists("run_nodes", "run_id", expiredID) ||
		exists("run_event_sequences", "run_id", expiredID) || exists("run_start_idempotency", "run_id", expiredID) {
		t.Fatal("expired terminal runs and their child rows must be deleted")
	}
	if exists("trigger_events", "id", orphanTriggerID) {
		t.Fatal("expired orphan trigger event must be deleted")
	}
	if !exists("trigger_events", "id", bufferedTriggerID) {
		t.Fatal("buffered trigger event awaiting backfill must be preserved")
	}
	for _, keep := range []string{runningID, freshID, dlqID, heldID, parentID, childID} {
		if !exists("runs", "id", keep) {
			t.Fatalf("run %s must be preserved by retention sweep", keep)
		}
	}
}
