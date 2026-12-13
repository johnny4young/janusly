package orgcatalog

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5/pgconn"
)

func TestRetryContendedReplaysOnlyDeadlocksAndSerializationFailures(t *testing.T) {
	prev := syncRetryDelay
	syncRetryDelay = 0
	t.Cleanup(func() { syncRetryDelay = prev })
	cases := map[string]struct {
		errs      []error
		wantCalls int
		wantErr   bool
	}{
		"deadlock then success":      {errs: []error{&pgconn.PgError{Code: "40P01"}, nil}, wantCalls: 2},
		"serialization then success": {errs: []error{fmt.Errorf("commit: %w", &pgconn.PgError{Code: "40001"}), nil}, wantCalls: 2},
		"deadlock every attempt": {
			errs:      []error{&pgconn.PgError{Code: "40P01"}, &pgconn.PgError{Code: "40P01"}, &pgconn.PgError{Code: "40P01"}, nil},
			wantCalls: SyncAttempts, wantErr: true,
		},
		"validation error": {errs: []error{ErrInvalidInput, nil}, wantCalls: 1, wantErr: true},
		"unique violation": {errs: []error{&pgconn.PgError{Code: "23505"}, nil}, wantCalls: 1, wantErr: true},
	}
	for name, tc := range cases {
		t.Run(name, func(t *testing.T) {
			calls := 0
			err := RetryContended(context.Background(), func() error {
				calls++
				return tc.errs[calls-1]
			})
			if calls != tc.wantCalls || (err != nil) != tc.wantErr {
				t.Fatalf("calls=%d err=%v, want calls=%d wantErr=%v", calls, err, tc.wantCalls, tc.wantErr)
			}
		})
	}
}

func TestSourceConflictErrorNamesOwnersAndHowToTakeOver(t *testing.T) {
	err := &SourceConflictError{Source: "git", Owners: []SourceOwner{{"sre", "hr"}}, Total: 3}
	if !errors.Is(err, ErrSourceConflict) {
		t.Fatal("SourceConflictError must wrap ErrSourceConflict")
	}
	want := `entries owned by another source: sre (hr) and 2 more; set reassignSource to move them to "git"`
	if got := err.Error(); !strings.Contains(got, want) {
		t.Fatalf("message %q, want %q", got, want)
	}
}
