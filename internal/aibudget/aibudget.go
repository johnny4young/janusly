// AI cost governance, implements the contract's checkBudget/gateBudget:
// the monthly usage_events cost aggregate measured against the catalog's
// org budget (ai.budgetMonthlyUsd / ai.budgetWarnPercent /
// ai.budgetExceededPolicy). allowed=false ONLY when the policy is "block"
// AND recorded spend crossed the threshold; "warn" proceeds with a deduped
// warning audit. This is a pre-call guard over completed usage, not an atomic
// reservation: concurrent/in-flight requests may finish above the configured
// amount. Fail-soft everywhere: a broken spend query keeps the gate OPEN (the
// rate-limit posture) — cost governance must never become an outage.
// GateScoped also applies a workflow_budgets row when the caller names the
// workflow; Gate checks the org budget only.
package aibudget

import (
	"context"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/ai"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/orgconfig"

	"github.com/johnny4young/janusly/internal/store"
)

func init() {
	// Reference actions written by its raw audit() writers — outside the
	// typed catalog, admitted without touching the 147 pin.
	audit.RegisterRuntimeAction("billing.budget.exceeded")
	audit.RegisterRuntimeAction("billing.budget.warned")
}

// warnDedupWindow mirrors BUDGET_WARN_DEDUP_WINDOW_MS.
const warnDedupWindow = 24 * time.Hour

// CheckResult mirrors the contract's BudgetCheckResult.
type CheckResult struct {
	Allowed                 bool     `json:"allowed"`
	MonthlyUsdSpent         float64  `json:"monthlyUsdSpent"`
	MonthlyUsdLimit         *float64 `json:"monthlyUsdLimit"`
	Policy                  string   `json:"policy"`
	WarningPercent          float64  `json:"warningPercent"`
	WarningThresholdCrossed bool     `json:"warningThresholdCrossed"`
	ExceededAt              *string  `json:"exceededAt"`
	ResolvedScope           *string  `json:"resolvedScope"`
}

// Check resolves the org budget and measures this month's spend.
func Check(ctx context.Context, pool *pgxpool.Pool, orgID string) CheckResult {
	values := orgconfig.LoadValues(ctx, pool, orgID,
		"ai.budgetMonthlyUsd", "ai.budgetExceededPolicy", "ai.budgetWarnPercent")
	limit, _ := values["ai.budgetMonthlyUsd"].(float64)
	policy, _ := values["ai.budgetExceededPolicy"].(string)
	warnPercent, _ := values["ai.budgetWarnPercent"].(float64)
	if policy == "" {
		policy = "warn"
	}
	if warnPercent <= 0 {
		warnPercent = 80
	}
	if limit <= 0 {
		// No budget configured: the gate is a no-op.
		return CheckResult{Allowed: true, Policy: policy, WarningPercent: warnPercent}
	}

	spent := 0.0
	var summed *float64
	err := pool.QueryRow(ctx, `SELECT sum((metadata->>'costUsd')::double precision)
		FROM usage_events
		WHERE org_id = $1 AND metric = 'llm.completion'
		  AND created_at >= date_trunc('month', now())
		  AND jsonb_typeof(metadata->'costUsd') = 'number'`, orgID).Scan(&summed)
	if err == nil && summed != nil {
		spent = *summed
	}
	// A failed sum keeps the gate OPEN (fail-soft): spent stays 0.

	scope := "org"
	result := CheckResult{
		MonthlyUsdSpent: spent, MonthlyUsdLimit: &limit,
		Policy: policy, WarningPercent: warnPercent,
		WarningThresholdCrossed: spent >= limit*warnPercent/100,
		ResolvedScope:           &scope,
	}
	exceeded := spent >= limit
	result.Allowed = policy != "block" || !exceeded
	if exceeded {
		result.ExceededAt = &scope
	}
	return result
}

// combineScoped resolves the stricter outcome between the org ceiling and a
// workflow override. A workflow budget may block before the org limit, but it
// can never relax an exceeded org block ceiling.
func combineScoped(org, wf CheckResult) CheckResult {
	switch {
	case !wf.Allowed:
		return wf
	case !org.Allowed:
		return org
	case wf.ExceededAt != nil:
		return wf
	case org.ExceededAt != nil:
		return org
	case wf.WarningThresholdCrossed:
		return wf
	case org.WarningThresholdCrossed:
		return org
	default:
		return wf
	}
}

// CheckScoped resolves the composite budget: both the workflow override (when
// configured) and the org ceiling are evaluated, and the stricter limit wins so
// a generous workflow override cannot bypass an exceeded org block ceiling.
func CheckScoped(ctx context.Context, pool *pgxpool.Pool, orgID, workflowID string) CheckResult {
	orgResult := Check(ctx, pool, orgID)
	if workflowID == "" {
		return orgResult
	}
	row, err := store.New(pool).GetWorkflowBudget(ctx, store.GetWorkflowBudgetParams{
		OrgID: orgID, WorkflowID: workflowID,
	})
	if err != nil || row.MonthlyUsd <= 0 {
		return orgResult
	}
	limit := row.MonthlyUsd
	policy := row.Policy
	if policy != "block" {
		policy = "warn"
	}
	warnPercent := float64(row.WarnPercent)
	if warnPercent <= 0 {
		warnPercent = 80
	}
	spent := 0.0
	// A no-rows sum is SQL NULL: the scan errs and spend stays 0.
	if summed, err := store.New(pool).SumWorkflowSpendThisMonth(ctx, store.SumWorkflowSpendThisMonthParams{
		OrgID: orgID, WorkflowID: workflowID,
	}); err == nil {
		spent = summed
	}
	scope := "workflow"
	wfResult := CheckResult{
		MonthlyUsdSpent: spent, MonthlyUsdLimit: &limit,
		Policy: policy, WarningPercent: warnPercent,
		WarningThresholdCrossed: spent >= limit*warnPercent/100,
		ResolvedScope:           &scope,
	}
	exceeded := spent >= limit
	wfResult.Allowed = policy != "block" || !exceeded
	if exceeded {
		wfResult.ExceededAt = &scope
	}
	return combineScoped(orgResult, wfResult)
}

// Gate runs the org-scoped budget chokepoint and writes matching audit rows.
func Gate(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, orgID, userID, action string) CheckResult {
	return GateScoped(ctx, pool, writer, orgID, "", userID, action)
}

// GateScoped runs the composite org+workflow chokepoint and writes matching
// audit rows: EVERY block audits billing.budget.exceeded, and a crossed warning
// audits billing.budget.warned at most once per 24h per org.
func GateScoped(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, orgID, workflowID, userID, action string) CheckResult {
	result := CheckScoped(ctx, pool, orgID, workflowID)
	if !result.Allowed {
		writer.WriteAs(ctx, pool, orgID, userID, "billing.budget.exceeded", audit.Options{
			TargetType: "ai", Metadata: map[string]any{
				"scope": result.ResolvedScope, "exceededAt": result.ExceededAt,
				"monthlyUsdSpent": result.MonthlyUsdSpent, "monthlyUsdLimit": result.MonthlyUsdLimit,
				"policy": result.Policy, "action": action,
			},
		})
		return result
	}
	if result.WarningThresholdCrossed && result.MonthlyUsdLimit != nil {
		var recent int
		err := pool.QueryRow(ctx, `SELECT count(*) FROM audit_logs
			WHERE org_id = $1 AND action = 'billing.budget.warned' AND created_at >= $2`,
			orgID, time.Now().UTC().Add(-warnDedupWindow)).Scan(&recent)
		if err == nil && recent == 0 {
			writer.WriteAs(ctx, pool, orgID, userID, "billing.budget.warned", audit.Options{
				TargetType: "ai", Metadata: map[string]any{
					"scope": result.ResolvedScope, "monthlyUsdSpent": result.MonthlyUsdSpent,
					"monthlyUsdLimit": result.MonthlyUsdLimit, "warningPercent": result.WarningPercent,
					"policy": result.Policy, "action": action,
				},
			})
		}
	}
	return result
}

// GuardedGenerateText is the canonical composition every AI surface uses:
// the gate runs FIRST, and a blocked call never touches the SDK — it
// degrades straight to the fallback contract with aiError
// "budget_blocked".
func GuardedGenerateText(ctx context.Context, pool *pgxpool.Pool, writer audit.Writer, client ai.Client,
	userID, action string, input ai.GenerateTextInput) (*ai.GenerateTextResult, *ai.AIError) {
	gate := GateScoped(ctx, pool, writer, input.Context.OrgID, input.Context.WorkflowID, userID, action)
	if !gate.Allowed {
		return nil, &ai.AIError{Class: "budget_blocked", Message: "monthly AI budget exceeded", BeforeEgress: true}
	}
	return client.GenerateText(ctx, input)
}
