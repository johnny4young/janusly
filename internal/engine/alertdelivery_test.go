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
	if 5*alertDeliveryTimeout >= time.Minute {
		t.Fatalf("five channels at %s outlast the shortest cooldown", alertDeliveryTimeout)
	}
	resolver, timeout := net.DefaultResolver, alertDeliveryTimeout
	t.Cleanup(func() { net.DefaultResolver, alertDeliveryTimeout = resolver, timeout })
	// Shorter than any resolver's own limit, so only our timeout can end it.
	alertDeliveryTimeout = 500 * time.Millisecond
	// Go's resolver keeps a channel from its first use for the whole process, so
	// that use must happen outside the synctest bubble.
	done, cancel := context.WithCancel(t.Context())
	cancel()
	_, _ = (&net.Resolver{PreferGo: true}).LookupHost(done, "hooks.example.com")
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
		if elapsed := time.Since(start); elapsed != alertDeliveryTimeout {
			t.Fatalf("the lookup ended after %s, want %s", elapsed, alertDeliveryTimeout)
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

func TestUnusableAlertURLIsNotUnreachable(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	for _, url := range []string{
		"http://user:pw@127.0.0.1:1/a", "http://127.0.0.1:1/a#x", "http://", "http://127.0.0.1:1/a ",
		"http://:1/a", "http://127.0.0.1:0/a", "http://127.0.0.1:99999/a", "http://{{secrets.host}}/a",
	} {
		err := alertHTTPDeliver(t.Context(), url, map[string]any{})
		if err == nil || err.Error() != "delivery_failed" {
			t.Errorf("%q never works, so its key must hold, got %v", url, err)
		}
	}
}
