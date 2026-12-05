//go:build integration

package engine

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"sync"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/domain"
)

// A reject that loses the race to an approve must not cancel the run.
func TestCancelWaitingApprovalNeverOverturnsAnApprove(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, `{"nodes":[
		{"id":"first","type":"approval","config":{}},
		{"id":"second","type":"approval","config":{}}
	],"edges":[{"from":"first","to":"second"}]}`)})
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	stop := startPool(t, eng)
	defer stop()

	waitForNodeStatus(t, ctx, pool, runID, "first", "waiting", 10*time.Second)
	if err := eng.ResumeRun(ctx, runID, "first"); err != nil {
		t.Fatalf("approve first: %v", err)
	}
	waitForNodeStatus(t, ctx, pool, runID, "second", "waiting", 10*time.Second)
	if err := eng.CancelWaitingApproval(ctx, runID, "first", "rejecter", "late reject"); !errors.Is(err, ErrResumeConflict) {
		t.Fatalf("late reject must conflict, got %v", err)
	}
	var status string
	_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, runID).Scan(&status)
	if status != "running" {
		t.Fatalf("approved run must keep running, got %s", status)
	}
	if err := eng.CancelWaitingApproval(ctx, runID, "second", "rejecter", "reject"); err != nil {
		t.Fatalf("reject of the waiting approval: %v", err)
	}
	waitRunStatus(t, pool, runID, "cancelled", 0)
}

// The tool approval card goes out only after the node is waiting, so a
// decision made from the card can requeue it.
func TestToolApprovalAlertFollowsTheWaitingCheckpoint(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	requireApprovalFor(t, ctx, pool, org, "text.uppercase")

	var mu sync.Mutex
	var statusAtDelivery []string
	var workflowIDs []string
	receiver := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		var body struct {
			Payload struct {
				RunID      string `json:"runId"`
				NodeID     string `json:"nodeId"`
				WorkflowID string `json:"workflowId"`
			} `json:"payload"`
		}
		_ = json.Unmarshal(raw, &body)
		var status string
		_ = pool.QueryRow(r.Context(), `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = $2`,
			body.Payload.RunID, body.Payload.NodeID).Scan(&status)
		mu.Lock()
		statusAtDelivery = append(statusAtDelivery, status)
		workflowIDs = append(workflowIDs, body.Payload.WorkflowID)
		mu.Unlock()
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer receiver.Close()
	channels := fmt.Sprintf(`[{"type":"webhook","params":{"url":%q}}]`, receiver.URL)
	if _, err := pool.Exec(ctx, `INSERT INTO alert_policies
		(id, org_id, name, trigger, parameters, channels, cooldown_seconds, enabled)
		VALUES ($1, $2, 'tool-approval', 'tool_approval.requested', '{}'::jsonb, $3::jsonb, 900, true)`,
		"policy-tool-"+org, org, channels); err != nil {
		t.Fatalf("seed policy: %v", err)
	}

	runToolApprovalWorkers(t, eng)
	runID := startToolApprovalRun(t, ctx, eng, org, "alice",
		[]domain.Node{approvalTool(map[string]any{"value": "hello"})}, nil)
	waitForSQL(t, ctx, pool, "waiting", `SELECT status FROM run_nodes WHERE run_id = $1`, runID)
	for deadline := time.Now().Add(10 * time.Second); ; time.Sleep(25 * time.Millisecond) {
		mu.Lock()
		got := len(statusAtDelivery)
		mu.Unlock()
		if got > 0 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("tool approval alert never delivered")
		}
	}
	mu.Lock()
	defer mu.Unlock()
	if statusAtDelivery[0] != "waiting" || workflowIDs[0] != "wf-tool-approval" {
		t.Fatalf("alert delivered with node status %q and workflowId %q", statusAtDelivery[0], workflowIDs[0])
	}
}
