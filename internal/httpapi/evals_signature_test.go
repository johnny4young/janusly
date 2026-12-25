package httpapi

import (
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/signature"
)

func TestSafeFailureSignatureHoldsNoPartOfACutSecret(t *testing.T) {
	const body = "Hx7Kq2Vw9Zt4Rb6Ny8Mc3Pd5"
	for name, secret := range map[string]string{
		"url password":        "https://svc:" + body + "@db.example.com/path",
		"google token":        "ya29." + body,
		"model key":           "sk-ant-" + body,
		"github token":        "ghp_" + body,
		"bearer":              "Bearer " + body,
		"database url":        "postgres://svc:" + body + "@db.example.com/app",
		"jwt":                 "eyJ" + body + "." + body + "." + body,
		"api key parameter":   "https://api.example.com/v1?api_key=" + body,
		"token parameter":     "https://api.example.com/v1?page=2&token=" + body,
		"signature parameter": "https://api.example.com/v1?page=2&sig=" + body + "&page=3",
	} {
		for pad := range 95 {
			message := strings.Repeat("x", pad) + " " + secret + " while calling the upstream service"
			cut := signature.Normalize(message, signature.Context{}).Signature
			got := evalExampleInput(cut, message)
			if strings.Contains(got, body[:2]) {
				t.Errorf("%s at %d: the provider would receive %q", name, pad, got)
			}
			got = safeFailureSignature(cut)
			if strings.Contains(got, body[:2]) {
				t.Errorf("%s at %d: part of the secret remains in %q", name, pad, got)
			}
			if again := safeFailureSignature(got); again != got {
				t.Errorf("%s at %d: not stable: %q then %q", name, pad, got, again)
			}
		}
	}
}

func TestSafeFailureSignatureText(t *testing.T) {
	for input, want := range map[string]string{
		"HTTP 401 on http node":        "HTTP 401 on http node",
		"upstream rejected the reque…": "upstream rejected the",
		"foo… https://a…":              "foo",
		"oneverylongword…":             "",
		"wide\u00a0space cu…":          "wide\u00a0space",
		"nonbreaking\u00a0cu…":         "nonbreaking",
		"":                             "",
	} {
		if got := safeFailureSignature(input); got != want {
			t.Errorf("safeFailureSignature(%q) = %q, want %q", input, got, want)
		}
	}
}
