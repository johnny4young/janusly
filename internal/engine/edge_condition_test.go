package engine

import (
	"errors"
	"testing"

	"github.com/johnny4young/janusly/internal/domain"
)

func TestInvalidEdgeConditionBlocksOnlyWhenNoOtherEdgeAllows(t *testing.T) {
	const invalid = `context.input.risk == "high" or context.input.country startsWith "V"`
	for _, tc := range []struct {
		name        string
		conditions  []string
		wantAllowed bool
		wantInvalid bool
	}{
		{"alone", []string{invalid}, false, true},
		{"before a false edge", []string{invalid, "false"}, false, true},
		{"after a false edge", []string{"false", invalid}, false, true},
		{"before a true edge", []string{invalid, "true"}, true, false},
		{"after an unconditional edge", []string{"", invalid}, true, false},
		{"malformed call", []string{`coalesce(context.input.risk, 'it's') === 'x'`}, false, true},
		{"stored inner quote", []string{`context.input.note == 'it's'`}, true, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			wf := &domain.Workflow{}
			for _, condition := range tc.conditions {
				wf.Edges = append(wf.Edges, domain.Edge{From: "a", To: "b", Condition: condition})
			}
			runContext := map[string]any{"input": map[string]any{"risk": "low", "country": "VE", "note": "it's"}}
			allowed, err := edgeAllowsRun(wf, "b", runContext, nil)
			_, isInvalid := errors.AsType[*invalidEdgeConditionError](err)
			if allowed != tc.wantAllowed || isInvalid != tc.wantInvalid || err != nil && !isInvalid {
				t.Fatalf("allowed=%v err=%v", allowed, err)
			}
		})
	}
}
