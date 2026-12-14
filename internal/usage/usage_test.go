package usage

import (
	"context"
	"math"
	"strings"
	"testing"
)

func TestDBRecorderRejectsInvalidBillingNumbersBeforePersistence(t *testing.T) {
	negative := -1
	if err := NewDBRecorder(nil)(context.Background(), Record{TotalTokens: &negative}); err == nil ||
		!strings.Contains(err.Error(), "totalTokens") {
		t.Fatalf("negative tokens were not rejected before DB access: %v", err)
	}
	infinite := math.Inf(1)
	if err := NewDBRecorder(nil)(context.Background(), Record{CostUsd: &infinite}); err == nil ||
		!strings.Contains(err.Error(), "costUsd") {
		t.Fatalf("non-finite cost was not rejected before DB access: %v", err)
	}
}

func TestFireRecordsAChargedCallAfterItsRunIsCancelled(t *testing.T) {
	recorded := false
	SetRecorder(func(ctx context.Context, _ Record) error {
		recorded = ctx.Err() == nil
		return nil
	})
	t.Cleanup(func() { SetRecorder(nil) })
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	Fire(ctx, Record{OrgID: "org-cancelled"})
	if !recorded {
		t.Fatal("usage of a cancelled call was written with a dead context")
	}
}
