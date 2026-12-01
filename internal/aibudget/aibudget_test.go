package aibudget

import "testing"

func TestCombineScopedEnforcesStricterOrgAndWorkflowLimits(t *testing.T) {
	orgOpen := CheckResult{Allowed: true, MonthlyUsdSpent: 2, MonthlyUsdLimit: new(100.0), Policy: "block", ResolvedScope: new("org")}
	orgBlocked := CheckResult{Allowed: false, MonthlyUsdSpent: 105, MonthlyUsdLimit: new(100.0), Policy: "block", WarningThresholdCrossed: true, ExceededAt: new("org"), ResolvedScope: new("org")}
	orgWarnExceeded := CheckResult{Allowed: true, MonthlyUsdSpent: 105, MonthlyUsdLimit: new(100.0), Policy: "warn", WarningThresholdCrossed: true, ExceededAt: new("org"), ResolvedScope: new("org")}
	orgWarnCrossed := CheckResult{Allowed: true, MonthlyUsdSpent: 85, MonthlyUsdLimit: new(100.0), Policy: "block", WarningThresholdCrossed: true, ResolvedScope: new("org")}

	wfOpen := CheckResult{Allowed: true, MonthlyUsdSpent: 1, MonthlyUsdLimit: new(500.0), Policy: "block", ResolvedScope: new("workflow")}
	wfBlocked := CheckResult{Allowed: false, MonthlyUsdSpent: 15, MonthlyUsdLimit: new(10.0), Policy: "block", WarningThresholdCrossed: true, ExceededAt: new("workflow"), ResolvedScope: new("workflow")}
	wfWarnExceeded := CheckResult{Allowed: true, MonthlyUsdSpent: 15, MonthlyUsdLimit: new(10.0), Policy: "warn", WarningThresholdCrossed: true, ExceededAt: new("workflow"), ResolvedScope: new("workflow")}

	cases := []struct {
		name        string
		org         CheckResult
		wf          CheckResult
		wantAllowed bool
		wantScope   string
	}{
		{"workflow_blocks_before_org", orgOpen, wfBlocked, false, "workflow"},
		{"org_block_cannot_be_bypassed_by_workflow_override", orgBlocked, wfOpen, false, "org"},
		{"org_block_beats_workflow_warn", orgBlocked, wfWarnExceeded, false, "org"},
		{"workflow_warn_exceeded_surfaces_before_open_org", orgOpen, wfWarnExceeded, true, "workflow"},
		{"org_warn_exceeded_surfaces_when_wf_open", orgWarnExceeded, wfOpen, true, "org"},
		{"org_warning_threshold_surfaces_when_wf_under", orgWarnCrossed, wfOpen, true, "org"},
		{"both_under_returns_workflow_scope", orgOpen, wfOpen, true, "workflow"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := combineScoped(tc.org, tc.wf)
			if got.Allowed != tc.wantAllowed {
				t.Fatalf("allowed=%v want %v (%+v)", got.Allowed, tc.wantAllowed, got)
			}
			if got.ResolvedScope == nil || *got.ResolvedScope != tc.wantScope {
				t.Fatalf("scope=%v want %q (%+v)", got.ResolvedScope, tc.wantScope, got)
			}
		})
	}
}
