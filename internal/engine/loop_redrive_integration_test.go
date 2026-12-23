//go:build integration

package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/store"
)

func runWorkersUntilTerminal(t *testing.T, ctx context.Context, eng *Engine, runID string) string {
	t.Helper()
	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	workerCtx, stop := context.WithCancel(ctx)
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 2, 20*time.Millisecond, dispatcher.Execute, quietLogger())
	}()
	defer func() {
		stop()
		<-done
	}()

	deadline := time.Now().Add(20 * time.Second)
	for {
		var status string
		if err := eng.pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, runID).Scan(&status); err != nil {
			t.Fatalf("read run %s status: %v", runID, err)
		}
		if status == "succeeded" || status == "failed" || status == "cancelled" {
			return status
		}
		if time.Now().After(deadline) {
			t.Fatalf("run %s did not reach terminal status (last=%s)", runID, status)
		}
		time.Sleep(25 * time.Millisecond)
	}
}

func TestForEachRedriveSkipsSucceededWritesAndPreservesIdempotencyKey(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)

	var mu sync.Mutex
	hits := map[string]int{}
	idemKeys := map[string][]string{}
	var failItem3 atomic.Bool
	failItem3.Store(true)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var payload struct {
			ID string `json:"id"`
		}
		_ = json.NewDecoder(r.Body).Decode(&payload)
		mu.Lock()
		hits[payload.ID]++
		idemKeys[payload.ID] = append(idemKeys[payload.ID], r.Header.Get("Idempotency-Key"))
		mu.Unlock()
		if payload.ID == "order-3" && failItem3.Load() {
			w.WriteHeader(http.StatusInternalServerError)
			_, _ = w.Write([]byte(`{"error":"upstream 500"}`))
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"charged":"` + payload.ID + `"}`))
	}))
	defer srv.Close()

	wfJSON := fmt.Sprintf(`{
		"id":"wf-foreach-redrive",
		"name":"For-each redrive",
		"dslVersion":"1.0",
		"nodes":[{
			"id":"charge",
			"type":"loop",
			"config":{
				"mode":"for_each",
				"tool":"http.request",
				"concurrency":1,
				"items":[{"id":"order-1"},{"id":"order-2"},{"id":"order-3"},{"id":"order-4"}],
				"input":{
					"url":"%s/charge",
					"method":"POST",
					"headers":{"Idempotency-Key":"{{idempotencyKey}}"},
					"body":{"id":"{{item.id}}"}
				}
			}
		}],
		"edges":[]
	}`, srv.URL)

	// Enable strict template policy to prove {{idempotencyKey}} is deferred cleanly by dispatch.go.
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, wfJSON)})
	if err != nil {
		t.Fatalf("start run: %v", err)
	}
	if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "failed" {
		t.Fatalf("attempt 1 status = %q, want failed", status)
	}

	dlqID, err := q.FindOpenDeadLetterForNode(ctx, store.FindOpenDeadLetterForNodeParams{
		OrgID: org, RunID: runID, NodeID: "charge",
	})
	if err != nil {
		t.Fatalf("find dead letter: %v", err)
	}

	progress := QueryLoopProgress(ctx, q, org, runID, "charge", nil)
	if progress == nil || progress.TotalCount != 4 || progress.SucceededCount != 3 || progress.FailedCount != 0 || progress.UnknownCount != 1 || progress.NotAttemptedCount != 0 {
		t.Fatalf("attempt 1 progress = %+v, want total=4 succeeded=3 failed=0 unknown=1 notAttempted=0", progress)
	}

	// Operational-only fix (timeoutMs) must NOT require changed-inputs confirmation.
	tunedFix := fmt.Sprintf(`{
		"id":"wf-foreach-redrive",
		"name":"For-each redrive",
		"dslVersion":"1.0",
		"nodes":[{
			"id":"charge",
			"type":"loop",
			"config":{
				"mode":"for_each",
				"tool":"http.request",
				"concurrency":1,
				"timeoutMs":15000,
				"items":[{"id":"order-1"},{"id":"order-2"},{"id":"order-3"},{"id":"order-4"}],
				"input":{
					"url":"%s/charge",
					"method":"POST",
					"headers":{"Idempotency-Key":"{{idempotencyKey}}"},
					"body":{"id":"{{item.id}}"}
				}
			}
		}],
		"edges":[]
	}`, srv.URL)

	failItem3.Store(false)
	// A 500 may follow an applied write, so resending it needs an answer.
	err = eng.RedriveDeadLetterWithOptions(ctx, org, dlqID, RedriveOptions{FixWorkflowJSON: []byte(tunedFix), Actor: "operator"})
	if confirmErr, ok := errors.AsType[*LoopReplayConfirmationError](err); !ok || confirmErr.Reason != "unknown_items" {
		t.Fatalf("unconfirmed redrive of a 500 err = %v, want unknown_items", err)
	}
	if err := eng.RedriveDeadLetterWithOptions(ctx, org, dlqID, RedriveOptions{
		FixWorkflowJSON:     []byte(tunedFix),
		ConfirmUnknownItems: true,
		Actor:               "operator",
	}); err != nil {
		t.Fatalf("redrive after server fix: %v", err)
	}

	if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "succeeded" {
		t.Fatalf("attempt 2 status = %q, want succeeded", status)
	}

	mu.Lock()
	defer mu.Unlock()
	for _, id := range []string{"order-1", "order-2", "order-4"} {
		if hits[id] != 1 {
			t.Fatalf("%s hit %d times, want exactly 1 (no duplicate writes)", id, hits[id])
		}
	}
	if hits["order-3"] != 2 {
		t.Fatalf("order-3 hit %d times, want 2 (1 failed + 1 retried)", hits["order-3"])
	}
	if len(idemKeys["order-3"]) != 2 || idemKeys["order-3"][0] == "" || idemKeys["order-3"][0] != idemKeys["order-3"][1] {
		t.Fatalf("order-3 idempotency keys = %v, want identical non-empty key across retries", idemKeys["order-3"])
	}
	if idemKeys["order-1"][0] == idemKeys["order-2"][0] {
		t.Fatalf("distinct items shared idempotency key: %q", idemKeys["order-1"][0])
	}
}

// claimLoopNode moves the queued node to running, as a worker's claim does.
func claimLoopNode(t *testing.T, ctx context.Context, pool *pgxpool.Pool, org, runID string) ClaimedNode {
	t.Helper()
	claim := ClaimedNode{OrgID: org, RunID: runID, NodeID: "batch", Attempt: 1}
	if err := pool.QueryRow(ctx, `UPDATE run_nodes SET status = 'running' WHERE org_id = $1 AND run_id = $2 AND node_id = 'batch'
		RETURNING id, queue_publication_generation`, org, runID).Scan(&claim.RowID, &claim.generation); err != nil {
		t.Fatalf("claim loop node: %v", err)
	}
	return claim
}

func TestForEachRedriveBlocksChangedInputsUntilConfirmed(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)

	var mu sync.Mutex
	seenPaths := []string{}
	seenKeys := map[string][]string{}
	var failSecond atomic.Bool
	failSecond.Store(true)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			ID string `json:"id"`
		}
		_ = json.NewDecoder(r.Body).Decode(&body)
		mu.Lock()
		seenPaths = append(seenPaths, r.URL.Path+":"+body.ID)
		seenKeys[body.ID] = append(seenKeys[body.ID], r.Header.Get("Idempotency-Key"))
		mu.Unlock()
		if body.ID == "b" && failSecond.Load() {
			w.WriteHeader(http.StatusUnprocessableEntity)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer srv.Close()

	makeWorkflow := func(path string) string {
		return fmt.Sprintf(`{
			"id":"wf-foreach-change",
			"name":"For-each change",
			"dslVersion":"1.0",
			"nodes":[{
				"id":"batch",
				"type":"loop",
				"config":{
					"mode":"for_each",
					"tool":"http.request",
					"concurrency":1,
					"items":[{"id":"a"},{"id":"b"}],
					"input":{
						"url":"%s%s",
						"method":"POST",
						"headers":{"Idempotency-Key":"{{idempotencyKey}}"},
						"body":{"id":"{{item.id}}"}
					}
				}
			}],
			"edges":[]
		}`, srv.URL, path)
	}

	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, makeWorkflow("/v1"))})
	if err != nil {
		t.Fatalf("start run: %v", err)
	}
	if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "failed" {
		t.Fatalf("status = %q, want failed", status)
	}

	dlqID, err := q.FindOpenDeadLetterForNode(ctx, store.FindOpenDeadLetterForNodeParams{
		OrgID: org, RunID: runID, NodeID: "batch",
	})
	if err != nil {
		t.Fatalf("find dead letter: %v", err)
	}

	changedFix := []byte(makeWorkflow("/v2"))
	err = eng.RedriveDeadLetterWithOptions(ctx, org, dlqID, RedriveOptions{
		FixWorkflowJSON: changedFix,
		Actor:           "operator",
	})
	confirmErr, ok := errors.AsType[*LoopReplayConfirmationError](err)
	if !ok || confirmErr.Reason != "inputs_changed" {
		t.Fatalf("unconfirmed changed-inputs redrive err = %v, want LoopReplayConfirmationError(inputs_changed)", err)
	}
	// Dead letter must NOT be claimed when confirmation fails.
	dlqRow, err := q.GetDeadLetter(ctx, store.GetDeadLetterParams{ID: dlqID, OrgID: org})
	if err != nil || dlqRow.Status != "open" || dlqRow.ReplayClaimedAt != nil {
		t.Fatalf("dlq claimed despite confirmation rejection: status=%s claimed=%v err=%v", dlqRow.Status, dlqRow.ReplayClaimedAt != nil, err)
	}

	// Confirming proceeds and produces a fresh idempotencyKey for the changed payload.
	failSecond.Store(false)
	if err := eng.RedriveDeadLetterWithOptions(ctx, org, dlqID, RedriveOptions{
		FixWorkflowJSON:      changedFix,
		ConfirmChangedInputs: true,
		Actor:                "operator",
	}); err != nil {
		t.Fatalf("confirmed changed-inputs redrive: %v", err)
	}
	if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "succeeded" {
		t.Fatalf("confirmed run status = %q, want succeeded", status)
	}

	mu.Lock()
	defer mu.Unlock()
	if len(seenKeys["b"]) != 2 || seenKeys["b"][0] == seenKeys["b"][1] {
		t.Fatalf("changed payload should produce fresh idempotency key for b, got %v", seenKeys["b"])
	}
}

func TestForEachMidBatchCrashUnknownProgressAndOneShotConfirmation(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)

	var hits atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer srv.Close()

	wfJSON := fmt.Sprintf(`{
		"id":"wf-foreach-crash",
		"name":"For-each crash",
		"dslVersion":"1.0",
		"nodes":[{
			"id":"batch",
			"type":"loop",
			"config":{
				"mode":"for_each",
				"tool":"http.request",
				"concurrency":1,
				"items":[1,2,3,4,5],
				"input":{"url":"%s/write","method":"POST","body":{"n":"{{item}}"}}
			}
		}],
		"edges":[]
	}`, srv.URL)

	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, wfJSON)})
	if err != nil {
		t.Fatalf("start run: %v", err)
	}
	// Simulate a mid-batch crash: 2 succeeded, 1 left in_flight, 2 not attempted, node failed.
	if _, err := pool.Exec(ctx, `
		UPDATE run_nodes
		SET status = 'failed', loop_execution_id = 'crashed-exec', loop_item_count = 5
		WHERE org_id = $1 AND run_id = $2 AND node_id = 'batch'
	`, org, runID); err != nil {
		t.Fatalf("seed crashed run_node: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE id = $1`, runID); err != nil {
		t.Fatalf("fail run: %v", err)
	}
	for _, row := range []struct {
		idx    int
		status string
	}{{0, "succeeded"}, {1, "succeeded"}, {2, "in_flight"}} {
		if _, err := pool.Exec(ctx, `
			INSERT INTO run_loop_items (run_id, node_id, item_index, org_id, tool, input_hash, status, execution_id, result_json)
			VALUES ($1, 'batch', $2, $3, 'http.request', 'h', $4, 'crashed-exec', '{"ok":true}'::jsonb)
		`, runID, row.idx, org, row.status); err != nil {
			t.Fatalf("seed loop item %d: %v", row.idx, err)
		}
	}

	progress := QueryLoopProgress(ctx, q, org, runID, "batch", nil)
	if progress == nil || progress.TotalCount != 5 || progress.SucceededCount != 2 || progress.UnknownCount != 1 || progress.NotAttemptedCount != 2 {
		t.Fatalf("progress = %+v, want total=5 succeeded=2 unknown=1 notAttempted=2", progress)
	}

	// Unconfirmed redrive must fail closed with unknown_items.
	err = eng.RedriveRunNode(ctx, org, runID, "batch", "operator")
	confirmErr, ok := errors.AsType[*LoopReplayConfirmationError](err)
	if !ok || confirmErr.Reason != "unknown_items" {
		t.Fatalf("unconfirmed redrive err = %v, want unknown_items", err)
	}

	// Confirm unknown_items, run StartExecution (consumes one-shot flag and promotes in_flight -> unknown),
	// then simulate a crash before completion -> next redrive MUST ask for confirmation again.
	if err := eng.RedriveRunNodeWithOptions(ctx, org, runID, "batch", "operator", RedriveOptions{
		ConfirmUnknownItems: true,
	}); err != nil {
		t.Fatalf("confirmed redrive: %v", err)
	}
	storeAdapter := eng.newLoopItemStore(claimLoopNode(t, ctx, pool, org, runID))
	state, err := storeAdapter.StartExecution(ctx, 5, "")
	if err != nil {
		t.Fatalf("StartExecution: %v", err)
	}
	if !state.ConfirmUnknownItems {
		t.Fatal("StartExecution did not surface confirmed one-shot flag")
	}
	// Simulate crash before item 2 completes: put node back to failed.
	if _, err := pool.Exec(ctx, `UPDATE run_nodes SET status = 'failed' WHERE org_id = $1 AND run_id = $2 AND node_id = 'batch'`, org, runID); err != nil {
		t.Fatalf("re-fail node: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE id = $1`, runID); err != nil {
		t.Fatalf("re-fail run: %v", err)
	}
	err = eng.RedriveRunNode(ctx, org, runID, "batch", "operator")
	if confirmErr, ok = errors.AsType[*LoopReplayConfirmationError](err); !ok || confirmErr.Reason != "unknown_items" {
		t.Fatalf("post-crash unconfirmed redrive err = %v, want unknown_items (one-shot consumed)", err)
	}
	if hits.Load() != 0 {
		t.Fatalf("unexpected HTTP hits = %d", hits.Load())
	}
}

func TestForEachDryRunWritesNoLoopItemsAndRetentionPurgesExpiredRows(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer srv.Close()

	wfJSON := fmt.Sprintf(`{
		"id":"wf-foreach-dryrun",
		"name":"For-each dryrun",
		"dslVersion":"1.0",
		"nodes":[{
			"id":"batch",
			"type":"loop",
			"config":{
				"mode":"for_each",
				"tool":"http.request",
				"concurrency":1,
				"items":[1,2],
				"input":{"url":"%s/write","method":"POST","body":{"n":"{{item}}"}}
			}
		}],
		"edges":[]
	}`, srv.URL)

	// Validation/dry-run writes 0 rows to run_loop_items.
	dryRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, wfJSON), ReplayMode: "validation"})
	if err != nil {
		t.Fatalf("start dry-run: %v", err)
	}
	if status := runWorkersUntilTerminal(t, ctx, eng, dryRunID); status != "succeeded" {
		t.Fatalf("dry-run status = %q, want succeeded", status)
	}
	var dryCount int
	if err := pool.QueryRow(ctx, `SELECT COUNT(*) FROM run_loop_items WHERE run_id = $1`, dryRunID).Scan(&dryCount); err != nil {
		t.Fatalf("count dry-run loop items: %v", err)
	}
	if dryCount != 0 {
		t.Fatalf("dry-run wrote %d rows to run_loop_items, want 0", dryCount)
	}

	// Production run writes 2 rows, and retention purge deletes them with the expired run.
	prodRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, wfJSON)})
	if err != nil {
		t.Fatalf("start prod run: %v", err)
	}
	if status := runWorkersUntilTerminal(t, ctx, eng, prodRunID); status != "succeeded" {
		t.Fatalf("prod run status = %q, want succeeded", status)
	}
	var prodCount int
	if err := pool.QueryRow(ctx, `SELECT COUNT(*) FROM run_loop_items WHERE run_id = $1`, prodRunID).Scan(&prodCount); err != nil {
		t.Fatalf("count prod loop items: %v", err)
	}
	if prodCount != 2 {
		t.Fatalf("prod run wrote %d rows to run_loop_items, want 2", prodCount)
	}

	old := time.Now().UTC().Add(-400 * 24 * time.Hour)
	if _, err := pool.Exec(ctx, `UPDATE runs SET created_at = $2 WHERE id = $1`, prodRunID, old); err != nil {
		t.Fatalf("backdate run: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE run_events SET created_at = $2 WHERE run_id = $1`, prodRunID, old); err != nil {
		t.Fatalf("backdate events: %v", err)
	}
	deleted, err := q.DeleteExpiredRunsBatch(ctx, store.DeleteExpiredRunsBatchParams{
		TargetOrg:    org,
		Cutoff:       time.Now().UTC().Add(-180 * 24 * time.Hour),
		EventsCutoff: time.Now().UTC().Add(-90 * 24 * time.Hour),
		BatchSize:    50,
	})
	if err != nil || deleted != 1 {
		t.Fatalf("DeleteExpiredRunsBatch = (%d, %v), want (1, nil)", deleted, err)
	}
	if err := pool.QueryRow(ctx, `SELECT COUNT(*) FROM run_loop_items WHERE run_id = $1`, prodRunID).Scan(&prodCount); err != nil {
		t.Fatalf("count post-purge loop items: %v", err)
	}
	if prodCount != 0 {
		t.Fatalf("retention left %d orphan rows in run_loop_items, want 0", prodCount)
	}
}

// A changed-inputs answer covers the change it was asked about: once a pass
// ran under the new config, a later redrive of the same config must not ask.
func TestForEachRedriveDoesNotReaskForSettledInputs(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	for _, tc := range []struct {
		name          string
		failFirst     string // items the provider rejects in the first pass
		fixedItems    string
		confirm       bool
		wantDelivered map[string]int
	}{
		{"fix after no item succeeded", "a,b,c", `["a","b"]`, false, map[string]int{"a": 1, "b": 1}},
		{"confirmed fix that drops a sent item", "b", `["a","b"]`, true, map[string]int{"a": 1, "b": 1, "c": 1}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx, pool, eng, org := newHarness(t)
			q := store.New(pool)
			var mu sync.Mutex
			reject := tc.failFirst
			delivered := map[string]int{}
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				id := r.URL.Query().Get("id")
				mu.Lock()
				defer mu.Unlock()
				if strings.Contains(reject, id) {
					w.WriteHeader(http.StatusUnprocessableEntity)
					return
				}
				delivered[id]++
			}))
			defer srv.Close()
			setReject := func(ids string) { mu.Lock(); defer mu.Unlock(); reject = ids }
			workflow := func(items string) string {
				return fmt.Sprintf(`{"id":"wf-foreach-settled","name":"For-each settled","dslVersion":"1.0","edges":[],
					"nodes":[{"id":"batch","type":"loop","config":{"mode":"for_each","tool":"http.request","concurrency":1,
					"items":%s,"input":{"url":"%s/?id={{item}}","method":"POST"}}}]}`, items, srv.URL)
			}
			redrive := func(runID string, opts RedriveOptions) error {
				dlqID, err := q.FindOpenDeadLetterForNode(ctx, store.FindOpenDeadLetterForNodeParams{OrgID: org, RunID: runID, NodeID: "batch"})
				if err != nil {
					t.Fatalf("find dead letter: %v", err)
				}
				return eng.RedriveDeadLetterWithOptions(ctx, org, dlqID, opts)
			}

			runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, workflow(`["a","b","c"]`))})
			if err != nil {
				t.Fatalf("start run: %v", err)
			}
			if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "failed" {
				t.Fatalf("first pass = %q, want failed", status)
			}
			setReject("b")
			if err := redrive(runID, RedriveOptions{FixWorkflowJSON: []byte(workflow(tc.fixedItems)), ConfirmChangedInputs: tc.confirm}); err != nil {
				t.Fatalf("redrive with the fix: %v", err)
			}
			if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "failed" {
				t.Fatalf("second pass = %q, want failed on b", status)
			}
			setReject("-")
			if err := redrive(runID, RedriveOptions{}); err != nil {
				t.Fatalf("redrive of the settled config asked again: %v", err)
			}
			if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "succeeded" {
				t.Fatalf("third pass = %q, want succeeded", status)
			}
			mu.Lock()
			defer mu.Unlock()
			if !maps.Equal(delivered, tc.wantDelivered) {
				t.Fatalf("delivered = %v, want %v", delivered, tc.wantDelivered)
			}
		})
	}
}

// Redrive re-arms attempts to 1, so a stalled worker's claim looks current by
// attempt alone. It must not take the loop from the worker that replaced it.
func TestForEachStaleClaimCannotTakeOverRedrivenLoop(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, `{"id":"wf-foreach-stale","name":"Stale","dslVersion":"1.0","edges":[],
		"nodes":[{"id":"batch","type":"loop","config":{"mode":"for_each","tool":"http.request","items":["a"],
		"input":{"url":"https://api.test","method":"POST"}}}]}`)})
	if err != nil {
		t.Fatalf("start run: %v", err)
	}
	stale := claimLoopNode(t, ctx, pool, org, runID)
	if _, err := pool.Exec(ctx, `UPDATE run_nodes SET status = 'failed' WHERE run_id = $1`, runID); err != nil {
		t.Fatalf("reap node: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE id = $1`, runID); err != nil {
		t.Fatalf("fail run: %v", err)
	}
	if err := eng.RedriveRunNode(ctx, org, runID, "batch", "operator"); err != nil {
		t.Fatalf("redrive: %v", err)
	}
	current := eng.newLoopItemStore(claimLoopNode(t, ctx, pool, org, runID))
	state, err := current.StartExecution(ctx, 1, "digest")
	if err != nil {
		t.Fatalf("current claim start: %v", err)
	}

	if _, err := eng.newLoopItemStore(stale).StartExecution(ctx, 1, "digest"); !errors.Is(err, executors.ErrLoopSuperseded) {
		t.Fatalf("stale claim start err = %v, want ErrLoopSuperseded", err)
	}
	if held, err := current.MarkInFlight(ctx, state.ExecutionID, executors.LoopItemCheckpoint{Tool: "http.request", InputHash: "h"}); err != nil || !held {
		t.Fatalf("current claim lost its fence: held=%t err=%v", held, err)
	}
	// The stale worker's failure is not the node's: the node keeps running.
	eng.executeClaim(ctx, stale, func(context.Context, ClaimedNode, domain.Node, *domain.Workflow, map[string]any) (any, error) {
		return nil, &executors.ExecErrorShape{Code: executors.LoopSupersededCode, Message: "superseded", WriteSide: true}
	}, quietLogger())
	var status string
	if err := pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1`, runID).Scan(&status); err != nil || status != "running" {
		t.Fatalf("node status = %q err=%v, want running", status, err)
	}
}

// A binary response holds NUL bytes, which jsonb refuses.
func TestForEachCheckpointsBinaryResponses(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	ctx, _, eng, org := newHarness(t)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte("%PDF\x00\x01"))
	}))
	defer srv.Close()
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, fmt.Sprintf(`{"id":"wf-foreach-binary","name":"Binary","dslVersion":"1.0","edges":[],
		"nodes":[{"id":"batch","type":"loop","config":{"mode":"for_each","tool":"http.request","items":["a","b"],
		"input":{"url":"%s","method":"POST","body":{"id":"{{item}}"}}}}]}`, srv.URL))})
	if err != nil {
		t.Fatalf("start run: %v", err)
	}
	if status := runWorkersUntilTerminal(t, ctx, eng, runID); status != "succeeded" {
		t.Fatalf("status = %q, want succeeded", status)
	}
}
