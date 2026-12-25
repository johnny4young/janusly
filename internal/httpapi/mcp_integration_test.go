//go:build integration

package httpapi

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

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
		AND action IN ('mcp.connection.created','mcp.tool.enabled','mcp.tool.rate_limit_set','mcp.tool.write_side_set')`,
		h.org).Scan(&audits); err != nil || audits < 4 {
		t.Fatalf("audits: %d %v", audits, err)
	}
}

func TestMcpToolWriteSideAuditAndConcurrency(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")

	server := mcp.NewServer(&mcp.Implementation{Name: "fixture", Version: "0.0.1"}, nil)
	mcp.AddTool(server, &mcp.Tool{Name: "records.delete", Description: "deletes a record"},
		func(ctx context.Context, req *mcp.CallToolRequest, args struct{}) (*mcp.CallToolResult, any, error) {
			return &mcp.CallToolResult{}, nil, nil
		})
	fixture := httptest.NewServer(mcp.NewStreamableHTTPHandler(func(*http.Request) *mcp.Server { return server }, nil))
	t.Cleanup(func() {
		for session := range server.Sessions() {
			_ = session.Close()
		}
	})
	defer fixture.Close()

	res := h.call("POST", "/mcp/connections", map[string]any{
		"alias": "crm", "transport": "http", "url": fixture.URL,
	}, "")
	if res.status != 201 {
		t.Fatalf("create connection: %d %+v", res.status, res.body)
	}

	readWriteSideAudits := func() []map[string]any {
		rows, err := pool.Query(ctx, `SELECT metadata FROM audit_logs
			WHERE org_id = $1 AND action = 'mcp.tool.write_side_set' ORDER BY created_at ASC, id ASC`, h.org)
		if err != nil {
			t.Fatalf("query audit_logs: %v", err)
		}
		defer rows.Close()
		var out []map[string]any
		for rows.Next() {
			var raw []byte
			if err := rows.Scan(&raw); err != nil {
				t.Fatalf("scan metadata: %v", err)
			}
			var meta map[string]any
			if err := json.Unmarshal(raw, &meta); err != nil {
				t.Fatalf("unmarshal metadata: %v", err)
			}
			out = append(out, meta)
		}
		return out
	}

	// 1. Isolated true -> false transition emits mcp.tool.write_side_set without touching enabled.
	res = h.call("POST", "/mcp/connections/crm/tools/records.delete", map[string]any{"writeSide": false}, "")
	if res.status != 200 || res.body["tool"].(map[string]any)["writeSide"] != false {
		t.Fatalf("downgrade writeSide: %d %+v", res.status, res.body)
	}
	audits := readWriteSideAudits()
	if len(audits) != 1 || audits[0]["alias"] != "crm" || audits[0]["toolName"] != "records.delete" ||
		audits[0]["before"] != true || audits[0]["after"] != false {
		t.Fatalf("unexpected write_side_set audit after downgrade: %+v", audits)
	}

	// 2. No-op update does not emit a duplicate audit row.
	res = h.call("POST", "/mcp/connections/crm/tools/records.delete", map[string]any{"writeSide": false}, "")
	if res.status != 200 {
		t.Fatalf("no-op writeSide: %d %+v", res.status, res.body)
	}
	if got := readWriteSideAudits(); len(got) != 1 {
		t.Fatalf("no-op must not emit audit row, got %+v", got)
	}

	// 3. Upgrade false -> true emits audit row with before=false, after=true.
	res = h.call("POST", "/mcp/connections/crm/tools/records.delete", map[string]any{"writeSide": true}, "")
	if res.status != 200 || res.body["tool"].(map[string]any)["writeSide"] != true {
		t.Fatalf("upgrade writeSide: %d %+v", res.status, res.body)
	}
	audits = readWriteSideAudits()
	if len(audits) != 2 || audits[1]["before"] != false || audits[1]["after"] != true {
		t.Fatalf("unexpected write_side_set audit after upgrade: %+v", audits)
	}

	// 4. Deterministic concurrency: hold FOR UPDATE on parent connection while
	// modifying write_side=false, wait until concurrent exposeToAi POST blocks on
	// pg_blocking_pids, then commit and verify neither update is lost.
	holdTx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin holdTx: %v", err)
	}
	defer func() { _ = holdTx.Rollback(ctx) }()

	var holdPID int32
	if err := holdTx.QueryRow(ctx, `SELECT pg_backend_pid()`).Scan(&holdPID); err != nil {
		t.Fatalf("pg_backend_pid: %v", err)
	}
	var connID string
	if err := holdTx.QueryRow(ctx, `SELECT id FROM mcp_connections WHERE org_id = $1 AND alias = $2 FOR UPDATE`,
		h.org, "crm").Scan(&connID); err != nil {
		t.Fatalf("lock connection: %v", err)
	}
	if _, err := holdTx.Exec(ctx, `UPDATE mcp_tool_descriptors SET write_side = false WHERE connection_id = $1 AND name = $2`,
		connID, "records.delete"); err != nil {
		t.Fatalf("update write_side in holdTx: %v", err)
	}

	type callResult struct {
		res apiResponse
	}
	done := make(chan callResult, 1)
	go func() {
		done <- callResult{res: h.call("POST", "/mcp/connections/crm/tools/records.delete", map[string]any{
			"exposeToAi": true,
		}, "")}
	}()

	deadline := time.Now().Add(5 * time.Second)
	blocked := false
	for time.Now().Before(deadline) {
		if err := pool.QueryRow(ctx, `SELECT EXISTS (
			SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))
		)`, holdPID).Scan(&blocked); err != nil {
			t.Fatalf("check pg_blocking_pids: %v", err)
		}
		if blocked {
			break
		}
		select {
		case got := <-done:
			t.Fatalf("concurrent POST completed without waiting on FOR UPDATE lock: %d %+v", got.res.status, got.res.body)
		default:
			time.Sleep(15 * time.Millisecond)
		}
	}
	if !blocked {
		t.Fatal("timed out waiting for concurrent POST to block on FOR UPDATE lock")
	}

	if err := holdTx.Commit(ctx); err != nil {
		t.Fatalf("commit holdTx: %v", err)
	}
	got := <-done
	if got.res.status != 200 {
		t.Fatalf("concurrent POST failed: %d %+v", got.res.status, got.res.body)
	}
	tool := got.res.body["tool"].(map[string]any)
	if tool["writeSide"] != false || tool["exposeToAi"] != true {
		t.Fatalf("lost update after concurrent writeSide change: %+v", tool)
	}

	var dbWriteSide, dbExpose bool
	if err := pool.QueryRow(ctx, `SELECT write_side, expose_to_ai FROM mcp_tool_descriptors WHERE connection_id = $1 AND name = $2`,
		connID, "records.delete").Scan(&dbWriteSide, &dbExpose); err != nil {
		t.Fatalf("read final descriptor: %v", err)
	}
	if dbWriteSide || !dbExpose {
		t.Fatalf("final DB state lost update: write_side=%v expose_to_ai=%v", dbWriteSide, dbExpose)
	}
}
