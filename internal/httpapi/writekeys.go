package httpapi

import (
	"maps"
	"net/http"
	"os"
	"slices"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/writegate"
)

func (s *V1Server) mountWriteKeyRoutes(mux *http.ServeMux) {
	s.route(mux, "GET /v1/write-keys", routeGate{auth.RoleAdmin, "org.config.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.writeKeysCore(r, rc))
	})
}

// writeKeysCore reports every key a write needs and the result each kind of
// write gets, through the same writegate checks the runtime uses. Settings
// are named only when they are off, and never with a value.
func (s *V1Server) writeKeysCore(r *http.Request, rc v1Request) opResult {
	ctx := r.Context()
	q := store.New(s.pool)
	failed := opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	consents := orgconfig.LoadValues(ctx, s.pool, rc.orgID, writegate.MCP.Consent, writegate.Agent.Consent, writegate.Client.Consent)
	consent := func(key string) bool { on, _ := consents[key].(bool); return on }

	clients, err := q.ListLiveAgentClientCeilings(ctx, rc.orgID)
	if err != nil {
		return failed
	}
	mcpGate := writegate.MCP.Check(consent)
	agents := make([]map[string]any, 0, len(clients))
	anyMCPWriter := false
	creators := map[string]map[string]bool{}
	for _, client := range clients {
		held, seen := creators[client.CreatedBy]
		if !seen {
			if held, err = agentclient.CreatorPermissions(ctx, q, rc.orgID, client.CreatedBy); err != nil {
				return failed
			}
			creators[client.CreatedBy] = held
		}
		// The runtime refuses an unreadable ceiling and intersects the rest
		// with the creator's live grant.
		tools := []string{}
		if capabilities, err := agentclient.ParseCapabilities(client.Capabilities); err == nil && held != nil {
			permissions := map[string]bool{}
			for permission := range agentclient.CeilingPermissions(capabilities) {
				permissions[permission] = held[permission]
			}
			tools = writegate.MCPWriteTools(permissions, agentclient.CeilingTools(capabilities))
		}
		anyMCPWriter = anyMCPWriter || len(tools) > 0
		agents = append(agents, map[string]any{
			"id": client.ID, "name": client.Name, "writeTools": tools,
			"result": mcpGate.WithCeiling(len(tools) > 0),
		})
	}
	// The stdio operator acts in one organization, and only when it holds no
	// agent token; it is shown nowhere else.
	var operator map[string]any
	operatorTools := []string{}
	if rc.orgID == writegate.StdioOrg() && os.Getenv("JANUSLY_AGENT_TOKEN") == "" {
		if permissions, err := writegate.ParsePermissionCeiling(os.Getenv(writegate.MCPCeilingSetting)); err == nil {
			operatorTools = writegate.MCPWriteTools(permissions, nil)
		}
		operator = map[string]any{"writeTools": operatorTools, "result": mcpGate.WithCeiling(len(operatorTools) > 0)}
		if len(operatorTools) == 0 {
			operator["setting"] = writegate.MCPCeilingSetting
		}
	}
	mcpKind := writeKind(writegate.MCP, mcpGate, consent, len(operatorTools) > 0 || anyMCPWriter)
	mcpKind["agents"], mcpKind["operator"] = agents, operator

	workflows, err := q.ListLatestAgentWriteWorkflows(ctx, rc.orgID)
	if err != nil {
		return failed
	}
	agentGate := writegate.Agent.Check(consent)
	steps := []map[string]any{}
	anyStepWrites := false
	for _, row := range workflows {
		wf, _ := domain.Parse(row.DagJson)
		if wf == nil {
			continue
		}
		for _, node := range wf.Nodes {
			if !writegate.AgentStepOptedIn(node) {
				continue
			}
			writes := writegate.AgentStepWrites(wf, node)
			anyStepWrites = anyStepWrites || writes
			steps = append(steps, map[string]any{
				"workflowId": row.WorkflowID, "workflowName": row.Name, "nodeId": node.ID, "label": node.Label,
				"approvalOnEveryPath": writes, "result": agentGate.WithCeiling(writes),
			})
		}
	}
	agentKind := writeKind(writegate.Agent, agentGate, consent, anyStepWrites)
	agentKind["steps"] = steps

	tools, err := q.ListCallableWriteSideMcpTools(ctx, rc.orgID)
	if err != nil {
		return failed
	}
	outbound := make([]map[string]any, 0, len(tools))
	for _, tool := range tools {
		outbound = append(outbound, map[string]any{"connection": tool.Alias, "tool": tool.Name})
	}
	clientKind := writeKind(writegate.Client, writegate.Client.Check(consent), consent, len(outbound) > 0)
	clientKind["tools"] = outbound

	policy, err := s.engine.ToolApprovalPolicy(ctx, rc.orgID)
	if err != nil {
		return failed
	}
	approvalSecondPerson, err := orgconfig.LoadApprovalsRequireSecondPerson(ctx, s.pool, rc.orgID)
	if err != nil {
		return failed
	}
	approvalRequired := append([]string{}, slices.Sorted(maps.Keys(policy))...)
	return opOK(map[string]any{
		"mcp": mcpKind, "agent": agentKind, "client": clientKind,
		"approvalRequired": approvalRequired, "approvalsRequireSecondPerson": approvalSecondPerson,
	})
}

// writeKind shows both gate keys even when the first is off, so a person sees
// every key they would still have to turn on.
func writeKind(gate writegate.Gate, checked writegate.Result, consent func(string) bool, inCeiling bool) map[string]any {
	server := map[string]any{"on": checked != writegate.BlockedByServer}
	if checked == writegate.BlockedByServer {
		server["setting"] = gate.Setting
	}
	return map[string]any{
		"server":  server,
		"consent": map[string]any{"key": gate.Consent, "on": consent(gate.Consent)},
		"result":  checked.WithCeiling(inCeiling),
	}
}
