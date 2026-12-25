package engine

import (
	"context"
	"net"
	"net/http"
	"net/http/httptest"
	"testing"
	"testing/synctest"
	"time"
)

// The DNS lookup runs before the HTTP client and its own timeout.
func TestAlertDeliveryBoundsAHangingDNSLookup(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "false")
	original := net.DefaultResolver
	t.Cleanup(func() { net.DefaultResolver = original })
	synctest.Test(t, func(t *testing.T) {
		net.DefaultResolver = &net.Resolver{PreferGo: true, Dial: func(ctx context.Context, _, _ string) (net.Conn, error) {
			select {
			case <-ctx.Done():
				return nil, ctx.Err()
			case <-time.After(time.Hour):
				return nil, context.DeadlineExceeded
			}
		}}
		start := time.Now()
		err := alertHTTPDeliver(t.Context(), "https://hooks.example.com/alert", map[string]any{})
		if err == nil || err.Error() != "delivery_unreachable" {
			t.Fatalf("a lookup that never answers reaches nobody, got %v", err)
		}
		if elapsed := time.Since(start); 5*elapsed >= time.Minute {
			t.Fatalf("five channels at %s outlast the shortest cooldown", elapsed)
		}
	})
}

func TestAlertRefusedByTheAddressCheckIsNotUnreachable(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "false")
	receiver := httptest.NewServer(http.NotFoundHandler())
	defer receiver.Close()
	err := alertHTTPDeliver(t.Context(), receiver.URL, map[string]any{})
	if err == nil || err.Error() != "delivery_failed" {
		t.Fatalf("a blocked address stays blocked, so its key must hold, got %v", err)
	}
}
