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

func TestInlineCatalogInConditionAndLoopExecutors(t *testing.T) {
	lookup := func(typeSlug, key, path string) (any, bool, error) {
		if typeSlug == "service" && key == "payments" {
			switch path {
			case "tier":
				return "tier-1", true, nil
			case "owner_team.approver":
				return "alice@example.com", true, nil
			}
		}
		if typeSlug == "service" && key == "broken" {
			return nil, false, errors.New("catalog lookup failed")
		}
		return nil, false, nil
	}

	condExec := Registry()["condition"]
	out, err := condExec(context.Background(), Input{
		Config: map[string]any{
			"expression": `catalog("service", context.trigger.output.service).tier === "tier-1"`,
		},
		Context: map[string]any{
			"trigger": map[string]any{"output": map[string]any{"service": "payments"}},
		},
		LookupCatalog: lookup,
	})
	if err != nil {
		t.Fatalf("condition with inline catalog failed: %v", err)
	}
	if out.(map[string]any)["result"] != true {
		t.Fatalf("expected true condition result, got %#v", out)
	}

	// Condition fails closed when LookupCatalog errors.
	if _, err := condExec(context.Background(), Input{
		Config: map[string]any{
			"expression": `catalog("service", context.trigger.output.service).tier === "tier-1"`,
		},
		Context: map[string]any{
			"trigger": map[string]any{"output": map[string]any{"service": "broken"}},
		},
		LookupCatalog: lookup,
	}); err == nil {
		t.Fatal("condition executor must fail closed when catalog lookup errors")
	}

	// Loop executor resolves deferred per-item catalog/coalesce templates.
	loopExec := Registry()["loop"]
	loopOut, err := loopExec(context.Background(), Input{
		Config: map[string]any{
			"items": []any{
				map[string]any{"service": "payments"},
				map[string]any{"service": "unknown"},
			},
			"mapping": map[string]any{
				"approver": `{{coalesce(catalog("service", item.service, "owner_team.approver"), "fallback-lead")}}`,
			},
		},
		Context:       map[string]any{},
		LookupCatalog: lookup,
	})
	if err != nil {
		t.Fatalf("loop with inline catalog failed: %v", err)
	}
	items := loopOut.(map[string]any)["items"].([]any)
	if len(items) != 2 ||
		items[0].(map[string]any)["approver"] != "alice@example.com" ||
		items[1].(map[string]any)["approver"] != "fallback-lead" {
		t.Fatalf("unexpected loop catalog results: %#v", items)
	}
}
