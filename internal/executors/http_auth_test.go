package executors

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestHTTPExecutorFirstClassAuthAndRedirectStripping(t *testing.T) {
	var seenAuth, seenAPIKey string
	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seenAuth = r.Header.Get("Authorization")
		seenAPIKey = r.Header.Get("X-API-Key")
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer target.Close()

	exec := (&httpExecutor{opts: HTTPOptions{AllowPrivate: func() bool { return true }}}).execute

	// Bearer token injection
	_, err := exec(context.Background(), Input{
		Config: map[string]any{
			"url":  target.URL,
			"auth": map[string]any{"type": "bearer", "credential": "my-api"},
		},
		ResolveHTTPCredential: func(_ context.Context, name string) (string, error) {
			if name != "my-api" {
				t.Fatalf("unexpected credential name: %q", name)
			}
			return "secret-token-value-1234", nil
		},
	})
	if err != nil || seenAuth != "Bearer secret-token-value-1234" {
		t.Fatalf("bearer auth failed: err=%v seenAuth=%q", err, seenAuth)
	}

	// Host allowlist blocks exfiltration BEFORE resolving the credential
	resolved := false
	_, err = exec(context.Background(), Input{
		Config: map[string]any{
			"url": target.URL,
			"auth": map[string]any{
				"type":         "api_key_header",
				"credential":   "my-api",
				"headerName":   "X-API-Key",
				"allowedHosts": []any{"api.github.com"},
			},
		},
		ResolveHTTPCredential: func(_ context.Context, _ string) (string, error) {
			resolved = true
			return "should-not-resolve", nil
		},
	})
	if err == nil || resolved || !strings.Contains(err.Error(), "not allowed for host") {
		t.Fatalf("host allowlist must block before secret lookup: err=%v resolved=%v", err, resolved)
	}

	// Cross-origin redirect must strip custom api_key_header
	seenAPIKey = ""
	redirector := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, target.URL, http.StatusFound)
	}))
	defer redirector.Close()

	_, err = exec(context.Background(), Input{
		Config: map[string]any{
			"url": redirector.URL,
			"auth": map[string]any{
				"type":       "api_key_header",
				"credential": "my-api",
				"headerName": "X-API-Key",
			},
		},
		ResolveHTTPCredential: func(_ context.Context, _ string) (string, error) {
			return "super-secret-api-key", nil
		},
	})
	if err != nil || seenAPIKey != "" {
		t.Fatalf("custom api_key_header leaked across redirect: err=%v seenAPIKey=%q", err, seenAPIKey)
	}
}
