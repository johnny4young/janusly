package runmap

import (
	"cmp"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/actornames"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
)

const maxPriorSteps = 20

// toolApprovalDecision is one tool approval as an approver reviews it. The
// parameters were masked when the request was raised; the digest binds the
// decision to them.
func (s *service) toolApprovalDecision(r *http.Request, rc httpkit.Request) httpkit.Result {
	ctx := r.Context()
	q := store.New(s.pool)
	row, err := q.GetToolApprovalDecision(ctx, store.GetToolApprovalDecisionParams{ID: r.PathValue("approvalId"), OrgID: rc.OrgID})
	if errors.Is(err, pgx.ErrNoRows) {
		return httpkit.Error(http.StatusNotFound, "tool_approval_not_found", "Tool approval not found", nil)
	}
	if err != nil {
		return httpkit.InternalError()
	}
	workflow, err := engine.WorkflowSnapshot(row.Workflow)
	if err != nil {
		workflow = &domain.Workflow{}
	}
	var params struct {
		Values any      `json:"values"`
		Masked []string `json:"masked"`
	}
	_ = json.Unmarshal(row.ParamsJson, &params)
	if params.Masked == nil {
		params.Masked = []string{}
	}
	status := row.Status
	if status == "pending" && !s.now().Before(row.ExpiresAt) {
		status = "expired"
	}
	// An unreadable policy fails closed, as the run map and the inbox do.
	requireSecondPerson, err := orgconfig.LoadApprovalsRequireSecondPerson(ctx, s.pool, rc.OrgID)
	if err != nil {
		requireSecondPerson = true
	}
	permissions, decider := s.grant(r, rc)
	live := status == "pending" && row.ConsumedAt == nil && row.Waiting && row.RunStatus == "running" && !row.Replay
	canDecideNow := live && decider && canDecide("tool_approval", permissions, row.RequesterIds, rc.UserID, requireSecondPerson)

	approvers, known, err := engine.EligibleApproversForPolicy(ctx, q, rc.OrgID, row.RequesterIds, requireSecondPerson)
	if err != nil {
		return httpkit.InternalError()
	}
	ids := append([]string{row.StartedBy, row.DecidedBy.String}, row.RequesterIds...)
	for _, member := range approvers {
		ids = append(ids, member.UserID)
	}
	recent, err := q.ListEarlierToolDecisions(ctx, store.ListEarlierToolDecisionsParams{
		OrgID: rc.OrgID, WorkflowID: row.WorkflowID, NodeID: row.NodeID, ID: row.ID,
	})
	if err != nil {
		return httpkit.InternalError()
	}
	for _, decision := range recent {
		ids = append(ids, decision.DecidedBy)
	}
	names, err := actornames.Load(ctx, q, rc.OrgID, permissions, ids)
	if err != nil {
		return httpkit.InternalError()
	}
	// The roster of who may decide is member data.
	var approverViews any
	if known && permissions["members.read"] {
		views := make([]map[string]any, 0, len(approvers))
		for _, member := range approvers {
			views = append(views, names.Actor(member.UserID))
		}
		approverViews = views
	}
	creators, err := s.creatorsOf(ctx, rc.OrgID, row.RequesterIds)
	if err != nil {
		return httpkit.InternalError()
	}
	steps, total, err := s.priorSteps(r, rc, row, workflow)
	if err != nil {
		return httpkit.InternalError()
	}
	var decidedBy any
	if row.DecidedBy.Valid {
		decidedBy = names.Actor(row.DecidedBy.String)
	}
	ifDenied := domain.DeniedRunFails
	if engine.NodeFailureHandled(workflow, row.NodeID) {
		ifDenied = domain.DeniedErrorPath
	}
	return httpkit.OK(map[string]any{
		"approval": map[string]any{
			"id": row.ID, "runId": row.RunID, "nodeId": row.NodeID, "workflowId": row.WorkflowID,
			"workflowName": optionalString(row.WorkflowName), "title": cmp.Or(row.StepLabel, row.Tool),
			"tool": row.Tool, "status": status, "params": params.Values, "maskedPaths": params.Masked,
			"paramsDigest": row.ParamsDigest, "createdAt": httpkit.FormatTimeOrNull(&row.CreatedAt, time.RFC3339Nano), "expiresAt": httpkit.FormatTimeOrNull(&row.ExpiresAt, time.RFC3339Nano),
			"onTimeout": domain.ToolApprovalOnTimeout, "decidedAt": httpkit.FormatTimeOrNull(row.DecidedAt, time.RFC3339Nano), "decidedBy": decidedBy,
			"requester": names.Actor(cmp.Or(row.ServicePrincipal, row.StartedBy)),
		},
		"canDecide":        canDecideNow,
		"approvers":        approverViews,
		"excluded":         excludedForPolicy(row, names, creators, requireSecondPerson),
		"ifDenied":         ifDenied,
		"priorSteps":       map[string]any{"steps": steps, "total": total},
		"earlierDecisions": earlierDecisions(recent, names),
	})
}

// earlierDecisions renders the window's totals and its latest decisions on
// the same step; every row carries the same totals.
func earlierDecisions(rows []store.ListEarlierToolDecisionsRow, names actornames.Names) map[string]any {
	approved, denied := int32(0), int32(0)
	if len(rows) > 0 {
		approved, denied = rows[0].Approved, rows[0].Denied
	}
	recent := make([]map[string]any, 0, len(rows))
	for _, row := range rows {
		recent = append(recent, map[string]any{
			"runId": row.RunID, "status": row.Status, "decidedBy": names.Actor(row.DecidedBy),
			"decidedAt": httpkit.FormatTimeOrNull(&row.DecidedAt, time.RFC3339Nano),
		})
	}
	return map[string]any{"approved": approved, "denied": denied, "recent": recent}
}

// excludedForPolicy returns excluded requesters only when second-person
// approval is active for the org.
func excludedForPolicy(row store.GetToolApprovalDecisionRow, names actornames.Names, creators map[string]string, requireSecondPerson bool) []map[string]any {
	if !requireSecondPerson {
		return []map[string]any{}
	}
	return excluded(row, names, creators)
}

// excluded names the people the request refuses and why, most specific
// reason first. creators maps each requesting agent to its creator.
func excluded(row store.GetToolApprovalDecisionRow, names actornames.Names, creators map[string]string) []map[string]any {
	owners := map[string]bool{}
	for _, creator := range creators {
		owners[creator] = true
	}
	out := []map[string]any{}
	for _, id := range row.RequesterIds {
		if domain.ActorKindOf(id) != domain.ActorPerson {
			continue
		}
		reason := domain.ExcludedActedInRun
		switch {
		case id == row.StartedBy:
			reason = domain.ExcludedStartedRun
		case id == row.VersionSavedBy:
			reason = domain.ExcludedSavedVersion
		case owners[id]:
			reason = domain.ExcludedOwnsAgent
		}
		out = append(out, map[string]any{"actor": names.Actor(id), "reason": reason})
	}
	return out
}

// priorSteps is what the run did before the call, oldest first: each step's
// tool and whether that tool writes.
func (s *service) priorSteps(r *http.Request, rc httpkit.Request, row store.GetToolApprovalDecisionRow, workflow *domain.Workflow) ([]map[string]any, int32, error) {
	rows, err := store.New(s.pool).ListRunStepsFinishedBefore(r.Context(), store.ListRunStepsFinishedBeforeParams{
		OrgID: rc.OrgID, RunID: row.RunID, NodeID: row.NodeID, Before: row.CreatedAt, PageLimit: maxPriorSteps,
	})
	if err != nil {
		return nil, 0, err
	}
	nodes := map[string]domain.Node{}
	for _, node := range workflow.Nodes {
		nodes[node.ID] = node
	}
	registry := executors.SharedToolRegistry()
	steps := make([]map[string]any, len(rows))
	var total int32
	for index, step := range rows {
		total = step.Total
		node := nodes[step.NodeID]
		view := map[string]any{
			"nodeId": step.NodeID, "title": cmp.Or(strings.TrimSpace(node.Label), step.NodeID), "tool": nil,
			"writes": false, "status": step.Status, "finishedAt": httpkit.FormatTimeOrNull(step.FinishedAt, time.RFC3339Nano),
		}
		if tool, input := stepTool(node); tool != "" {
			view["tool"] = tool
			view["writes"] = executors.ToolCallWriteSide(registry, tool, input)
		}
		steps[len(rows)-1-index] = view
	}
	return steps, total, nil
}

func stepTool(node domain.Node) (string, map[string]any) {
	switch node.Type {
	case "http":
		return "http.request", node.Config
	case "tool":
		name, _ := node.Config["tool"].(string)
		input, _ := node.Config["input"].(map[string]any)
		return name, input
	}
	return "", nil
}
