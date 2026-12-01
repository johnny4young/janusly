//go:build integration

package sessiondraft

import (
	"context"
	"os"
	"sync"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/agentsession"
	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/store"
)

func TestSaveDraftConcurrentCallsProduceSingleDraft(t *testing.T) {
	url := os.Getenv("JANUSLY_DATABASE_URL")
	if url == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	ctx := context.Background()
	pool, err := pgxpool.New(ctx, url)
	if err != nil {
		t.Fatalf("connect: %v", err)
	}
	t.Cleanup(pool.Close)

	org := "org-draft-race-" + uuid.NewString()
	user := "user-" + uuid.NewString()
	clientID := "ac-" + uuid.NewString()
	now := time.Now().UTC()

	q := store.New(pool)
	if _, err := pool.Exec(ctx, `INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, 'admin')`,
		uuid.NewString(), org, user); err != nil {
		t.Fatalf("seed member: %v", err)
	}
	_, digest, last4, err := agentclient.NewToken()
	if err != nil {
		t.Fatalf("new token: %v", err)
	}
	if _, err := q.CreateAgentClient(ctx, store.CreateAgentClientParams{
		ID: clientID, OrgID: org, Name: "race-client", Capabilities: []string{"report"},
		ScopeWorkflowIds: []string{}, ScopeTags: []string{},
		TokenDigest: digest, TokenLast4: last4, RateLimitPerMinute: 60,
		CreatedBy: user, TokenIssuedAt: now, ExpiresAt: now.Add(24 * time.Hour),
		GateTools: []string{},
	}); err != nil {
		t.Fatalf("seed client: %v", err)
	}
	principal := &agentclient.Principal{ClientID: clientID, OrgID: org, CreatedBy: user}
	extSession := "ext-" + uuid.NewString()
	ev := hookwire.Event{
		SpecVersion: "1.0", ID: hookwire.EventID(extSession, "PostToolUse", "tu-1", "a1", "", ""),
		Source: hookwire.Source(hookwire.RuntimeClaudeCode), Type: hookwire.TypeToolCompleted,
		Time: now, DataContentType: "application/json",
		Data: hookwire.Data{
			SessionID: extSession, AgentID: "a1", ToolUseID: "tu-1",
			Tool: "mcp__github__create_issue", ToolKind: hookwire.ToolMCP, MCPServer: "github", Status: "ok",
		},
	}
	ingested, err := agentsession.Ingest(ctx, pool, principal, ev, now, uuid.NewString)
	if err != nil {
		t.Fatalf("ingest: %v", err)
	}

	const workers = 6
	results := make([]SavedDraft, workers)
	errs := make([]error, workers)
	start := make(chan struct{})
	var wg sync.WaitGroup
	for i := range workers {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			<-start
			results[idx], errs[idx] = SaveDraft(ctx, pool, SaveInput{
				OrgID: org, SessionID: ingested.SessionID, CreatedBy: user, NewID: uuid.NewString,
			})
		}(i)
	}
	close(start)
	wg.Wait()

	var draftID, workflowID string
	for i := range workers {
		if errs[i] != nil {
			t.Fatalf("worker %d failed: %v", i, errs[i])
		}
		if i == 0 {
			draftID, workflowID = results[i].Draft.ID, results[i].Draft.WorkflowID
		} else if results[i].Draft.ID != draftID || results[i].Draft.WorkflowID != workflowID {
			t.Fatalf("concurrent SaveDraft created duplicate draft: got (%s,%s) want (%s,%s)",
				results[i].Draft.ID, results[i].Draft.WorkflowID, draftID, workflowID)
		}
	}
	var count int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM workflow_drafts WHERE org_id = $1 AND created_by = $2 AND origin->>'sessionId' = $3`,
		org, user, ingested.SessionID).Scan(&count); err != nil {
		t.Fatalf("count: %v", err)
	}
	if count != 1 {
		t.Fatalf("expected exactly 1 draft row, got %d", count)
	}
}
