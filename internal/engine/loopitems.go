package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/store"
)

// LoopProgressSummary is the wire-facing per-item progress projection for a
// for_each loop node, exposed in DLQ detail and 409 confirmation errors.
type LoopProgressSummary struct {
	TotalCount        int    `json:"totalCount"`
	SucceededCount    int    `json:"succeededCount"`
	FailedCount       int    `json:"failedCount"`
	UnknownCount      int    `json:"unknownCount"`
	NotAttemptedCount int    `json:"notAttemptedCount"`
	Tool              string `json:"tool"`
}

// LoopReplayConfirmationError reports that replaying a for_each node requires
// explicit operator confirmation (for unknown write outcomes, changed inputs,
// or both) before the dead letter is claimed or the node is requeued.
type LoopReplayConfirmationError struct {
	Reason   string // "unknown_items" | "inputs_changed" | "both"
	Progress LoopProgressSummary
}

func (e *LoopReplayConfirmationError) Error() string {
	if message, ok := loopConfirmationMessages[e.Reason]; ok {
		return message
	}
	return loopConfirmationMessages["inputs_changed"]
}

var loopConfirmationMessages = map[string]string{
	"both":           "for_each replay requires confirming both changed loop inputs and retrying items with unknown write outcomes",
	"unknown_items":  "for_each replay requires confirming retry of items with unknown write outcomes",
	"inputs_changed": "for_each replay requires confirming changed loop inputs over previously succeeded items",
}

func (e *LoopReplayConfirmationError) Is(target error) bool {
	return target == ErrRedriveConflict
}

func loopProgressFromRow(row store.GetRunLoopItemSummaryRow, fallbackTool string) LoopProgressSummary {
	total := int(row.TotalCount)
	succeeded := int(row.SucceededCount)
	failed := int(row.FailedCount)
	unknown := int(row.UnknownCount)
	inFlight := int(row.InFlightCount)
	notAttempted := max(0, total-succeeded-failed-unknown-inFlight)
	tool := row.Tool
	if tool == "" {
		tool = fallbackTool
	}
	return LoopProgressSummary{
		TotalCount:        total,
		SucceededCount:    succeeded,
		FailedCount:       failed,
		UnknownCount:      unknown,
		NotAttemptedCount: notAttempted,
		Tool:              tool,
	}
}

func loopNodeFromWorkflow(workflowJSON []byte, nodeID string) *domain.Node {
	if len(workflowJSON) == 0 {
		return nil
	}
	var wf domain.Workflow
	if err := json.Unmarshal(workflowJSON, &wf); err != nil {
		return nil
	}
	for i := range wf.Nodes {
		if wf.Nodes[i].ID == nodeID {
			return &wf.Nodes[i]
		}
	}
	return nil
}

func rawWorkflowFromRunInput(inputJSON []byte) []byte {
	if len(inputJSON) == 0 {
		return nil
	}
	var env struct {
		Workflow json.RawMessage `json:"workflow"`
	}
	if json.Unmarshal(inputJSON, &env) != nil || len(env.Workflow) == 0 || string(env.Workflow) == "null" {
		return nil
	}
	return env.Workflow
}

// QueryLoopProgress returns a for_each loop node's persisted item summary, or
// nil when the node is not a loop that writes.
func QueryLoopProgress(ctx context.Context, q *store.Queries, orgID, runID, nodeID string, nodeJSON []byte) *LoopProgressSummary {
	row, err := q.GetRunLoopItemSummary(ctx, store.GetRunLoopItemSummaryParams{
		OrgID: orgID, RunID: runID, NodeID: nodeID,
	})
	if err != nil || !row.HasLoopState {
		return nil
	}
	fallbackTool := ""
	if len(nodeJSON) > 0 {
		var node domain.Node
		if json.Unmarshal(nodeJSON, &node) == nil {
			fallbackTool, _ = node.Config["tool"].(string)
		}
	}
	summary := loopProgressFromRow(row, fallbackTool)
	return &summary
}

// CheckLoopReplay reports the confirmation RedriveDeadLetterWithOptions would
// demand, for callers that must settle their own state before the redrive.
func (e *Engine) CheckLoopReplay(ctx context.Context, orgID, deadLetterID string, opts RedriveOptions) error {
	q := store.New(e.pool)
	deadLetter, err := q.GetDeadLetter(ctx, store.GetDeadLetterParams{ID: deadLetterID, OrgID: orgID})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return ErrDeadLetterNotFound
		}
		return fmt.Errorf("read dead letter: %w", err)
	}
	return checkDeadLetterLoopReplay(ctx, q, orgID, deadLetter, opts)
}

func checkDeadLetterLoopReplay(ctx context.Context, q *store.Queries, orgID string, deadLetter store.GetDeadLetterRow, opts RedriveOptions) error {
	effectiveWorkflow := opts.FixWorkflowJSON
	if len(effectiveWorkflow) == 0 {
		if run, runErr := q.GetRun(ctx, store.GetRunParams{ID: deadLetter.RunID, OrgID: orgID}); runErr == nil {
			effectiveWorkflow = rawWorkflowFromRunInput(run.InputJson)
		}
		if len(effectiveWorkflow) == 0 {
			effectiveWorkflow = deadLetter.WorkflowJson
		}
	}
	return checkLoopReplayConfirmation(ctx, q, orgID, deadLetter.RunID, deadLetter.NodeID, effectiveWorkflow, opts)
}

func checkLoopReplayConfirmation(
	ctx context.Context,
	q *store.Queries,
	orgID, runID, nodeID string,
	effectiveWorkflowJSON []byte,
	opts RedriveOptions,
) error {
	row, err := q.GetRunLoopItemSummary(ctx, store.GetRunLoopItemSummaryParams{
		OrgID: orgID, RunID: runID, NodeID: nodeID,
	})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil
		}
		return fmt.Errorf("read loop item summary: %w", err)
	}
	if !row.HasLoopState {
		return nil
	}

	node := loopNodeFromWorkflow(effectiveWorkflowJSON, nodeID)
	fallbackTool := ""
	if node != nil {
		fallbackTool, _ = node.Config["tool"].(string)
	}
	progress := loopProgressFromRow(row, fallbackTool)

	needsUnknown := progress.UnknownCount > 0 && !opts.ConfirmUnknownItems
	needsInputs := false
	if !opts.ConfirmChangedInputs {
		if row.NodeErrorCode == "LOOP_INPUTS_CHANGED" {
			needsInputs = true
		} else if progress.SucceededCount > 0 && row.LoopConfigDigest != "" && node != nil && node.Type == "loop" {
			if domain.LoopConfigDigest(node.Config) != row.LoopConfigDigest {
				needsInputs = true
			}
		}
	}

	switch {
	case needsUnknown && needsInputs:
		return &LoopReplayConfirmationError{Reason: "both", Progress: progress}
	case needsUnknown:
		return &LoopReplayConfirmationError{Reason: "unknown_items", Progress: progress}
	case needsInputs:
		return &LoopReplayConfirmationError{Reason: "inputs_changed", Progress: progress}
	default:
		return nil
	}
}

func (e *Engine) newLoopItemStore(claim ClaimedNode) *executors.LoopItemStore {
	return &executors.LoopItemStore{
		StartExecution: func(ctx context.Context, itemCount int, configDigest string) (executors.LoopExecutionState, error) {
			tx, err := e.pool.Begin(ctx)
			if err != nil {
				return executors.LoopExecutionState{}, fmt.Errorf("begin loop start: %w", err)
			}
			defer func() { _ = tx.Rollback(ctx) }()
			q := store.New(e.wrapTx(tx))

			executionID := e.newID()
			claimed, err := q.ClaimRunLoopExecution(ctx, store.ClaimRunLoopExecutionParams{
				OrgID:           claim.OrgID,
				RunID:           claim.RunID,
				NodeID:          claim.NodeID,
				ExecutionID:     pgtype.Text{String: executionID, Valid: true},
				ItemCount:       pgtype.Int4{Int32: int32(itemCount), Valid: true},
				ConfigDigest:    pgtype.Text{String: configDigest, Valid: configDigest != ""},
				ClaimGeneration: claim.generation,
			})
			if errors.Is(err, pgx.ErrNoRows) {
				return executors.LoopExecutionState{}, executors.ErrLoopSuperseded
			}
			if err != nil {
				return executors.LoopExecutionState{}, fmt.Errorf("claim loop execution: %w", err)
			}
			if _, err := q.PromoteInFlightLoopItemsToUnknown(ctx, store.PromoteInFlightLoopItemsToUnknownParams{
				OrgID:       claim.OrgID,
				RunID:       claim.RunID,
				NodeID:      claim.NodeID,
				ExecutionID: executionID,
			}); err != nil {
				return executors.LoopExecutionState{}, fmt.Errorf("promote in-flight loop items: %w", err)
			}
			rows, err := q.ListRunLoopItems(ctx, store.ListRunLoopItemsParams{
				OrgID:  claim.OrgID,
				RunID:  claim.RunID,
				NodeID: claim.NodeID,
			})
			if err != nil {
				return executors.LoopExecutionState{}, fmt.Errorf("list loop items: %w", err)
			}
			if err := tx.Commit(ctx); err != nil {
				return executors.LoopExecutionState{}, fmt.Errorf("commit loop start: %w", err)
			}
			items := make([]executors.LoopItemCheckpoint, 0, len(rows))
			for _, row := range rows {
				var decoded any
				if len(row.ResultJson) > 0 {
					_ = json.Unmarshal(row.ResultJson, &decoded)
				}
				items = append(items, executors.LoopItemCheckpoint{
					Index:           int(row.ItemIndex),
					Tool:            row.Tool,
					InputHash:       row.InputHash,
					Status:          row.Status,
					Result:          decoded,
					ResultTruncated: row.ResultTruncated,
				})
			}
			return executors.LoopExecutionState{
				ExecutionID:          executionID,
				ConfirmChangedInputs: claimed.ConfirmChangedInputs,
				ConfirmUnknownItems:  claimed.ConfirmUnknownItems,
				Items:                items,
			}, nil
		},
		MarkInFlight: func(ctx context.Context, executionID string, item executors.LoopItemCheckpoint) (bool, error) {
			n, err := store.New(e.pool).MarkRunLoopItemInFlight(ctx, store.MarkRunLoopItemInFlightParams{
				RunID:       claim.RunID,
				NodeID:      claim.NodeID,
				ItemIndex:   int32(item.Index),
				OrgID:       claim.OrgID,
				Tool:        item.Tool,
				InputHash:   item.InputHash,
				ExecutionID: executionID,
			})
			if err != nil {
				return false, err
			}
			return n > 0, nil
		},
		SaveOutcome: func(ctx context.Context, executionID string, item executors.LoopItemCheckpoint) (bool, error) {
			var resultJSON []byte
			if item.Status == "succeeded" {
				encoded, err := json.Marshal(item.Result)
				if err != nil {
					return false, fmt.Errorf("marshal loop item result: %w", err)
				}
				resultJSON = encoded
			}
			n, err := store.New(e.pool).SaveRunLoopItemOutcome(ctx, store.SaveRunLoopItemOutcomeParams{
				OrgID:           claim.OrgID,
				RunID:           claim.RunID,
				NodeID:          claim.NodeID,
				ItemIndex:       int32(item.Index),
				ExecutionID:     executionID,
				Status:          item.Status,
				ResultJson:      resultJSON,
				ResultTruncated: item.ResultTruncated,
			})
			if err != nil {
				return false, err
			}
			return n > 0, nil
		},
		SettleReplay: func(ctx context.Context, executionID string, configDigest string) error {
			return store.New(e.pool).SettleRunLoopReplay(ctx, store.SettleRunLoopReplayParams{
				OrgID:        claim.OrgID,
				RunID:        claim.RunID,
				NodeID:       claim.NodeID,
				ExecutionID:  pgtype.Text{String: executionID, Valid: true},
				ConfigDigest: pgtype.Text{String: configDigest, Valid: configDigest != ""},
			})
		},
	}
}
