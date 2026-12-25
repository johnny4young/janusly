// Package storedobject stores the files that belong to a run or an inbound
// event. Each file is recorded before it is uploaded, so the retention sweep
// can delete it once its owner is gone.
package storedobject

import (
	"context"
	"fmt"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/objectstore"
	"github.com/johnny4young/janusly/internal/store"
)

// Owner is the run or the trigger event a file is deleted with; exactly one of
// the two ids is set.
type Owner struct {
	OrgID, RunID, TriggerEventID string
}

// Put records the object and then uploads it. The key must be new on every
// call: a repeated one fails here instead of sharing a file between owners. An
// error means that the file could not be recorded, so nothing was uploaded.
func Put(ctx context.Context, q *store.Queries, owner Owner, key string, body []byte, contentType string) (objectstore.PutResult, error) {
	if !objectstore.Configured() || len(body) == 0 {
		return objectstore.Put(ctx, "", key, body, contentType), nil
	}
	provider, location, err := objectstore.PrepareLocation()
	if err != nil {
		return objectstore.PutResult{Provider: provider, Error: "object store location unavailable"},
			fmt.Errorf("prepare object store: %w", err)
	}
	if !objectstore.ValidKey(key) {
		return objectstore.PutResult{Provider: provider, Error: "object store key invalid"}, nil
	}
	if err := q.InsertStoredObject(ctx, store.InsertStoredObjectParams{
		ID: uuid.NewString(), OrgID: owner.OrgID,
		RunID:          pgtype.Text{String: owner.RunID, Valid: owner.RunID != ""},
		TriggerEventID: pgtype.Text{String: owner.TriggerEventID, Valid: owner.TriggerEventID != ""},
		Provider:       provider, Location: location, ObjectKey: key,
	}); err != nil {
		return objectstore.PutResult{Provider: provider, Error: "stored object could not be recorded"},
			fmt.Errorf("record stored object: %w", err)
	}
	return objectstore.Put(ctx, "", key, body, contentType), nil
}
