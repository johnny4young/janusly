//go:build integration

package httpapi

import (
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/domain"
)

// Every HTTP write path records its source, and the version reads name who
// saved each version.
func TestVersionSourceRecordsEachWritePathAndResolvesTheActor(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	s := fmt.Sprint(time.Now().UnixNano())
	exec := func(sql string, args ...any) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), sql, args...); err != nil {
			t.Fatalf("%v\n%s", err, sql)
		}
	}
	saver := "saver-" + s
	seedMemberRow(t, pool, h.org, saver, "ana@example.com", "editor")
	client := "agc-" + s
	exec(`INSERT INTO agent_clients (id, org_id, name, capabilities, token_digest, token_last4, created_by, expires_at)
		VALUES ($1, $2, 'ops-claude', ARRAY['read'], decode(md5($1) || md5($2), 'hex'), 'abcd', $3, now() + interval '1 day')`,
		client, h.org, saver)
	as := map[string]string{"x-user-id": saver}

	workflowID := "wf-source-" + s
	save := func(source any) apiResponse {
		doc := webhookWorkflow(workflowID, "hook-"+s)
		if source != nil {
			doc["source"] = source
		}
		return h.callWithHeaders("POST", "/v1/workflows/save", doc, "", as)
	}
	var firstVersionID string
	for _, source := range []any{nil, domain.VersionSourceAIApply, domain.VersionSourceRecovery} {
		res := save(source)
		if res.status != http.StatusOK {
			t.Fatalf("save %v: %d %v", source, res.status, res.body)
		}
		if firstVersionID == "" {
			firstVersionID, _ = res.body["data"].(map[string]any)["versionId"].(string)
		}
	}
	for _, claimed := range []any{domain.VersionSourceMCP, domain.VersionSourceRollback, "bogus", 7, json.RawMessage("null")} {
		res := save(claimed)
		if res.status != http.StatusBadRequest {
			t.Fatalf("a save claiming %v must be refused, got %d %v", claimed, res.status, res.body)
		}
		if details, _ := res.body["error"].(map[string]any)["params"].(map[string]any); details["field"] != "source" {
			t.Fatalf("refusal must name the source field: %v", res.body)
		}
	}
	if res := h.callWithHeaders("POST", "/v1/workflows/rollback",
		map[string]any{"workflowId": workflowID, "sourceVersionId": firstVersionID}, "", as); res.status != http.StatusOK {
		t.Fatalf("rollback: %d %v", res.status, res.body)
	}
	exec(`INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json, created_by, source)
		SELECT 'wv-agent-'||$3, org_id, workflow_id, 5, dag_json, $4, 'mcp' FROM workflow_versions
		WHERE org_id = $1 AND workflow_id = $2 AND version = 4`, h.org, workflowID, s, "agent:"+client)

	res := h.callWithHeaders("GET", "/v1/workflows/versions?workflowId="+workflowID, nil, "", as)
	if res.status != http.StatusOK {
		t.Fatalf("versions: %d %v", res.status, res.body)
	}
	requireManifestData(t, "/v1/workflows/versions", res.body["data"])
	person := map[string]any{"kind": "person", "id": saver, "name": "ana@example.com"}
	agent := map[string]any{"kind": "agent", "id": "agent:" + client, "name": "ops-claude"}
	want := []struct {
		source string
		actor  map[string]any
	}{
		{domain.VersionSourceMCP, agent},
		{domain.VersionSourceRollback, person},
		{domain.VersionSourceRecovery, person},
		{domain.VersionSourceAIApply, person},
		{domain.VersionSourceEditor, person},
	}
	rows, _ := res.body["data"].([]any)
	if len(rows) != len(want) {
		t.Fatalf("want %d versions, got %v", len(want), rows)
	}
	for i, row := range rows {
		item := row.(map[string]any)
		if item["source"] != want[i].source || fmt.Sprint(item["actor"]) != fmt.Sprint(want[i].actor) {
			t.Errorf("v%v: source %v actor %v, want %s %v", item["version"], item["source"], item["actor"], want[i].source, want[i].actor)
		}
	}

	latest := h.callWithHeaders("GET", "/v1/workflows/latest?workflowId="+workflowID, nil, "", as)
	if data, _ := latest.body["data"].(map[string]any); data["source"] != domain.VersionSourceMCP || fmt.Sprint(data["actor"]) != fmt.Sprint(agent) {
		t.Fatalf("latest must carry source and actor: %v", latest.body)
	}
	var audited string
	if err := pool.QueryRow(t.Context(), `SELECT metadata->>'versionSource' FROM audit_logs
		WHERE org_id = $1 AND action = 'workflow.saved' AND target_id = $2 ORDER BY created_at DESC LIMIT 1`,
		h.org, workflowID).Scan(&audited); err != nil || audited != domain.VersionSourceRecovery {
		t.Fatalf("the save audit must name the source: %q %v", audited, err)
	}
}

// The baseline's check constraint admits exactly the domain vocabulary.
func TestVersionSourceConstraintMatchesTheDomain(t *testing.T) {
	var definition string
	if err := testPool(t).QueryRow(t.Context(), `SELECT pg_get_constraintdef(oid) FROM pg_constraint
		WHERE conname = 'workflow_versions_source_check'`).Scan(&definition); err != nil {
		t.Fatal(err)
	}
	if got := strings.Count(definition, "::text"); got != len(domain.VersionSources) {
		t.Fatalf("constraint names %d sources, domain %d: %s", got, len(domain.VersionSources), definition)
	}
	for _, source := range domain.VersionSources {
		if !strings.Contains(definition, "'"+source+"'::text") {
			t.Fatalf("constraint omits %q: %s", source, definition)
		}
	}
}
