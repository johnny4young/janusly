package contract

import (
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/operations"
	"github.com/johnny4young/janusly/internal/signature"
)

var briefLanguage = map[string]any{"type": "string", "enum": []any{"en", "es"}}

var workflowIntentBriefInput = closedObj(map[string]any{
	"version": str(), "objective": str(), "trigger": str(), "inputs": arr(str()),
	"expectedOutcome": str(), "externalEffects": arr(str()), "approvals": arr(str()),
	"failurePolicy": str(), "examples": arr(str()), "language": briefLanguage,
})

var workflowIntentBrief = closedObj(map[string]any{
	"version": str(), "objective": str(), "trigger": str(), "inputs": arr(str()),
	"expectedOutcome": str(), "externalEffects": arr(str()), "approvals": arr(str()),
	"failurePolicy": str(), "examples": arr(str()), "language": briefLanguage,
}, "version", "objective", "trigger", "inputs", "expectedOutcome", "externalEffects",
	"approvals", "failurePolicy", "examples", "language")

var workflowBriefCompilation = closedObj(map[string]any{
	"brief": workflowIntentBrief, "clarifyingQuestions": arr(str()), "complete": boolT(),
	"mode": map[string]any{"type": "string", "const": "deterministic"},
}, "brief", "clarifyingQuestions", "complete", "mode")

var workflowCapabilityBinding = closedObj(map[string]any{
	"kind": str(), "nodeId": str(), "field": str(), "requested": str(),
	"resolvedId": str(), "alternatives": arr(str()), "reason": str(),
}, "kind", "nodeId", "field", "alternatives")

var workflowBindingReport = closedObj(map[string]any{
	"catalogVersion": str(), "resolved": arr(workflowCapabilityBinding),
	"missing": arr(workflowCapabilityBinding), "complete": boolT(),
}, "catalogVersion", "resolved", "missing", "complete")

func cappedArr(items any, maxItems int) map[string]any {
	return map[string]any{"type": "array", "items": items, "maxItems": maxItems}
}

// Rows follow domain.AuthorityKinds; none when the proposal or the current
// canvas does not parse. Identity lists are capped, counts are exact.
var workflowAuthorityChange = closedObj(map[string]any{
	"rows": cappedArr(closedObj(map[string]any{
		"kind": strEnum(domain.AuthorityKinds), "before": countT(), "after": countT(),
		"added":   cappedArr(str(), domain.AuthorityIdentityCap),
		"removed": cappedArr(str(), domain.AuthorityIdentityCap),
		"kept":    cappedArr(str(), domain.AuthorityIdentityCap),
		"reason":  strEnum(domain.AuthorityReasons),
	}, "kind", "before", "after", "added", "removed", "kept", "reason"), len(domain.AuthorityKinds)),
}, "rows")

// Field values are JSON text, empty when absent on that side; a masked value
// is the redaction marker.
var workflowProposalChanges = closedObj(map[string]any{
	"entries": cappedArr(closedObj(map[string]any{
		"kind": strEnum(domain.ProposalChangeKinds), "nodeId": str(), "nodeType": str(), "label": str(),
		"upstream": arr(str()),
		"fields": cappedArr(closedObj(map[string]any{
			"path": str(), "before": str(), "after": str(), "masked": boolT(),
		}, "path", "before", "after", "masked"), domain.ProposalFieldCap),
		"fieldsTruncated": boolT(),
	}, "kind", "nodeId", "nodeType", "label", "upstream", "fields", "fieldsTruncated"), domain.ProposalChangeCap),
	"truncated": boolT(),
}, "entries", "truncated")

// proposal.workflow is the canonical parsed graph, except when the draft does
// not parse: the unparsed document is then returned with Apply closed, so the
// property keeps the request-side workflow shape.
var workflowProposalResponse = closedObj(map[string]any{
	"mode":               map[string]any{"type": "string", "enum": []any{"ai", "fallback", "error"}},
	"aiError":            str(),
	"providerGuarded":    boolT(),
	"experienceDecision": authoringExperienceDecision,
	"bonBackoff": closedObj(map[string]any{
		"from": map[string]any{"type": "integer", "minimum": 1},
		"to":   map[string]any{"type": "integer", "minimum": 1},
	}, "from", "to"),
	"brief":               workflowIntentBrief,
	"clarifyingQuestions": arr(str()),
	"bindings":            workflowBindingReport,
	"proposal": closedObj(map[string]any{
		"workflow":         workflowDoc,
		"intentContract":   map[string]any{"type": "object", "additionalProperties": str()},
		"recoveryContract": workflowParsedJSON,
		"qualification": closedObj(map[string]any{
			"intent": boolT(), "recovery": boolT(), "semantic": boolT(),
		}, "intent", "recovery", "semantic"),
		"assumptions": arr(str()),
		"risks":       arr(str()),
		"readiness":   readinessResult,
		"diff": closedObj(map[string]any{
			"nodesAdded": arr(str()), "nodesRemoved": arr(str()), "nodesChanged": arr(str()),
			"edgesBefore": countT(), "edgesAfter": countT(),
		}, "nodesAdded", "nodesRemoved", "nodesChanged", "edgesBefore", "edgesAfter"),
		"authorityChange": workflowAuthorityChange,
		"changes":         workflowProposalChanges,
		"applicable":      boolT(),
	}, "workflow", "intentContract", "recoveryContract", "qualification", "assumptions", "risks", "readiness", "diff",
		"authorityChange", "changes", "applicable"),
}, "mode", "brief", "clarifyingQuestions", "bindings", "proposal")

var authoringMCPInputField = closedObj(map[string]any{
	"name": str(),
	"type": map[string]any{"type": "string", "enum": []any{
		"string", "number", "integer", "boolean", "object", "array", "unknown",
	}},
	"required": boolT(),
}, "name", "type", "required")

var authoringCapabilities = closedObj(map[string]any{
	"schemaVersion": str(), "version": str(),
	"builtinTools": arr(toolCatalogEntry),
	"mcpTools": arr(closedObj(map[string]any{
		"connectionAlias": str(), "toolName": str(), "description": str(), "writeSide": boolT(),
		"inputFields": arr(authoringMCPInputField),
	}, "connectionAlias", "toolName", "description", "writeSide", "inputFields")),
	"triggers": arr(closedObj(map[string]any{
		"id": str(), "nodeType": str(), "requiredConfig": arr(str()), "endpoint": str(),
	}, "id", "requiredConfig")),
	"credentials": arr(closedObj(map[string]any{
		"id": str(), "name": str(), "kind": str(), "configured": boolT(), "expired": boolT(),
		"expiresAt": str(), "updatedAt": str(),
	}, "id", "name", "kind", "configured", "expired", "updatedAt")),
	"subworkflows": arr(closedObj(map[string]any{
		"workflowId": str(), "name": str(), "status": str(), "latestVersion": intT(),
	}, "workflowId", "name", "status", "latestVersion")),
	"primitives": arr(closedObj(map[string]any{
		"nodeType": str(), "requiredConfig": arr(str()), "notes": str(),
	}, "nodeType", "requiredConfig", "notes")),
	"warnings": arr(str()),
}, "schemaVersion", "version", "builtinTools", "mcpTools", "triggers", "credentials", "subworkflows", "primitives", "warnings")

// Action params differ per action kind; each kind's keys are closed.
var operatorBriefParams = map[string]any{"oneOf": []any{
	closedObj(map[string]any{}),
	closedObj(map[string]any{"state": str(), "action": str()}, "state", "action"),
	closedObj(map[string]any{"count": countT(), "category": str()}, "count", "category"),
}}

var operatorBrief = closedObj(map[string]any{
	"version": str(), "generatedAt": str(),
	"actions": arr(closedObj(map[string]any{
		"id": str(), "kind": str(), "priority": intT(),
		"severity": str(), "titleKey": str(), "bodyKey": str(), "ctaKey": str(),
		"params": operatorBriefParams,
		"evidence": arr(closedObj(map[string]any{
			"kind": str(), "id": str(), "key": str(), "value": map[string]any{"type": []any{"string", "number"}},
		}, "kind", "id", "key", "value")),
		"target": closedObj(map[string]any{
			"kind": str(), "id": str(), "runId": str(), "workflowId": str(), "destination": str(),
		}, "kind", "id", "destination"),
		"allowedActions": arr(str()), "createdAt": str(),
	}, "id", "kind", "priority", "severity", "titleKey", "bodyKey", "ctaKey", "params", "evidence", "target", "allowedActions", "createdAt")),
	"warnings": arr(str()),
}, "version", "generatedAt", "actions", "warnings")

var runInvestigation = closedObj(map[string]any{
	"runId": str(), "nodeId": str(), "workflowName": str(), "signature": str(),
	"category": strEnum(signature.Categories),
	"hypotheses": arr(closedObj(map[string]any{
		"id": strEnum(operations.HypothesisIDs), "verdict": strEnum(operations.HypothesisVerdicts),
		"reason": strEnum(operations.HypothesisReasons),
		"params": map[string]any{"oneOf": []any{
			closedObj(map[string]any{}),
			closedObj(map[string]any{"signature": str()}, "signature"),
			closedObj(map[string]any{"signature": str(), "count": countT(), "runs": countT()}, "signature", "count", "runs"),
			closedObj(map[string]any{"category": strEnum(signature.Categories)}, "category"),
			closedObj(map[string]any{"credential": str(), "expiredAt": str()}, "credential", "expiredAt"),
			closedObj(map[string]any{"source": str()}, "source"),
			closedObj(map[string]any{"sources": str()}, "sources"),
			closedObj(map[string]any{"version": intT()}, "version"),
			closedObj(map[string]any{"from": intT(), "to": intT()}, "from", "to"),
		}},
		"evidence": arr(closedObj(map[string]any{
			"kind": strEnum(operations.EvidenceKinds), "runId": str(), "nodeId": str(),
		}, "kind", "runId")),
	}, "id", "verdict", "reason", "params", "evidence")),
	"conclusion": map[string]any{"type": "string", "enum": append([]any{""}, strEnum(operations.HypothesisIDs)["enum"].([]any)...)},
	"action": map[string]any{"oneOf": []any{
		map[string]any{"type": "null"},
		closedObj(map[string]any{
			"kind": map[string]any{"type": "string", "const": "open_recovery"}, "deadLetterId": str(),
		}, "kind", "deadLetterId"),
	}},
	"generatedAt": str(),
}, "runId", "nodeId", "workflowName", "signature", "category", "hypotheses", "conclusion", "action", "generatedAt")

var authoringExperienceID = map[string]any{"type": "string", "minLength": 1, "maxLength": 128}
var authoringExperienceRecord = closedObj(map[string]any{
	"id": authoringExperienceID, "workflowId": authoringExperienceID, "versionId": authoringExperienceID,
	"version":       map[string]any{"type": "integer", "minimum": 1},
	"policyVersion": map[string]any{"type": "string", "const": "authoring-experience-v1"},
	"registeredAt":  str(), "retainUntil": str(),
	"outcomeEvidence": map[string]any{"type": "string", "const": "unknown"},
}, "id", "workflowId", "versionId", "version", "policyVersion", "registeredAt", "retainUntil", "outcomeEvidence")
var authoringExperienceList = closedObj(map[string]any{
	"entries": map[string]any{"type": "array", "items": authoringExperienceRecord, "maxItems": 5}, "truncated": boolT(),
}, "entries", "truncated")
var authoringExperienceRegistration = closedObj(map[string]any{
	"workflowId": authoringExperienceID, "versionId": authoringExperienceID, "brief": workflowIntentBrief,
}, "workflowId", "versionId", "brief")
var authoringExperienceRevocation = closedObj(map[string]any{
	"id": authoringExperienceID, "revoked": boolT(),
}, "id", "revoked")

// Source-bearing receipts require both the exact version and reviewed draft
// identity. Other classifications cannot acquire either field via the wire.
var authoringExperienceEdit = closedObj(map[string]any{
	"field": map[string]any{"type": "string", "minLength": 1, "maxLength": 64},
	"value": map[string]any{"type": "string", "minLength": 1, "maxLength": 200},
}, "field", "value")
var authoringExperienceEdits = map[string]any{"type": "array", "items": authoringExperienceEdit, "maxItems": 1}
var authoringExperienceReference = closedObj(map[string]any{
	"candidateId": authoringExperienceID, "workflowId": authoringExperienceID,
	"versionId": authoringExperienceID, "version": map[string]any{"type": "integer", "minimum": 1},
}, "candidateId", "workflowId", "versionId", "version")

func authoringExperienceDecisionVariant(mode string, reasons []any, source bool) map[string]any {
	properties := map[string]any{
		"provider":        map[string]any{"type": "string", "const": "rules"},
		"mode":            map[string]any{"type": "string", "const": mode},
		"reason":          map[string]any{"type": "string", "enum": reasons},
		"policyVersion":   map[string]any{"type": "string", "const": "authoring-experience-v1"},
		"contextRevision": authoringExperienceID, "catalogVersion": authoringExperienceID,
		"truncated": boolT(), "outcomeEvidence": map[string]any{"type": "string", "const": "unknown"},
	}
	required := []string{"provider", "mode", "reason", "policyVersion", "contextRevision", "catalogVersion", "truncated", "outcomeEvidence"}
	if source {
		properties["source"] = authoringExperienceReference
		properties["draftId"] = authoringExperienceID
		properties["truncated"] = map[string]any{"type": "boolean", "const": false}
		required = append(required, "source", "draftId")
		if mode == "ADAPT" {
			properties["edits"] = map[string]any{"type": "array", "items": closedObj(map[string]any{
				"field": map[string]any{"type": "string", "const": "workflow_name"},
				"value": map[string]any{"type": "string", "minLength": 1, "maxLength": 200},
			}, "field", "value"), "minItems": 1, "maxItems": 1}
			required = append(required, "edits")
		}
	}
	return closedObj(properties, required...)
}

var authoringExperienceCopyReceipt = map[string]any{"oneOf": []any{
	authoringExperienceDecisionVariant("REUSE", []any{"exact_match"}, true),
	authoringExperienceDecisionVariant("ADAPT", []any{"descriptive_adaptation"}, true),
}}
var authoringExperienceDecision = map[string]any{"oneOf": []any{
	authoringExperienceDecisionVariant("REUSE", []any{"exact_match"}, true),
	authoringExperienceDecisionVariant("ADAPT", []any{"descriptive_adaptation"}, true),
	authoringExperienceDecisionVariant("GENERATE", []any{"no_exact_match", "canonical_recipe"}, false),
	authoringExperienceDecisionVariant("ESCALATE", []any{"incomplete_intent", "consent_unavailable", "ambiguous_match", "candidates_truncated", "unsupported_adaptation"}, false),
}}
