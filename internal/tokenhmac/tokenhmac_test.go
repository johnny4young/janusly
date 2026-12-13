package tokenhmac

import (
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
