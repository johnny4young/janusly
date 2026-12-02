//go:build integration

package httpapi

import (
	"encoding/json"
	"fmt"
	"net/url"
	"reflect"
	"strings"
	"testing"
	"time"
)

// The inbox names who asked, sorts by deadline, includes recovery patches and
// counts the day's decisions; the detail shows the masked call, who may
// decide it and what the run did first.
func TestDecisionInboxReadModel(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	s := fmt.Sprint(time.Now().UnixNano())
	exec := func(sql string, args ...any) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), sql, args...); err != nil {
			t.Fatalf("%v\n%s", err, sql)
		}
	}
	decider, starter, saver, owner, viewer := "decider-"+s, "starter-"+s, "saver-"+s, "owner-"+s, "viewer-"+s
	for user, role := range map[string]string{decider: "editor", starter: "editor", saver: "editor", owner: "editor", viewer: "viewer"} {
		exec(`INSERT INTO org_members (id, org_id, user_id, email, role) VALUES ($1, $2, $3, $4, $5)`,
			"m-"+user, h.org, user, strings.SplitN(user, "-", 2)[0]+"@example.com", role)
	}
	client := "agc-" + s
	exec(`INSERT INTO agent_clients (id, org_id, name, capabilities, token_digest, token_last4, created_by, expires_at)
		VALUES ($1, $2, 'triage-agent', ARRAY['read','operate'], decode(md5($1) || md5($2), 'hex'), 'abcd', $3, now() + interval '1 day')`,
		client, h.org, owner)
	workflowID, versionID := "wf-inbox-"+s, "wv-inbox-"+s
	exec(`INSERT INTO workflows (id, org_id, name, created_by) VALUES ($1, $2, 'Customer refunds', $3)`, workflowID, h.org, saver)
	exec(`INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json, created_by) VALUES ($1, $2, $3, 1, '{}', $4)`,
		versionID, h.org, workflowID, saver)
	snapshot, _ := json.Marshal(map[string]any{"workflow": map[string]any{"id": workflowID, "name": "Customer refunds", "nodes": []any{
		map[string]any{"id": "charge", "type": "http", "label": "Read the charge", "config": map[string]any{"method": "GET", "url": "https://x.invalid"}},
		map[string]any{"id": "ticket", "type": "http", "config": map[string]any{"method": "GET", "url": "https://x.invalid"}},
		map[string]any{"id": "refund", "type": "http", "label": "Refund $49.00", "config": map[string]any{"method": "POST", "url": "https://x.invalid"}},
		map[string]any{"id": "notify", "type": "http", "config": map[string]any{"method": "POST", "url": "https://x.invalid"}},
	}, "edges": []any{
		map[string]any{"from": "charge", "to": "ticket"}, map[string]any{"from": "ticket", "to": "refund"},
		map[string]any{"from": "refund", "to": "notify", "onError": true},
	}}, "input": map[string]any{}})
	runID, earlierRun := "run-inbox-"+s, "run-inbox-earlier-"+s
	exec(`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json, created_by, created_at)
		VALUES ($1, $2, $3, $4, 'running', $5, $6, now()), ($7, $2, $3, $4, 'succeeded', $5, $6, now() - interval '1 day')`,
		runID, h.org, versionID, workflowID, snapshot, "agent:"+client, earlierRun)
	approvalID := "ta-inbox-" + s
	exec(`INSERT INTO run_nodes (id, run_id, org_id, node_id, status, started_at, finished_at, state_json) VALUES
		($1 || '-a', $1, $2, 'charge', 'succeeded', now() - interval '10 minutes', now() - interval '9 minutes', '{}'),
		($1 || '-b', $1, $2, 'ticket', 'succeeded', now() - interval '8 minutes', now() - interval '7 minutes', '{}'),
		($1 || '-c', $1, $2, 'refund', 'waiting', now() - interval '1 minute', NULL,
		 jsonb_build_object('waiting', jsonb_build_object('kind', 'tool_approval', 'approvalId', $3::text)))`, runID, h.org, approvalID)
	exec(`INSERT INTO tool_approval_requests (id, org_id, run_id, node_id, tool, params_json, params_digest, requester_ids, expires_at, created_at)
		VALUES ($1, $2, $3, 'refund', 'http.request', '{"values":{"amount":4900,"apiKey":"[REDACTED]"},"masked":["apiKey"]}', 'digest-1',
		        ARRAY[$4, $5, $6], now() + interval '18 minutes', now() - interval '1 minute')`,
		approvalID, h.org, runID, "agent:"+client, owner, saver)
	exec(`INSERT INTO tool_approval_requests (id, org_id, run_id, node_id, tool, params_json, params_digest, requester_ids,
		    status, decided_by, decided_at, consumed_at, expires_at, created_at) VALUES
		($1 || '-yes', $2, $3, 'refund', 'http.request', '{}', 'd', ARRAY[$4], 'approved', $5, now() - interval '1 minute', now(), now(), now() - interval '1 day'),
		($1 || '-no', $2, $3, 'refund', 'http.request', '{}', 'd', ARRAY[$4], 'denied', $6, now() - interval '3 days', now(), now(), now() - interval '3 days')`,
		approvalID, h.org, earlierRun, owner, decider, starter)

	// An approval step without a deadline, waiting four hours.
	stepRun := "run-inbox-step-" + s
	stepSnapshot, _ := json.Marshal(map[string]any{"workflow": map[string]any{"id": workflowID, "name": "Customer refunds", "nodes": []any{
		map[string]any{"id": "form", "type": "human_form", "config": map[string]any{}},
		map[string]any{"id": "hook", "type": "webhook", "config": map[string]any{}},
		map[string]any{"id": "sign", "type": "approval", "config": map[string]any{}},
	}, "edges": []any{}}, "input": map[string]any{}})
	exec(`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json, created_by) VALUES ($1, $2, $3, $4, 'running', $5, $6)`,
		stepRun, h.org, versionID, workflowID, stepSnapshot, starter)
	exec(`INSERT INTO run_nodes (id, run_id, org_id, node_id, status, started_at, state_json) VALUES
		($1 || '-s', $1, $2, 'sign', 'waiting', now() - interval '4 hours', '{"waiting":{"kind":"approval","title":"Approve a 25% discount"}}')`,
		stepRun, h.org)
	// The resume route's audit rows: a form the decider submitted counts; a
	// webhook resumed with a payload and a non-member's resume do not.
	exec(`INSERT INTO audit_logs (id, org_id, user_id, action, target_type, target_id, metadata, created_at) VALUES
		($1 || '-a1', $2, $3, 'run.resumed', 'run', $1, '{"nodeId":"form"}', now()),
		($1 || '-a2', $2, $3, 'run.resumed', 'run', $1, '{"nodeId":"hook"}', now()),
		($1 || '-a3', $2, 'service', 'run.resumed', 'run', $1, '{"nodeId":"form"}', now())`,
		stepRun, h.org, decider)

	// A run a service token started names the token, not its free-form user id.
	serviceRun, serviceApproval := "run-inbox-service-"+s, "ta-inbox-service-"+s
	exec(`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json, created_by) VALUES ($1, $2, $3, $4, 'running', $5, 'service')`,
		serviceRun, h.org, versionID, workflowID, snapshot)
	exec(`INSERT INTO run_actors (run_id, node_id, role, actor) VALUES ($1, '', 'service', 'service-token:abcd')`, serviceRun)
	exec(`INSERT INTO run_nodes (id, run_id, org_id, node_id, status, started_at, state_json) VALUES
		($1 || '-c', $1, $2, 'refund', 'waiting', now() - interval '1 minute', jsonb_build_object('waiting', jsonb_build_object('kind', 'tool_approval', 'approvalId', $3::text)))`,
		serviceRun, h.org, serviceApproval)
	exec(`INSERT INTO tool_approval_requests (id, org_id, run_id, node_id, tool, params_json, params_digest, requester_ids, expires_at, created_at)
		VALUES ($1, $2, $3, 'refund', 'http.request', '{"values":{},"masked":[]}', 'digest-2', ARRAY['service', 'service-token:abcd'],
		        now() + interval '50 minutes', now() - interval '1 minute')`,
		serviceApproval, h.org, serviceRun)

	// Recovery patches: one prepared by the owner's agent, one already approved.
	sha := strings.Repeat("a", 64)
	for _, id := range []string{"case-open-" + s, "case-granted-" + s} {
		exec(`INSERT INTO recovery_cases (id, org_id, run_id, workflow_id, workflow_version_id, source, detector_id, source_node_id,
			    detector_kind, action, message, state, updated_at)
			VALUES ($1, $2, $3, $4, $5, 'semantic_violation', $1, 'refund', 'contract', 'quarantine', 'total out of range',
			        'awaiting_approval', now() - interval '2 hours')`, id, h.org, runID, workflowID, versionID)
		exec(`INSERT INTO recovery_case_artifacts (id, org_id, case_id, kind, payload_json, payload_sha256, actor_kind, actor_id) VALUES
			($1 || '-cand', $2, $1, 'candidate', '{}', $3, 'agent', $4),
			($1 || '-val', $2, $1, 'validation', jsonb_build_object('candidateArtifactId', $1 || '-cand'), $3, 'system', NULL)`,
			id, h.org, sha, "agent:"+client)
	}
	// Approving the same revision twice is one decision.
	exec(`INSERT INTO recovery_approval_grants (id, org_id, case_id, candidate_artifact_id, validation_artifact_id, case_revision,
		    granted_by, expires_at, created_at, revoked_at)
		VALUES ($1 || '-old', $2, $3, $3 || '-cand', $3 || '-val', 1, $4, now() - interval '5 minutes' + interval '30 minutes', now() - interval '5 minutes', now())`,
		"grant-"+s, h.org, "case-granted-"+s, owner)
	exec(`INSERT INTO recovery_approval_grants (id, org_id, case_id, candidate_artifact_id, validation_artifact_id, case_revision,
		    granted_by, expires_at, created_at)
		VALUES ($1, $2, $3, $3 || '-cand', $3 || '-val', 1, $4, now() + interval '30 minutes', now())`,
		"grant-"+s, h.org, "case-granted-"+s, owner)

	as := func(user string) map[string]string { return map[string]string{"x-user-id": user} }
	dayStart := url.QueryEscape(time.Now().Add(-time.Hour).UTC().Format(time.RFC3339))
	inbox := h.callWithHeaders("GET", "/v1/needs-you?dayStart="+dayStart, nil, "", as(decider))
	if inbox.status != 200 {
		t.Fatalf("needs-you: %d %v", inbox.status, inbox.body)
	}
	data := inbox.body["data"].(map[string]any)
	ids := []string{}
	byKind := map[string]map[string]any{}
	byID := map[string]map[string]any{}
	for _, raw := range data["items"].([]any) {
		item := raw.(map[string]any)
		key, _ := item["id"].(string)
		if key == "" {
			key = item["runId"].(string) + "/" + item["nodeId"].(string)
		}
		ids = append(ids, key)
		byKind[item["kind"].(string)] = item
		byID[key] = item
	}
	if want := []string{approvalID, serviceApproval, stepRun + "/sign", "case-open-" + s}; !reflect.DeepEqual(ids, want) {
		t.Fatalf("inbox order = %v, want %v", ids, want)
	}
	if requester := byID[serviceApproval]["requester"]; !reflect.DeepEqual(requester, map[string]any{"kind": "system", "id": nil, "name": nil}) {
		t.Fatalf("service token run requester: %v", requester)
	}
	tool := byID[approvalID]
	if tool["title"] != "Refund $49.00" || tool["workflowName"] != "Customer refunds" || tool["onTimeout"] != "auto_reject" ||
		!reflect.DeepEqual(tool["requester"], map[string]any{"kind": "agent", "id": "agent:" + client, "name": "triage-agent"}) {
		t.Fatalf("tool approval row: %v", tool)
	}
	step := byKind["approval"]
	if step["title"] != "Approve a 25% discount" || step["expiresAt"] != nil || step["onTimeout"] != nil ||
		!reflect.DeepEqual(step["requester"], map[string]any{"kind": "person", "id": starter, "name": "starter@example.com"}) {
		t.Fatalf("approval row: %v", step)
	}
	patch := byKind["recovery_patch"]
	if patch["title"] != "Refund $49.00" || patch["runId"] != runID || patch["workflowId"] != workflowID ||
		patch["requester"].(map[string]any)["kind"] != "agent" {
		t.Fatalf("recovery patch row: %v", patch)
	}
	// Today: the decider's approval and form submission; the owner's recovery approval.
	if decided := data["decidedToday"].(map[string]any); decided["byYou"] != 2.0 || decided["byOthers"] != 1.0 {
		t.Fatalf("decided today: %v", decided)
	}
	if res := h.callWithHeaders("GET", "/v1/needs-you?dayStart=2020-01-01T00:00:00Z", nil, "", as(decider)); res.status != 400 {
		t.Fatalf("a day start outside 48 hours: %d", res.status)
	}

	// Default solo mode offers the owner their own agent's tool approval and recovery patch.
	soloOwnerInbox := h.callWithHeaders("GET", "/v1/needs-you", nil, "", as(owner)).body["data"].(map[string]any)
	seenSoloTool, seenSoloRecovery := false, false
	for _, raw := range soloOwnerInbox["items"].([]any) {
		item := raw.(map[string]any)
		if item["id"] == approvalID {
			seenSoloTool = true
		}
		if item["kind"] == "recovery_patch" {
			seenSoloRecovery = true
		}
	}
	if !seenSoloTool || !seenSoloRecovery {
		t.Fatalf("solo mode should offer owner's tool approval and recovery patch: tool=%v recovery=%v", seenSoloTool, seenSoloRecovery)
	}

	// Enabling approvals.requireSecondPerson excludes the agent's owner from both.
	if res := h.call("POST", "/org/config", map[string]any{"key": "approvals.requireSecondPerson", "value": true}, ""); res.status != 200 {
		t.Fatalf("enable second-person approvals: %d %+v", res.status, res.body)
	}
	ownerInbox := h.callWithHeaders("GET", "/v1/needs-you", nil, "", as(owner)).body["data"].(map[string]any)
	for _, raw := range ownerInbox["items"].([]any) {
		if item := raw.(map[string]any); item["kind"] == "recovery_patch" || item["id"] == approvalID {
			t.Fatalf("the agent's owner was offered %s: %v", item["kind"], raw)
		}
	}

	detail := h.callWithHeaders("GET", "/v1/needs-you/tool-approvals/"+approvalID, nil, "", as(decider))
	if detail.status != 200 {
		t.Fatalf("detail: %d %v", detail.status, detail.body)
	}
	view := detail.body["data"].(map[string]any)
	approval := view["approval"].(map[string]any)
	if approval["status"] != "pending" || approval["title"] != "Refund $49.00" || approval["paramsDigest"] != "digest-1" ||
		!reflect.DeepEqual(approval["params"], map[string]any{"amount": 4900.0, "apiKey": "[REDACTED]"}) ||
		!reflect.DeepEqual(approval["maskedPaths"], []any{"apiKey"}) || view["canDecide"] != true {
		t.Fatalf("detail approval: %v", view)
	}
	approvers := []string{}
	for _, raw := range view["approvers"].([]any) {
		approvers = append(approvers, raw.(map[string]any)["id"].(string))
	}
	if !reflect.DeepEqual(approvers, []string{decider, starter}) && !reflect.DeepEqual(approvers, []string{starter, decider}) {
		t.Fatalf("approvers: %v", approvers)
	}
	reasons := map[string]string{}
	for _, raw := range view["excluded"].([]any) {
		entry := raw.(map[string]any)
		reasons[entry["actor"].(map[string]any)["id"].(string)] = entry["reason"].(string)
	}
	if !reflect.DeepEqual(reasons, map[string]string{owner: "owns_agent", saver: "saved_version"}) {
		t.Fatalf("excluded: %v", view["excluded"])
	}
	if view["ifDenied"] != "error_path" {
		t.Fatalf("if denied: %v", view["ifDenied"])
	}
	prior := view["priorSteps"].(map[string]any)
	steps := prior["steps"].([]any)
	if prior["total"] != 2.0 || len(steps) != 2 || steps[0].(map[string]any)["title"] != "Read the charge" ||
		steps[1].(map[string]any)["title"] != "ticket" || steps[0].(map[string]any)["tool"] != "http.request" ||
		steps[0].(map[string]any)["writes"] != false {
		t.Fatalf("prior steps: %v", prior)
	}
	earlier := view["earlierDecisions"].(map[string]any)
	if earlier["approved"] != 1.0 || earlier["denied"] != 1.0 {
		t.Fatalf("earlier decisions: %v", earlier)
	}
	recent := earlier["recent"].([]any)
	statuses := map[string]bool{}
	for _, raw := range recent {
		entry := raw.(map[string]any)
		statuses[entry["status"].(string)] = true
		if entry["decidedAt"] == nil || entry["decidedBy"].(map[string]any)["kind"] != "person" {
			t.Fatalf("earlier decision: %v", entry)
		}
	}
	if len(recent) != 2 || !statuses["approved"] || recent[0].(map[string]any)["status"] != "approved" {
		t.Fatalf("recent earlier decisions: %v", recent)
	}
	if raw, _ := json.Marshal(view); strings.Contains(string(raw), "secret") {
		t.Fatalf("detail leaked a secret-shaped value: %s", raw)
	}

	if res := h.callWithHeaders("GET", "/v1/needs-you/tool-approvals/"+approvalID, nil, "", as(owner)); res.status != 200 ||
		res.body["data"].(map[string]any)["canDecide"] != false {
		t.Fatalf("a requester could decide: %d %v", res.status, res.body)
	}
	// Without members.read the roster of who may decide stays hidden.
	reader := "reader-" + s
	exec(`INSERT INTO org_roles (id, org_id, name, inherits_from, granted_permissions) VALUES ($1, $2, 'run-reader', 'viewer', '["runs.read"]')`,
		"role-reader-"+s, h.org)
	exec(`INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, 'run-reader')`, "m-"+reader, h.org, reader)
	if res := h.callWithHeaders("GET", "/v1/needs-you/tool-approvals/"+approvalID, nil, "", as(reader)); res.status != 200 ||
		res.body["data"].(map[string]any)["approvers"] != nil {
		t.Fatalf("approvers shown without members.read: %d %v", res.status, res.body)
	}
	if res := h.callWithHeaders("GET", "/v1/needs-you/tool-approvals/"+approvalID, nil, "", as(viewer)); res.status != 200 ||
		res.body["data"].(map[string]any)["canDecide"] != false {
		t.Fatalf("a viewer could decide: %d %v", res.status, res.body)
	}
	if res := h.callWithHeaders("GET", "/v1/needs-you/tool-approvals/"+approvalID, nil, "other-org-"+s, as(decider)); res.status != 404 && res.status != 403 {
		t.Fatalf("another organization read the approval: %d", res.status)
	}
	if res := h.callWithHeaders("GET", "/needs-you/tool-approvals/missing-"+s, nil, "", as(decider)); res.status != 404 {
		t.Fatalf("a missing approval: %d", res.status)
	}
}
