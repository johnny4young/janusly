package orgcatalog

import (
	"context"
	"errors"
	"time"

	"github.com/jackc/pgx/v5/pgconn"
)

// SyncAttempts bounds how often a sync transaction replays after PostgreSQL
// aborts it as a deadlock victim or serialization failure.
const SyncAttempts = 3

var syncRetryDelay = 25 * time.Millisecond

// IsContended reports whether err is a deadlock (40P01) or serialization
// failure (40001), which leave nothing committed and succeed on replay.
func IsContended(err error) bool {
	var pgErr *pgconn.PgError
	return errors.As(err, &pgErr) && (pgErr.Code == "40P01" || pgErr.Code == "40001")
}

// RetryContended runs tx, a whole transaction, up to SyncAttempts times while
// it fails with a contended error, and returns the last error.
func RetryContended(ctx context.Context, tx func() error) error {
	delay := syncRetryDelay
	for attempt := 1; ; attempt++ {
		err := tx()
		if attempt >= SyncAttempts || !IsContended(err) {
			return err
		}
		select {
		case <-time.After(delay):
		case <-ctx.Done():
			return err
		}
		delay *= 2
	}
}
