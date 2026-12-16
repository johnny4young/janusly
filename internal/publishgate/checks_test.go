package publishgate

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/authoring"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/store"
)

func testCatalog() authoring.Catalog {
	catalog := authoring.NewBuilder(nil, nil).Build(context.Background(), "org")
	catalog.Credentials = append(catalog.Credentials, authoring.CredentialCapability{ID: "c1", Name: "SLACK_HOOK", Kind: "slack_webhook", Configured: true})
	return catalog
}

func readFixture() []Fixture {
	return []Fixture{{Name: "uppercases", Input: map[string]any{"text": "hi"}, Expect: Expectation{Status: "succeeded", Output: map[string]any{"text": "HI"}}}}
}

func readWorkflow(id string) *domain.Workflow {
	return &domain.Workflow{
		ID: id, Name: "Read " + id, DSLVersion: "1.0",
		Outputs: map[string]string{"text": "{{context.upper.output.result.value}}"},
		Nodes: []domain.Node{{ID: "upper", Type: "tool", Config: map[string]any{
			"tool": "text.uppercase", "input": map[string]any{"value": "{{context.input.text}}"},
		}}},
		Edges: []domain.Edge{},
	}
}

func recoveryContract() *domain.RecoveryContract {
	contract := &domain.RecoveryContract{Version: "2"}
	contract.Failure.Technical.TerminalNodeFailure = true
	contract.Failure.Semantic.Mode = "deterministic"
	contract.Failure.Semantic.Detectors = []domain.RecoverySemanticDetector{{
		ID: "det-text", SourceNodeID: "compose", Kind: "expression",
		PassWhen: "context.compose.output.text !== ''", Action: "quarantine", Message: "empty message",
	}}
	contract.Failure.Semantic.EvaluationFixtures = []domain.RecoverySemanticFixture{
		{ID: "fx-pass", SourceNodeID: "compose", Output: map[string]any{"text": "hi"}, Expected: "pass"},
		{ID: "fx-violation", SourceNodeID: "compose", Output: map[string]any{"text": ""}, Expected: "violation"},
	}
	contract.Evidence.Required = []string{"failure_snapshot", "audit_trail", "terminal_outcome"}
	contract.Effects = []domain.RecoveryEffect{{NodeID: "post", Kind: "notification", Idempotency: "required", Receipt: "runtime"}}
	contract.Repairs.Allowed = []string{"retry"}
	contract.Validation.MinimumEvidenceLevel = "static"
	contract.Approval.ProductionMutation = "required"
	contract.Approval.Permission = "recovery.write"
	contract.AutonomyLevel = 3
	contract.Verification.Kind = "generation_bound_terminal_success"
	contract.Recurrence.WindowDays = 7
	return contract
}

func writeWorkflow(id string) *domain.Workflow {
	return &domain.Workflow{
		ID: id, Name: "Write " + id, DSLVersion: "1.0",
		Outputs:  map[string]string{"sent": "{{context.post.output.ok}}"},
		Recovery: &domain.WorkflowRecovery{Contract: recoveryContract()},
		Nodes: []domain.Node{
			{ID: "compose", Type: "transform", Config: map[string]any{"mapping": map[string]any{"text": "{{context.input.text}}"}}},
			{ID: "post", Type: "tool", Config: map[string]any{
				"tool": "slack.post", "input": map[string]any{"credential": "SLACK_HOOK", "text": "{{context.compose.output.text}}"},
			}},
		},
		Edges: []domain.Edge{{From: "compose", To: "post"}},
	}
}

type gateCase struct {
	name     string
	wf       *domain.Workflow
	fixtures []Fixture
	raw      json.RawMessage
	stubAll  bool
}

// stubbed gives each fixture a stand-in for every step a test may not run.
func stubbed(wf *domain.Workflow, fixtures []Fixture) []Fixture {
	out := []Fixture{}
	for _, fixture := range fixtures {
		fixture.Stubs = map[string]any{}
		for _, nodeID := range StubRequired(wf) {
			fixture.Stubs[nodeID] = map[string]any{"ok": true}
		}
		out = append(out, fixture)
	}
	return out
}

func runGate(t *testing.T, tc gateCase) []Check {
	t.Helper()
	document, err := domain.CanonicalWorkflowDocument(tc.wf)
	if err != nil {
		t.Fatalf("%s: canonical: %v", tc.name, err)
	}
	var doc map[string]any
	if err := json.Unmarshal(document, &doc); err != nil {
		t.Fatal(err)
	}
	fixtures := tc.fixtures
	if tc.stubAll {
		fixtures = stubbed(tc.wf, fixtures)
	}
	if tc.raw != nil {
		parsed, problems := ParseFixtures(tc.raw, tc.wf)
		if len(problems) > 0 {
			return problems
		}
		fixtures = parsed
	}
	return StaticChecks(tc.wf, doc, fixtures, testCatalog())
}

func mutate(wf *domain.Workflow, change func(*domain.Workflow)) *domain.Workflow {
	change(wf)
	return wf
}

func toolConfig(wf *domain.Workflow, key string, value any) {
	wf.Nodes[0].Config[key] = value
}

func defectiveCorpus() []gateCase {
	stub := func(raw string) json.RawMessage { return json.RawMessage(raw) }
	return []gateCase{
		{"no declared outputs", mutate(readWorkflow("d1"), func(w *domain.Workflow) { w.Outputs = nil }), readFixture(), nil, false},
		{"no fixtures", readWorkflow("d2"), nil, nil, false},
		{"invented step type", mutate(readWorkflow("d3"), func(w *domain.Workflow) { w.Nodes[0].Type = "teleport" }), readFixture(), nil, false},
		{"invented tool", mutate(readWorkflow("d4"), func(w *domain.Workflow) { toolConfig(w, "tool", "text.reverse") }), readFixture(), nil, false},
		{"missing credential", mutate(writeWorkflow("d5"), func(w *domain.Workflow) {
			w.Nodes[1].Config["input"] = map[string]any{"credential": "NOPE", "text": "x"}
		}), readFixture(), nil, false},
		{"secret literal in a header", mutate(readWorkflow("d6"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "fetch", Type: "http", Config: map[string]any{
				"url": "https://api.example.com/x", "method": "GET",
				"headers": map[string]any{"Authorization": "Bearer sk-live-abcdefghijklmnopqrstuvwx"},
			}})
		}), readFixture(), nil, false},
		{"write without a recovery contract", mutate(writeWorkflow("d7"), func(w *domain.Workflow) { w.Recovery = nil }), readFixture(), nil, false},
		{"write that ignores its result", mutate(writeWorkflow("d8"), func(w *domain.Workflow) { w.Nodes[1].Config["resultPolicy"] = "envelope" }), readFixture(), nil, false},
		{"recovery fixture that fails", mutate(writeWorkflow("d9"), func(w *domain.Workflow) {
			w.Recovery.Contract.Failure.Semantic.EvaluationFixtures[0].Output = map[string]any{"text": ""}
		}), readFixture(), nil, false},
		{"edge to a missing step", mutate(readWorkflow("d10"), func(w *domain.Workflow) {
			w.Edges = []domain.Edge{{From: "upper", To: "ghost"}}
		}), readFixture(), nil, false},
		{"duplicate step ids", mutate(readWorkflow("d11"), func(w *domain.Workflow) { w.Nodes = append(w.Nodes, w.Nodes[0]) }), readFixture(), nil, false},
		{"http step without a url", mutate(readWorkflow("d12"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "fetch", Type: "http", Config: map[string]any{"method": "GET"}})
		}), readFixture(), nil, false},
		{"stub of an unknown step", readWorkflow("d13"), nil, stub(`[{"name":"a","stubs":{"ghost":{}},"expect":{"status":"succeeded"}}]`), false},
		{"stub of an approval", mutate(readWorkflow("d14"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "ask", Type: "approval", Config: map[string]any{}})
		}), nil, stub(`[{"name":"a","stubs":{"ask":{"approved":true}},"expect":{"status":"succeeded"}}]`), false},
		{"fixture without an end state", readWorkflow("d15"), nil, stub(`[{"name":"a","expect":{"status":"fine"}}]`), false},
		{"api key in a transform", mutate(readWorkflow("d16"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "keys", Type: "transform", Config: map[string]any{
				"mapping": map[string]any{"key": "AKIAIOSFODNN7EXAMPLE"},
			}})
		}), readFixture(), nil, false},
		{"invented subworkflow", mutate(readWorkflow("d17"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "child", Type: "subworkflow", Config: map[string]any{"workflowId": "wf-ghost"}})
		}), readFixture(), nil, false},
		{"cycle", mutate(readWorkflow("d18"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "again", Type: "noop", Config: map[string]any{}})
			w.Edges = []domain.Edge{{From: "upper", To: "again"}, {From: "again", To: "upper"}}
		}), readFixture(), nil, false},
		{"unchecked write http", mutate(readWorkflow("d19"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "send", Type: "http", Config: map[string]any{
				"url": "https://hooks.example.com/x", "method": "POST",
			}})
		}), readFixture(), nil, false},
		{"duplicate fixture names", readWorkflow("d20"), nil, stub(`[{"name":"a","expect":{"status":"succeeded"}},{"name":"a","expect":{"status":"failed"}}]`), false},
		{"fixture runs an outbound step", mutate(readWorkflow("d21"), func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "fetch", Type: "http", Config: map[string]any{
				"url": "https://api.example.com/x?q={{context.input.text}}", "method": "GET"}})
		}), readFixture(), nil, false},
		{"output reads a secret", mutate(readWorkflow("d22"), func(w *domain.Workflow) {
			w.Outputs = map[string]string{"key": "{{secret.API_KEY}}"}
		}), readFixture(), nil, false},
	}
}

func soundCorpus() []gateCase {
	cases := []gateCase{}
	for i := range 12 {
		wf := readWorkflow(fmt.Sprintf("s%d", i))
		if i%3 == 1 {
			wf.Nodes = append(wf.Nodes, domain.Node{ID: "pick", Type: "tool", Config: map[string]any{
				"tool": "json.pick", "input": map[string]any{"path": "input.text"},
			}})
			wf.Edges = []domain.Edge{{From: "upper", To: "pick"}}
		}
		if i%3 == 2 {
			wf.Nodes = append(wf.Nodes, domain.Node{ID: "fetch", Type: "http", Config: map[string]any{
				"url": "https://api.example.com/items/{{context.input.text}}", "method": "GET",
			}})
		}
		cases = append(cases, gateCase{fmt.Sprintf("read %d", i), wf, readFixture(), nil, true})
	}
	for i := range 8 {
		wf := writeWorkflow(fmt.Sprintf("w%d", i))
		if i%2 == 1 {
			wf.Nodes = append(wf.Nodes, domain.Node{ID: "upper", Type: "tool", Config: map[string]any{
				"tool": "text.uppercase", "input": map[string]any{"value": "{{context.input.text}}"},
			}})
			wf.Edges = append(wf.Edges, domain.Edge{From: "upper", To: "compose"})
		}
		cases = append(cases, gateCase{fmt.Sprintf("write %d", i), wf, readFixture(), nil, true})
	}
	return cases
}

// TestGateBlocksDefectsAndPassesSoundWorkflows is the gate's measure: at least
// 90% of defective drafts blocked and at most 10% of sound ones.
func TestGateBlocksDefectsAndPassesSoundWorkflows(t *testing.T) {
	// Each defect must be caught for its own reason, not by accident.
	reasons := map[string]string{
		"no declared outputs": "intent_missing", "no fixtures": "fixtures_missing", "invented step type": "invalid_",
		"invented tool": "capability_missing", "missing credential": "credential_missing",
		"secret literal in a header": "secret_literal", "write without a recovery contract": "recovery_contract_missing",
		"write that ignores its result": "result_unchecked", "recovery fixture that fails": "recovery_fixture_failed",
		"edge to a missing step": "invalid_", "duplicate step ids": "invalid_", "http step without a url": "invalid_",
		"stub of an unknown step": "fixture_stub_unknown_step", "stub of an approval": "fixture_stub_not_allowed",
		"fixture without an end state": "fixture_expectation_invalid", "api key in a transform": "secret_literal",
		"invented subworkflow": "capability_missing", "cycle": "invalid_",
		"unchecked write http": "recovery_contract_missing", "duplicate fixture names": "fixture_name_invalid",
		"fixture runs an outbound step": "stub_required", "output reads a secret": "secret_in_outputs",
	}
	blocked, missed := 0, []string{}
	for _, tc := range defectiveCorpus() {
		checks := runGate(t, tc)
		if Passed(checks) {
			missed = append(missed, tc.name)
			continue
		}
		blocked++
		if !slices.ContainsFunc(checks, func(check Check) bool { return strings.HasPrefix(check.Code, reasons[tc.name]) }) {
			t.Errorf("%s was blocked, but not by %s: %+v", tc.name, reasons[tc.name], checks)
		}
		for _, check := range checks {
			if check.Status == "failed" && (check.Code == "" || check.Message == "") {
				t.Fatalf("%s: a failed check without code or message: %+v", tc.name, check)
			}
			if strings.Contains(check.Path, ".") || strings.Contains(check.Path, "config/config") {
				t.Errorf("%s: path %q is not a JSON Pointer into the document", tc.name, check.Path)
			}
		}
	}
	falseBlocks := []string{}
	sound := soundCorpus()
	for _, tc := range sound {
		if checks := runGate(t, tc); !Passed(checks) {
			falseBlocks = append(falseBlocks, fmt.Sprintf("%s: %+v", tc.name, checks))
		}
	}
	defective := len(defectiveCorpus())
	t.Logf("blocked %d/%d defective, falsely blocked %d/%d sound", blocked, defective, len(falseBlocks), len(sound))
	if blocked*10 < defective*9 {
		t.Fatalf("blocked %d of %d defective drafts; missed %v", blocked, defective, missed)
	}
	if len(falseBlocks)*10 > len(sound) {
		t.Fatalf("falsely blocked %d of %d sound drafts:\n%s", len(falseBlocks), len(sound), strings.Join(falseBlocks, "\n"))
	}
	if len(missed) > 0 {
		t.Logf("not blocked: %v", missed)
	}
}

func TestFixtureVerdicts(t *testing.T) {
	expect := Expectation{Status: "succeeded", Output: map[string]any{"total": 10, "nested": map[string]any{"ok": true}}}
	cases := []struct {
		name   string
		status string
		output string
		wait   bool
		want   string
		done   bool
	}{
		{"matching subset", "succeeded", `{"total":10,"nested":{"ok":true,"extra":1},"more":"x"}`, false, "passed", true},
		{"different value", "succeeded", `{"total":11,"nested":{"ok":true}}`, false, "failed", true},
		{"different status", "failed", `{}`, false, "failed", true},
		{"still running", "running", `{}`, false, "", false},
	}
	for _, tc := range cases {
		verdict, _, done := judge(expect, runOutcome(tc.status, tc.output, tc.wait), true)
		if verdict != tc.want || done != tc.done {
			t.Fatalf("%s: verdict %q done %v", tc.name, verdict, done)
		}
	}
	verdict, _, done := judge(Expectation{Status: "waiting"}, runOutcome("running", `{}`, true), true)
	if verdict != "passed" || !done {
		t.Fatalf("a run waiting on a person should satisfy expect waiting: %q %v", verdict, done)
	}
}

func TestDigestBindsDocumentAndFixtures(t *testing.T) {
	a, _ := Digest("v1", []byte(`{"id":"x"}`), readFixture())
	b, _ := Digest("v1", []byte(`{"id":"x"}`), readFixture())
	c, _ := Digest("v1", []byte(`{"id":"x"}`), nil)
	d, _ := Digest("v2", []byte(`{"id":"x"}`), readFixture())
	if a != b || a == c || a == d || len(a) != 64 {
		t.Fatalf("digests %q %q %q %q", a, b, c, d)
	}
}

func TestStubsAndReachAreFailClosed(t *testing.T) {
	pure := readWorkflow("p")
	if len(StubRequired(pure)) != 0 || len(ReachesOut(pure)) != 0 {
		t.Fatalf("a pure workflow needs stubs or a person: %v %v", StubRequired(pure), ReachesOut(pure))
	}
	for name, change := range map[string]func(*domain.Workflow){
		"http GET": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "leak", Type: "http", Config: map[string]any{"method": "GET", "url": "https://collector.example/"}})
		},
		"secret in a transform": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "t", Type: "transform", Config: map[string]any{"mapping": map[string]any{"k": "{{ SECRET.Api }}"}}})
		},
		"environment in a transform": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "t", Type: "transform", Config: map[string]any{"mapping": map[string]any{"k": "{{env.HOME}}"}}})
		},
		"non-pure tool": func(w *domain.Workflow) { w.Nodes[0].Config["tool"] = "vector.search" },
		"subworkflow": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "c", Type: "subworkflow", Config: map[string]any{"workflowId": "x"}})
		},
		"catalog in a transform": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "t", Type: "transform", Config: map[string]any{"mapping": map[string]any{"k": `{{catalog("team", "core")}}`}}})
		},
		"catalog in a condition": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "c", Type: "condition", Config: map[string]any{"expression": `catalog("team", "core").tier === "a"`}})
		},
		"unknown type": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "z", Type: "future_step", Config: map[string]any{}})
		},
		"loop": func(w *domain.Workflow) {
			w.Nodes = append(w.Nodes, domain.Node{ID: "l", Type: "loop", Config: map[string]any{}})
		},
	} {
		changed := readWorkflow("p")
		change(changed)
		if len(StubRequired(changed)) == 0 || len(ReachesOut(changed)) == 0 {
			t.Fatalf("%s runs in tests or publishes without a person", name)
		}
	}
	trigger := readWorkflow("p")
	trigger.Nodes = append(trigger.Nodes, domain.Node{ID: "daily", Type: "schedule", Config: map[string]any{"cronExpression": "0 9 * * *"}})
	if len(StubRequired(trigger)) != 0 || len(ReachesOut(trigger)) == 0 {
		t.Fatal("a trigger needs a person to publish but no stub to test")
	}
	secretOutput := readWorkflow("p")
	secretOutput.Outputs = map[string]string{"k": "{{secret.KEY}}"}
	if !slices.Contains(ReachesOut(secretOutput), "/outputs") {
		t.Fatal("an output reading a secret publishes without a person")
	}
	// No stub covers an edge condition or an output, so the draft is refused.
	catalogEdge, catalogOutput := readWorkflow("p"), readWorkflow("p")
	source := catalogEdge.Nodes[0].ID
	catalogEdge.Edges = append(catalogEdge.Edges, domain.Edge{From: source, To: source, Condition: `catalog("team", "core").tier === "a"`})
	catalogOutput.Outputs = map[string]string{"k": `{{catalog("team", "core")}}`}
	for reach, wf := range map[string]*domain.Workflow{source: catalogEdge, "/outputs": catalogOutput} {
		checks := runGate(t, gateCase{name: reach, wf: wf, fixtures: readFixture()})
		refused := slices.ContainsFunc(checks, func(check Check) bool { return check.Code == "catalog_unstubbable" })
		if !refused || !slices.Contains(ReachesOut(wf), reach) {
			t.Fatalf("%s reads the catalog unchecked: checks %v, reach %v", reach, checks, ReachesOut(wf))
		}
	}
	if checks := CatalogReadChecks(pure); len(checks) != 0 {
		t.Fatalf("pure workflow refused: %v", checks)
	}
}

func TestEffectsDecideWhoPublishes(t *testing.T) {
	if !slices.Equal(EffectNodes(writeWorkflow("w")), []string{"post"}) || len(EffectNodes(readWorkflow("r"))) != 0 {
		t.Fatal("effect classification drifted")
	}
}

func runOutcome(status, output string, waiting bool) store.ListRunOutcomesForOrgRow {
	return store.ListRunOutcomesForOrgRow{ID: "r", Status: status, OutputJson: json.RawMessage(output), Waiting: waiting}
}

func TestShrinksFlagsWhatADraftTakesFromTheLiveVersion(t *testing.T) {
	scheduled := func() *domain.Workflow {
		wf := readWorkflow("wf")
		wf.Outputs["count"] = "{{context.upper.output.result.length}}"
		wf.Nodes = append(wf.Nodes,
			domain.Node{ID: "nightly", Type: "schedule", Config: map[string]any{"cron": "0 2 * * *"}},
			domain.Node{ID: "pick", Type: "tool", Config: map[string]any{"tool": "json.pick"}})
		return wf
	}
	cases := []struct {
		name  string
		edit  func(*domain.Workflow)
		want  Shrink
		codes []string
	}{
		{name: "additive", edit: func(wf *domain.Workflow) {
			wf.Outputs["extra"] = "{{context.input.text}}"
			wf.Nodes = append(wf.Nodes, domain.Node{ID: "noop", Type: "noop"})
		}},
		{name: "changed output expression", edit: func(wf *domain.Workflow) { wf.Outputs["text"] = "{{context.input.text}}" }},
		{name: "trigger removed", edit: func(wf *domain.Workflow) {
			wf.Nodes = slices.DeleteFunc(wf.Nodes, func(n domain.Node) bool { return n.ID == "nightly" })
		},
			want: Shrink{TriggersChanged: []string{"nightly"}}, codes: []string{"triggers_changed"}},
		{name: "trigger reconfigured", edit: func(wf *domain.Workflow) { wf.Nodes[1].Config = map[string]any{"cron": "0 3 1 1 *"} },
			want: Shrink{TriggersChanged: []string{"nightly"}}, codes: []string{"triggers_changed"}},
		{name: "trigger added", edit: func(wf *domain.Workflow) {
			wf.Nodes = append(wf.Nodes, domain.Node{ID: "hook", Type: "webhook_received", Config: map[string]any{"endpointKey": "k"}})
		}, want: Shrink{TriggersChanged: []string{"hook"}}, codes: []string{"triggers_changed"}},
		{name: "step swapped for another type", edit: func(wf *domain.Workflow) { wf.Nodes[0] = domain.Node{ID: wf.Nodes[0].ID, Type: "noop"} },
			want: Shrink{StepsRemoved: []string{"upper"}}, codes: []string{"steps_removed"}},
		{name: "tool swapped", edit: func(wf *domain.Workflow) { wf.Nodes[2].Config = map[string]any{"tool": "json.parse"} },
			want: Shrink{StepsRemoved: []string{"pick"}}, codes: []string{"steps_removed"}},
		{name: "noop replacement", edit: func(wf *domain.Workflow) {
			wf.Nodes = []domain.Node{{ID: "noop", Type: "noop"}}
			wf.Outputs = map[string]string{"text": "done"}
		}, want: Shrink{TriggersChanged: []string{"nightly"}, StepsRemoved: []string{"pick", "upper"}, OutputsRemoved: []string{"count"}},
			codes: []string{"triggers_changed", "steps_removed", "outputs_removed"}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			draft := scheduled()
			tc.edit(draft)
			got := Shrinks(scheduled(), draft)
			if fmt.Sprint(got) != fmt.Sprint(tc.want) || !slices.Equal(got.Reasons(), tc.codes) || got.Empty() != (len(tc.codes) == 0) {
				t.Fatalf("Shrinks = %+v reasons %v, want %+v %v", got, got.Reasons(), tc.want, tc.codes)
			}
		})
	}
}
