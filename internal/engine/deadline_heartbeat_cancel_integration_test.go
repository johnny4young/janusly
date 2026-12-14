//go:build integration

package engine

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/config"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/store"
)

// A hanging node must terminate via its per-node execution deadline strictly
// before the reaper threshold, failing with NODE_TIMEOUT rather than being
// reaped as a stalled worker, and draining cleanly with zero leaked goroutines.
func TestNodeExecutionDeadlineFailsBeforeReaperThreshold(t *testing.T) {
	ctx, pool, _, org := newHarness(t)
	reaperCfg := config.Reaper{
		Interval:        time.Minute,
		Threshold:       2 * time.Second,
		Floor:           2 * time.Second,
		FloorOverridden: true,
	}
	eng := New(pool, WithReaper(reaperCfg))
	eng.nodeExecutionDeadline = 150 * time.Millisecond
	eng.nodeHeartbeatInterval = 40 * time.Millisecond

	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, linearDoc)})
	if err != nil {
		t.Fatalf("start: %v", err)
	}

	var observedDeadline atomic.Int64
	hangingExec := func(execCtx context.Context, _ ClaimedNode, _ domain.Node, _ *domain.Workflow, _ map[string]any) (any, error) {
		if dl, ok := execCtx.Deadline(); ok {
			observedDeadline.Store(int64(time.Until(dl)))
		}
		<-execCtx.Done()
		return nil, execCtx.Err()
	}

	workerCtx, cancelWorkers := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 1, 15*time.Millisecond, hangingExec, quietLogger())
	}()
	t.Cleanup(func() {
		cancelWorkers()
		<-done
	})

	start := time.Now()
	waitRunStatus(t, pool, runID, "failed", 0)
	elapsed := time.Since(start)
	if elapsed >= reaperCfg.EffectiveThreshold() {
		t.Fatalf("node took %v, expected deadline failure strictly before reaper threshold %v",
			elapsed, reaperCfg.EffectiveThreshold())
	}
	gotDeadline := time.Duration(observedDeadline.Load())
	if gotDeadline <= 0 || gotDeadline > 200*time.Millisecond {
		t.Fatalf("executor context did not receive bounded deadline: %v", gotDeadline)
	}

	var nodeStatus string
	var errorJSON []byte
	if err := pool.QueryRow(ctx, `SELECT status, error_json FROM run_nodes WHERE run_id = $1 AND node_id = 'first'`, runID).
		Scan(&nodeStatus, &errorJSON); err != nil {
		t.Fatalf("read node: %v", err)
	}
	if nodeStatus != "failed" {
		t.Fatalf("node status = %s, want failed", nodeStatus)
	}
	var errObj map[string]any
	if err := json.Unmarshal(errorJSON, &errObj); err != nil {
		t.Fatalf("unmarshal error_json: %v", err)
	}
	if errObj["code"] != "NODE_TIMEOUT" || errObj["name"] != "NodeTimeoutError" {
		t.Fatalf("expected NODE_TIMEOUT error, got %s", errorJSON)
	}
	if strings.Contains(string(errorJSON), "worker_stalled") {
		t.Fatalf("node must fail via execution deadline, not reaper: %s", errorJSON)
	}
}

// A live running node whose started_at is older than the reaper threshold must
// stay protected while its heartbeat_at is refreshed; once heartbeats cease past
// the threshold, ReapStalledNodes reclaims it into the DLQ.
func TestHeartbeatProtectsLiveNodeFromReaperUntilStale(t *testing.T) {
	ctx, pool, _, org := newHarness(t)
	eng := New(pool)
	eng.nodeHeartbeatInterval = 40 * time.Millisecond
	eng.nodeExecutionDeadline = 10 * time.Second

	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, linearDoc)})
	if err != nil {
		t.Fatalf("start: %v", err)
	}

	started := make(chan struct{})
	var startOnce sync.Once
	release := make(chan struct{})
	exec := func(execCtx context.Context, _ ClaimedNode, node domain.Node, _ *domain.Workflow, _ map[string]any) (any, error) {
		if node.ID == "first" {
			startOnce.Do(func() { close(started) })
			select {
			case <-release:
				return map[string]any{"done": true}, nil
			case <-execCtx.Done():
				return nil, execCtx.Err()
			}
		}
		return map[string]any{"done": true}, nil
	}

	workerCtx, cancelWorkers := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 1, 15*time.Millisecond, exec, quietLogger())
	}()
	t.Cleanup(func() {
		select {
		case <-release:
		default:
			close(release)
		}
		cancelWorkers()
		<-done
	})

	select {
	case <-started:
	case <-time.After(5 * time.Second):
		t.Fatal("node never started")
	}

	// Age started_at far past the reaper threshold while the worker keeps beating.
	if _, err := pool.Exec(ctx, `UPDATE run_nodes SET started_at = now() - interval '2 hours'
		WHERE run_id = $1 AND node_id = 'first'`, runID); err != nil {
		t.Fatalf("age started_at: %v", err)
	}
	// Wait for at least two heartbeat refreshes.
	deadline := time.Now().Add(3 * time.Second)
	var firstBeat time.Time
	for {
		var hb *time.Time
		if err := pool.QueryRow(ctx, `SELECT heartbeat_at FROM run_nodes WHERE run_id = $1 AND node_id = 'first'`, runID).Scan(&hb); err != nil {
			t.Fatalf("read heartbeat_at: %v", err)
		}
		if hb != nil {
			if firstBeat.IsZero() {
				firstBeat = *hb
			} else if hb.After(firstBeat) {
				break
			}
		}
		if time.Now().After(deadline) {
			t.Fatal("heartbeat_at never advanced while node was executing")
		}
		time.Sleep(20 * time.Millisecond)
	}

	// Reaper with a 500ms threshold must NOT reclaim this live node even though
	// started_at is 2 hours old.
	reaped, err := eng.ReapStalledNodes(ctx, 500*time.Millisecond, 50, quietLogger())
	if err != nil {
		t.Fatalf("reap live node: %v", err)
	}
	if reaped != 0 {
		t.Fatalf("live heartbeating node must not be reaped, reaped=%d", reaped)
	}
	var status string
	if err := pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'first'`, runID).Scan(&status); err != nil || status != "running" {
		t.Fatalf("live node status = %s (err=%v), want running", status, err)
	}

	// Let the live node finish and stop the worker cleanly BEFORE starting
	// stalledRunID so the live worker cannot race to claim it.
	close(release)
	waitRunStatus(t, pool, runID, "succeeded", 0)
	cancelWorkers()
	<-done

	// Now verify a silent node whose heartbeat stops past the threshold IS reaped.
	stalledRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, linearDoc)})
	if err != nil {
		t.Fatalf("start stalled run: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE run_nodes
		SET status = 'running',
		    started_at = now() - interval '2 hours',
		    heartbeat_at = now() - interval '10 minutes'
		WHERE run_id = $1 AND node_id = 'first'`, stalledRunID); err != nil {
		t.Fatalf("seed stale heartbeat: %v", err)
	}
	reaped, err = eng.ReapStalledNodes(ctx, 5*time.Minute, 50, quietLogger())
	if err != nil {
		t.Fatalf("reap stale node: %v", err)
	}
	if reaped < 1 {
		t.Fatalf("node with stale heartbeat must be reaped, got %d", reaped)
	}
	var stalledStatus string
	var stalledErr []byte
	if err := pool.QueryRow(ctx, `SELECT status, error_json FROM run_nodes WHERE run_id = $1 AND node_id = 'first'`, stalledRunID).
		Scan(&stalledStatus, &stalledErr); err != nil {
		t.Fatalf("read stalled node: %v", err)
	}
	if stalledStatus != "failed" || !strings.Contains(string(stalledErr), "worker_stalled") {
		t.Fatalf("stale heartbeat node must fail as worker_stalled, got status=%s err=%s", stalledStatus, stalledErr)
	}
}

// Calling CancelRun while a node is actively executing must cancel the
// executor's context promptly (even across separate Engine instances via
// LISTEN janusly_run_cancel), settle the in-flight node as cancelled (not
// failed/DLQ), and never schedule or execute downstream nodes.
func TestCooperativeCancelAbortsInFlightNodeAndSkipsDownstream(t *testing.T) {
	ctx, pool, workerEng, org := newHarness(t)
	// Separate Engine simulates a peer API replica issuing CancelRun over Postgres.
	apiEng := New(pool)

	runID, err := apiEng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, linearDoc)})
	if err != nil {
		t.Fatalf("start: %v", err)
	}

	firstStarted := make(chan struct{})
	firstCtxDone := make(chan error, 1)
	var secondCalls atomic.Int32

	exec := func(execCtx context.Context, _ ClaimedNode, node domain.Node, _ *domain.Workflow, _ map[string]any) (any, error) {
		if node.ID == "second" {
			secondCalls.Add(1)
			return map[string]any{"unexpected": true}, nil
		}
		close(firstStarted)
		<-execCtx.Done()
		firstCtxDone <- execCtx.Err()
		return nil, execCtx.Err()
	}

	listenReady := make(chan struct{})
	var listenOnce sync.Once
	workerEng.onCancelListenReady = func() {
		listenOnce.Do(func() { close(listenReady) })
	}

	workerCtx, cancelWorkers := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = workerEng.RunWorkers(workerCtx, 2, 20*time.Millisecond, exec, quietLogger())
	}()
	t.Cleanup(func() {
		cancelWorkers()
		<-done
	})

	select {
	case <-firstStarted:
	case <-time.After(5 * time.Second):
		t.Fatal("first node never started")
	}
	select {
	case <-listenReady:
	case <-time.After(5 * time.Second):
		t.Fatal("LISTEN janusly_run_cancel was not established")
	}

	// Heartbeat polling stays at its 30s default so prompt cancellation proves NOTIFY delivery.
	cancelAt := time.Now()
	if err := apiEng.CancelRun(ctx, runID, "operator", map[string]any{"reason": "stop now"}); err != nil {
		t.Fatalf("cancel run: %v", err)
	}

	select {
	case err := <-firstCtxDone:
		if err == nil {
			t.Fatal("expected cancelled context error")
		}
		if elapsed := time.Since(cancelAt); elapsed > 3*time.Second {
			t.Fatalf("in-flight node took too long to observe cancel: %v", elapsed)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("in-flight node context was not cancelled promptly")
	}

	// Wait for worker to commit the node's cancelled terminal state.
	deadline := time.Now().Add(5 * time.Second)
	for {
		var firstStatus, secondStatus, runStatus string
		_ = pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'first'`, runID).Scan(&firstStatus)
		_ = pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'second'`, runID).Scan(&secondStatus)
		_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, runID).Scan(&runStatus)
		if firstStatus == "cancelled" && secondStatus == "cancelled" && runStatus == "cancelled" {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("expected all cancelled, got run=%s first=%s second=%s", runStatus, firstStatus, secondStatus)
		}
		time.Sleep(20 * time.Millisecond)
	}

	var deadLetters int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM dead_letters WHERE run_id = $1`, runID).Scan(&deadLetters); err != nil {
		t.Fatalf("count dead letters: %v", err)
	}
	if deadLetters != 0 {
		t.Fatalf("cancelled in-flight node must not create a dead letter, got %d", deadLetters)
	}
	if secondCalls.Load() != 0 {
		t.Fatalf("downstream node must not execute after cancellation, got %d calls", secondCalls.Load())
	}
}

// Even without RunWorkers' LISTEN loop, the per-node heartbeat detects
// run.status = 'cancelled' and aborts an actively running agent node.
func TestHeartbeatFallbackCancelsInFlightAgentNode(t *testing.T) {
	ctx, pool, _, org := newHarness(t)
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")

	reqStarted := make(chan struct{})
	var reqOnce sync.Once
	slowServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		reqOnce.Do(func() { close(reqStarted) })
		<-r.Context().Done()
	}))
	defer slowServer.Close()

	eng := New(pool)
	eng.nodeHeartbeatInterval = 30 * time.Millisecond
	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})

	wf := &domain.Workflow{
		ID: "wf-agent-cancel", Name: "Agent Cancel", DSLVersion: "1.0",
		Nodes: []domain.Node{
			{ID: "agent_step", Type: "agent", Config: map[string]any{
				"goal": "call api for status", "url": slowServer.URL, "maxSteps": float64(5),
			}},
			{ID: "after", Type: "noop", Config: map[string]any{}},
		},
		Edges: []domain.Edge{{From: "agent_step", To: "after"}},
	}
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: wf})
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	claims, err := eng.claimBatch(ctx, 1)
	if err != nil || len(claims) != 1 {
		t.Fatalf("claim: len=%d err=%v", len(claims), err)
	}

	execCtx, cancelExec := context.WithCancel(ctx)
	execDone := make(chan struct{})
	go func() {
		defer close(execDone)
		eng.executeClaim(execCtx, claims[0], dispatcher.Execute, quietLogger())
	}()
	// Cancel and wait for executeClaim BEFORE slowServer.Close() runs in LIFO order.
	defer func() {
		cancelExec()
		<-execDone
	}()

	select {
	case <-reqStarted:
	case <-time.After(5 * time.Second):
		t.Fatal("agent HTTP tool never reached upstream")
	}

	// Mark run cancelled directly in SQL (bypassing in-process cancelInFlightRun
	// and pg_notify) to exercise the heartbeat polling fallback explicitly.
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'cancelled' WHERE id = $1`, runID); err != nil {
		t.Fatalf("mark run cancelled: %v", err)
	}

	select {
	case <-execDone:
	case <-time.After(5 * time.Second):
		t.Fatal("heartbeat fallback did not cancel running agent node")
	}

	var agentStatus, afterStatus string
	if err := pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'agent_step'`, runID).Scan(&agentStatus); err != nil {
		t.Fatalf("read agent_step status: %v", err)
	}
	if err := pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'after'`, runID).Scan(&afterStatus); err != nil {
		t.Fatalf("read after status: %v", err)
	}
	if agentStatus != "cancelled" {
		t.Fatalf("agent_step status = %s, want cancelled", agentStatus)
	}
	if afterStatus == "queued" || afterStatus == "running" || afterStatus == "succeeded" {
		t.Fatalf("downstream node must not run after cancellation, got %s", afterStatus)
	}
	var deadLetters int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM dead_letters WHERE run_id = $1`, runID).Scan(&deadLetters); err != nil {
		t.Fatalf("count dead letters: %v", err)
	}
	if deadLetters != 0 {
		t.Fatalf("cancelled agent node must not dead-letter, got %d", deadLetters)
	}
}

// If a worker dies after a run is cancelled, the stalled-node reaper must
// settle the abandoned running node as cancelled without dead-lettering it.
func TestReaperSettlesAbandonedRunningNodeOnCancelledRun(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, linearDoc)})
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	if _, err := eng.claimBatch(ctx, 1); err != nil {
		t.Fatalf("claim: %v", err)
	}
	if err := eng.CancelRun(ctx, runID, "operator", map[string]any{"reason": "worker crashed"}); err != nil {
		t.Fatalf("cancel run: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE run_nodes
		SET started_at = now() - interval '2 hours',
		    heartbeat_at = now() - interval '2 hours'
		WHERE run_id = $1 AND node_id = 'first'`, runID); err != nil {
		t.Fatalf("age cancelled running node: %v", err)
	}
	reaped, err := eng.ReapStalledNodes(ctx, 5*time.Minute, 50, quietLogger())
	if err != nil {
		t.Fatalf("reap cancelled run node: %v", err)
	}
	if reaped != 1 {
		t.Fatalf("expected 1 abandoned running node settled, got %d", reaped)
	}
	var nodeStatus string
	if err := pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'first'`, runID).Scan(&nodeStatus); err != nil {
		t.Fatalf("read node status: %v", err)
	}
	if nodeStatus != "cancelled" {
		t.Fatalf("abandoned node status = %s, want cancelled", nodeStatus)
	}
	var deadLetters int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM dead_letters WHERE run_id = $1`, runID).Scan(&deadLetters); err != nil {
		t.Fatalf("count dead letters: %v", err)
	}
	if deadLetters != 0 {
		t.Fatalf("reaped cancelled node must not dead-letter, got %d", deadLetters)
	}
}

// AI and tool nodes answer an aborted call with a normal-looking envelope, and
// a write may already have left; neither may settle the node as succeeded.
func TestCancelledNodeKeepsItsOutputAndWriteEvidence(t *testing.T) {
	ctx, pool, _, org := newHarness(t)
	for _, tc := range []struct {
		name      string
		output    any
		err       error
		writeSide bool
	}{
		{name: "fallback envelope", output: map[string]any{"mode": "fallback", "aiError": "context canceled"}},
		{name: "write in flight", err: &executors.ExecErrorShape{Message: "aborted", WriteSide: true}, writeSide: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			eng := New(pool)
			runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, linearDoc)})
			if err != nil {
				t.Fatalf("start: %v", err)
			}
			claims, err := eng.claimBatch(ctx, 1)
			if err != nil || len(claims) != 1 || claims[0].RunID != runID {
				t.Fatalf("claim: %+v err=%v", claims, err)
			}
			eng.executeClaim(ctx, claims[0], func(execCtx context.Context, _ ClaimedNode, _ domain.Node, _ *domain.Workflow, _ map[string]any) (any, error) {
				if err := eng.CancelRun(ctx, runID, "operator", nil); err != nil {
					t.Errorf("cancel: %v", err)
				}
				<-execCtx.Done()
				return tc.output, tc.err
			}, quietLogger())

			var nodeStatus, runStatus, stateJSON, payload string
			if err := pool.QueryRow(ctx, `SELECT rn.status, r.status, rn.state_json::text, e.payload::text
				FROM run_nodes rn JOIN runs r ON r.id = rn.run_id
				JOIN run_events e ON e.run_id = rn.run_id AND e.node_id = rn.node_id AND e.type = 'node.cancelled'
				WHERE rn.run_id = $1 AND rn.node_id = 'first'`, runID).Scan(&nodeStatus, &runStatus, &stateJSON, &payload); err != nil {
				t.Fatalf("read settled node: %v", err)
			}
			if nodeStatus != "cancelled" || runStatus != "cancelled" {
				t.Fatalf("node=%s run=%s, want both cancelled", nodeStatus, runStatus)
			}
			if tc.output != nil && !strings.Contains(stateJSON, "fallback") {
				t.Fatalf("partial output lost: %s", stateJSON)
			}
			if strings.Contains(payload, "writeSide") != tc.writeSide {
				t.Fatalf("write evidence = %s, want writeSide=%v", payload, tc.writeSide)
			}
		})
	}
}

func TestQuarantineNeverReopensACancelledRun(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)
	for status, want := range map[string]string{"cancelled": "cancelled", "running": "waiting"} {
		runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, linearDoc)})
		if err != nil {
			t.Fatalf("start: %v", err)
		}
		if _, err := pool.Exec(ctx, `UPDATE runs SET status = $2 WHERE id = $1`, runID, status); err != nil {
			t.Fatalf("set status: %v", err)
		}
		if err := q.SetRunSemanticOutcome(ctx, store.SetRunSemanticOutcomeParams{ID: runID, Quarantine: true, ViolationCount: 1}); err != nil {
			t.Fatalf("set outcome: %v", err)
		}
		var got string
		if err := pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, runID).Scan(&got); err != nil || got != want {
			t.Fatalf("quarantine on a %s run left it %s, want %s (err=%v)", status, got, want, err)
		}
	}
}
