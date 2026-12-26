// The waiting lifecycle: a node pauses (approval, wait_until), the run stays
// running, and resumption — human or timer — completes the still-waiting
// node with the compare-and-set the whole engine relies on, so a duplicate
// resume can never double-write output or double-queue downstream work.
package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/resumetoken"
	"github.com/johnny4young/janusly/internal/store"
)

// ErrResumeConflict reports a resume against a node that is not waiting —
// the API maps it to 409, matching the contract's ResumeRunConflictError.
var ErrResumeConflict = errors.New("Node is not waiting") //nolint:staticcheck // contract message is the wire contract

// ErrResumeNodeNotFound reports a resume naming a node outside the run's
// workflow snapshot.
var ErrResumeNodeNotFound = errors.New("Node not found") //nolint:staticcheck // contract message is the wire contract

// MarkNodeWaiting commits the pause checkpoint: node running→waiting with
// {waiting: {reason, ...metadata, waitingSince}} state, the node.waiting
// event, and any reason-specific timer/approval wake-up.
func (e *Engine) MarkNodeWaiting(ctx context.Context, claim ClaimedNode, waiting executors.Waiting) error {
	checkpointAt := e.eventNow()
	metadata := map[string]any{}
	if waiting.Reason != "" {
		metadata["reason"] = waiting.Reason
	}
	maps.Copy(metadata, waiting.Metadata)
	if metadata["kind"] == "human_form" {
		// The engine signs here — org TTL policy + the dedicated secret
		// stay out of the executor. The signed expiry travels with the
		// link; policy changes only affect tokens issued afterwards.
		ttl := int(e.claimConfigNumber(ctx, claim, "runs.humanFormResumeTtlSeconds"))
		if ttl < resumetoken.MinTTLSeconds || ttl > resumetoken.DefaultTTLSeconds {
			ttl = resumetoken.DefaultTTLSeconds
		}
		token, err := resumetoken.Sign(resumetoken.Binding{
			OrgID: claim.OrgID, RunID: claim.RunID, NodeID: claim.NodeID, Purpose: "human_form",
		}, ttl)
		if err != nil {
			return fmt.Errorf("sign resume token: %w", err)
		}
		metadata["resumeToken"] = token
		metadata["resumeTokenExpiresAt"] = time.Now().Add(time.Duration(ttl) * time.Second).UTC().Format(time.RFC3339)
	}
	metadata = domain.MaterializeApprovalWaitingMetadata(metadata, checkpointAt)
	metadata["waitingSince"] = checkpointAt.Format("2006-01-02T15:04:05.000Z")

	var wakeAt *time.Time
	var wakeReason string
	switch metadata["kind"] {
	case "timer":
		wakeAt = waiting.WakeAt
		wakeReason = "wait_until"
	case "approval":
		var deadlineAt *time.Time
		if rawDeadline, ok := metadata["deadlineAt"].(string); ok {
			deadlineAt = domain.ParseAbsoluteInstant(rawDeadline)
			if deadlineAt == nil {
				return fmt.Errorf("approval waiting checkpoint has invalid deadlineAt %q", rawDeadline)
			}
			wakeAt = deadlineAt
			wakeReason = "approval_timeout"
		}
		if rawNudge, ok := metadata["nextNudgeAt"].(string); ok {
			nudgeAt := domain.ParseAbsoluteInstant(rawNudge)
			if nudgeAt == nil {
				return fmt.Errorf("approval waiting checkpoint has invalid nextNudgeAt %q", rawNudge)
			}
			if wakeAt == nil || nudgeAt.Before(*wakeAt) {
				wakeAt = nudgeAt
				wakeReason = "approval_nudge"
			}
		}
	case "tool_approval":
		wakeAt = waiting.WakeAt
		wakeReason = "tool_approval_timeout"
	}
	stateJSON := safePersist(map[string]any{"waiting": metadata}, stateJSONMaxBytes)
	eventJSON := safePersist(map[string]any{
		"status": "waiting", "reason": waiting.Reason, "metadata": metadata,
	}, e.persistence.MaxBytes())

	checkpointed := false
	cancelledInTx := false
	committed, err := e.inCompletionTxCommitted(ctx, claim.RunID, func(q *store.Queries, events *runEventBuffer) error {
		events.scope(claim.OrgID)
		header, err := q.GetRunHeader(ctx, claim.RunID)
		if err != nil {
			return fmt.Errorf("read run header: %w", err)
		}
		if header.Status == "cancelled" {
			cancelledInTx = true
			return e.cancelRunningNodeInTx(ctx, q, events, claim, checkpointAt)
		}
		generation, err := claim.fence()
		if err != nil {
			return err
		}
		marked, err := q.MarkRunNodeWaiting(ctx, store.MarkRunNodeWaitingParams{
			RunID: claim.RunID, NodeID: claim.NodeID, ClaimGeneration: generation, StateJson: stateJSON,
		})
		if err != nil {
			return fmt.Errorf("mark waiting: %w", err)
		}
		if marked == 0 {
			return skipLostOutcome(ctx, q, claim, "waiting")
		}
		events.add(newEventID(), claim.RunID, claim.NodeID, "node.waiting", eventJSON, checkpointAt)
		// A claim may arrive after a retry wakeup became due. Replacing or
		// clearing it in the same checkpoint transaction prevents a human wait
		// from inheriting a retry clock and auto-resuming.
		if err := q.DeleteWakeup(ctx, claim.RowID); err != nil {
			return fmt.Errorf("clear execution wakeup: %w", err)
		}
		if wakeAt != nil {
			if err := q.UpsertWakeup(ctx, store.UpsertWakeupParams{
				RunNodeID: claim.RowID, WakeAt: wakeAt.UTC(), Reason: wakeReason,
			}); err != nil {
				return fmt.Errorf("schedule %s wakeup: %w", wakeReason, err)
			}
		}
		checkpointed = true
		return nil
	})
	if err == nil && committed && cancelledInTx {
		metricNodeCompletions.WithLabelValues("cancelled").Inc()
	}
	// Announce a tool approval only once the node is waiting, so a decision
	// made from the card can always requeue it.
	if err == nil && checkpointed && metadata["kind"] == "tool_approval" {
		e.dispatchToolApprovalRequested(ctx, claim, metadata)
	}
	return err
}

func (e *Engine) dispatchToolApprovalRequested(ctx context.Context, claim ClaimedNode, metadata map[string]any) {
	approvalID := waitingString(metadata["approvalId"])
	if approvalID == "" {
		return
	}
	workflowID := ""
	if wf, _, err := e.runWorkflow(ctx, store.New(e.pool), claim); err == nil && wf != nil {
		workflowID = wf.ID
	}
	e.DispatchAlert(ctx, claim.OrgID, "tool_approval.requested", map[string]any{
		"dedupeKey":    "tool_approval:" + approvalID,
		"approvalId":   approvalID,
		"paramsDigest": waitingString(metadata["paramsDigest"]),
		"runId":        claim.RunID,
		"nodeId":       claim.NodeID,
		"workflowId":   workflowID,
		"tool":         waitingString(metadata["tool"]),
		"expiresAt":    waitingString(metadata["deadlineAt"]),
	})
}

// processApprovalTimeout applies one exact persisted deadline generation.
// The per-run completion lock serializes it with manual resume/cancellation;
// the node predicates still form the durable CAS for duplicate HA sweepers.
func (e *Engine) processApprovalTimeout(
	ctx context.Context,
	runID, nodeID string,
	expectedWakeAt time.Time,
) (bool, error) {
	applied := false
	failedNode := false
	terminal := false
	err := e.inCompletionTx(ctx, runID, func(q *store.Queries, events *runEventBuffer) error {
		run, err := q.GetRunExecution(ctx, runID)
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return errSkipCommit
			}
			return fmt.Errorf("read approval run: %w", err)
		}
		if run.Status != "running" {
			return errSkipCommit
		}
		node, err := q.GetRunNode(ctx, store.GetRunNodeParams{RunID: runID, NodeID: nodeID})
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return errSkipCommit
			}
			return fmt.Errorf("read waiting approval: %w", err)
		}
		if node.Status != "waiting" {
			return errSkipCommit
		}
		var state map[string]any
		if err := json.Unmarshal(node.StateJson, &state); err != nil {
			return fmt.Errorf("decode waiting approval state: %w", err)
		}
		waiting, _ := state["waiting"].(map[string]any)
		if waiting["kind"] != "approval" {
			if err := q.DeleteWakeup(ctx, node.ID); err != nil {
				return fmt.Errorf("clear mismatched approval wakeup: %w", err)
			}
			return nil
		}
		if timeoutState, present := waiting["timeoutState"]; present && timeoutState != nil {
			if err := q.DeleteWakeup(ctx, node.ID); err != nil {
				return fmt.Errorf("clear handled approval wakeup: %w", err)
			}
			return nil
		}
		deadlineAt, _ := waiting["deadlineAt"].(string)
		deadline := domain.ParseAbsoluteInstant(deadlineAt)
		if deadline == nil {
			return fmt.Errorf("waiting approval %q has invalid deadlineAt %q", node.ID, deadlineAt)
		}
		if !deadline.Equal(expectedWakeAt) {
			// A stale delivery must never apply a newer generation. Repair the
			// durable clock to the currently persisted generation instead.
			if err := q.UpsertWakeup(ctx, store.UpsertWakeupParams{
				RunNodeID: node.ID, WakeAt: deadline.UTC(), Reason: "approval_timeout",
			}); err != nil {
				return fmt.Errorf("re-arm current approval deadline: %w", err)
			}
			return nil
		}

		policy, _ := waiting["onTimeout"].(string)
		if policy == "escalate" {
			escalateTo := strings.TrimSpace(waitingString(waiting["escalateTo"]))
			if escalateTo != "" {
				previousAssignee := strings.TrimSpace(waitingString(waiting["assignee"]))
				escalatedAt := e.eventNow()
				nextWaiting := make(map[string]any, len(waiting)+4)
				maps.Copy(nextWaiting, waiting)
				nextWaiting["assignee"] = escalateTo
				nextWaiting["timeoutState"] = "escalated"
				nextWaiting["escalatedAt"] = escalatedAt.Format("2006-01-02T15:04:05.000Z")
				if previousAssignee != "" {
					nextWaiting["escalatedFrom"] = previousAssignee
				}
				nextState := make(map[string]any, len(state))
				maps.Copy(nextState, state)
				nextState["waiting"] = nextWaiting
				updated, err := q.EscalateWaitingApprovalDeadline(ctx, store.EscalateWaitingApprovalDeadlineParams{
					RunID: runID, NodeID: nodeID, ExpectedDeadlineAt: deadlineAt,
					StateJson: safePersist(nextState, stateJSONMaxBytes),
				})
				if err != nil {
					return fmt.Errorf("escalate waiting approval: %w", err)
				}
				if updated == 0 {
					return errSkipCommit
				}
				if err := q.DeleteWakeup(ctx, node.ID); err != nil {
					return fmt.Errorf("clear escalated approval wakeup: %w", err)
				}
				payload := map[string]any{
					"deadlineAt": deadlineAt, "assignee": escalateTo, "waiting": nextWaiting,
				}
				if previousAssignee != "" {
					payload["previousAssignee"] = previousAssignee
				}
				events.add(newEventID(), runID, nodeID, "approval.escalated",
					safePersist(payload, e.persistence.MaxBytes()), escalatedAt)
				applied = true
				return nil
			}
		}

		if policy != "auto_reject" {
			policy = "fail"
		}
		autoRejected := policy == "auto_reject"
		code := "approval_timed_out"
		reason := "Approval deadline expired"
		eventType := "approval.timed_out"
		if autoRejected {
			code = "approval_auto_rejected"
			reason = "Approval automatically rejected at deadline"
			eventType = "approval.auto_rejected"
		}
		errorPayload := map[string]any{
			"code": code, "reason": reason, "deadlineAt": deadlineAt, "onTimeout": policy,
		}
		failedAt := e.eventNow()
		failed, err := q.FailWaitingApprovalDeadline(ctx, store.FailWaitingApprovalDeadlineParams{
			RunID: runID, NodeID: nodeID, ExpectedDeadlineAt: deadlineAt,
			ErrorJson: safePersist(errorPayload, deadLetterErrorMaxBytes), FinishedAt: &failedAt,
		})
		if err != nil {
			return fmt.Errorf("fail waiting approval: %w", err)
		}
		if failed == 0 {
			return errSkipCommit
		}
		failedNode = true
		if err := q.DeleteWakeup(ctx, node.ID); err != nil {
			return fmt.Errorf("clear failed approval wakeup: %w", err)
		}
		events.add(newEventID(), runID, nodeID, eventType, safePersist(map[string]any{
			"deadlineAt": deadlineAt, "onTimeout": policy, "error": errorPayload,
		}, e.persistence.MaxBytes()), failedAt)
		wf, _, _ := workflowFromRunInput(run.InputJson)
		if wf != nil && NodeFailureHandled(wf, nodeID) {
			term, err := e.scheduleDownstream(ctx, q, events, ClaimedNode{
				RowID: node.ID, RunID: runID, NodeID: nodeID, OrgID: run.OrgID,
			}, failedAt)
			if err != nil {
				return err
			}
			terminal = term
			applied = true
			return nil
		}
		statuses, err := e.nodeStatuses(ctx, q, runID)
		if err != nil {
			return err
		}
		failedNodes := 0
		for _, status := range statuses {
			if status == "failed" {
				failedNodes++
			}
		}
		if err := e.flipRunTerminal(ctx, q, events, runID, "failed",
			map[string]any{"failedNodes": failedNodes}, failedAt, nil); err != nil {
			return err
		}
		terminal = true
		applied = true
		return nil
	})
	if applied && err == nil {
		if failedNode {
			metricNodeCompletions.WithLabelValues("failed").Inc()
		}
		if terminal {
			e.DeliverParentNotifications(ctx, runID)
		}
	}
	return applied, err
}

func waitingString(value any) string {
	text, _ := value.(string)
	return text
}

// processApprovalNudge sends one bounded reminder while an approval node stays
// waiting, re-arms the next nudge or deadline wakeup atomically, and dispatches
// an approval.stalled alert strictly after the state transition commits.
func (e *Engine) processApprovalNudge(
	ctx context.Context,
	runID, nodeID string,
	expectedWakeAt time.Time,
) (bool, error) {
	applied := false
	var alertOrgID string
	var alertPayload map[string]any
	err := e.inCompletionTx(ctx, runID, func(q *store.Queries, events *runEventBuffer) error {
		run, err := q.GetRunExecution(ctx, runID)
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return errSkipCommit
			}
			return fmt.Errorf("read approval nudge run: %w", err)
		}
		if run.Status != "running" {
			return errSkipCommit
		}
		node, err := q.GetRunNode(ctx, store.GetRunNodeParams{RunID: runID, NodeID: nodeID})
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return errSkipCommit
			}
			return fmt.Errorf("read waiting approval for nudge: %w", err)
		}
		if node.Status != "waiting" {
			return errSkipCommit
		}
		var state map[string]any
		if err := json.Unmarshal(node.StateJson, &state); err != nil {
			return fmt.Errorf("decode waiting approval state: %w", err)
		}
		waiting, _ := state["waiting"].(map[string]any)
		if waiting["kind"] != "approval" || waiting["timeoutState"] != nil {
			if err := q.DeleteWakeup(ctx, node.ID); err != nil {
				return fmt.Errorf("clear mismatched nudge wakeup: %w", err)
			}
			return nil
		}
		nextNudgeAtStr := waitingString(waiting["nextNudgeAt"])
		persistedNudge := domain.ParseAbsoluteInstant(nextNudgeAtStr)
		deadlineStr := waitingString(waiting["deadlineAt"])
		deadline := domain.ParseAbsoluteInstant(deadlineStr)
		if persistedNudge == nil {
			if deadline != nil {
				return q.UpsertWakeup(ctx, store.UpsertWakeupParams{
					RunNodeID: node.ID, WakeAt: deadline.UTC(), Reason: "approval_timeout",
				})
			}
			return q.DeleteWakeup(ctx, node.ID)
		}
		if !persistedNudge.Equal(expectedWakeAt) {
			if deadline != nil && !persistedNudge.Before(*deadline) {
				return q.UpsertWakeup(ctx, store.UpsertWakeupParams{
					RunNodeID: node.ID, WakeAt: deadline.UTC(), Reason: "approval_timeout",
				})
			}
			return q.UpsertWakeup(ctx, store.UpsertWakeupParams{
				RunNodeID: node.ID, WakeAt: persistedNudge.UTC(), Reason: "approval_nudge",
			})
		}

		nudgedAt := e.eventNow().UTC()
		nudgeCount := payloadInt(waiting, "nudgeCount") + 1
		maxNudges := payloadInt(waiting, "maxNudges")
		if maxNudges <= 0 {
			maxNudges = domain.DefaultApprovalMaxNudges
		}
		nudgeEveryMS := int64(payloadInt(waiting, "nudgeEveryMs"))
		if nudgeEveryMS > 0 {
			nudgeEveryMS = domain.ClampApprovalNudgeEveryMS(nudgeEveryMS)
		}

		nextWaiting := make(map[string]any, len(waiting)+3)
		maps.Copy(nextWaiting, waiting)
		nextWaiting["nudgeCount"] = nudgeCount
		nextWaiting["lastNudgedAt"] = domain.FormatWaitingInstant(nudgedAt)
		delete(nextWaiting, "nextNudgeAt")

		var nextWakeAt *time.Time
		var nextWakeReason string
		if nudgeCount < maxNudges && nudgeEveryMS > 0 {
			candidate := nudgedAt.Add(time.Duration(nudgeEveryMS) * time.Millisecond).UTC()
			if deadline == nil || candidate.Before(*deadline) {
				nextWaiting["nextNudgeAt"] = domain.FormatWaitingInstant(candidate)
				nextWakeAt = &candidate
				nextWakeReason = "approval_nudge"
			}
		}
		if nextWakeAt == nil && deadline != nil {
			nextWakeAt = deadline
			nextWakeReason = "approval_timeout"
		}

		nextState := make(map[string]any, len(state))
		maps.Copy(nextState, state)
		nextState["waiting"] = nextWaiting
		updated, err := q.UpdateWaitingApprovalNudge(ctx, store.UpdateWaitingApprovalNudgeParams{
			RunID: runID, NodeID: nodeID, ExpectedNudgeAt: nextNudgeAtStr,
			StateJson: safePersist(nextState, stateJSONMaxBytes),
		})
		if err != nil {
			return fmt.Errorf("update waiting approval nudge: %w", err)
		}
		if updated == 0 {
			return errSkipCommit
		}
		if nextWakeAt != nil {
			if err := q.UpsertWakeup(ctx, store.UpsertWakeupParams{
				RunNodeID: node.ID, WakeAt: nextWakeAt.UTC(), Reason: nextWakeReason,
			}); err != nil {
				return fmt.Errorf("schedule next approval wakeup: %w", err)
			}
		} else {
			if err := q.DeleteWakeup(ctx, node.ID); err != nil {
				return fmt.Errorf("clear finished approval nudge wakeup: %w", err)
			}
		}

		eventPayload := map[string]any{
			"nudgeCount": nudgeCount,
			"maxNudges":  maxNudges,
			"nudgedAt":   nextWaiting["lastNudgedAt"],
		}
		if next, ok := nextWaiting["nextNudgeAt"]; ok {
			eventPayload["nextNudgeAt"] = next
		}
		if assignee := waitingString(nextWaiting["assignee"]); assignee != "" {
			eventPayload["assignee"] = assignee
		}
		events.scope(run.OrgID)
		events.add(newEventID(), runID, nodeID, "approval.nudged",
			safePersist(eventPayload, e.persistence.MaxBytes()), nudgedAt)

		workflowID := ""
		if wf, _, wfErr := workflowFromRunInput(run.InputJson); wfErr == nil && wf != nil {
			workflowID = wf.ID
		}
		alertOrgID = run.OrgID
		alertPayload = map[string]any{
			"dedupeKey":  fmt.Sprintf("approval_nudge:%s:%s:%d", runID, nodeID, nudgeCount),
			"runId":      runID,
			"nodeId":     nodeID,
			"workflowId": workflowID,
			"nudgeCount": nudgeCount,
			"maxNudges":  maxNudges,
			"title":      waitingString(nextWaiting["title"]),
			"assignee":   waitingString(nextWaiting["assignee"]),
			"deadlineAt": deadlineStr,
		}
		if since := domain.ParseAbsoluteInstant(waitingString(waiting["waitingSince"])); since != nil {
			alertPayload["waitingMs"] = nudgedAt.Sub(*since).Milliseconds()
		}
		applied = true
		return nil
	})
	if applied && err == nil && alertOrgID != "" {
		e.DispatchAlert(ctx, alertOrgID, "approval.stalled", alertPayload)
	}
	return applied, err
}

// ResumeRun completes one still-waiting node and queues its downstream
// work, all in one transaction. Approval and wait_until keep the
// contract's historical empty output — the decision lives in the run
// timeline, never in the node output.
func (e *Engine) ResumeRun(ctx context.Context, runID, nodeID string) error {
	return e.ResumeRunWithInput(ctx, runID, nodeID, nil, "")
}

// Resume sentinel errors the API maps to the contract's wire shapes.
var (
	ErrResumeTokenRequired = errors.New("resumeToken is required")
	ErrInvalidResumeToken  = resumetoken.ErrInvalid
)

// ResumeRunWithInput completes one still-waiting node. A human_form node
// REQUIRES the signed resume token (bound to org/run/node/purpose) and
// validates the input against the node's declared JSON-schema subset —
// the validated input becomes the node output. A webhook node also captures
// its authenticated resume payload as output; other waiting kinds keep the
// historical empty output and ignore input/token. Only a
// still-`waiting` node completes (the CAS guard), so a replayed token
// cannot double-write output or double-enqueue downstream work.
func (e *Engine) ResumeRunWithInput(ctx context.Context, runID, nodeID string, input map[string]any, token string) error {
	return e.ResumeRunAs(ctx, runID, nodeID, input, token, "")
}

// ResumeRunAs is ResumeRunWithInput by a known person. Whoever supplies a
// form or input becomes a requester of every tool approval downstream.
func (e *Engine) ResumeRunAs(ctx context.Context, runID, nodeID string, input map[string]any, token, actor string) error {
	finishedAt := e.eventNow()
	err := e.inCompletionTx(ctx, runID, func(q *store.Queries, events *runEventBuffer) error {
		run, err := q.GetRunExecution(ctx, runID)
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return fmt.Errorf("Run not found") //nolint:staticcheck // contract message is the wire contract
			}
			return fmt.Errorf("read run: %w", err)
		}
		wf, _, err := workflowFromRunInput(run.InputJson)
		if err != nil {
			return err
		}
		var target *domain.Node
		for index, node := range wf.Nodes {
			if node.ID == nodeID {
				target = &wf.Nodes[index]
				break
			}
		}
		if target == nil {
			return ErrResumeNodeNotFound
		}

		output := map[string]any{}
		if target.Type == "human_form" {
			if token == "" {
				return ErrResumeTokenRequired
			}
			if _, err := resumetoken.Verify(token, resumetoken.Binding{
				OrgID: run.OrgID, RunID: runID, NodeID: nodeID, Purpose: "human_form",
			}); err != nil {
				return err
			}
			schema := humanFormSchema(target.Config)
			if schema != nil {
				if problems := domain.ValidateInputValue(schema, input, "$"); len(problems) > 0 {
					return &InputValidationError{Errors: problems}
				}
			}
		}
		if target.Type == "human_form" || target.Type == "webhook" {
			maps.Copy(output, input)
		}

		rowID, err := q.MarkWaitingNodeSucceeded(ctx, store.MarkWaitingNodeSucceededParams{
			RunID: runID, NodeID: nodeID,
			StateJson:  safePersist(map[string]any{"output": output}, stateJSONMaxBytes),
			FinishedAt: &finishedAt,
		})
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return ErrResumeConflict
			}
			return fmt.Errorf("complete waiting node: %w", err)
		}
		if err := q.DeleteWakeup(ctx, rowID); err != nil {
			return fmt.Errorf("clear wakeup: %w", err)
		}
		if actor != "" && (target.Type == "human_form" || len(input) > 0) {
			if err := recordRunActor(ctx, q, runID, nodeID, "resume", actor); err != nil {
				return err
			}
		}
		eventPayload := json.RawMessage(`{}`)
		if target.Type == "human_form" || target.Type == "webhook" {
			eventPayload = safePersist(map[string]any{"output": output}, e.persistence.MaxBytes())
		}
		events.addAs(actor, newEventID(), runID, nodeID, "node.resumed", eventPayload, finishedAt)
		_, err = e.scheduleDownstream(ctx, q, events, ClaimedNode{RunID: runID, NodeID: nodeID}, finishedAt)
		return err
	})
	if err != nil {
		return err
	}
	// The resumed node may have been the child's last: hand off to a waiting
	// parent now instead of on the reconciler's next sweep.
	e.DeliverParentNotifications(ctx, runID)
	return nil
}

// Waiting-sweep bounds: one poll tick keeps draining fair batches until the
// backlog empties or the per-sweep budget is spent, so a mass expiry
// (downtime window) recovers in few ticks without an unbounded tick.
const (
	waitingSweepBatchSize = 50
	waitingSweepMaxPerRun = 2_000
)

// processDueWaitingWakeups dispatches each durable clock by reason: timers
// resume downstream work, while approval deadlines apply their terminal or
// escalation policy. Batches remain run-fair and bounded under backlog.
func (e *Engine) processDueWaitingWakeups(ctx context.Context, q *store.Queries) int {
	processed := 0
	for processed < waitingSweepMaxPerRun {
		due, err := q.ListDueWaitingWakeups(ctx, waitingSweepBatchSize)
		if err != nil || len(due) == 0 {
			return processed
		}
		progressed := 0
		for _, wakeup := range due {
			if ctx.Err() != nil {
				return processed
			}
			switch wakeup.Reason {
			case "approval_nudge":
				applied, err := e.processApprovalNudge(ctx, wakeup.RunID, wakeup.NodeID, wakeup.WakeAt)
				if err == nil {
					progressed++
					if applied {
						processed++
					}
				}
			case "approval_timeout":
				applied, err := e.processApprovalTimeout(ctx, wakeup.RunID, wakeup.NodeID, wakeup.WakeAt)
				if err == nil {
					progressed++
					if applied {
						processed++
					}
				}
			case "tool_approval_timeout":
				applied, err := e.expireToolApproval(ctx, wakeup.RunID, wakeup.NodeID)
				if err == nil {
					progressed++
					if applied {
						processed++
					}
				}
			case "wait_until":
				err := e.ResumeRun(ctx, wakeup.RunID, wakeup.NodeID)
				switch {
				case err == nil:
					processed++
					progressed++
				case errors.Is(err, ErrResumeConflict):
					// Another actor advanced it — the backlog still shrank.
					progressed++
				case errors.Is(err, ErrRunSnapshotInvalid):
					// No later sweep can interpret this immutable snapshot:
					// fail the timer durably instead of re-listing it forever.
					applied, failErr := e.failInvalidSnapshotTimer(ctx, wakeup.RunID, wakeup.NodeID, err)
					if failErr == nil {
						progressed++
						if applied {
							processed++
						}
					}
				}
			}
			// Infrastructure/config errors leave the clock for the next sweep.
		}
		if progressed == 0 {
			// Nothing moved (persistent failures): stop instead of spinning
			// on the same head-of-line batch within this tick.
			return processed
		}
		if len(due) < waitingSweepBatchSize {
			return processed
		}
	}
	return processed
}

// failInvalidSnapshotTimer settles a due wait_until whose run snapshot this
// executable cannot interpret, with the evidence a rejected claim commits:
// failed node, dead letter, node.failed event and failed run.
func (e *Engine) failInvalidSnapshotTimer(ctx context.Context, runID, nodeID string, cause error) (bool, error) {
	applied := false
	serr := serializeError(cause)
	err := e.inCompletionTx(ctx, runID, func(q *store.Queries, events *runEventBuffer) error {
		run, err := q.GetRunExecution(ctx, runID)
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return errSkipCommit
			}
			return fmt.Errorf("read timer run: %w", err)
		}
		if run.Status != "running" {
			return errSkipCommit
		}
		node, err := q.GetRunNode(ctx, store.GetRunNodeParams{RunID: runID, NodeID: nodeID})
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				return errSkipCommit
			}
			return fmt.Errorf("read waiting timer: %w", err)
		}
		failedAt := e.eventNow()
		failed, err := q.FailWaitingTimerNode(ctx, store.FailWaitingTimerNodeParams{
			RunID: runID, NodeID: nodeID,
			ErrorJson: safePersist(serr, deadLetterErrorMaxBytes), FinishedAt: &failedAt,
		})
		if err != nil {
			return fmt.Errorf("fail waiting timer: %w", err)
		}
		if failed == 0 {
			return errSkipCommit
		}
		if err := q.DeleteWakeup(ctx, node.ID); err != nil {
			return fmt.Errorf("clear failed timer wakeup: %w", err)
		}
		events.scope(run.OrgID)
		// Unfenced: this settled a waiting node, which no worker holds.
		claim := ClaimedNode{RowID: node.ID, RunID: runID, NodeID: nodeID, Attempt: node.Attempts.Int32, OrgID: run.OrgID}
		if err := e.insertDeadLetter(ctx, q, claim, run, serr); err != nil {
			return err
		}
		eventJSON, err := json.Marshal(map[string]any{"error": serr, "attempt": claim.Attempt})
		if err != nil {
			return fmt.Errorf("marshal timer failure: %w", err)
		}
		events.add(newEventID(), runID, nodeID, "node.failed", eventJSON, failedAt)
		statuses, err := e.nodeStatuses(ctx, q, runID)
		if err != nil {
			return err
		}
		failedNodes := 0
		for _, status := range statuses {
			if status == "failed" {
				failedNodes++
			}
		}
		if err := e.flipRunTerminal(ctx, q, events, runID, "failed",
			map[string]any{"failedNodes": failedNodes}, failedAt, nil); err != nil {
			return err
		}
		applied = true
		return nil
	})
	if applied && err == nil {
		metricNodeCompletions.WithLabelValues("failed").Inc()
		e.DeliverParentNotifications(ctx, runID)
	}
	return applied, err
}

// humanFormSchema projects the node's config.schema into the domain's
// InputSchema subset for resume-time validation.
func humanFormSchema(config map[string]any) *domain.InputSchema {
	raw, ok := config["schema"].(map[string]any)
	if !ok {
		return nil
	}
	encoded, err := json.Marshal(raw)
	if err != nil {
		return nil
	}
	var schema domain.InputSchema
	if err := json.Unmarshal(encoded, &schema); err != nil {
		return nil
	}
	if schema.Type == "" {
		schema.Type = "object"
	}
	return &schema
}
