//go:build integration

package httpapi

import (
	"context"
	"net/http"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/store"
)

func TestForEachLoopProgressAndRedriveConfirmationHTTPMatrix(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := context.Background()

	wfJSON := `{
		"id":"wf-http-loop",
		"name":"HTTP loop confirm",
		"dslVersion":"1.0",
		"nodes":[{
			"id":"batch",
			"type":"loop",
			"config":{
				"mode":"for_each",
				"tool":"http.request",
				"items":[1,2,3,4],
				"input":{"url":"https://example.com/v1","method":"POST","body":{"n":"{{item}}"}}
			}
		}],
		"edges":[]
	}`
	runID := "run-http-loop-" + h.org
	dlqID := "dlq-http-loop-" + h.org
	now := time.Now().UTC().Truncate(time.Millisecond)

	if _, err := pool.Exec(ctx, `
		INSERT INTO runs (id, org_id, workflow_version_id, status, input_json, created_at)
		VALUES ($1, $2, 'wf-http-loop:v1', 'failed', jsonb_build_object('workflow', $3::jsonb, 'input', '{}'::jsonb), $4)
	`, runID, h.org, wfJSON, now); err != nil {
		t.Fatalf("seed run: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO run_nodes (id, run_id, org_id, node_id, status, attempts, error_json, loop_execution_id, loop_item_count, loop_write_side)
		VALUES ($1, $2, $3, 'batch', 'failed', 1, '{"code":"LOOP_FAILURE_BUDGET_EXCEEDED","message":"item timed out"}'::jsonb, 'exec-1', 4, true)
	`, "rn-"+runID, runID, h.org); err != nil {
		t.Fatalf("seed run_node: %v", err)
	}
	for _, row := range []struct {
		idx    int
		status string
	}{{0, "succeeded"}, {1, "succeeded"}, {2, "in_flight"}} {
		if _, err := pool.Exec(ctx, `
			INSERT INTO run_loop_items (run_id, node_id, item_index, org_id, tool, write_side, input_hash, status, execution_id, result_json)
			VALUES ($1, 'batch', $2, $3, 'http.request', true, 'hash', $4, 'exec-1', '{"ok":true}'::jsonb)
		`, runID, row.idx, h.org, row.status); err != nil {
			t.Fatalf("seed loop item %d: %v", row.idx, err)
		}
	}
	nodeJSON := `{"id":"batch","type":"loop","config":{"mode":"for_each","tool":"http.request"}}`
	errJSON := `{"code":"LOOP_FAILURE_BUDGET_EXCEEDED","message":"item timed out"}`
	if _, err := pool.Exec(ctx, `
		INSERT INTO dead_letters (id, org_id, run_id, node_id, attempt, workflow_json, node_json, error_json, status, created_at)
		VALUES ($1, $2, $3, 'batch', 1, $4::jsonb, $5::jsonb, $6::jsonb, 'open', $7)
	`, dlqID, h.org, runID, wfJSON, nodeJSON, errJSON, now); err != nil {
		t.Fatalf("seed dead_letter: %v", err)
	}

	// 1. GET /v1/dlq/entries/{id} exposes loopProgress and validates against the OpenAPI manifest.
	detail := h.call("GET", "/v1/dlq/entries/"+dlqID, nil, "")
	if detail.status != http.StatusOK {
		t.Fatalf("GET detail status = %d, body = %v", detail.status, detail.body)
	}
	requireManifestData(t, "/v1/dlq/entries/{deadLetterId}", detail.body["data"])
	data := detail.body["data"].(map[string]any)
	lp, ok := data["loopProgress"].(map[string]any)
	if !ok || lp["totalCount"] != float64(4) || lp["succeededCount"] != float64(2) || lp["unknownCount"] != float64(1) || lp["notAttemptedCount"] != float64(1) {
		t.Fatalf("loopProgress = %#v, want total=4 succeeded=2 unknown=1 notAttempted=1", data["loopProgress"])
	}

	// 2. All single-entry interactive endpoints reject with 409 loop_replay_confirmation_required + params.loopProgress.
	for _, tc := range []struct {
		path string
		body map[string]any
	}{
		{"/v1/dlq/redrive", map[string]any{"deadLetterId": dlqID}},
		{"/v1/dlq/replay", map[string]any{"deadLetterId": dlqID}},
		{"/v1/dlq/replay", map[string]any{"runId": runID, "nodeId": "batch"}},
		{"/v1/runs/redrive", map[string]any{"runId": runID, "nodeId": "batch"}},
		{"/dlq/replay", map[string]any{"deadLetterId": dlqID}},
		{"/runs/redrive", map[string]any{"runId": runID, "nodeId": "batch"}},
	} {
		res := h.call("POST", tc.path, tc.body, "")
		if res.status != http.StatusConflict {
			t.Fatalf("%s unconfirmed status = %d, want 409 (body=%v)", tc.path, res.status, res.body)
		}
		errObj := res.body
		if wrapped, ok := res.body["error"].(map[string]any); ok {
			errObj = wrapped
		}
		if errObj["code"] != "loop_replay_confirmation_required" {
			t.Fatalf("%s code = %v, want loop_replay_confirmation_required (body=%v)", tc.path, errObj["code"], res.body)
		}
		params, _ := errObj["params"].(map[string]any)
		if params == nil || params["reason"] != "unknown_items" || params["loopProgress"] == nil {
			t.Fatalf("%s params = %#v, want reason=unknown_items and loopProgress", tc.path, params)
		}
	}

	// 3. Bulk endpoints return HTTP 200 with structured code + params.loopProgress in errors[] and never claim the DLQ.
	bulk := h.call("POST", "/dlq/bulk-replay", map[string]any{"deadLetterIds": []string{dlqID}}, "")
	if bulk.status != http.StatusOK || bulk.body["replayed"] != float64(0) || bulk.body["failed"] != float64(1) {
		t.Fatalf("bulk-replay = %d %v, want 200 replayed=0 failed=1", bulk.status, bulk.body)
	}
	errs := bulk.body["errors"].([]any)
	entry := errs[0].(map[string]any)
	if entry["code"] != "loop_replay_confirmation_required" || entry["params"] == nil {
		t.Fatalf("bulk-replay error entry = %#v, want structured code + params", entry)
	}

	sig := engine.DeadLetterSignature(store.GetDeadLetterRow{
		NodeID:    "batch",
		NodeJson:  []byte(nodeJSON),
		ErrorJson: []byte(errJSON),
	})
	cluster := h.call("POST", "/dlq/cluster-apply", map[string]any{
		"clusterSignature": sig,
		"deadLetterIds":    []string{dlqID},
	}, "")
	if cluster.status != http.StatusOK || cluster.body["replayed"] != float64(0) || cluster.body["failed"] != float64(1) {
		t.Fatalf("cluster-apply = %d %v, want 200 replayed=0 failed=1", cluster.status, cluster.body)
	}
	cEntry := cluster.body["errors"].([]any)[0].(map[string]any)
	if cEntry["code"] != "loop_replay_confirmation_required" || cEntry["params"] == nil {
		t.Fatalf("cluster-apply error entry = %#v, want structured code + params", cEntry)
	}

	// 4. Confirming with confirmUnknownItems=true succeeds and requeues the node.
	confirmed := h.call("POST", "/v1/dlq/replay", map[string]any{
		"deadLetterId":        dlqID,
		"confirmUnknownItems": true,
	}, "")
	if confirmed.status != http.StatusOK {
		t.Fatalf("confirmed /v1/dlq/replay status = %d, body = %v", confirmed.status, confirmed.body)
	}
}
