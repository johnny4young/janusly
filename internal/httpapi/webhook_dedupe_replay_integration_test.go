//go:build integration

package httpapi

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/secretstore"
)

func TestWebhookResourceScopedDeduplicationIntegration(t *testing.T) {
	h := newAPIHarness(t)
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	suffix := fmt.Sprint(time.Now().UnixNano())
	pool := testPool(t)
	ctx := context.Background()

	ghSecret := "gh-dedupe-secret-" + suffix
	if res := h.call("POST", "/credentials", map[string]any{
		"name": "gh-dedupe-cred", "kind": "github_webhook_secret", "secretValue": ghSecret,
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create credential: %d %+v", res.status, res.body)
	}

	wfID := "wf-gh-dedupe-" + suffix
	if res := h.call("POST", "/v1/workflows/save", map[string]any{
		"id":         wfID,
		"name":       "GitHub PR Dedupe",
		"dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "on_github", "type": "webhook_received",
				"config": map[string]any{
					"provider":            "github",
					"webhookCredential":   "gh-dedupe-cred",
					"allowedEvents":       []string{"pull_request"},
					"dedupeKeyExpr":       "{{trigger.pullRequest.id}}",
					"dedupeWindowSeconds": 1,
				},
			},
			map[string]any{
				"id": "echo", "type": "transform",
				"config": map[string]any{"mapping": map[string]any{
					"prId":   "{{context.on_github.output.event.pullRequest.id}}",
					"action": "{{context.on_github.output.event.action}}",
				}},
			},
		},
		"edges": []any{map[string]any{"from": "on_github", "to": "echo"}},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("save workflow: %d %+v", res.status, res.body)
	}
	callbackURL := h.server.URL + "/webhooks/inbound/github/" + wfID + "/on_github"

	// 1. Bad signature must fail 403 before touching trigger_resource_dedupes.
	// Long enough that a random run id or hash cannot contain it by chance.
	pr1Opened := `{"action":"opened","repository":{"full_name":"acme/janusly","name":"janusly"},"pull_request":{"id":9001900190,"number":7,"title":"PR 1","state":"open"}}`
	if st, _ := postRawWebhook(t, callbackURL, pr1Opened, map[string]string{
		"X-GitHub-Delivery":   "deliv-bad-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256("wrong-secret", pr1Opened),
	}); st != http.StatusForbidden {
		t.Fatalf("expected 403 for bad signature, got %d", st)
	}
	var claimCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM trigger_resource_dedupes WHERE org_id = $1 AND workflow_id = $2`, h.org, wfID).Scan(&claimCount); err != nil {
		t.Fatalf("count dedupes after bad sig: %v", err)
	}
	if claimCount != 0 {
		t.Fatalf("unsigned delivery must not claim dedupe slot, found %d rows", claimCount)
	}

	// 2. First signed webhook for PR 9001900190 starts run1.
	st, resp1 := postRawWebhook(t, callbackURL, pr1Opened, map[string]string{
		"X-GitHub-Delivery":   "deliv-1-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, pr1Opened),
	})
	if st != http.StatusOK || resp1["ok"] != true || resp1["runId"] == nil {
		t.Fatalf("first signed webhook failed: %d %+v", st, resp1)
	}
	run1 := resp1["runId"].(string)

	// 3. Distinct signed webhook (different body & delivery id) for the SAME PR 9001900190 within window dedupes.
	pr1Sync := `{"action":"synchronize","repository":{"full_name":"acme/janusly","name":"janusly"},"pull_request":{"id":9001900190,"number":7,"title":"PR 1 updated","state":"open"}}`
	st, resp2 := postRawWebhook(t, callbackURL, pr1Sync, map[string]string{
		"X-GitHub-Delivery":   "deliv-2-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, pr1Sync),
	})
	if st != http.StatusOK || resp2["ok"] != true || resp2["deduplicated"] != true || resp2["existingRunId"] != run1 {
		t.Fatalf("expected 200 resource deduplicated with existingRunId=%s, got %d %+v", run1, st, resp2)
	}
	var runCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM runs WHERE org_id = $1 AND workflow_id = $2`, h.org, wfID).Scan(&runCount); err != nil {
		t.Fatalf("count runs: %v", err)
	}
	if runCount != 1 {
		t.Fatalf("deduplicated webhook must not start a second run, got %d runs", runCount)
	}

	// Verify auditable trigger.deduplicated row with zero secret/raw key leakage.
	var auditMetaRaw []byte
	if err := pool.QueryRow(ctx, `
		SELECT metadata FROM audit_logs
		WHERE org_id = $1 AND action = 'trigger.deduplicated' AND target_id = $2`,
		h.org, resp2["triggerEventId"]).Scan(&auditMetaRaw); err != nil {
		t.Fatalf("expected trigger.deduplicated audit row: %v", err)
	}
	auditMetaText := string(auditMetaRaw)
	if !strings.Contains(auditMetaText, run1) || strings.Contains(auditMetaText, ghSecret) || strings.Contains(auditMetaText, "9001900190") {
		t.Fatalf("unexpected trigger.deduplicated audit metadata: %s", auditMetaText)
	}

	// 4. Distinct resource key (PR 9002) within the same window starts a new run.
	pr2Opened := `{"action":"opened","repository":{"full_name":"acme/janusly","name":"janusly"},"pull_request":{"id":9002,"number":8,"title":"PR 2","state":"open"}}`
	st, resp3 := postRawWebhook(t, callbackURL, pr2Opened, map[string]string{
		"X-GitHub-Delivery":   "deliv-3-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, pr2Opened),
	})
	if st != http.StatusOK || resp3["ok"] != true || resp3["runId"] == nil || resp3["runId"] == run1 {
		t.Fatalf("distinct resource key should start a new run, got %d %+v", st, resp3)
	}

	// 5. After window expires (1s), a new signed delivery for PR 9001900190 starts a new run.
	time.Sleep(1150 * time.Millisecond)
	pr1Reopened := `{"action":"reopened","repository":{"full_name":"acme/janusly","name":"janusly"},"pull_request":{"id":9001900190,"number":7,"title":"PR 1 reopened","state":"open"}}`
	st, resp4 := postRawWebhook(t, callbackURL, pr1Reopened, map[string]string{
		"X-GitHub-Delivery":   "deliv-4-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, pr1Reopened),
	})
	if st != http.StatusOK || resp4["ok"] != true || resp4["runId"] == nil || resp4["runId"] == run1 {
		t.Fatalf("expected new run after dedupe window expiry, got %d %+v", st, resp4)
	}
}

func TestHistoricalTriggerEventListAndValidationReplayIntegration(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	h := newAPIHarness(t)
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	suffix := fmt.Sprint(time.Now().UnixNano())
	pool := testPool(t)
	ctx := context.Background()

	var writeHits atomic.Int32
	downstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodPost {
			writeHits.Add(1)
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	t.Cleanup(downstream.Close)

	hmacSecret := "replay-hmac-secret-" + suffix
	if res := h.call("POST", "/credentials", map[string]any{
		"name": "replay-hmac-cred", "kind": "webhook_secret", "secretValue": hmacSecret,
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create credential: %d %+v", res.status, res.body)
	}

	wfID := "wf-replay-src-" + suffix
	if res := h.call("POST", "/v1/workflows/save", map[string]any{
		"id":         wfID,
		"name":       "Order Intake",
		"dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "on_hook", "type": "webhook_received",
				"config": map[string]any{
					"provider":          "generic_hmac",
					"webhookCredential": "replay-hmac-cred",
				},
			},
			map[string]any{
				"id": "echo", "type": "transform",
				"config": map[string]any{"mapping": map[string]any{
					"orderId": "{{context.on_hook.output.event.data.orderId}}",
				}},
			},
		},
		"edges": []any{map[string]any{"from": "on_hook", "to": "echo"}},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("save workflow: %d %+v", res.status, res.body)
	}

	otherWfID := "wf-replay-other-" + suffix
	if res := h.call("POST", "/v1/workflows/save", map[string]any{
		"id":         otherWfID,
		"name":       "Other Workflow",
		"dslVersion": "1.0",
		"nodes":      []any{map[string]any{"id": "n1", "type": "noop", "config": map[string]any{}}},
		"edges":      []any{},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("save other workflow: %d %+v", res.status, res.body)
	}

	callbackURL := h.server.URL + "/webhooks/inbound/generic_hmac/" + wfID + "/on_hook"
	rawSecretValue := "super-secret-leak-check-" + suffix
	body := fmt.Sprintf(`{"id":"evt-%s","type":"order.created","orderId":"ord-77","apiKey":%q}`, suffix, rawSecretValue)
	st, ingestResp := postRawWebhook(t, callbackURL, body, map[string]string{
		"X-Janusly-Signature": signInboundJanusly(hmacSecret, body, time.Now().UTC().Unix()),
	})
	if st != http.StatusOK || ingestResp["triggerEventId"] == nil || ingestResp["runId"] == nil {
		t.Fatalf("ingest webhook failed: %d %+v", st, ingestResp)
	}
	eventID := ingestResp["triggerEventId"].(string)
	origRunID := ingestResp["runId"].(string)
	h.waitRun(origRunID, "succeeded")

	// 1. List historical trigger events for this workflow.
	listRes := h.call("GET", "/v1/workflows/"+wfID+"/trigger-events?limit=10", nil, "")
	if listRes.status != http.StatusOK {
		t.Fatalf("list trigger events: %d %+v", listRes.status, listRes.body)
	}
	listData := listRes.body["data"].(map[string]any)
	events := listData["events"].([]any)
	if len(events) != 1 {
		t.Fatalf("expected 1 trigger event, got %d: %+v", len(events), events)
	}
	ev := events[0].(map[string]any)
	if ev["id"] != eventID || ev["nodeId"] != "on_hook" || ev["provider"] != "generic_hmac" ||
		ev["eventType"] != "order.created" || ev["runId"] != origRunID {
		t.Fatalf("unexpected trigger event summary: %+v", ev)
	}
	preview := ev["payloadPreview"].(string)
	if !strings.Contains(preview, "ord-77") {
		t.Fatalf("expected payload preview to include orderId, got %s", preview)
	}
	if strings.Contains(preview, rawSecretValue) || strings.Contains(preview, hmacSecret) {
		t.Fatalf("secret value leaked into payloadPreview: %s", preview)
	}

	// 2. Cross-tenant list and replay must return 404.
	foreignOrg := "foreign-org-" + suffix
	if _, err := pool.Exec(ctx, `INSERT INTO organizations (id, owner_user_id, name, plan) VALUES ($1, 'foreign-user', 'Foreign', 'free')`, foreignOrg); err != nil {
		t.Fatalf("seed foreign org: %v", err)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, 'foreign-user', 'admin')`, "m-"+foreignOrg, foreignOrg); err != nil {
		t.Fatalf("seed foreign member: %v", err)
	}
	foreignCall := func(method, path string, payload any) apiResponse {
		t.Helper()
		var bodyReader *strings.Reader
		if payload != nil {
			b, _ := json.Marshal(payload)
			bodyReader = strings.NewReader(string(b))
		} else {
			bodyReader = strings.NewReader("")
		}
		req, _ := http.NewRequest(method, h.server.URL+path, bodyReader)
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("x-org-id", foreignOrg)
		req.Header.Set("x-user-id", "foreign-user")
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatalf("foreign call %s %s: %v", method, path, err)
		}
		defer resp.Body.Close()
		var decoded map[string]any
		_ = json.NewDecoder(resp.Body).Decode(&decoded)
		return apiResponse{status: resp.StatusCode, body: decoded}
	}
	if res := foreignCall("GET", "/v1/workflows/"+wfID+"/trigger-events", nil); res.status != http.StatusNotFound {
		t.Fatalf("cross-tenant trigger-events list must 404, got %d %+v", res.status, res.body)
	}
	if res := foreignCall("POST", "/v1/workflows/"+wfID+"/replay-event", map[string]any{"triggerEventId": eventID}); res.status != http.StatusNotFound {
		t.Fatalf("cross-tenant replay-event must 404, got %d %+v", res.status, res.body)
	}
	if res := h.call("POST", "/v1/workflows/"+otherWfID+"/replay-event", map[string]any{"triggerEventId": eventID}, ""); res.status != http.StatusNotFound {
		t.Fatalf("cross-workflow replay-event must 404, got %d %+v", res.status, res.body)
	}

	// 3. 1-Click replay with draft workflow containing a write-side HTTP POST suppresses writes!
	draftWorkflow := map[string]any{
		"id":         wfID,
		"name":       "Order Intake Draft",
		"dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "on_hook", "type": "webhook_received",
				"config": map[string]any{
					"provider":          "generic_hmac",
					"webhookCredential": "replay-hmac-cred",
				},
			},
			map[string]any{
				"id": "draft_transform", "type": "transform",
				"config": map[string]any{"mapping": map[string]any{
					"replayedOrder": "{{context.on_hook.output.event.data.orderId}}",
				}},
			},
			map[string]any{
				"id": "write_side_post", "type": "http",
				"config": map[string]any{
					"method": "POST",
					"url":    downstream.URL + "/charge",
					"body":   map[string]any{"orderId": "{{context.draft_transform.output.replayedOrder}}"},
				},
			},
		},
		"edges": []any{
			map[string]any{"from": "on_hook", "to": "draft_transform"},
			map[string]any{"from": "draft_transform", "to": "write_side_post"},
		},
	}

	replayRes := h.call("POST", "/v1/workflows/"+wfID+"/replay-event", map[string]any{
		"triggerEventId": eventID,
		"workflow":       draftWorkflow,
	}, "")
	if replayRes.status != http.StatusOK {
		t.Fatalf("draft replay-event failed: %d %+v", replayRes.status, replayRes.body)
	}
	replayData := replayRes.body["data"].(map[string]any)
	replayRunID := replayData["runId"].(string)
	if replayData["replayMode"] != "validation" || replayData["sourceTriggerEventId"] != eventID {
		t.Fatalf("unexpected replay response: %+v", replayData)
	}
	h.waitRun(replayRunID, "succeeded")

	if hits := writeHits.Load(); hits != 0 {
		t.Fatalf("validation-mode replay MUST suppress write-side HTTP POST, got %d hits", hits)
	}

	var dbReplayMode string
	if err := pool.QueryRow(ctx, `SELECT coalesce(replay_mode, '') FROM runs WHERE org_id = $1 AND id = $2`, h.org, replayRunID).Scan(&dbReplayMode); err != nil {
		t.Fatalf("query replay_mode: %v", err)
	}
	if dbReplayMode != "validation" {
		t.Fatalf("expected runs.replay_mode='validation', got %q", dbReplayMode)
	}

	var transformStateRaw, writeStateRaw []byte
	if err := pool.QueryRow(ctx, `SELECT state_json FROM run_nodes WHERE run_id = $1 AND node_id = 'draft_transform'`, replayRunID).Scan(&transformStateRaw); err != nil {
		t.Fatalf("read draft_transform state: %v", err)
	}
	var transformState struct {
		Output map[string]any `json:"output"`
	}
	if err := json.Unmarshal(transformStateRaw, &transformState); err != nil || transformState.Output["replayedOrder"] != "ord-77" {
		t.Fatalf("draft transform did not receive historical trigger payload: %s", transformStateRaw)
	}
	if err := pool.QueryRow(ctx, `SELECT state_json FROM run_nodes WHERE run_id = $1 AND node_id = 'write_side_post'`, replayRunID).Scan(&writeStateRaw); err != nil {
		t.Fatalf("read write_side_post state: %v", err)
	}
	if !strings.Contains(string(writeStateRaw), `"validation_dry_run"`) {
		t.Fatalf("write_side_post was not recorded as validation_dry_run: %s", writeStateRaw)
	}

	// Verify audit row workflow.trigger_event.replayed and untouched source trigger_event.
	var replayAuditMeta []byte
	if err := pool.QueryRow(ctx, `
		SELECT metadata FROM audit_logs
		WHERE org_id = $1 AND action = 'workflow.trigger_event.replayed' AND target_id = $2
		ORDER BY created_at DESC LIMIT 1`, h.org, eventID).Scan(&replayAuditMeta); err != nil {
		t.Fatalf("expected workflow.trigger_event.replayed audit row: %v", err)
	}
	var replayAudit map[string]any
	if err := json.Unmarshal(replayAuditMeta, &replayAudit); err != nil ||
		replayAudit["runId"] != replayRunID || replayAudit["usingDraft"] != true || replayAudit["replayMode"] != "validation" {
		t.Fatalf("unexpected replay audit metadata: %s", replayAuditMeta)
	}
	var persistedRunID string
	if err := pool.QueryRow(ctx, `SELECT run_id FROM trigger_events WHERE org_id = $1 AND id = $2`, h.org, eventID).Scan(&persistedRunID); err != nil {
		t.Fatalf("check source trigger_event: %v", err)
	}
	if persistedRunID != origRunID {
		t.Fatalf("replay must not mutate source trigger_events.run_id: got %q, want %q", persistedRunID, origRunID)
	}

	// 4. Replay without draft workflow uses latest saved version in validation mode.
	savedReplayRes := h.call("POST", "/v1/workflows/"+wfID+"/replay-event", map[string]any{
		"triggerEventId": eventID,
	}, "")
	if savedReplayRes.status != http.StatusOK {
		t.Fatalf("latest-version replay-event failed: %d %+v", savedReplayRes.status, savedReplayRes.body)
	}
	savedReplayRunID := savedReplayRes.body["data"].(map[string]any)["runId"].(string)
	h.waitRun(savedReplayRunID, "succeeded")

	// 5. Replay enters through runstart: saved-only tenants refuse a draft.
	if _, err := pool.Exec(ctx, `INSERT INTO org_configs (id,org_id,key,value_json,category,description,value_type)
		VALUES ($1,$2,'runs.requireSavedWorkflow','true','runs','test','boolean')`, h.org+"-saved-only", h.org); err != nil {
		t.Fatalf("config: %v", err)
	}
	if res := h.call("POST", "/v1/workflows/"+wfID+"/replay-event", map[string]any{
		"triggerEventId": eventID, "workflow": draftWorkflow,
	}, ""); res.status != http.StatusForbidden || res.body["error"].(map[string]any)["code"] != "runs_adhoc_disabled" {
		t.Fatalf("saved-only tenant must refuse a draft replay: %d %+v", res.status, res.body)
	}
	if res := h.call("POST", "/v1/workflows/"+wfID+"/replay-event", map[string]any{"triggerEventId": eventID}, ""); res.status != http.StatusOK {
		t.Fatalf("saved-only tenant still replays the saved version: %d %+v", res.status, res.body)
	}
}

func TestWebhookResourceDedupeTakeoverAndPauseIntegration(t *testing.T) {
	h := newAPIHarness(t)
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	suffix := fmt.Sprint(time.Now().UnixNano())
	pool := testPool(t)
	ctx := context.Background()

	ghSecret := "gh-takeover-secret-" + suffix
	if res := h.call("POST", "/credentials", map[string]any{
		"name": "gh-takeover-cred", "kind": "github_webhook_secret", "secretValue": ghSecret,
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create credential: %d %+v", res.status, res.body)
	}
	wfID := "wf-gh-takeover-" + suffix
	if res := h.call("POST", "/v1/workflows/save", map[string]any{
		"id": wfID, "name": "GitHub PR Takeover", "dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "on_github", "type": "webhook_received",
				"config": map[string]any{
					"provider":            "github",
					"webhookCredential":   "gh-takeover-cred",
					"allowedEvents":       []string{"pull_request"},
					"dedupeKeyExpr":       "{{trigger.pullRequest.id}}",
					"dedupeWindowSeconds": 3600,
				},
			},
			map[string]any{"id": "echo", "type": "transform", "config": map[string]any{"mapping": map[string]any{
				"prId": "{{context.on_github.output.event.pullRequest.id}}",
			}}},
		},
		"edges": []any{map[string]any{"from": "on_github", "to": "echo"}},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("save workflow: %d %+v", res.status, res.body)
	}
	callbackURL := h.server.URL + "/webhooks/inbound/github/" + wfID + "/on_github"
	deliver := func(n int, prID int) (int, map[string]any) {
		t.Helper()
		body := fmt.Sprintf(`{"action":"synchronize","repository":{"full_name":"acme/janusly","name":"janusly"},"pull_request":{"id":%d,"number":%d,"title":"PR","state":"open"}}`, prID, n)
		return postRawWebhook(t, callbackURL, body, map[string]string{
			"X-GitHub-Delivery":   fmt.Sprintf("deliv-%d-%s", n, suffix),
			"X-GitHub-Event":      "pull_request",
			"X-Hub-Signature-256": signInboundSHA256(ghSecret, body),
		})
	}

	// A failed owner run releases the window: the next delivery takes over.
	st, first := deliver(1, 9101)
	if st != http.StatusOK || first["runId"] == nil {
		t.Fatalf("first delivery: %d %+v", st, first)
	}
	run1 := first["runId"].(string)
	h.waitRun(run1, "succeeded")
	if st, dup := deliver(2, 9101); st != http.StatusOK || dup["deduplicated"] != true {
		t.Fatalf("expected dedupe while owner run succeeded, got %d %+v", st, dup)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE org_id = $1 AND id = $2`, h.org, run1); err != nil {
		t.Fatalf("fail owner run: %v", err)
	}
	st, takeover := deliver(3, 9101)
	if st != http.StatusOK || takeover["deduplicated"] == true || takeover["runId"] == nil || takeover["runId"] == run1 {
		t.Fatalf("expected takeover after failed owner run, got %d %+v", st, takeover)
	}

	// Paused workflow: the buffered event claims the window, so a second
	// delivery for the same resource collapses instead of parking twice.
	if _, err := pool.Exec(ctx, `UPDATE workflows SET status = 'paused_circuit_breaker' WHERE org_id = $1 AND id = $2`, h.org, wfID); err != nil {
		t.Fatalf("pause: %v", err)
	}
	if st, buffered := deliver(4, 9102); st != http.StatusAccepted || buffered["buffered"] != true {
		t.Fatalf("expected buffered delivery, got %d %+v", st, buffered)
	}
	if st, dup := deliver(5, 9102); st != http.StatusOK || dup["deduplicated"] != true {
		t.Fatalf("expected paused duplicate to dedupe, got %d %+v", st, dup)
	}
	var bufferedCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM trigger_events WHERE org_id = $1 AND workflow_id = $2 AND status = 'buffered'`, h.org, wfID).Scan(&bufferedCount); err != nil {
		t.Fatalf("count buffered: %v", err)
	}
	if bufferedCount != 1 {
		t.Fatalf("want 1 buffered event, got %d", bufferedCount)
	}
}
