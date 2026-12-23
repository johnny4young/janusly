//go:build integration

package engine

import (
	"bytes"
	"context"
	"errors"
	"log/slog"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
)

// supersededClaim returns the claim of a worker that stalled until its node was
// reaped and redriven, and the claim that replaced it. Both read attempt 1.
func supersededClaim(t *testing.T, ctx context.Context, pool *pgxpool.Pool, eng *Engine, org string) (stale, current ClaimedNode) {
	t.Helper()
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, `{"id":"wf-fence","name":"Fence","dslVersion":"1.0",
		"nodes":[{"id":"first","type":"noop","config":{}},{"id":"second","type":"noop","config":{}}],
		"edges":[{"from":"first","to":"second"}]}`)})
	if err != nil {
		t.Fatalf("start run: %v", err)
	}
	stale = claimQueuedNode(t, ctx, pool, org, runID, "first")
	if err := eng.FailNode(ctx, stale, errors.New("worker stalled")); err != nil {
		t.Fatalf("reap first claim: %v", err)
	}
	if err := eng.RedriveRunNode(ctx, org, runID, "first", "operator"); err != nil {
		t.Fatalf("redrive: %v", err)
	}
	current = claimQueuedNode(t, ctx, pool, org, runID, "first")
	if stale.Attempt != current.Attempt {
		t.Fatalf("attempts %d and %d must match for this race", stale.Attempt, current.Attempt)
	}
	return stale, current
}

type runFacts struct {
	node, downstream, run string
	attempt, generation   int
	events, deadLetters   int
	wakeups               int
}

func readRunFacts(t *testing.T, ctx context.Context, pool *pgxpool.Pool, runID string) runFacts {
	t.Helper()
	var facts runFacts
	if err := pool.QueryRow(ctx, `SELECT f.status, s.status, r.status, f.attempts, f.queue_publication_generation,
		(SELECT count(*) FROM run_events WHERE run_id = r.id),
		(SELECT count(*) FROM dead_letters WHERE run_id = r.id),
		(SELECT count(*) FROM run_wakeups WHERE run_node_id = f.id)
		FROM runs r JOIN run_nodes f ON f.run_id = r.id AND f.node_id = 'first'
		JOIN run_nodes s ON s.run_id = r.id AND s.node_id = 'second' WHERE r.id = $1`, runID).Scan(
		&facts.node, &facts.downstream, &facts.run, &facts.attempt, &facts.generation,
		&facts.events, &facts.deadLetters, &facts.wakeups); err != nil {
		t.Fatalf("read run facts: %v", err)
	}
	return facts
}

// A redrive resets attempts, so only the generation tells a stalled worker's
// claim from the one that replaced it. Its outcome must leave no trace.
func TestStaleClaimOutcomeLeavesTheNewClaimRunning(t *testing.T) {
	retrying := domain.Node{ID: "first", Type: "noop", Config: map[string]any{"retry": map[string]any{"maxAttempts": float64(3), "delayMs": float64(1)}}}
	for name, persist := range map[string]func(ctx context.Context, eng *Engine, claim ClaimedNode) error{
		"complete": func(ctx context.Context, eng *Engine, claim ClaimedNode) error {
			return eng.CompleteNode(ctx, claim, map[string]any{"stale": true})
		},
		"fail": func(ctx context.Context, eng *Engine, claim ClaimedNode) error {
			return eng.FailNode(ctx, claim, errors.New("stale failure"))
		},
		"retry": func(ctx context.Context, eng *Engine, claim ClaimedNode) error {
			return eng.RetryOrFail(ctx, claim, retrying, errors.New("stale failure"))
		},
		"waiting": func(ctx context.Context, eng *Engine, claim ClaimedNode) error {
			return eng.MarkNodeWaiting(ctx, claim, executors.Waiting{Reason: "stale", Metadata: map[string]any{"kind": "webhook"}})
		},
	} {
		t.Run(name, func(t *testing.T) {
			ctx, pool, eng, org := newHarness(t)
			stale, current := supersededClaim(t, ctx, pool, eng, org)
			before := readRunFacts(t, ctx, pool, current.RunID)

			if err := persist(ctx, eng, stale); err != nil {
				t.Fatalf("stale outcome must be dropped, not fail: %v", err)
			}
			if after := readRunFacts(t, ctx, pool, current.RunID); after != before || after.node != "running" {
				t.Fatalf("stale outcome changed the run:\nbefore %+v\nafter  %+v", before, after)
			}

			if err := persist(ctx, eng, current); err != nil {
				t.Fatalf("current outcome: %v", err)
			}
			if after := readRunFacts(t, ctx, pool, current.RunID); after.node == "running" {
				t.Fatalf("current claim could not settle its node: %+v", after)
			}
		})
	}
}

func TestStaleCancelLeavesTheNewClaimRunning(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	stale, current := supersededClaim(t, ctx, pool, eng, org)
	if err := eng.CancelRun(ctx, current.RunID, "", nil); err != nil {
		t.Fatalf("cancel run: %v", err)
	}
	before := readRunFacts(t, ctx, pool, current.RunID)
	if err := eng.cancelRunningNode(ctx, stale); err != nil {
		t.Fatalf("stale cancel: %v", err)
	}
	if after := readRunFacts(t, ctx, pool, current.RunID); after != before || after.node != "running" {
		t.Fatalf("stale cancel changed the run:\nbefore %+v\nafter  %+v", before, after)
	}
	if err := eng.cancelRunningNode(ctx, current); err != nil {
		t.Fatalf("current cancel: %v", err)
	}
	if after := readRunFacts(t, ctx, pool, current.RunID); after.node != "cancelled" {
		t.Fatalf("current claim could not cancel its node: %+v", after)
	}
}

func TestHeartbeatReportsASupersededClaimLost(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	eng.nodeHeartbeatInterval = 20 * time.Millisecond
	stale, current := supersededClaim(t, ctx, pool, eng, org)
	beat := func(claim ClaimedNode, wait time.Duration) error {
		execCtx, cancel := context.WithCancelCause(ctx)
		defer cancel(nil)
		stop := eng.startNodeHeartbeat(ctx, execCtx, claim, cancel, quietLogger())
		defer stop()
		select {
		case <-execCtx.Done():
			return context.Cause(execCtx)
		case <-time.After(wait):
			return nil
		}
	}
	if err := beat(stale, 5*time.Second); !errors.Is(err, errClaimLost) {
		t.Fatalf("stale heartbeat = %v, want claim lost", err)
	}
	if err := beat(current, 300*time.Millisecond); err != nil {
		t.Fatalf("current heartbeat = %v, want still held", err)
	}
}

// A stalled subworkflow step must not start a child for a node it lost.
func TestStaleClaimCannotStartASubworkflowChild(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	stale, current := supersededClaim(t, ctx, pool, eng, org)
	child := mustParse(t, `{"id":"wf-fence-child","name":"Child","dslVersion":"1.0","nodes":[{"id":"only","type":"noop","config":{}}],"edges":[]}`)
	start := func(claim ClaimedNode) error {
		_, err := eng.StartRun(ctx, StartInput{
			OrgID: org, Workflow: child, ParentRunID: claim.RunID, ParentNodeID: claim.NodeID, ParentLinkKind: "subworkflow",
			ParentCheckpoint: &ParentCheckpoint{RunID: claim.RunID, NodeID: claim.NodeID, Generation: claim.generation, ChildWorkflowID: "wf-fence-child", Depth: 1},
		})
		return err
	}
	before := readRunFacts(t, ctx, pool, current.RunID)
	if err := start(stale); !errors.Is(err, ErrParentCheckpointConflict) {
		t.Fatalf("stale child start err = %v, want a checkpoint conflict", err)
	}
	var children int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM runs WHERE parent_run_id = $1`, current.RunID).Scan(&children); err != nil || children != 0 {
		t.Fatalf("children = %d err=%v, want none", children, err)
	}
	if after := readRunFacts(t, ctx, pool, current.RunID); after != before {
		t.Fatalf("stale child start changed the parent:\nbefore %+v\nafter  %+v", before, after)
	}
	if err := start(current); err != nil {
		t.Fatalf("current child start: %v", err)
	}
}

// The reaper scans without a lock, so its row can be redriven before it acts.
func TestReaperCarriesTheGenerationItScanned(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	stale, current := supersededClaim(t, ctx, pool, eng, org)
	scanned := func(claim ClaimedNode) stalledCandidate {
		return stalledCandidate{RowID: claim.RowID, RunID: claim.RunID, NodeID: claim.NodeID, OrgID: org,
			Attempt: claim.Attempt, Generation: claim.generation, RunStatus: "running"}
	}
	before := readRunFacts(t, ctx, pool, current.RunID)
	var logs bytes.Buffer
	if eng.reapStalledCandidate(ctx, scanned(stale), time.Hour, nil, slog.New(slog.NewTextHandler(&logs, nil))) || logs.Len() != 0 {
		t.Fatalf("outdated scan was reported as a reap: %s", logs.String())
	}
	if after := readRunFacts(t, ctx, pool, current.RunID); after != before {
		t.Fatalf("outdated scan reaped the new claim:\nbefore %+v\nafter  %+v", before, after)
	}
	if _, err := pool.Exec(ctx, `UPDATE run_nodes SET heartbeat_at = now() - interval '2 hours' WHERE id = $1`, current.RowID); err != nil {
		t.Fatalf("age heartbeat: %v", err)
	}
	result, err := eng.reapScopedStalledNodes(ctx, org, current.RunID, time.Hour, nil, quietLogger())
	if after := readRunFacts(t, ctx, pool, current.RunID); err != nil || result.Reaped != 1 || after.node != "failed" {
		t.Fatalf("stalled claim not reaped: result=%+v err=%v facts=%+v", result, err, after)
	}
}

// A stalled worker reaches the approval gate after its node moved on. It must
// not spend the new claim's decision nor open a request nobody waits on.
func TestStaleClaimCannotUseToolApprovals(t *testing.T) {
	input := map[string]any{"value": "a"}
	type rows struct{ total, spent int }
	setup := func(t *testing.T) (context.Context, *Engine, func() ClaimedNode, func(ClaimedNode), func() rows) {
		ctx, pool, eng, org := newHarness(t)
		runID := startToolApprovalRun(t, ctx, eng, org, "alice", []domain.Node{approvalTool(input)}, nil)
		next := func() ClaimedNode { return claimNext(t, ctx, pool, org, runID) }
		reap := func(claim ClaimedNode) {
			if err := eng.FailNode(ctx, claim, errors.New("worker stalled")); err != nil {
				t.Fatalf("reap: %v", err)
			}
		}
		count := func() (got rows) {
			if err := pool.QueryRow(ctx, `SELECT count(*), count(consumed_at) FROM tool_approval_requests WHERE run_id = $1`, runID).Scan(&got.total, &got.spent); err != nil {
				t.Fatalf("count approvals: %v", err)
			}
			return got
		}
		return ctx, eng, next, reap, count
	}
	redrive := func(t *testing.T, ctx context.Context, eng *Engine, claim ClaimedNode) {
		if err := eng.RedriveRunNode(ctx, claim.OrgID, claim.RunID, claim.NodeID, "operator"); err != nil {
			t.Fatalf("redrive: %v", err)
		}
	}
	refused := func(t *testing.T, ctx context.Context, eng *Engine, stale ClaimedNode, count func() rows, want rows) {
		t.Helper()
		_, paused, err := eng.gateToolApproval(ctx, stale, "text.uppercase", input, nil)
		if got := count(); !errors.Is(err, errClaimLost) || paused || got != want {
			t.Fatalf("stale gate: err=%v paused=%v approvals=%+v, want claim lost and %+v", err, paused, got, want)
		}
	}

	for status, code := range map[string]string{ToolApprovalApproved: "", ToolApprovalDenied: "TOOL_APPROVAL_DENIED"} {
		t.Run(status, func(t *testing.T) {
			ctx, eng, next, reap, count := setup(t)
			stale := next()
			reap(stale)
			redrive(t, ctx, eng, stale)
			current := next()
			waiting, paused, err := eng.gateToolApproval(ctx, current, "text.uppercase", input, nil)
			if err != nil || !paused {
				t.Fatalf("request approval: paused=%v err=%v", paused, err)
			}
			if err := eng.MarkNodeWaiting(ctx, current, waiting); err != nil {
				t.Fatalf("wait: %v", err)
			}
			if _, _, err := eng.DecideToolApproval(ctx, ToolApprovalDecision{OrgID: stale.OrgID, ApprovalID: waiting.Metadata["approvalId"].(string),
				Actor: "bob", ParamsDigest: waiting.Metadata["paramsDigest"].(string), Status: status}); err != nil {
				t.Fatalf("decide: %v", err)
			}
			current = next()
			refused(t, ctx, eng, stale, count, rows{total: 1})

			_, paused, err = eng.gateToolApproval(ctx, current, "text.uppercase", input, nil)
			var coded *ExecError
			if errors.As(err, &coded) != (code != "") || (coded != nil && coded.Code != code) || paused || count().spent != 1 {
				t.Fatalf("current gate: err=%v paused=%v approvals=%+v", err, paused, count())
			}
		})
	}
	t.Run("new request", func(t *testing.T) {
		ctx, eng, next, reap, count := setup(t)
		stale := next()
		reap(stale)
		refused(t, ctx, eng, stale, count, rows{}) // Same generation, no longer running.
		redrive(t, ctx, eng, stale)
		current := next()
		refused(t, ctx, eng, stale, count, rows{})
		if _, paused, err := eng.gateToolApproval(ctx, current, "text.uppercase", input, nil); err != nil || !paused || count().total != 1 {
			t.Fatalf("current gate: paused=%v err=%v approvals=%+v", paused, err, count())
		}
	})
}

// A claim built without its generation is a bug to surface, not a lost race.
func TestUnfencedClaimIsRefused(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	_, claim := supersededClaim(t, ctx, pool, eng, org)
	claim.generation = 0
	retrying := domain.Node{ID: "first", Type: "noop", Config: map[string]any{"retry": map[string]any{"maxAttempts": float64(3)}}}
	before := readRunFacts(t, ctx, pool, claim.RunID)
	for name, err := range map[string]error{
		"complete": eng.CompleteNode(ctx, claim, nil),
		"fail":     eng.FailNode(ctx, claim, errors.New("boom")),
		"retry":    eng.RetryOrFail(ctx, claim, retrying, errors.New("boom")),
		"waiting":  eng.MarkNodeWaiting(ctx, claim, executors.Waiting{Reason: "wait"}),
	} {
		if !errors.Is(err, errClaimUnfenced) {
			t.Errorf("%s err = %v, want errClaimUnfenced", name, err)
		}
	}
	if after := readRunFacts(t, ctx, pool, claim.RunID); after != before {
		t.Fatalf("unfenced claim changed the run:\nbefore %+v\nafter  %+v", before, after)
	}
}
