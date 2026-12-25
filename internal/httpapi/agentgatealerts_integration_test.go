//go:build integration

package httpapi

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"
	"time"

	"github.com/google/uuid"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/httpapi/agentsessions"
	"github.com/johnny4young/janusly/internal/mcpserver"
	"github.com/johnny4young/janusly/internal/store"
)

// A slow alert channel holds neither the agent's answer nor its next poll,
// and the delivery outlives the client's connection but not Shutdown.
func TestGateAlertIsDeliveredAfterTheAgentHasItsAnswer(t *testing.T) {
	if os.Getenv("JANUSLY_DATABASE_URL") == "" {
		t.Skip("JANUSLY_DATABASE_URL not set; run through `make test`")
	}
	const channelDelay = 2500 * time.Millisecond
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	pool := testPool(t)
	org := "gate-alert-" + uuid.NewString()[:8]
	seedMemberRow(t, pool, org, "gate-creator", "gate-creator@example.test", "editor")
	hook := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		time.Sleep(channelDelay)
		w.WriteHeader(http.StatusOK)
	}))
	defer hook.Close()
	if _, err := pool.Exec(t.Context(), `INSERT INTO alert_policies (id, org_id, name, trigger, parameters, channels, cooldown_seconds, created_by)
		VALUES ($1, $2, 'gates', 'agent_gate.opened', '{}', jsonb_build_array(jsonb_build_object('type', 'webhook', 'params', jsonb_build_object('url', $3::text))), 60, 'gate-creator')`,
		uuid.NewString(), org, hook.URL); err != nil {
		t.Fatal(err)
	}
	q := store.New(pool)
	held, err := agentclient.CreatorPermissions(t.Context(), q, org, "gate-creator")
	if err != nil {
		t.Fatal(err)
	}
	issued, err := agentclient.Issue(t.Context(), q, uuid.NewString(), time.Now(), agentclient.IssueInput{
		OrgID: org, CreatedBy: "gate-creator", Name: "gated", Capabilities: []string{"report"}, GateTools: []string{"Bash"},
	}, held)
	if err != nil {
		t.Fatal(err)
	}

	eng := engine.New(pool)
	auditWriter := audit.NewWriter(grammar.Persister{})
	hookAuth := mcpserver.Deps{Audit: auditWriter, Pool: pool, Transport: "hooks"}
	deps := agentsessions.IngestDeps{Pool: pool, NewID: uuid.NewString, DispatchAlert: eng.DispatchAlert}
	options := defaultV1ServerOptionsForTest()
	options.Logger, options.Audit = quietTestLogger(), auditWriter
	options.AgentHookHandler = mcpserver.GuardAgentHTTP(mcpserver.AgentAuth(hookAuth, agentsessions.Ingest(deps)), mcpserver.HTTPOptions{})
	options.AgentGateOpenHandler = mcpserver.GuardAgentHTTP(mcpserver.AgentAuth(hookAuth, agentsessions.OpenGate(deps)), mcpserver.HTTPOptions{})
	options.AgentGatePollHandler = mcpserver.GuardAgentHTTP(mcpserver.AgentAuth(hookAuth, agentsessions.PollGate(deps)), mcpserver.HTTPOptions{})
	handler, shutdownHub, err := NewV1HandlerWithOptions(eng, pool, options)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = shutdownHub(context.Background()) })
	server := httptest.NewServer(handler)
	t.Cleanup(server.Close)

	transport := &http.Transport{}
	client := &http.Client{Transport: transport}
	send := func(method, path string, body []byte) (map[string]any, time.Duration) {
		t.Helper()
		signed := body
		if method == http.MethodGet {
			signed = []byte(path)
		}
		req, _ := http.NewRequestWithContext(t.Context(), method, server.URL+path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Authorization", "Bearer "+issued.Token)
		req.Header.Set(hookwire.SignatureHeader, hookwire.Sign(hookwire.SigningKeyFromToken(issued.Token), time.Now().Unix(), signed))
		started := time.Now()
		res, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = res.Body.Close() }()
		raw, _ := io.ReadAll(res.Body)
		out := map[string]any{}
		if err := json.Unmarshal(raw, &out); err != nil || res.StatusCode >= 300 {
			t.Fatalf("%s %s: %d %s", method, path, res.StatusCode, raw)
		}
		return out, time.Since(started)
	}
	session := "gate-" + uuid.NewString()
	event, _ := json.Marshal(map[string]any{
		"specversion": "1.0", "id": hookwire.EventID(session, hookwire.TypeToolRequested), "source": hookwire.Source(hookwire.RuntimeClaudeCode),
		"type": hookwire.TypeToolRequested, "time": time.Now().UTC().Format(time.RFC3339Nano),
		"data": map[string]any{"sessionId": session, "toolUseId": "t1", "tool": "Bash", "toolKind": "builtin"},
	})
	send(http.MethodPost, hookwire.Path, event)

	opening, _ := json.Marshal(map[string]any{"sessionId": session, "toolUseId": "t1", "tool": "Bash"})
	opened, took := send(http.MethodPost, hookwire.GatesPath, opening)
	delivering := time.Now()
	if opened["decision"] != "pending" || took > time.Second {
		t.Fatalf("open answered %v after %s", opened, took)
	}
	gateID, _ := opened["gateId"].(string)
	if polled, took := send(http.MethodGet, hookwire.GatesPath+"/"+gateID+"/decision", nil); polled["decision"] != "pending" || took > time.Second {
		t.Fatalf("poll answered %v after %s", polled, took)
	}
	transport.CloseIdleConnections()
	if err := server.Config.Shutdown(t.Context()); err != nil {
		t.Fatal(err)
	}
	if waited := time.Since(delivering); waited < channelDelay-500*time.Millisecond {
		t.Fatalf("shutdown returned after %s, before the delivery", waited)
	}
	var outcome string
	if err := pool.QueryRow(t.Context(), `SELECT outcome FROM alert_dispatches WHERE org_id = $1`, org).Scan(&outcome); err != nil || outcome != "delivered" {
		t.Fatalf("dispatch after the client left: %q %v", outcome, err)
	}
}
