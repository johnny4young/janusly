package httpcontract

import (
	"strings"
	"testing"
)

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

func TestResolveNodeConfigAuthRejectsUnsafeBindings(t *testing.T) {
	auth := func(credential string, hosts ...any) map[string]any {
		return map[string]any{"url": "https://api.example.com", "auth": map[string]any{
			"type": "bearer", "credential": credential, "allowedHosts": hosts,
		}}
	}
	for name, cfg := range map[string]map[string]any{
		"templated credential":   auth("{{input.credential}}"),
		"public suffix wildcard": auth("cred", "*.co.uk"),
		"private suffix":         auth("cred", "*.github.io"),
		"numeric wildcard":       auth("cred", "*.2.3.4"),
		"name over vault limit":  auth(strings.Repeat("c", MaxCredentialNameBytes+1)),
	} {
		for _, allowTemplates := range []bool{false, true} {
			if _, err := ResolveNodeConfig(cfg, allowTemplates); err == nil {
				t.Errorf("%s (templates=%v) must be rejected", name, allowTemplates)
			}
		}
	}
	for name, cfg := range map[string]map[string]any{
		"registrable wildcard":  auth("cred", "*.example.co.uk"),
		"name at vault limit":   auth(strings.Repeat("c", MaxCredentialNameBytes)),
		"github pages own site": auth("cred", "*.acme.github.io"),
	} {
		if _, err := ResolveNodeConfig(cfg, false); err != nil {
			t.Errorf("%s must be accepted: %v", name, err)
		}
	}
}
