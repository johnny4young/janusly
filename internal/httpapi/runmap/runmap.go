// Package runmap serves the read models behind the run map: per-step state,
// time, cost, a stuck signal and agent lanes for one run, and the decision
// inbox: what waits on the viewer across the organization and one decision's detail.
package runmap

import (
	"encoding/json"
	"errors"
	"net/http"
	"slices"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/actornames"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	// A step is stuck when it runs three times longer than it usually takes,
	// and never before stuckFloor; without history, after stuckNoHistory.
	stuckFactor    = 3
	stuckFloor     = 30 * time.Second
	stuckNoHistory = 10 * time.Minute
	maxLaneEvents  = 200
)

// Deps are the shared API dependencies.
type Deps struct {
	Pool   *pgxpool.Pool
	Routes httpkit.Registrar
	Now    func() time.Time
}

type service struct {
	pool *pgxpool.Pool
	now  func() time.Time
}

// Mount registers the run map routes.
func Mount(mux *http.ServeMux, deps Deps) {
	s := &service{pool: deps.Pool, now: deps.Now}
	if s.now == nil {
		s.now = time.Now
	}
	read := httpkit.Gate{Role: auth.RoleViewer, Permission: "runs.read"}
	inbox := httpkit.Gate{Role: auth.RoleViewer}
	deps.Routes.Route(mux, "GET /runs/{runId}/map", read, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteUnversioned(w, s.runMap(r, rc))
	})
	deps.Routes.Route(mux, "GET /v1/runs/{runId}/map", read, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteVersioned(w, rc.ID, s.runMap(r, rc))
	})
	deps.Routes.Route(mux, "GET /runs/{runId}/activity", read, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteUnversioned(w, s.runActivity(r, rc))
	})
	deps.Routes.Route(mux, "GET /v1/runs/{runId}/activity", read, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteVersioned(w, rc.ID, s.runActivity(r, rc))
	})
	deps.Routes.Route(mux, "GET /needs-you", inbox, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteUnversioned(w, s.needsYou(r, rc))
	})
	deps.Routes.Route(mux, "GET /v1/needs-you", inbox, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteVersioned(w, rc.ID, s.needsYou(r, rc))
	})
	deps.Routes.Route(mux, "GET /needs-you/tool-approvals/{approvalId}", read, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteUnversioned(w, s.toolApprovalDecision(r, rc))
	})
	deps.Routes.Route(mux, "GET /v1/needs-you/tool-approvals/{approvalId}", read, func(w http.ResponseWriter, r *http.Request, rc httpkit.Request) {
		httpkit.WriteVersioned(w, rc.ID, s.toolApprovalDecision(r, rc))
	})
}

type workflowSnapshot struct {
	Workflow struct {
		Nodes []domain.Node `json:"nodes"`
	} `json:"workflow"`
}

func (s *service) runMap(r *http.Request, rc httpkit.Request) httpkit.Result {
	ctx := r.Context()
	q := store.New(s.pool)
	runID := r.PathValue("runId")
	run, err := q.GetRun(ctx, store.GetRunParams{ID: runID, OrgID: rc.OrgID})
	if errors.Is(err, pgx.ErrNoRows) {
		return httpkit.Error(http.StatusNotFound, "run_not_found", "run not found", nil)
	}
	if err != nil {
		return internalError()
	}
	var snapshot workflowSnapshot
	_ = json.Unmarshal(run.InputJson, &snapshot)
	types := map[string]string{}
	writeSteps := map[string]string{}
	for _, node := range snapshot.Workflow.Nodes {
		types[node.ID] = node.Type
		if executors.HoldsWriteLease(node) {
			writeSteps[node.ID] = executors.ApprovalToolName(node)
		}
	}
	nodes, err := q.ListRunMapNodes(ctx, store.ListRunMapNodesParams{OrgID: rc.OrgID, RunID: runID})
	if err != nil {
		return internalError()
	}
	costs, err := q.ListRunNodeCosts(ctx, store.ListRunNodeCostsParams{OrgID: rc.OrgID, RunID: pgtype.Text{String: runID, Valid: true}})
	if err != nil {
		return internalError()
	}
	costByNode := map[string]store.ListRunNodeCostsRow{}
	totals := map[string]any{"costUsd": 0.0, "tokens": int64(0)}
	for _, cost := range costs {
		costByNode[cost.NodeID] = cost
		totals["costUsd"] = totals["costUsd"].(float64) + cost.CostUsd
		totals["tokens"] = totals["tokens"].(int64) + cost.Tokens
	}
	typical := s.typicalDurations(r, rc, runID, nodes)
	granted, decider := s.grant(r, rc)
	permissions := map[string]bool{}
	if decider && run.Status == "running" && !run.ReplayMode.Valid {
		permissions = granted
	}
	pending, err := q.ListPendingToolApprovalRequesters(ctx, store.ListPendingToolApprovalRequestersParams{OrgID: rc.OrgID, RunID: runID})
	if err != nil {
		return internalError()
	}
	approvalSecondPerson, err := orgconfig.LoadApprovalsRequireSecondPerson(ctx, s.pool, rc.OrgID)
	if err != nil {
		approvalSecondPerson = true
	}
	requesters := map[string][]string{}
	deciders := map[string]pgtype.Int4{}
	var members []store.ListOrgMembersRow
	membersKnown := false
	if len(pending) > 0 {
		if members, membersKnown, err = engine.ToolApprovalDeciders(ctx, q, rc.OrgID); err != nil {
			membersKnown = false
		}
	}
	for _, row := range pending {
		requesters[row.NodeID] = append([]string{}, row.RequesterIds...)
		// Count against today's members and policy; the stored count is the
		// request-time snapshot, kept only when the live read is unavailable.
		deciders[row.NodeID] = row.EligibleApprovers
		if membersKnown {
			eligible := engine.ExcludeRequesters(members, row.RequesterIds, approvalSecondPerson)
			deciders[row.NodeID] = pgtype.Int4{Int32: int32(len(eligible)), Valid: true}
		}
	}
	attempts := map[string]int32{}
	var policy map[string]bool
	if len(writeSteps) > 0 {
		if policy, err = orgconfig.LoadToolApprovalPolicy(ctx, s.pool, rc.OrgID); err != nil {
			return internalError()
		}
		spent, err := q.ListRunWriteAttempts(ctx, store.ListRunWriteAttemptsParams{OrgID: rc.OrgID, RunID: runID})
		if err != nil {
			return internalError()
		}
		for _, row := range spent {
			attempts[row.NodeID] = row.Attempts
		}
	}
	now := s.now()
	views := make([]map[string]any, 0, len(nodes))
	for _, node := range nodes {
		view := s.nodeView(node, types[node.NodeID], costByNode[node.NodeID], typical, permissions, requesters[node.NodeID], rc.UserID, approvalSecondPerson, now)
		kind, _ := view["waitingKind"].(string)
		tool, holds := writeSteps[node.NodeID]
		view["writeLease"] = writeLease(holds, policy[tool], node.Status, kind, attempts[node.NodeID], deciders[node.NodeID])
		views = append(views, view)
	}
	lanes, err := s.lanes(r, rc, runID, types)
	if err != nil {
		return internalError()
	}
	// Sessions name agent clients, so only viewers with agents.read see them.
	var linked []store.ListAgentSessionsForRunRow
	if granted["agents.read"] {
		linked, err = q.ListAgentSessionsForRun(ctx, store.ListAgentSessionsForRunParams{OrgID: rc.OrgID, RunID: runID})
		if err != nil {
			return internalError()
		}
	}
	sessions := make([]map[string]any, 0, len(linked))
	for _, session := range linked {
		sessions = append(sessions, map[string]any{
			"id": session.ID, "agentClientName": session.AgentClientName, "runtime": session.Runtime,
		})
	}
	origin, err := q.GetRunOrigin(ctx, store.GetRunOriginParams{OrgID: rc.OrgID, RunID: runID})
	if err != nil {
		return internalError()
	}
	names, err := actornames.Load(ctx, q, rc.OrgID, granted, []string{origin.StartedBy, origin.VersionSavedBy})
	if err != nil {
		return internalError()
	}
	var version any
	if origin.Version > 0 {
		var savedBy any
		if origin.VersionSavedBy != "" {
			savedBy = names.Actor(origin.VersionSavedBy)
		}
		version = map[string]any{"number": origin.Version, "savedBy": savedBy}
	}
	return httpkit.OK(map[string]any{
		"run": map[string]any{
			"id": run.ID, "status": run.Status, "workflowVersionId": run.WorkflowVersionID,
			"parentRunId": optionalText(run.ParentRunID), "startedBy": names.RunEventActor(origin.StartedBy),
			"triggerKind": optionalString(origin.TriggerKind), "version": version,
		},
		"nodes": views, "lanes": lanes, "totals": totals, "sessions": sessions,
		"requireSecondPerson": approvalSecondPerson,
	})
}

// typicalDurations holds a median only for steps with history.
func (s *service) typicalDurations(r *http.Request, rc httpkit.Request, runID string, nodes []store.ListRunMapNodesRow) map[string]float64 {
	workflowID, err := store.New(s.pool).GetRunWorkflowForOrg(r.Context(), store.GetRunWorkflowForOrgParams{OrgID: rc.OrgID, ID: runID})
	out := map[string]float64{}
	if err != nil || workflowID.WorkflowID == "" {
		return out
	}
	running := []string{}
	for _, node := range nodes {
		if node.Status == "running" {
			running = append(running, node.NodeID)
		}
	}
	if len(running) == 0 {
		return out
	}
	rows, err := store.New(s.pool).ListRunNodeTypicalDurations(r.Context(), store.ListRunNodeTypicalDurationsParams{
		OrgID: rc.OrgID, WorkflowID: workflowID.WorkflowID, RunID: runID, NodeIds: running,
	})
	if err != nil {
		return out
	}
	for _, row := range rows {
		out[row.NodeID] = row.MedianMs
	}
	return out
}

func (s *service) nodeView(node store.ListRunMapNodesRow, nodeType string, cost store.ListRunNodeCostsRow,
	typical map[string]float64, permissions map[string]bool, requesters []string, viewer string, requireSecondPerson bool, now time.Time) map[string]any {
	var state struct {
		Waiting     map[string]any `json:"waiting"`
		Subworkflow struct {
			ChildRunID string `json:"childRunId"`
		} `json:"subworkflow"`
	}
	_ = json.Unmarshal(node.StateJson, &state)
	// A redriven or reclaimed step keeps its previous attempt's finished_at.
	finishedAt := node.FinishedAt
	if slices.Contains(liveStatuses, node.Status) {
		finishedAt = nil
	}
	view := map[string]any{
		"nodeId": node.NodeID, "type": nodeType, "status": node.Status, "attempts": node.Attempts,
		"startedAt": optionalTime(node.StartedAt), "finishedAt": optionalTime(finishedAt),
		"elapsedMs": nil, "costUsd": cost.CostUsd, "tokens": cost.Tokens,
		"stuck": false, "needsYou": false, "waitingKind": nil, "childRunId": nil,
	}
	if node.StartedAt != nil {
		end := now
		if finishedAt != nil {
			end = *finishedAt
		}
		elapsed := end.Sub(*node.StartedAt)
		view["elapsedMs"] = elapsed.Milliseconds()
		if node.Status == "running" {
			median, ok := typical[node.NodeID]
			view["stuck"] = isStuck(elapsed, median, ok)
		}
	}
	if kind, _ := state.Waiting["kind"].(string); node.Status == "waiting" && kind != "" {
		view["waitingKind"] = kind
		view["needsYou"] = canDecide(kind, permissions, requesters, viewer, requireSecondPerson) && formResumable(kind, state.Waiting, now)
	}
	if childRunID, _ := state.Waiting["childRunId"].(string); childRunID != "" {
		view["childRunId"] = childRunID
	} else if state.Subworkflow.ChildRunID != "" {
		view["childRunId"] = state.Subworkflow.ChildRunID
	} else if node.FailedChildRunID != "" {
		view["childRunId"] = node.FailedChildRunID
	}
	return view
}

func isStuck(elapsed time.Duration, medianMs float64, hasHistory bool) bool {
	if !hasHistory {
		return elapsed > stuckNoHistory
	}
	limit := max(time.Duration(medianMs*stuckFactor)*time.Millisecond, stuckFloor)
	return elapsed > limit
}

// canDecide mirrors the decision routes: person steps need runs.start, and a
// tool approval needs a live request (refusing requesters when second-person
// approval is enforced). requesters is nil when the step has no live request.
func canDecide(kind string, permissions map[string]bool, requesters []string, viewer string, requireSecondPerson bool) bool {
	if !permissions["runs.start"] {
		return false
	}
	switch kind {
	case "approval", "human_form":
		return true
	case toolApprovalKind:
		return requesters != nil && (!requireSecondPerson || !slices.Contains(requesters, viewer))
	}
	return false
}

// formResumable is false once a form's resume token has expired: nothing
// re-issues it, so the resume route refuses every submission.
func formResumable(kind string, waiting map[string]any, now time.Time) bool {
	if kind != "human_form" {
		return true
	}
	raw, _ := waiting["resumeTokenExpiresAt"].(string)
	expiresAt, err := time.Parse(time.RFC3339, raw)
	return err == nil && now.Before(expiresAt)
}

func (s *service) lanes(r *http.Request, rc httpkit.Request, runID string, types map[string]string) ([]map[string]any, error) {
	// One event past the bound tells a full lane from a truncated one.
	events, err := store.New(s.pool).ListRunAgentEvents(r.Context(), store.ListRunAgentEventsParams{OrgID: rc.OrgID, RunID: runID, PerNode: maxLaneEvents + 1})
	if err != nil {
		return nil, err
	}
	byNode := map[string][]map[string]any{}
	order := []string{}
	for _, event := range events {
		if _, seen := byNode[event.NodeID]; !seen {
			order = append(order, event.NodeID)
		}
		byNode[event.NodeID] = append(byNode[event.NodeID], laneStep(event))
	}
	lanes := make([]map[string]any, 0, len(order))
	for _, nodeID := range order {
		steps := byNode[nodeID]
		truncated := len(steps) > maxLaneEvents
		if truncated {
			steps = steps[len(steps)-maxLaneEvents:]
		}
		lanes = append(lanes, map[string]any{"nodeId": nodeID, "kind": types[nodeID], "steps": steps, "truncated": truncated})
	}
	return lanes, nil
}

// laneStep keeps only typed payload fields, so a malformed event cannot widen
// the wire.
func laneStep(event store.ListRunAgentEventsRow) map[string]any {
	var payload map[string]any
	_ = json.Unmarshal(event.Payload, &payload)
	step := map[string]any{"type": event.Type, "at": optionalTime(event.CreatedAt)}
	for _, key := range []string{"tool", "status", "agent", "name"} {
		if value, ok := payload[key].(string); ok && value != "" {
			step[key] = value
		}
	}
	// A planned step names its tool inside the plan.
	if plan, ok := payload["plan"].(map[string]any); ok && step["tool"] == nil {
		if tool, ok := plan["tool"].(string); ok && tool != "" {
			step["tool"] = tool
		}
	}
	for _, key := range []string{"iteration", "index"} {
		if value, ok := payload[key].(float64); ok && value >= 0 && value == float64(int64(value)) {
			step[key] = int64(value)
		}
	}
	return step
}

func optionalText(value pgtype.Text) any {
	if !value.Valid || value.String == "" {
		return nil
	}
	return value.String
}

func optionalTime(at *time.Time) any {
	if at == nil {
		return nil
	}
	return at.UTC().Format(time.RFC3339Nano)
}

func internalError() httpkit.Result {
	return httpkit.Error(http.StatusInternalServerError, "internal_error", "Internal error", nil)
}

// Step states before a step finishes, and the waiting kinds a person decides.
var (
	liveStatuses       = []string{"pending", "queued", "running", "waiting"}
	personWaitingKinds = []string{"approval", "human_form", toolApprovalKind}
)

const toolApprovalKind = "tool_approval"

// writeLease is what is left of a write step's lease in its current
// execution; a finished step has none left, and a step queued for a retry or
// redrive has its next execution's whole lease. asksPerson says the write
// waits for a person first, now or under the org's approval policy.
func writeLease(holds, listed bool, status, waitingKind string, used int32, deciders pgtype.Int4) any {
	if !holds {
		return nil
	}
	if status == "pending" || status == "queued" {
		used = 0
	}
	left := max(executors.WriteAttemptsPerExecution-int(used), 0)
	if !slices.Contains(liveStatuses, status) {
		left = 0
	}
	waiting := slices.Contains(personWaitingKinds, waitingKind)
	lease := map[string]any{
		"attemptsAllowed": executors.WriteAttemptsPerExecution, "attemptsUsed": used, "attemptsLeft": left,
		"waitingForPerson": waiting, "asksPerson": waiting || listed, "deciders": nil,
	}
	if waitingKind == toolApprovalKind && deciders.Valid {
		lease["deciders"] = deciders.Int32
	}
	return lease
}
