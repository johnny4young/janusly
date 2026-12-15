//go:build integration

package httpapi

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"sync"
	"testing"
	"time"

	"github.com/google/uuid"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/secretstore"
)

// Exercises Slack interactive decisions across workflow approvals, tool
// approvals, agent session gates, publish requests, and approval nudges
// delivering real Block Kit cards through a vault slack_webhook credential.
func TestSlackDecisionControlPlaneAndNudges(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	suffix := fmt.Sprint(time.Now().UnixNano())
	signingSecret := "slack-sign-" + suffix

	// Capture outbound Slack Block Kit alert cards.
	var mu sync.Mutex
	var receivedCards []map[string]any
	slackHook := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		var body map[string]any
		_ = json.Unmarshal(raw, &body)
		mu.Lock()
		receivedCards = append(receivedCards, body)
		mu.Unlock()
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer slackHook.Close()

	if res := h.call("POST", "/credentials", map[string]any{
		"name": "slack-signing", "kind": "slack_signing_secret", "secretValue": signingSecret,
	}, ""); res.status != 200 {
		t.Fatalf("signing cred: %d %+v", res.status, res.body)
	}
	if res := h.call("POST", "/credentials", map[string]any{
		"name": "ops-slack-hook", "kind": "slack_webhook", "secretValue": slackHook.URL,
	}, ""); res.status != 200 {
		t.Fatalf("webhook cred: %d %+v", res.status, res.body)
	}

	// Two members: editor-approver (editor) and viewer-only (viewer).
	for _, m := range []struct{ user, role string }{
		{"editor-approver", "editor"},
		{"viewer-only", "viewer"},
	} {
		if _, err := pool.Exec(ctx, `INSERT INTO org_members (id, org_id, user_id, role) VALUES (gen_random_uuid()::text, $1, $2, $3)`,
			h.org, m.user, m.role); err != nil {
			t.Fatalf("member %s: %v", m.user, err)
		}
	}

	res := h.call("POST", "/integrations/slack/interactions", map[string]any{
		"name": "decisions", "teamId": "TDEC", "signingCredentialName": "slack-signing",
		"userMappings": []any{
			map[string]any{"slackUserId": "UED", "userId": "editor-approver"},
			map[string]any{"slackUserId": "UVIEW", "userId": "viewer-only"},
		},
	}, "")
	if res.status != 200 {
		t.Fatalf("create slack connection: %d %+v", res.status, res.body)
	}
	connectionID := res.body["connection"].(map[string]any)["id"].(string)

	// Enable an alert policy for approval.stalled delivering to the vault slack_webhook.
	if res := h.call("POST", "/alerts/policies", map[string]any{
		"name": "nudge-to-slack", "trigger": "approval.stalled",
		"channels":        []any{map[string]any{"type": "slack", "params": map[string]any{"credential": "ops-slack-hook"}}},
		"cooldownSeconds": 60,
	}, ""); res.status != 200 {
		t.Fatalf("create alert policy: %d %+v", res.status, res.body)
	}

	postSlack := func(actionID, value, slackUser string, ts int64) (int, map[string]any) {
		body := slackBody(actionID, value, "TDEC", slackUser)
		req, _ := http.NewRequest("POST", h.server.URL+"/webhooks/slack/interactions/"+connectionID,
			bytes.NewReader([]byte(body)))
		req.Header.Set("content-type", "application/x-www-form-urlencoded")
		req.Header.Set("x-slack-request-timestamp", fmt.Sprint(ts))
		req.Header.Set("x-slack-signature", slackSign(signingSecret, body, ts))
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatalf("slack callback: %v", err)
		}
		defer resp.Body.Close()
		raw, _ := io.ReadAll(resp.Body)
		var parsed map[string]any
		_ = json.Unmarshal(raw, &parsed)
		return resp.StatusCode, parsed
	}
	waitFor := func(what string, check func() bool) {
		deadline := time.Now().Add(10 * time.Second)
		for !check() {
			if time.Now().After(deadline) {
				t.Fatalf("timed out waiting for %s", what)
			}
			time.Sleep(50 * time.Millisecond)
		}
	}

	// Nudge intervals have a 60 s floor, so the test makes a gate's wakeup due.
	makeGateDue := func(runID, field, reason string) {
		waitFor("approval gate waiting", func() bool {
			var status string
			_ = pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'gate'`, runID).Scan(&status)
			return status == "waiting"
		})
		due := domain.FormatWaitingInstant(time.Now().Add(-time.Second))
		if _, err := pool.Exec(ctx, `
			UPDATE run_nodes SET state_json = jsonb_set(state_json, ARRAY['waiting', $2::text], to_jsonb($3::text))
			WHERE run_id = $1 AND node_id = 'gate'`, runID, field, due); err != nil {
			t.Fatalf("make %s due: %v", field, err)
		}
		if _, err := pool.Exec(ctx, `
			UPDATE run_wakeups SET wake_at = $2::timestamptz, reason = $3
			WHERE run_node_id = (SELECT id FROM run_nodes WHERE run_id = $1 AND node_id = 'gate')`, runID, due, reason); err != nil {
			t.Fatalf("make %s wakeup due: %v", reason, err)
		}
	}

	// 1) Workflow approval node with smart nudges → Slack card → approve via Slack.
	approvalWF := map[string]any{
		"id": "wf-nudge-" + suffix, "name": "NudgeApproval", "dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "gate", "type": "approval",
				"config": map[string]any{
					"message":           "Approve production change",
					"assignee":          "editor-approver",
					"nudgeEveryMs":      domain.MinApprovalNudgeEveryMS,
					"maxNudges":         2,
					"decisionTimeoutMs": 300_000,
					"onTimeout":         "fail",
				},
			},
			map[string]any{"id": "done", "type": "noop", "config": map[string]any{}},
		},
		"edges": []any{map[string]any{"from": "gate", "to": "done"}},
	}
	startRes := h.call("POST", "/v1/start", map[string]any{"workflow": approvalWF}, "")
	runID := extractRunID(t, startRes)
	makeGateDue(runID, "nextNudgeAt", "approval_nudge")

	waitFor("approval nudge delivered to Slack", func() bool {
		mu.Lock()
		defer mu.Unlock()
		return len(receivedCards) >= 1
	})
	mu.Lock()
	firstCard := receivedCards[0]
	mu.Unlock()
	blocks, _ := firstCard["blocks"].([]any)
	if len(blocks) != 3 {
		t.Fatalf("expected 3 Block Kit blocks with interactive buttons, got %+v", firstCard)
	}
	actionsBlock := blocks[2].(map[string]any)
	firstBtn := actionsBlock["elements"].([]any)[0].(map[string]any)
	if firstBtn["action_id"] != engine.SlackActionNodeApprovalApprove || firstBtn["value"] != runID+":gate" {
		t.Fatalf("unexpected button payload: %+v", firstBtn)
	}

	// Viewer cannot approve via Slack.
	now := time.Now().Unix()
	if st, _ := postSlack(engine.SlackActionNodeApprovalApprove, runID+":gate", "UVIEW", now); st != 403 {
		t.Fatalf("viewer approval must 403: %d", st)
	}
	// Editor approves via Slack → run completes, redelivery dedupes.
	if st, body := postSlack(engine.SlackActionNodeApprovalApprove, runID+":gate", "UED", now); st != 200 || body["ok"] != true {
		t.Fatalf("editor slack approval: %d %+v", st, body)
	}
	if st, body := postSlack(engine.SlackActionNodeApprovalApprove, runID+":gate", "UED", now); st != 200 || body["duplicate"] != true {
		t.Fatalf("exact redelivery must dedupe: %d %+v", st, body)
	}
	h.waitRun(runID, "succeeded")

	// 2) Human form must fail closed against Slack node approval buttons.
	formWF := map[string]any{
		"id": "wf-form-" + suffix, "name": "Form", "dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "form", "type": "human_form",
				"config": map[string]any{
					"title": "Need reason",
					"schema": map[string]any{
						"type":       "object",
						"properties": map[string]any{"reason": map[string]any{"type": "string"}},
						"required":   []any{"reason"},
					},
				},
			},
		},
		"edges": []any{},
	}
	formRunID := extractRunID(t, h.call("POST", "/v1/start", map[string]any{"workflow": formWF}, ""))
	waitFor("form node waiting", func() bool {
		var status string
		_ = pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'form'`, formRunID).Scan(&status)
		return status == "waiting"
	})
	if st, body := postSlack(engine.SlackActionNodeApprovalApprove, formRunID+":form", "UED", now+1); st != 409 || body["code"] != "approval_kind_mismatch" {
		t.Fatalf("human_form must fail closed on Slack approval button: %d %+v", st, body)
	}

	// 3) Agent session gate decided via Slack.
	clientID := "cli_" + uuid.NewString()
	sessionID := "ses_" + uuid.NewString()
	gateID := uuid.NewString()
	digest := sha256.Sum256([]byte(clientID))
	if _, err := pool.Exec(ctx, `
		INSERT INTO agent_clients (id, org_id, name, token_digest, token_last4, capabilities, created_by, expires_at)
		VALUES ($1, $2, 'claude-code', $3, '1234', ARRAY['report'], 'other-creator', now() + interval '1 day')`,
		clientID, h.org, digest[:]); err != nil {
		t.Fatalf("agent_client: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO agent_sessions (id, org_id, agent_client_id, runtime, external_session_id, status, started_at, last_event_at)
		VALUES ($1, $2, $3, 'claude-code', 'ext-1', 'running', now(), now())`,
		sessionID, h.org, clientID); err != nil {
		t.Fatalf("agent_session: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO agent_session_gates (id, org_id, agent_client_id, session_id, tool_use_id, tool, status, expires_at)
		VALUES ($1, $2, $3, $4, 'tu-1', 'Bash', 'pending', now() + interval '5 minutes')`,
		gateID, h.org, clientID, sessionID); err != nil {
		t.Fatalf("agent_session_gate: %v", err)
	}
	if st, body := postSlack(engine.SlackActionAgentGateApprove, gateID, "UED", now+2); st != 200 || body["ok"] != true {
		t.Fatalf("slack agent gate approve: %d %+v", st, body)
	}
	var gateStatus, gateDecider string
	_ = pool.QueryRow(ctx, `SELECT status, COALESCE(decided_by, '') FROM agent_session_gates WHERE id = $1`, gateID).Scan(&gateStatus, &gateDecider)
	if gateStatus != "approved" || gateDecider != "editor-approver" {
		t.Fatalf("gate after slack approve: status=%s decider=%s", gateStatus, gateDecider)
	}

	// 4) Tool approval decided via Slack (with stale digest rejected and valid digest approved).
	toolTarget := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer toolTarget.Close()
	if res := h.call("POST", "/org/tool-approval-policy", map[string]any{"tool": "http.request", "required": true}, ""); res.status != 200 {
		t.Fatalf("enable tool approval policy: %d %+v", res.status, res.body)
	}
	toolWF := map[string]any{
		"id": "wf-tool-slack-" + suffix, "name": "ToolSlack", "dslVersion": "1.0",
		"nodes": []any{map[string]any{
			"id": "call", "type": "http", "config": map[string]any{"url": toolTarget.URL, "method": "POST", "body": map[string]any{"k": "v"}},
		}},
		"edges": []any{},
	}
	// A workflow-filtered policy must still match the tool approval card.
	if res := h.call("POST", "/alerts/policies", map[string]any{
		"name": "tool-approval-to-slack", "trigger": "tool_approval.requested",
		"parameters":      map[string]any{"workflowIds": []any{toolWF["id"]}},
		"channels":        []any{map[string]any{"type": "slack", "params": map[string]any{"credential": "ops-slack-hook"}}},
		"cooldownSeconds": 60,
	}, ""); res.status != 200 {
		t.Fatalf("create tool approval policy: %d %+v", res.status, res.body)
	}
	toolRunID := extractRunID(t, h.call("POST", "/v1/start", map[string]any{"workflow": toolWF}, ""))
	var approvalID, paramsDigest string
	waitFor("tool approval pending", func() bool {
		err := pool.QueryRow(ctx, `SELECT id, params_digest FROM tool_approval_requests WHERE run_id = $1 AND status = 'pending'`, toolRunID).Scan(&approvalID, &paramsDigest)
		return err == nil && approvalID != ""
	})
	waitFor("filtered tool approval card delivered to Slack", func() bool {
		mu.Lock()
		defer mu.Unlock()
		for _, card := range receivedCards {
			blocks, _ := card["blocks"].([]any)
			if len(blocks) != 3 {
				continue
			}
			elements, _ := blocks[2].(map[string]any)["elements"].([]any)
			if len(elements) > 0 && elements[0].(map[string]any)["value"] == approvalID+":"+paramsDigest {
				return true
			}
		}
		return false
	})
	if st, body := postSlack(engine.SlackActionToolApprovalApprove, approvalID+":wrong-digest", "UED", now+3); st != 409 || body["code"] != "tool_approval_stale" {
		t.Fatalf("stale paramsDigest must 409: %d %+v", st, body)
	}
	if st, body := postSlack(engine.SlackActionToolApprovalApprove, approvalID+":"+paramsDigest, "UED", now+4); st != 200 || body["ok"] != true {
		t.Fatalf("slack tool approval: %d %+v", st, body)
	}
	h.waitRun(toolRunID, "succeeded")

	// 5) Publish request rejected via Slack (verifying workflows.write RBAC + settlement).
	pubWFID := "wf-pub-slack-" + suffix
	draftID := "drf_" + uuid.NewString()
	qualID := "qal_" + uuid.NewString()
	pubReqID := "pub_" + uuid.NewString()
	draftDoc := fmt.Sprintf(`{"id":%q,"name":"Pub","dslVersion":"1.0","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]}`, pubWFID)
	digest64 := "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	if _, err := pool.Exec(ctx, `
		INSERT INTO workflow_drafts (id, org_id, workflow_id, base_version_id, document, digest, created_by)
		VALUES ($1, $2, $3, NULL, $4::jsonb, $5, 'other-creator')`,
		draftID, h.org, pubWFID, draftDoc, digest64); err != nil {
		t.Fatalf("workflow_draft: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO draft_qualifications (id, org_id, draft_id, digest, status, checks, fixture_runs, created_by, completed_at)
		VALUES ($1, $2, $3, $4, 'passed', '[]'::jsonb, '[]'::jsonb, 'other-creator', now())`,
		qualID, h.org, draftID, digest64); err != nil {
		t.Fatalf("draft_qualification: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO publish_requests (id, org_id, workflow_id, draft_id, qualification_id, reasons, requested_by, on_behalf_of, drafted_by, status, expires_at)
		VALUES ($1, $2, $3, $4, $5, ARRAY['first_publish'], 'agent:cli', 'other-creator', 'other-creator', 'pending', now() + interval '1 hour')`,
		pubReqID, h.org, pubWFID, draftID, qualID); err != nil {
		t.Fatalf("publish_request: %v", err)
	}
	if st, body := postSlack(engine.SlackActionPublishReject, pubReqID, "UED", now+5); st != 200 || body["ok"] != true {
		t.Fatalf("slack publish reject: %d %+v", st, body)
	}
	var pubStatus, pubDecider string
	_ = pool.QueryRow(ctx, `SELECT status, COALESCE(decided_by, '') FROM publish_requests WHERE id = $1`, pubReqID).Scan(&pubStatus, &pubDecider)
	if pubStatus != "rejected" || pubDecider != "editor-approver" {
		t.Fatalf("publish request after slack reject: status=%s decider=%s", pubStatus, pubDecider)
	}

	// 6) Publish request approved & published via Slack (with real workflow version creation).
	pubApproveWFID := "wf-pub-approve-" + suffix
	draftApproveID := "drf_" + uuid.NewString()
	qualApproveID := "qal_" + uuid.NewString()
	pubApproveReqID := "pub_" + uuid.NewString()
	approveDoc := fmt.Sprintf(`{"id":%q,"name":"PubApprove","dslVersion":"1.0","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]}`, pubApproveWFID)
	if _, err := pool.Exec(ctx, `
		INSERT INTO workflow_drafts (id, org_id, workflow_id, base_version_id, document, digest, created_by)
		VALUES ($1, $2, $3, NULL, $4::jsonb, $5, 'other-creator')`,
		draftApproveID, h.org, pubApproveWFID, approveDoc, digest64); err != nil {
		t.Fatalf("workflow_draft approve: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO draft_qualifications (id, org_id, draft_id, digest, status, checks, fixture_runs, created_by, completed_at)
		VALUES ($1, $2, $3, $4, 'passed', '[]'::jsonb, '[]'::jsonb, 'other-creator', now())`,
		qualApproveID, h.org, draftApproveID, digest64); err != nil {
		t.Fatalf("draft_qualification approve: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO publish_requests (id, org_id, workflow_id, draft_id, qualification_id, reasons, requested_by, on_behalf_of, drafted_by, status, expires_at)
		VALUES ($1, $2, $3, $4, $5, ARRAY['first_publish'], 'agent:cli', 'other-creator', 'other-creator', 'pending', now() + interval '1 hour')`,
		pubApproveReqID, h.org, pubApproveWFID, draftApproveID, qualApproveID); err != nil {
		t.Fatalf("publish_request approve: %v", err)
	}
	if st, body := postSlack(engine.SlackActionPublishApprove, pubApproveReqID, "UED", now+6); st != 200 || body["ok"] != true {
		t.Fatalf("slack publish approve: %d %+v", st, body)
	}
	var pubAppStatus, pubAppVersionID string
	_ = pool.QueryRow(ctx, `SELECT status, COALESCE(published_version_id, '') FROM publish_requests WHERE id = $1`, pubApproveReqID).Scan(&pubAppStatus, &pubAppVersionID)
	if pubAppStatus != "published" || pubAppVersionID == "" {
		t.Fatalf("publish request after slack approve: status=%s versionId=%s", pubAppStatus, pubAppVersionID)
	}

	// 7) Workflow approval node rejected via Slack cancels the run.
	rejectWF := map[string]any{
		"id": "wf-reject-" + suffix, "name": "RejectApproval", "dslVersion": "1.0",
		"nodes": []any{map[string]any{
			"id": "gate", "type": "approval",
			"config": map[string]any{"message": "Approve or cancel?"},
		}},
		"edges": []any{},
	}
	rejectRunID := extractRunID(t, h.call("POST", "/v1/start", map[string]any{"workflow": rejectWF}, ""))
	waitFor("reject approval waiting", func() bool {
		var status string
		_ = pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'gate'`, rejectRunID).Scan(&status)
		return status == "waiting"
	})
	if st, body := postSlack(engine.SlackActionNodeApprovalReject, rejectRunID+":gate", "UED", now+7); st != 200 || body["ok"] != true {
		t.Fatalf("slack approval reject: %d %+v", st, body)
	}
	h.waitRun(rejectRunID, "cancelled")

	// 8) Approval node exhausts maxNudges and falls through to approval_timeout.
	timeoutWF := map[string]any{
		"id": "wf-nudge-timeout-" + suffix, "name": "NudgeTimeout", "dslVersion": "1.0",
		"nodes": []any{map[string]any{
			"id": "gate", "type": "approval",
			"config": map[string]any{
				"message":           "Short deadline after nudges",
				"nudgeEveryMs":      domain.MinApprovalNudgeEveryMS,
				"maxNudges":         1,
				"decisionTimeoutMs": 300_000,
				"onTimeout":         "fail",
			},
		}},
		"edges": []any{},
	}
	timeoutRunID := extractRunID(t, h.call("POST", "/v1/start", map[string]any{"workflow": timeoutWF}, ""))
	makeGateDue(timeoutRunID, "nextNudgeAt", "approval_nudge")
	var nudgeEvents, timeoutEvents int
	waitFor("approval nudge recorded", func() bool {
		_ = pool.QueryRow(ctx, `SELECT count(*) FROM run_events WHERE run_id = $1 AND type = 'approval.nudged'`, timeoutRunID).Scan(&nudgeEvents)
		return nudgeEvents == 1
	})
	makeGateDue(timeoutRunID, "deadlineAt", "approval_timeout")
	h.waitRun(timeoutRunID, "failed")
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM run_events WHERE run_id = $1 AND type = 'approval.nudged'`, timeoutRunID).Scan(&nudgeEvents)
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM run_events WHERE run_id = $1 AND type = 'approval.timed_out'`, timeoutRunID).Scan(&timeoutEvents)
	if nudgeEvents != 1 || timeoutEvents != 1 {
		t.Fatalf("expected 1 approval.nudged and 1 approval.timed_out, got nudges=%d timeouts=%d", nudgeEvents, timeoutEvents)
	}
}
