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

// CancelRun commits the cancellation in one transaction under the run's
// completion lock. The write itself is a CAS: the API's status pre-read
// happens outside this lock, so a completion can commit in between —
// losing that race must never regress a terminal run to cancelled.
func (e *Engine) CancelRun(ctx context.Context, runID, actor string, reason any) error {
	return e.cancelRun(ctx, runID, actor, reason, nil)
}

// CancelWaitingApproval rejects an approval by cancelling its run, but only
// while nodeID still waits on that approval under the completion lock, so a
// concurrent approve can never be overturned.
func (e *Engine) CancelWaitingApproval(ctx context.Context, runID, nodeID, actor string, reason any) error {
	return e.cancelRun(ctx, runID, actor, reason, func(q *store.Queries) error {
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
}

func (e *Engine) cancelRun(ctx context.Context, runID, actor string, reason any, guard func(*store.Queries) error) error {
	if reason == nil {
		reason = map[string]any{}
	}
	cancelledAt := e.eventNow()
	stateJSON := safePersist(map[string]any{"cancelled": reason}, stateJSONMaxBytes)
	eventJSON := safePersist(reason, e.persistence.MaxBytes())

	tx, err := e.pool.Begin(ctx)
	if err != nil {
		return fmt.Errorf("begin: %w", err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(e.wrapTx(tx))
	if err := q.AcquireRunCompletionLock(ctx, runID); err != nil {
		return fmt.Errorf("acquire completion lock: %w", err)
	}
	if guard != nil {
		if err := guard(q); err != nil {
			return err
		}
	}
	cancelled, err := q.CancelRun(ctx, runID)
	if err != nil {
		return fmt.Errorf("cancel run: %w", err)
	}
	if cancelled == 0 {
		return ErrRunAlreadyTerminal
	}
	if _, err := q.CancelRunNodes(ctx, store.CancelRunNodesParams{
		RunID: runID, StateJson: stateJSON, FinishedAt: &cancelledAt,
	}); err != nil {
		return fmt.Errorf("cancel nodes: %w", err)
	}
	terminalEventID := newEventID()
	if err := e.finalizeSemanticRecoveryMonitoring(
		ctx, q, runID, "cancelled", terminalEventID, cancelledAt,
	); err != nil {
		return fmt.Errorf("finalize cancelled semantic recovery monitoring: %w", err)
	}
	// Last write before commit: the insert holds the run's event sequence row.
	if err := q.InsertRunEventAt(ctx, store.InsertRunEventAtParams{
		ID: terminalEventID, RunID: runID, Type: "run.cancelled",
		Payload: eventJSON, CreatedAt: &cancelledAt, Actor: domain.RunEventActorID(actor),
	}); err != nil {
		return fmt.Errorf("insert run.cancelled: %w", err)
	}
	if err := q.NotifyRunCancel(ctx, runID); err != nil {
		return fmt.Errorf("notify run cancel: %w", err)
	}
	if err := q.NotifyRunEvents(ctx, runID); err != nil {
		return fmt.Errorf("notify run events: %w", err)
	}
	if err := tx.Commit(ctx); err != nil {
		return fmt.Errorf("commit: %w", err)
	}
	// Signal same-process workers immediately; peer replicas wake via LISTEN.
	e.cancelInFlightRun(runID)
	// A cancelled subworkflow child settles its waiting parent the same
	// way any terminal child does; the reconciler is the durable backstop.
	e.DeliverParentNotifications(ctx, runID)
	return nil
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
	cancelled, err := q.CancelRunningRunNode(ctx, store.CancelRunningRunNodeParams{
		RunID:      claim.RunID,
		NodeID:     claim.NodeID,
		Attempt:    claim.Attempt,
		StateJson:  stateJSON,
		FinishedAt: &cancelledAt,
	})
	if err != nil {
		return fmt.Errorf("cancel running node: %w", err)
	}
	if cancelled == 0 {
		return errSkipCommit
	}
	if err := q.DeleteWakeup(ctx, claim.RowID); err != nil {
		return fmt.Errorf("clear wakeup: %w", err)
	}
	events.add(newEventID(), claim.RunID, claim.NodeID, "node.cancelled", eventJSON, cancelledAt)
	return nil
}
