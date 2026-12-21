package mcpserver

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	sdkauth "github.com/modelcontextprotocol/go-sdk/auth"
	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/johnny4young/janusly/internal/agentclient"
)

func TestTokenInQueryFindsTokensOutsideNamedParameters(t *testing.T) {
	for query, want := range map[string]bool{
		"access_token=x":           true,
		"jly_agent_abc":            true,
		"h=Bearer%20jly_agent_abc": true,
		"a=1;b=jly_agent_abc":      true,
		"x=jly%5Fagent%5Fabc":      true,
		"cursor=abc&limit=10":      false,
	} {
		_, found := tokenInQuery(httptest.NewRequest("POST", "/mcp?"+query, nil))
		if found != want {
			t.Errorf("%q: found %v, want %v", query, found, want)
		}
	}
}

func TestForwardedPlainHTTPChecksEveryHop(t *testing.T) {
	for values, want := range map[string]bool{
		"https":       false,
		"http":        true,
		"HTTP":        true,
		"https, http": true,
		"https,https": false,
	} {
		r := httptest.NewRequest("POST", "/mcp", nil)
		r.Header.Set("X-Forwarded-Proto", values)
		if got := forwardedPlainHTTP(r); got != want {
			t.Errorf("%q: got %v, want %v", values, got, want)
		}
	}
	r := httptest.NewRequest("POST", "/mcp", nil)
	r.Header.Add("X-Forwarded-Proto", "https")
	r.Header.Add("X-Forwarded-Proto", "http")
	if !forwardedPlainHTTP(r) {
		t.Error("a second header carrying http was ignored")
	}
}

func TestRemoteMCPRefusesSubscriptionStreams(t *testing.T) {
	principal := &agentclient.Principal{ClientID: "c", OrgID: "o", Tools: map[string]bool{}}
	server := httptest.NewServer(newStreamableHandler(Deps{Transport: "http",
		ResolveActor: func(context.Context, mcp.Request) (*agentclient.Principal, error) { return principal, nil },
	}, nil))
	t.Cleanup(server.Close)
	body := `{"jsonrpc":"2.0","id":1,"method":"subscriptions/listen","params":{"_meta":{` +
		`"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},` +
		`"io.modelcontextprotocol/clientInfo":{"name":"x","version":"1"}},"notifications":{"toolsListChanged":true}}}`
	ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
	defer cancel()
	req, _ := http.NewRequestWithContext(ctx, http.MethodPost, server.URL, strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	req.Header.Set("Mcp-Protocol-Version", "2026-07-28")
	req.Header.Set("Mcp-Method", "subscriptions/listen")
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = res.Body.Close() }()
	reply, err := io.ReadAll(res.Body)
	if err != nil || !strings.Contains(string(reply), "-32601") {
		t.Fatalf("listen stream was served: %q %v", reply, err)
	}
}

func TestChallengePreservesInvalidTokenFromSDK(t *testing.T) {
	metaURL := "https://janusly.example.com/.well-known/oauth-protected-resource/mcp"
	verify := func(context.Context, string, *http.Request) (*sdkauth.TokenInfo, error) {
		return &sdkauth.TokenInfo{UserID: "agent:expired", Expiration: time.Now().Add(-time.Minute)}, nil
	}
	handler := challenge(metaURL, sdkauth.RequireBearerToken(verify, nil)(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusOK)
	})))

	req := httptest.NewRequest(http.MethodPost, "/mcp", nil)
	req.Header.Set("Authorization", "Bearer expired-token")
	rec := httptest.NewRecorder()
	handler.ServeHTTP(rec, req)

	if rec.Code != http.StatusUnauthorized {
		t.Fatalf("status = %d, want 401", rec.Code)
	}
	got := rec.Header().Values("WWW-Authenticate")
	want := `Bearer realm="janusly", resource_metadata="` + metaURL + `", error="invalid_token"`
	if len(got) != 1 || got[0] != want {
		t.Fatalf("WWW-Authenticate = %q, want [%q]", got, want)
	}
}

func TestChallengeDoesNotRelabelOtherErrors(t *testing.T) {
	metaURL := "https://janusly.example.com/.well-known/oauth-protected-resource/mcp"
	handler := challenge(metaURL, http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("WWW-Authenticate", `Bearer error="insufficient_scope"`)
		http.Error(w, "scope", http.StatusUnauthorized)
	}))

	rec := httptest.NewRecorder()
	handler.ServeHTTP(rec, httptest.NewRequest(http.MethodPost, "/mcp", nil))

	if rec.Code != http.StatusUnauthorized {
		t.Fatalf("status = %d, want 401", rec.Code)
	}
	got := rec.Header().Values("WWW-Authenticate")
	want := `Bearer realm="janusly", resource_metadata="` + metaURL + `"`
	if len(got) != 1 || got[0] != want {
		t.Fatalf("WWW-Authenticate = %q, want [%q]", got, want)
	}
}

func TestNewHTTPHandlerMissingBearerChallenge(t *testing.T) {
	metaURL := "https://janusly.example.com/.well-known/oauth-protected-resource/mcp"
	handler := NewHTTPHandler(Deps{}, HTTPOptions{ResourceMetadataURL: metaURL})

	req := httptest.NewRequest(http.MethodPost, "/mcp", nil)
	req.Host = "127.0.0.1"
	rec := httptest.NewRecorder()
	handler.ServeHTTP(rec, req)

	if rec.Code != http.StatusUnauthorized {
		t.Fatalf("status = %d, want 401", rec.Code)
	}
	got := rec.Header().Values("WWW-Authenticate")
	want := `Bearer realm="janusly", resource_metadata="` + metaURL + `"`
	if len(got) != 1 || got[0] != want {
		t.Fatalf("WWW-Authenticate = %q, want [%q]", got, want)
	}
}

func TestAgentAuthBearerChallenge(t *testing.T) {
	handler := AgentAuth(Deps{}, func(w http.ResponseWriter, _ *http.Request, _ *agentclient.Principal) {
		w.WriteHeader(http.StatusOK)
	})

	cases := []struct {
		name string
		auth string
		want string
	}{
		{name: "missing", auth: "", want: `Bearer realm="janusly"`},
		{name: "malformed", auth: "Bearer not-a-valid-token", want: `Bearer realm="janusly", error="invalid_token"`},
	}
	for _, tc := range cases {
		req := httptest.NewRequest(http.MethodPost, "/agent-sessions/events", nil)
		if tc.auth != "" {
			req.Header.Set("Authorization", tc.auth)
		}
		rec := httptest.NewRecorder()
		handler.ServeHTTP(rec, req)
		if rec.Code != http.StatusUnauthorized {
			t.Fatalf("%s: status = %d, want 401", tc.name, rec.Code)
		}
		got := rec.Header().Values("WWW-Authenticate")
		if len(got) != 1 || got[0] != tc.want {
			t.Fatalf("%s: WWW-Authenticate = %q, want [%q]", tc.name, got, tc.want)
		}
	}
}
