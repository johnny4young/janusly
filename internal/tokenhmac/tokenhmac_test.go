package tokenhmac

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"errors"
	"strings"
	"testing"
)

func TestSignAndVerifyJSONRoundTripAndTamperRejection(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "development")
	t.Setenv(secretEnv, "unit-test-secret-0123456789")

	type sample struct {
		OrgID  string `json:"orgId"`
		UserID string `json:"userId"`
	}
	tok, err := SignJSON(sample{OrgID: "org-1", UserID: "usr-1"})
	if err != nil {
		t.Fatalf("SignJSON: %v", err)
	}
	var decoded sample
	if err := VerifyJSON(tok, &decoded); err != nil {
		t.Fatalf("VerifyJSON: %v", err)
	}
	if decoded.OrgID != "org-1" || decoded.UserID != "usr-1" {
		t.Fatalf("unexpected payload: %+v", decoded)
	}

	parts := strings.Split(tok, ".")
	for _, tampered := range []string{
		"v2." + parts[1] + "." + parts[2],
		parts[0] + "." + parts[1] + ".invalid",
		parts[0] + "." + parts[1],
		"",
	} {
		if err := VerifyJSON(tampered, &decoded); !errors.Is(err, ErrInvalid) {
			t.Fatalf("tampered %q: got %v want ErrInvalid", tampered, err)
		}
	}
}

func TestSecretRequiredInProduction(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "production")
	t.Setenv(secretEnv, "")
	if _, err := SignJSON(map[string]string{"a": "b"}); err == nil {
		t.Fatal("production without secret must fail")
	}
	if _, err := Digest("purpose", []byte("data")); err == nil {
		t.Fatal("Digest in production without secret must fail")
	}
	if _, err := DigestHex("purpose", []byte("data")); err == nil {
		t.Fatal("DigestHex in production without secret must fail")
	}
}

func TestDigestSeparatesPurpose(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "development")
	t.Setenv(secretEnv, "digest-secret")
	a, err := Digest("purpose-a", []byte("value"))
	if err != nil {
		t.Fatal(err)
	}
	b, err := Digest("purpose-b", []byte("value"))
	if err != nil {
		t.Fatal(err)
	}
	if a == "" || a == b {
		t.Fatalf("digests must be non-empty and purpose-separated: %q vs %q", a, b)
	}
	hexA, err := DigestHex("purpose-a", []byte("value"))
	if err != nil {
		t.Fatal(err)
	}
	hexB, err := DigestHex("purpose-b", []byte("value"))
	if err != nil {
		t.Fatal(err)
	}
	if len(hexA) != 64 || hexA == hexB {
		t.Fatalf("hex digests must be 64-char hex and purpose-separated: %q vs %q", hexA, hexB)
	}
}

func TestKeyRotationPreservesTokensAndDigestsUntilRetire(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "production")
	t.Setenv(secretEnv, "secret-alpha-0000")
	t.Setenv(previousSecretsEnv, "")

	type claims struct {
		OrgID string `json:"orgId"`
		RunID string `json:"runId"`
	}
	tokAlpha, err := SignJSON(claims{OrgID: "org-1", RunID: "run-1"})
	if err != nil {
		t.Fatalf("SignJSON(alpha): %v", err)
	}
	if !strings.HasPrefix(tokAlpha, "v1.") || len(strings.Split(tokAlpha, ".")) != 3 {
		t.Fatalf("token must preserve v1 3-segment wire format: %q", tokAlpha)
	}
	digestAlpha, err := Digest("janusly.tool-approval.v1", []byte(`{"tool":"slack.post"}`))
	if err != nil {
		t.Fatalf("Digest(alpha): %v", err)
	}
	hexAlpha, err := DigestHex("janusly.recovery-evidence.v1:org-1", []byte(`{"id":"case-1"}`))
	if err != nil {
		t.Fatalf("DigestHex(alpha): %v", err)
	}

	// Rotate to beta while retaining alpha in PREVIOUS (with whitespace, newlines, trailing comma, duplicates).
	t.Setenv(secretEnv, "secret-beta-1111")
	t.Setenv(previousSecretsEnv, " secret-alpha-0000 ,\n secret-alpha-0000 , secret-beta-1111 , ")

	configured, prevCount := Status()
	if !configured || prevCount != 1 {
		t.Fatalf("Status() = (%v, %d), want (true, 1)", configured, prevCount)
	}

	// Old artifacts verify under beta + previous(alpha).
	var got claims
	if err := VerifyJSON(tokAlpha, &got); err != nil || got.OrgID != "org-1" || got.RunID != "run-1" {
		t.Fatalf("VerifyJSON(alpha under beta+alpha): err=%v got=%+v", err, got)
	}
	if ok, err := VerifyDigest("janusly.tool-approval.v1", []byte(`{"tool":"slack.post"}`), digestAlpha); err != nil || !ok {
		t.Fatalf("VerifyDigest(alpha under beta+alpha): ok=%v err=%v", ok, err)
	}
	if ok, err := VerifyDigestHex("janusly.recovery-evidence.v1:org-1", []byte(`{"id":"case-1"}`), hexAlpha); err != nil || !ok {
		t.Fatalf("VerifyDigestHex(alpha under beta+alpha): ok=%v err=%v", ok, err)
	}

	// New artifacts sign with beta and verify under beta alone once alpha is retired.
	tokBeta, err := SignJSON(claims{OrgID: "org-2", RunID: "run-2"})
	if err != nil {
		t.Fatalf("SignJSON(beta): %v", err)
	}
	digestBeta, err := Digest("janusly.tool-approval.v1", []byte(`{"tool":"slack.post"}`))
	if err != nil {
		t.Fatalf("Digest(beta): %v", err)
	}
	hexBeta, err := DigestHex("janusly.recovery-evidence.v1:org-1", []byte(`{"id":"case-1"}`))
	if err != nil {
		t.Fatalf("DigestHex(beta): %v", err)
	}
	if digestBeta == digestAlpha || hexBeta == hexAlpha {
		t.Fatal("new key must produce distinct digests from retired key")
	}

	// Retire alpha: beta artifacts still verify, alpha artifacts are rejected.
	t.Setenv(previousSecretsEnv, "")
	if err := VerifyJSON(tokBeta, &got); err != nil || got.OrgID != "org-2" {
		t.Fatalf("VerifyJSON(beta alone): err=%v got=%+v", err, got)
	}
	if err := VerifyJSON(tokAlpha, &got); !errors.Is(err, ErrInvalid) {
		t.Fatalf("retired alpha token must fail with ErrInvalid, got %v", err)
	}
	if ok, err := VerifyDigest("janusly.tool-approval.v1", []byte(`{"tool":"slack.post"}`), digestAlpha); err != nil || ok {
		t.Fatalf("retired alpha digest must not match: ok=%v err=%v", ok, err)
	}
	if ok, err := VerifyDigestHex("janusly.recovery-evidence.v1:org-1", []byte(`{"id":"case-1"}`), hexAlpha); err != nil || ok {
		t.Fatalf("retired alpha hex digest must not match: ok=%v err=%v", ok, err)
	}
}

func TestPreviousSecretsWithoutPrimaryFailsClosed(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "development")
	t.Setenv(secretEnv, "   ")
	t.Setenv(previousSecretsEnv, "old-secret")

	if _, err := SignJSON(map[string]string{"a": "b"}); err == nil {
		t.Fatal("SignJSON must fail when PREVIOUS is set without primary secret")
	}
	if _, err := VerifyDigest("purpose", []byte("data"), "abc"); err == nil {
		t.Fatal("VerifyDigest must fail when PREVIOUS is set without primary secret")
	}
	if _, err := VerifyDigestHex("purpose", []byte("data"), "abc"); err == nil {
		t.Fatal("VerifyDigestHex must fail when PREVIOUS is set without primary secret")
	}
}

func TestVerifyDigestProductionWithoutSecretReturnsError(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "production")
	t.Setenv(secretEnv, "")
	t.Setenv(previousSecretsEnv, "")

	if _, err := VerifyDigest("purpose", []byte("data"), ""); err == nil {
		t.Fatal("VerifyDigest in production without secret must return error even for empty digest")
	}
	if _, err := VerifyDigestHex("purpose", []byte("data"), ""); err == nil {
		t.Fatal("VerifyDigestHex in production without secret must return error even for empty digest")
	}
}

// Earlier releases keyed the HMAC with the raw variable, so a secret mounted
// with a trailing newline must keep verifying what they signed.
func TestPrimarySecretKeysTheRawValue(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "production")
	t.Setenv(secretEnv, "old-secret\n")
	t.Setenv(previousSecretsEnv, "")

	encoded := base64.RawURLEncoding.EncodeToString([]byte(`{"a":"b"}`))
	mac := hmac.New(sha256.New, []byte("old-secret\n"))
	mac.Write([]byte(version + "." + encoded))
	legacy := version + "." + encoded + "." + base64.RawURLEncoding.EncodeToString(mac.Sum(nil))
	var out map[string]string
	if err := VerifyJSON(legacy, &out); err != nil || out["a"] != "b" {
		t.Fatalf("token signed with the raw secret must verify: %v", err)
	}
	digest := hmac.New(sha256.New, []byte("old-secret\n"))
	digest.Write([]byte("purpose\x00data"))
	if ok, err := VerifyDigest("purpose", []byte("data"), base64.RawURLEncoding.EncodeToString(digest.Sum(nil))); err != nil || !ok {
		t.Fatalf("digest keyed with the raw secret must verify: ok=%v err=%v", ok, err)
	}
}
