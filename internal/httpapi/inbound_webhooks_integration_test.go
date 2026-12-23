//go:build integration

package httpapi

import (
	"bytes"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/secretstore"
)

func signInboundSHA256(secret, body string) string {
	mac := hmac.New(sha256.New, []byte(secret))
	_, _ = mac.Write([]byte(body))
	return "sha256=" + hex.EncodeToString(mac.Sum(nil))
}

func signInboundJanusly(secret, body string, ts int64) string {
	mac := hmac.New(sha256.New, []byte(secret))
	_, _ = mac.Write([]byte(fmt.Sprintf("%d.%s", ts, body)))
	return fmt.Sprintf("t=%d,v1=%s", ts, hex.EncodeToString(mac.Sum(nil)))
}

func postRawWebhook(t *testing.T, url, body string, headers map[string]string) (int, map[string]any) {
	t.Helper()
	req, err := http.NewRequest(http.MethodPost, url, strings.NewReader(body))
	if err != nil {
		t.Fatalf("new request: %v", err)
	}
	req.Header.Set("Content-Type", "application/json")
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("post %s: %v", url, err)
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(resp.Body)
	var out map[string]any
	_ = json.Unmarshal(raw, &out)
	return resp.StatusCode, out
}

func TestInboundWebhookGitHubAndGenericHMACIntegration(t *testing.T) {
	h := newAPIHarness(t)
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	suffix := fmt.Sprint(time.Now().UnixNano())

	ghSecret := "github-webhook-signing-secret-" + suffix
	genericSecret := "generic-hmac-signing-secret-" + suffix

	if res := h.call("POST", "/credentials", map[string]any{
		"name": "gh-hook-secret", "kind": "github_webhook_secret", "secretValue": ghSecret,
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create github_webhook_secret failed: %d %+v", res.status, res.body)
	}
	if res := h.call("POST", "/credentials", map[string]any{
		"name": "generic-hook-secret", "kind": "webhook_secret", "secretValue": genericSecret,
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create webhook_secret failed: %d %+v", res.status, res.body)
	}

	ghWfID := "wf-gh-" + suffix
	if res := h.call("POST", "/v1/workflows/save", map[string]any{
		"id":         ghWfID,
		"name":       "GitHub PR Triage",
		"dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "on_github", "type": "webhook_received",
				"config": map[string]any{
					"provider":          "github",
					"webhookCredential": "gh-hook-secret",
					"allowedEvents":     []string{"pull_request.opened"},
				},
			},
			map[string]any{
				"id": "echo", "type": "transform",
				"config": map[string]any{"mapping": map[string]any{
					"eventType": "{{context.on_github.output.event.eventType}}",
					"repo":      "{{context.on_github.output.event.repository.fullName}}",
				}},
			},
		},
		"edges": []any{map[string]any{"from": "on_github", "to": "echo"}},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create github workflow failed: %d %+v", res.status, res.body)
	}
	ghCallback := h.server.URL + "/webhooks/inbound/github/" + ghWfID + "/on_github"

	// 1. Unknown provider returns the same opaque 403 rejection.
	if st, _ := postRawWebhook(t, h.server.URL+"/webhooks/inbound/unknown/"+ghWfID+"/on_github", `{}`, nil); st != http.StatusForbidden {
		t.Fatalf("expected 403 for unknown provider, got %d", st)
	}

	// 2. Bad signature returns 403.
	prBody := `{"action":"opened","repository":{"full_name":"acme/janusly","name":"janusly","owner":{"login":"acme"}},"pull_request":{"number":7,"title":"Fix auth","state":"open"}}`
	if st, _ := postRawWebhook(t, ghCallback, prBody, map[string]string{
		"X-GitHub-Delivery":   "deliv-bad-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256("wrong-secret", prBody),
	}); st != http.StatusForbidden {
		t.Fatalf("expected 403 for bad signature, got %d", st)
	}

	// 3. Valid signature for non-allowed event returns 200 ignored without starting a run.
	pingBody := `{"zen":"Keep it logically awesome."}`
	st, pingResp := postRawWebhook(t, ghCallback, pingBody, map[string]string{
		"X-GitHub-Delivery":   "deliv-ping-" + suffix,
		"X-GitHub-Event":      "ping",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, pingBody),
	})
	if st != http.StatusOK || pingResp["ignored"] != true || pingResp["eventType"] != "ping" {
		t.Fatalf("expected 200 ignored ping, got %d %v", st, pingResp)
	}

	// 4. Valid signature for allowed event starts a run.
	st, okResp := postRawWebhook(t, ghCallback, prBody, map[string]string{
		"X-GitHub-Delivery":   "deliv-pr-7-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, prBody),
	})
	if st != http.StatusOK || okResp["ok"] != true || okResp["runId"] == nil {
		t.Fatalf("expected 200 run start, got %d %v", st, okResp)
	}
	runID := okResp["runId"].(string)

	// 5. Idempotent retry with same X-GitHub-Delivery deduplicates to same runId.
	st, dupResp := postRawWebhook(t, ghCallback, prBody, map[string]string{
		"X-GitHub-Delivery":   "deliv-pr-7-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, prBody),
	})
	if st != http.StatusOK || dupResp["duplicate"] != true || dupResp["runId"] != runID {
		t.Fatalf("expected 200 duplicate with same runId, got %d %v", st, dupResp)
	}

	// 6. Generic HMAC workflow with timestamped X-Janusly-Signature.
	genericWfID := "wf-gen-" + suffix
	if res := h.call("POST", "/v1/workflows/save", map[string]any{
		"id":         genericWfID,
		"name":       "Generic Webhook Flow",
		"dslVersion": "1.0",
		"nodes": []any{
			map[string]any{
				"id": "on_hook", "type": "webhook_received",
				"config": map[string]any{
					"provider":          "generic_hmac",
					"webhookCredential": "generic-hook-secret",
				},
			},
		},
		"edges": []any{},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create generic workflow failed: %d %+v", res.status, res.body)
	}
	genericCallback := h.server.URL + "/webhooks/inbound/generic_hmac/" + genericWfID + "/on_hook"
	genericBody := `{"invoiceId":"inv_42","amount":120}`
	// The signed second is part of the event identity, so a replay reuses it.
	genericSignature := signInboundJanusly(genericSecret, genericBody, time.Now().UTC().Unix())
	st, genResp := postRawWebhook(t, genericCallback, genericBody, map[string]string{
		"X-Janusly-Signature": genericSignature,
		"X-Event-Id":          "evt-inv-42-" + suffix,
		"X-Event-Type":        "invoice.paid",
	})
	if st != http.StatusOK || genResp["ok"] != true || genResp["runId"] == nil {
		t.Fatalf("expected generic_hmac 200 run start, got %d %v", st, genResp)
	}

	// 7. Replays with fresh unsigned identity headers dedupe to the first run.
	st, ghReplay := postRawWebhook(t, ghCallback, prBody, map[string]string{
		"X-GitHub-Delivery":   "deliv-forged-" + suffix,
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, prBody),
	})
	if st != http.StatusOK || ghReplay["duplicate"] != true || ghReplay["runId"] != runID {
		t.Fatalf("github replay with a new delivery id must dedupe, got %d %v", st, ghReplay)
	}
	st, genReplay := postRawWebhook(t, genericCallback, genericBody, map[string]string{
		"X-Janusly-Signature": genericSignature,
		"X-Event-Id":          "evt-forged-" + suffix,
		"X-Event-Type":        "invoice.refunded",
	})
	if st != http.StatusOK || genReplay["duplicate"] != true || genReplay["runId"] != genResp["runId"] {
		t.Fatalf("generic replay with a new X-Event-Id must dedupe, got %d %v", st, genReplay)
	}

	// 8. A damaged captured snapshot is an integrity failure, not a rejection:
	// the accepted delivery's retry must stay retryable.
	if _, err := testPool(t).Exec(t.Context(), `UPDATE workflow_versions
		SET dag_json=jsonb_set(dag_json, '{nodes}', '[]'::jsonb)
		WHERE org_id=$1 AND workflow_id=$2`, h.org, ghWfID); err != nil {
		t.Fatalf("corrupt captured snapshot: %v", err)
	}
	if st, _ := postRawWebhook(t, ghCallback, prBody, map[string]string{
		"X-GitHub-Event":      "pull_request",
		"X-Hub-Signature-256": signInboundSHA256(ghSecret, prBody),
	}); st != http.StatusInternalServerError {
		t.Fatalf("damaged captured snapshot must return retryable 500, got %d", st)
	}

	// 9. A missing signature header is refused before any lookup.
	if st, _ := postRawWebhook(t, h.server.URL+"/webhooks/inbound/github/wf-missing-"+suffix+"/on_github", prBody, map[string]string{
		"X-GitHub-Event": "pull_request",
	}); st != http.StatusForbidden {
		t.Fatalf("expected 403 for a missing signature header, got %d", st)
	}
}

// allowedEvents is evaluated on the version that serves the delivery, so a
// canary's narrower filter cannot drop events assigned to the baseline.
func TestInboundWebhookAllowedEventsFollowAssignedVersion(t *testing.T) {
	h := newAPIHarness(t)
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	suffix := fmt.Sprint(time.Now().UnixNano())
	secret := "rollout-hmac-secret-" + suffix
	if res := h.call("POST", "/credentials", map[string]any{
		"name": "rollout-hook-secret", "kind": "webhook_secret", "secretValue": secret,
	}, ""); res.status != http.StatusOK {
		t.Fatalf("create webhook_secret failed: %d %+v", res.status, res.body)
	}
	wfID := "wf-gen-roll-" + suffix
	save := func(allowed string) string {
		res := h.call("POST", "/workflows/save", map[string]any{
			"id": wfID, "name": "Rollout hook", "dslVersion": "1.0",
			"nodes": []any{map[string]any{
				"id": "on_hook", "type": "webhook_received",
				"config": map[string]any{
					"provider": "generic_hmac", "webhookCredential": "rollout-hook-secret",
					"allowedEvents": []string{allowed},
				},
			}},
			"edges": []any{},
		}, "")
		if res.status != http.StatusOK {
			t.Fatalf("save workflow: %d %+v", res.status, res.body)
		}
		return res.body["versionId"].(string)
	}
	baseline := save("order.created")
	canary := save("order.refunded")
	if res := h.call("POST", "/workflows/"+wfID+"/rollout", map[string]any{
		"baselineVersionId": baseline, "canaryVersionId": canary,
		"trafficPercent": 50, "minimumSampleSize": 100, "minimumSuccessRatePercent": 1,
	}, ""); res.status != http.StatusOK {
		t.Fatalf("rollout: %d %+v", res.status, res.body)
	}

	callback := h.server.URL + "/webhooks/inbound/generic_hmac/" + wfID + "/on_hook"
	started, ignored := 0, 0
	for i := range 30 {
		body := fmt.Sprintf(`{"id":"evt-%s-%d","type":"order.created"}`, suffix, i)
		st, resp := postRawWebhook(t, callback, body, map[string]string{
			"X-Janusly-Signature": signInboundJanusly(secret, body, time.Now().UTC().Unix()),
		})
		switch {
		case st == http.StatusOK && resp["runId"] != nil:
			started++
		case st == http.StatusOK && resp["ignored"] == true:
			ignored++
		default:
			t.Fatalf("delivery %d: unexpected %d %v", i, st, resp)
		}
	}
	if started == 0 || ignored == 0 {
		t.Fatalf("baseline deliveries must start runs and canary ones be ignored: started=%d ignored=%d", started, ignored)
	}
}

// TestWebhookUniformRejectionMatrix asserts that every pre-authentication
// rejection returns byte-identical 403 responses across both public webhook
// handlers, while oversized bodies return identical 413 regardless of workflow
// existence and authenticated malformed payloads still return 400.
func TestWebhookUniformRejectionMatrix(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	logs := captureWebhookRejectionLogs(t)
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	suffix := fmt.Sprint(time.Now().UnixNano())
	ghSecret := "matrix-gh-secret-" + suffix
	pdSecret := "matrix-pd-secret-" + suffix

	for _, cred := range []map[string]any{
		{"name": "matrix-gh", "kind": "github_webhook_secret", "secretValue": ghSecret},
		{"name": "matrix-pd", "kind": "pagerduty_webhook_secret", "secretValue": pdSecret},
	} {
		if res := h.call("POST", "/credentials", cred, ""); res.status != http.StatusOK {
			t.Fatalf("create credential %v: %d %+v", cred["name"], res.status, res.body)
		}
	}

	postRaw := func(url string, body []byte, headers http.Header) (int, []byte) {
		t.Helper()
		req, err := http.NewRequest(http.MethodPost, url, bytes.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		req.Header = http.Header{}
		for k, vals := range headers {
			for _, v := range vals {
				req.Header.Add(k, v)
			}
		}
		req.Header.Set("Content-Type", "application/json")
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatalf("POST %s: %v", url, err)
		}
		defer func() { _ = resp.Body.Close() }()
		raw, err := io.ReadAll(resp.Body)
		if err != nil {
			t.Fatalf("read response: %v", err)
		}
		return resp.StatusCode, raw
	}

	ghLiveID := "wf-mat-gh-live-" + suffix
	ghDeletedID := "wf-mat-gh-del-" + suffix
	ghInvalidID := "wf-mat-gh-inv-" + suffix
	pdLiveID := "wf-mat-pd-live-" + suffix
	pdDeletedID := "wf-mat-pd-del-" + suffix
	pdInvalidID := "wf-mat-pd-inv-" + suffix

	saveWorkflow := func(id string, node map[string]any) {
		if res := h.call("POST", "/v1/workflows/save", map[string]any{
			"id": id, "name": id, "dslVersion": "1.0",
			"nodes": []any{node}, "edges": []any{},
		}, ""); res.status != http.StatusOK {
			t.Fatalf("save %s: %d %+v", id, res.status, res.body)
		}
	}
	saveWorkflow(ghLiveID, map[string]any{
		"id": "on_gh", "type": "webhook_received",
		"config": map[string]any{"provider": "github", "webhookCredential": "matrix-gh"},
	})
	saveWorkflow(ghDeletedID, map[string]any{
		"id": "on_gh", "type": "webhook_received",
		"config": map[string]any{"provider": "github", "webhookCredential": "matrix-gh"},
	})
	if res := h.call("DELETE", "/workflows/"+ghDeletedID, nil, ""); res.status != http.StatusOK {
		t.Fatalf("delete %s: %d %+v", ghDeletedID, res.status, res.body)
	}
	// Saved workflows are validated, so point the stored credential reference
	// at an empty or unknown name directly.
	setCredentialRef := func(id, credential string) {
		if _, err := pool.Exec(t.Context(), `
			UPDATE workflow_versions
			SET dag_json = jsonb_set(dag_json, '{nodes,0,config,webhookCredential}', to_jsonb($3::text))
			WHERE org_id = $1 AND workflow_id = $2`, h.org, id, credential); err != nil {
			t.Fatalf("set credential ref on %s: %v", id, err)
		}
	}
	ghNoCredID := "wf-mat-gh-nocred-" + suffix
	for _, id := range []string{ghInvalidID, ghNoCredID} {
		saveWorkflow(id, map[string]any{
			"id": "on_gh", "type": "webhook_received",
			"config": map[string]any{"provider": "github", "webhookCredential": "matrix-gh"},
		})
	}
	setCredentialRef(ghInvalidID, "")
	setCredentialRef(ghNoCredID, "matrix-gh-missing")

	saveWorkflow(pdLiveID, map[string]any{
		"id": "on_pd", "type": "pagerduty_incident",
		"config": map[string]any{"webhookCredential": "matrix-pd"},
	})
	saveWorkflow(pdDeletedID, map[string]any{
		"id": "on_pd", "type": "pagerduty_incident",
		"config": map[string]any{"webhookCredential": "matrix-pd"},
	})
	if res := h.call("DELETE", "/workflows/"+pdDeletedID, nil, ""); res.status != http.StatusOK {
		t.Fatalf("delete %s: %d %+v", pdDeletedID, res.status, res.body)
	}
	pdNoCredID := "wf-mat-pd-nocred-" + suffix
	for _, id := range []string{pdInvalidID, pdNoCredID} {
		saveWorkflow(id, map[string]any{
			"id": "on_pd", "type": "pagerduty_incident",
			"config": map[string]any{"webhookCredential": "matrix-pd"},
		})
	}
	setCredentialRef(pdInvalidID, "")
	setCredentialRef(pdNoCredID, "matrix-pd-missing")

	// Inbound webhook matrix (all pre-auth failures must produce byte-identical 403).
	ghBody := []byte(`{"zen":"ok"}`)
	ghBadSig := http.Header{"X-Hub-Signature-256": {signInboundSHA256("wrong", string(ghBody))}, "X-GitHub-Event": {"ping"}}
	ghGoodSig := http.Header{"X-Hub-Signature-256": {signInboundSHA256(ghSecret, string(ghBody))}, "X-GitHub-Event": {"ping"}}
	ghDupHeader := http.Header{
		"X-Hub-Signature-256": {signInboundSHA256(ghSecret, string(ghBody)), signInboundSHA256(ghSecret, string(ghBody))},
		"X-GitHub-Event":      {"ping"},
	}

	inboundCases := []struct {
		name    string
		url     string
		headers http.Header
		reason  string
	}{
		{"unknown_provider", h.server.URL + "/webhooks/inbound/unknown/" + ghLiveID + "/on_gh", ghGoodSig, "unknown_provider"},
		{"missing_header", h.server.URL + "/webhooks/inbound/github/" + ghLiveID + "/on_gh", http.Header{}, "precheck_failed"},
		{"malformed_header", h.server.URL + "/webhooks/inbound/github/" + ghLiveID + "/on_gh", http.Header{"X-Hub-Signature-256": {"sha256=not-hex"}}, "precheck_failed"},
		{"duplicate_header", h.server.URL + "/webhooks/inbound/github/" + ghLiveID + "/on_gh", ghDupHeader, "precheck_failed"},
		{"workflow_not_found", h.server.URL + "/webhooks/inbound/github/wf-ghost-" + suffix + "/on_gh", ghGoodSig, "workflow_not_found"},
		{"workflow_tombstoned", h.server.URL + "/webhooks/inbound/github/" + ghDeletedID + "/on_gh", ghGoodSig, "workflow_not_found"},
		{"node_not_found", h.server.URL + "/webhooks/inbound/github/" + ghLiveID + "/ghost_node", ghGoodSig, "node_not_found"},
		{"invalid_config", h.server.URL + "/webhooks/inbound/github/" + ghInvalidID + "/on_gh", ghGoodSig, "invalid_config"},
		{"credential_unavailable", h.server.URL + "/webhooks/inbound/github/" + ghNoCredID + "/on_gh", ghGoodSig, "credential_unavailable"},
		{"invalid_signature", h.server.URL + "/webhooks/inbound/github/" + ghLiveID + "/on_gh", ghBadSig, "invalid_signature"},
	}
	var wantInboundBody []byte
	for _, tc := range inboundCases {
		logs()
		st, body := postRaw(tc.url, ghBody, tc.headers)
		if st != http.StatusForbidden {
			t.Fatalf("inbound %s: status=%d want 403 body=%s", tc.name, st, body)
		}
		wantLevel := "WARN"
		if tc.reason == "unknown_provider" || tc.reason == "precheck_failed" {
			wantLevel = "DEBUG"
		}
		if logged := logs(); rejectionLogLevel(logged, tc.reason) != wantLevel {
			t.Fatalf("inbound %s: want reason %q logged at %s, got %s", tc.name, tc.reason, wantLevel, logged)
		}
		if wantInboundBody == nil {
			wantInboundBody = body
		} else if !bytes.Equal(body, wantInboundBody) {
			t.Fatalf("inbound %s body diverged:\n got: %s\nwant: %s", tc.name, body, wantInboundBody)
		}
	}

	// Inbound oversized body (> 2 MiB) returns identical 413 for live and nonexistent workflows.
	oversized := bytes.Repeat([]byte("a"), inboundWebhookBodyMaxBytes+32)
	stLive413, bodyLive413 := postRaw(h.server.URL+"/webhooks/inbound/github/"+ghLiveID+"/on_gh", oversized, ghBadSig)
	stGhost413, bodyGhost413 := postRaw(h.server.URL+"/webhooks/inbound/github/wf-ghost-"+suffix+"/on_gh", oversized, ghBadSig)
	if stLive413 != http.StatusRequestEntityTooLarge || stGhost413 != http.StatusRequestEntityTooLarge || !bytes.Equal(bodyLive413, bodyGhost413) {
		t.Fatalf("inbound 413 oracle: live=(%d,%s) ghost=(%d,%s)", stLive413, bodyLive413, stGhost413, bodyGhost413)
	}

	// Inbound valid signature + malformed JSON payload still returns 400.
	badJSON := []byte("{not-json")
	st400, _ := postRaw(h.server.URL+"/webhooks/inbound/github/"+ghLiveID+"/on_gh", badJSON, http.Header{
		"X-Hub-Signature-256": {signInboundSHA256(ghSecret, string(badJSON))},
		"X-GitHub-Event":      {"push"},
	})
	if st400 != http.StatusBadRequest {
		t.Fatalf("inbound valid sig + bad JSON: got %d want 400", st400)
	}

	// PagerDuty matrix (all pre-auth failures must produce byte-identical 403).
	pdBody := []byte(`{"event":{"id":"evt-pd-mat-` + suffix + `","event_type":"incident.triggered","occurred_at":"2026-01-10T03:00:00Z","data":{"id":"PINC99"}}}`)
	pdGoodSigVal := pagerDutySign(pdSecret, string(pdBody))
	pdBadSigVal := "v1=" + strings.Repeat("a", 64)
	pdGoodSig := http.Header{"X-PagerDuty-Signature": {pdGoodSigVal}}
	pdBadSig := http.Header{"X-PagerDuty-Signature": {pdBadSigVal}}
	pdMultiBadSig := http.Header{"X-PagerDuty-Signature": {"v2=future-sig," + pdBadSigVal}}
	pdDupSig := http.Header{"X-PagerDuty-Signature": {pdGoodSigVal, pdGoodSigVal}}

	pdCases := []struct {
		name    string
		url     string
		headers http.Header
		reason  string
	}{
		{"missing_header", h.server.URL + "/webhooks/pagerduty/" + pdLiveID + "/on_pd", http.Header{}, "precheck_failed"},
		{"malformed_header", h.server.URL + "/webhooks/pagerduty/" + pdLiveID + "/on_pd", http.Header{"X-PagerDuty-Signature": {"v1=not-hex"}}, "precheck_failed"},
		{"duplicate_header", h.server.URL + "/webhooks/pagerduty/" + pdLiveID + "/on_pd", pdDupSig, "precheck_failed"},
		{"workflow_not_found", h.server.URL + "/webhooks/pagerduty/wf-ghost-" + suffix + "/on_pd", pdGoodSig, "workflow_not_found"},
		{"workflow_tombstoned", h.server.URL + "/webhooks/pagerduty/" + pdDeletedID + "/on_pd", pdGoodSig, "workflow_not_found"},
		{"node_not_found", h.server.URL + "/webhooks/pagerduty/" + pdLiveID + "/ghost_node", pdGoodSig, "node_not_found"},
		{"invalid_config", h.server.URL + "/webhooks/pagerduty/" + pdInvalidID + "/on_pd", pdGoodSig, "invalid_config"},
		{"credential_unavailable", h.server.URL + "/webhooks/pagerduty/" + pdNoCredID + "/on_pd", pdGoodSig, "credential_unavailable"},
		{"invalid_signature", h.server.URL + "/webhooks/pagerduty/" + pdLiveID + "/on_pd", pdBadSig, "invalid_signature"},
		{"multi_version_invalid_v1", h.server.URL + "/webhooks/pagerduty/" + pdLiveID + "/on_pd", pdMultiBadSig, "invalid_signature"},
	}
	var wantPDBody []byte
	for _, tc := range pdCases {
		logs()
		st, body := postRaw(tc.url, pdBody, tc.headers)
		if st != http.StatusForbidden {
			t.Fatalf("pagerduty %s: status=%d want 403 body=%s", tc.name, st, body)
		}
		wantLevel := "WARN"
		if tc.reason == "unknown_provider" || tc.reason == "precheck_failed" {
			wantLevel = "DEBUG"
		}
		if logged := logs(); rejectionLogLevel(logged, tc.reason) != wantLevel {
			t.Fatalf("pagerduty %s: want reason %q logged at %s, got %s", tc.name, tc.reason, wantLevel, logged)
		}
		if wantPDBody == nil {
			wantPDBody = body
		} else if !bytes.Equal(body, wantPDBody) {
			t.Fatalf("pagerduty %s body diverged:\n got: %s\nwant: %s", tc.name, body, wantPDBody)
		}
	}

	// PagerDuty multi-version header with valid v1 + unknown v2 succeeds.
	stMultiOK, _ := postRaw(h.server.URL+"/webhooks/pagerduty/"+pdLiveID+"/on_pd", pdBody, http.Header{
		"X-PagerDuty-Signature": {"v2=future-sig," + pdGoodSigVal},
	})
	if stMultiOK != http.StatusOK {
		t.Fatalf("pagerduty multi-version header with valid v1: got %d want 200", stMultiOK)
	}

	// PagerDuty oversized body (> 2 MiB) returns identical 413 for live and nonexistent workflows.
	pdLive413, pdBodyLive413 := postRaw(h.server.URL+"/webhooks/pagerduty/"+pdLiveID+"/on_pd", oversized, pdBadSig)
	pdGhost413, pdBodyGhost413 := postRaw(h.server.URL+"/webhooks/pagerduty/wf-ghost-"+suffix+"/on_pd", oversized, pdBadSig)
	if pdLive413 != http.StatusRequestEntityTooLarge || pdGhost413 != http.StatusRequestEntityTooLarge || !bytes.Equal(pdBodyLive413, pdBodyGhost413) {
		t.Fatalf("pagerduty 413 oracle: live=(%d,%s) ghost=(%d,%s)", pdLive413, pdBodyLive413, pdGhost413, pdBodyGhost413)
	}

	// PagerDuty valid signature + malformed JSON payload still returns 400.
	stPD400, _ := postRaw(h.server.URL+"/webhooks/pagerduty/"+pdLiveID+"/on_pd", badJSON, http.Header{
		"X-PagerDuty-Signature": {pagerDutySign(pdSecret, string(badJSON))},
	})
	if stPD400 != http.StatusBadRequest {
		t.Fatalf("pagerduty valid sig + bad JSON: got %d want 400", stPD400)
	}
}
