package engine

import (
	"context"
	"encoding/json"
	"log/slog"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/store"
)

// stepEventActor is who writes a step's executor events: the agent step for
// agents, the engine otherwise.
func stepEventActor(node domain.Node) string {
	if executors.IsAgentStep(node.Type) {
		return domain.AgentStepActorID(node.ID)
	}
	return domain.EngineActorID
}

// recordWriteAttempt marks the one write an explicit write step is about to
// dispatch, so the run map can say whether it is spent. Agents record their
// own lease. Like executor events it never blocks execution.
func (d *Dispatcher) recordWriteAttempt(ctx context.Context, q *store.Queries, claim ClaimedNode, node domain.Node, rendered map[string]any, dryRun bool) {
	if dryRun || executors.IsAgentStep(node.Type) || !executors.HoldsWriteLease(domain.Node{ID: node.ID, Type: node.Type, Config: rendered}) {
		return
	}
	payload, _ := json.Marshal(map[string]any{"attempt": claim.Attempt})
	at := d.engine.eventNow()
	if err := q.InsertRunEventAt(ctx, store.InsertRunEventAtParams{
		ID: newEventID(), RunID: claim.RunID, OrgID: claim.OrgID,
		NodeID: pgtype.Text{String: claim.NodeID, Valid: true},
		Type:   "node.write.attempted", Payload: payload, CreatedAt: &at, Actor: domain.EngineActorID,
	}); err != nil && ctx.Err() == nil {
		slog.Warn("write attempt event not recorded", "runId", claim.RunID, "nodeId", claim.NodeID, "error", err)
	}
}
