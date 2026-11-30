//go:build integration

package httpapi

import (
	"encoding/json"
	"fmt"
	"net/http"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/writegate"
)

// The write keys read model names every key per kind of write and the result
// the runtime gates reach, from the same writegate checks.
func TestWriteKeysReadModel(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	s := fmt.Sprint(time.Now().UnixNano())
	exec := func(sql string, args ...any) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), sql, args...); err != nil {
			t.Fatalf("%v\n%s", err, sql)
		}
	}
	setConfig := func(key string, value any) {
		t.Helper()
		if res := h.call("POST", "/org/config", map[string]any{"key": key, "value": value}, ""); res.status != http.StatusOK {
			t.Fatalf("set %s: %d %+v", key, res.status, res.body)
		}
	}
	read := func() (map[string]any, string) {
		t.Helper()
		res := h.call("GET", "/v1/write-keys", nil, "")
		if res.status != http.StatusOK {
			t.Fatalf("write keys: %d %+v", res.status, res.body)
		}
		raw, _ := json.Marshal(res.body["data"])
		return res.body["data"].(map[string]any), string(raw)
	}
	kind := func(data map[string]any, name string) map[string]any { return data[name].(map[string]any) }

	t.Setenv(writegate.MCP.Setting, "true")
	t.Setenv(writegate.Agent.Setting, "")
	t.Setenv(writegate.Client.Setting, "true")
	t.Setenv(writegate.MCPCeilingSetting, "workflows.read,runs.start")
	t.Setenv("JANUSLY_ORG", h.org)
	t.Setenv("JANUSLY_AGENT_TOKEN", "")
	setConfig(writegate.MCP.Consent, true)
	setConfig(writegate.Client.Consent, true)
	for _, tool := range []string{"http.request", "email.send"} {
		if res := h.call("POST", "/org/tool-approval-policy", map[string]any{"tool": tool, "required": true}, ""); res.status != http.StatusOK {
			t.Fatalf("policy %s: %d %+v", tool, res.status, res.body)
		}
	}

	viewer := "viewer-" + s
	exec(`INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, 'owner', 'admin'), ($3, $2, $4, 'viewer')`,
		"m-owner-"+s, h.org, "m-"+viewer, viewer)
	insertClient := func(id, name, capabilities, creator string, revoked bool) {
		exec(`INSERT INTO agent_clients (id, org_id, name, capabilities, token_digest, token_last4, created_by, expires_at, revoked_at, revoked_by)
			VALUES ($1, $2, $3, $4::text[], decode(md5($1) || md5($2), 'hex'), 'abcd', $6, now() + interval '1 day',
			CASE WHEN $5 THEN now() END, CASE WHEN $5 THEN 'owner' END)`, id, h.org, name, capabilities, revoked, creator)
	}
	insertClient("agc-ops-"+s, "ops-claude", "{read,operate}", "owner", false)
	insertClient("agc-read-"+s, "support-bot", "{read}", "owner", false)
	insertClient("agc-gone-"+s, "retired", "{read,operate}", "owner", true)
	insertClient("agc-demoted-"+s, "demoted-ops", "{read,operate}", viewer, false)
	insertClient("agc-orphan-"+s, "orphan-ops", "{read,operate}", "left-"+s, false)

	workflow := func(id, name string, versions ...string) {
		exec(`INSERT INTO workflows (id, org_id, name, created_by) VALUES ($1, $2, $3, 'owner')`, id, h.org, name)
		for i, dag := range versions {
			exec(`INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json, created_by) VALUES ($1, $2, $3, $4, $5, 'owner')`,
				fmt.Sprintf("%s-v%d", id, i+1), h.org, id, i+1, dag)
		}
	}
	workflow("wf-refunds-"+s, "Customer refunds", `{"nodes":[
		{"id":"start","type":"http","config":{"method":"GET","url":"https://x.invalid"}},
		{"id":"ok","type":"approval","config":{}},
		{"id":"settle","type":"agent","label":"Settle","config":{"allowWriteTools":true}},
		{"id":"guess","type":"agent","config":{"allowWriteTools":true}},
		{"id":"look","type":"agent","config":{"allowWriteTools":false}}
	],"edges":[{"from":"start","to":"ok"},{"from":"ok","to":"settle"},{"from":"start","to":"guess"}]}`)
	workflow("wf-retracted-"+s, "Retracted",
		`{"nodes":[{"id":"a","type":"agent","config":{"allowWriteTools":true}}],"edges":[]}`,
		`{"nodes":[{"id":"a","type":"agent","config":{}}],"edges":[]}`)

	exec(`INSERT INTO mcp_connections (id, org_id, alias, transport, url, env_refs, enabled, status) VALUES
		($1 || '-c1', $2, 'stripe-prod', 'http', 'https://mcp.invalid', '{"API_KEY":{"name":"STRIPE_TOKEN_REF"}}', true, 'active'),
		($1 || '-c2', $2, 'paused', 'http', 'https://mcp.invalid', NULL, false, 'active')`, s, h.org)
	exec(`INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled) VALUES
		($1 || '-t1', $1 || '-c1', 'refund', true, true),
		($1 || '-t2', $1 || '-c1', 'lookup', false, true),
		($1 || '-t3', $1 || '-c1', 'void', true, false),
		($1 || '-t4', $1 || '-c2', 'charge', true, true)`, s)

	data, raw := read()
	mcp := kind(data, "mcp")
	if mcp["result"] != "allowed" || !reflect.DeepEqual(mcp["server"], map[string]any{"on": true}) ||
		!reflect.DeepEqual(mcp["consent"], map[string]any{"key": "mcp.writeConsent", "on": true}) {
		t.Fatalf("mcp keys: %+v", mcp)
	}
	agents := map[string]map[string]any{}
	for _, raw := range mcp["agents"].([]any) {
		agent := raw.(map[string]any)
		agents[agent["name"].(string)] = agent
	}
	if len(agents) != 4 || agents["retired"] != nil {
		t.Fatalf("only live clients are listed: %+v", mcp["agents"])
	}
	if ops := agents["ops-claude"]; ops["result"] != "allowed" || !reflect.DeepEqual(ops["writeTools"], []any{
		"dlq.redrive", "recovery.cases.apply", "recovery.cases.diagnose", "recovery.cases.validate",
		"runs.cancel", "runs.start", "workflows.deactivate", "workflows.pause", "workflows.reactivate",
		"workflows.resume", "workflows.rollback",
	}) {
		t.Fatalf("ops-claude ceiling: %+v", ops)
	}
	for _, name := range []string{"support-bot", "demoted-ops", "orphan-ops"} {
		if reader := agents[name]; reader["result"] != "blocked_by_ceiling" || len(reader["writeTools"].([]any)) != 0 {
			t.Fatalf("%s writes nothing past its creator's grant: %+v", name, reader)
		}
	}
	if !reflect.DeepEqual(mcp["operator"], map[string]any{"writeTools": []any{"runs.start"}, "result": "allowed"}) {
		t.Fatalf("operator ceiling: %+v", mcp["operator"])
	}

	agent := kind(data, "agent")
	if agent["result"] != "blocked_by_server" ||
		!reflect.DeepEqual(agent["server"], map[string]any{"on": false, "setting": writegate.Agent.Setting}) ||
		!reflect.DeepEqual(agent["consent"], map[string]any{"key": "ai.agentWriteConsent", "on": false}) {
		t.Fatalf("agent keys: %+v", agent)
	}
	wantSteps := []any{
		map[string]any{"workflowId": "wf-refunds-" + s, "workflowName": "Customer refunds", "nodeId": "settle", "label": "Settle",
			"approvalOnEveryPath": true, "result": "blocked_by_server"},
		map[string]any{"workflowId": "wf-refunds-" + s, "workflowName": "Customer refunds", "nodeId": "guess", "label": "",
			"approvalOnEveryPath": false, "result": "blocked_by_server"},
	}
	if !reflect.DeepEqual(agent["steps"], wantSteps) {
		t.Fatalf("agent steps come from each workflow's latest version: %+v", agent["steps"])
	}

	client := kind(data, "client")
	if client["result"] != "allowed" || !reflect.DeepEqual(client["tools"], []any{
		map[string]any{"connection": "stripe-prod", "tool": "refund"},
	}) {
		t.Fatalf("outbound write tools: %+v", client)
	}
	if !reflect.DeepEqual(data["approvalRequired"], []any{"email.send", "http.request"}) {
		t.Fatalf("approval list: %+v", data["approvalRequired"])
	}
	for _, hidden := range []string{"STRIPE_TOKEN_REF", writegate.MCP.Setting, writegate.Client.Setting, writegate.MCPCeilingSetting, "abcd"} {
		if strings.Contains(raw, hidden) {
			t.Fatalf("%s must not appear: %s", hidden, raw)
		}
	}

	// The agent kind opens step by step; the client kind closes at the server.
	t.Setenv(writegate.Agent.Setting, "true")
	t.Setenv(writegate.Client.Setting, "false")
	t.Setenv(writegate.MCPCeilingSetting, "")
	data, _ = read()
	if got := kind(data, "agent"); got["result"] != "blocked_by_consent" {
		t.Fatalf("server on, consent off: %+v", got)
	}
	setConfig(writegate.Agent.Consent, true)
	data, _ = read()
	agent = kind(data, "agent")
	steps := agent["steps"].([]any)
	if agent["result"] != "allowed" || steps[0].(map[string]any)["result"] != "allowed" ||
		steps[1].(map[string]any)["result"] != "blocked_by_ceiling" {
		t.Fatalf("only the step behind an approval writes: %+v", agent)
	}
	client = kind(data, "client")
	if client["result"] != "blocked_by_server" ||
		!reflect.DeepEqual(client["server"], map[string]any{"on": false, "setting": writegate.Client.Setting}) ||
		!reflect.DeepEqual(client["consent"], map[string]any{"key": "mcp.clientWriteConsent", "on": true}) {
		t.Fatalf("client keys: %+v", client)
	}
	if !reflect.DeepEqual(kind(data, "mcp")["operator"], map[string]any{
		"writeTools": []any{}, "result": "blocked_by_ceiling", "setting": writegate.MCPCeilingSetting,
	}) {
		t.Fatalf("the default stdio ceiling is read-only: %+v", kind(data, "mcp")["operator"])
	}
	// The stdio operator acts in one organization, and as an agent once it holds a token.
	t.Setenv("JANUSLY_AGENT_TOKEN", "configured")
	if data, _ = read(); kind(data, "mcp")["operator"] != nil {
		t.Fatalf("an agent token replaces the operator ceiling: %+v", kind(data, "mcp")["operator"])
	}
	t.Setenv("JANUSLY_AGENT_TOKEN", "")
	t.Setenv("JANUSLY_ORG", "another-org")
	if data, _ = read(); kind(data, "mcp")["operator"] != nil {
		t.Fatalf("another organization never sees the stdio operator: %+v", kind(data, "mcp")["operator"])
	}

	// Only an admin with org.config.write reads it.
	if res := h.callWithHeaders("GET", "/v1/write-keys", nil, "", map[string]string{"x-user-id": viewer}); res.status != http.StatusForbidden {
		t.Fatalf("viewer: %d %+v", res.status, res.body)
	}
}
