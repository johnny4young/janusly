package domain

import (
	"math"
	"testing"
)

func TestResolveTriggerRateLimitUsesDefaultForInvalidLegacyValues(t *testing.T) {
	for name, value := range map[string]any{
		"absent":     nil,
		"string":     "100",
		"zero":       float64(0),
		"negative":   float64(-1),
		"fractional": float64(1.5),
		"too high":   float64(TriggerRateLimitMaxPerMin + 1),
		"nan":        math.NaN(),
		"infinity":   math.Inf(1),
	} {
		t.Run(name, func(t *testing.T) {
			if got := ResolveTriggerRateLimitPerMin(value); got != TriggerDefaultRateLimitPerMin {
				t.Fatalf("got %d, want safe default %d", got, TriggerDefaultRateLimitPerMin)
			}
		})
	}
}

func TestResolveTriggerRateLimitPreservesValidBoundaries(t *testing.T) {
	for _, value := range []any{float64(1), 60, int64(TriggerRateLimitMaxPerMin)} {
		want, _ := validationFiniteNumber(value)
		if got := ResolveTriggerRateLimitPerMin(value); got != int(want) {
			t.Fatalf("ResolveTriggerRateLimitPerMin(%v) = %d, want %d", value, got, int(want))
		}
	}
}

func TestTriggerSelectorsRejectNonCanonicalValues(t *testing.T) {
	tests := []struct {
		name     string
		nodeType string
		config   map[string]any
	}{
		{name: "webhook key whitespace", nodeType: "webhook_received", config: map[string]any{"endpointKey": " events "}},
		{name: "email alias whitespace", nodeType: "email_received", config: map[string]any{"aliasKey": " alerts "}},
		{name: "email domain whitespace", nodeType: "email_received", config: map[string]any{"aliasKey": "alerts", "fromDomains": []any{" example.com"}}},
		{name: "email duplicate domain", nodeType: "email_received", config: map[string]any{"aliasKey": "alerts", "fromDomains": []any{"Example.com", "example.com"}}},
		{name: "pagerduty credential whitespace", nodeType: "pagerduty_incident", config: map[string]any{"webhookCredential": " webhook "}},
		{name: "file bucket whitespace", nodeType: "file_dropped", config: map[string]any{"bucket": " inbound "}},
		{name: "file extension dot", nodeType: "file_dropped", config: map[string]any{"bucket": "inbound", "extensions": []any{".csv"}}},
		{name: "file duplicate extension", nodeType: "file_dropped", config: map[string]any{"bucket": "inbound", "extensions": []any{"CSV", "csv"}}},
		{name: "mcp alias whitespace", nodeType: "mcp_server_event", config: map[string]any{"connectionAlias": " crm ", "resourceUri": "mcp://crm/accounts"}},
		{name: "mcp resource whitespace", nodeType: "mcp_server_event", config: map[string]any{"connectionAlias": "crm", "resourceUri": " mcp://crm/accounts"}},
		{name: "mcp event whitespace", nodeType: "mcp_server_event", config: map[string]any{"connectionAlias": "crm", "resourceUri": "mcp://crm/accounts", "eventTypes": []any{" updated "}}},
		{name: "mcp duplicate event", nodeType: "mcp_server_event", config: map[string]any{"connectionAlias": "crm", "resourceUri": "mcp://crm/accounts", "eventTypes": []any{"updated", "updated"}}},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			if err := ValidateTriggerConfig(test.nodeType, test.config); err == nil {
				t.Fatal("non-canonical trigger selector was accepted")
			}
		})
	}
}

func TestTriggerValidationAcceptsIntegerRateLimitFromInternalCallers(t *testing.T) {
	for _, config := range []map[string]any{
		{"endpointKey": "events", "rateLimitPerMin": 25},
		{"endpointKey": "events", "rateLimitPerMin": int32(25)},
		{"endpointKey": "events", "rateLimitPerMin": uint64(25)},
	} {
		if err := ValidateWebhookReceivedConfig(config); err != nil {
			t.Fatalf("integer rate limit rejected: %+v: %v", config, err)
		}
	}
}

func TestWebhookReceivedSignedProviderValidation(t *testing.T) {
	valid := []map[string]any{
		{"provider": "github", "webhookCredential": "gh-secret"},
		{"provider": "github", "webhookCredential": "gh-secret", "endpointKey": nil},
		{"provider": "github", "webhookCredential": "gh-secret", "allowedEvents": []any{"pull_request.opened", "issues"}},
		{"provider": "generic_hmac", "webhookCredential": "hmac-secret", "rateLimitPerMin": 120},
		{"endpointKey": "orders", "allowedEvents": []string{}},
	}
	for _, cfg := range valid {
		if err := ValidateWebhookReceivedConfig(cfg); err != nil {
			t.Fatalf("expected valid signed webhook config %+v, got %v", cfg, err)
		}
	}
	invalid := []map[string]any{
		{"provider": "unknown", "webhookCredential": "s"},
		{"provider": "   ", "endpointKey": "orders"},
		{"provider": "github"},
		{"provider": "github", "webhookCredential": "gh-secret", "endpointKey": "orders"},
		{"provider": "github", "webhookCredential": " spaced "},
		{"provider": "github", "webhookCredential": "s", "allowedEvents": []any{"pull_request", "PULL_REQUEST"}},
		{"endpointKey": "orders", "webhookCredential": "s"},
		{"endpointKey": "orders", "allowedEvents": []any{"pull_request"}},
	}
	for _, cfg := range invalid {
		if err := ValidateWebhookReceivedConfig(cfg); err == nil {
			t.Fatalf("expected invalid webhook config %+v to fail", cfg)
		}
	}
}

func TestTriggerDedupeConfigValidation(t *testing.T) {
	valid := []struct {
		name       string
		nodeType   string
		config     map[string]any
		wantExpr   string
		wantWindow int
	}{
		{
			name:     "absent dedupe config",
			nodeType: "webhook_received",
			config:   map[string]any{"provider": "github", "webhookCredential": "gh"},
		},
		{
			name:       "template expr with default window",
			nodeType:   "webhook_received",
			config:     map[string]any{"provider": "github", "webhookCredential": "gh", "dedupeKeyExpr": "{{trigger.pullRequest.id}}"},
			wantExpr:   "{{trigger.pullRequest.id}}",
			wantWindow: TriggerDefaultDedupeWindowSec,
		},
		{
			name:       "dotted path with custom window",
			nodeType:   "webhook_received",
			config:     map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.incident.id", "dedupeWindowSeconds": 120},
			wantExpr:   "payload.incident.id",
			wantWindow: 120,
		},
		{
			name:       "composite template with max window",
			nodeType:   "webhook_received",
			config:     map[string]any{"provider": "github", "webhookCredential": "gh", "dedupeKeyExpr": "pr:{{trigger.repository.fullName}}#{{trigger.pullRequest.number}}", "dedupeWindowSeconds": float64(TriggerMaxDedupeWindowSec)},
			wantExpr:   "pr:{{trigger.repository.fullName}}#{{trigger.pullRequest.number}}",
			wantWindow: TriggerMaxDedupeWindowSec,
		},
		{
			name:       "min window on pagerduty trigger",
			nodeType:   "pagerduty_incident",
			config:     map[string]any{"webhookCredential": "pd", "dedupeKeyExpr": "incidentId", "dedupeWindowSeconds": 1},
			wantExpr:   "incidentId",
			wantWindow: 1,
		},
		{
			name:       "email trigger with dedupeKeyExpr",
			nodeType:   "email_received",
			config:     map[string]any{"aliasKey": "support", "dedupeKeyExpr": "{{trigger.subject}}"},
			wantExpr:   "{{trigger.subject}}",
			wantWindow: TriggerDefaultDedupeWindowSec,
		},
		{
			name:       "file trigger with dedupeKeyExpr",
			nodeType:   "file_dropped",
			config:     map[string]any{"bucket": "in", "dedupeKeyExpr": "key", "dedupeWindowSeconds": 60},
			wantExpr:   "key",
			wantWindow: 60,
		},
		{
			name:       "mcp trigger with dedupeKeyExpr",
			nodeType:   "mcp_server_event",
			config:     map[string]any{"connectionAlias": "crm", "resourceUri": "mcp://crm/a", "dedupeKeyExpr": "payload.entityId"},
			wantExpr:   "payload.entityId",
			wantWindow: TriggerDefaultDedupeWindowSec,
		},
	}
	for _, tc := range valid {
		t.Run(tc.name, func(t *testing.T) {
			if err := ValidateTriggerConfig(tc.nodeType, tc.config); err != nil {
				t.Fatalf("expected valid config, got %v", err)
			}
			got, err := ResolveTriggerDedupeConfig(tc.nodeType, tc.config)
			if err != nil {
				t.Fatalf("resolve failed: %v", err)
			}
			if got.KeyExpr != tc.wantExpr || got.WindowSeconds != tc.wantWindow {
				t.Fatalf("got %+v, want expr=%q window=%d", got, tc.wantExpr, tc.wantWindow)
			}
		})
	}

	invalid := []struct {
		name     string
		nodeType string
		config   map[string]any
	}{
		{name: "window without expr", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeWindowSeconds": 60}},
		{name: "window zero", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.id", "dedupeWindowSeconds": 0}},
		{name: "window negative", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.id", "dedupeWindowSeconds": -10}},
		{name: "window above max", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.id", "dedupeWindowSeconds": TriggerMaxDedupeWindowSec + 1}},
		{name: "window fractional", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.id", "dedupeWindowSeconds": 10.5}},
		{name: "window string", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.id", "dedupeWindowSeconds": "60"}},
		{name: "expr non string", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": 123}},
		{name: "expr empty", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": ""}},
		{name: "expr whitespace", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": " payload.id "}},
		{name: "expr secret ref", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "{{secret.API_KEY}}"}},
		{name: "expr plain secret path", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "secret.API_KEY"}},
		{name: "expr env ref", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "{{env.HOME}}"}},
		{name: "expr prototype key", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.__proto__.x"}},
		{name: "expr constructor key", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "{{trigger.constructor}}"}},
		{name: "expr unbalanced open", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "{{trigger.id"}},
		{name: "expr unbalanced close", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "trigger.id}}"}},
		{name: "expr nested braces", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "{{trigger.{{id}}}}"}},
		{name: "expr empty braces", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "{{}}"}},
		{name: "expr double dot", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload..id"}},
		{name: "expr control char", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "payload.id\n"}},
		{name: "expr too deep", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "a.b.c.d.e.f.g.h.i.j.k.l.m.n.o.p.q"}},
		{name: "expr sensitive key", nodeType: "webhook_received", config: map[string]any{"endpointKey": "orders", "dedupeKeyExpr": "{{trigger.data.password}}"}},
	}
	for _, tc := range invalid {
		t.Run(tc.name, func(t *testing.T) {
			if err := ValidateTriggerConfig(tc.nodeType, tc.config); err == nil {
				t.Fatalf("expected invalid config %+v to fail", tc.config)
			}
		})
	}
}
