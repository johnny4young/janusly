//go:build integration

package runstart

import (
	"context"
	"errors"
	"fmt"
	"os"
	"sync"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
)

func integrationPool(t *testing.T) *pgxpool.Pool {
	t.Helper()
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	pool, err := pgxpool.New(context.Background(), dsn)
	if err != nil {
		t.Fatalf("connect: %v", err)
	}
	t.Cleanup(pool.Close)
	return pool
}

func TestStartIdempotencyVerification(t *testing.T) {
	pool := integrationPool(t)
	eng := engine.New(pool)
	svc := Service{Engine: eng, Pool: pool, NewID: uuid.NewString}
	ctx := t.Context()
	org := fmt.Sprintf("org-runstart-idem-%d", time.Now().UnixNano())

	wfA := &domain.Workflow{
		DSLVersion: "1.0", ID: "wf-a-" + org, Name: "Workflow A",
		Nodes: []domain.Node{{ID: "only", Type: "noop", Config: map[string]any{}}},
		Edges: []domain.Edge{},
	}
	wfB := &domain.Workflow{
		DSLVersion: "1.0", ID: "wf-b-" + org, Name: "Workflow B",
		Nodes: []domain.Node{{ID: "only", Type: "noop", Config: map[string]any{}}},
		Edges: []domain.Edge{},
	}
	verA1, err := eng.SaveWorkflowVersion(ctx, engine.SaveWorkflowVersionInput{
		OrgID: org, UserID: "alice", NewID: uuid.NewString, Source: domain.VersionSourceEditor, Workflow: wfA,
	})
	if err != nil {
		t.Fatalf("save wfA v1: %v", err)
	}
	wfA2 := &domain.Workflow{
		DSLVersion: "1.0", ID: wfA.ID, Name: "Workflow A v2",
		Nodes: []domain.Node{{ID: "only", Type: "noop", Config: map[string]any{}}},
		Edges: []domain.Edge{},
	}
	verA2, err := eng.SaveWorkflowVersion(ctx, engine.SaveWorkflowVersionInput{
		OrgID: org, UserID: "alice", NewID: uuid.NewString, Source: domain.VersionSourceEditor,
		Workflow: wfA2,
	})
	if err != nil {
		t.Fatalf("save wfA v2: %v", err)
	}

	key := "idem-key-1"
	first, err := svc.Start(ctx, Request{
		OrgID: org, CreatedBy: "alice", Workflow: wfA, RequestedVersionID: verA1.VersionID,
		ByWorkflowID: true, PinVersion: true,
		Input:          map[string]any{"b": 2, "a": 1},
		IdempotencyKey: key,
	})
	if err != nil || first.Replayed || first.RunID == "" {
		t.Fatalf("first start: %+v err=%v", first, err)
	}

	// Same request with reordered input keys replays.
	replay, err := svc.Start(ctx, Request{
		OrgID: org, CreatedBy: "alice", Workflow: wfA, RequestedVersionID: verA1.VersionID,
		ByWorkflowID: true, PinVersion: true,
		Input:          map[string]any{"a": 1, "b": 2},
		IdempotencyKey: key,
	})
	if err != nil || !replay.Replayed || replay.RunID != first.RunID {
		t.Fatalf("expected replay of %s, got %+v err=%v", first.RunID, replay, err)
	}

	// Mismatches on workflow, version, input, and actor all return ErrIdempotencyMismatch.
	mismatches := map[string]Request{
		"different workflow": {
			OrgID: org, CreatedBy: "alice", Workflow: wfB, RequestedVersionID: verA1.VersionID,
			ByWorkflowID: true, PinVersion: true, Input: map[string]any{"a": 1, "b": 2}, IdempotencyKey: key,
		},
		"different version": {
			OrgID: org, CreatedBy: "alice", Workflow: wfA, RequestedVersionID: verA2.VersionID,
			ByWorkflowID: true, PinVersion: true, Input: map[string]any{"a": 1, "b": 2}, IdempotencyKey: key,
		},
		"different input": {
			OrgID: org, CreatedBy: "alice", Workflow: wfA, RequestedVersionID: verA1.VersionID,
			ByWorkflowID: true, PinVersion: true, Input: map[string]any{"a": 1, "b": 99}, IdempotencyKey: key,
		},
		"different actor": {
			OrgID: org, CreatedBy: "bob", Workflow: wfA, RequestedVersionID: verA1.VersionID,
			ByWorkflowID: true, PinVersion: true, Input: map[string]any{"a": 1, "b": 2}, IdempotencyKey: key,
		},
	}
	for name, req := range mismatches {
		if _, err := svc.Start(ctx, req); !errors.Is(err, ErrIdempotencyMismatch) {
			t.Fatalf("%s: want ErrIdempotencyMismatch, got %v", name, err)
		}
	}

	var runCount int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM runs WHERE org_id = $1`, org).Scan(&runCount); err != nil {
		t.Fatal(err)
	}
	if runCount != 1 {
		t.Fatalf("mismatches must not create runs: got %d", runCount)
	}

	// Legacy row without request_hash/actor still replays cleanly.
	legacyKey := "legacy-key"
	if _, err := pool.Exec(ctx, `INSERT INTO run_start_idempotency (org_id, idempotency_key, run_id) VALUES ($1, $2, $3)`,
		org, legacyKey, first.RunID); err != nil {
		t.Fatal(err)
	}
	legacyReplay, err := svc.Start(ctx, Request{
		OrgID: org, CreatedBy: "bob", Workflow: wfB, Input: map[string]any{"other": true}, IdempotencyKey: legacyKey,
	})
	if err != nil || !legacyReplay.Replayed || legacyReplay.RunID != first.RunID {
		t.Fatalf("legacy row must replay %s, got %+v err=%v", first.RunID, legacyReplay, err)
	}

	// Concurrent race with conflicting payloads on a fresh key: one wins, one gets ErrIdempotencyMismatch.
	raceKey := "race-conflict-key"
	start := make(chan struct{})
	var wg sync.WaitGroup
	errs := make([]error, 2)
	results := make([]Result, 2)
	reqs := []Request{
		{OrgID: org, CreatedBy: "alice", Workflow: wfA, Input: map[string]any{"v": 1}, IdempotencyKey: raceKey},
		{OrgID: org, CreatedBy: "alice", Workflow: wfA, Input: map[string]any{"v": 2}, IdempotencyKey: raceKey},
	}
	for i := range 2 {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			<-start
			results[idx], errs[idx] = svc.Start(ctx, reqs[idx])
		}(i)
	}
	close(start)
	wg.Wait()

	var okCount, mismatchCount int
	for i := range 2 {
		switch {
		case errs[i] == nil && !results[i].Replayed:
			okCount++
		case errors.Is(errs[i], ErrIdempotencyMismatch):
			mismatchCount++
		default:
			t.Fatalf("unexpected race outcome[%d]: res=%+v err=%v", i, results[i], errs[i])
		}
	}
	if okCount != 1 || mismatchCount != 1 {
		t.Fatalf("race outcomes: ok=%d mismatch=%d (want 1 each)", okCount, mismatchCount)
	}

	// Unpinned ByWorkflowID retry replays even after a newer version is saved.
	unpinnedKey := "unpinned-after-save"
	firstUnpinned, err := svc.Start(ctx, Request{
		OrgID: org, CreatedBy: "alice", Workflow: wfA, RequestedVersionID: verA1.VersionID,
		ByWorkflowID: true, PinVersion: false, Input: map[string]any{"order": 42}, IdempotencyKey: unpinnedKey,
	})
	if err != nil || firstUnpinned.Replayed {
		t.Fatalf("unpinned first start: %+v err=%v", firstUnpinned, err)
	}
	retryUnpinned, err := svc.Start(ctx, Request{
		OrgID: org, CreatedBy: "alice", Workflow: wfA2, RequestedVersionID: verA2.VersionID,
		ByWorkflowID: true, PinVersion: false, Input: map[string]any{"order": 42}, IdempotencyKey: unpinnedKey,
	})
	if err != nil || !retryUnpinned.Replayed || retryUnpinned.RunID != firstUnpinned.RunID {
		t.Fatalf("unpinned retry after save must replay %s, got %+v err=%v", firstUnpinned.RunID, retryUnpinned, err)
	}
}

func TestStartAcceptsStoredApprovalNudgeBelowFloor(t *testing.T) {
	pool := integrationPool(t)
	eng := engine.New(pool)
	svc := Service{Engine: eng, Pool: pool, NewID: uuid.NewString}
	ctx := t.Context()
	org := fmt.Sprintf("org-runstart-nudge-%d", time.Now().UnixNano())
	wf := &domain.Workflow{
		DSLVersion: "1.0", ID: "wf-nudge-" + org, Name: "Legacy reminders",
		Nodes: []domain.Node{{ID: "gate", Type: "approval", Config: map[string]any{"nudgeEveryMs": float64(100)}}},
		Edges: []domain.Edge{},
	}
	version, err := eng.SaveWorkflowVersion(ctx, engine.SaveWorkflowVersionInput{
		OrgID: org, UserID: "alice", NewID: uuid.NewString, Source: domain.VersionSourceEditor, Workflow: wf,
	})
	if err != nil {
		t.Fatalf("save legacy version: %v", err)
	}
	started, err := svc.Start(ctx, Request{
		OrgID: org, CreatedBy: "alice", Workflow: wf, RequestedVersionID: version.VersionID,
		ByWorkflowID: true, PinVersion: true, Input: map[string]any{},
	})
	if err != nil || started.RunID == "" {
		t.Fatalf("stored workflow below the reminder floor must start: %+v err=%v", started, err)
	}
}
