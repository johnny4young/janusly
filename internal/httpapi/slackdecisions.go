package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"maps"
	"net/http"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/httpapi/agentsessions"
	"github.com/johnny4young/janusly/internal/httpapi/publishrequests"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/store"
)

func slackRequiredPermission(actionID string) string {
	switch actionID {
	case slackActionAcknowledge, slackActionAssignToMe, slackActionOpen:
		return "recovery.write"
	case engine.SlackActionToolApprovalApprove, engine.SlackActionToolApprovalDeny,
		engine.SlackActionNodeApprovalApprove:
		return "runs.start"
	case engine.SlackActionNodeApprovalReject:
		// Rejecting cancels the run, so it needs the cancel route's permission.
		return "runs.cancel"
	case engine.SlackActionAgentGateApprove, engine.SlackActionAgentGateDeny:
		return "agents.write"
	case engine.SlackActionPublishApprove, engine.SlackActionPublishReject:
		return "workflows.write"
	default:
		return ""
	}
}

func isSlackRecoveryAction(actionID string) bool {
	return actionID == slackActionAcknowledge || actionID == slackActionAssignToMe || actionID == slackActionOpen
}

func (s *V1Server) handleSlackDecisionAction(
	w http.ResponseWriter,
	r *http.Request,
	connection store.SlackInteractionConnection,
	actor *auth.Context,
	interaction *slackInteraction,
	receiptID string,
	slackMetadata map[string]any,
) {
	ctx := r.Context()
	q := store.New(s.pool)
	if seen, err := q.HasSlackInteractionReceipt(ctx, store.HasSlackInteractionReceiptParams{
		ID: receiptID, OrgID: connection.OrgID, ConnectionID: connection.ID,
	}); err == nil && seen {
		writeUnversioned(w, opOK(map[string]any{"ok": true, "duplicate": true}))
		return
	}

	var result opResult
	var text string
	switch interaction.ActionID {
	case engine.SlackActionToolApprovalApprove, engine.SlackActionToolApprovalDeny:
		approve := interaction.ActionID == engine.SlackActionToolApprovalApprove
		result, text = s.slackDecideToolApproval(ctx, actor, interaction.Value, approve, slackMetadata)
	case engine.SlackActionAgentGateApprove, engine.SlackActionAgentGateDeny:
		decision := "deny"
		if interaction.ActionID == engine.SlackActionAgentGateApprove {
			decision = "approve"
		}
		res := agentsessions.DecideGateByActor(ctx, s.pool, s.audit, time.Now, actor,
			connection.OrgID, actor.UserID, interaction.Value, decision, "Decided via Slack", slackMetadata)
		result = fromKitResult(res)
		if decision == "approve" {
			text = "Janusly approved the agent tool gate."
		} else {
			text = "Janusly denied the agent tool gate."
		}
	case engine.SlackActionPublishApprove, engine.SlackActionPublishReject:
		approve := interaction.ActionID == engine.SlackActionPublishApprove
		res := publishrequests.DecideByActor(ctx, publishrequests.Deps{
			Pool: s.pool, Audit: s.audit, Engine: s.engine,
		}, actor, connection.OrgID, actor.UserID, interaction.Value, approve, "Decided via Slack", slackMetadata)
		result = fromKitResult(res)
		if approve {
			text = "Janusly approved and published the workflow draft."
		} else {
			text = "Janusly rejected the publish request."
		}
	case engine.SlackActionNodeApprovalApprove, engine.SlackActionNodeApprovalReject:
		approve := interaction.ActionID == engine.SlackActionNodeApprovalApprove
		result, text = s.slackDecideNodeApproval(ctx, actor, interaction.Value, approve, slackMetadata)
	default:
		writeUnversioned(w, opError(http.StatusBadRequest, "slack_interaction_invalid_request", "unsupported action", nil))
		return
	}

	if result.status == http.StatusConflict {
		if seen, err := q.HasSlackInteractionReceipt(ctx, store.HasSlackInteractionReceiptParams{
			ID: receiptID, OrgID: connection.OrgID, ConnectionID: connection.ID,
		}); err == nil && seen {
			writeUnversioned(w, opOK(map[string]any{"ok": true, "duplicate": true}))
			return
		}
	}
	if result.status >= http.StatusBadRequest {
		writeUnversioned(w, result)
		return
	}
	_ = q.PurgeExpiredSlackReceipts(ctx, store.PurgeExpiredSlackReceiptsParams{
		OrgID: connection.OrgID, ConnectionID: connection.ID, CreatedAt: time.Now().Add(-slackReceiptTTL),
	})
	_, _ = q.InsertSlackInteractionReceipt(ctx, store.InsertSlackInteractionReceiptParams{
		ID: receiptID, OrgID: connection.OrgID, ConnectionID: connection.ID,
	})
	writeUnversioned(w, opOK(map[string]any{"ok": true, "response_type": "ephemeral", "text": text}))
}

func (s *V1Server) slackDecideToolApproval(
	ctx context.Context,
	actor *auth.Context,
	rawValue string,
	approve bool,
	slackMetadata map[string]any,
) (opResult, string) {
	approvalID, paramsDigest, ok := strings.Cut(rawValue, ":")
	if !ok || approvalID == "" || paramsDigest == "" {
		return opError(http.StatusBadRequest, "slack_interaction_invalid_request", "invalid tool approval action value", nil), ""
	}
	targetStatus := engine.ToolApprovalDenied
	text := "Janusly denied the tool approval."
	if approve {
		targetStatus = engine.ToolApprovalApproved
		text = "Janusly approved the tool call."
	}
	row, replayed, err := s.engine.DecideToolApproval(ctx, engine.ToolApprovalDecision{
		OrgID: actor.OrgID, ApprovalID: approvalID, Actor: actor.UserID,
		ParamsDigest: paramsDigest, Status: targetStatus,
	})
	switch {
	case errors.Is(err, engine.ErrToolApprovalNotFound):
		return opError(http.StatusNotFound, "tool_approval_not_found", err.Error(), nil), ""
	case errors.Is(err, engine.ErrToolApprovalSelf):
		return opError(http.StatusForbidden, "tool_approval_self", err.Error(), nil), ""
	case errors.Is(err, engine.ErrToolApprovalStale):
		return opError(http.StatusConflict, "tool_approval_stale", err.Error(), nil), ""
	case errors.Is(err, engine.ErrToolApprovalConflict):
		return opError(http.StatusConflict, "tool_approval_conflict", err.Error(), nil), ""
	case err != nil:
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil), ""
	}
	if !replayed {
		meta := map[string]any{
			"approvalId": row.ID, "nodeId": row.NodeID, "tool": row.Tool, "paramsDigest": row.ParamsDigest,
			"selfApproved": approve && slices.Contains(row.RequesterIds, actor.UserID),
		}
		maps.Copy(meta, slackMetadata)
		s.audit.Write(ctx, s.pool, actor, audit.Action("tool_approval."+targetStatus), audit.Options{
			TargetType: "run", TargetID: row.RunID, Metadata: meta,
		})
	}
	return opOK(map[string]any{"runId": row.RunID}), text
}

func (s *V1Server) slackDecideNodeApproval(
	ctx context.Context,
	actor *auth.Context,
	rawValue string,
	approve bool,
	slackMetadata map[string]any,
) (opResult, string) {
	runID, nodeID, ok := strings.Cut(rawValue, ":")
	if !ok || runID == "" || nodeID == "" {
		return opError(http.StatusBadRequest, "slack_interaction_invalid_request", "invalid approval action value", nil), ""
	}
	q := store.New(s.pool)
	run, err := q.GetRun(ctx, store.GetRunParams{ID: runID, OrgID: actor.OrgID})
	if errors.Is(err, pgx.ErrNoRows) {
		return opError(http.StatusNotFound, "run_not_found", "Run not found", nil), ""
	}
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil), ""
	}
	node, err := q.GetRunNode(ctx, store.GetRunNodeParams{RunID: run.ID, NodeID: nodeID})
	if errors.Is(err, pgx.ErrNoRows) {
		return opError(http.StatusNotFound, "node_not_found", "Node not found", nil), ""
	}
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil), ""
	}
	if node.Status != "waiting" {
		return opError(http.StatusConflict, "approval_not_waiting", "Approval node is no longer waiting", nil), ""
	}
	var state map[string]any
	_ = json.Unmarshal(node.StateJson, &state)
	waiting, _ := state["waiting"].(map[string]any)
	// Fail closed: Slack buttons only decide approval nodes, never schema-validated human forms.
	if waiting["kind"] != "approval" {
		return opError(http.StatusConflict, "approval_kind_mismatch", "Waiting step is not an approval node", nil), ""
	}
	if approve {
		err := s.engine.ResumeRunAs(ctx, run.ID, nodeID, nil, "", actor.UserID)
		switch {
		case errors.Is(err, engine.ErrResumeConflict):
			return opError(http.StatusConflict, "approval_not_waiting", err.Error(), nil), ""
		case errors.Is(err, engine.ErrResumeNodeNotFound):
			return opError(http.StatusNotFound, "node_not_found", err.Error(), nil), ""
		case err != nil:
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil), ""
		}
		meta := map[string]any{"nodeId": nodeID, "decision": "approved"}
		maps.Copy(meta, slackMetadata)
		s.audit.Write(ctx, s.pool, actor, "run.resumed", audit.Options{
			TargetType: "run", TargetID: run.ID, Metadata: meta,
		})
		return opOK(map[string]any{"runId": run.ID}), "Janusly approved the workflow step."
	}
	if err := s.engine.CancelWaitingApproval(ctx, run.ID, nodeID, actor.UserID, "Rejected via Slack"); err != nil {
		switch {
		case errors.Is(err, engine.ErrResumeConflict), errors.Is(err, engine.ErrRunAlreadyTerminal):
			return opError(http.StatusConflict, "approval_not_waiting", "Approval node is no longer waiting", nil), ""
		case errors.Is(err, engine.ErrResumeNodeNotFound):
			return opError(http.StatusNotFound, "node_not_found", "Node not found", nil), ""
		default:
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil), ""
		}
	}
	meta := map[string]any{"nodeId": nodeID, "decision": "rejected"}
	maps.Copy(meta, slackMetadata)
	s.audit.Write(ctx, s.pool, actor, "run.cancelled", audit.Options{
		TargetType: "run", TargetID: run.ID, Metadata: meta,
	})
	return opOK(map[string]any{"runId": run.ID}), "Janusly rejected the workflow approval and cancelled the run."
}

func fromKitResult(res httpkit.Result) opResult {
	if res.Status >= http.StatusBadRequest {
		return opError(res.Status, res.Code, res.Message, res.Params)
	}
	return opOK(res.Data)
}
