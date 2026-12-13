package executors

import (
	"context"
	"errors"
	"sync/atomic"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/tools"
)

func TestAgentLoopStopsPromptlyOnContextCancellation(t *testing.T) {
	registry := tools.NewRegistry()
	started := make(chan struct{})
	var calls atomic.Int32
	registry.Register(tools.Definition{
		Name: "test.block", Local: true,
		Execute: func(ctx context.Context, _ map[string]any) (map[string]any, error) {
			if calls.Add(1) == 1 {
				close(started)
			}
			<-ctx.Done()
			return nil, ctx.Err()
		},
	})

	ctx, cancel := context.WithCancel(context.Background())
	errCh := make(chan error, 1)
	go func() {
		_, err := NewAgentExecutor(registry, nil)(ctx, Input{
			Config: map[string]any{
				"planner": "rules", "tool": "test.block", "maxSteps": float64(5),
			},
		})
		errCh <- err
	}()

	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("tool never started")
	}
	cancel()

	select {
	case err := <-errCh:
		var shape *ExecErrorShape
		if !errors.As(err, &shape) || shape.Code != "NODE_CANCELLED" {
			t.Fatalf("expected NODE_CANCELLED ExecErrorShape, got %T %v", err, err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("agent loop did not exit promptly on cancellation")
	}
	if calls.Load() != 1 {
		t.Fatalf("cancelled agent must not run further steps, got %d calls", calls.Load())
	}
}

func TestAgentLoopReturnsTimeoutErrorOnParentDeadline(t *testing.T) {
	registry := tools.NewRegistry()
	registry.Register(tools.Definition{
		Name: "test.check_deadline", Local: true,
		Execute: func(ctx context.Context, _ map[string]any) (map[string]any, error) {
			<-ctx.Done()
			return nil, ctx.Err()
		},
	})

	ctx, cancel := context.WithTimeout(context.Background(), 250*time.Millisecond)
	defer cancel()
	_, err := NewAgentExecutor(registry, nil)(ctx, Input{
		Config: map[string]any{
			"planner": "rules", "tool": "test.check_deadline", "maxSteps": float64(5),
		},
	})
	var shape *ExecErrorShape
	if !errors.As(err, &shape) || shape.Code != "NODE_TIMEOUT" {
		t.Fatalf("expected NODE_TIMEOUT ExecErrorShape, got %T %v", err, err)
	}
}

func TestAgentToolReceivesDefaultTimeoutWhenOmitted(t *testing.T) {
	registry := tools.NewRegistry()
	var remaining time.Duration
	registry.Register(tools.Definition{
		Name: "test.deadline_probe", Local: true,
		Execute: func(ctx context.Context, _ map[string]any) (map[string]any, error) {
			deadline, ok := ctx.Deadline()
			if !ok {
				t.Error("expected default per-tool deadline when timeoutMs is omitted")
				return map[string]any{}, nil
			}
			remaining = time.Until(deadline)
			return map[string]any{"ok": true}, nil
		},
	})

	_, err := NewAgentExecutor(registry, nil)(context.Background(), Input{
		Config: map[string]any{
			"planner": "rules", "tool": "test.deadline_probe", "maxSteps": float64(1),
		},
	})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if remaining <= 0 || remaining > agentDefaultToolTimeout+time.Second {
		t.Fatalf("default tool timeout out of expected range: %v", remaining)
	}
}

func TestMultiAgentSequentialStopsOnCancellation(t *testing.T) {
	registry := tools.NewRegistry()
	var calls atomic.Int32
	started := make(chan struct{})
	registry.Register(tools.Definition{
		Name: "test.member_block", Local: true,
		Execute: func(ctx context.Context, _ map[string]any) (map[string]any, error) {
			if calls.Add(1) == 1 {
				close(started)
			}
			<-ctx.Done()
			return nil, ctx.Err()
		},
	})

	ctx, cancel := context.WithCancel(context.Background())
	errCh := make(chan error, 1)
	go func() {
		_, err := NewMultiAgentExecutor(registry, nil)(ctx, Input{
			Config: map[string]any{
				"mode":            "sequential",
				"continueOnError": true,
				"agents": []any{
					map[string]any{"name": "a1", "goal": "step 1", "tool": "test.member_block", "maxSteps": float64(2)},
					map[string]any{"name": "a2", "goal": "step 2", "tool": "test.member_block", "maxSteps": float64(2)},
				},
			},
		})
		errCh <- err
	}()

	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("first member never started")
	}
	cancel()

	select {
	case err := <-errCh:
		var shape *ExecErrorShape
		if !errors.As(err, &shape) || shape.Code != "NODE_CANCELLED" {
			t.Fatalf("expected NODE_CANCELLED, got %T %v", err, err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("multi_agent did not exit promptly on cancellation")
	}
	if calls.Load() != 1 {
		t.Fatalf("second crew member must not start after cancellation, got %d calls", calls.Load())
	}
}
