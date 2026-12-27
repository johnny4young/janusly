package engine

import (
	"testing"

	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/ratelimit"
)

func TestWithRateLimiterSharesProcessLimiter(t *testing.T) {
	shared := ratelimit.New(nil, ratelimit.Hooks{})
	eng := New(nil, WithRateLimiter(shared))

	if got := eng.rateLimiter(); got != shared {
		t.Fatalf("engine.rateLimiter() returned %p, want shared %p", got, shared)
	}
	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	if dispatcher.aiLimiter != shared {
		t.Fatalf("dispatcher.aiLimiter = %p, want shared %p", dispatcher.aiLimiter, shared)
	}
}
