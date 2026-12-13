//go:build integration

package httpapi

import (
	"encoding/json"
	"fmt"
	"net/http"
	"testing"
	"time"
)

func TestOrgCatalogHTTPAndWorkflowExecution(t *testing.T) {
	h := newAPIHarness(t)
	other := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	suffix := fmt.Sprint(time.Now().UnixNano())

	viewerID := "viewer-cat-" + suffix
	if _, err := pool.Exec(t.Context(), `INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, 'viewer')`,
		"m-"+viewerID, h.org, viewerID); err != nil {
		t.Fatalf("seed viewer: %v", err)
	}

	// Viewer cannot upsert types or sync entries.
	if res := h.callAs(viewerID, "PUT", "/v1/catalog/types/team", map[string]any{"name": "Team"}); res.status != http.StatusForbidden {
		t.Fatalf("viewer upsert type: got %d, want 403: %+v", res.status, res.body)
	}

	// Admin creates types.
	if res := h.call("PUT", "/v1/catalog/types/team", map[string]any{
		"name": "Team", "description": "Engineering teams",
	}, ""); res.status != http.StatusOK {
		t.Fatalf("upsert team type: %d %+v", res.status, res.body)
	}
	if res := h.call("PUT", "/v1/catalog/types/service", map[string]any{
		"name": "Service", "description": "Production services",
	}, ""); res.status != http.StatusOK {
		t.Fatalf("upsert service type: %d %+v", res.status, res.body)
	}

	// Sync teams & services with 2-hop links.
	if res := h.call("PUT", "/v1/catalog/types/team/entries/sync", map[string]any{
		"source": "ci",
		"entries": []any{
			map[string]any{
				"externalKey": "platform-sre",
				"name":        "Platform SRE",
				"attributes":  map[string]any{"slack_channel": "#sre-escalation", "api_key": "must-redact"},
			},
			map[string]any{
				"externalKey": "payments-eng",
				"name":        "Payments Engineering",
				"attributes":  map[string]any{"slack_channel": "#payments-oncall"},
				"links":       []any{map[string]any{"relation": "escalates_to", "targetType": "team", "targetKey": "platform-sre"}},
			},
		},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("sync teams: %d %+v", res.status, res.body)
	} else {
		data := res.body["data"].(map[string]any)
		if data["upserted"] != float64(2) || data["links"] != float64(1) || data["redactedFields"] != float64(1) {
			t.Fatalf("unexpected sync response: %+v", data)
		}
	}

	if res := h.call("PUT", "/v1/catalog/types/service/entries/sync", map[string]any{
		"source": "ci",
		"entries": []any{
			map[string]any{
				"externalKey": "payments",
				"name":        "Payments API",
				"attributes":  map[string]any{"tier": "tier-0"},
				"links":       []any{map[string]any{"relation": "owned_by", "targetType": "team", "targetKey": "payments-eng"}},
			},
		},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("sync services: %d %+v", res.status, res.body)
	}

	// Viewer can list types, entries, and lookup.
	if res := h.callAs(viewerID, "GET", "/v1/catalog/types", nil); res.status != http.StatusOK {
		t.Fatalf("viewer list types: %d %+v", res.status, res.body)
	} else if len(res.body["data"].(map[string]any)["types"].([]any)) != 2 {
		t.Fatalf("expected 2 catalog types: %+v", res.body)
	}

	if res := h.callAs(viewerID, "GET", "/v1/catalog/types/service/entries", nil); res.status != http.StatusOK {
		t.Fatalf("viewer list entries: %d %+v", res.status, res.body)
	}

	if res := h.callAs(viewerID, "GET", "/v1/catalog/lookup?type=service&key=payments&path=owned_by.escalates_to.slack_channel", nil); res.status != http.StatusOK {
		t.Fatalf("viewer 2-hop lookup: %d %+v", res.status, res.body)
	} else {
		data := res.body["data"].(map[string]any)
		if data["found"] != true || data["hops"] != float64(2) || data["value"] != "#sre-escalation" {
			t.Fatalf("unexpected 2-hop lookup data: %+v", data)
		}
	}

	// Hop limit > 2 returns 400.
	if res := h.call("GET", "/v1/catalog/lookup?type=service&key=payments&path=a.b.c.d", nil, ""); res.status != http.StatusBadRequest {
		t.Fatalf("expected 400 for >2 hops, got %d %+v", res.status, res.body)
	}

	// Audit receipts written.
	var upsertedAudits, syncedAudits int
	if err := pool.QueryRow(t.Context(), `SELECT count(*) FROM audit_logs WHERE org_id = $1 AND action = 'catalog.type.upserted'`, h.org).Scan(&upsertedAudits); err != nil || upsertedAudits != 2 {
		t.Fatalf("expected 2 catalog.type.upserted audits, got %d err=%v", upsertedAudits, err)
	}
	if err := pool.QueryRow(t.Context(), `SELECT count(*) FROM audit_logs WHERE org_id = $1 AND action = 'catalog.entries.synced'`, h.org).Scan(&syncedAudits); err != nil || syncedAudits != 2 {
		t.Fatalf("expected 2 catalog.entries.synced audits, got %d err=%v", syncedAudits, err)
	}

	// Cross-org isolation: other org sees no types, 404 on entries, found=false on lookup.
	if res := other.call("GET", "/v1/catalog/types", nil, ""); res.status != http.StatusOK {
		t.Fatalf("other org list types: %d", res.status)
	} else if len(res.body["data"].(map[string]any)["types"].([]any)) != 0 {
		t.Fatalf("other org leaked types: %+v", res.body)
	}
	if res := other.call("GET", "/v1/catalog/types/service/entries", nil, ""); res.status != http.StatusNotFound {
		t.Fatalf("other org list entries: got %d, want 404", res.status)
	}
	if res := other.call("GET", "/v1/catalog/lookup?type=service&key=payments&path=owned_by.slack_channel", nil, ""); res.status != http.StatusOK {
		t.Fatalf("other org lookup: %d", res.status)
	} else if res.body["data"].(map[string]any)["found"] != false {
		t.Fatalf("other org lookup leaked entry: %+v", res.body)
	}

	// Workflow execution using built-in catalog.lookup tool.
	startRes := h.call("POST", "/v1/start", map[string]any{
		"workflow": map[string]any{
			"id":         "wf-cat-lookup-" + suffix,
			"name":       "Catalog Lookup Flow",
			"dslVersion": "1.0",
			"nodes": []any{
				map[string]any{
					"id":   "resolve",
					"type": "tool",
					"config": map[string]any{
						"tool": "catalog.lookup",
						"input": map[string]any{
							"type":        "service",
							"key":         "{{context.input.service}}",
							"fallbackKey": "payments",
							"path":        "owned_by.slack_channel",
							"default":     "#ops-default",
						},
					},
				},
			},
			"edges": []any{},
			"outputs": map[string]any{
				"channel": "{{context.resolve.output.result.value}}",
			},
		},
		"input": map[string]any{"service": "unknown-service"},
	}, "")
	if startRes.status != http.StatusOK && startRes.status != http.StatusCreated {
		t.Fatalf("start workflow: %d %+v", startRes.status, startRes.body)
	}
	runID := extractRunID(t, startRes)
	h.waitRun(runID, "succeeded")
	runRes := h.call("GET", "/v1/run?runId="+runID, nil, "")
	if runRes.status != http.StatusOK {
		t.Fatalf("get run: %d %+v", runRes.status, runRes.body)
	}
	run := runRes.body["data"].(map[string]any)["run"].(map[string]any)
	output := run["outputJson"].(map[string]any)
	if output["channel"] != "#payments-oncall" {
		t.Fatalf("workflow catalog.lookup resolved %q, want #payments-oncall (run=%+v)", output["channel"], run)
	}
}

func TestOrgCatalogSyncHTTPNumbersPruneGuardAndInboundAudit(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	for _, slug := range []string{"team", "service"} {
		if res := h.call("PUT", "/v1/catalog/types/"+slug, map[string]any{"name": slug}, ""); res.status != http.StatusOK {
			t.Fatalf("upsert %s: %d %+v", slug, res.status, res.body)
		}
	}
	if res := h.call("PUT", "/v1/catalog/types/team/entries/sync", map[string]any{
		"source":  "hr",
		"entries": []any{map[string]any{"externalKey": "sre", "name": "SRE", "attributes": map[string]any{"pd_id": json.Number("9007199254740993")}}},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("sync teams: %d %+v", res.status, res.body)
	}
	var stored string
	if err := pool.QueryRow(t.Context(), `SELECT attributes_json->>'pd_id' FROM catalog_entries WHERE org_id = $1 AND external_key = 'sre'`, h.org).Scan(&stored); err != nil || stored != "9007199254740993" {
		t.Fatalf("sync body lost integer precision: stored=%q err=%v", stored, err)
	}
	if res := h.call("PUT", "/v1/catalog/types/team/entries/sync", map[string]any{
		"source":  "hr",
		"entries": []any{map[string]any{"externalKey": "bad-num", "name": "BadNum", "attributes": map[string]any{"n": json.Number("1e200000")}}},
	}, ""); res.status != http.StatusBadRequest {
		t.Fatalf("extreme numeric exponent must return 400, got %d %+v", res.status, res.body)
	}
	if res := h.call("PUT", "/v1/catalog/types/service/entries/sync", map[string]any{
		"source":  "git",
		"entries": []any{map[string]any{"externalKey": "api", "name": "API", "links": []any{map[string]any{"relation": "owned_by", "targetType": "team", "targetKey": "sre"}}}},
	}, ""); res.status != http.StatusOK {
		t.Fatalf("sync services: %d %+v", res.status, res.body)
	}

	conflict := h.call("PUT", "/v1/catalog/types/service/entries/sync", map[string]any{
		"source":  "cmdb",
		"entries": []any{map[string]any{"externalKey": "api", "name": "API"}},
	}, "")
	errBody, _ := conflict.body["error"].(map[string]any)
	if conflict.status != http.StatusConflict || errBody["code"] != "catalog_source_conflict" {
		t.Fatalf("taking over git's entry must return 409 catalog_source_conflict, got %d %+v", conflict.status, conflict.body)
	}

	if res := h.call("PUT", "/v1/catalog/types/team/entries/sync", map[string]any{
		"source": "hr", "pruneMissing": true, "entries": []any{},
	}, ""); res.status != http.StatusBadRequest {
		t.Fatalf("unconfirmed empty prune: got %d, want 400: %+v", res.status, res.body)
	}
	res := h.call("PUT", "/v1/catalog/types/team/entries/sync", map[string]any{
		"source": "hr", "pruneMissing": true, "allowEmptyPrune": true, "entries": []any{},
	}, "")
	if res.status != http.StatusOK {
		t.Fatalf("confirmed empty prune: %d %+v", res.status, res.body)
	}
	if data := res.body["data"].(map[string]any); data["pruned"] != float64(1) || data["prunedInboundLinks"] != float64(1) {
		t.Fatalf("prune response must count the cascaded inbound link: %+v", data)
	}
	var audited string
	if err := pool.QueryRow(t.Context(), `SELECT metadata->>'prunedInboundLinks' FROM audit_logs WHERE org_id = $1 AND action = 'catalog.entries.synced' AND metadata->>'pruned' = '1'`, h.org).Scan(&audited); err != nil || audited != "1" {
		t.Fatalf("audit must record prunedInboundLinks: %q err=%v", audited, err)
	}
}
