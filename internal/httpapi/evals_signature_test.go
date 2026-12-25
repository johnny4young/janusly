package httpapi

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/signature"
)

func signatureOf(t *testing.T, failure any) string {
	t.Helper()
	raw, err := json.Marshal(failure)
	if err != nil {
		t.Fatal(err)
	}
	return safeFailureSignature(raw, signature.Context{NodeID: "call", NodeType: "http"})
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
		{map[string]any{"message": `Post "https://auth.example.com/oauth/token?grant_type=client_credentials": dial tcp 10.0.0.1:443: connect: connection refused`}, "Network timeout on http node"},
		{map[string]any{"message": `password: rejected: lookup auth.example.com: no such host`}, "DNS lookup failed on http node"},
	} {
		if got := signatureOf(t, tc.failure); got != tc.want {
			t.Errorf("%v = %q, want %q", tc.failure, got, tc.want)
		}
	}
}

// A signature taken from the original error may only be a fixed label.
func TestFixedFailureLabelsHoldNoErrorText(t *testing.T) {
	const canary = "hunter2"
	seen := map[string]bool{}
	for _, cause := range []string{
		"HTTP 401", "timeout", "no such host", "connection refused", "too many requests", "redirect limit exceeded", "quota exceeded",
		"model not found", "invalid JSON", "tool " + canary + " not found", "invalid tool input for " + canary, "missing secret " + canary,
		"secret " + canary + " not found", "", canary,
	} {
		for _, nodeType := range []string{"http", "ai"} {
			for _, provider := range []string{"", "openai", canary} {
				failure := map[string]any{"message": "password: " + canary + " " + cause + " " + canary, "provider": provider, "aiError": canary}
				raw, err := json.Marshal(failure)
				if err != nil {
					t.Fatal(err)
				}
				seen[signature.NormalizeJSON(raw, signature.Context{NodeType: nodeType}).Category] = true
				if got := safeFailureSignature(raw, signature.Context{NodeType: nodeType}); strings.Contains(got, canary) {
					t.Errorf("%q on %s: error text in %q", cause, nodeType, got)
				}
			}
		}
	}
	for _, category := range signature.Categories {
		if !seen[category] {
			t.Errorf("no error covers %q", category)
		}
	}
}

// A signature is scrubbed again when it is read, which must not undo what
// tells two causes apart where the length cut falls inside them.
func TestShortenedCausesStayApart(t *testing.T) {
	causes := []string{
		"http2: client connection lost", "http: server closed idle connection", "remote error: tls: bad certificate",
		"stopped after 10 redirects", "context canceled", "write tcp 10.0.0.1:1->10.0.0.2:443: use of closed network connection",
	}
	const cutAt = 79
	for pad := range 60 {
		url := `Post "https://a.example.com/` + strings.Repeat("a", pad) + `/oauth/token": `
		seen := map[string]string{}
		for _, cause := range causes {
			got := signatureOf(t, map[string]any{"message": url + cause})
			if again := scrubEvidenceText(got); again != got {
				t.Errorf("not stable: %q then %q", got, again)
			}
			if other, merged := seen[got]; merged && cutAt-len(url) >= 5 {
				t.Errorf("%q and %q are both %q", cause, other, got)
			}
			seen[got] = cause
		}
	}
}
