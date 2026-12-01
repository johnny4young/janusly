package signedingest

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"strconv"
	"strings"
	"testing"
)

const (
	testSignSecret = "test-signing-secret"
	testSignBody   = `{"hello":"world"}`
)

func signHeader(ts int64) string {
	t := strconv.FormatInt(ts, 10)
	mac := hmac.New(sha256.New, []byte(testSignSecret))
	_, _ = mac.Write([]byte(t + "." + testSignBody))
	return "t=" + t + ",v1=" + hex.EncodeToString(mac.Sum(nil))
}

func TestVerifyTimestamped(t *testing.T) {
	const secret = testSignSecret
	const body = testSignBody
	const now int64 = 1_700_000_000

	valid := signHeader(now)
	if !VerifyTimestamped(valid, body, secret, now) {
		t.Fatal("valid signature rejected")
	}
	if !VerifyTimestamped(signHeader(now-ToleranceSeconds), body, secret, now) {
		t.Fatal("signature at lower tolerance boundary rejected")
	}
	if VerifyTimestamped(signHeader(now-ToleranceSeconds-1), body, secret, now) {
		t.Fatal("expired signature accepted")
	}
	if VerifyTimestamped(signHeader(now+ToleranceSeconds+1), body, secret, now) {
		t.Fatal("future-skewed signature accepted")
	}
	if VerifyTimestamped(valid, body+" ", secret, now) {
		t.Fatal("tampered body accepted")
	}
	if VerifyTimestamped(valid, body, "wrong-secret", now) {
		t.Fatal("wrong secret accepted")
	}
	if VerifyTimestamped("t=1700000000,v1=NOTHEX", body, secret, now) {
		t.Fatal("non-hex signature accepted")
	}
}

func TestStrictObject(t *testing.T) {
	allowed := map[string]bool{"id": true, "type": true}
	fields, ok := StrictObject([]byte(`{"id":"1","type":"ok"}`), allowed)
	if !ok || len(fields) != 2 {
		t.Fatalf("valid object rejected: %v %v", fields, ok)
	}
	for _, bad := range []string{
		`{"id":"1","extra":true}`,
		`null`,
		`[]`,
		`not-json`,
	} {
		if _, ok := StrictObject([]byte(bad), allowed); ok {
			t.Fatalf("StrictObject accepted %s", bad)
		}
	}
}

func TestIdentitySensitiveAndScrub(t *testing.T) {
	secret := "ghp_" + strings.Repeat("a", 36)
	if !IdentitySensitive("normal", secret) {
		t.Fatal("secret-shaped identity not flagged")
	}
	if IdentitySensitive("", "session_123", "mcp__github__list_issues") {
		t.Fatal("benign identities flagged as sensitive")
	}
	scrubbed := Scrub(map[string]any{
		"nested": []any{secret, 42, true},
		"safe":   "hello",
	}).(map[string]any)
	items := scrubbed["nested"].([]any)
	if strings.Contains(items[0].(string), "ghp_") {
		t.Fatalf("secret survived Scrub: %v", items[0])
	}
	if scrubbed["safe"] != "hello" || items[1] != 42 || items[2] != true {
		t.Fatalf("non-secret values corrupted: %+v", scrubbed)
	}
}
