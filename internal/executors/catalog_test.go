package executors

import (
	"context"
	"errors"
	"testing"
)

func TestCatalogLookupToolExecutor(t *testing.T) {
	toolExec := NewToolExecutor(NewToolRegistry())

	// Hit with path and fallbackKey forwarded.
	out, err := toolExec(context.Background(), Input{
		DryRun: true, // read-side tool must still run in dry-run validation
		Config: map[string]any{
			"tool": "catalog.lookup",
			"input": map[string]any{
				"type":        "service",
				"key":         "payments",
				"fallbackKey": "default",
				"path":        "owned_by.slack_channel",
				"default":     "#ops-triage",
			},
		},
		Catalog: &CatalogDeps{
			Lookup: func(_ context.Context, req CatalogLookupRequest) (map[string]any, error) {
				if req.Type != "service" || req.Key != "payments" || req.FallbackKey != "default" || req.Path != "owned_by.slack_channel" || !req.HasDefault || req.Default != "#ops-triage" {
					t.Fatalf("unexpected lookup request: %+v", req)
				}
				return map[string]any{
					"found": true, "type": req.Type, "key": req.Key, "resolvedKey": "payments",
					"path": req.Path, "hops": 1, "cycleDetected": false, "usedDefault": false,
					"value": "#payments-oncall",
				}, nil
			},
		},
	})
	if err != nil {
		t.Fatalf("catalog.lookup failed: %v", err)
	}
	result := out.(map[string]any)["result"].(map[string]any)
	if result["ok"] != true || result["found"] != true || result["value"] != "#payments-oncall" {
		t.Fatalf("unexpected tool result: %+v", result)
	}

	// Nil catalog deps returns caller default cleanly.
	out, err = toolExec(context.Background(), Input{
		Config: map[string]any{
			"tool": "catalog.lookup",
			"input": map[string]any{
				"type":    "service",
				"key":     "payments",
				"default": "#ops-triage",
			},
		},
	})
	if err != nil {
		t.Fatalf("nil deps failed: %v", err)
	}
	result = out.(map[string]any)["result"].(map[string]any)
	if result["ok"] != true || result["found"] != false || result["usedDefault"] != true || result["value"] != "#ops-triage" {
		t.Fatalf("nil deps default mismatch: %+v", result)
	}

	// Lookup error surfaces as {ok: false, error} under default envelope policy (read-side).
	out, err = toolExec(context.Background(), Input{
		Config: map[string]any{
			"tool": "catalog.lookup",
			"input": map[string]any{
				"type": "service",
				"key":  "payments",
				"path": "a.b.c",
			},
		},
		Catalog: &CatalogDeps{
			Lookup: func(context.Context, CatalogLookupRequest) (map[string]any, error) {
				return nil, errors.New("hop limit exceeded")
			},
		},
	})
	if err != nil {
		t.Fatalf("read-side error envelope should not throw: %v", err)
	}
	result = out.(map[string]any)["result"].(map[string]any)
	if result["ok"] != false || result["error"] != "hop limit exceeded" {
		t.Fatalf("unexpected error envelope: %+v", result)
	}
}
