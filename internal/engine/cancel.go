// Run cancellation flips the run and pending/queued/waiting nodes to cancelled,
// signals workers via janusly_run_cancel (plus heartbeat fallback) to abort
// in-flight nodes as cancelled, and appends one run.cancelled event.
package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/store"
)

// ErrRunAlreadyTerminal reports a cancel that lost the race against a
// terminal completion: the run reached succeeded/failed/timed_out (or was
// already cancelled) before the cancellation write.
var ErrRunAlreadyTerminal = errors.New("run is already terminal")

const (
	subworkflowCancelCascadeTimeout  = 15 * time.Second
	subworkflowCancelCascadeMaxNodes = 1000
)

// CancelResult summarizes a committed run cancellation.
type CancelResult struct {
	CancelledChildren int
}

// CancelRun commits the cancellation in one transaction under the run's
// completion lock and cascades to active subworkflow descendants.
func (e *Engine) CancelRun(ctx context.Context, runID, actor string, reason any) error {
	_, err := e.CancelRunWithResult(ctx, runID, actor, reason)
	return err
}

// CancelRunWithResult commits the cancellation and returns the number of
// active subworkflow descendants cancelled by the post-commit cascade.
func (e *Engine) CancelRunWithResult(ctx context.Context, runID, actor string, reason any) (CancelResult, error) {
	return e.cancelRun(ctx, runID, actor, reason, nil)
}

// CancelWaitingApproval rejects an approval by cancelling its run (and any
// active subworkflow descendants), but only while nodeID still waits on that
// approval under the completion lock.
func (e *Engine) CancelWaitingApproval(ctx context.Context, runID, nodeID, actor string, reason any) error {
	_, err := e.cancelRun(ctx, runID, actor, reason, func(q *store.Queries) error {
		node, err := q.GetRunNode(ctx, store.GetRunNodeParams{RunID: runID, NodeID: nodeID})
		if errors.Is(err, pgx.ErrNoRows) {
			return ErrResumeNodeNotFound
		}
		if err != nil {
			return fmt.Errorf("read approval node: %w", err)
		}
		var state struct {
			Waiting struct {
				Kind string `json:"kind"`
			} `json:"waiting"`
		}
		_ = json.Unmarshal(node.StateJson, &state)
		if node.Status != "waiting" || state.Waiting.Kind != "approval" {
			return ErrResumeConflict
		}
		return nil
	})
	return err
}

func (e *Engine) cancelRun(ctx context.Context, runID, actor string, reason any, guard func(*store.Queries) error) (CancelResult, error) {
	orgID, err := e.cancelRunSingle(ctx, runID, actor, reason, guard)
	if err != nil {
		return CancelResult{}, err
	}
	cancelledChildren := e.cascadeCancelSubworkflowChildren(ctx, orgID, runID, actor)
	return CancelResult{CancelledChildren: cancelledChildren}, nil
}

func (e *Engine) cancelRunSingle(ctx context.Context, runID, actor string, reason any, guard func(*store.Queries) error) (string, error) {
	if reason == nil {
		reason = map[string]any{}
	}
	cancelledAt := e.eventNow()
	stateJSON := safePersist(map[string]any{"cancelled": reason}, stateJSONMaxBytes)
	eventJSON := safePersist(reason, e.persistence.MaxBytes())

	tx, err := e.pool.Begin(ctx)
	if err != nil {
		return "", fmt.Errorf("begin: %w", err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(e.wrapTx(tx))
	if err := q.AcquireRunCompletionLock(ctx, runID); err != nil {
		return "", fmt.Errorf("acquire completion lock: %w", err)
	}
	if guard != nil {
		if err := guard(q); err != nil {
			return "", err
		}
	}
	owner, err := q.GetRunOwner(ctx, runID)
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return "", ErrRunAlreadyTerminal
		}
		return "", fmt.Errorf("read run owner: %w", err)
	}
	cancelled, err := q.CancelRun(ctx, runID)
	if err != nil {
		return "", fmt.Errorf("cancel run: %w", err)
	}
	if cancelled == 0 {
		return "", ErrRunAlreadyTerminal
	}
	if _, err := q.CancelRunNodes(ctx, store.CancelRunNodesParams{
		RunID: runID, StateJson: stateJSON, FinishedAt: &cancelledAt,
	}); err != nil {
		return "", fmt.Errorf("cancel nodes: %w", err)
	}
	terminalEventID := newEventID()
	if err := e.finalizeSemanticRecoveryMonitoring(
		ctx, q, runID, "cancelled", terminalEventID, cancelledAt,
	); err != nil {
		return "", fmt.Errorf("finalize cancelled semantic recovery monitoring: %w", err)
	}
	// Last write before commit: the insert holds the run's event sequence row.
	if err := q.InsertRunEventAt(ctx, store.InsertRunEventAtParams{
		ID: terminalEventID, RunID: runID, Type: "run.cancelled",
		Payload: eventJSON, CreatedAt: &cancelledAt, Actor: domain.RunEventActorID(actor),
	}); err != nil {
		return "", fmt.Errorf("insert run.cancelled: %w", err)
	}
	if err := q.NotifyRunCancel(ctx, runID); err != nil {
		return "", fmt.Errorf("notify run cancel: %w", err)
	}
	if err := q.NotifyRunEvents(ctx, runID); err != nil {
		return "", fmt.Errorf("notify run events: %w", err)
	}
	if err := tx.Commit(ctx); err != nil {
		return "", fmt.Errorf("commit: %w", err)
	}
	// Signal same-process workers immediately; peer replicas wake via LISTEN.
	e.cancelInFlightRun(runID)
	// A cancelled subworkflow child settles its waiting parent the same
	// way any terminal child does; the reconciler is the durable backstop.
	e.DeliverParentNotifications(ctx, runID)
	return owner.OrgID, nil
}

// cascadeCancelSubworkflowChildren walks subworkflow descendants via bounded BFS
// after the parent cancel commits. Each child cancels in its own transaction to
// avoid deadlocking with child->parent settlement; errors are logged and left to
// the reconciler so the committed parent cancel never returns an error.
func (e *Engine) cascadeCancelSubworkflowChildren(ctx context.Context, orgID, rootRunID, actor string) int {
	cascadeCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), subworkflowCancelCascadeTimeout)
	defer cancel()

	queue := []string{rootRunID}
	visited := map[string]bool{rootRunID: true}
	cancelled, truncated := 0, false
	q := store.New(e.pool)

	for len(queue) > 0 {
		parentRunID := queue[0]
		queue = queue[1:]
		children, err := q.ListSubworkflowChildren(cascadeCtx, store.ListSubworkflowChildrenParams{
			OrgID:       orgID,
			ParentRunID: parentRunID,
		})
		if err != nil {
			slog.Warn("list subworkflow children for cancel cascade failed",
				"rootRunId", rootRunID, "parentRunId", parentRunID, "error", err)
			continue
		}
		for _, child := range children {
			if visited[child.ID] {
				continue
			}
			if len(visited) >= subworkflowCancelCascadeMaxNodes {
				if !truncated {
					truncated = true
					slog.Warn("subworkflow cancel cascade truncated; the reconciler cancels the rest",
						"rootRunId", rootRunID, "maxNodes", subworkflowCancelCascadeMaxNodes)
				}
				continue
			}
			visited[child.ID] = true
			// Enqueue even terminal intermediates (e.g. failed) so live
			// grandchildren beneath them are still reached and cancelled.
			queue = append(queue, child.ID)
			// A failed child can be redriven: its lock waits out a redrive
			// in flight, and the CAS refuses it if none was.
			if isTerminalRunStatus(child.Status) && child.Status != "failed" {
				continue
			}
			childReason := map[string]any{
				"reason":      "parent_run_cancelled",
				"parentRunId": rootRunID,
			}
			if _, err := e.cancelRunSingle(cascadeCtx, child.ID, actor, childReason, nil); err != nil {
				if !errors.Is(err, ErrRunAlreadyTerminal) {
					slog.Warn("cascade cancel subworkflow child failed",
						"rootRunId", rootRunID, "childRunId", child.ID, "error", err)
				}
				continue
			}
			cancelled++
		}
	}
	return cancelled
}

// cancelledNodeFacts keeps what an aborted node already did: its partial output
// and whether a write may have reached the outside world.
func (e *Engine) cancelledNodeFacts(claim ClaimedNode) (stateJSON, eventJSON json.RawMessage) {
	facts := map[string]any{"reason": "run_cancelled"}
	if abortedAfterWrite(claim.cancelledErr) {
		facts["writeSide"] = true
	}
	state := map[string]any{"cancelled": facts}
	if _, waiting := claim.cancelledOutput.(executors.Waiting); !waiting && claim.cancelledOutput != nil {
		state["output"] = claim.cancelledOutput
	}
	return safePersist(state, stateJSONMaxBytes), safePersist(facts, e.persistence.MaxBytes())
}

func (e *Engine) cancelClaim(ctx context.Context, claim ClaimedNode, logger *slog.Logger) {
	if err := e.persistOutcome(ctx, logger, "cancel", claim, func() error {
		return e.cancelRunningNode(ctx, claim)
	}); err != nil {
		logger.Error("cancel running node failed", "runId", claim.RunID, "nodeId", claim.NodeID, "error", err)
	}
}

func (e *Engine) cancelRunningNode(ctx context.Context, claim ClaimedNode) error {
	_, err := e.cancelRunningNodeCommitted(ctx, claim)
	return err
}

func (e *Engine) cancelRunningNodeCommitted(ctx context.Context, claim ClaimedNode) (bool, error) {
	cancelledAt := e.eventNow()
	committed, err := e.inCompletionTxCommitted(ctx, claim.RunID, func(q *store.Queries, events *runEventBuffer) error {
		events.scope(claim.OrgID)
		header, err := q.GetRunHeader(ctx, claim.RunID)
		if err != nil {
			return fmt.Errorf("read run header: %w", err)
		}
		if header.Status != "cancelled" {
			return errSkipCommit
		}
		return e.cancelRunningNodeInTx(ctx, q, events, claim, cancelledAt)
	})
	if err != nil {
		return false, err
	}
	if committed {
		metricNodeCompletions.WithLabelValues("cancelled").Inc()
	}
	return committed, nil
}

func (e *Engine) cancelRunningNodeInTx(
	ctx context.Context, q *store.Queries, events *runEventBuffer, claim ClaimedNode, cancelledAt time.Time,
) error {
	stateJSON, eventJSON := e.cancelledNodeFacts(claim)
	generation, err := claim.fence()
	if err != nil {
		return err
	}
	cancelled, err := q.CancelRunningRunNode(ctx, store.CancelRunningRunNodeParams{
		RunID:           claim.RunID,
		NodeID:          claim.NodeID,
		ClaimGeneration: generation,
		StateJson:       stateJSON,
		FinishedAt:      &cancelledAt,
	})
	if err != nil {
		return fmt.Errorf("cancel running node: %w", err)
	}
	if cancelled == 0 {
		return skipLostOutcome(ctx, q, claim, "cancel")
	}
	if err := q.DeleteWakeup(ctx, claim.RowID); err != nil {
		return fmt.Errorf("clear wakeup: %w", err)
	}
	events.add(newEventID(), claim.RunID, claim.NodeID, "node.cancelled", eventJSON, cancelledAt)
	return nil
}
