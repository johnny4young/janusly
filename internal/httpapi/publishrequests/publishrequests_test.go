package publishrequests

import (
	"testing"

	"github.com/johnny4young/janusly/internal/domain"
)

func TestEffectsSeparatesOutputsFromStepLiterallyNamedOutputs(t *testing.T) {
	wf := &domain.Workflow{
		ID: "wf-1",
		Nodes: []domain.Node{
			{ID: "/outputs", Type: "http", Config: map[string]any{"url": "https://api.example.com/hook", "method": "POST"}},
			{ID: "pure", Type: "noop", Config: map[string]any{}},
		},
		Outputs: map[string]string{
			"secretOut": "{{secret.stripe_key}}",
		},
	}
	got := effects(wf)
	var sawStep, sawOutputs bool
	for _, entry := range got {
		switch entry["kind"] {
		case "step":
			if entry["nodeId"] == "/outputs" {
				sawStep = true
				if entry["writes"] != true {
					t.Fatalf("POST http step should mark writes=true: %+v", entry)
				}
			}
		case "outputs":
			sawOutputs = true
			if entry["nodeId"] != "" {
				t.Fatalf("outputs entry must carry empty nodeId: %+v", entry)
			}
		}
	}
	if !sawStep || !sawOutputs {
		t.Fatalf("expected both step(/outputs) and outputs entries, got %+v", got)
	}
}

// A pure step named like the outputs sentinel must not become an outbound
// step just because the workflow's outputs reach out.
func TestEffectsDoesNotInventAStepForAPureNodeNamedOutputs(t *testing.T) {
	wf := &domain.Workflow{
		ID:      "wf-1",
		Nodes:   []domain.Node{{ID: "/outputs", Type: "noop", Config: map[string]any{}}},
		Outputs: map[string]string{"secretOut": "{{secret.stripe_key}}"},
	}
	sawOutputs := false
	for _, entry := range effects(wf) {
		if entry["kind"] == "step" {
			t.Fatalf("a pure /outputs node must not be listed as a step: %+v", entry)
		}
		if entry["kind"] == "outputs" {
			sawOutputs = true
		}
	}
	if !sawOutputs {
		t.Fatal("expected an outputs effect entry for {{secret.stripe_key}}")
	}
}

func TestDocumentNormalizesMissingNodesAndEdges(t *testing.T) {
	doc := document([]byte(`{"id":"wf-1","nodes":null}`))
	if nodes, ok := doc["nodes"].([]any); !ok || len(nodes) != 0 {
		t.Fatalf("nodes not normalized: %+v", doc["nodes"])
	}
	if edges, ok := doc["edges"].([]any); !ok || len(edges) != 0 {
		t.Fatalf("edges not normalized: %+v", doc["edges"])
	}
}
