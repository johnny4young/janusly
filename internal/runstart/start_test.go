package runstart

import (
	"context"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
)

func TestServiceStartRejectsInvalidInput(t *testing.T) {
	if _, err := (Service{}).Start(context.Background(), Request{OrgID: "org-1", Workflow: &domain.Workflow{}}); err == nil {
		t.Fatal("expected error for nil engine/pool")
	}
	// With dependencies present, each missing request field must still refuse
	// before anything touches the engine or the pool.
	svc := Service{Engine: &engine.Engine{}, Pool: &pgxpool.Pool{}}
	for name, request := range map[string]Request{
		"no workflow": {OrgID: "org-1"},
		"no org":      {Workflow: &domain.Workflow{}},
	} {
		if _, err := svc.Start(context.Background(), request); err == nil {
			t.Fatalf("%s: expected an input error", name)
		}
	}
}

func TestRejectionErrorReturnsMessage(t *testing.T) {
	r := &Rejection{Code: CodeWorkflowPaused, Message: "Workflow is paused"}
	if r.Error() != "Workflow is paused" {
		t.Fatalf("unexpected error string: %q", r.Error())
	}
}
