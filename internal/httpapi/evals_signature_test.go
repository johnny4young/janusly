package httpapi

import (
	"encoding/json"
	"strings"
	"testing"
)

func signatureOf(t *testing.T, failure any) string {
	t.Helper()
	raw, err := json.Marshal(failure)
	if err != nil {
		t.Fatal(err)
	}
	return consentedFailureSignature("call", json.RawMessage(`{"type":"http"}`), raw)
}

func TestConsentedFailureSignatureHoldsNoPartOfASecret(t *testing.T) {
	const body = "Hx7Kq2Vw9Zt4Rb6Ny8Mc3Pd5"
	for name, secret := range map[string]string{
		"url password":        "https://svc:" + body + "@db.example.com/path",
		"other url password":  "mongodb://svc:" + body + "@db.example.com/app",
		"google token":        "ya29." + body,
		"model key":           "sk-ant-" + body,
		"github token":        "ghp_" + body,
		"bearer":              "Bearer " + body,
		"basic":               "Authorization: Basic " + body,
		"database url":        "postgres://svc:" + body + "@db.example.com/app",
		"jwt":                 "eyJ" + body + "." + body + "." + body,
		"named password":      "password=" + body,
		"password in JSON":    `{"password":"` + body + " " + body + `"}`,
		"api key parameter":   "https://api.example.com/v1?api_key=" + body,
		"signature parameter": "https://api.example.com/v1?page=2&sig=" + body + "&page=3",
	} {
		// Every padding moves the length cut to another place in the secret.
		for pad := range 95 {
			message := strings.Repeat("x", pad) + " " + secret + " while calling the upstream service"
			got := signatureOf(t, map[string]any{"message": message})
			if strings.Contains(got, body[:2]) {
				t.Errorf("%s at %d: part of the secret remains in %q", name, pad, got)
			}
			if again := scrubEvidenceText(got); again != got {
				t.Errorf("%s at %d: not stable: %q then %q", name, pad, got, again)
			}
		}
	}
}

func TestConsentedFailureSignatureText(t *testing.T) {
	long := func(code string) string {
		return `charge rejected: {"code":"` + code + `","request":"` + strings.Repeat("a", 80) + `"}`
	}
	declined, currency := signatureOf(t, long("card_declined")), signatureOf(t, long("invalid_currency"))
	if declined == currency || !strings.Contains(declined, "card_declined") || !strings.Contains(currency, "invalid_currency") {
		t.Errorf("different failures must stay different: %q and %q", declined, currency)
	}
	for _, tc := range []struct {
		failure any
		want    string
	}{
		{map[string]any{"message": "refused", "statusCode": 401}, "HTTP 401 on http node"},
		{map[string]any{"message": "Missing secret: GITHUB_TOKEN"}, "Missing secret: GITHUB_TOKEN"},
		{map[string]any{"error": "login rejected: password=abc"}, "login rejected: password=[redacted]"},
		{"login rejected: password=abc", "login rejected: password=[redacted]"},
		{nil, "Unknown error"},
	} {
		if got := signatureOf(t, tc.failure); got != tc.want {
			t.Errorf("%v = %q, want %q", tc.failure, got, tc.want)
		}
	}
}
