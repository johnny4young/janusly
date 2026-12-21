package webhookproviders

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"
)

func signSHA256(secret, payload string) string {
	mac := hmac.New(sha256.New, []byte(secret))
	_, _ = mac.Write([]byte(payload))
	return hex.EncodeToString(mac.Sum(nil))
}

func TestRegistryAndAllowedMatching(t *testing.T) {
	names := Names()
	if len(names) < 2 || !Supported("github") || !Supported("generic_hmac") {
		t.Fatalf("unexpected registered providers: %v", names)
	}
	if Supported("unknown") {
		t.Fatal("expected unknown provider to be unsupported")
	}
	if !EventMatchesAllowed("pull_request.opened", []string{"pull_request.opened"}) {
		t.Fatal("expected exact match")
	}
	if !EventMatchesAllowed("pull_request.opened", []string{"pull_request"}) {
		t.Fatal("expected base prefix match")
	}
	if EventMatchesAllowed("issues.opened", []string{"pull_request"}) {
		t.Fatal("unexpected cross-event match")
	}
}

func TestGitHubVerifyAndParse(t *testing.T) {
	p, ok := Get("github")
	if !ok {
		t.Fatal("github provider missing")
	}
	if p.CredentialKind() != "github_webhook_secret" {
		t.Fatalf("unexpected credential kind: %s", p.CredentialKind())
	}
	secret := "gh-super-secret-value"
	body := []byte(`{
		"action": "opened",
		"repository": {"full_name": "acme/ops", "name": "ops", "owner": {"login": "acme"}, "default_branch": "main", "private": true},
		"sender": {"login": "octocat", "type": "User"},
		"pull_request": {
			"number": 42,
			"title": "Add automated runbook",
			"state": "open",
			"html_url": "https://github.com/acme/ops/pull/42",
			"draft": false,
			"user": {"login": "octocat"},
			"labels": [{"name": "automation"}],
			"head": {"ref": "feat/runbook", "sha": "abc123"},
			"base": {"ref": "main"}
		}
	}`)
	headers := http.Header{}
	headers.Set("X-GitHub-Delivery", "deliv-123")
	headers.Set("X-GitHub-Event", "pull_request")
	headers.Set("X-Hub-Signature-256", "sha256="+signSHA256(secret, string(body)))

	now := time.Date(2026, 4, 15, 12, 0, 0, 0, time.UTC)
	if err := p.Verify(headers, body, secret, now); err != nil {
		t.Fatalf("expected valid signature, got %v", err)
	}
	if err := p.Verify(headers, body, "wrong-secret", now); err == nil {
		t.Fatal("expected wrong secret to fail")
	}

	ev, err := p.Parse(headers, body, now)
	if err != nil {
		t.Fatalf("parse failed: %v", err)
	}
	if !strings.HasPrefix(ev.EventID, "sha256:") || ev.EventType != "pull_request.opened" || ev.Payload["deliveryId"] != "deliv-123" {
		t.Fatalf("unexpected event metadata: %+v", ev)
	}
	// Unsigned headers cannot mint a new identity or relabel the body.
	replay := headers.Clone()
	replay.Set("X-GitHub-Delivery", "deliv-456")
	if p.RoutingEventID(replay, body) != ev.EventID {
		t.Fatal("a fresh delivery header must not change the signed event id")
	}
	if replayed, err := p.Parse(replay, body, now); err != nil || replayed.EventID != ev.EventID {
		t.Fatalf("replayed body must keep its event id, got %+v %v", replayed, err)
	}
	relabeled := headers.Clone()
	relabeled.Set("X-GitHub-Event", "release")
	if _, err := p.Parse(relabeled, body, now); err == nil {
		t.Fatal("a pull_request body relabeled as release must be rejected")
	}
	if p.Precheck(headers) != nil || p.Precheck(http.Header{}) == nil {
		t.Fatal("precheck must accept a well-formed signature header and refuse a missing one")
	}
	pr, _ := ev.Payload["pullRequest"].(map[string]any)
	if pr["number"] != int64(42) || pr["headRef"] != "feat/runbook" {
		t.Fatalf("unexpected PR projection: %+v", pr)
	}
	if !p.IgnoredByDefault("ping") || p.IgnoredByDefault("pull_request.opened") {
		t.Fatal("expected only ping to be ignored by default")
	}
}

func TestGenericHMACVerifyAndParse(t *testing.T) {
	p, ok := Get("generic_hmac")
	if !ok {
		t.Fatal("generic_hmac provider missing")
	}
	secret := "shared-hmac-secret"
	body := []byte(`{"orderId":"ord_123","amount":49.5,"nested":{"ok":true}}`)
	now := time.Date(2026, 4, 15, 12, 0, 0, 0, time.UTC)

	// Timestamped X-Janusly-Signature
	ts := now.Unix()
	sig := signSHA256(secret, fmt.Sprintf("%d.%s", ts, string(body)))
	headers := http.Header{}
	headers.Set("X-Janusly-Signature", fmt.Sprintf("t=%d,v1=%s", ts, sig))
	headers.Set("X-Event-Id", "evt-1")
	headers.Set("X-Event-Type", "order.created")

	if err := p.Verify(headers, body, secret, now); err != nil {
		t.Fatalf("expected timestamped signature to verify: %v", err)
	}
	// Expired timestamp fails even if X-Signature-256 is also set (no fallback).
	headers.Set("X-Signature-256", "sha256="+signSHA256(secret, string(body)))
	if err := p.Verify(headers, body, secret, now.Add(10*time.Minute)); err == nil {
		t.Fatal("expected expired X-Janusly-Signature to fail without falling back")
	}

	// Fallback X-Signature-256 when X-Janusly-Signature is absent.
	simpleHeaders := http.Header{}
	simpleHeaders.Set("X-Signature-256", "sha256="+signSHA256(secret, string(body)))
	if err := p.Verify(simpleHeaders, body, secret, now); err != nil {
		t.Fatalf("expected X-Signature-256 to verify: %v", err)
	}
	// Empty X-Janusly-Signature must NOT fall through to X-Signature-256.
	emptyJanusly := http.Header{}
	emptyJanusly.Add("X-Janusly-Signature", "   ")
	emptyJanusly.Set("X-Signature-256", "sha256="+signSHA256(secret, string(body)))
	if err := p.Verify(emptyJanusly, body, secret, now); err == nil {
		t.Fatal("expected blank X-Janusly-Signature not to fall through")
	}
	// Duplicate signature headers must fail.
	dupHeaders := http.Header{}
	dupHeaders.Add("X-Signature-256", "sha256="+signSHA256(secret, string(body)))
	dupHeaders.Add("X-Signature-256", "sha256="+signSHA256(secret, string(body)))
	if err := p.Verify(dupHeaders, body, secret, now); err == nil {
		t.Fatal("expected duplicate X-Signature-256 header to fail")
	}
	ev, err := p.Parse(simpleHeaders, body, now)
	if err != nil {
		t.Fatalf("parse failed: %v", err)
	}
	if !strings.HasPrefix(ev.EventID, "sha256:") || ev.EventType != "webhook" {
		t.Fatalf("unexpected fallback event metadata: %+v", ev)
	}
}

func TestGenericHMACIdentityComesFromSignedMaterial(t *testing.T) {
	p, _ := Get("generic_hmac")
	secret := "shared-hmac-secret"
	now := time.Date(2026, 4, 15, 12, 0, 0, 0, time.UTC)
	signed := func(body string, ts int64) http.Header {
		headers := http.Header{}
		headers.Set("X-Janusly-Signature", fmt.Sprintf("t=%d,v1=%s", ts, signSHA256(secret, fmt.Sprintf("%d.%s", ts, body))))
		return headers
	}

	typed := `{"id":"evt_1","type":"order.created","total":3}`
	headers := signed(typed, now.Unix())
	ev, err := p.Parse(headers, []byte(typed), now)
	if err != nil || ev.EventID != "id:evt_1" || ev.EventType != "order.created" {
		t.Fatalf("body id/type must drive identity, got %+v %v", ev, err)
	}
	// A re-signed retry of the same body keeps its id.
	retry := signed(typed, now.Unix()+30)
	if p.RoutingEventID(retry, []byte(typed)) != ev.EventID {
		t.Fatal("a re-signed retry must dedupe on the body id")
	}
	// Unsigned headers are ignored for identity and type.
	forged := headers.Clone()
	forged.Set("X-Event-Id", "evt-forged")
	forged.Set("X-Event-Type", "order.refunded")
	if again, _ := p.Parse(forged, []byte(typed), now); again.EventID != ev.EventID || again.EventType != "order.created" {
		t.Fatalf("unsigned headers must not change identity, got %+v", again)
	}

	// Without a body id, the signed timestamp is part of the id.
	plain := `{"total":3}`
	first, _ := p.Parse(signed(plain, now.Unix()), []byte(plain), now)
	replayed, _ := p.Parse(signed(plain, now.Unix()), []byte(plain), now)
	later, _ := p.Parse(signed(plain, now.Unix()+60), []byte(plain), now)
	if first.EventID != replayed.EventID || first.EventID == later.EventID {
		t.Fatalf("timestamped ids must dedupe replays and keep distinct sends apart: %s %s %s", first.EventID, replayed.EventID, later.EventID)
	}

	numeric := `{"id":42}`
	if ev, _ := p.Parse(signed(numeric, now.Unix()), []byte(numeric), now); ev.EventID != "id:42" {
		t.Fatalf("numeric body id must be accepted, got %q", ev.EventID)
	}
	if p.Precheck(signed(plain, now.Unix())) != nil || p.Precheck(http.Header{"X-Janusly-Signature": {"v1=abc"}}) == nil {
		t.Fatal("precheck must require t and v1")
	}
	hexSig := strings.Repeat("a", 64)
	for _, header := range []string{"t=x,v1=y", "t=x,v1=" + hexSig, "t=0,v1=" + hexSig, "t=1700000000,v1=abc"} {
		if p.Precheck(http.Header{"X-Janusly-Signature": {header}}) == nil {
			t.Fatalf("precheck must refuse malformed header %q", header)
		}
	}
}
