package ssostate

import (
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/signedtoken"
)

func TestStateBindsPurposePayloadAndSingleExpiry(t *testing.T) {
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "sso-state-test-secret")
	before := time.Now().Unix()
	token, err := Create("org-a", "001122", "https://api.example.com/auth/sso/callback")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	after := time.Now().Unix()
	if expires := token.ExpiresAt.Unix(); expires < before+TTLSeconds || expires > after+TTLSeconds {
		t.Fatalf("expiry must come from the signed envelope: %v", token.ExpiresAt)
	}
	envelope, err := Verify(token.Value)
	if err != nil || envelope.Payload.OrgID != "org-a" || envelope.Payload.Nonce != "001122" ||
		envelope.Payload.CallbackURL != "https://api.example.com/auth/sso/callback" {
		t.Fatalf("verify: envelope=%+v err=%v", envelope, err)
	}
	if _, err := signedtoken.Verify[Payload](token.Value, "sso_session"); err == nil {
		t.Fatal("state must not replay across token purposes")
	}
}

func TestStateRejectsMissingBindings(t *testing.T) {
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "sso-state-test-secret")
	for _, payload := range []Payload{
		{Nonce: "n", CallbackURL: "https://callback"},
		{OrgID: "org", CallbackURL: "https://callback"},
		{OrgID: "org", Nonce: "n"},
	} {
		value, _, err := signedtoken.Sign(Purpose, payload, TTLSeconds)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := Verify(value); !errors.Is(err, signedtoken.ErrInvalid) {
			t.Fatalf("missing binding must reject: payload=%+v err=%v", payload, err)
		}
	}
	if _, err := Create("", "n", "https://callback"); !errors.Is(err, signedtoken.ErrInvalid) {
		t.Fatalf("creation must reject empty binding: %v", err)
	}
}

func TestStatePreservesOAuthRequestID(t *testing.T) {
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "sso-state-test-secret")
	const reqID = "11111111-2222-4333-8444-555555555555"
	token, err := Create("org-a", "001122", "https://api.example.com/auth/sso/callback", reqID)
	if err != nil {
		t.Fatalf("create with oauth request: %v", err)
	}
	envelope, err := Verify(token.Value)
	if err != nil {
		t.Fatalf("verify: %v", err)
	}
	if envelope.Payload.OAuthRequestID != reqID {
		t.Fatalf("expected oauthRequestId %q, got %q", reqID, envelope.Payload.OAuthRequestID)
	}
}

func TestBrowserCookieBindingAndClear(t *testing.T) {
	plain := BrowserCookie("nonce+a/b=c", false)
	for _, want := range []string{
		BrowserCookieName + "=nonce%2Ba%2Fb%3Dc",
		"Path=/",
		"HttpOnly",
		"SameSite=Lax",
		"Max-Age=600",
	} {
		if !strings.Contains(plain, want) {
			t.Fatalf("BrowserCookie(secure=false) missing %q in %q", want, plain)
		}
	}
	if strings.Contains(plain, "; Secure") {
		t.Fatalf("BrowserCookie(secure=false) must not include Secure: %q", plain)
	}

	secure := BrowserCookie("nonce-1", true)
	if !strings.Contains(secure, "; Secure") {
		t.Fatalf("BrowserCookie(secure=true) missing Secure: %q", secure)
	}

	clearedPlain := ClearBrowserCookie(false)
	if !strings.Contains(clearedPlain, BrowserCookieName+"=;") || !strings.Contains(clearedPlain, "Max-Age=0") || strings.Contains(clearedPlain, "; Secure") {
		t.Fatalf("ClearBrowserCookie(false) unexpected: %q", clearedPlain)
	}
	clearedSecure := ClearBrowserCookie(true)
	if !strings.Contains(clearedSecure, "Max-Age=0") || !strings.Contains(clearedSecure, "; Secure") {
		t.Fatalf("ClearBrowserCookie(true) unexpected: %q", clearedSecure)
	}

	if !BrowserBindingMatches("nonce-123", "nonce-123") {
		t.Fatal("matching nonces must return true")
	}
	for _, pair := range [][2]string{
		{"", ""},
		{"nonce-123", ""},
		{"", "nonce-123"},
		{"nonce-123", "nonce-124"},
		{"nonce-123", "nonce-1234"},
	} {
		if BrowserBindingMatches(pair[0], pair[1]) {
			t.Fatalf("BrowserBindingMatches(%q, %q) must return false", pair[0], pair[1])
		}
	}
}
