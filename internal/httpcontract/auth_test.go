package httpcontract

import "testing"

func TestResolveNodeConfigAuthAndHostAllowlist(t *testing.T) {
	cfg, err := ResolveNodeConfig(map[string]any{
		"url": "https://api.github.com/repos/a/b",
		"auth": map[string]any{
			"type":         "bearer",
			"credential":   "gh-http",
			"allowedHosts": []any{"api.github.com", "*.example.com"},
		},
	}, false)
	if err != nil {
		t.Fatalf("valid bearer auth failed: %v", err)
	}
	if cfg.Auth == nil || cfg.Auth.HeaderName != "Authorization" || cfg.Auth.Credential != "gh-http" {
		t.Fatalf("unexpected auth config: %+v", cfg.Auth)
	}
	if !HostAllowed("api.github.com", cfg.Auth.AllowedHosts) ||
		!HostAllowed("sub.example.com", cfg.Auth.AllowedHosts) ||
		HostAllowed("example.com", cfg.Auth.AllowedHosts) ||
		HostAllowed("evil.com", cfg.Auth.AllowedHosts) {
		t.Fatal("HostAllowed mismatch")
	}

	// Conflicting header must be rejected.
	if _, err := ResolveNodeConfig(map[string]any{
		"url":     "https://api.example.com",
		"headers": map[string]any{"authorization": "Bearer manual"},
		"auth":    map[string]any{"type": "bearer", "credential": "cred"},
	}, false); err == nil {
		t.Fatal("expected conflict between headers.authorization and bearer auth")
	}

	// api_key_header requires valid non-forbidden headerName.
	if _, err := ResolveNodeConfig(map[string]any{
		"url":  "https://api.example.com",
		"auth": map[string]any{"type": "api_key_header", "credential": "cred", "headerName": "Host"},
	}, false); err == nil {
		t.Fatal("expected forbidden headerName rejection")
	}

	// Bare TLD wildcard like *.com must be rejected.
	if _, err := ResolveNodeConfig(map[string]any{
		"url":  "https://api.example.com",
		"auth": map[string]any{"type": "bearer", "credential": "cred", "allowedHosts": []any{"*.com"}},
	}, false); err == nil {
		t.Fatal("expected bare TLD wildcard rejection")
	}

	apiKeyCfg, err := ResolveNodeConfig(map[string]any{
		"url":  "https://api.example.com",
		"auth": map[string]any{"type": "api_key_header", "credential": "cred", "headerName": "X-API-Key"},
	}, false)
	if err != nil || apiKeyCfg.Auth.HeaderName != "X-API-Key" {
		t.Fatalf("valid api_key_header failed: %v %+v", err, apiKeyCfg.Auth)
	}
}
