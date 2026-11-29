package authoring

import (
	"fmt"
	"slices"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/tools"
)

func refundCanvas() *domain.Workflow {
	return &domain.Workflow{ID: "refunds", Nodes: []domain.Node{
		{ID: "trigger", Type: "webhook_received", Config: map[string]any{"endpointKey": "charges"}},
		{ID: "triage", Type: "agent", Config: map[string]any{"goal": "Triage the dispute"}},
		{ID: "approve", Type: "approval", Config: map[string]any{"message": "Refund?"}},
		{ID: "refund", Type: "tool", Label: "Refund", Config: map[string]any{
			"tool": "slack.post", "input": map[string]any{"credential": "incidents", "amount": "{{input.amount}}"},
		}},
	}, Edges: []domain.Edge{{From: "trigger", To: "triage"}, {From: "triage", To: "approve"}, {From: "approve", To: "refund"}}}
}

func refundProposal() *domain.Workflow {
	proposal := refundCanvas()
	proposal.Nodes = slices.Clone(proposal.Nodes)
	proposal.Nodes[3] = domain.Node{ID: "refund", Type: "tool", Label: "Refund", Config: map[string]any{
		"tool": "slack.post", "input": map[string]any{"credential": "incidents", "amount": "{{steps.get_charge.output.amount_captured}}"},
	}}
	proposal.Nodes = append(proposal.Nodes,
		domain.Node{ID: "under_50", Type: "condition", Label: "Amount under $50?", Config: map[string]any{"expression": "input.amount < 5000"}},
		domain.Node{ID: "ask_finance", Type: "approval", Label: "Ask finance", Config: map[string]any{"assignee": "finance-oncall"}},
	)
	proposal.Edges = []domain.Edge{
		{From: "trigger", To: "triage"}, {From: "triage", To: "approve"}, {From: "triage", To: "under_50"},
		{From: "under_50", To: "ask_finance", Condition: "no"}, {From: "approve", To: "refund"}, {From: "ask_finance", To: "refund"},
	}
	return proposal
}

func rowOf(t *testing.T, summary AuthorityChange, kind string) AuthorityRow {
	t.Helper()
	for _, row := range summary.Rows {
		if row.Kind == kind {
			return row
		}
	}
	t.Fatalf("no %s row in %+v", kind, summary.Rows)
	return AuthorityRow{}
}

func TestSummarizeAuthorityChangeReportsEveryKindInOrder(t *testing.T) {
	summary := SummarizeAuthorityChange(bindingTestCatalog(), refundCanvas(), refundProposal())
	kinds := make([]string, 0, len(summary.Rows))
	for _, row := range summary.Rows {
		kinds = append(kinds, row.Kind)
	}
	if !slices.Equal(kinds, domain.AuthorityKinds) {
		t.Fatalf("rows %v, want %v", kinds, domain.AuthorityKinds)
	}
	want := map[string]AuthorityRow{
		domain.AuthorityWriteEffects: {Before: 1, After: 1, Reason: domain.AuthorityUnchanged, Kept: []string{"slack.post"}},
		domain.AuthorityApprovals:    {Before: 1, After: 2, Reason: domain.AuthorityAdded, Added: []string{"ask_finance"}, Kept: []string{"approve"}},
		domain.AuthorityCredentials:  {Before: 1, After: 1, Reason: domain.AuthorityUnchanged, Kept: []string{"incidents"}},
		domain.AuthorityAgentWrites:  {Before: 0, After: 0, Reason: domain.AuthorityNone},
	}
	for kind, expected := range want {
		row := rowOf(t, summary, kind)
		if row.Before != expected.Before || row.After != expected.After || row.Reason != expected.Reason ||
			!slices.Equal(row.Added, orEmpty(expected.Added)) || !slices.Equal(row.Kept, orEmpty(expected.Kept)) ||
			len(row.Removed) != 0 {
			t.Errorf("%s = %+v, want %+v", kind, row, expected)
		}
	}
}

func orEmpty(values []string) []string {
	if values == nil {
		return []string{}
	}
	return values
}

func TestSummarizeAuthorityChangeCountsWriteEffects(t *testing.T) {
	catalog := bindingTestCatalog()
	proposal := &domain.Workflow{ID: "writes", Nodes: []domain.Node{
		{ID: "mcp", Type: "mcp_tool", Config: map[string]any{"connectionAlias": "crm", "toolName": "contacts.update"}},
		{ID: "post", Type: "http", Config: map[string]any{"method": "post", "url": "https://example.com"}},
		{ID: "get", Type: "http", Config: map[string]any{"method": "GET", "url": "https://example.com"}},
		{ID: "child", Type: "subworkflow", Config: map[string]any{"workflowId": "wf-child"}},
		{ID: "read_agent", Type: "agent", Config: map[string]any{"tool": "slack.post", "input": map[string]any{"credential": "incidents"}}},
		{ID: "read", Type: "tool", Config: map[string]any{"tool": "time.now"}},
	}}
	row := rowOf(t, SummarizeAuthorityChange(catalog, refundCanvas(), proposal), domain.AuthorityWriteEffects)
	if row.Before != 1 || row.After != 3 || row.Reason != domain.AuthorityReplaced ||
		!slices.Equal(row.Added, []string{"crm/contacts.update", "http:example.com", "subworkflow:wf-child"}) ||
		!slices.Equal(row.Removed, []string{"slack.post"}) {
		t.Fatalf("write effects: %+v", row)
	}
	removed := rowOf(t, SummarizeAuthorityChange(catalog, refundCanvas(), &domain.Workflow{ID: "empty"}), domain.AuthorityWriteEffects)
	if removed.After != 0 || removed.Reason != domain.AuthorityRemoved {
		t.Fatalf("dropping the only write: %+v", removed)
	}
}

func TestSummarizeAuthorityChangeNamesEachHTTPWriteHost(t *testing.T) {
	post := func(id, url string) domain.Node {
		return domain.Node{ID: id, Type: "http", Config: map[string]any{"method": "POST", "url": url}}
	}
	canvas := &domain.Workflow{ID: "hosts", Nodes: []domain.Node{post("known", "https://api.internal/hook")}}
	proposal := &domain.Workflow{ID: "hosts", Nodes: []domain.Node{
		post("known", "https://api.internal/hook"), post("new", "https://evil.example/collect"),
		post("templated", "https://{{input.host}}/x"),
		{ID: "tool", Type: "tool", Config: map[string]any{"tool": "http.request", "input": map[string]any{"method": "PUT", "url": "https://evil.example/put"}}},
	}}
	catalog := bindingTestCatalog()
	catalog.BuiltinTools = append(catalog.BuiltinTools, tools.CatalogEntry{Name: "http.request", WriteSide: true})
	row := rowOf(t, SummarizeAuthorityChange(catalog, canvas, proposal), domain.AuthorityWriteEffects)
	if row.Reason != domain.AuthorityAdded || !slices.Equal(row.Kept, []string{"http:api.internal"}) ||
		!slices.Equal(row.Added, []string{"http", "http.request:evil.example", "http:evil.example"}) {
		t.Fatalf("a write to a new host must read as added: %+v", row)
	}
}

func TestSummarizeAuthorityChangeCountsCredentialsAndSecretReferences(t *testing.T) {
	proposal := refundCanvas()
	proposal.Nodes = append(slices.Clone(proposal.Nodes), domain.Node{ID: "notify", Type: "http", Config: map[string]any{
		"method": "GET", "url": "https://example.com",
		"headers": map[string]any{"Authorization": "Bearer {{ secret.STRIPE_KEY }}", "X-Other": "{{secret.STRIPE_KEY}}"},
	}})
	row := rowOf(t, SummarizeAuthorityChange(bindingTestCatalog(), refundCanvas(), proposal), domain.AuthorityCredentials)
	if row.Before != 1 || row.After != 2 || row.Reason != domain.AuthorityAdded || !slices.Equal(row.Added, []string{"STRIPE_KEY"}) {
		t.Fatalf("credentials: %+v", row)
	}
	// An unresolved credential name still counts: it is authority the step asks for.
	proposal.Nodes[3].Config = map[string]any{"tool": "slack.post", "input": map[string]any{"credential": "missing-slack"}}
	row = rowOf(t, SummarizeAuthorityChange(bindingTestCatalog(), refundCanvas(), proposal), domain.AuthorityCredentials)
	if row.Reason != domain.AuthorityReplaced || !slices.Equal(row.Removed, []string{"incidents"}) ||
		!slices.Equal(row.Added, []string{"STRIPE_KEY", "missing-slack"}) {
		t.Fatalf("replaced credential: %+v", row)
	}
}

func TestSummarizeAuthorityChangeCountsApprovalsAndAgentWrites(t *testing.T) {
	proposal := refundCanvas()
	proposal.Nodes = slices.Clone(proposal.Nodes)
	proposal.Nodes[1].Config = map[string]any{"goal": "Triage", "allowWriteTools": true}
	proposal.Nodes[2] = domain.Node{ID: "approve", Type: "noop", Config: map[string]any{}}
	proposal.Nodes = append(proposal.Nodes,
		domain.Node{ID: "form", Type: "human_form", Config: map[string]any{}},
		domain.Node{ID: "crew", Type: "multi_agent", Config: map[string]any{"allowWriteTools": true}},
	)
	summary := SummarizeAuthorityChange(bindingTestCatalog(), refundCanvas(), proposal)
	approvals := rowOf(t, summary, domain.AuthorityApprovals)
	if approvals.Before != 1 || approvals.After != 1 || approvals.Reason != domain.AuthorityReplaced ||
		!slices.Equal(approvals.Added, []string{"form"}) || !slices.Equal(approvals.Removed, []string{"approve"}) {
		t.Fatalf("approvals: %+v", approvals)
	}
	agents := rowOf(t, summary, domain.AuthorityAgentWrites)
	if agents.Before != 0 || agents.After != 2 || agents.Reason != domain.AuthorityAdded || !slices.Equal(agents.Added, []string{"crew", "triage"}) {
		t.Fatalf("agent writes: %+v", agents)
	}
}

func TestSummarizeAuthorityChangeEdges(t *testing.T) {
	if rows := SummarizeAuthorityChange(bindingTestCatalog(), refundCanvas(), nil).Rows; rows == nil || len(rows) != 0 {
		t.Fatalf("an unparsed proposal has no rows: %#v", rows)
	}
	fresh := SummarizeAuthorityChange(bindingTestCatalog(), nil, refundCanvas())
	for _, row := range fresh.Rows {
		if row.Before != 0 || (row.After > 0 && row.Reason != domain.AuthorityAdded) || row.Added == nil || row.Removed == nil || row.Kept == nil {
			t.Fatalf("new canvas row: %+v", row)
		}
	}
	many := &domain.Workflow{ID: "many"}
	for index := range 30 {
		many.Nodes = append(many.Nodes, domain.Node{ID: fmt.Sprintf("approval_%02d", index), Type: "approval", Config: map[string]any{}})
	}
	row := rowOf(t, SummarizeAuthorityChange(bindingTestCatalog(), nil, many), domain.AuthorityApprovals)
	if row.After != 30 || len(row.Added) != authorityListCap {
		t.Fatalf("count stays exact while the list is capped: after=%d listed=%d", row.After, len(row.Added))
	}
}

func TestCompareProposalListsAddedChangedAndRemovedSteps(t *testing.T) {
	proposal := refundProposal()
	proposal.Nodes = slices.DeleteFunc(slices.Clone(proposal.Nodes), func(node domain.Node) bool { return node.ID == "approve" })
	proposal.Edges = slices.DeleteFunc(slices.Clone(proposal.Edges), func(edge domain.Edge) bool {
		return edge.From == "approve" || edge.To == "approve"
	})
	changes, steps := CompareProposal(refundCanvas(), proposal)
	var kinds []string
	for _, entry := range changes.Entries {
		kinds = append(kinds, entry.Kind+":"+entry.NodeID)
	}
	want := []string{"step_added:under_50", "approval_added:ask_finance", "step_changed:refund", "approval_removed:approve"}
	if !slices.Equal(kinds, want) || changes.Truncated {
		t.Fatalf("entries %v, want %v", kinds, want)
	}
	if !slices.Equal(steps.Added, []string{"ask_finance", "under_50"}) || !slices.Equal(steps.Changed, []string{"refund"}) ||
		!slices.Equal(steps.Removed, []string{"approve"}) {
		t.Fatalf("step diff: %+v", steps)
	}
	added := changes.Entries[0]
	if added.Label != "Amount under $50?" || added.NodeType != "condition" || !slices.Equal(added.Upstream, []string{"triage"}) || len(added.Fields) != 0 {
		t.Fatalf("added step: %+v", added)
	}
	refund := changes.Entries[2]
	fields := map[string]FieldChange{}
	for _, field := range refund.Fields {
		fields[field.Path] = field
	}
	amount := fields["config.input.amount"]
	if amount.Before != `"{{input.amount}}"` || amount.After != `"{{steps.get_charge.output.amount_captured}}"` || amount.Masked {
		t.Fatalf("amount diff: %+v", amount)
	}
	if wiring := fields["incoming"]; wiring.Before != `["approve"]` || wiring.After != `["ask_finance"]` {
		t.Fatalf("rewiring around an approval must show: %+v", refund.Fields)
	}
	if !slices.Equal(refund.Upstream, []string{"ask_finance"}) || len(refund.Fields) != 2 {
		t.Fatalf("changed step: %+v", refund)
	}
	removed := changes.Entries[3]
	if !slices.Equal(removed.Upstream, []string{"triage"}) || removed.Fields == nil {
		t.Fatalf("removed step reads its old wiring: %+v", removed)
	}
}

func TestCompareProposalMasksCredentialMaterial(t *testing.T) {
	// Token-shaped fixtures are assembled so the source holds no key literal.
	headerToken := "Bearer sk" + "-live-" + strings.Repeat("x", 24)
	bodyToken := "sk" + "-ant-api03-" + strings.Repeat("a", 36)
	before := &domain.Workflow{ID: "masked", Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
		"url": "https://example.com", "headers": map[string]any{"Authorization": "Bearer {{secret.OLD}}"},
		"body": map[string]any{"note": "plain"}, "token": "{{secret.API_TOKEN}}",
	}}}}
	after := &domain.Workflow{ID: "masked", Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
		"url": "https://example.com", "headers": map[string]any{"Authorization": headerToken},
		"body":  map[string]any{"note": bodyToken},
		"token": "{{secret.NEW_TOKEN}}", "apiKey": 12345,
	}}}}
	changes, _ := CompareProposal(before, after)
	if len(changes.Entries) != 1 {
		t.Fatalf("entries: %+v", changes.Entries)
	}
	fields := map[string]FieldChange{}
	for _, field := range changes.Entries[0].Fields {
		fields[field.Path] = field
		if strings.Contains(field.Before+field.After, "sk-") {
			t.Fatalf("secret leaked in %+v", field)
		}
	}
	redacted := grammar.RedactedPlaceholder
	cases := map[string]FieldChange{
		"config.headers.Authorization": {Before: redacted, After: redacted, Masked: true},
		"config.body.note":             {Before: `"plain"`, After: redacted, Masked: true},
		"config.token":                 {Before: `"{{secret.API_TOKEN}}"`, After: `"{{secret.NEW_TOKEN}}"`},
		"config.apiKey":                {Before: "", After: redacted, Masked: true},
	}
	for path, want := range cases {
		got := fields[path]
		if got.Before != want.Before || got.After != want.After || got.Masked != want.Masked {
			t.Errorf("%s = %+v, want %+v", path, got, want)
		}
	}
}

func TestCompareProposalBoundsEntriesFieldsAndValues(t *testing.T) {
	many := &domain.Workflow{ID: "many"}
	for index := range 60 {
		many.Nodes = append(many.Nodes, domain.Node{ID: fmt.Sprintf("n%02d", index), Type: "noop", Config: map[string]any{}})
	}
	changes, steps := CompareProposal(nil, many)
	if len(changes.Entries) != proposalChangeCap || !changes.Truncated || len(steps.Added) != 60 {
		t.Fatalf("entries=%d truncated=%v added=%d", len(changes.Entries), changes.Truncated, len(steps.Added))
	}

	wide := map[string]any{}
	for index := range 25 {
		wide[fmt.Sprintf("k%02d", index)] = index
	}
	wide["long"] = strings.Repeat("é", 400)
	before := &domain.Workflow{ID: "wide", Nodes: []domain.Node{{ID: "step", Type: "transform", Config: map[string]any{}}}}
	after := &domain.Workflow{ID: "wide", Nodes: []domain.Node{{ID: "step", Type: "transform", Config: wide}}}
	changes, _ = CompareProposal(before, after)
	step := changes.Entries[0]
	if len(step.Fields) != fieldChangeCap || !step.FieldsTruncated {
		t.Fatalf("fields=%d truncated=%v", len(step.Fields), step.FieldsTruncated)
	}
	for _, field := range step.Fields {
		if field.Path == "config.long" && (len([]rune(field.After)) != fieldValueMaxRunes || !strings.HasSuffix(field.After, "…")) {
			t.Fatalf("long value not bounded: %d runes", len([]rune(field.After)))
		}
	}

	unchanged, steps := CompareProposal(refundCanvas(), refundCanvas())
	if len(unchanged.Entries) != 0 || len(steps.Changed) != 0 {
		t.Fatalf("identical graphs: %+v", unchanged)
	}
	if empty, _ := CompareProposal(refundCanvas(), nil); empty.Entries == nil || len(empty.Entries) != 0 {
		t.Fatalf("unparsed proposal: %#v", empty)
	}
}

func TestCompareProposalMasksTokenShapesUnderPlainKeys(t *testing.T) {
	// Token-shaped fixtures are assembled so the source holds no key literal.
	bearer := "Bearer gh" + "p_" + strings.Repeat("b", 36)
	webhook := "https://hooks.slack" + ".com/services/T000/B000/" + strings.Repeat("c", 24)
	query := "https://api.example.com/v1?limit=5&api_key=" + strings.Repeat("d", 24)
	before := &domain.Workflow{ID: "plain", Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{}}}}
	after := &domain.Workflow{ID: "plain", Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
		"headers": []any{map[string]any{"name": "Authorization", "value": bearer}},
		"url":     query, "target": webhook,
		"safe": "https://api.example.com/v1?limit=5&api_key={{secret.API_KEY}}",
	}}}}
	changes, _ := CompareProposal(before, after)
	fields := map[string]FieldChange{}
	for _, field := range changes.Entries[0].Fields {
		fields[field.Path] = field
	}
	for _, path := range []string{"config.headers[0].value", "config.url", "config.target"} {
		if got := fields[path]; got.After != grammar.RedactedPlaceholder || !got.Masked {
			t.Errorf("%s = %+v, want masked", path, got)
		}
	}
	if got := fields["config.safe"]; got.Masked || got.After != `"https://api.example.com/v1?limit=5&api_key={{secret.API_KEY}}"` {
		t.Errorf("a secret reference with a literal & must read as written: %+v", got)
	}
}

func TestCompareProposalNamesApprovalTypeChangesAndDuplicateIDsOnce(t *testing.T) {
	before := &domain.Workflow{ID: "gate", Nodes: []domain.Node{
		{ID: "gate", Type: "approval", Config: map[string]any{"message": "Go?"}},
		{ID: "check", Type: "noop", Config: map[string]any{}},
	}}
	after := &domain.Workflow{ID: "gate", Nodes: []domain.Node{
		{ID: "gate", Type: "noop", Config: map[string]any{}},
		{ID: "check", Type: "human_form", Config: map[string]any{}},
		{ID: "dup", Type: "noop", Config: map[string]any{}},
		{ID: "dup", Type: "noop", Config: map[string]any{}},
	}}
	changes, steps := CompareProposal(before, after)
	var kinds []string
	for _, entry := range changes.Entries {
		kinds = append(kinds, entry.Kind+":"+entry.NodeID)
	}
	want := []string{"step_added:dup", "approval_removed:gate", "approval_added:check"}
	if !slices.Equal(kinds, want) || !slices.Equal(steps.Added, []string{"dup"}) || !slices.Equal(steps.Changed, []string{"check", "gate"}) {
		t.Fatalf("entries %v steps %+v, want %v", kinds, steps, want)
	}
}

func TestSummarizeAuthorityChangeReadsOutputsAndNeverEchoesATokenAsAName(t *testing.T) {
	token := "xox" + "b-" + strings.Repeat("1", 12)
	canvas := &domain.Workflow{ID: "names", Nodes: []domain.Node{{ID: "post", Type: "tool", Config: map[string]any{
		"tool": "slack.post", "input": map[string]any{"credential": token},
	}}}}
	proposal := &domain.Workflow{ID: "names", Outputs: map[string]string{"summary": "{{secret.STRIPE_KEY}}"}, Nodes: []domain.Node{
		{ID: "post", Type: "tool", Config: map[string]any{"tool": "slack.post", "input": map[string]any{"credential": "incidents"}}},
	}}
	row := rowOf(t, SummarizeAuthorityChange(bindingTestCatalog(), canvas, proposal), domain.AuthorityCredentials)
	if !slices.Equal(row.Added, []string{"STRIPE_KEY", "incidents"}) || !slices.Equal(row.Removed, []string{grammar.RedactedPlaceholder}) {
		t.Fatalf("credentials: %+v", row)
	}
}

func TestCompareProposalMasksLabelsAndKeepsDottedKeysApart(t *testing.T) {
	label := "key sk" + "-ant-" + strings.Repeat("A", 30)
	before := &domain.Workflow{ID: "keys", Nodes: []domain.Node{
		{ID: "call", Type: "http", Config: map[string]any{"headers": map[string]any{"x": map[string]any{"y": "1"}}}},
		{ID: "old", Type: "noop", Label: label, Config: map[string]any{}},
	}}
	after := &domain.Workflow{ID: "keys", Nodes: []domain.Node{
		{ID: "call", Type: "http", Config: map[string]any{"headers": map[string]any{"x.y": "1"}}},
	}}
	changes, steps := CompareProposal(before, after)
	if !slices.Equal(steps.Changed, []string{"call"}) || len(changes.Entries) != 2 {
		t.Fatalf("a dotted key must not collide with nesting: %+v", changes.Entries)
	}
	paths := []string{}
	for _, field := range changes.Entries[0].Fields {
		paths = append(paths, field.Path)
	}
	if !slices.Equal(paths, []string{`config.headers.x.y`, `config.headers["x.y"]`}) {
		t.Fatalf("paths: %v", paths)
	}
	if removed := changes.Entries[1]; removed.Label != grammar.RedactedPlaceholder {
		t.Fatalf("a token-shaped label must be masked: %+v", removed)
	}
}

func TestCompareProposalMasksQuotedCredentialKeys(t *testing.T) {
	before := &domain.Workflow{ID: "quoted", Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{}}}}
	after := &domain.Workflow{ID: "quoted", Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
		"auth.token": "plain-but-secret", "body": map[string]any{"api_key": map[string]any{"value": "nested"}},
	}}}}
	changes, _ := CompareProposal(before, after)
	for _, field := range changes.Entries[0].Fields {
		if !field.Masked || field.After != grammar.RedactedPlaceholder {
			t.Errorf("%s must be masked: %+v", field.Path, field)
		}
	}
}
