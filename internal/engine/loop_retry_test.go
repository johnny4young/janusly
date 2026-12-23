package engine

import (
	"testing"

	"github.com/johnny4young/janusly/internal/domain"
)

func TestShouldRetryExcludesLoopConfirmationAndFencingErrors(t *testing.T) {
	t.Parallel()
	policy := &RetryPolicy{MaxAttempts: 3}
	for _, code := range []string{"LOOP_INPUTS_CHANGED", "LOOP_AMBIGUOUS_ITEMS", "LOOP_EXECUTION_SUPERSEDED"} {
		serr := map[string]any{
			"code":      code,
			"writeSide": false,
			"message":   "loop guard blocked execution",
		}
		if shouldRetry(serr, policy) {
			t.Fatalf("shouldRetry(%s) = true on read-side loop, want false", code)
		}
	}
}

func TestLoopConfigDigestIgnoresOperationalTuning(t *testing.T) {
	t.Parallel()
	base := map[string]any{
		"mode":        "for_each",
		"tool":        "http.request",
		"items":       []any{"a", "b"},
		"input":       map[string]any{"url": "https://example.com/{{item}}", "method": "POST"},
		"concurrency": float64(2),
		"timeoutMs":   float64(5000),
		"retry":       map[string]any{"maxAttempts": float64(1)},
	}
	tuned := map[string]any{
		"mode":                  "for_each",
		"tool":                  "http.request",
		"items":                 []any{"a", "b"},
		"input":                 map[string]any{"method": "POST", "url": "https://example.com/{{item}}"},
		"concurrency":           float64(8),
		"timeoutMs":             float64(30000),
		"toleratedFailureCount": float64(1),
		"retry":                 map[string]any{"maxAttempts": float64(3)},
	}
	if domain.LoopConfigDigest(base) != domain.LoopConfigDigest(tuned) {
		t.Fatal("operational tuning (retry/timeoutMs/concurrency/budget) changed LoopConfigDigest")
	}

	changed := map[string]any{
		"mode":  "for_each",
		"tool":  "http.request",
		"items": []any{"a", "b"},
		"input": map[string]any{"url": "https://example.com/v2/{{item}}", "method": "POST"},
	}
	if domain.LoopConfigDigest(base) == domain.LoopConfigDigest(changed) {
		t.Fatal("payload URL change produced identical LoopConfigDigest")
	}
}
