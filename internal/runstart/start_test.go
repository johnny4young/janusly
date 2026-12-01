package runstart

import (
	"context"
	"testing"

	"github.com/johnny4young/janusly/internal/domain"
)

func TestServiceStartRejectsInvalidInput(t *testing.T) {
	svc := Service{}
	if _, err := svc.Start(context.Background(), Request{}); err == nil {
		t.Fatal("expected error for nil engine/pool/workflow")
	}
	if _, err := svc.Start(context.Background(), Request{OrgID: "org-1", Workflow: &domain.Workflow{}}); err == nil {
		t.Fatal("expected error for nil engine/pool")
	}
}

func TestRejectionErrorReturnsMessage(t *testing.T) {
	r := &Rejection{Code: CodeWorkflowPaused, Message: "Workflow is paused"}
	if r.Error() != "Workflow is paused" {
		t.Fatalf("unexpected error string: %q", r.Error())
	}
}
