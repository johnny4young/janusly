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
var ActorKinds = []string{ActorPerson, ActorAgent, ActorSystem, ActorAI}

// JanuslyAIName is how JanuslyAIActorID is named to readers.
const JanuslyAIName = "Janusly AI"

// ActorKindOf classifies a stored actor id: `agent:<clientId>`, `ai:<name>`,
// an automation id (`system:…`, `service-token:…`, empty) or a member's user id.
func ActorKindOf(id string) string {
	switch {
	case strings.HasPrefix(id, "agent:"):
		return ActorAgent
	case strings.HasPrefix(id, "ai:"):
		return ActorAI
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

// A handoff is a question Janusly AI asks a person to finish a draft.
const (
	HandoffAuthoringQuestion = "authoring_question"
	HandoffOpen              = "open"
	HandoffAnswered          = "answered"
	// An answer either completes the draft or leads to the next question.
	HandoffOutcomeProposal = "proposal"
	HandoffOutcomeHandoff  = "handoff"
)

var (
	HandoffKinds    = []string{HandoffAuthoringQuestion}
	HandoffStatuses = []string{HandoffOpen, HandoffAnswered}
)
