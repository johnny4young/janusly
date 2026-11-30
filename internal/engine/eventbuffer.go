// Ordered buffer for the run_events a completion-family transaction
// appends. Sites add rows in causal order; inCompletionTx flushes
// the whole buffer in ONE CopyFrom round trip right before the stream
// notify, instead of one INSERT per event. Payload bytes, ids, and
// created_at values are exactly what the per-row inserts produced, and the
// COPY takes seqs in buffer order, so batching changes round trips only,
// never history order or the stream's seq order.
package engine

import (
	"context"
	"encoding/json"
	"fmt"
	"time"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/store"
)

type runEventBuffer struct {
	rows []store.InsertRunEventsParams
	// orgID stamps every buffered row when the caller knows the tenant;
	// left empty, the insert trigger resolves it from the run row.
	orgID string
}

// scope records the tenant every later add carries.
func (b *runEventBuffer) scope(orgID string) { b.orgID = orgID }

// add appends one event the engine wrote on its own, with a node scope.
func (b *runEventBuffer) add(id, runID, nodeID, kind string, payload json.RawMessage, at time.Time) {
	b.addAs(domain.EngineActorID, id, runID, nodeID, kind, payload, at)
}

// addAs appends one event someone caused; an empty actor is the engine.
func (b *runEventBuffer) addAs(actor, id, runID, nodeID, kind string, payload json.RawMessage, at time.Time) {
	created := at
	b.rows = append(b.rows, store.InsertRunEventsParams{
		ID: id, RunID: runID, OrgID: b.orgID,
		NodeID: pgtype.Text{String: nodeID, Valid: nodeID != ""},
		Type:   kind, Payload: payload, CreatedAt: &created, Actor: domain.RunEventActorID(actor),
	})
}

// flush writes every buffered event in one COPY. Empty buffers no-op.
func (b *runEventBuffer) flush(ctx context.Context, q *store.Queries) error {
	if len(b.rows) == 0 {
		return nil
	}
	inserted, err := q.InsertRunEvents(ctx, b.rows)
	if err != nil {
		return fmt.Errorf("insert %d run events: %w", len(b.rows), err)
	}
	if inserted != int64(len(b.rows)) {
		return fmt.Errorf("insert run events: %d of %d rows landed", inserted, len(b.rows))
	}
	b.rows = b.rows[:0]
	return nil
}
