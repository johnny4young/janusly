//go:build integration

package engine

import (
	"context"
	"strings"
	"testing"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/orgcatalog"
	"github.com/johnny4young/janusly/internal/store"
)

const catalogEdgeDoc = `{"nodes":[
	{"id":"start","type":"noop","config":{}},
	{"id":"tier1","type":"noop","config":{}}
],"edges":[
	{"from":"start","to":"tier1","condition":"catalog(\"service\", context.input.service, \"tier\") === \"tier-1\""}
]}`

// startCatalogEdgeRun returns the claim of doc's start node, for an org whose
// payments service is tier-1.
func startCatalogEdgeRun(t *testing.T, ctx context.Context, pool *pgxpool.Pool, eng *Engine, org, doc string) ClaimedNode {
	t.Helper()
	seedPaymentsTier(t, ctx, pool, org)
	runID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: mustParse(t, doc), Input: map[string]any{"service": "payments"},
	})
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	claim := ClaimedNode{RunID: runID, NodeID: "start", Attempt: 1, OrgID: org}
	if err := pool.QueryRow(ctx, `UPDATE run_nodes SET status = 'running', attempts = 1
		WHERE run_id = $1 AND node_id = 'start' RETURNING id, queue_publication_generation`, runID).Scan(&claim.RowID, &claim.generation); err != nil {
		t.Fatalf("claim: %v", err)
	}
	return claim
}

func seedPaymentsTier(t *testing.T, ctx context.Context, pool *pgxpool.Pool, org string) {
	t.Helper()
	q := store.New(pool)
	if _, err := orgcatalog.UpsertType(ctx, q, org, uuid.NewString, orgcatalog.UpsertTypeInput{Slug: "service", Name: "Service"}); err != nil {
		t.Fatalf("seed type: %v", err)
	}
	if _, err := orgcatalog.SyncEntries(ctx, q, org, uuid.NewString, orgcatalog.SyncInput{
		TypeSlug: "service", Source: "git",
		Entries: []orgcatalog.SyncEntryInput{{ExternalKey: "payments", Name: "Payments", Attributes: map[string]any{"tier": "tier-1"}}},
	}); err != nil {
		t.Fatalf("seed entry: %v", err)
	}
}

func nodeStatus(t *testing.T, ctx context.Context, pool *pgxpool.Pool, runID, nodeID string) string {
	t.Helper()
	var status string
	if err := pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = $2`, runID, nodeID).Scan(&status); err != nil {
		t.Fatalf("node status: %v", err)
	}
	return status
}

// A completion already holds a pool connection: an edge lookup that needed a
// second one would starve under load and skip the branch.
func TestCatalogEdgeLookupNeedsNoSecondConnection(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	claim := startCatalogEdgeRun(t, ctx, pool, eng, org, catalogEdgeDoc)

	cfg := pool.Config()
	cfg.MaxConns = 1
	single, err := pgxpool.NewWithConfig(ctx, cfg)
	if err != nil {
		t.Fatalf("pool: %v", err)
	}
	t.Cleanup(single.Close)
	if err := New(single).CompleteNode(ctx, claim, map[string]any{}); err != nil {
		t.Fatalf("complete: %v", err)
	}
	if got := nodeStatus(t, ctx, pool, claim.RunID, "tier1"); got != "queued" {
		t.Fatalf("tier1 = %q, want queued", got)
	}
}

// An outage is not a false condition: the completion rolls back for retry
// instead of committing a skipped branch.
func TestCatalogEdgeLookupOutageRollsBackCompletion(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	claim := startCatalogEdgeRun(t, ctx, pool, eng, org, catalogEdgeDoc)

	healthy := eng.wrapTx
	eng.wrapTx = func(tx store.DBTX) store.DBTX {
		return &statementHookTx{DBTX: tx, name: "GetCatalogEntryByKey", fail: true}
	}
	if err := eng.CompleteNode(ctx, claim, map[string]any{}); err == nil {
		t.Fatal("completion must fail while the catalog is unavailable")
	}
	if start, tier1 := nodeStatus(t, ctx, pool, claim.RunID, "start"), nodeStatus(t, ctx, pool, claim.RunID, "tier1"); start != "running" || tier1 != "pending" {
		t.Fatalf("after outage start=%q tier1=%q, want running/pending", start, tier1)
	}

	eng.wrapTx = healthy
	if err := eng.CompleteNode(ctx, claim, map[string]any{}); err != nil {
		t.Fatalf("retry: %v", err)
	}
	if got := nodeStatus(t, ctx, pool, claim.RunID, "tier1"); got != "queued" {
		t.Fatalf("tier1 = %q after retry, want queued", got)
	}
}

// A catalog sync between two reads of one scan must not turn both branches off.
func TestCatalogEdgesOfOneScanAgree(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	claim := startCatalogEdgeRun(t, ctx, pool, eng, org, `{"nodes":[
		{"id":"start","type":"noop","config":{}},{"id":"low","type":"noop","config":{}},{"id":"high","type":"noop","config":{}}
	],"edges":[
		{"from":"start","to":"low","condition":"catalog(\"service\", \"payments\", \"tier\") !== \"tier-1\""},
		{"from":"start","to":"high","condition":"catalog(\"service\", \"payments\", \"tier\") === \"tier-1\""}
	]}`)
	eng.wrapTx = func(tx store.DBTX) store.DBTX {
		hook := &statementHookTx{DBTX: tx, name: "GetCatalogEntryByKey"}
		hook.before = func() {
			hook.before = func() {
				if _, err := pool.Exec(ctx, `UPDATE catalog_entries SET attributes_json = '{"tier":"tier-2"}' WHERE org_id = $1`, org); err != nil {
					t.Errorf("sync: %v", err)
				}
			}
		}
		return hook
	}
	if err := eng.CompleteNode(ctx, claim, map[string]any{}); err != nil {
		t.Fatalf("complete: %v", err)
	}
	if low, high := nodeStatus(t, ctx, pool, claim.RunID, "low"), nodeStatus(t, ctx, pool, claim.RunID, "high"); low != "skipped" || high != "queued" {
		t.Fatalf("low=%q high=%q, want skipped/queued", low, high)
	}
}

// The dispatcher tells the loop which calls the author wrote, so a call carried
// by run input stays inert.
func TestLoopMappingRunsAuthoredCatalogCallsOnly(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	seedPaymentsTier(t, ctx, pool, org)
	call := `{{catalog("service", "payments", "tier")}}`
	runID, err := eng.StartRun(ctx, StartInput{
		OrgID: org,
		Workflow: mustParse(t, `{"nodes":[{"id":"each","type":"loop","config":{
			"items":[{"service":"payments"}],
			"mapping":{"tier":"{{catalog(\"service\", item.service, \"tier\")}}","note":"{{context.input.note}}#{{index}}"}
		}}],"edges":[]}`),
		Input: map[string]any{"note": call},
	})
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	runDispatcherToTerminal(t, eng, pool, runID, "succeeded")
	var tier, note string
	if err := pool.QueryRow(ctx, `SELECT state_json #>> '{output,items,0,tier}', state_json #>> '{output,items,0,note}'
		FROM run_nodes WHERE run_id = $1 AND node_id = 'each'`, runID).Scan(&tier, &note); err != nil {
		t.Fatalf("loop output: %v", err)
	}
	if tier != "tier-1" || note != "#0" {
		t.Fatalf("tier=%q note=%q, want tier-1 and #0", tier, note)
	}
}

// Run data rendered into a condition stays one literal: a call in it is text,
// so it never reads the catalog or flips the branch.
func TestTemplatedConditionNeverReadsTheCatalog(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	seedPaymentsTier(t, ctx, pool, org)
	for _, tc := range []struct{ value, status, result string }{
		{`" === "z" || catalog("service", "payments", "tier") === "tier-1" || "`, "succeeded", "false"},
		{`" === "z" || catalog("service", "missing", "tier") === null || "`, "succeeded", "false"},
		{`" === "z" || coalesce(catalog("service", "missing"), "x") === "x" || "`, "succeeded", "false"},
		{`" === "z" || catalog("service", context.input.none) === null || "`, "succeeded", "false"},
		{`say catalog("a", "b")`, "succeeded", "false"},
		{"a", "succeeded", "true"},
		{"b", "succeeded", "false"},
	} {
		runID, err := eng.StartRun(ctx, StartInput{
			OrgID: org, Input: map[string]any{"v": tc.value},
			Workflow: mustParse(t, `{"nodes":[{"id":"gate","type":"condition","config":{"expression":"\"{{context.input.v}}\" === \"a\""}}],"edges":[]}`),
		})
		if err != nil {
			t.Fatalf("start: %v", err)
		}
		runDispatcherToTerminal(t, eng, pool, runID, tc.status)
		var result, message string
		if err := pool.QueryRow(ctx, `SELECT coalesce(state_json #>> '{output,result}', ''), coalesce(error_json ->> 'message', '')
			FROM run_nodes WHERE run_id = $1`, runID).Scan(&result, &message); err != nil {
			t.Fatalf("gate: %v", err)
		}
		if result != tc.result || (tc.status == "failed") != strings.Contains(message, "catalog()") {
			t.Fatalf("%s: result %q, error %q", tc.value, result, message)
		}
	}
}
