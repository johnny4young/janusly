//go:build integration

package memory

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func testPool(t *testing.T) *pgxpool.Pool {
	t.Helper()
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	pool, err := pgxpool.New(context.Background(), dsn)
	if err != nil {
		t.Fatalf("pool: %v", err)
	}
	t.Cleanup(pool.Close)
	return pool
}

func fakeOllama(t *testing.T) *httptest.Server {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			Prompt string `json:"prompt"`
		}
		_ = json.NewDecoder(r.Body).Decode(&body)
		// A deterministic 1024-dim embedding derived from the prompt so
		// similarity ordering is testable: same text → same vector.
		vector := make([]float64, 1024)
		for i, ch := range body.Prompt {
			vector[i%1024] += float64(ch%23) / 23
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"embedding": vector})
	}))
	t.Cleanup(server.Close)
	return server
}

// The two-flag consent + never-throw ladder: consent off is byte-equal to
// today (no rows), a dead Ollama degrades silently, and consented
// commit/recall round-trips with runId attribution on the usage rows.
func TestMemoryConsentAndRecall(t *testing.T) {
	// The org-config embedding URL points at a loopback fixture, which the
	// tenant-URL SSRF policy refuses without the documented dev escape hatch.
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	pool := testPool(t)
	ctx := context.Background()
	org := fmt.Sprintf("org-mem-%d", time.Now().UnixNano())

	countEntries := func() int {
		var n int
		_ = pool.QueryRow(ctx, `SELECT count(*) FROM memory_entries WHERE org_id = $1`, org).Scan(&n)
		return n
	}

	// 1. Consent OFF (default): commit refuses, recall empties, no rows.
	t.Setenv("JANUSLY_MEMORY_ENABLED", "")
	if result := Commit(ctx, pool, CommitInput{OrgID: org, Kind: "workflow_vector", Content: "x"}); result.OK || result.Error != "memory_disabled" {
		t.Fatalf("consent off must refuse: %+v", result)
	}
	if entries := Recall(ctx, pool, RecallInput{OrgID: org, Kind: "workflow_vector", Query: "x"}); len(entries) != 0 {
		t.Fatalf("consent off must recall empty: %d", len(entries))
	}
	if countEntries() != 0 {
		t.Fatal("consent off must write nothing")
	}
	// Process flag alone is NOT enough (org flag still off).
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	if result := Commit(ctx, pool, CommitInput{OrgID: org, Kind: "workflow_vector", Content: "x"}); result.OK {
		t.Fatal("org consent must also gate")
	}

	// 2. Full consent + allowed kind.
	seed := func(key, valueJSON, valueType string) {
		if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
			VALUES ($1, $2, $3, $4, 'memory', 'test', $5)`, org+"-"+key, org, key, valueJSON, valueType); err != nil {
			t.Fatalf("seed %s: %v", key, err)
		}
	}
	seed("memory.enabled", "true", "boolean")
	seed("memory.allowedKinds", `"workflow_vector"`, "string")
	seed("memory.retentionDaysByKind", `"{\"workflow_vector\":45}"`, "string")
	ollama := fakeOllama(t)
	seed("memory.embeddingBaseUrl", fmt.Sprintf("%q", ollama.URL), "string")

	// A kind OUTSIDE the allowlist still refuses.
	if result := Commit(ctx, pool, CommitInput{OrgID: org, Kind: "agent_episode", Content: "x"}); result.OK {
		t.Fatal("kind outside the allowlist must refuse")
	}

	committed := Commit(ctx, pool, CommitInput{
		OrgID: org, RunID: "run-mem-1", Kind: "workflow_vector",
		Content:  "los reintentos con backoff arreglaron el timeout",
		Metadata: map[string]any{"source": "test"},
	})
	if !committed.OK {
		t.Fatalf("consented commit: %+v", committed)
	}
	Commit(ctx, pool, CommitInput{
		OrgID: org, Kind: "workflow_vector", Content: "el webhook de facturación duplicaba pagos",
	})
	if countEntries() != 2 {
		t.Fatalf("two entries expected: %d", countEntries())
	}
	var retainDays float64
	_ = pool.QueryRow(ctx, `SELECT EXTRACT(epoch FROM retain_until - now())/86400
		FROM memory_entries WHERE org_id = $1 AND id = $2`, org, committed.ID).Scan(&retainDays)
	if retainDays < 44 || retainDays > 46 {
		t.Fatalf("workflow_vector tenant retention must be ~45d: %f", retainDays)
	}

	// Recall: similarity ordering + runId attribution on the usage row.
	entries := Recall(ctx, pool, RecallInput{
		OrgID: org, RunID: "run-mem-2", Kind: "workflow_vector",
		Query: "los reintentos con backoff arreglaron el timeout",
	})
	if len(entries) != 2 || !strings.Contains(entries[0].Content, "reintentos") {
		t.Fatalf("similarity order: %+v", entries)
	}
	var recallRows int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM usage_events
		WHERE org_id = $1 AND run_id = 'run-mem-2' AND metric = 'memory.recall'
		  AND metadata @> '{"ok":true,"kind":"workflow_vector"}'`, org).Scan(&recallRows)
	if recallRows != 1 {
		t.Fatalf("recall must attribute its runId on usage: %d", recallRows)
	}

	// 3. Ollama down: both paths degrade silently, nothing breaks.
	ollama.Close()
	if result := Commit(ctx, pool, CommitInput{OrgID: org, Kind: "workflow_vector", Content: "y"}); result.OK || result.Error != "embedding_failed" {
		t.Fatalf("dead ollama commit must degrade: %+v", result)
	}
	if entries := Recall(ctx, pool, RecallInput{OrgID: org, Kind: "workflow_vector", Query: "y"}); len(entries) != 0 {
		t.Fatalf("dead ollama recall must empty: %d", len(entries))
	}
}

// Vectors from another model are never compared, even at the same dimension,
// and the workflow tier fills the rest of the page without duplicates.
func TestRecallIsolatesEmbeddingModelAndFillsWorkflowTier(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	pool := testPool(t)
	ctx := context.Background()
	org := fmt.Sprintf("org-mem-model-%d", time.Now().UnixNano())
	seed := func(key, valueJSON, valueType string) {
		t.Helper()
		if _, err := pool.Exec(ctx, `INSERT INTO org_configs
			(id, org_id, key, value_json, category, description, value_type)
			VALUES ($1, $2, $3, $4, 'memory', 'test', $5)`,
			org+"-"+key, org, key, valueJSON, valueType); err != nil {
			t.Fatalf("seed %s: %v", key, err)
		}
	}
	seed("memory.enabled", "true", "boolean")
	seed("memory.allowedKinds", `"workflow_vector"`, "string")
	seed("memory.recallMaxEntries", "3", "number")
	seed("memory.embeddingModel", `"model-a"`, "string")
	ollama := fakeOllama(t)
	seed("memory.embeddingBaseUrl", fmt.Sprintf("%q", ollama.URL), "string")

	for _, entry := range []struct{ workflowID, content string }{
		{"workflow-current", "a distant note from this workflow"},
		{"workflow-other", "retry with backoff"},
		{"workflow-other", "retry with backoff twice"},
		{"", "organization wide note about billing"},
	} {
		if result := Commit(ctx, pool, CommitInput{
			OrgID: org, WorkflowID: entry.workflowID, Kind: "workflow_vector", Content: entry.content,
		}); !result.OK {
			t.Fatalf("commit: %+v", result)
		}
	}

	input := RecallInput{
		OrgID: org, WorkflowID: "workflow-current", Kind: "workflow_vector",
		Query: "retry with backoff", PreferWorkflow: true,
	}
	entries := Recall(ctx, pool, input)
	if len(entries) != 3 || entries[0].WorkflowID != "workflow-current" {
		t.Fatalf("workflow tier first, then a full page: %+v", entries)
	}
	seen := map[string]bool{}
	for _, entry := range entries {
		if seen[entry.ID] {
			t.Fatalf("duplicate entry: %+v", entries)
		}
		seen[entry.ID] = true
	}

	if _, err := pool.Exec(ctx, `UPDATE org_configs SET value_json = '"model-b"'
		WHERE org_id = $1 AND key = 'memory.embeddingModel'`, org); err != nil {
		t.Fatalf("switch model: %v", err)
	}
	if got := Recall(ctx, pool, input); len(got) != 0 {
		t.Fatalf("model-a entries must not be recalled under model-b: %+v", got)
	}
}

// The first-pass query must stay servable by the HNSW index, and the fallback
// must stay exact.
func TestRecallQueryPlans(t *testing.T) {
	pool := testPool(t)
	ctx := context.Background()
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin: %v", err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	// A near-empty test table would otherwise always favor a btree plus sort.
	if _, err := tx.Exec(ctx, `SET LOCAL enable_seqscan = off;
		SET LOCAL enable_bitmapscan = off; SET LOCAL enable_sort = off;`+recallScanSettings); err != nil {
		t.Fatalf("settings: %v", err)
	}
	vector := make([]float64, embeddingDimension)
	vector[0] = 1
	explain := func(query, workflowID string) string {
		t.Helper()
		rows, err := tx.Query(ctx, "EXPLAIN "+query, "org-plan", "workflow_vector",
			vectorLiteral(vector), "bge-m3", embeddingDimension, 8, workflowID, []string{})
		if err != nil {
			t.Fatalf("explain: %v", err)
		}
		lines, err := pgx.CollectRows(rows, pgx.RowTo[string])
		if err != nil {
			t.Fatalf("explain rows: %v", err)
		}
		return strings.Join(lines, "\n")
	}
	const index = "memory_entries_embedding_hnsw_idx"
	for _, workflowID := range []string{"", "workflow-current"} {
		if plan := explain(recallANNQuery, workflowID); !strings.Contains(plan, index) {
			t.Fatalf("ANN query (workflow %q) must use %s:\n%s", workflowID, index, plan)
		}
	}
	if plan := explain(recallExactQuery, ""); strings.Contains(plan, index) {
		t.Fatalf("exact fallback must not use %s:\n%s", index, plan)
	}
	rows, err := tx.Query(ctx, "EXPLAIN "+recallProbeQuery, "org-plan", "workflow_vector",
		"bge-m3", embeddingDimension, "", []string{}, recallExactMaxRows+1)
	if err != nil {
		t.Fatalf("explain probe: %v", err)
	}
	lines, err := pgx.CollectRows(rows, pgx.RowTo[string])
	if err != nil {
		t.Fatalf("explain probe rows: %v", err)
	}
	if plan := strings.Join(lines, "\n"); !strings.Contains(plan, "memory_entries_org_kind_created_idx") {
		t.Fatalf("probe must use the tenant index:\n%s", plan)
	}
}

// vectorQueries counts the distance queries a pool sends.
type vectorQueries struct{ count int }

func (q *vectorQueries) TraceQueryStart(ctx context.Context, _ *pgx.Conn, data pgx.TraceQueryStartData) context.Context {
	if strings.Contains(data.SQL, "<=>") {
		q.count++
	}
	return ctx
}

func (*vectorQueries) TraceQueryEnd(context.Context, *pgx.Conn, pgx.TraceQueryEndData) {}

func TestRecallVectorQueriesStayBoundedForSmallSlices(t *testing.T) {
	ctx := context.Background()
	config := testPool(t).Config()
	tracer := &vectorQueries{}
	config.ConnConfig.Tracer = tracer
	pool, err := pgxpool.NewWithConfig(ctx, config)
	if err != nil {
		t.Fatalf("pool: %v", err)
	}
	t.Cleanup(pool.Close)

	org := fmt.Sprintf("org-mem-small-%d", time.Now().UnixNano())
	vector := make([]float64, embeddingDimension)
	vector[0] = 1
	scope := recallScope{
		orgID: org, kind: "workflow_vector", vector: vectorLiteral(vector),
		model: "bge-m3", preferredWorkflowID: "workflow-current", limit: 8,
	}
	recall := func(wantRows, wantQueries int) {
		t.Helper()
		tracer.count = 0
		found, err := recallCandidates(ctx, pool, scope)
		if err != nil || len(found) != wantRows || tracer.count != wantQueries {
			t.Fatalf("rows=%d queries=%d err=%v, want %d and %d", len(found), tracer.count, err, wantRows, wantQueries)
		}
	}

	recall(0, 0)
	for i, workflowID := range []string{"workflow-current", "workflow-other"} {
		if _, err := pool.Exec(ctx, `INSERT INTO memory_entries
			(id, org_id, workflow_id, kind, content, embedding, embedding_provider,
			 embedding_model, embedding_dimension, retain_until)
			VALUES ($1, $2, $3, 'workflow_vector', 'entry', $4::vector, 'ollama', 'bge-m3', 1024,
			 now() + interval '1 day')`,
			fmt.Sprintf("%s-%d", org, i), org, workflowID, scope.vector); err != nil {
			t.Fatalf("seed: %v", err)
		}
	}
	// Short pages: one exact scan per tier.
	recall(2, 2)
	scope.model = "model-b"
	recall(0, 0)
}

func TestAgentEpisodeRecallAppliesWorkflowTierBeforeLimit(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	pool := testPool(t)
	ctx := context.Background()
	org := fmt.Sprintf("org-episode-rank-%d", time.Now().UnixNano())
	seed := func(key, valueJSON, valueType string) {
		t.Helper()
		if _, err := pool.Exec(ctx, `INSERT INTO org_configs
			(id, org_id, key, value_json, category, description, value_type)
			VALUES ($1, $2, $3, $4, 'memory', 'test', $5)`,
			org+"-"+key, org, key, valueJSON, valueType); err != nil {
			t.Fatalf("seed %s: %v", key, err)
		}
	}
	seed("memory.enabled", "true", "boolean")
	seed("memory.allowedKinds", `"agent_episode"`, "string")
	seed("memory.recallMaxEntries", "1", "number")
	ollama := fakeOllama(t)
	seed("memory.embeddingBaseUrl", fmt.Sprintf("%q", ollama.URL), "string")

	if result := Commit(ctx, pool, CommitInput{
		OrgID: org, WorkflowID: "workflow-current", RunID: "run-current-old", Kind: agentEpisodeKind,
		Content: "A deliberately different historic outcome for this workflow",
	}); !result.OK {
		t.Fatalf("commit same-workflow episode: %+v", result)
	}
	goal := "exact semantic goal about a pager duty escalation"
	if result := Commit(ctx, pool, CommitInput{
		OrgID: org, WorkflowID: "workflow-other", RunID: "run-other", Kind: agentEpisodeKind,
		Content: goal,
	}); !result.OK {
		t.Fatalf("commit globally closer episode: %+v", result)
	}

	recall := RecallAgentEpisodes(ctx, pool, org, "workflow-current", "run-current", goal, nil)
	if recall.Count != 1 || !strings.Contains(recall.Block, "this workflow") ||
		!strings.Contains(recall.Block, "deliberately different") || strings.Contains(recall.Block, "exact semantic goal") {
		t.Fatalf("same-workflow tier must apply before LIMIT: %+v", recall)
	}
}
