package engine

import (
	"context"
	"errors"
	"slices"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/config"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
)

func TestNodeDeadlinesStayStrictlyBelowReaperThreshold(t *testing.T) {
	configs := []config.Reaper{
		{Interval: time.Minute, Threshold: time.Hour, Floor: 15 * time.Minute},
		{Interval: time.Minute, Threshold: 15 * time.Minute, Floor: 15 * time.Minute},
		{Interval: time.Minute, Threshold: 2 * time.Minute, Floor: 15 * time.Minute, FloorOverridden: false},
		{Interval: time.Minute, Threshold: 2 * time.Minute, Floor: 15 * time.Minute, FloorOverridden: true},
		{Interval: time.Minute, Threshold: 500 * time.Millisecond, Floor: 500 * time.Millisecond, FloorOverridden: true},
	}
	for _, reaper := range configs {
		effective := reaper.EffectiveThreshold()
		eng := New(nil, WithReaper(reaper))
		for nodeType := range domain.ExecutableNodeTypes {
			deadline := eng.nodeDeadline(nodeType)
			if deadline <= 0 || deadline >= effective {
				t.Fatalf("nodeType=%s effective=%v overridden=%v: deadline=%v must be in (0, effective)",
					nodeType, effective, reaper.FloorOverridden, deadline)
			}
		}
	}

	// Default 1h reaper leaves distinct per-type budgets intact.
	eng := New(nil)
	if eng.nodeDeadline("noop") >= eng.nodeDeadline("http") {
		t.Fatalf("expected noop deadline (%v) < http deadline (%v)", eng.nodeDeadline("noop"), eng.nodeDeadline("http"))
	}
	if eng.nodeDeadline("http") >= eng.nodeDeadline("agent") {
		t.Fatalf("expected http deadline (%v) < agent deadline (%v)", eng.nodeDeadline("http"), eng.nodeDeadline("agent"))
	}
	// A long agent or loop is limited only by the threshold the operator sets.
	raised := New(nil, WithReaper(config.Reaper{Interval: time.Minute, Threshold: 3 * time.Hour, Floor: 15 * time.Minute}))
	for _, nodeType := range []string{"agent", "multi_agent", "loop"} {
		if got := eng.nodeDeadline(nodeType); got != 59*time.Minute {
			t.Fatalf("%s deadline = %v, want 59m under the default threshold", nodeType, got)
		}
		if got := raised.nodeDeadline(nodeType); got != 179*time.Minute {
			t.Fatalf("%s deadline = %v, want 2h59m under a 3h threshold", nodeType, got)
		}
	}
}

func TestNodeExecutionDeadlineErrorClassifiesAsTimeoutAndPreservesWriteSide(t *testing.T) {
	readErr := nodeExecutionDeadlineError(15*time.Minute, context.DeadlineExceeded)
	serr := serializeError(readErr)
	if serr["code"] != "NODE_TIMEOUT" || serr["name"] != "NodeTimeoutError" {
		t.Fatalf("unexpected serialized timeout error: %+v", serr)
	}
	if serr["writeSide"] == true {
		t.Fatalf("read-only deadline error must not be marked writeSide: %+v", serr)
	}
	labels := classifyError(serr)
	if !slices.Contains(labels, "timeout") || !slices.Contains(labels, "NODE_TIMEOUT") {
		t.Fatalf("timeout labels missing: %v", labels)
	}
	if !shouldRetry(serr, &RetryPolicy{MaxAttempts: 3, RetryOn: []string{"timeout"}}) {
		t.Fatal("read-only timeout should be eligible for retryOn=timeout")
	}

	writeCause := &executors.ExecErrorShape{Message: "aborted", WriteSide: true}
	writeErr := nodeExecutionDeadlineError(15*time.Minute, writeCause)
	writeSerr := serializeError(writeErr)
	if writeSerr["writeSide"] != true {
		t.Fatalf("write-side flag must survive deadline wrapping: %+v", writeSerr)
	}
	if shouldRetry(writeSerr, &RetryPolicy{MaxAttempts: 3, RetryOn: []string{"timeout"}}) {
		t.Fatal("write-side deadline error must never auto-retry")
	}
}

func TestInFlightRegistryCancelsOnlyMatchingRun(t *testing.T) {
	eng := New(nil)
	ctxA, cancelA := context.WithCancelCause(context.Background())
	defer cancelA(nil)
	ctxB, cancelB := context.WithCancelCause(context.Background())
	defer cancelB(nil)

	unregA := eng.registerInFlight("run-a", cancelA)
	defer unregA()
	unregB := eng.registerInFlight("run-b", cancelB)
	defer unregB()

	eng.cancelInFlightRun("run-a")
	if !errors.Is(context.Cause(ctxA), errRunCancelled) {
		t.Fatalf("run-a context must cancel with errRunCancelled, got %v", context.Cause(ctxA))
	}
	if ctxB.Err() != nil {
		t.Fatalf("run-b context must remain active, got %v", ctxB.Err())
	}
}
