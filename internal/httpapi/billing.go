// Billing surfaces: SQL-aggregated usage reporting (exact flat summary +
// deterministic dimensional breakdown + CSV export) and budget surfaces.
package httpapi

import (
	"context"
	"fmt"
	"net/http"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/aibudget"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	usageWindowDays        = 30
	usageBreakdownGroupCap = 1000
	// The export reconciles invoices, so it holds far more groups than the
	// page: workflow x model x day passes 1,000 on an ordinary month.
	usageExportGroupCap      = 50_000
	billingUsageQueryTimeout = 30 * time.Second
)

var usageBreakdownDimensions = map[string]bool{
	"provider": true, "model": true, "mode": true, "day": true, "node": true, "workflow": true,
}

/* ------------------------------ aggregation ------------------------------ */

func breakdownRowDimValue(row store.AggregateUsageBreakdownForBillingRow, dim string) string {
	switch dim {
	case "provider":
		return row.Provider
	case "model":
		return row.Model
	case "mode":
		return row.Mode
	case "day":
		return row.Day
	case "node":
		return row.Node
	case "workflow":
		return row.Workflow
	}
	return "unknown"
}

func summarizeBillingUsage(ctx context.Context, q *store.Queries, orgID string, since time.Time) (map[string]any, int64, error) {
	rows, err := q.SumUsageEventsForBilling(ctx, store.SumUsageEventsForBillingParams{
		OrgID: orgID, Since: since,
	})
	if err != nil {
		return nil, 0, err
	}
	summary := make(map[string]any, len(rows))
	var eventCount int64
	for _, row := range rows {
		summary[row.Metric] = row.TotalQuantity
		eventCount += row.EventCount
	}
	return summary, eventCount, nil
}

func aggregateBillingBreakdown(ctx context.Context, q *store.Queries, orgID string, since time.Time, dimensions []string, groupCap int) ([]map[string]any, int64, bool, error) {
	params := store.AggregateUsageBreakdownForBillingParams{
		OrgID:      orgID,
		Since:      since,
		GroupLimit: int32(groupCap + 1), //nolint:gosec // both caps are small constants
	}
	for _, dim := range dimensions {
		switch dim {
		case "provider":
			params.ByProvider = true
		case "model":
			params.ByModel = true
		case "mode":
			params.ByMode = true
		case "day":
			params.ByDay = true
		case "node":
			params.ByNode = true
		case "workflow":
			params.ByWorkflow = true
		}
	}
	rows, err := q.AggregateUsageBreakdownForBilling(ctx, params)
	if err != nil {
		return nil, 0, false, err
	}
	var totalEventCount int64
	if len(rows) > 0 {
		totalEventCount = rows[0].TotalEventCount
	}
	truncated := len(rows) > groupCap
	if truncated {
		rows = rows[:groupCap]
	}
	out := make([]map[string]any, 0, len(rows))
	for _, row := range rows {
		keyParts := make([]string, len(dimensions))
		for i, dim := range dimensions {
			keyParts[i] = dim + "=" + breakdownRowDimValue(row, dim)
		}
		var costUsd any
		if row.CostCount > 0 {
			costUsd = row.CostUsd
		}
		latency := map[string]any{"p50Ms": nil, "p95Ms": nil, "avgMs": nil}
		if row.LatencyCount > 0 {
			latency["p50Ms"] = row.LatencyP50Ms
			latency["p95Ms"] = row.LatencyP95Ms
			latency["avgMs"] = row.LatencyAvgMs
		}
		bucket := map[string]any{
			"key":           strings.Join(keyParts, "|"),
			"quantity":      row.Quantity,
			"callCount":     row.CallCount,
			"fallbackCount": row.FallbackCount,
			"costUsd":       costUsd,
			"latency":       latency,
		}
		for _, dim := range dimensions {
			bucket[dim] = breakdownRowDimValue(row, dim)
		}
		out = append(out, bucket)
	}
	return out, totalEventCount, truncated, nil
}

func parseBreakdownDimensions(raw string) ([]string, string) {
	dimensions := []string{}
	for token := range strings.SplitSeq(raw, ",") {
		token = strings.TrimSpace(token)
		if token == "" {
			continue
		}
		if !usageBreakdownDimensions[token] {
			return nil, token
		}
		if !slices.Contains(dimensions, token) {
			dimensions = append(dimensions, token)
		}
	}
	return dimensions, ""
}

/* -------------------------------- routes --------------------------------- */

func (s *V1Server) billingUsageCore(r *http.Request, rc v1Request) opResult {
	dimensions, unknown := parseBreakdownDimensions(r.URL.Query().Get("breakdown"))
	if unknown != "" {
		return opError(http.StatusBadRequest, "billing_unknown_breakdown_dimension",
			"Unknown breakdown dimension: {{dimension}}", map[string]any{"dimension": unknown})
	}
	ctx, cancel := context.WithTimeout(r.Context(), billingUsageQueryTimeout)
	defer cancel()
	since := time.Now().UTC().Add(-usageWindowDays * 24 * time.Hour)
	if len(dimensions) == 0 {
		summary, _, err := summarizeBillingUsage(ctx, store.New(s.pool), rc.orgID, since)
		if err != nil {
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		return opOK(summary)
	}
	tx, err := s.pool.BeginTx(ctx, pgx.TxOptions{IsoLevel: pgx.RepeatableRead, AccessMode: pgx.ReadOnly})
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(tx)
	summary, eventCount, err := summarizeBillingUsage(ctx, q, rc.orgID, since)
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	breakdown, _, truncated, err := aggregateBillingBreakdown(ctx, q, rc.orgID, since, dimensions, usageBreakdownGroupCap)
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return opOK(map[string]any{
		"summary":    summary,
		"breakdown":  breakdown,
		"windowDays": usageWindowDays,
		"eventCount": eventCount,
		"truncated":  truncated,
	})
}

var csvFormulaShape = regexp.MustCompile(`^\s*[=+\-@]`)

// csvCell applies RFC 4180 escaping + the formula-injection guard.
func csvCell(value any) string {
	s := ""
	if value != nil {
		s = fmt.Sprint(value)
	}
	if csvFormulaShape.MatchString(s) {
		s = "'" + s
	}
	if strings.ContainsAny(s, "\",\r\n") {
		s = `"` + strings.ReplaceAll(s, `"`, `""`) + `"`
	}
	return s
}

func (s *V1Server) billingUsageExport(w http.ResponseWriter, r *http.Request, rc v1Request) {
	dimensions, unknown := parseBreakdownDimensions(r.URL.Query().Get("breakdown"))
	if unknown != "" {
		writeUnversioned(w, opError(http.StatusBadRequest, "billing_unknown_breakdown_dimension",
			"Unknown breakdown dimension: {{dimension}}", map[string]any{"dimension": unknown}))
		return
	}
	if len(dimensions) == 0 {
		dimensions = []string{"workflow", "model", "day"}
	}
	ctx, cancel := context.WithTimeout(r.Context(), billingUsageQueryTimeout)
	defer cancel()
	since := time.Now().UTC().Add(-usageWindowDays * 24 * time.Hour)
	breakdown, eventCount, truncated, err := aggregateBillingBreakdown(ctx, store.New(s.pool), rc.orgID, since, dimensions, usageExportGroupCap)
	if err != nil {
		writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
		return
	}
	var lines []string
	header := append(append([]string{}, dimensions...),
		"quantity", "callCount", "fallbackCount", "costUsd", "latencyP50Ms", "latencyP95Ms", "latencyAvgMs")
	cells := make([]string, len(header))
	for i, name := range header {
		cells[i] = csvCell(name)
	}
	lines = append(lines, strings.Join(cells, ","))
	for _, bucket := range breakdown {
		latency := bucket["latency"].(map[string]any)
		row := make([]string, 0, len(header))
		for _, dim := range dimensions {
			row = append(row, csvCell(bucket[dim]))
		}
		for _, value := range []any{
			bucket["quantity"], bucket["callCount"], bucket["fallbackCount"],
			bucket["costUsd"], latency["p50Ms"], latency["p95Ms"], latency["avgMs"],
		} {
			row = append(row, csvCell(value))
		}
		lines = append(lines, strings.Join(row, ","))
	}
	s.audit.Write(r.Context(), s.pool, rc.authContext, "billing.usage.exported", audit.Options{
		Metadata: map[string]any{
			"dimensions": strings.Join(dimensions, ","),
			"rowCount":   len(breakdown),
			"eventCount": eventCount,
			"truncated":  truncated,
			"windowDays": usageWindowDays,
		},
	})
	filename := "janusly-usage-" + time.Now().UTC().Format("2006-01-02") + ".csv"
	w.Header().Set("Content-Type", "text/csv; charset=utf-8")
	w.Header().Set("Content-Disposition", `attachment; filename="`+filename+`"`)
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("X-Janusly-Truncated", strconv.FormatBool(truncated))
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write([]byte(strings.Join(lines, "\r\n") + "\r\n"))
}

func (s *V1Server) billingBudgetCore(r *http.Request, rc v1Request) opResult {
	workflowID := r.URL.Query().Get("workflowId")
	return opOK(checkResultEnvelope(aibudget.CheckScoped(r.Context(), s.pool, rc.orgID, workflowID)))
}

func checkResultEnvelope(result aibudget.CheckResult) map[string]any {
	return map[string]any{
		"allowed": result.Allowed, "monthlyUsdSpent": result.MonthlyUsdSpent,
		"monthlyUsdLimit": result.MonthlyUsdLimit, "policy": result.Policy,
		"warningPercent": result.WarningPercent, "warningThresholdCrossed": result.WarningThresholdCrossed,
		"exceededAt": result.ExceededAt, "resolvedScope": result.ResolvedScope,
	}
}

func (s *V1Server) workflowBudgetCore(r *http.Request, rc v1Request) opResult {
	workflowID := r.PathValue("workflowId")
	if workflowID == "" {
		return opError(http.StatusBadRequest, "billing_workflow_id_required", "workflowId path segment is required", nil)
	}
	ctx := r.Context()
	q := store.New(s.pool)
	if _, err := q.GetWorkflow(ctx, store.GetWorkflowParams{ID: workflowID, OrgID: rc.orgID}); err != nil {
		return opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
	}
	var body struct {
		MonthlyUsd  *float64 `json:"monthlyUsd"`
		WarnPercent *float64 `json:"warnPercent"`
		Policy      *string  `json:"policy"`
	}
	if err := decodeBody(r, &body); err != nil || body.MonthlyUsd == nil || *body.MonthlyUsd < 0 {
		return opError(http.StatusBadRequest, "billing_monthly_usd_invalid", "monthlyUsd must be a finite number >= 0", nil)
	}
	warnPercent := int32(80)
	if body.WarnPercent != nil {
		if *body.WarnPercent != float64(int(*body.WarnPercent)) || *body.WarnPercent < 0 || *body.WarnPercent > 100 {
			return opError(http.StatusBadRequest, "billing_warn_percent_invalid", "warnPercent must be an integer between 0 and 100", nil)
		}
		warnPercent = int32(*body.WarnPercent)
	}
	policy := "warn"
	if body.Policy != nil {
		if *body.Policy != "warn" && *body.Policy != "block" {
			return opError(http.StatusBadRequest, "billing_policy_invalid", "policy must be 'warn' or 'block'", nil)
		}
		policy = *body.Policy
	}
	var before map[string]any
	if existing, err := q.GetWorkflowBudget(ctx, store.GetWorkflowBudgetParams{OrgID: rc.orgID, WorkflowID: workflowID}); err == nil {
		before = map[string]any{
			"monthlyUsd": existing.MonthlyUsd, "warnPercent": existing.WarnPercent, "policy": existing.Policy,
		}
	}
	row, err := q.UpsertWorkflowBudget(ctx, store.UpsertWorkflowBudgetParams{
		ID: "wb-" + workflowID + "-" + rc.orgID, OrgID: rc.orgID, WorkflowID: workflowID,
		MonthlyUsd: *body.MonthlyUsd, WarnPercent: warnPercent, Policy: policy,
		UpdatedBy: pgtype.Text{String: rc.userID, Valid: rc.userID != ""},
	})
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	after := map[string]any{"monthlyUsd": row.MonthlyUsd, "warnPercent": row.WarnPercent, "policy": row.Policy}
	s.audit.Write(ctx, s.pool, rc.authContext, "billing.budget.configured", audit.Options{
		TargetType: "workflow", TargetID: workflowID,
		Metadata: map[string]any{"scope": "workflow", "workflowId": workflowID, "before": before, "after": after},
	})
	return opOK(map[string]any{
		"id": row.ID, "orgId": row.OrgID, "workflowId": row.WorkflowID,
		"monthlyUsd": row.MonthlyUsd, "warnPercent": row.WarnPercent, "policy": row.Policy,
		"updatedBy": textOrNull(row.UpdatedBy),
		"createdAt": timeOrNull(row.CreatedAt), "updatedAt": timeOrNull(row.UpdatedAt),
	})
}

func (s *V1Server) mountBillingRoutes(mux *http.ServeMux) {
	// The reads carry no rank/permission gate in the contract — auth-only.
	mux.HandleFunc("GET /billing/usage/export", s.auth(func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		s.billingUsageExport(w, r, rc)
	}))
	mux.HandleFunc("GET /billing/usage", s.auth(func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.billingUsageCore(r, rc))
	}))
	mux.HandleFunc("GET /billing/budget", s.auth(func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.billingBudgetCore(r, rc))
	}))
	s.route(mux, "POST /workflows/{workflowId}/budget", routeGate{auth.RoleAdmin, "org.config.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.workflowBudgetCore(r, rc))
	})
}
