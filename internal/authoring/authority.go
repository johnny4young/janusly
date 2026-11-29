package authoring

import (
	"bytes"
	"encoding/json"
	"fmt"
	"maps"
	"regexp"
	"slices"
	"strconv"
	"strings"

	"github.com/johnny4young/janusly/internal/aiguidance"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/grammar"
)

const (
	authorityListCap   = domain.AuthorityIdentityCap
	proposalChangeCap  = domain.ProposalChangeCap
	fieldChangeCap     = domain.ProposalFieldCap
	fieldValueMaxRunes = 160
)

// Token shapes ContainsGuidanceSecret does not cover, plus credential-bearing
// webhook URLs.
var reviewTokenPattern = regexp.MustCompile(`(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}|\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})|hooks\.slack\.com/services/`)

var queryParamPattern = regexp.MustCompile(`[?&]([^=&\s"#]+)=([^&\s"#]*)`)

// AuthorityRow compares one kind of authority before and after a proposal.
// Counts are exact; the identity lists are capped at authorityListCap.
type AuthorityRow struct {
	Kind    string   `json:"kind"`
	Before  int      `json:"before"`
	After   int      `json:"after"`
	Added   []string `json:"added"`
	Removed []string `json:"removed"`
	Kept    []string `json:"kept"`
	Reason  string   `json:"reason"`
}

// AuthorityChange has one row per domain.AuthorityKinds entry, or none when
// the proposal did not parse.
type AuthorityChange struct {
	Rows []AuthorityRow `json:"rows"`
}

// FieldChange is one leaf of a changed step. Before and After hold JSON
// text; an empty side means the field is absent there.
type FieldChange struct {
	Path   string `json:"path"`
	Before string `json:"before"`
	After  string `json:"after"`
	Masked bool   `json:"masked"`
}

// ProposalChange is one step a proposal adds, changes or removes. Upstream
// lists the steps that lead into it; Fields is filled for changed steps.
type ProposalChange struct {
	Kind            string        `json:"kind"`
	NodeID          string        `json:"nodeId"`
	NodeType        string        `json:"nodeType"`
	Label           string        `json:"label"`
	Upstream        []string      `json:"upstream"`
	Fields          []FieldChange `json:"fields"`
	FieldsTruncated bool          `json:"fieldsTruncated"`
}

// ProposalChanges is capped at proposalChangeCap entries.
type ProposalChanges struct {
	Entries   []ProposalChange `json:"entries"`
	Truncated bool             `json:"truncated"`
}

// SummarizeAuthorityChange counts the write effects, approval steps,
// credentials and write-enabled agents of the current canvas and of the
// proposal, by the same catalog facts the binder checks the brief with.
func SummarizeAuthorityChange(catalog Catalog, before, after *domain.Workflow) AuthorityChange {
	if after == nil {
		return AuthorityChange{Rows: []AuthorityRow{}}
	}
	was, now := authorityHoldings(catalog, before), authorityHoldings(catalog, after)
	rows := make([]AuthorityRow, 0, len(domain.AuthorityKinds))
	for _, kind := range domain.AuthorityKinds {
		rows = append(rows, authorityRow(kind, was[kind], now[kind]))
	}
	return AuthorityChange{Rows: rows}
}

func authorityHoldings(catalog Catalog, workflow *domain.Workflow) map[string]map[string]bool {
	out := make(map[string]map[string]bool, len(domain.AuthorityKinds))
	for _, kind := range domain.AuthorityKinds {
		out[kind] = map[string]bool{}
	}
	if workflow == nil {
		return out
	}
	writes := out[domain.AuthorityWriteEffects]
	for _, fact := range collectProposalFacts(catalog, workflow) {
		switch {
		case fact.ToolWrite:
			writes[writeIdentity(fact.Tool, fact)] = true
		case fact.MCPWrite:
			writes[fact.MCP] = true
		case fact.HTTPWrite:
			writes[writeIdentity("http", fact)] = true
		case fact.Subworkflow != "":
			// A child workflow is a delegation effect even when it reads today.
			writes["subworkflow:"+fact.Subworkflow] = true
		}
	}
	names := domain.CredentialNames(map[string]any{"outputs": workflow.Outputs})
	for _, node := range workflow.Nodes {
		if domain.ConsumesHumanDecision(node.Type) {
			out[domain.AuthorityApprovals][node.ID] = true
		}
		if allowWrites, _ := node.Config["allowWriteTools"].(bool); allowWrites && (node.Type == "agent" || node.Type == "multi_agent") {
			out[domain.AuthorityAgentWrites][node.ID] = true
		}
		names = append(names, domain.CredentialNames(node.Config)...)
	}
	report := BindWorkflow(catalog, workflow)
	for _, binding := range slices.Concat(report.Resolved, report.Missing) {
		if binding.Kind == "credential" && binding.Requested != "" {
			names = append(names, binding.Requested)
		}
	}
	// A credential field holding a pasted token is listed, never echoed.
	for _, name := range names {
		out[domain.AuthorityCredentials][maskedText(name)] = true
	}
	return out
}

// writeIdentity names an HTTP write by the host it reaches, so a write to a
// new host reads as added.
func writeIdentity(name string, fact nodeFact) string {
	if !fact.HTTPWrite || fact.Target == "" {
		return name
	}
	return name + ":" + fact.Target
}

func authorityRow(kind string, before, after map[string]bool) AuthorityRow {
	var added, removed, kept []string
	for id := range after {
		if before[id] {
			kept = append(kept, id)
		} else {
			added = append(added, id)
		}
	}
	for id := range before {
		if !after[id] {
			removed = append(removed, id)
		}
	}
	reason := domain.AuthorityNone
	switch {
	case len(added) > 0 && len(removed) > 0:
		reason = domain.AuthorityReplaced
	case len(added) > 0:
		reason = domain.AuthorityAdded
	case len(removed) > 0:
		reason = domain.AuthorityRemoved
	case len(kept) > 0:
		reason = domain.AuthorityUnchanged
	}
	return AuthorityRow{
		Kind: kind, Before: len(before), After: len(after), Reason: reason,
		Added: sortedCapped(added), Removed: sortedCapped(removed), Kept: sortedCapped(kept),
	}
}

func sortedCapped(values []string) []string {
	slices.Sort(values)
	if len(values) > authorityListCap {
		values = values[:authorityListCap]
	}
	return append([]string{}, values...)
}

// StepDiff names every step a proposal adds, changes or removes, uncapped.
type StepDiff struct {
	Added, Changed, Removed []string
}

// CompareProposal lists the steps a proposal adds, changes and removes
// relative to the current canvas. Changed steps carry a leaf-level field
// diff in which credential material is masked; entries are capped at 50 and
// StepDiff keeps the full id lists.
func CompareProposal(before, after *domain.Workflow) (ProposalChanges, StepDiff) {
	out := ProposalChanges{Entries: []ProposalChange{}}
	steps := StepDiff{Added: []string{}, Changed: []string{}, Removed: []string{}}
	if after == nil {
		return out, steps
	}
	if before == nil {
		before = &domain.Workflow{}
	}
	wasIncoming, nowIncoming := incomingByNode(before), incomingByNode(after)
	wasNodes := make(map[string]domain.Node, len(before.Nodes))
	for _, node := range before.Nodes {
		wasNodes[node.ID] = node
	}
	nowNodes := make(map[string]bool, len(after.Nodes))
	var added, changed, removed []ProposalChange
	for _, node := range after.Nodes {
		if nowNodes[node.ID] {
			continue
		}
		nowNodes[node.ID] = true
		previous, existed := wasNodes[node.ID]
		if !existed {
			added = append(added, newProposalChange(stepKind(node, domain.ChangeStepAdded, domain.ChangeApprovalAdded), node, nowIncoming))
			continue
		}
		fields, truncated := diffNodeFields(stepLeaves(previous, wasIncoming), stepLeaves(node, nowIncoming))
		if len(fields) > 0 {
			kind := domain.ChangeStepChanged
			switch wasApproval, isApproval := domain.ConsumesHumanDecision(previous.Type), domain.ConsumesHumanDecision(node.Type); {
			case wasApproval && !isApproval:
				kind = domain.ChangeApprovalRemoved
			case !wasApproval && isApproval:
				kind = domain.ChangeApprovalAdded
			}
			change := newProposalChange(kind, node, nowIncoming)
			change.Fields, change.FieldsTruncated = fields, truncated
			changed = append(changed, change)
		}
	}
	for _, node := range before.Nodes {
		if !nowNodes[node.ID] {
			nowNodes[node.ID] = true
			removed = append(removed, newProposalChange(stepKind(node, domain.ChangeStepRemoved, domain.ChangeApprovalRemoved), node, wasIncoming))
		}
	}
	for _, change := range slices.Concat(added, changed, removed) {
		if len(out.Entries) == proposalChangeCap {
			out.Truncated = true
			break
		}
		out.Entries = append(out.Entries, change)
	}
	steps.Added, steps.Changed, steps.Removed = sortedNodeIDs(added), sortedNodeIDs(changed), sortedNodeIDs(removed)
	return out, steps
}

func stepKind(node domain.Node, step, approval string) string {
	if domain.ConsumesHumanDecision(node.Type) {
		return approval
	}
	return step
}

func sortedNodeIDs(changes []ProposalChange) []string {
	ids := make([]string, 0, len(changes))
	for _, change := range changes {
		ids = append(ids, change.NodeID)
	}
	slices.Sort(ids)
	return ids
}

// incomingByNode indexes each graph's edges by the step they lead into.
func incomingByNode(graph *domain.Workflow) map[string][]domain.Edge {
	out := map[string][]domain.Edge{}
	for _, edge := range graph.Edges {
		out[edge.To] = append(out[edge.To], edge)
	}
	return out
}

func newProposalChange(kind string, node domain.Node, incoming map[string][]domain.Edge) ProposalChange {
	upstream := []string{}
	for _, edge := range incoming[node.ID] {
		upstream = append(upstream, edge.From)
	}
	slices.Sort(upstream)
	return ProposalChange{
		Kind: kind, NodeID: node.ID, NodeType: node.Type, Label: maskedText(node.Label),
		Upstream: slices.Compact(upstream), Fields: []FieldChange{},
	}
}

// stepLeaves flattens a step to dotted leaf paths. Incoming wiring is one
// leaf so rerouting a step around an approval shows as a change.
// leaf is one flattened value; sensitive marks a credential-shaped key on
// its path, decided on the raw keys before they are joined.
type leaf struct {
	value     any
	sensitive bool
}

func stepLeaves(node domain.Node, incoming map[string][]domain.Edge) map[string]leaf {
	leaves := map[string]leaf{"type": {value: node.Type}}
	if node.Label != "" {
		leaves["label"] = leaf{value: node.Label}
	}
	flattenLeaves("config", map[string]any(node.Config), false, leaves)
	var wires []string
	for _, edge := range incoming[node.ID] {
		wire := edge.From
		if edge.Condition != "" {
			wire += " if " + edge.Condition
		}
		if edge.OnError {
			wire += " on error"
		}
		wires = append(wires, wire)
	}
	if len(wires) > 0 {
		slices.Sort(wires)
		leaves["incoming"] = leaf{value: wires}
	}
	return leaves
}

func flattenLeaves(path string, value any, sensitive bool, into map[string]leaf) {
	switch typed := value.(type) {
	case map[string]any:
		if len(typed) == 0 {
			if path != "config" {
				into[path] = leaf{typed, sensitive}
			}
			return
		}
		for key, item := range typed {
			child := path + "." + key
			// A key that looks like a path is quoted so it cannot collide with nesting.
			if strings.ContainsAny(key, ".[]\"") {
				child = path + "[" + strconv.Quote(key) + "]"
			}
			flattenLeaves(child, item, sensitive || sensitiveKey(key), into)
		}
	case []any:
		if len(typed) == 0 {
			into[path] = leaf{typed, sensitive}
			return
		}
		for index, item := range typed {
			flattenLeaves(fmt.Sprintf("%s[%d]", path, index), item, sensitive, into)
		}
	default:
		into[path] = leaf{value, sensitive}
	}
}

func diffNodeFields(before, after map[string]leaf) ([]FieldChange, bool) {
	paths := slices.Sorted(maps.Keys(before))
	for path := range after {
		if _, seen := before[path]; !seen {
			paths = append(paths, path)
		}
	}
	slices.Sort(paths)
	fields := []FieldChange{}
	for _, path := range paths {
		was, hadBefore := before[path]
		now, hasAfter := after[path]
		if hadBefore && hasAfter && jsonText(was.value) == jsonText(now.value) {
			continue
		}
		if len(fields) == fieldChangeCap {
			return fields, true
		}
		wasText, wasMasked := maskedFieldValue(was, hadBefore)
		nowText, nowMasked := maskedFieldValue(now, hasAfter)
		fields = append(fields, FieldChange{Path: path, Before: wasText, After: nowText, Masked: wasMasked || nowMasked})
	}
	return fields, false
}

// jsonText keeps <, > and & literal so URLs and templates read as written.
func jsonText(value any) string {
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(value); err != nil {
		return fmt.Sprint(value)
	}
	return strings.TrimSuffix(buffer.String(), "\n")
}

func maskedText(text string) string {
	if containsReviewToken(text) {
		return grammar.RedactedPlaceholder
	}
	return text
}

func containsReviewToken(rendered string) bool {
	if aiguidance.ContainsGuidanceSecret(rendered) || reviewTokenPattern.MatchString(rendered) {
		return true
	}
	for _, match := range queryParamPattern.FindAllStringSubmatch(rendered, -1) {
		if grammar.IsSensitiveKey(match[1]) && strings.TrimSpace(domain.StripSecretReferences(match[2])) != "" {
			return true
		}
	}
	return false
}

// maskedFieldValue renders one leaf for review. Values under a
// credential-shaped key are masked unless they are only {{secret.NAME}}
// references; elsewhere any token-shaped value is masked whole.
func maskedFieldValue(field leaf, present bool) (string, bool) {
	if !present {
		return "", false
	}
	value := field.value
	if field.sensitive {
		text, isString := value.(string)
		if !isString || strings.TrimSpace(domain.StripSecretReferences(text)) != "" {
			return grammar.RedactedPlaceholder, true
		}
	}
	rendered := jsonText(value)
	if containsReviewToken(rendered) {
		return grammar.RedactedPlaceholder, true
	}
	if runes := []rune(rendered); len(runes) > fieldValueMaxRunes {
		rendered = string(runes[:fieldValueMaxRunes-1]) + "…"
	}
	return rendered, false
}

// sensitiveKey checks a raw key whole and by its dotted parts, so a key
// such as "auth.token" stays credential-shaped.
func sensitiveKey(key string) bool {
	if grammar.IsSensitiveKey(key) {
		return true
	}
	for part := range strings.SplitSeq(key, ".") {
		if grammar.IsSensitiveKey(part) {
			return true
		}
	}
	return false
}
