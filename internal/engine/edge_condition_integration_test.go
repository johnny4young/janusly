//go:build integration

package engine

import (
	"context"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/grammar"
)

func runDispatcherUntilNodeStatus(t *testing.T, eng *Engine, pool *pgxpool.Pool, runID, nodeID, want string) {
	t.Helper()
	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	workerCtx, stop := context.WithCancel(context.Background())
	defer stop()
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 4, 50*time.Millisecond, dispatcher.Execute, quietLogger())
	}()
	deadline := time.Now().Add(20 * time.Second)
	for {
		var status string
		_ = pool.QueryRow(context.Background(), "select status from run_nodes where run_id=$1 and node_id=$2", runID, nodeID).Scan(&status)
		if status == want {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("node %s stuck at %q, want %s", nodeID, status, want)
		}
		time.Sleep(25 * time.Millisecond)
	}
	stop()
	<-done
}

func TestEdgeConditionNestedOrGroupReachesApproval(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	doc := `{"nodes":[
		{"id":"start","type":"noop","config":{}},
		{"id":"approve","type":"approval","config":{"message":"Review high-risk transfer"}},
		{"id":"write","type":"noop","config":{}}
	],"edges":[
		{"from":"start","to":"approve","condition":"context.input.amount > 1000 && (context.input.risk == \"high\" || context.input.country startsWith \"V\")"},
		{"from":"approve","to":"write"}
	]}`
	runID, err := eng.StartRun(ctx, StartInput{
		OrgID:    org,
		Workflow: mustParse(t, doc),
		Input:    map[string]any{"amount": 2500, "risk": "low", "country": "VE"},
	})
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	runDispatcherUntilNodeStatus(t, eng, pool, runID, "approve", "waiting")

	if got := nodeStatus(t, ctx, pool, runID, "approve"); got != "waiting" {
		t.Fatalf("approve status = %q, want waiting", got)
	}
	if got := nodeStatus(t, ctx, pool, runID, "write"); got != "pending" {
		t.Fatalf("write status = %q, want pending", got)
	}
}

func TestEdgeConditionSyntaxErrorFailsRunClosed(t *testing.T) {
	t.Run("upstream commits once and approval is never skipped", func(t *testing.T) {
		t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
		ctx, pool, eng, org := newHarness(t)
		var hits atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			hits.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"ok":true}`))
		}))
		defer srv.Close()

		doc := `{"nodes":[
			{"id":"upstream","type":"http","config":{"url":"` + srv.URL + `","method":"POST","body":{"action":"charge"}}},
			{"id":"approve","type":"approval","config":{"message":"Needs sign-off"}},
			{"id":"after","type":"noop","config":{}}
		],"edges":[
			{"from":"upstream","to":"approve","condition":"context.input.risk == \"high\" or context.input.country startsWith \"V\""},
			{"from":"approve","to":"after"}
		]}`
		runID, err := eng.StartRun(ctx, StartInput{
			OrgID:    org,
			Workflow: mustParse(t, doc),
			Input:    map[string]any{"risk": "low", "country": "VE"},
		})
		if err != nil {
			t.Fatalf("start: %v", err)
		}
		runDispatcherToTerminal(t, eng, pool, runID, "failed")

		if got := hits.Load(); got != 1 {
			t.Fatalf("upstream executed %d times, want 1", got)
		}
		if got := nodeStatus(t, ctx, pool, runID, "upstream"); got != "succeeded" {
			t.Fatalf("upstream status = %q, want succeeded", got)
		}
		if got := nodeStatus(t, ctx, pool, runID, "approve"); got != "pending" {
			t.Fatalf("approve status = %q, want pending (must not be skipped)", got)
		}
		if got := nodeStatus(t, ctx, pool, runID, "after"); got != "pending" {
			t.Fatalf("after status = %q, want pending", got)
		}
	})

	t.Run("multiple incoming edges fail closed regardless of order", func(t *testing.T) {
		orders := []struct {
			name  string
			edges string
		}{
			{
				name: "invalid_then_true",
				edges: `{"from":"a","to":"approve","condition":"context.input.risk == \"high\" or context.input.country startsWith \"V\""},` +
					`{"from":"b","to":"approve","condition":"true"}`,
			},
			{
				name: "true_then_invalid",
				edges: `{"from":"b","to":"approve","condition":"true"},` +
					`{"from":"a","to":"approve","condition":"context.input.risk == \"high\" or context.input.country startsWith \"V\""}`,
			},
		}
		for _, tc := range orders {
			t.Run(tc.name, func(t *testing.T) {
				ctx, pool, eng, org := newHarness(t)
				doc := `{"nodes":[
					{"id":"a","type":"noop","config":{}},
					{"id":"b","type":"noop","config":{}},
					{"id":"approve","type":"approval","config":{"message":"Check"}}
				],"edges":[` + tc.edges + `]}`
				runID, err := eng.StartRun(ctx, StartInput{
					OrgID:    org,
					Workflow: mustParse(t, doc),
					Input:    map[string]any{"risk": "low", "country": "VE"},
				})
				if err != nil {
					t.Fatalf("start: %v", err)
				}
				runDispatcherToTerminal(t, eng, pool, runID, "failed")
				if got := nodeStatus(t, ctx, pool, runID, "approve"); got != "pending" {
					t.Fatalf("approve status = %q, want pending", got)
				}
			})
		}
	})

	t.Run("outgoing edge from approval fails run closed on resume", func(t *testing.T) {
		ctx, pool, eng, org := newHarness(t)
		doc := `{"nodes":[
			{"id":"approve","type":"approval","config":{"message":"Gate"}},
			{"id":"write","type":"noop","config":{}}
		],"edges":[
			{"from":"approve","to":"write","condition":"context.input.a == 1 and context.input.b == 2"}
		]}`
		runID, err := eng.StartRun(ctx, StartInput{
			OrgID:    org,
			Workflow: mustParse(t, doc),
			Input:    map[string]any{"a": 1, "b": 2},
		})
		if err != nil {
			t.Fatalf("start: %v", err)
		}
		runDispatcherUntilNodeStatus(t, eng, pool, runID, "approve", "waiting")
		if err := eng.ResumeRun(ctx, runID, "approve"); err != nil {
			t.Fatalf("resume approval: %v", err)
		}
		var runStatus string
		if err := pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, runID).Scan(&runStatus); err != nil {
			t.Fatalf("read run status: %v", err)
		}
		if runStatus != "failed" {
			t.Fatalf("run status = %q, want failed", runStatus)
		}
		if got := nodeStatus(t, ctx, pool, runID, "approve"); got != "succeeded" {
			t.Fatalf("approve status = %q, want succeeded", got)
		}
		if got := nodeStatus(t, ctx, pool, runID, "write"); got != "pending" {
			t.Fatalf("write status = %q, want pending", got)
		}
	})
}
