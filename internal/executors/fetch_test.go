package executors

import (
	"context"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
)

func TestFetchHTTPTargetCanRefuseCredentialBearingRedirects(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	var received atomic.Int32
	receiver := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		received.Add(1)
		w.WriteHeader(http.StatusOK)
	}))
	t.Cleanup(receiver.Close)
	redirector := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, receiver.URL, http.StatusTemporaryRedirect)
	}))
	t.Cleanup(redirector.Close)

	result, err := FetchHTTPTarget(t.Context(), redirector.URL, FetchOptions{
		Method: http.MethodPost, Body: []byte("client_secret=must-not-move"),
		DisableRedirects: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if result.StatusCode != http.StatusTemporaryRedirect || result.Ok || received.Load() != 0 {
		t.Fatalf("redirect result=%+v receiverCalls=%d", result, received.Load())
	}
}

func TestFetchHTTPTargetDiscardBodyAllowsLarge200Response(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	big := strings.Repeat("a", 300*1024)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(big))
	}))
	t.Cleanup(srv.Close)

	if _, err := FetchHTTPTarget(t.Context(), srv.URL, FetchOptions{
		Method: http.MethodGet, MaxResponseBytes: 256 * 1024,
	}); err == nil {
		t.Fatalf("expected byte-cap failure without DiscardBody")
	}

	res, err := FetchHTTPTarget(t.Context(), srv.URL, FetchOptions{
		Method: http.MethodGet, MaxResponseBytes: 256 * 1024, DiscardBody: true,
	})
	if err != nil {
		t.Fatalf("DiscardBody probe failed: %v", err)
	}
	if res.StatusCode != http.StatusOK || !res.Ok || res.Body != "" {
		t.Fatalf("unexpected DiscardBody result: %+v", res)
	}
}

func TestHTTPTargetBlockedClassification(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "false")
	ctx := t.Context()

	// SSRF / URL-policy rejections must classify as ErrTargetBlocked.
	for _, rawURL := range []string{
		"",
		"file:///etc/passwd",
		"http://127.0.0.1:8080/health",
		"http://localhost/health",
	} {
		_, err := FetchHTTPTarget(ctx, rawURL, FetchOptions{Method: http.MethodGet, DiscardBody: true})
		if err == nil || !IsTargetBlocked(err) {
			t.Fatalf("url=%q: expected IsTargetBlocked=true, got err=%v", rawURL, err)
		}
	}

	// Redirect to a private host must classify as ErrTargetBlocked even through client.Do.
	exec := &httpExecutor{opts: normalizeHTTPOptions(HTTPOptions{
		AllowPrivate: func() bool { return false },
		Resolve: func(_ context.Context, host string) ([]net.IP, error) {
			if host == "public.example.test" {
				return []net.IP{net.ParseIP("93.184.216.34")}, nil
			}
			return nil, errors.New("dns lookup failed")
		},
	})}
	pins := &pinnedDialer{byHost: map[string][]net.IP{}}
	policy := exec.redirectPolicy(pins, 3, false)
	firstReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, "https://public.example.test/start", nil)
	hopReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, "http://127.0.0.1/secret", nil)
	if err := policy(hopReq, []*http.Request{firstReq}); !IsTargetBlocked(err) {
		t.Fatalf("redirect to loopback must classify as ErrTargetBlocked, got %v", err)
	}

	// DNS lookup failures (ENOTFOUND / empty results) are transport errors, NOT ErrTargetBlocked.
	if _, err := exec.validate(ctx, "https://missing.example.test/health", pins); err == nil || IsTargetBlocked(err) {
		t.Fatalf("DNS failure must NOT classify as ErrTargetBlocked, got %v", err)
	}
	emptyExec := &httpExecutor{opts: normalizeHTTPOptions(HTTPOptions{
		AllowPrivate: func() bool { return false },
		Resolve:      func(_ context.Context, _ string) ([]net.IP, error) { return nil, nil },
	})}
	if _, err := emptyExec.validate(ctx, "https://empty-dns.example.test/health", pins); err == nil || IsTargetBlocked(err) {
		t.Fatalf("empty DNS result must NOT classify as ErrTargetBlocked, got %v", err)
	}
}
