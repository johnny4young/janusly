package workflowreadiness

import (
	"testing"

	"github.com/johnny4young/janusly/internal/domain"
)

func TestCredentialNameFromConfig(t *testing.T) {
	if got := credentialNameFromConfig(map[string]any{"credential": "stripe_prod"}); got != "stripe_prod" {
		t.Fatalf("direct credential = %q", got)
	}
	if got := credentialNameFromConfig(map[string]any{"input": map[string]any{"credential": "gh_token"}}); got != "gh_token" {
		t.Fatalf("nested credential = %q", got)
	}
	if got := credentialNameFromConfig(map[string]any{"url": "https://example.com"}); got != "" {
		t.Fatalf("absent credential = %q", got)
	}
}

func TestMergeEscalatesStatusToStrictestSeverity(t *testing.T) {
	base := domain.ReadinessResult{Status: "pass"}
	warned := merge(base, []domain.ReadinessIssue{{Code: "w1", Severity: "warn"}})
	if warned.Status != "warn" || len(warned.Issues) != 1 {
		t.Fatalf("expected warn escalation, got %+v", warned)
	}
	failed := merge(warned, []domain.ReadinessIssue{{Code: "f1", Severity: "fail"}})
	if failed.Status != "fail" || len(failed.Issues) != 2 {
		t.Fatalf("expected fail escalation, got %+v", failed)
	}
	stillFailed := merge(failed, []domain.ReadinessIssue{{Code: "w2", Severity: "warn"}})
	if stillFailed.Status != "fail" {
		t.Fatalf("warn must not downgrade fail: %+v", stillFailed)
	}
}

func TestOptionsRespectsEvalCoverageEnv(t *testing.T) {
	t.Setenv("JANUSLY_REQUIRE_EVAL_COVERAGE", "true")
	opts := Options()
	if !opts.RequireEvalCoverage {
		t.Fatal("expected RequireEvalCoverage=true")
	}
	if opts.IsWriteSideTool == nil || opts.IsExternalTool == nil {
		t.Fatal("expected registry classifiers wired")
	}
	t.Setenv("JANUSLY_REQUIRE_EVAL_COVERAGE", "")
	if Options().RequireEvalCoverage {
		t.Fatal("expected RequireEvalCoverage=false by default")
	}
}
