package contract

import (
	"maps"

	"github.com/johnny4young/janusly/internal/domain"
)

var runStatusSchema = map[string]any{"type": "string", "enum": []any{"created", "running", "waiting", "succeeded", "failed", "cancelled", "timed_out"}}
var runOutcomeSchema = map[string]any{"enum": []any{nil, "semantic_violation", "semantic_quarantined", "semantic_recovering", "semantic_recovered", "semantic_accepted_loss"}}
var validationEvidenceSchema = map[string]any{"enum": []any{nil, "static", "writes_skipped", "provider_simulated", "live_canary"}}

// Run snapshots keep extension JSON values opaque, but not the surrounding
// identity, lifecycle, nullability or pagination contract. No new node limit is
// imposed: only the existing eventsLimit ceiling bounds an event page.
var runRecord = closedObj(map[string]any{
	"id": str(), "orgId": str(), "workflowVersionId": str(),
	"workflowRolloutId": nullableString(), "workflowRolloutVariant": nullableString(),
	"status":                 runStatusSchema,
	"outcomeStatus":          runOutcomeSchema,
	"semanticViolationCount": map[string]any{"type": "integer", "minimum": 0},
	"inputJson":              runJSON, "outputJson": runJSON,
	"parentRunId": nullableString(), "parentNodeId": nullableString(), "parentLinkKind": nullableString(),
	"parentNotificationAfter": nullableString(), "recoveryPlaybookAppliedRecordedAt": nullableString(),
	"recoveryPlaybookValidationRecordedAt": nullableString(),
	"replayMode":                           nullableString(), "traceId": nullableString(),
	"validationEvidenceLevel": validationEvidenceSchema,
	"createdBy":               nullableString(), "createdAt": nullableString(),
}, "id", "orgId", "workflowVersionId", "workflowRolloutId", "workflowRolloutVariant", "status",
	"outcomeStatus", "semanticViolationCount", "inputJson", "outputJson", "parentRunId", "parentNodeId",
	"parentLinkKind", "parentNotificationAfter", "recoveryPlaybookAppliedRecordedAt", "recoveryPlaybookValidationRecordedAt",
	"replayMode", "traceId", "validationEvidenceLevel", "createdBy", "createdAt")

func runNodeStatus() map[string]any {
	return map[string]any{"type": "string", "enum": []any{"pending", "queued", "running", "waiting", "succeeded", "failed", "skipped", "cancelled"}}
}

var runNode = closedObj(map[string]any{
	"id": str(), "runId": str(), "nodeId": str(),
	"status":    runNodeStatus(),
	"stateJson": runJSON, "errorJson": runJSON,
	"attempts":  nullableCountT(),
	"startedAt": nullableString(), "finishedAt": nullableString(),
}, "id", "runId", "nodeId", "status", "stateJson", "errorJson", "attempts", "startedAt", "finishedAt")

// runEventActor is who wrote a run event: a member's user id, agent:<client>,
// agent-step:<node>, ai:janusly, service-token, or an automation id such as
// system:engine.
var runEventActor = closedObj(map[string]any{
	"kind": strEnum(domain.RunEventActorKinds), "id": str(),
}, "kind", "id")

var runEvent = closedObj(map[string]any{
	"id": str(), "runId": str(), "nodeId": nullableString(), "type": str(),
	"payload": runJSON, "createdAt": nullableString(), "holdUntil": nullableString(),
	"actor": runEventActor,
}, "id", "runId", "nodeId", "type", "payload", "createdAt", "holdUntil", "actor")

var runView = closedObj(map[string]any{
	"run": runRecord, "nodes": arr(runNode),
	"events":       map[string]any{"type": "array", "items": runEvent, "maxItems": 500},
	"eventsCursor": nullableString(), "eventsHasMore": boolT(),
}, "run", "nodes", "events", "eventsCursor", "eventsHasMore")

func nullableString() map[string]any { return map[string]any{"type": []any{"string", "null"}} }

var runMapNode = closedObj(map[string]any{
	"nodeId": str(), "type": str(), "status": runNodeStatus(), "attempts": countT(),
	"startedAt": nullableString(), "finishedAt": nullableString(),
	"elapsedMs": nullableCountT(),
	"costUsd":   num(), "tokens": countT(), "stuck": boolT(), "needsYou": boolT(),
	"waitingKind": nullableString(), "childRunId": nullableString(),
	"writeLease": nullable(runMapWriteLease),
}, "nodeId", "type", "status", "attempts", "startedAt", "finishedAt", "elapsedMs", "costUsd", "tokens",
	"stuck", "needsYou", "waitingKind", "childRunId", "writeLease")

// runMapWriteLease is the one write a write step may attempt per execution;
// asksPerson says a person decides the write first, and deciders counts who
// can decide its live tool approval.
var runMapWriteLease = closedObj(map[string]any{
	"attemptsAllowed": countT(), "attemptsUsed": countT(), "attemptsLeft": countT(),
	"waitingForPerson": boolT(), "asksPerson": boolT(), "deciders": nullableCountT(),
}, "attemptsAllowed", "attemptsUsed", "attemptsLeft", "waitingForPerson", "asksPerson", "deciders")

var runActivity = closedObj(map[string]any{
	"entries": map[string]any{"type": "array", "maxItems": 100, "items": closedObj(map[string]any{
		"id": str(), "at": nullableString(), "kind": strEnum(domain.RunActivityKinds),
		"actor": runActivityActor, "tool": nullableString(),
		"write": nullableBool(), "allowed": nullableBool(),
		"askedBy": nullable(decisionActor), "mode": nullableStrEnum([]string{"ai", "fallback"}),
	}, "id", "at", "kind", "actor", "tool", "write", "allowed", "askedBy", "mode")},
	"truncated": boolT(),
}, "entries", "truncated")

var runActivityActor = closedObj(map[string]any{
	"kind": strEnum(domain.RunEventActorKinds), "id": nullableString(), "name": nullableString(),
}, "kind", "id", "name")

var runMapLane = closedObj(map[string]any{
	"nodeId": str(), "kind": str(),
	"steps": arr(closedObj(map[string]any{
		"type": str(), "at": nullableString(), "tool": str(), "status": str(), "agent": str(), "name": str(),
		"iteration": countT(), "index": countT(),
	}, "type", "at")),
	"truncated": boolT(),
}, "nodeId", "kind", "steps", "truncated")

var runMap = closedObj(map[string]any{
	"run": closedObj(map[string]any{
		"id": str(), "status": runStatusSchema, "workflowVersionId": str(), "parentRunId": nullableString(),
		"startedBy": runActivityActor, "triggerKind": nullableString(),
		"version": nullable(closedObj(map[string]any{
			"number": countT(), "savedBy": nullable(decisionActor),
		}, "number", "savedBy")),
	}, "id", "status", "workflowVersionId", "parentRunId", "startedBy", "triggerKind", "version"),
	"nodes":  arr(runMapNode),
	"lanes":  arr(runMapLane),
	"totals": closedObj(map[string]any{"costUsd": num(), "tokens": countT()}, "costUsd", "tokens"),
	"sessions": arr(closedObj(map[string]any{
		"id": str(), "agentClientName": str(), "runtime": str(),
	}, "id", "agentClientName", "runtime")),
	"requireSecondPerson": boolT(),
}, "run", "nodes", "lanes", "totals", "sessions", "requireSecondPerson")

var agentSession = closedObj(map[string]any{
	"id": str(), "agentClientId": str(), "agentClientName": str(), "runtime": str(),
	"project": nullableString(), "model": nullableString(),
	"status":    strEnum([]string{"running", "idle", "ended"}),
	"truncated": boolT(), "eventCount": countT(),
	"startedAt": str(), "lastEventAt": str(), "endedAt": nullableString(),
}, "id", "agentClientId", "agentClientName", "runtime", "project", "model", "status", "truncated",
	"eventCount", "startedAt", "lastEventAt", "endedAt")

var agentSessionList = closedObj(map[string]any{
	"sessions": arr(agentSession), "nextCursor": nullableString(),
}, "sessions", "nextCursor")

var agentSessionLane = closedObj(map[string]any{
	"nodeId": str(), "kind": strEnum([]string{"external_agent", "external_subagent"}),
	"parentId": nullableString(), "agentType": nullableString(), "live": boolT(),
	"steps": arr(closedObj(map[string]any{
		"type": str(), "at": str(), "tool": str(), "status": str(), "agent": str(), "index": countT(),
	}, "type", "at", "index")),
	"truncated": boolT(),
}, "nodeId", "kind", "parentId", "agentType", "live", "steps", "truncated")

// What a draft made from the session would keep: only MCP tool calls convert.
var agentSessionConversion = closedObj(map[string]any{
	"totalSteps": countT(), "convertibleSteps": countT(), "agents": countT(),
	"mcpServers": arr(str()), "convertible": boolT(),
}, "totalSteps", "convertibleSteps", "agents", "mcpServers", "convertible")

// input is the captured tool input, present only when the client captures
// content for gated tools.
var agentSessionGate = closedObj(map[string]any{
	"id": str(), "tool": str(), "mcpServer": nullableString(), "agentId": nullableString(),
	"contentCaptured": boolT(), "input": map[string]any{}, "createdAt": str(), "expiresAt": str(), "needsYou": boolT(),
}, "id", "tool", "mcpServer", "agentId", "contentCaptured", "input", "createdAt", "expiresAt", "needsYou")

var agentSessionMap = closedObj(map[string]any{
	"session": agentSession,
	"lanes":   arr(agentSessionLane),
	"totals": closedObj(map[string]any{
		"events": countT(), "toolCalls": countT(), "mcpCalls": countT(), "errors": countT(),
	}, "events", "toolCalls", "mcpCalls", "errors"),
	"liveSubagents": countT(),
	"refs": closedObj(map[string]any{
		"workflowIds": arr(str()), "draftIds": arr(str()), "runIds": arr(str()),
	}, "workflowIds", "draftIds", "runIds"),
	"gates":      arr(agentSessionGate),
	"conversion": agentSessionConversion,
	"canConvert": boolT(),
}, "session", "lanes", "totals", "liveSubagents", "refs", "gates", "conversion", "canConvert")

var agentSessionDraft = closedObj(map[string]any{
	"draftId": str(), "workflowId": str(), "digest": str(),
	"document":   workflowDoc,
	"conversion": agentSessionConversion,
	"agents": arr(closedObj(map[string]any{
		"nodeId": str(), "agentType": str(), "tools": arr(str()), "suggestedTimeoutMs": countT(),
	}, "nodeId", "tools")),
	"mcpServers": arr(str()), "placeholders": arr(str()), "next": str(),
}, "draftId", "workflowId", "digest", "document", "conversion", "agents", "mcpServers", "placeholders", "next")

var agentGateDecision = closedObj(map[string]any{
	"gate": closedObj(map[string]any{"id": str(), "status": strEnum([]string{"approved", "denied"})}, "id", "status"),
}, "gate")

// decisionActor is who asked for a decision; name is null when the viewer may
// not read members or agent clients, or the id is unknown.
var decisionActor = closedObj(map[string]any{
	"kind": strEnum(domain.ActorKinds), "id": nullableString(), "name": nullableString(),
}, "kind", "id", "name")

// inboxItem adds what every inbox row renders: a title from the workflow's own
// data, the workflow name, who asked, since when, and when it closes.
func inboxItem(props map[string]any, required ...string) Schema {
	common := map[string]any{
		"title": str(), "workflowName": nullableString(), "requester": decisionActor,
		"since": str(), "expiresAt": nullableString(), "onTimeout": nullableStrEnum(domain.DecisionTimeouts),
	}
	maps.Copy(common, props)
	return closedObj(common, append(required, "kind", "title", "workflowName", "requester", "since", "expiresAt", "onTimeout")...)
}

var needsYouItem = map[string]any{"oneOf": []any{
	inboxItem(map[string]any{
		"kind": map[string]any{"const": "tool_approval"}, "id": str(), "runId": str(), "nodeId": str(),
		"workflowId": str(), "tool": str(), "expiresAt": str(), "onTimeout": strEnum([]string{domain.ToolApprovalOnTimeout}),
	}, "id", "runId", "nodeId", "workflowId", "tool"),
	inboxItem(map[string]any{
		"kind": strEnum([]string{"approval", "human_form"}), "runId": str(), "nodeId": str(),
		"workflowId": str(), "since": nullableString(),
	}, "runId", "nodeId", "workflowId"),
	inboxItem(map[string]any{
		"kind": map[string]any{"const": "publish_request"}, "id": str(), "workflowId": str(),
		"reasons": arr(str()), "requestedBy": str(), "expiresAt": str(), "onTimeout": strEnum([]string{"expire"}),
	}, "id", "workflowId", "reasons", "requestedBy"),
	inboxItem(map[string]any{
		"kind": map[string]any{"const": "agent_gate"}, "id": str(), "sessionId": str(), "tool": str(),
		"agentClientName": str(), "assignee": nullable(decisionActor), "expiresAt": str(), "onTimeout": strEnum([]string{"expire"}),
	}, "id", "sessionId", "tool", "agentClientName", "assignee"),
	inboxItem(map[string]any{
		"kind": map[string]any{"const": "recovery_patch"}, "id": str(), "runId": str(), "nodeId": str(),
		"workflowId": nullableString(),
	}, "id", "runId", "nodeId", "workflowId"),
	inboxItem(map[string]any{
		"kind": map[string]any{"const": "handoff"}, "id": str(), "handoffKind": strEnum(domain.HandoffKinds),
		"workflowId": nullableString(), "askedBy": decisionActor,
		"expiresAt": map[string]any{"type": "null"}, "onTimeout": map[string]any{"type": "null"},
	}, "id", "handoffKind", "workflowId", "askedBy"),
}}

// A question Janusly AI asks a person to finish a draft. Actor fields are
// stored ids; an answer leads to the finished proposal or the next question.
var handoff = closedObj(map[string]any{
	"id": str(), "kind": strEnum(domain.HandoffKinds), "status": strEnum(domain.HandoffStatuses),
	"from": str(), "requestedBy": str(), "question": str(), "questions": arr(str()), "answers": arr(str()),
	"workflowId": nullableString(), "draftName": nullableString(), "createdAt": str(),
	"answer": nullableString(), "answeredBy": nullableString(), "answeredAt": nullableString(),
	"outcome": nullable(map[string]any{"oneOf": []any{
		closedObj(map[string]any{"kind": map[string]any{"const": domain.HandoffOutcomeProposal}, "proposal": workflowProposalResponse}, "kind", "proposal"),
		closedObj(map[string]any{"kind": map[string]any{"const": domain.HandoffOutcomeHandoff}, "handoffId": str()}, "kind", "handoffId"),
	}}),
}, "id", "kind", "status", "from", "requestedBy", "question", "questions", "answers", "workflowId", "draftName",
	"createdAt", "answer", "answeredBy", "answeredAt", "outcome")

var handoffEnvelope = closedObj(map[string]any{"handoff": handoff}, "handoff")

// Items are sorted by deadline, then oldest first; decidedToday counts every
// decision people took in the organization since the start of the day.
var needsYou = closedObj(map[string]any{
	"items": arr(needsYouItem),
	"decidedToday": closedObj(map[string]any{
		"since": str(), "byYou": countT(), "byOthers": countT(),
	}, "since", "byYou", "byOthers"),
}, "items", "decidedToday")

// One tool approval in decision order: the exact masked call, who may decide
// it (null without members.read), what a denial leads to and what the run did first.
var toolApprovalDecision = closedObj(map[string]any{
	"approval": closedObj(map[string]any{
		"id": str(), "runId": str(), "nodeId": str(), "workflowId": str(), "workflowName": nullableString(),
		"title": str(), "tool": str(), "status": strEnum([]string{"pending", "approved", "denied", "expired"}),
		"params": map[string]any{}, "maskedPaths": arr(str()), "paramsDigest": str(),
		"createdAt": str(), "expiresAt": str(), "onTimeout": strEnum([]string{domain.ToolApprovalOnTimeout}),
		"decidedAt": nullableString(), "decidedBy": nullable(decisionActor), "requester": decisionActor,
	}, "id", "runId", "nodeId", "workflowId", "workflowName", "title", "tool", "status", "params", "maskedPaths",
		"paramsDigest", "createdAt", "expiresAt", "onTimeout", "decidedAt", "decidedBy", "requester"),
	"canDecide": boolT(),
	"approvers": nullable(arr(decisionActor)),
	"excluded": arr(closedObj(map[string]any{
		"actor": decisionActor, "reason": strEnum(domain.DecisionExclusionReasons),
	}, "actor", "reason")),
	"ifDenied": strEnum(domain.DecisionDeniedOutcomes),
	"priorSteps": closedObj(map[string]any{
		"steps": arr(closedObj(map[string]any{
			"nodeId": str(), "title": str(), "tool": nullableString(), "writes": boolT(),
			"status": runNodeStatus(), "finishedAt": str(),
		}, "nodeId", "title", "tool", "writes", "status", "finishedAt")),
		"total": countT(),
	}, "steps", "total"),
	// recent holds the latest five decisions on the same step, newest first.
	"earlierDecisions": closedObj(map[string]any{
		"approved": countT(), "denied": countT(),
		"recent": arr(closedObj(map[string]any{
			"runId": str(), "status": strEnum([]string{"approved", "denied"}), "decidedBy": decisionActor, "decidedAt": str(),
		}, "runId", "status", "decidedBy", "decidedAt")),
	}, "approved", "denied", "recent"),
}, "approval", "canDecide", "approvers", "excluded", "ifDenied", "priorSteps", "earlierDecisions")
