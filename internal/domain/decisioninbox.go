package domain

import "strings"

// Who asked for a decision.
const (
	ActorPerson = "person"
	ActorAgent  = "agent"
	ActorSystem = "system"
)

// StdioOperatorActorID is the stdio MCP server's own principal.
const StdioOperatorActorID = "mcp"

// ActorKinds is the vocabulary of decision requesters.
var ActorKinds = []string{ActorPerson, ActorAgent, ActorSystem}

// ActorKindOf classifies a stored actor id: `agent:<clientId>`, an automation
// id (`system:…`, `service-token:…`, empty) or a member's user id.
func ActorKindOf(id string) string {
	switch {
	case strings.HasPrefix(id, "agent:"):
		return ActorAgent
	case id == "", id == StdioOperatorActorID, strings.HasPrefix(id, "system:"), strings.HasPrefix(id, "service-token:"):
		return ActorSystem
	}
	return ActorPerson
}

// ToolApprovalOnTimeout is what a tool approval nobody decides in time does.
const ToolApprovalOnTimeout = "auto_reject"

// What happens when nobody decides in time: an approval step's own policy,
// auto_reject for tool approvals, and expire when the request only lapses.
var DecisionTimeouts = []string{"fail", "auto_reject", "escalate", "expire"}

// Why a member may not decide a tool approval.
const (
	ExcludedStartedRun   = "started_run"
	ExcludedSavedVersion = "saved_version"
	ExcludedOwnsAgent    = "owns_agent"
	ExcludedActedInRun   = "acted_in_run"
)

var DecisionExclusionReasons = []string{ExcludedStartedRun, ExcludedSavedVersion, ExcludedOwnsAgent, ExcludedActedInRun}

// What a denied tool call leads to: the step fails without a retry, and the
// run takes the step's on-error edge when it has one.
const (
	DeniedErrorPath = "error_path"
	DeniedRunFails  = "run_fails"
)

var DecisionDeniedOutcomes = []string{DeniedErrorPath, DeniedRunFails}
