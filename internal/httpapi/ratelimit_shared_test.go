package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/ratelimit"
)

func TestV1ServerHealthReflectsSharedRateLimiterDegradation(t *testing.T) {
	t.Parallel()

	tracker := ratelimit.NewTracker(nil, audit.Writer{})
	tracker.SetNow(func() time.Time { return time.Date(2026, 9, 15, 12, 0, 0, 0, time.UTC) })
	limiter := ratelimit.New(nil, ratelimit.Hooks{
		OnError:   tracker.RecordError,
		OnSuccess: tracker.RecordRecovery,
	})

	eng := engine.New(nil, engine.WithRateLimiter(limiter))
	handler, shutdown, err := NewV1HandlerWithOptions(eng, nil, V1ServerOptions{
		FeedbackMemoryWorkers:       1,
		FeedbackMemoryQueueCapacity: 4,
		FeedbackMemoryTaskTimeout:   time.Second,
		Limiter:                     limiter,
		LimiterTracker:              tracker,
		Supervise:                   func(string, func(context.Context)) {},
	})
	if err != nil {
		t.Fatalf("NewV1HandlerWithOptions: %v", err)
	}
	t.Cleanup(func() { _ = shutdown(context.Background()) })

	// Simulate an engine/worker bucket failure recorded through the shared tracker.
	tracker.RecordError("tool.slack.default", "org-1", errors.New("connection refused"))
	t.Cleanup(func() { tracker.RecordRecovery("tool.slack.default", "org-1") })

	readHealth := func() struct {
		OK          bool                   `json:"ok"`
		RateLimiter ratelimit.PublicHealth `json:"rateLimiter"`
	} {
		t.Helper()
		rec := httptest.NewRecorder()
		handler.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/health", nil))
		if rec.Code != http.StatusOK {
			t.Fatalf("GET /health status = %d, want 200", rec.Code)
		}
		var body struct {
			OK          bool                   `json:"ok"`
			RateLimiter ratelimit.PublicHealth `json:"rateLimiter"`
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
			t.Fatalf("decode /health: %v", err)
		}
		return body
	}

	degraded := readHealth()
	if !degraded.OK {
		t.Fatalf("expected /health ok=true during fail-open degradation")
	}
	if degraded.RateLimiter.Healthy {
		t.Fatalf("expected /health rateLimiter.healthy=false when shared worker bucket degrades")
	}
	if len(degraded.RateLimiter.DegradedBuckets) != 1 || degraded.RateLimiter.DegradedBuckets[0].Bucket != "tool" {
		t.Fatalf("unexpected public degraded buckets: %+v", degraded.RateLimiter.DegradedBuckets)
	}

	tracker.RecordRecovery("tool.slack.default", "org-1")
	recovered := readHealth()
	if !recovered.RateLimiter.Healthy || len(recovered.RateLimiter.DegradedBuckets) != 0 {
		t.Fatalf("expected /health rateLimiter to recover, got %+v", recovered.RateLimiter)
	}
}
