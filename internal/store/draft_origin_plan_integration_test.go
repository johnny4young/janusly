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

// The session-draft lookup must imply the partial index's predicate, or the
// index that arbitrates the insert can never serve the read that follows it.
func TestDraftOriginLookupCanUseItsIndex(t *testing.T) {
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
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin: %v", err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	// Without the competing org-prefix indexes only the partial index can
	// avoid a sequential scan; the drops roll back with the transaction.
	for _, stmt := range []string{
		"SET LOCAL enable_seqscan = off",
		"DROP INDEX workflow_drafts_org_created_idx",
		"DROP INDEX workflow_drafts_digest_idx",
		"PREPARE draft_origin_probe AS " + getWorkflowDraftByOrigin,
	} {
		if _, err := tx.Exec(ctx, stmt); err != nil {
			t.Fatalf("%s: %v", stmt, err)
		}
	}
	var planJSON []byte
	if err := tx.QueryRow(ctx, "EXPLAIN (FORMAT JSON) EXECUTE draft_origin_probe('org-x', 'user-x', 'session-x')").Scan(&planJSON); err != nil {
		t.Fatalf("explain: %v", err)
	}
	var parsed []map[string]any
	if err := json.Unmarshal(planJSON, &parsed); err != nil {
		t.Fatalf("plan json: %v", err)
	}
	var indexes []string
	walkPlan(parsed[0]["Plan"].(map[string]any), func(node map[string]any) {
		if name, _ := node["Index Name"].(string); name != "" {
			indexes = append(indexes, name)
		}
	})
	if !slices.Contains(indexes, "workflow_drafts_origin_session_idx") {
		t.Fatalf("GetWorkflowDraftByOrigin cannot use workflow_drafts_origin_session_idx: %s", planJSON)
	}
}
