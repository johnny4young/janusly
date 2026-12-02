package contract

import (
	"maps"

	"github.com/johnny4young/janusly/internal/writegate"
)

var writeKeyResult = strEnum(writegate.Results)

// writeKindSchema is one row of keys: the operator's switch (named only when off),
// the organization's consent and the result the runtime would reach.
func writeKindSchema(gate writegate.Gate, props map[string]any, required ...string) Schema {
	common := map[string]any{
		"server": closedObj(map[string]any{
			"on": boolT(), "setting": strEnum([]string{gate.Setting}),
		}, "on"),
		"consent": closedObj(map[string]any{
			"key": strEnum([]string{gate.Consent}), "on": boolT(),
		}, "key", "on"),
		"result": writeKeyResult,
	}
	maps.Copy(common, props)
	return closedObj(common, append(required, "server", "consent", "result")...)
}

var writeKeys = closedObj(map[string]any{
	"mcp": writeKindSchema(writegate.MCP, map[string]any{
		"agents": arr(closedObj(map[string]any{
			"id": str(), "name": str(), "writeTools": arr(str()), "result": writeKeyResult,
		}, "id", "name", "writeTools", "result")),
		"operator": nullable(closedObj(map[string]any{
			"writeTools": arr(str()), "result": writeKeyResult,
			"setting": strEnum([]string{writegate.MCPCeilingSetting}),
		}, "writeTools", "result")),
	}, "agents", "operator"),
	"agent": writeKindSchema(writegate.Agent, map[string]any{
		"steps": arr(closedObj(map[string]any{
			"workflowId": str(), "workflowName": str(), "nodeId": str(), "label": str(),
			"approvalOnEveryPath": boolT(), "result": writeKeyResult,
		}, "workflowId", "workflowName", "nodeId", "label", "approvalOnEveryPath", "result")),
	}, "steps"),
	"client": writeKindSchema(writegate.Client, map[string]any{
		"tools": arr(closedObj(map[string]any{"connection": str(), "tool": str()}, "connection", "tool")),
	}, "tools"),
	"approvalRequired":             arr(str()),
	"approvalsRequireSecondPerson": boolT(),
}, "mcp", "agent", "client", "approvalRequired", "approvalsRequireSecondPerson")
