package hookbridge

import (
	"bytes"
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/hookwire"
)

func TestCursorHooksMapToWireEvents(t *testing.T) {
	raw := []byte(`{
		"conversation_id": "cur-sess-1",
		"cursor_version": "0.50.0",
		"hook_event_name": "sessionStart",
		"workspace_roots": ["/Users/ops/repos/payments-service"],
		"model": "claude-sonnet-4-6"
	}`)
	event, err := Build(raw, "", goldenNow)
	if err != nil {
		t.Fatalf("build cursor sessionStart: %v", err)
	}
	if event.Runtime() != hookwire.RuntimeCursor {
		t.Fatalf("expected runtime %q, got %q", hookwire.RuntimeCursor, event.Runtime())
	}
	if event.Type != hookwire.TypeSessionStarted || event.Data.Project != "payments-service" ||
		event.Data.SessionID != "cur-sess-1" || event.Data.RuntimeVersion != "0.50.0" {
		t.Fatalf("unexpected cursor session event: %+v", event)
	}

	toolRaw := []byte(`{
		"conversation_id": "cur-sess-1",
		"hook_event_name": "postToolUse",
		"tool_name": "MCP:stripe:create_refund",
		"tool_use_id": "tu-cur-1",
		"duration_ms": 142
	}`)
	toolEvent, err := Build(toolRaw, hookwire.RuntimeCursor, goldenNow)
	if err != nil {
		t.Fatalf("build cursor postToolUse: %v", err)
	}
	if toolEvent.Type != hookwire.TypeToolCompleted || toolEvent.Data.ToolKind != hookwire.ToolMCP ||
		toolEvent.Data.MCPServer != "stripe" || toolEvent.Data.Status != "ok" {
		t.Fatalf("unexpected cursor tool event: %+v", toolEvent)
	}

	mcpExecRaw := []byte(`{
		"conversation_id": "cur-sess-1",
		"hook_event_name": "afterMCPExecution",
		"mcp_server_name": "janusly",
		"tool_name": "runs.start",
		"tool_use_id": "tu-cur-mcp",
		"tool_response": {"runId": "run_cur_1"}
	}`)
	mcpExecEvent, err := Build(mcpExecRaw, hookwire.RuntimeCursor, goldenNow)
	if err != nil {
		t.Fatalf("build cursor afterMCPExecution: %v", err)
	}
	if mcpExecEvent.Data.ToolKind != hookwire.ToolMCP || mcpExecEvent.Data.MCPServer != "janusly" ||
		mcpExecEvent.Data.JanuslyRefs == nil || mcpExecEvent.Data.JanuslyRefs.RunID != "run_cur_1" {
		t.Fatalf("unexpected cursor MCP execution event: %+v", mcpExecEvent)
	}

	shellRaw := []byte(`{
		"conversation_id": "cur-sess-1",
		"hook_event_name": "beforeShellExecution",
		"command": "curl -H 'Authorization: Bearer secret' https://example.com",
		"generation_id": "gen-1"
	}`)
	shellEvent1, err := Build(shellRaw, hookwire.RuntimeCursor, goldenNow)
	if err != nil {
		t.Fatalf("build cursor beforeShellExecution: %v", err)
	}
	if shellEvent1.Type != hookwire.TypeToolRequested || shellEvent1.Data.Tool != "Shell" ||
		strings.Contains(shellEvent1.Data.Tool, "curl") {
		t.Fatalf("unexpected cursor shell event: %+v", shellEvent1)
	}
	shellEvent2, err := Build(shellRaw, hookwire.RuntimeCursor, goldenNow.Add(5*time.Millisecond))
	if err != nil {
		t.Fatalf("build second cursor shell event: %v", err)
	}
	if shellEvent1.ID == shellEvent2.ID {
		t.Fatalf("expected distinct event IDs for two tool calls without tool_use_id in same generation")
	}

	failRaw := []byte(`{
		"conversation_id": "cur-sess-1",
		"hook_event_name": "postToolUseFailure",
		"tool_name": "Bash",
		"tool_use_id": "tu-cur-2"
	}`)
	failEvent, err := Build(failRaw, hookwire.RuntimeCursor, goldenNow)
	if err != nil {
		t.Fatalf("build cursor postToolUseFailure: %v", err)
	}
	if failEvent.Type != hookwire.TypeToolCompleted || failEvent.Data.Status != "error" {
		t.Fatalf("unexpected cursor failure event: %+v", failEvent)
	}

	// Cursor version strings longer than the wire contract's 40-rune cap must
	// still produce an event the server accepts.
	longVerRaw := []byte(`{
		"conversation_id": "cur-sess-1",
		"cursor_version": "0.50.0-insider+20261201.abcdef0123456789abcdef0123456789",
		"hook_event_name": "sessionStart"
	}`)
	longVerEvent, err := Build(longVerRaw, hookwire.RuntimeCursor, goldenNow)
	if err != nil {
		t.Fatalf("build cursor sessionStart with long version: %v", err)
	}
	encoded, err := json.Marshal(longVerEvent)
	if err != nil {
		t.Fatalf("marshal event: %v", err)
	}
	if _, err := hookwire.Parse(encoded, goldenNow); err != nil {
		t.Fatalf("long cursor_version must still satisfy hookwire.Parse: %v (len=%d)", err, len([]rune(longVerEvent.Data.RuntimeVersion)))
	}
}

func TestCursorConfigAndGateDecisionFailClosed(t *testing.T) {
	var stdout, stderr bytes.Buffer
	code := printConfig(&stdout, &stderr, Config{Runtime: hookwire.RuntimeCursor, Gated: true, GateWait: DefaultGateWait})
	if code != 0 {
		t.Fatalf("expected exit 0, got %d (%s)", code, stderr.String())
	}
	var parsed struct {
		Version int                         `json:"version"`
		Hooks   map[string][]map[string]any `json:"hooks"`
	}
	if err := json.Unmarshal(stdout.Bytes(), &parsed); err != nil {
		t.Fatalf("invalid cursor config JSON: %v", err)
	}
	if parsed.Version != 1 {
		t.Fatalf("expected cursor hooks version 1, got %d", parsed.Version)
	}
	pre, ok := parsed.Hooks["preToolUse"]
	if !ok || len(pre) != 1 || pre[0]["command"] != "janusly hook cursor --gate" || pre[0]["failClosed"] != true {
		t.Fatalf("expected failClosed gated preToolUse hook, got %+v", pre)
	}

	var denyOut bytes.Buffer
	printDecision(&denyOut, hookwire.RuntimeCursor, hookwire.DecisionDeny, "Wait for billing window")
	var decision map[string]string
	if err := json.Unmarshal(denyOut.Bytes(), &decision); err != nil {
		t.Fatalf("invalid cursor decision JSON: %v", err)
	}
	if decision["permission"] != "deny" || !strings.Contains(decision["agent_message"], "Wait for billing window") {
		t.Fatalf("unexpected cursor decision payload: %+v", decision)
	}

	// Unresolved/ask decision on Cursor fails closed with "deny".
	var askOut bytes.Buffer
	printDecision(&askOut, hookwire.RuntimeCursor, hookwire.DecisionAsk, "")
	decision = map[string]string{}
	if err := json.Unmarshal(askOut.Bytes(), &decision); err != nil {
		t.Fatalf("invalid cursor fallback JSON: %v", err)
	}
	if decision["permission"] != "deny" {
		t.Fatalf("expected fail-closed deny on Cursor fallback, got %+v", decision)
	}

	// Unspecified runtime CLI invocation with Cursor payload still emits Cursor deny schema on auth failure.
	var runOut, runErr bytes.Buffer
	cursorInput := `{"conversation_id":"cur-1","hook_event_name":"preToolUse","tool_name":"Shell"}`
	Run(context.Background(), strings.NewReader(cursorInput), &runOut, &runErr, Config{
		URL: "http://127.0.0.1:1", Token: "bad-token", Gated: true,
	})
	decision = map[string]string{}
	if err := json.Unmarshal(runOut.Bytes(), &decision); err != nil {
		t.Fatalf("expected Cursor JSON on gated auth error, got %q (%v)", runOut.String(), err)
	}
	if decision["permission"] != "deny" {
		t.Fatalf("expected fail-closed Cursor deny on auth error, got %+v", decision)
	}
}
