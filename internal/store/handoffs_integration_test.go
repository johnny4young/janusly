//go:build integration

package store

import (
	"context"
	"encoding/json"
	"os"
	"slices"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"
)

// The inbox reads one organization's open handoffs and the day's answers
// through their own indexes, and an answer always records who, what and the outcome.
func TestHandoffsUseTheOrganizationIndexes(t *testing.T) {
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
	defer func() { _, _ = pool.Exec(ctx, `ANALYZE handoffs`) }()
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	for _, seed := range []string{
		`INSERT INTO handoffs (id, org_id, kind, from_actor, requested_by, question, context, context_digest,
		   status, answered_by, answer, answered_at, outcome, created_at)
		 SELECT 'plan-h-' || g, 'plan-org-' || (g % 200), 'authoring_question', 'ai:janusly', 'u', 'Which one?', '{}', 'd-' || g,
		   CASE WHEN g % 20 = 0 THEN 'open' ELSE 'answered' END,
		   CASE WHEN g % 20 = 0 THEN NULL ELSE 'v' END, CASE WHEN g % 20 = 0 THEN NULL ELSE 'a' END,
		   CASE WHEN g % 20 = 0 THEN NULL ELSE now() - make_interval(secs => g * 10) END,
		   CASE WHEN g % 20 = 0 THEN NULL ELSE '{"kind":"handoff","handoffId":"x"}'::jsonb END, now() - make_interval(secs => g)
		 FROM generate_series(1, 20000) g`,
		`ANALYZE handoffs`,
		`PREPARE open_plan AS ` + listOpenHandoffsForOrg,
	} {
		if _, err := tx.Exec(ctx, seed); err != nil {
			t.Fatalf("seed: %v", err)
		}
	}
	plan := func(query string, args ...any) []string {
		t.Helper()
		var raw []byte
		if err := tx.QueryRow(ctx, query, args...).Scan(&raw); err != nil {
			t.Fatalf("explain: %v", err)
		}
		var parsed []map[string]any
		if err := json.Unmarshal(raw, &parsed); err != nil {
			t.Fatal(err)
		}
		var indexes []string
		walkPlan(parsed[0]["Plan"].(map[string]any), func(node map[string]any) {
			if name, _ := node["Index Name"].(string); name != "" {
				indexes = append(indexes, name)
			}
		})
		return indexes
	}
	if indexes := plan(`EXPLAIN (FORMAT JSON) EXECUTE open_plan('plan-org-7')`); !slices.Contains(indexes, "handoffs_org_open_idx") {
		t.Fatalf("open handoffs do not use the organization index: %v", indexes)
	}
	if indexes := plan(`EXPLAIN (FORMAT JSON) SELECT count(*) FROM handoffs WHERE org_id = 'plan-org-7' AND answered_at >= now() - interval '1 day'`); !slices.Contains(indexes, "handoffs_org_answered_idx") {
		t.Fatalf("answered handoffs do not use the organization index: %v", indexes)
	}

	_, err = tx.Exec(ctx, `UPDATE handoffs SET status = 'answered', answered_by = 'v', answer = 'a', answered_at = now() WHERE id = 'plan-h-20'`)
	if err == nil {
		t.Fatal("an answer without its outcome must be refused")
	}
}
