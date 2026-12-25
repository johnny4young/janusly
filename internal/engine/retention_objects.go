// Deletes the stored files of purged runs and trigger events. A stored_objects
// row leaves only after its object is confirmed gone, so a crash or an
// unreachable store costs a retry and never the record of the file.
package engine

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strings"
	"sync"
	"time"

	"github.com/johnny4young/janusly/internal/objectstore"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	storedObjectsTable         = "stored_objects"
	storedObjectBatchSize      = 100
	storedObjectDeleters       = 8
	storedObjectPassTimeout    = 5 * time.Minute
	storedObjectOutageFailures = 8
)

var storedObjectDeleteTimeout = 10 * time.Second // test seam

// storedObjectPass counts one pass over the due rows.
type storedObjectPass struct {
	deleted, failed int
	// elsewhere counts files of purged owners that the active store does not
	// hold: it was changed or switched off since they were written.
	elsewhere  int
	firstError string
}

// runStoredObjectRetention is the retention runner's last data step.
func (e *Engine) runStoredObjectRetention(ctx context.Context, logger *slog.Logger) error {
	pass, err := e.sweepStoredObjects(ctx, storedObjectBatchSize, retentionMaxBatchesDefault)
	if ctxErr := ctx.Err(); ctxErr != nil {
		return ctxErr
	}
	if pass.deleted > 0 {
		logger.Info("retention deleted stored files of purged runs", "count", pass.deleted)
	}
	if pass.elsewhere > 0 {
		provider, location, _ := objectstore.Location()
		logger.Warn("keeping stored files of purged runs that belong to another object store",
			"count", pass.elsewhere, "activeProvider", provider, "activeLocation", location)
	}
	if err == nil && pass.failed > 0 {
		err = fmt.Errorf("%d stored files could not be deleted: %s", pass.failed, pass.firstError)
	}
	if err != nil {
		metricRetentionFailures.WithLabelValues(storedObjectsTable).Inc()
		logger.Error("stored file retention failed", "deleted", pass.deleted, "failed", pass.failed, "error", err)
	}
	return err
}

func (e *Engine) sweepStoredObjects(ctx context.Context, batchSize, maxBatches int) (storedObjectPass, error) {
	var pass storedObjectPass
	provider, location, locateErr := objectstore.Location()
	if !objectstore.Configured() {
		locateErr = nil
	}
	if locateErr != nil && location == "" {
		return pass, fmt.Errorf("locate object store: %w", locateErr)
	}
	limited, cancel := context.WithTimeout(ctx, storedObjectPassTimeout)
	defer cancel()
	for range maxBatches {
		claimed, err := e.claimStoredObjects(limited, provider, location, batchSize, locateErr)
		if limited.Err() != nil {
			break
		}
		if err != nil {
			return pass, fmt.Errorf("claim stored files: %w", err)
		}
		due := make([]store.ClaimStoredObjectsRow, 0, len(claimed))
		for _, row := range claimed {
			switch {
			case row.Orphaned && row.Reachable:
				due = append(due, row)
			case row.Orphaned:
				pass.elsewhere++
			}
		}
		result := deleteStoredObjects(limited, due)
		pass.failed += result.failed
		if pass.firstError == "" {
			pass.firstError = result.firstError
		}
		if len(result.deleted) > 0 {
			// Not the pass limit: these objects are already gone.
			if err := store.New(e.pool).DeleteStoredObjects(ctx, result.deleted); err != nil {
				return pass, fmt.Errorf("record deleted files: %w", err)
			}
			pass.deleted += len(result.deleted)
		}
		if len(claimed) < batchSize || result.storeDown() {
			break
		}
	}
	return pass, nil
}

// claimStoredObjects leases the next due rows in one short transaction, so no
// lock is held while the store answers. With locateErr, location is a prefix, and
// a file that belongs there fails the claim and stays due.
func (e *Engine) claimStoredObjects(ctx context.Context, provider, location string, batchSize int, locateErr error) ([]store.ClaimStoredObjectsRow, error) {
	tx, err := e.pool.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback(context.WithoutCancel(ctx)) }()
	q := store.New(e.wrapTx(tx))
	ids, err := q.LockDueStoredObjects(ctx, int32(batchSize))
	if err != nil || len(ids) == 0 {
		return nil, err
	}
	claimed, err := q.ClaimStoredObjects(ctx, store.ClaimStoredObjectsParams{Provider: provider, Location: location, Ids: ids})
	if err != nil {
		return nil, err
	}
	for _, row := range claimed {
		if locateErr != nil && row.Orphaned && strings.HasPrefix(row.Location, location) {
			return nil, fmt.Errorf("locate object store: %w", locateErr)
		}
	}
	return claimed, tx.Commit(ctx)
}

type storedObjectDeletes struct {
	deleted    []string
	failed     int
	firstError string
}

// storeDown tells an unreachable store from a few bad objects among good ones.
func (r *storedObjectDeletes) storeDown() bool {
	return len(r.deleted) == 0 && r.failed >= storedObjectOutageFailures
}

// deleteStoredObjects deletes what it can. A row it does not reach stays
// leased and comes back in a later pass.
func deleteStoredObjects(ctx context.Context, rows []store.ClaimStoredObjectsRow) *storedObjectDeletes {
	result := &storedObjectDeletes{}
	var mu sync.Mutex
	next := 0
	take := func() (store.ClaimStoredObjectsRow, bool) {
		mu.Lock()
		defer mu.Unlock()
		if next == len(rows) || ctx.Err() != nil || result.storeDown() {
			return store.ClaimStoredObjectsRow{}, false
		}
		next++
		return rows[next-1], true
	}
	var wg sync.WaitGroup
	for range min(storedObjectDeleters, len(rows)) {
		wg.Go(func() {
			for row, ok := take(); ok; row, ok = take() {
				err := deleteStoredObject(ctx, row)
				mu.Lock()
				switch {
				case err == nil:
					result.deleted = append(result.deleted, row.ID)
				case ctx.Err() == nil:
					result.failed++
					if result.firstError == "" {
						result.firstError = err.Error()
					}
				}
				mu.Unlock()
			}
		})
	}
	wg.Wait()
	return result
}

func deleteStoredObject(ctx context.Context, row store.ClaimStoredObjectsRow) error {
	folder := "/email/"
	if row.RootRunID.Valid {
		folder = "/pdf/"
	}
	// The table checks this too; archives and other tenants must stay out of
	// reach even of a hand-edited row.
	if !strings.HasPrefix(row.ObjectKey, "orgs/"+row.OrgID+folder) {
		return errors.New("stored object key is outside its owner's folder")
	}
	ctx, cancel := context.WithTimeout(ctx, storedObjectDeleteTimeout)
	defer cancel()
	if result := objectstore.Delete(ctx, row.Location, row.ObjectKey); !result.Ok {
		return errors.New(result.Error)
	}
	return nil
}
