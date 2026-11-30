package executors

import "github.com/johnny4young/janusly/internal/domain"

// WriteAttemptsPerExecution is the one write a write step may attempt per
// execution: explicit steps never retry a dispatched write and an agent or
// crew shares one lease. A retry or redrive asks again.
const WriteAttemptsPerExecution = 1

// HoldsWriteLease reports a step that can write once per execution. A
// for_each loop calls its tool per item, so it holds no single lease.
func HoldsWriteLease(node domain.Node) bool {
	if node.Type == "loop" {
		return false
	}
	registry := SharedToolRegistry()
	return domain.IsSensitiveActionNodeWithOptions(node, domain.ReadinessOptions{
		IsWriteSideTool: func(name string, input map[string]any) bool { return ToolCallWriteSide(registry, name, input) },
	})
}

// ApprovalToolName is the call the org's approval policy names for a step,
// from its written config: an http step is http.request, and a tool, agent or
// crew step names its tool; an agent that picks its tools at run time has none.
func ApprovalToolName(node domain.Node) string {
	if node.Type == "http" {
		return "http.request"
	}
	tool, _ := node.Config["tool"].(string)
	return tool
}

// IsAgentStep reports a step whose own events are an agent's, not the engine's.
func IsAgentStep(nodeType string) bool { return nodeType == "agent" || nodeType == "multi_agent" }
