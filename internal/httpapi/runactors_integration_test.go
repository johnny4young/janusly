//go:build integration

package httpapi

import (
	"encoding/json"
	"fmt"
	"testing"
	"time"
)

func eventActorsByType(t *testing.T, body map[string]any) map[string][]map[string]any {
	t.Helper()
	out := map[string][]map[string]any{}
	for _, raw := range body["data"].(map[string]any)["events"].([]any) {
		event := raw.(map[string]any)
		actor, ok := event["actor"].(map[string]any)
		if !ok {
			t.Fatalf("event without actor: %v", event)
		}
		out[event["type"].(string)] = append(out[event["type"].(string)], actor)
	}
	return out
}

func TestRunEventsNameTheirActor(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	suffix := fmt.Sprint(time.Now().UnixNano())
	approver, canceller := "approver-"+suffix, "canceller-"+suffix
	for _, user := range []string{approver, canceller} {
		if _, err := pool.Exec(t.Context(), `INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, 'editor')`,
			"m-"+user, h.org, user); err != nil {
			t.Fatal(err)
		}
	}
	as := func(user string) map[string]string { return map[string]string{"x-user-id": user} }

	formRun, token := conformanceFormRun(t, h, "actors-form-"+suffix)
	if res := h.callWithHeaders("POST", "/v1/resume", map[string]any{
		"runId": formRun, "nodeId": "form", "input": map[string]any{"amount": 5}, "resumeToken": token,
	}, "", as(approver)); res.status != 200 {
		t.Fatalf("resume: %d %v", res.status, res.body)
	}
	h.waitRun(formRun, "succeeded")
	snapshot := h.call("GET", "/v1/run?runId="+formRun, nil, "")
	actors := eventActorsByType(t, snapshot.body)
	if started := actors["run.started"]; len(started) != 1 || started[0]["kind"] != "person" || started[0]["id"] != "api-tester" {
		t.Fatalf("run.started must name who started the run: %v", started)
	}
	if resumed := actors["node.resumed"]; len(resumed) != 1 || resumed[0]["kind"] != "person" || resumed[0]["id"] != approver {
		t.Fatalf("node.resumed must name who answered: %v", resumed)
	}
	for _, kind := range []string{"node.queued", "node.running", "node.waiting", "run.succeeded"} {
		for _, actor := range actors[kind] {
			if actor["kind"] != "system" || actor["id"] != "system:engine" {
				t.Fatalf("%s must be the engine's: %v", kind, actor)
			}
		}
	}

	cancelRun, _ := conformanceFormRun(t, h, "actors-cancel-"+suffix)
	if res := h.callWithHeaders("POST", "/v1/run/cancel", map[string]any{"runId": cancelRun}, "", as(canceller)); res.status != 200 {
		t.Fatalf("cancel: %d %v", res.status, res.body)
	}
	cancelled := eventActorsByType(t, h.call("GET", "/v1/run?runId="+cancelRun, nil, "").body)["run.cancelled"]
	if len(cancelled) != 1 || cancelled[0]["id"] != canceller {
		t.Fatalf("run.cancelled must name who cancelled: %v", cancelled)
	}
	var stored string
	if err := pool.QueryRow(t.Context(), `SELECT actor FROM run_events WHERE run_id = $1 AND type = 'run.cancelled'`, cancelRun).Scan(&stored); err != nil || stored != canceller {
		t.Fatalf("stored actor: %q %v", stored, err)
	}
	if _, err := pool.Exec(t.Context(), `INSERT INTO run_events (id, run_id, org_id, type, actor) VALUES ($1, $2, $3, 'x', '')`,
		"blank-"+suffix, cancelRun, h.org); err == nil {
		t.Fatal("a blank actor must be refused")
	}
}

func TestRunMapWriteLease(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	suffix := fmt.Sprint(time.Now().UnixNano())
	runID := "run-lease-" + suffix
	exec := func(sql string, args ...any) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), sql, args...); err != nil {
			t.Fatal(err)
		}
	}
	post := map[string]any{"tool": "http.request", "input": map[string]any{"method": "POST", "url": "https://example.com"}}
	doc, _ := json.Marshal(map[string]any{"workflow": map[string]any{"id": "wf-" + suffix, "nodes": []any{
		map[string]any{"id": "refund", "type": "tool", "config": post},
		map[string]any{"id": "triage", "type": "agent", "config": map[string]any{"allowWriteTools": true}},
		map[string]any{"id": "notify", "type": "http", "config": map[string]any{"method": "POST", "url": "https://example.com"}},
		map[string]any{"id": "read", "type": "http", "config": map[string]any{"method": "GET", "url": "https://example.com"}},
		map[string]any{"id": "each", "type": "loop", "config": map[string]any{"mode": "for_each", "tool": "http.request", "input": map[string]any{"method": "POST"}}},
		map[string]any{"id": "quiet", "type": "agent"},
	}}})
	exec(`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json) VALUES ($1, $2, 'v', $3, 'running', $4)`,
		runID, h.org, "wf-"+suffix, doc)
	exec(`INSERT INTO run_nodes (id, run_id, org_id, node_id, status, started_at, finished_at, state_json) VALUES
		($1 || '-refund', $1, $2, 'refund', 'waiting', now(), NULL, '{"waiting":{"kind":"tool_approval"}}'),
		($1 || '-triage', $1, $2, 'triage', 'running', now(), NULL, '{}'),
		($1 || '-notify', $1, $2, 'notify', 'succeeded', now(), now(), '{}'),
		($1 || '-read', $1, $2, 'read', 'succeeded', now(), now(), '{}'),
		($1 || '-each', $1, $2, 'each', 'running', now(), NULL, '{}'),
		($1 || '-quiet', $1, $2, 'quiet', 'running', now(), NULL, '{}')`, runID, h.org)
	// The policy lists http.request, so the notify step's write asks a person first.
	exec(`INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
		VALUES ($1 || '-policy', $1, 'tools.approvalRequired', '"http.request"', 'integrations', 'test', 'string')`, h.org)
	exec(`INSERT INTO tool_approval_requests (id, org_id, run_id, node_id, tool, params_json, params_digest, requester_ids, expires_at, eligible_approvers)
		VALUES ($1 || '-ta', $2, $1, 'refund', 'http.request', '{}', 'digest', ARRAY['someone'], now() + interval '30 minutes', 3)`, runID, h.org)
	// An attempt from the agent's previous execution, then a new claim and one
	// attempt in the current one; the notify step spent its single attempt.
	exec(`INSERT INTO run_events (id, run_id, org_id, node_id, type, payload, actor) VALUES
		($1 || '-e1', $1, $2, 'triage', 'node.running', '{}', 'system:engine'),
		($1 || '-e2', $1, $2, 'triage', 'agent.write.attempted', '{}', 'agent-step:triage'),
		($1 || '-e3', $1, $2, 'triage', 'node.running', '{}', 'system:engine'),
		($1 || '-e4', $1, $2, 'notify', 'node.running', '{}', 'system:engine'),
		($1 || '-e5', $1, $2, 'notify', 'node.write.attempted', '{}', 'system:engine')`, runID, h.org)

	nodes := func() map[string]map[string]any {
		res := h.call("GET", "/v1/runs/"+runID+"/map", nil, "")
		if res.status != 200 {
			t.Fatalf("run map: %d %v", res.status, res.body)
		}
		out := map[string]map[string]any{}
		for _, raw := range res.body["data"].(map[string]any)["nodes"].([]any) {
			node := raw.(map[string]any)
			out[node["nodeId"].(string)] = node
		}
		return out
	}
	lease := func(nodes map[string]map[string]any, id string) string {
		value, _ := json.Marshal(nodes[id]["writeLease"])
		return string(value)
	}
	got := nodes()
	for id, want := range map[string]string{
		"refund": `{"asksPerson":true,"attemptsAllowed":1,"attemptsLeft":1,"attemptsUsed":0,"deciders":3,"waitingForPerson":true}`,
		"triage": `{"asksPerson":false,"attemptsAllowed":1,"attemptsLeft":1,"attemptsUsed":0,"deciders":null,"waitingForPerson":false}`,
		"notify": `{"asksPerson":true,"attemptsAllowed":1,"attemptsLeft":0,"attemptsUsed":1,"deciders":null,"waitingForPerson":false}`,
		"read":   `null`, "each": `null`, "quiet": `null`,
	} {
		if lease(got, id) != want {
			t.Fatalf("%s write lease: %s, want %s", id, lease(got, id), want)
		}
	}
	// With member rows the count is live: a member added and a policy
	// switched after the request change who may decide.
	for _, user := range []string{"someone", "other-" + suffix} {
		exec(`INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, 'editor')`, "m-"+user+"-"+suffix, h.org, user)
	}
	deciders := func() any { return nodes()["refund"]["writeLease"].(map[string]any)["deciders"] }
	if got := deciders(); got != float64(2) {
		t.Fatalf("live deciders: %v, want 2", got)
	}
	exec(`INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
		VALUES ($1 || '-2p', $1, 'approvals.requireSecondPerson', 'true', 'integrations', 'test', 'boolean')`, h.org)
	if got := deciders(); got != float64(1) {
		t.Fatalf("live deciders under second-person approvals: %v, want 1", got)
	}
	exec(`INSERT INTO run_events (id, run_id, org_id, node_id, type, payload, actor) VALUES
		($1 || '-e6', $1, $2, 'triage', 'agent.write.attempted', '{}', 'agent-step:triage')`, runID, h.org)
	if got := lease(nodes(), "triage"); got != `{"asksPerson":false,"attemptsAllowed":1,"attemptsLeft":0,"attemptsUsed":1,"deciders":null,"waitingForPerson":false}` {
		t.Fatalf("a spent agent lease: %s", got)
	}
	// Queued for a redrive, the step's next execution has its whole lease.
	exec(`UPDATE run_nodes SET status = 'queued' WHERE run_id = $1 AND node_id = 'notify'`, runID)
	if got := lease(nodes(), "notify"); got != `{"asksPerson":true,"attemptsAllowed":1,"attemptsLeft":1,"attemptsUsed":0,"deciders":null,"waitingForPerson":false}` {
		t.Fatalf("a step queued for a redrive: %s", got)
	}
}

func TestRunActivityListsMCPCallsAndAskAnswers(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	suffix := fmt.Sprint(time.Now().UnixNano())
	runID, otherRun, asker := "run-activity-"+suffix, "run-other-"+suffix, "asker-"+suffix
	exec := func(sql string, args ...any) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), sql, args...); err != nil {
			t.Fatal(err)
		}
	}
	for _, id := range []string{runID, otherRun} {
		exec(`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json) VALUES ($1, $2, 'v', 'wf', 'running', '{}')`, id, h.org)
	}
	exec(`INSERT INTO audit_logs (id, org_id, user_id, action, target_type, target_id, metadata, created_at) VALUES
		($1 || '-a', $2, 'agent:ops', 'mcp.tool.invoked', 'mcp_tool', 'get_run', jsonb_build_object('subject', jsonb_build_object('runId', $1::text), 'write', false, 'allowed', true), now() - interval '3 minutes'),
		($1 || '-b', $2, 'agent:ops', 'mcp.tool.invoked', 'mcp_tool', 'redrive_run', jsonb_build_object('subject', jsonb_build_object('runId', $1::text), 'write', true, 'allowed', false), now() - interval '2 minutes'),
		($1 || '-c', $2, $3, 'ai.run.explained', 'run', $1, '{"mode":"ai"}', now() - interval '1 minute'),
		($1 || '-d', $2, 'agent:ops', 'mcp.tool.invoked', 'mcp_tool', 'get_run', jsonb_build_object('subject', jsonb_build_object('runId', $4::text)), now()),
		($1 || '-e', 'another-org', 'agent:ops', 'mcp.tool.invoked', 'mcp_tool', 'get_run', jsonb_build_object('subject', jsonb_build_object('runId', $1::text)), now()),
		($1 || '-f', $2, $3, 'ai.workflow.explained', 'run', $1, '{}', now())`, runID, h.org, asker, otherRun)

	res := h.call("GET", "/v1/runs/"+runID+"/activity", nil, "")
	if res.status != 200 {
		t.Fatalf("run activity: %d %v", res.status, res.body)
	}
	body := res.body["data"].(map[string]any)
	entries := body["entries"].([]any)
	if len(entries) != 3 || body["truncated"] != false {
		t.Fatalf("only this run's MCP calls and Ask answers: %v", res.body)
	}
	ask, refused, read := entries[0].(map[string]any), entries[1].(map[string]any), entries[2].(map[string]any)
	if ask["kind"] != "ask_answer" || ask["mode"] != "ai" || ask["actor"].(map[string]any)["kind"] != "ai" ||
		ask["askedBy"].(map[string]any)["id"] != asker || ask["tool"] != nil || ask["write"] != nil {
		t.Fatalf("ask answer: %v", ask)
	}
	if refused["kind"] != "mcp_call" || refused["tool"] != "redrive_run" || refused["write"] != true || refused["allowed"] != false ||
		refused["actor"].(map[string]any)["kind"] != "agent" || refused["actor"].(map[string]any)["id"] != "agent:ops" {
		t.Fatalf("refused MCP write: %v", refused)
	}
	if read["tool"] != "get_run" || read["write"] != false || read["allowed"] != true || read["askedBy"] != nil {
		t.Fatalf("MCP read: %v", read)
	}
	if _, err := pool.Exec(t.Context(), `INSERT INTO org_roles(id, org_id, name, inherits_from, granted_permissions)
		VALUES($1, $2, 'runs-only', 'viewer', '["runs.read"]'::jsonb)`, h.org+"-runs-only", h.org); err != nil {
		t.Fatal(err)
	}
	seedMemberRow(t, pool, h.org, "runs-only-"+suffix, "runs-only-"+suffix+"@example.test", "runs-only")
	limited := h.callWithHeaders("GET", "/runs/"+runID+"/activity", nil, "", map[string]string{"x-user-id": "runs-only-" + suffix})
	if entries, _ := limited.body["entries"].([]any); limited.status != 200 || len(entries) != 1 || entries[0].(map[string]any)["kind"] != "ask_answer" {
		t.Fatalf("without agents.read only Ask answers show: %d %v", limited.status, limited.body)
	}
	if res := h.call("GET", "/v1/runs/missing-"+suffix+"/activity", nil, ""); res.status != 404 {
		t.Fatalf("unknown run: %d", res.status)
	}
	if res := h.call("GET", "/v1/runs/"+runID+"/activity", nil, "another-org-"+suffix); res.status == 200 {
		t.Fatalf("another organization read the run's activity: %v", res.body)
	}
}

// A service token is credited as the token, never as the user id its caller
// claims, and readers see it without its suffix.
func TestServiceTokenRunEventsCreditTheToken(t *testing.T) {
	t.Setenv("JANUSLY_API_SERVICE_TOKEN", "svc-actor-token-ab12")
	h := newAPIHarness(t)
	pool := testPool(t)
	seedMemberRow(t, pool, h.org, "claimed-member", "claimed@example.test", "admin")
	asToken := map[string]string{"Authorization": "Bearer svc-actor-token-ab12", "x-user-id": "claimed-member"}
	storedActor := func(runID, kind string) string {
		t.Helper()
		var actor string
		if err := pool.QueryRow(t.Context(), `SELECT actor FROM run_events WHERE run_id = $1 AND type = $2 ORDER BY seq DESC LIMIT 1`, runID, kind).Scan(&actor); err != nil {
			t.Fatalf("%s actor: %v", kind, err)
		}
		return actor
	}

	wfID := "wf-hook-actor-" + h.org
	if res := h.call("POST", "/v1/workflows/save", webhookWorkflow(wfID, "actors.v1"), ""); res.status != 200 {
		t.Fatalf("save: %+v", res.body)
	}
	ingested := h.callWithHeaders("POST", "/triggers/webhook/ingest", map[string]any{
		"endpointKey": "actors.v1", "eventId": "actor-event-1", "eventType": "alert.opened", "payload": map[string]any{"total": 7.0},
	}, "", asToken)
	if ingested.status != 200 || ingested.body["runId"] == nil {
		t.Fatalf("ingest: %d %v", ingested.status, ingested.body)
	}
	hookRun := ingested.body["runId"].(string)
	if got := storedActor(hookRun, "run.started"); got != "service-token:ab12" {
		t.Fatalf("an ingest by the service token credited %q", got)
	}
	if actors := eventActorsByType(t, h.call("GET", "/v1/run?runId="+hookRun, nil, "").body)["run.started"]; actors[0]["id"] != "service-token" || actors[0]["kind"] != "system" {
		t.Fatalf("a service token is shown without its suffix: %v", actors)
	}

	failed := failRun(t, h, "actors-redrive-"+h.org)
	letter := conformanceDeadLetter(t, h, failed)
	if res := h.callWithHeaders("POST", "/v1/dlq/replay", map[string]any{"deadLetterId": letter}, "", asToken); res.status != 200 {
		t.Fatalf("replay: %d %v", res.status, res.body)
	}
	if got := storedActor(failed, "node.redriven"); got != "service-token:ab12" {
		t.Fatalf("a redrive by the service token credited %q", got)
	}
}
