//go:build integration

package httpapi

import (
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

	// 1. Unknown provider returns 404.
	if st, _ := postRawWebhook(t, h.server.URL+"/webhooks/inbound/unknown/"+ghWfID+"/on_github", `{}`, nil); st != http.StatusNotFound {
		t.Fatalf("expected 404 for unknown provider, got %d", st)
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
	st, genResp := postRawWebhook(t, genericCallback, genericBody, map[string]string{
		"X-Janusly-Signature": signInboundJanusly(genericSecret, genericBody, time.Now().UTC().Unix()),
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
		"X-Janusly-Signature": signInboundJanusly(genericSecret, genericBody, time.Now().UTC().Unix()),
		"X-Event-Id":          "evt-forged-" + suffix,
		"X-Event-Type":        "invoice.refunded",
	})
	if st != http.StatusOK || genReplay["duplicate"] != true || genReplay["runId"] != genResp["runId"] {
		t.Fatalf("generic replay with a new X-Event-Id must dedupe, got %d %v", st, genReplay)
	}

	// 8. A missing signature header is refused before any lookup.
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
