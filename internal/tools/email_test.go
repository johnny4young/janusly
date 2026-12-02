package tools

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
)

func TestEmailSendUsesVaultCredentialAndRefusesSilentEnvFallback(t *testing.T) {
	t.Setenv("RESEND_API_KEY", "env-fallback-must-not-be-used")

	var gotURL string
	var gotAuth string
	var gatedKind, gatedName string
	deps := &IntegrationDeps{
		Email: func() EmailSettings {
			return EmailSettings{Provider: "resend", From: "ops@example.com", Credential: "org-resend"}
		},
		Gate: func(_ context.Context, _ string, kind, name string, _ int) (string, string) {
			gatedKind, gatedName = kind, name
			return "vault-resend-secret-99", ""
		},
		Post: func(_ context.Context, target string, headers map[string]string, _ []byte) (int, string, string) {
			gotURL = target
			gotAuth = headers["Authorization"]
			return 200, `{"id":"re_123"}`, ""
		},
	}

	res := ExecuteIntegrationTool(context.Background(), "email.send", map[string]any{
		"to": "alice@example.com", "subject": "Hello", "text": "Body",
	}, deps)
	if res["ok"] != true || res["provider"] != "resend" || res["providerMessageId"] != "re_123" {
		t.Fatalf("vault resend failed: %+v", res)
	}
	if gatedKind != "resend_api_key" || gatedName != "org-resend" {
		t.Fatalf("gate called with kind=%q name=%q", gatedKind, gatedName)
	}
	if gotURL != "https://api.resend.com/emails" || gotAuth != "Bearer vault-resend-secret-99" {
		t.Fatalf("unexpected request url=%q auth=%q", gotURL, gotAuth)
	}

	// Explicit vault credential failure must NOT silently fall back to env key.
	deps.Gate = func(_ context.Context, _ string, _, name string, _ int) (string, string) {
		return "", "credential not found: " + name
	}
	failed := ExecuteIntegrationTool(context.Background(), "email.send", map[string]any{
		"to": "alice@example.com", "subject": "Hello", "text": "Body", "credential": "missing-cred",
	}, deps)
	if failed["ok"] != false || !strings.Contains(failed["error"].(string), "credential not found: missing-cred") {
		t.Fatalf("expected vault error without env fallback, got %+v", failed)
	}
}

func TestEmailSendCloudflareProvider(t *testing.T) {
	const accountID = "0123456789abcdef0123456789abcdef"
	var gotURL, gotAuth string
	var gotPayload map[string]any
	var gatedKind string

	deps := &IntegrationDeps{
		Email: func() EmailSettings {
			return EmailSettings{
				Provider:            "cloudflare",
				From:                "alerts@janusly.app",
				Credential:          "cf-mailer",
				CloudflareAccountID: accountID,
			}
		},
		Gate: func(_ context.Context, _ string, kind, _ string, _ int) (string, string) {
			gatedKind = kind
			return "cf-token-abc12345", ""
		},
		Post: func(_ context.Context, target string, headers map[string]string, body []byte) (int, string, string) {
			gotURL = target
			gotAuth = headers["Authorization"]
			_ = json.Unmarshal(body, &gotPayload)
			return 200, `{"success":true,"errors":[],"messages":[],"result":{"delivered":["bob@example.com"],"permanent_bounces":[],"queued":[]}}`, ""
		},
	}

	res := ExecuteIntegrationTool(context.Background(), "email.send", map[string]any{
		"to": "bob@example.com", "subject": "Weekly digest", "text": "All green", "html": "<p>All green</p>",
	}, deps)
	if res["ok"] != true || res["provider"] != "cloudflare" || !strings.HasPrefix(res["providerMessageId"].(string), "cloudflare-") {
		t.Fatalf("cloudflare send failed: %+v", res)
	}
	if gatedKind != "cloudflare_email_token" {
		t.Fatalf("expected cloudflare_email_token kind, got %q", gatedKind)
	}
	wantURL := "https://api.cloudflare.com/client/v4/accounts/" + accountID + "/email/sending/send"
	if gotURL != wantURL || gotAuth != "Bearer cf-token-abc12345" {
		t.Fatalf("unexpected cloudflare egress url=%q auth=%q", gotURL, gotAuth)
	}
	if gotPayload["to"] != "bob@example.com" || gotPayload["from"] != "alerts@janusly.app" || gotPayload["subject"] != "Weekly digest" {
		t.Fatalf("unexpected payload: %+v", gotPayload)
	}

	// Permanent bounce must surface as ok=false.
	deps.Post = func(_ context.Context, _ string, _ map[string]string, _ []byte) (int, string, string) {
		return 200, `{"success":true,"result":{"delivered":[],"permanent_bounces":["bad@example.com"],"queued":[]}}`, ""
	}
	bounced := ExecuteIntegrationTool(context.Background(), "email.send", map[string]any{
		"to": "bad@example.com", "subject": "Hi", "text": "Body",
	}, deps)
	if bounced["ok"] != false || !strings.Contains(bounced["error"].(string), "permanent bounce") {
		t.Fatalf("expected bounce failure, got %+v", bounced)
	}

	// Invalid account ID fails closed before egress.
	egressed := false
	deps.Email = func() EmailSettings {
		return EmailSettings{Provider: "cloudflare", From: "alerts@janusly.app", Credential: "cf-mailer", CloudflareAccountID: "../evil"}
	}
	deps.Post = func(_ context.Context, _ string, _ map[string]string, _ []byte) (int, string, string) {
		egressed = true
		return 200, "", ""
	}
	invalid := ExecuteIntegrationTool(context.Background(), "email.send", map[string]any{
		"to": "bob@example.com", "subject": "Hi", "text": "Body",
	}, deps)
	if invalid["ok"] != false || egressed {
		t.Fatalf("invalid account id must fail before egress: egressed=%v res=%+v", egressed, invalid)
	}

	// Empty runtime credential value must fail instead of falling back to env/org defaults.
	emptyCred := ExecuteIntegrationTool(context.Background(), "email.send", map[string]any{
		"to": "bob@example.com", "subject": "Hi", "text": "Body", "credential": "",
	}, deps)
	if emptyCred["ok"] != false || !strings.Contains(emptyCred["error"].(string), "credential") {
		t.Fatalf("empty credential input must fail closed: %+v", emptyCred)
	}
}
