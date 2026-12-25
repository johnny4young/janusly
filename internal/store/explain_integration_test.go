//go:build integration

// The executable EXPLAIN sweep over the hot queries. With
// enable_seqscan forced off, a Seq Scan surviving in the plan over a
// WATCHED (grows-with-usage) table means no index CAN serve the
// predicate — a missing index, not a cost-based choice. Runs against the
// live schema regardless of row counts.
package store

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"
)

// watchedTables grow with usage; a plan that can only seq-scan them is a
// finding. Catalog-sized tables (orgs, org_configs, snippets…) are exempt.
var watchedTables = map[string]bool{
	"runs": true, "run_nodes": true, "run_events": true,
	"dead_letters": true, "recovery_items": true, "recovery_item_children": true,
	"workflow_versions": true, "workflows": true,
	"scim_user_state": true, "scim_user_groups": true, "scim_group_role_mappings": true,
	"eval_examples": true, "usage_events": true, "audit_logs": true,
	"trigger_events": true, "trigger_resource_dedupes": true, "schedule_entries": true, "run_start_idempotency": true,
	"rate_limit_windows": true, "sso_state_nonces": true, "auto_healing_runs": true,
	"tool_approval_requests": true, "stored_objects": true,
}

type explainCase struct {
	name string
	sql  string
	args []any
}

func TestHotQueryPlansAreIndexServed(t *testing.T) {
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	ctx := context.Background()
	pool, err := pgxpool.New(ctx, dsn)
	if err != nil {
		t.Fatalf("pool: %v", err)
	}
	defer pool.Close()

	now := "2026-08-01T00:00:00Z"
	cases := []explainCase{
		// The count semantics: runs joined through version rows.
		{"listWorkflowRows", listWorkflowRows, []any{"org-x", now, "id-x", "[]", nil, nil, int32(50)}},
		{"listDeletedWorkflowRows", listDeletedWorkflowRows, []any{"org-x", now, "id-x", int32(50)}},
		{"listRunSummaries", listRunSummaries, []any{"org-x", now, "id-x", nil, nil, int32(50)}},
		{"listDeadLetterSummaries", listDeadLetterSummaries, []any{"org-x", nil, nil, nil, nil, nil, int32(50)}},
		{"listDeadLetterSummariesPage", listDeadLetterSummaries, []any{"org-x", nil, nil, nil, now, "id-x", int32(50)}},
		{"listRunEvents", listRunEvents, []any{"run-x", now, "id-x", int32(200)}},
		{"queryWorkflowHealthSignals", queryWorkflowHealthSignals, []any{"org-x", "wf-x", now, nil, nil}},
		{"findOpenRecoveryItemForDebounce", findOpenRecoveryItemForDebounce, []any{"org-x", "wf-x", "sig-x", now}},
		{"getScimUserState", getScimUserState, []any{"dir-x", "user-x"}},
		{"findScimGroupRoleMappingByGroup", findScimGroupRoleMappingByGroup, []any{"org-x", "dir-x", "group-x"}},
		{"listScimUserGroupIDs", listScimUserGroupIDs, []any{"org-x", "dir-x", "user-x"}},
		{"listActiveScimUserState", listActiveScimUserState, []any{"org-x", "dir-x", int32(5001)}},
		{"listScheduleFireHistory", listScheduleFireHistory, []any{"wf-x", "org-x", now}},
		{"listFailedRunNodeSamples", listFailedRunNodeSamples, []any{"org-x", now}},
		// The per-node AI budget gate, the DLQ counters, the healing anti-join,
		// audit lookups by target, the run list filtered by workflow, the
		// validating-run poll, the hourly expiry deletes, and the retention
		// org scan: each has an index shaped for it.
		{"sumWorkflowSpendThisMonth", sumWorkflowSpendThisMonth, []any{"org-x", "wf-x"}},
		{"countDeadLettersByStatus", countDeadLettersByStatus, []any{"org-x"}},
		{"listOpenDeadLettersForHealing", listOpenDeadLettersForHealing, []any{"org-x", now}},
		{"listAuditRowsForTargets", listAuditRowsForTargets, []any{"org-x", []string{"target-x"}, int32(500), int32(500)}},
		{"countAuditRowsForTargets", countAuditRowsForTargets, []any{"org-x", []string{"target-x"}}},
		{"listRunSummariesByWorkflow", listRunSummaries, []any{"org-x", now, "id-x", "wf-x", nil, int32(50)}},
		{"listValidatingAutoHealingRuns", listValidatingAutoHealingRuns, []any{}},
		{"cleanupExpiredRateWindows", cleanupExpiredRateWindows, []any{}},
		{"cleanupExpiredSsoNonces", cleanupExpiredSsoNonces, []any{}},
		{"listOrgsWithRetainableData", listOrgsWithRetainableData, []any{}},
		{"deleteExpiredRunEventsBatch", deleteExpiredRunEventsBatch, []any{"org-x", now, int32(100)}},
		{"deleteExpiredDeadLettersBatch", deleteExpiredDeadLettersBatch, []any{"org-x", now, int32(100)}},
		{"lockExpiredRunsBatch", lockExpiredRunsBatch, []any{"org-x", now, false, now, int32(100)}},
		{"deleteLockedRuns", deleteLockedRuns, []any{"org-x", []string{"run-x"}}},
		{"deleteExpiredOrphanTriggerEventsBatch", deleteExpiredOrphanTriggerEventsBatch, []any{"org-x", now, int32(100)}},
		{"lockDueStoredObjects", lockDueStoredObjects, []any{int32(100)}},
		{"claimStoredObjects", claimStoredObjects, []any{"local", "/x", []string{"id-x"}}},
		{"insertStoredObject", insertStoredObject, []any{"id-x", "org-x", nil, "local", "/x", "orgs/org-x/pdf/x", "run-x"}},
		{"sumUsageEventsForBilling", sumUsageEventsForBilling, []any{"org-x", now}},
		{"aggregateUsageBreakdownForBilling", aggregateUsageBreakdownForBilling, []any{"org-x", int32(1001), now, true, true, false, true, false, true}},
		{"listUsageCostModels", listUsageCostModels, []any{"org-x", now}},
		{"listUsageCostSteps", listUsageCostSteps, []any{"org-x", now, "model-x", int32(10000)}},
		{"listUsageCostRuns", listUsageCostRuns, []any{"org-x", []string{"run-x"}}},
		// A run investigation reads one workflow's recent runs, never the org's.
		{"getRunInvestigationContext", getRunInvestigationContext, []any{"org-x", "run-x"}},
		{"listRecentWorkflowSuccesses", listRecentWorkflowSuccesses, []any{"org-x", "wf-x", now, int32(200)}},
		{"listRecentStepOutcomes", listRecentStepOutcomes, []any{"org-x", "wf-x", now, now, int32(200), "node-x"}},
		// The needs-you inbox reads the organization's live tool approvals.
		{"listPendingToolApprovalsForOrg", listPendingToolApprovalsForOrg, []any{"org-x", "user-x"}},
		{"listPendingToolApprovalRequesters", listPendingToolApprovalRequesters, []any{"org-x", "run-x"}},
		{"listWorkflowTriggerEvents", listWorkflowTriggerEvents, []any{"org-x", "wf-x", int32(25)}},
		{"getTriggerResourceDedupe", getTriggerResourceDedupe, []any{"org-x", "wf-x", "node-x", "hash-x"}},
	}
	// Only queries whose predicate no other index can serve pin their index:
	// on the empty controlled keys the planner is indifferent between two
	// index-served plans, so a pin against a competing prefix index (org,
	// created_at) flips between runs. The seq-scan gate still covers those.
	requiredIndexes := map[string]string{
		"listFailedRunNodeSamples":      "run_nodes_failed_finished_idx",
		"listOpenDeadLettersForHealing": "auto_healing_runs_org_dlq_idx",
		"listValidatingAutoHealingRuns": "auto_healing_runs_validating_idx",
		"cleanupExpiredRateWindows":     "rate_limit_windows_expires_idx",
		"cleanupExpiredSsoNonces":       "sso_state_nonces_expires_idx",
	}

	for index, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			tx, err := pool.Begin(ctx)
			if err != nil {
				t.Fatalf("begin: %v", err)
			}
			defer func() { _ = tx.Rollback(ctx) }()
			if _, err := tx.Exec(ctx, "SET LOCAL enable_seqscan = off"); err != nil {
				t.Fatalf("seqscan off: %v", err)
			}
			if requiredIndexes[c.name] != "" {
				// The controlled tenant key intentionally has no rows. PostgreSQL may
				// therefore choose the equally index-served per-run nested-loop path
				// (`runs_org_*` + `run_nodes_run_node_idx`) and never expose whether
				// the global failed-row path is viable. Disable that alternative only
				// for the explicit index-capability probe; the ordinary hot-query gate
				// above still accepts whichever non-sequential production plan is
				// cheapest for current statistics.
				if _, err := tx.Exec(ctx, "SET LOCAL enable_nestloop = off"); err != nil {
					t.Fatalf("nested loop off: %v", err)
				}
			}
			stmt := fmt.Sprintf("explain_probe_%d", index)
			if _, err := tx.Exec(ctx, fmt.Sprintf("PREPARE %s AS %s", stmt, c.sql)); err != nil {
				t.Fatalf("prepare: %v", err)
			}
			// EXECUTE args cannot ride the extended protocol as binds —
			// inline the CONTROLLED dummy values as SQL literals.
			literals := ""
			for i, arg := range c.args {
				if i > 0 {
					literals += ","
				}
				switch value := arg.(type) {
				case nil:
					literals += "NULL"
				case string:
					literals += "'" + value + "'"
				case int32:
					literals += fmt.Sprintf("%d", value)
				case bool:
					literals += fmt.Sprintf("%t", value)
				case []string:
					quoted := make([]string, 0, len(value))
					for _, item := range value {
						quoted = append(quoted, "'"+item+"'")
					}
					literals += "ARRAY[" + strings.Join(quoted, ",") + "]::text[]"
				default:
					t.Fatalf("unsupported literal type %T", arg)
				}
			}
			var planJSON []byte
			execute := fmt.Sprintf("EXECUTE %s(%s)", stmt, literals)
			if len(c.args) == 0 {
				execute = "EXECUTE " + stmt
			}
			row := tx.QueryRow(ctx, "EXPLAIN (FORMAT JSON) "+execute)
			if err := row.Scan(&planJSON); err != nil {
				t.Fatalf("explain: %v", err)
			}
			var parsed []map[string]any
			if err := json.Unmarshal(planJSON, &parsed); err != nil {
				t.Fatalf("plan json: %v", err)
			}
			var offenders []string
			var indexes []string
			walkPlan(parsed[0]["Plan"].(map[string]any), func(node map[string]any) {
				if node["Node Type"] == "Seq Scan" {
					if rel, _ := node["Relation Name"].(string); watchedTables[rel] {
						offenders = append(offenders, rel)
					}
				}
				if name, _ := node["Index Name"].(string); name != "" {
					indexes = append(indexes, name)
				}
			})
			if len(offenders) > 0 {
				t.Fatalf("no index can serve %s over %v (seq scan survives enable_seqscan=off)", c.name, offenders)
			}
			if required := requiredIndexes[c.name]; required != "" && !slices.Contains(indexes, required) {
				t.Fatalf("%s did not use required index %s: %v", c.name, required, indexes)
			}
		})
	}
}

func walkPlan(node map[string]any, visit func(map[string]any)) {
	visit(node)
	if children, ok := node["Plans"].([]any); ok {
		for _, child := range children {
			walkPlan(child.(map[string]any), visit)
		}
	}
}
