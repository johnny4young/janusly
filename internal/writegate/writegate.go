// Package writegate names the keys every kind of write needs and decides a
// write from them. The runtime gates and the read model share it, so what
// Settings shows is what the engine, the MCP server and the MCP client do.
package writegate

import (
	"errors"
	"maps"
	"os"
	"slices"
	"strings"

	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
)

// Gate is one kind of write: the operator's process switch and the
// organization's consent key. Both must be on.
type Gate struct {
	Setting string
	Consent string
}

var (
	// MCP covers business writes an MCP caller makes in Janusly.
	MCP = Gate{Setting: "JANUSLY_MCP_WRITES_ENABLED", Consent: "mcp.writeConsent"}
	// Agent covers agent steps that call write-capable tools.
	Agent = Gate{Setting: "JANUSLY_AGENT_WRITES_ENABLED", Consent: "ai.agentWriteConsent"}
	// Client covers write-side tools on other MCP servers.
	Client = Gate{Setting: "JANUSLY_MCP_CLIENT_WRITES_ENABLED", Consent: "mcp.clientWriteConsent"}
)

// Result names the first key that is off, in the order server, organization,
// then the actor's own ceiling.
type Result string

const (
	Allowed          Result = "allowed"
	BlockedByServer  Result = "blocked_by_server"
	BlockedByConsent Result = "blocked_by_consent"
	BlockedByCeiling Result = "blocked_by_ceiling"
)

// RefusedResults names a refusal; Results adds the allowed write.
var (
	RefusedResults = []string{string(BlockedByServer), string(BlockedByConsent), string(BlockedByCeiling)}
	Results        = append([]string{string(Allowed)}, RefusedResults...)
)

// ServerOn reports the operator's process switch.
func (g Gate) ServerOn() bool { return os.Getenv(g.Setting) == "true" }

// Check decides the server and organization keys. consented is read only when
// the server allows the write.
func (g Gate) Check(consented func(key string) bool) Result {
	if !g.ServerOn() {
		return BlockedByServer
	}
	if !consented(g.Consent) {
		return BlockedByConsent
	}
	return Allowed
}

// WithCeiling adds the actor's own key to a gate result.
func (r Result) WithCeiling(inCeiling bool) Result {
	if r == Allowed && !inCeiling {
		return BlockedByCeiling
	}
	return r
}

// The actor's own key a write can lack: an agent client's capabilities, or an
// agent step's opt-in or a person's approval on every path into it. An MCP
// permission is named by itself.
const (
	CeilingCapabilities = "capabilities"
	CeilingStepOptIn    = "allowWriteTools"
	CeilingApproval     = "approvalOnEveryPath"
)

// RefusedBy names the key behind a closed result for the refused write's
// audit row, or nil when the write is allowed. ceiling is the actor's own key.
func (g Gate) RefusedBy(r Result, ceiling string) map[string]any {
	key := ""
	switch r {
	case BlockedByServer:
		key = g.Setting
	case BlockedByConsent:
		key = g.Consent
	case BlockedByCeiling:
		key = ceiling
	default:
		return nil
	}
	return map[string]any{"result": string(r), "key": key}
}

// AgentStepCeiling names the agent step key that keeps it from writing, or ""
// when it may write once both gate keys are on.
func AgentStepCeiling(wf *domain.Workflow, node domain.Node) string {
	switch {
	case !AgentStepOptedIn(node):
		return CeilingStepOptIn
	case !AgentStepWrites(wf, node):
		return CeilingApproval
	}
	return ""
}

// AgentStepOptedIn reports an agent step whose author opted into write tools.
// It reads the authored config: a rendered template must never mint the opt-in.
func AgentStepOptedIn(node domain.Node) bool {
	optedIn, _ := node.Config["allowWriteTools"].(bool)
	return optedIn && (node.Type == "agent" || node.Type == "multi_agent")
}

// AgentStepWrites reports whether an agent step may call write-capable tools
// once both gate keys are on: it opted in and a person's approval dominates
// every path into it.
func AgentStepWrites(wf *domain.Workflow, node domain.Node) bool {
	return AgentStepOptedIn(node) && domain.HasApprovalAncestorIn(wf, node.ID)
}

// mcpWriteTools maps every MCP tool that is a business write to the
// permission it needs. A tool listed here needs both MCP gate keys.
var mcpWriteTools = map[string]string{
	"workflows.save":          "workflows.write",
	"workflows.publish":       "workflows.write",
	"workflows.rollback":      "workflows.write",
	"workflows.deactivate":    "workflows.write",
	"workflows.reactivate":    "workflows.write",
	"workflows.pause":         "workflows.write",
	"workflows.resume":        "workflows.write",
	"runs.start":              "runs.start",
	"runs.cancel":             "runs.cancel",
	"dlq.redrive":             "dlq.replay",
	"recovery.cases.diagnose": "recovery.write",
	"recovery.cases.validate": "recovery.write",
	"recovery.cases.apply":    "recovery.write",
}

// MCPWritePermission is the permission an MCP business write needs, or ""
// when the tool is not one.
func MCPWritePermission(tool string) string { return mcpWriteTools[tool] }

// MCPWriteTools lists the business writes a ceiling reaches, sorted. tools
// limits the set when the ceiling is a tool list (agent clients); nil means
// any tool its permissions admit (the stdio operator).
func MCPWriteTools(permissions map[string]bool, tools map[string]bool) []string {
	out := []string{}
	for _, tool := range slices.Sorted(maps.Keys(mcpWriteTools)) {
		if permissions[mcpWriteTools[tool]] && (tools == nil || tools[tool]) {
			out = append(out, tool)
		}
	}
	return out
}

// MCPCeilingSetting holds the stdio server's permission ceiling.
const MCPCeilingSetting = "JANUSLY_MCP_PERMISSIONS"

// StdioOrg is the one organization the stdio server acts in.
func StdioOrg() string {
	if org := os.Getenv("JANUSLY_ORG"); org != "" {
		return org
	}
	return "default"
}

var defaultMCPReadPermissions = []string{
	"workflows.read", "runs.read", "dlq.read", "recovery.read",
}

// ParsePermissionCeiling validates the stdio service-account ceiling. An
// omitted value is read-only; write and AI authority must be named even when
// both write keys are on. An unknown entry rejects the whole ceiling without
// echoing it.
func ParsePermissionCeiling(raw string) (map[string]bool, error) {
	values := defaultMCPReadPermissions
	if strings.TrimSpace(raw) != "" {
		values = strings.FieldsFunc(raw, func(r rune) bool { return r == ',' || r == ' ' || r == '\n' || r == '\t' })
	}
	permissions := map[string]bool{}
	for _, value := range values {
		value = strings.TrimSpace(value)
		if value == "" {
			continue
		}
		if !auth.IsPermission(value) {
			return nil, errors.New("invalid configuration: " + MCPCeilingSetting + " contains an unknown permission")
		}
		permissions[value] = true
	}
	return permissions, nil
}
