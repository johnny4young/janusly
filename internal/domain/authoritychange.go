package domain

import (
	"encoding/json"
	"maps"
	"net/url"
	"regexp"
	"slices"
	"strings"
)

// What a proposal review counts before and after Apply.
const (
	AuthorityWriteEffects = "write_effects"
	AuthorityApprovals    = "approvals"
	AuthorityCredentials  = "credentials"
	AuthorityAgentWrites  = "agent_writes"
)

// AuthorityKinds is the fixed row order of an authority-change summary.
var AuthorityKinds = []string{AuthorityWriteEffects, AuthorityApprovals, AuthorityCredentials, AuthorityAgentWrites}

// Why an authority row reads the way it does.
const (
	AuthorityNone      = "none"
	AuthorityUnchanged = "unchanged"
	AuthorityAdded     = "added"
	AuthorityRemoved   = "removed"
	AuthorityReplaced  = "replaced"
)

// AuthorityReasons is the vocabulary of authority row reasons.
var AuthorityReasons = []string{AuthorityNone, AuthorityUnchanged, AuthorityAdded, AuthorityRemoved, AuthorityReplaced}

// One step-level change a proposal makes to the current canvas.
const (
	ChangeStepAdded       = "step_added"
	ChangeApprovalAdded   = "approval_added"
	ChangeStepChanged     = "step_changed"
	ChangeStepRemoved     = "step_removed"
	ChangeApprovalRemoved = "approval_removed"
)

// ProposalChangeKinds is the vocabulary of proposal change entries.
var ProposalChangeKinds = []string{ChangeStepAdded, ChangeApprovalAdded, ChangeStepChanged, ChangeStepRemoved, ChangeApprovalRemoved}

// List caps shared by the proposal review and its contract.
const (
	AuthorityIdentityCap = 25
	ProposalChangeCap    = 50
	ProposalFieldCap     = 20
)

var secretReferencePattern = regexp.MustCompile(`\{\{\s*secret\.([A-Za-z0-9_.-]+)\s*\}\}`)

// CredentialNames lists the credentials a step config names, directly, in its
// tool input or as {{secret.NAME}}.
func CredentialNames(config map[string]any) []string {
	names := map[string]bool{}
	if name, ok := config["credential"].(string); ok && name != "" {
		names[name] = true
	}
	if input, ok := config["input"].(map[string]any); ok {
		if name, ok := input["credential"].(string); ok && name != "" {
			names[name] = true
		}
	}
	raw, _ := json.Marshal(config)
	for _, match := range secretReferencePattern.FindAllStringSubmatch(string(raw), -1) {
		names[match[1]] = true
	}
	return slices.Sorted(maps.Keys(names))
}

// StepTarget is the host a step calls, when its URL is literal, or the MCP
// connection it uses.
func StepTarget(config map[string]any) string {
	raw, _ := config["url"].(string)
	if parsed, err := url.Parse(strings.TrimSpace(raw)); err == nil && parsed.Host != "" && !strings.Contains(raw, "{{") {
		return parsed.Host
	}
	alias, _ := config["connectionAlias"].(string)
	return strings.TrimSpace(alias)
}
