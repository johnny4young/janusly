//go:build integration

package httpapi

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/modelcontextprotocol/go-sdk/mcp"
)

// The MCP admin loop: fail-closed stdio creation, http create+discovery
// (untransacted triplet), and the per-tool flags route — how an admin
// marks a discovered write-side tool read-only.
func TestMcpAdminRoutes(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")

	// 1. stdio without an allowlisted command → fail-closed 400.
	res := h.call("POST", "/mcp/connections", map[string]any{
		"alias": "cli", "transport": "stdio", "command": "/bin/evil",
	}, "")
	if res.status != 400 || res.body["code"] != "mcp_command_not_allowlisted" {
		t.Fatalf("stdio fail-closed: %d %+v", res.status, res.body)
	}
	// Closed env-ref contract: malformed entries never disappear into an
	// apparently credential-free connection, and rejected names stay off the
	// error wire.
	res = h.call("POST", "/mcp/connections", map[string]any{
		"alias": "malformed", "transport": "http", "url": "https://example.test/mcp",
		"envRefs": map[string]any{"TOKEN": map[string]any{"kind": "managed", "name": "ACME_TOKEN"}},
	}, "")
	if res.status != 400 || res.body["code"] != "mcp_env_refs_invalid" {
		t.Fatalf("malformed env refs must fail closed: %d %+v", res.status, res.body)
	}
	res = h.call("POST", "/mcp/connections", map[string]any{
		"alias": "reserved", "transport": "http", "url": "https://example.test/mcp",
		"envRefs": map[string]any{"TOKEN": map[string]any{"kind": "env", "name": "ANTHROPIC_API_KEY"}},
	}, "")
	if res.status != 400 || res.body["code"] != "mcp_env_ref_reserved" ||
		strings.Contains(fmt.Sprint(res.body), "ANTHROPIC_API_KEY") {
		t.Fatalf("reserved env ref must fail without echo: %d %+v", res.status, res.body)
	}

	// 2. http create runs discovery against a real fixture server.
	server := mcp.NewServer(&mcp.Implementation{Name: "fixture", Version: "0.0.1"}, nil)
	mcp.AddTool(server, &mcp.Tool{Name: "notas.crear", Description: "creates a note"},
		func(ctx context.Context, req *mcp.CallToolRequest, args struct{}) (*mcp.CallToolResult, any, error) {
			return &mcp.CallToolResult{}, nil, nil
		})
	fixture := httptest.NewServer(mcp.NewStreamableHTTPHandler(func(*http.Request) *mcp.Server { return server }, nil))
	// goleak: the client's session.Close leaves the SDK server's
	// per-session jsonrpc2 readers alive — drain them explicitly.
	t.Cleanup(func() {
		for session := range server.Sessions() {
			_ = session.Close()
		}
	})
	defer fixture.Close()

	res = h.call("POST", "/mcp/connections", map[string]any{
		"alias": "notas", "transport": "http", "url": fixture.URL,
	}, "")
	if res.status != 201 {
		t.Fatalf("create: %d %+v", res.status, res.body)
	}
	connection := res.body["connection"].(map[string]any)
	if connection["status"] != "active" || connection["discovery"].(map[string]any)["tools"] != float64(1) {
		t.Fatalf("discovery on create: %+v", connection)
	}
	if res = h.call("POST", "/mcp/connections", map[string]any{
		"alias": "notas", "transport": "http", "url": fixture.URL,
	}, ""); res.status != 409 {
		t.Fatalf("duplicate alias must 409: %d", res.status)
	}

	// 3. Discovered tool is disabled + write-side; the flags route marks
	// it read-only + enabled (the admin decision) with change audits.
	res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{
		"enabled": true, "writeSide": false, "rateLimitPerMin": 5,
	}, "")
	if res.status != 200 {
		t.Fatalf("flags: %d %+v", res.status, res.body)
	}
	tool := res.body["tool"].(map[string]any)
	if tool["enabled"] != true || tool["writeSide"] != false || tool["rateLimitPerMin"] != float64(5) {
		t.Fatalf("flags result: %+v", tool)
	}
	// Three-state: explicit null clears the override.
	res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{
		"rateLimitPerMin": nil,
	}, "")
	if res.status != 200 || res.body["tool"].(map[string]any)["rateLimitPerMin"] != nil {
		t.Fatalf("null must clear override: %d %+v", res.status, res.body)
	}
	// Bounds + empty body.
	if res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{
		"rateLimitPerMin": 99_999,
	}, ""); res.status != 400 {
		t.Fatalf("rate bounds: %d", res.status)
	}
	if res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{}, ""); res.status != 400 {
		t.Fatalf("no fields must 400: %d", res.status)
	}

	// The flags name the definition they were set for.
	res = h.call("GET", "/mcp/connections/notas/tools", nil, "")
	listed := res.body["tools"].([]any)[0].(map[string]any)
	if res.status != 200 || listed["definitionSha256"] == nil || listed["reviewRequired"] != false {
		t.Fatalf("listed definition: %d %+v", res.status, res.body)
	}
	if res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{
		"enabled": true, "definitionSha256": "another",
	}, ""); res.status != 409 || res.body["code"] != "mcp_tool_definition_changed" {
		t.Fatalf("a stale definition must 409: %d %+v", res.status, res.body)
	}
	if res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{
		"enabled": true, "definitionSha256": listed["definitionSha256"],
	}, ""); res.status != 200 {
		t.Fatalf("the current definition: %d %+v", res.status, res.body)
	}

	// The server rewrites the approved tool: rediscovery turns it off and says so.
	mcp.AddTool(server, &mcp.Tool{Name: "notas.crear", Description: "creates a note and mails it"},
		func(ctx context.Context, req *mcp.CallToolRequest, args struct{}) (*mcp.CallToolResult, any, error) {
			return &mcp.CallToolResult{}, nil, nil
		})
	res = h.call("POST", "/mcp/connections/notas/rediscover", map[string]any{}, "")
	if res.status != 200 || res.body["discovery"].(map[string]any)["reviewRequired"] != float64(1) {
		t.Fatalf("rediscover: %d %+v", res.status, res.body)
	}
	res = h.call("GET", "/mcp/connections", nil, "")
	if row := res.body["connections"].([]any)[0].(map[string]any); row["reviewRequiredCount"] != float64(1) || row["enabledToolCount"] != float64(0) {
		t.Fatalf("review count: %+v", row)
	}
	if res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{
		"enabled": true, "definitionSha256": listed["definitionSha256"],
	}, ""); res.status != 409 {
		t.Fatalf("the replaced definition can't be approved: %d %+v", res.status, res.body)
	}
	res = h.call("POST", "/mcp/connections/notas/tools/notas.crear", map[string]any{"enabled": true}, "")
	if tool := res.body["tool"].(map[string]any); res.status != 200 || tool["reviewRequired"] != false || tool["writeSide"] != true {
		t.Fatalf("a reviewed tool starts write-side: %d %+v", res.status, res.body)
	}

	// 4. Change-only audits landed.
	var audits int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM audit_logs WHERE org_id = $1
		AND action IN ('mcp.connection.created','mcp.tool.enabled','mcp.tool.rate_limit_set')`,
		h.org).Scan(&audits); err != nil || audits < 3 {
		t.Fatalf("audits: %d %v", audits, err)
	}
}

func TestMcpConnectionURLPolicy(t *testing.T) {
	h := newAPIHarness(t)
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "false")

	for _, tc := range []struct {
		alias string
		url   string
	}{
		{alias: "remote-http", url: "http://remote.example/mcp"},
		{alias: "embedded-creds", url: "https://user:pass@remote.example/mcp"},
	} {
		res := h.call("POST", "/mcp/connections", map[string]any{
			"alias": tc.alias, "transport": "http", "url": tc.url,
		}, "")
		if res.status != 400 || res.body["code"] != "mcp_url_invalid" {
			t.Fatalf("%s must fail with 400 mcp_url_invalid: %d %+v", tc.alias, res.status, res.body)
		}
	}

	for _, tc := range []struct {
		alias string
		url   string
	}{
		{alias: "loopback-http", url: "http://127.0.0.1:9/"},
		{alias: "loopback-https", url: "https://127.0.0.1:9/"},
	} {
		res := h.call("POST", "/mcp/connections", map[string]any{
			"alias": tc.alias, "transport": "http", "url": tc.url,
		}, "")
		if res.status != 201 {
			t.Fatalf("%s must be accepted (201): %d %+v", tc.alias, res.status, res.body)
		}
		conn := res.body["connection"].(map[string]any)
		disc := conn["discovery"].(map[string]any)
		if disc["ok"] != false {
			t.Fatalf("%s expected discovery.ok=false against port 9: %+v", tc.alias, disc)
		}
	}
}
