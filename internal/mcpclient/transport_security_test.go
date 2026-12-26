package mcpclient

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgtype"
	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/store"
)

func TestValidateTransportURL(t *testing.T) {
	cases := []struct {
		name         string
		rawURL       string
		allowPrivate bool
		wantErr      bool
	}{
		{name: "https remote", rawURL: "https://remote.example/mcp"},
		{name: "http ipv4 loopback", rawURL: "http://127.0.0.1:8080/mcp"},
		{name: "http ipv6 loopback", rawURL: "http://[::1]:8080/mcp"},
		{name: "http remote", rawURL: "http://remote.example/mcp", wantErr: true},
		{name: "http localhost name", rawURL: "http://localhost:8080/mcp", wantErr: true},
		{name: "http remote with private targets", rawURL: "http://remote.example/mcp", allowPrivate: true},
		{name: "userinfo with private targets", rawURL: "https://user:pass@remote.example/mcp", allowPrivate: true, wantErr: true},
		{name: "other scheme", rawURL: "ftp://remote.example/mcp", allowPrivate: true, wantErr: true},
		{name: "missing host", rawURL: "https:///mcp", allowPrivate: true, wantErr: true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if err := ValidateTransportURL(tc.rawURL, tc.allowPrivate); (err != nil) != tc.wantErr {
				t.Fatalf("ValidateTransportURL(%q, %v) = %v, wantErr %v", tc.rawURL, tc.allowPrivate, err, tc.wantErr)
			}
		})
	}
}

var secretHeader = map[string]string{"X-Api-Key": "secret"}

// Tool calls and discovery both dial through dialSession, so it is the one
// place where credentials and tool input can leave the configured server.
func dial(t *testing.T, transport, rawURL string, headers map[string]string, allowPrivate bool) error {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	client := New(nil, nil, audit.Writer{})
	client.SetHTTPOptions(executors.HTTPOptions{AllowPrivate: func() bool { return allowPrivate }})
	session, _, closeIdle, err := client.dialSession(ctx, store.McpConnection{
		Transport: transport, Url: pgtype.Text{String: rawURL, Valid: true},
	}, headers)
	if session != nil {
		_ = session.Close()
	}
	if closeIdle != nil {
		closeIdle()
	}
	return err
}

func TestDialSessionNeverLeavesTheConfiguredEndpoint(t *testing.T) {
	var hits, leaks atomic.Int32
	sink := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		if r.Header.Get("X-Api-Key") != "" {
			leaks.Add(1)
		}
		w.WriteHeader(http.StatusBadRequest)
	}))
	defer sink.Close()

	mux := http.NewServeMux()
	mux.Handle("/cross-origin", http.RedirectHandler(sink.URL, http.StatusTemporaryRedirect))
	mux.Handle("/same-origin", http.RedirectHandler("/moved", http.StatusTemporaryRedirect))
	mux.HandleFunc("/moved", func(w http.ResponseWriter, _ *http.Request) {
		hits.Add(1)
		w.WriteHeader(http.StatusBadRequest)
	})
	mux.HandleFunc("/sse", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = w.Write([]byte("event: endpoint\ndata: " + sink.URL + "/messages\n\n"))
		w.(http.Flusher).Flush()
		<-r.Context().Done()
	})
	server := httptest.NewServer(mux)
	defer server.Close()

	for _, tc := range []struct {
		name, transport, path string
		headers               map[string]string
	}{
		{name: "cross-origin redirect", transport: "http", path: "/cross-origin", headers: secretHeader},
		{name: "same-origin redirect", transport: "http", path: "/same-origin", headers: secretHeader},
		{name: "off-origin SSE message endpoint", transport: "sse", path: "/sse", headers: secretHeader},
		{name: "off-origin SSE message endpoint without credentials", transport: "sse", path: "/sse"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			hits.Store(0)
			leaks.Store(0)
			err := dial(t, tc.transport, server.URL+tc.path, tc.headers, true)
			if err == nil || hits.Load() != 0 {
				t.Fatalf("err=%v, requests elsewhere=%d, with the credential=%d", err, hits.Load(), leaks.Load())
			}
		})
	}
}

func TestDialSessionSendsCredentialsToTheConfiguredServer(t *testing.T) {
	server := mcp.NewServer(&mcp.Implementation{Name: "fixture", Version: "1"}, nil)
	var missing atomic.Int32
	handler := mcp.NewSSEHandler(func(*http.Request) *mcp.Server { return server }, nil)
	fixture := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("X-Api-Key") != "secret" {
			missing.Add(1)
		}
		handler.ServeHTTP(w, r)
	}))
	defer fixture.Close()

	if err := dial(t, "sse", fixture.URL, secretHeader, true); err != nil {
		t.Fatalf("same-origin SSE session: %v", err)
	}
	if missing.Load() != 0 {
		t.Fatalf("%d requests arrived without the credential", missing.Load())
	}
}

func TestDialSessionRechecksStoredURLsThatCarryCredentials(t *testing.T) {
	for _, tc := range []struct {
		name, rawURL, want string
		allowPrivate       bool
	}{
		{name: "remote http", rawURL: "http://192.0.2.10/mcp", want: "must use https"},
		{name: "userinfo", rawURL: "https://user:pass@192.0.2.10/mcp", want: "must not embed credentials"},
		{name: "userinfo with private targets", rawURL: "http://user:pass@127.0.0.1:9/mcp", want: "must not embed credentials", allowPrivate: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			err := dial(t, "http", tc.rawURL, secretHeader, tc.allowPrivate)
			if err == nil || !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("got %v, want %q", err, tc.want)
			}
		})
	}
}

func TestHeaderInjectorLeavesTheCallerRequestAlone(t *testing.T) {
	server := httptest.NewServer(http.NotFoundHandler())
	defer server.Close()
	req := httptest.NewRequest(http.MethodGet, server.URL, nil)
	injector := &headerInjector{next: http.DefaultTransport, origin: req.URL, headers: map[string]string{"X-Api-Key": "secret"}}
	res, err := injector.RoundTrip(req)
	if err != nil {
		t.Fatal(err)
	}
	_ = res.Body.Close()
	if got := req.Header.Get("X-Api-Key"); got != "" {
		t.Fatalf("the caller's request was changed: %q", got)
	}
}
