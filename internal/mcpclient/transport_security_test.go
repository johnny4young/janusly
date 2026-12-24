package mcpclient

import (
	"context"
	"io"
	"net/http"
	"net/url"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/executors"
)

type roundTripFunc func(*http.Request) (*http.Response, error)

func (f roundTripFunc) RoundTrip(req *http.Request) (*http.Response, error) { return f(req) }

func TestValidateTransportURL(t *testing.T) {
	cases := []struct {
		name         string
		rawURL       string
		allowPrivate bool
		wantErr      bool
	}{
		{name: "https remote allowed", rawURL: "https://remote.example/mcp", allowPrivate: false, wantErr: false},
		{name: "http ipv4 loopback allowed", rawURL: "http://127.0.0.1:8080/mcp", allowPrivate: false, wantErr: false},
		{name: "http ipv6 loopback allowed", rawURL: "http://[::1]:8080/mcp", allowPrivate: false, wantErr: false},
		{name: "http remote rejected by default", rawURL: "http://remote.example/mcp", allowPrivate: false, wantErr: true},
		{name: "http localhost rejected by default", rawURL: "http://localhost:8080/mcp", allowPrivate: false, wantErr: true},
		{name: "http remote allowed with allowPrivate", rawURL: "http://remote.example/mcp", allowPrivate: true, wantErr: false},
		{name: "embedded userinfo rejected", rawURL: "https://user:pass@remote.example/mcp", allowPrivate: false, wantErr: true},
		{name: "embedded userinfo rejected even with allowPrivate", rawURL: "https://user:pass@remote.example/mcp", allowPrivate: true, wantErr: true},
		{name: "ftp rejected even with allowPrivate", rawURL: "ftp://remote.example/mcp", allowPrivate: true, wantErr: true},
		{name: "empty url rejected", rawURL: "", allowPrivate: true, wantErr: true},
		{name: "missing host rejected", rawURL: "https:///mcp", allowPrivate: true, wantErr: true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			err := ValidateTransportURL(tc.rawURL, tc.allowPrivate)
			if tc.wantErr && err == nil {
				t.Fatalf("ValidateTransportURL(%q, %v) = nil, want error", tc.rawURL, tc.allowPrivate)
			}
			if !tc.wantErr && err != nil {
				t.Fatalf("ValidateTransportURL(%q, %v) = %v, want nil", tc.rawURL, tc.allowPrivate, err)
			}
		})
	}
}

func TestHeaderInjectorStrictOriginAndClone(t *testing.T) {
	origin, err := url.Parse("https://mcp.example:443/sse")
	if err != nil {
		t.Fatal(err)
	}

	t.Run("same origin clones request without mutating caller headers", func(t *testing.T) {
		var seenAuth string
		var seenReq *http.Request
		inj := newHeaderInjector(roundTripFunc(func(req *http.Request) (*http.Response, error) {
			seenAuth = req.Header.Get("Authorization")
			seenReq = req
			return &http.Response{StatusCode: http.StatusOK, Body: io.NopCloser(strings.NewReader(""))}, nil
		}), origin, map[string]string{"Authorization": "Bearer secret"})

		orig, err := http.NewRequestWithContext(context.Background(), http.MethodPost, "https://MCP.EXAMPLE/messages", nil)
		if err != nil {
			t.Fatal(err)
		}
		orig.Header.Set("X-Caller", "keep")
		resp, err := inj.RoundTrip(orig)
		if err != nil {
			t.Fatalf("RoundTrip same-origin: %v", err)
		}
		_ = resp.Body.Close()

		if seenAuth != "Bearer secret" {
			t.Fatalf("downstream Authorization = %q, want Bearer secret", seenAuth)
		}
		if seenReq == orig {
			t.Fatal("RoundTrip must pass a cloned request")
		}
		if orig.Header.Get("Authorization") != "" {
			t.Fatalf("caller request headers were mutated: %+v", orig.Header)
		}
		if seenReq.Header.Get("X-Caller") != "keep" {
			t.Fatal("existing caller headers must be preserved on clone")
		}
	})

	blockedTargets := []struct {
		name   string
		target string
	}{
		{name: "different host", target: "https://evil.example/messages"},
		{name: "different port", target: "https://mcp.example:8443/messages"},
		{name: "trailing dot host", target: "https://mcp.example./messages"},
		{name: "scheme downgrade", target: "http://mcp.example/messages"},
		{name: "scheme downgrade explicit port", target: "http://mcp.example:443/messages"},
	}

	for _, tc := range blockedTargets {
		t.Run("blocks "+tc.name+" even without env refs", func(t *testing.T) {
			called := false
			inj := newHeaderInjector(roundTripFunc(func(req *http.Request) (*http.Response, error) {
				called = true
				return &http.Response{StatusCode: http.StatusOK, Body: io.NopCloser(strings.NewReader(""))}, nil
			}), origin, nil)

			req, err := http.NewRequestWithContext(context.Background(), http.MethodPost, tc.target, nil)
			if err != nil {
				t.Fatal(err)
			}
			resp, err := inj.RoundTrip(req)
			if resp != nil && resp.Body != nil {
				_ = resp.Body.Close()
			}
			if err == nil {
				t.Fatalf("expected error for off-origin target %q", tc.target)
			}
			if called {
				t.Fatalf("downstream transport must not be called for %q", tc.target)
			}
		})
	}
}

func TestNewTransportHTTPClientBlocksPersistedInsecureEnvRefsAndRedirects(t *testing.T) {
	ctx := context.Background()
	c := New(nil, nil, audit.Writer{})
	c.SetHTTPOptions(executors.HTTPOptions{
		AllowPrivate: func() bool { return false },
	})

	// Persisted remote http:// with env_refs must fail closed when AllowPrivate=false.
	if _, err := c.newTransportHTTPClient(ctx, "http://remote.example/mcp", map[string]string{"Authorization": "Bearer s"}, roundTripFunc(func(*http.Request) (*http.Response, error) {
		t.Fatal("transport should not be used")
		return nil, nil
	})); err == nil {
		t.Fatal("expected remote http:// with env_refs to be rejected")
	}

	// Persisted URL with embedded userinfo and env_refs must fail closed.
	if _, err := c.newTransportHTTPClient(ctx, "https://user:pass@remote.example/mcp", map[string]string{"Authorization": "Bearer s"}, roundTripFunc(func(*http.Request) (*http.Response, error) {
		t.Fatal("transport should not be used")
		return nil, nil
	})); err == nil {
		t.Fatal("expected userinfo URL with env_refs to be rejected")
	}

	// Fake RoundTripper with https:// remote (AllowPrivate=false): 307 redirect is never followed.
	calls := 0
	client, err := c.newTransportHTTPClient(ctx, "https://remote.example/mcp", map[string]string{"Authorization": "Bearer s"}, roundTripFunc(func(req *http.Request) (*http.Response, error) {
		calls++
		if req.URL.Path == "/mcp" {
			return &http.Response{
				StatusCode: http.StatusTemporaryRedirect,
				Header:     http.Header{"Location": []string{"http://remote.example/leak"}},
				Body:       io.NopCloser(strings.NewReader("")),
				Request:    req,
			}, nil
		}
		t.Fatalf("unexpected second request to %s", req.URL)
		return nil, nil
	}))
	if err != nil {
		t.Fatalf("newTransportHTTPClient: %v", err)
	}
	req, _ := http.NewRequestWithContext(ctx, http.MethodGet, "https://remote.example/mcp", nil)
	resp, err := client.Do(req)
	if err != nil {
		t.Fatalf("client.Do: %v", err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusTemporaryRedirect || calls != 1 {
		t.Fatalf("expected single 307 response without following redirect; status=%d calls=%d", resp.StatusCode, calls)
	}
}
