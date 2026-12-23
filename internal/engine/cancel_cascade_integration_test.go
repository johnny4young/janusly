//go:build integration

package engine

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgconn"

	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/store"
)

func TestCancelRunCascadesToSubworkflowAndAbortsWrite(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)
	suffix := fmt.Sprint(time.Now().UnixNano())

	inGet := make(chan struct{})
	releaseGet := make(chan struct{})
	var postHits atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/get":
			select {
			case <-inGet:
			default:
				close(inGet)
			}
			select {
			case <-releaseGet:
			case <-r.Context().Done():
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"ok":true}`))
		case "/post":
			postHits.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"written":true}`))
		}
	}))
	defer func() {
		close(releaseGet)
		srv.Close()
	}()

	childID := "wf-cancel-child-" + suffix
	childDoc := `{"id":"` + childID + `","name":"child","dslVersion":"1.0","nodes":[
		{"id":"fetch","type":"http","config":{"url":"` + srv.URL + `/get","method":"GET"}},
		{"id":"write","type":"http","config":{"url":"` + srv.URL + `/post","method":"POST","body":{"n":1}}}
	],"edges":[{"from":"fetch","to":"write"}]}`
	saveWorkflowVersion(t, ctx, q, org, childID, childDoc)

	parentDoc := `{"id":"wf-cancel-parent-` + suffix + `","name":"parent","dslVersion":"1.0","nodes":[
		{"id":"call","type":"subworkflow","config":{"workflowId":"` + childID + `"}},
		{"id":"after","type":"noop","config":{}}
	],"edges":[{"from":"call","to":"after"}]}`

	parentRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, parentDoc)})
	if err != nil {
		t.Fatalf("start parent: %v", err)
	}

	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	workerCtx, stop := context.WithCancel(context.Background())
	defer stop()
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 4, 25*time.Millisecond, dispatcher.Execute, quietLogger())
	}()

	select {
	case <-inGet:
	case <-time.After(15 * time.Second):
		t.Fatal("child GET never started")
	}

	res, err := eng.CancelRunWithResult(ctx, parentRunID, "operator", "stop now")
	if err != nil {
		t.Fatalf("CancelRunWithResult: %v", err)
	}
	if res.CancelledChildren != 1 {
		t.Fatalf("cancelledChildren = %d, want 1", res.CancelledChildren)
	}

	var childRunID string
	if err := pool.QueryRow(ctx, `SELECT id FROM runs WHERE parent_run_id = $1`, parentRunID).Scan(&childRunID); err != nil {
		t.Fatalf("find child run: %v", err)
	}

	deadline := time.Now().Add(15 * time.Second)
	for {
		var pStatus, cStatus, fetchStatus string
		_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, parentRunID).Scan(&pStatus)
		_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, childRunID).Scan(&cStatus)
		_ = pool.QueryRow(ctx, `SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'fetch'`, childRunID).Scan(&fetchStatus)
		if pStatus == "cancelled" && cStatus == "cancelled" && fetchStatus == "cancelled" {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("stuck: parent=%s child=%s fetch=%s", pStatus, cStatus, fetchStatus)
		}
		time.Sleep(25 * time.Millisecond)
	}
	stop()
	<-done

	if got := postHits.Load(); got != 0 {
		t.Fatalf("child POST executed %d times after parent cancel, want 0", got)
	}
	if got := nodeStatus(t, ctx, pool, childRunID, "write"); got != "cancelled" {
		t.Fatalf("child write status = %q, want cancelled", got)
	}

	// Verify childRunId is preserved on the parent's cancelled node and non-subworkflow node has valid JSON.
	var preservedChildID, afterState string
	if err := pool.QueryRow(ctx, `SELECT COALESCE(state_json #>> '{subworkflow,childRunId}', '') FROM run_nodes WHERE run_id = $1 AND node_id = 'call'`, parentRunID).Scan(&preservedChildID); err != nil {
		t.Fatalf("read parent call state: %v", err)
	}
	if preservedChildID != childRunID {
		t.Fatalf("preserved childRunId = %q, want %q", preservedChildID, childRunID)
	}
	if err := pool.QueryRow(ctx, `SELECT state_json::text FROM run_nodes WHERE run_id = $1 AND node_id = 'after'`, parentRunID).Scan(&afterState); err != nil {
		t.Fatalf("read parent after state: %v", err)
	}
	if !strings.Contains(afterState, `"cancelled"`) {
		t.Fatalf("after state_json = %q, want cancelled object", afterState)
	}
}

func TestCancelRunCascadesThreeNestedLevels(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)
	suffix := fmt.Sprint(time.Now().UnixNano())

	grandchildID := "wf-lvl3-" + suffix
	saveWorkflowVersion(t, ctx, q, org, grandchildID,
		`{"id":"`+grandchildID+`","name":"lvl3","dslVersion":"1.0","nodes":[{"id":"wait","type":"approval","config":{"message":"hold"}}],"edges":[]}`)
	childID := "wf-lvl2-" + suffix
	saveWorkflowVersion(t, ctx, q, org, childID,
		`{"id":"`+childID+`","name":"lvl2","dslVersion":"1.0","nodes":[{"id":"call3","type":"subworkflow","config":{"workflowId":"`+grandchildID+`"}}],"edges":[]}`)
	rootDoc := `{"id":"wf-lvl1-` + suffix + `","name":"lvl1","dslVersion":"1.0","nodes":[{"id":"call2","type":"subworkflow","config":{"workflowId":"` + childID + `"}}],"edges":[]}`

	rootRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, rootDoc)})
	if err != nil {
		t.Fatalf("start root: %v", err)
	}

	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	workerCtx, stop := context.WithCancel(context.Background())
	defer stop()
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 4, 25*time.Millisecond, dispatcher.Execute, quietLogger())
	}()

	var childRunID, grandchildRunID string
	deadline := time.Now().Add(15 * time.Second)
	for {
		_ = pool.QueryRow(ctx, `SELECT id FROM runs WHERE parent_run_id = $1`, rootRunID).Scan(&childRunID)
		if childRunID != "" {
			_ = pool.QueryRow(ctx, `SELECT id FROM runs WHERE parent_run_id = $1`, childRunID).Scan(&grandchildRunID)
		}
		if grandchildRunID != "" && nodeStatus(t, ctx, pool, grandchildRunID, "wait") == "waiting" {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("3-level chain did not reach waiting: child=%q grandchild=%q", childRunID, grandchildRunID)
		}
		time.Sleep(25 * time.Millisecond)
	}
	stop()
	<-done

	res, err := eng.CancelRunWithResult(ctx, rootRunID, "operator", "stop tree")
	if err != nil {
		t.Fatalf("CancelRunWithResult: %v", err)
	}
	if res.CancelledChildren != 2 {
		t.Fatalf("cancelledChildren = %d, want 2", res.CancelledChildren)
	}
	for name, id := range map[string]string{"root": rootRunID, "child": childRunID, "grandchild": grandchildRunID} {
		var status string
		_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, id).Scan(&status)
		if status != "cancelled" {
			t.Fatalf("%s (%s) status = %q, want cancelled", name, id, status)
		}
	}
}

// The tenant nesting limit is configurable up to the lineage walker's bound.
func TestCancelRunCascadesPastDefaultNestingDepth(t *testing.T) {
	ctx, _, eng, org := newHarness(t)
	doc := mustParse(t, `{"nodes":[{"id":"wait","type":"approval","config":{"message":"hold"}}],"edges":[]}`)
	const descendants = 40
	var rootID, parentID string
	for range descendants + 1 {
		in := StartInput{OrgID: org, Workflow: doc}
		if parentID != "" {
			in.ParentRunID, in.ParentNodeID, in.ParentLinkKind = parentID, "wait", "subworkflow"
		}
		id, err := eng.StartRun(ctx, in)
		if err != nil {
			t.Fatalf("start run: %v", err)
		}
		if rootID == "" {
			rootID = id
		}
		parentID = id
	}
	res, err := eng.CancelRunWithResult(ctx, rootID, "operator", "stop tree")
	if err != nil || res.CancelledChildren != descendants {
		t.Fatalf("cancelledChildren = %d err = %v, want %d", res.CancelledChildren, err, descendants)
	}
}

func TestCancelCascadeAndReconcilerReachGrandchildUnderFailedChild(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	noopDoc := mustParse(t, `{"nodes":[{"id":"wait","type":"approval","config":{"message":"hold"}}],"edges":[]}`)

	for _, viaReconciler := range []bool{false, true} {
		name := "cascade"
		if viaReconciler {
			name = "reconciler"
		}
		t.Run(name, func(t *testing.T) {
			rootID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: noopDoc})
			if err != nil {
				t.Fatalf("start root: %v", err)
			}
			midID, err := eng.StartRun(ctx, StartInput{
				OrgID: org, Workflow: noopDoc,
				ParentRunID: rootID, ParentNodeID: "wait", ParentLinkKind: "subworkflow",
			})
			if err != nil {
				t.Fatalf("start mid: %v", err)
			}
			leafID, err := eng.StartRun(ctx, StartInput{
				OrgID: org, Workflow: noopDoc,
				ParentRunID: midID, ParentNodeID: "wait", ParentLinkKind: "subworkflow",
			})
			if err != nil {
				t.Fatalf("start leaf: %v", err)
			}
			// Mark middle child as already failed while its node still waits on leaf.
			if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE id = $1`, midID); err != nil {
				t.Fatalf("mark mid failed: %v", err)
			}
			if _, err := pool.Exec(ctx,
				`UPDATE run_nodes SET status = 'waiting', state_json = $2 WHERE run_id = $1 AND node_id = 'wait'`,
				midID, fmt.Sprintf(`{"waiting":{"kind":"subworkflow","childRunId":%q}}`, leafID)); err != nil {
				t.Fatalf("mark mid waiting: %v", err)
			}

			if viaReconciler {
				if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'cancelled' WHERE id = $1`, rootID); err != nil {
					t.Fatalf("mark root cancelled: %v", err)
				}
				_, repaired, err := eng.ReconcileSubworkflowTerminals(ctx)
				if err != nil || repaired < 1 {
					t.Fatalf("reconcile: repaired=%d err=%v", repaired, err)
				}
			} else {
				res, err := eng.CancelRunWithResult(ctx, rootID, "operator", "cancel root")
				if err != nil {
					t.Fatalf("cancel root: %v", err)
				}
				if res.CancelledChildren != 1 {
					t.Fatalf("cancelledChildren = %d, want 1", res.CancelledChildren)
				}
			}

			var leafStatus string
			_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, leafID).Scan(&leafStatus)
			if leafStatus != "cancelled" {
				t.Fatalf("leaf status = %q, want cancelled", leafStatus)
			}
			if got := nodeStatus(t, ctx, pool, midID, "wait"); got == "waiting" {
				t.Fatalf("mid waiting node must settle after leaf cancel, still %q", got)
			}
		})
	}
}

func TestCancelParentRacesSubworkflowStartCheckpoint(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)

	// A sibling failure leaves the parent open to a started child; only a
	// cancelled parent refuses it.
	for _, tc := range []struct {
		name       string
		settle     func(parentRunID string) error
		wantChild  int
		wantStatus string
	}{
		{"cancelled", func(id string) error {
			// A peer replica cancels: it cannot abort this process's claim context.
			return New(pool).CancelRun(ctx, id, "operator", "raced cancel")
		}, 0, "cancelled"},
		{"failed", func(id string) error {
			_, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE id = $1`, id)
			return err
		}, 1, "waiting"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			suffix := fmt.Sprint(time.Now().UnixNano())
			childID := "wf-race-child-" + suffix
			saveWorkflowVersion(t, ctx, q, org, childID,
				`{"id":"`+childID+`","name":"race-child","dslVersion":"1.0","nodes":[{"id":"work","type":"noop","config":{}}],"edges":[]}`)
			parentRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t,
				`{"id":"wf-race-parent-`+suffix+`","name":"race-parent","dslVersion":"1.0","nodes":[
				{"id":"call","type":"subworkflow","config":{"workflowId":"`+childID+`"}}],"edges":[]}`)})
			if err != nil {
				t.Fatalf("start parent: %v", err)
			}
			claim := claimQueuedNode(t, ctx, pool, org, parentRunID, "call")

			fired := false
			eng.wrapTx = func(tx store.DBTX) store.DBTX {
				return &statementHookTx{DBTX: tx, name: "InsertRun", before: func() {
					if fired {
						return
					}
					fired = true
					if err := tc.settle(parentRunID); err != nil {
						t.Errorf("settle parent: %v", err)
					}
				}}
			}
			defer func() { eng.wrapTx = func(tx store.DBTX) store.DBTX { return tx } }()
			eng.executeClaim(ctx, claim, eng.NewDispatcher(grammar.RenderOptions{}).Execute, quietLogger())

			if !fired {
				t.Fatal("parent never settled during the child start")
			}
			var children int
			if err := pool.QueryRow(ctx, `SELECT count(*) FROM runs WHERE parent_run_id = $1`, parentRunID).Scan(&children); err != nil {
				t.Fatalf("count children: %v", err)
			}
			if children != tc.wantChild {
				t.Fatalf("child runs = %d, want %d", children, tc.wantChild)
			}
			if got := nodeStatus(t, ctx, pool, parentRunID, "call"); got != tc.wantStatus {
				t.Fatalf("parent subworkflow node status = %q, want %q", got, tc.wantStatus)
			}
			// Leave no queued step for a later test's workers to claim.
			if _, err := pool.Exec(ctx, `UPDATE run_nodes SET status = 'cancelled' WHERE run_id IN (SELECT id FROM runs WHERE parent_run_id = $1)`, parentRunID); err != nil {
				t.Fatalf("settle child: %v", err)
			}
		})
	}
}

func TestCancelWaitingApprovalCascadesToParallelSubworkflow(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	q := store.New(pool)
	suffix := fmt.Sprint(time.Now().UnixNano())

	childID := "wf-slack-child-" + suffix
	saveWorkflowVersion(t, ctx, q, org, childID,
		`{"id":"`+childID+`","name":"slack-child","dslVersion":"1.0","nodes":[{"id":"hold","type":"approval","config":{"message":"child hold"}}],"edges":[]}`)
	parentDoc := `{"id":"wf-slack-parent-` + suffix + `","name":"slack-parent","dslVersion":"1.0","nodes":[
		{"id":"gate","type":"approval","config":{"message":"Approve?"}},
		{"id":"call","type":"subworkflow","config":{"workflowId":"` + childID + `"}}
	],"edges":[]}`

	parentRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: mustParse(t, parentDoc)})
	if err != nil {
		t.Fatalf("start parent: %v", err)
	}

	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	workerCtx, stop := context.WithCancel(context.Background())
	defer stop()
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 4, 25*time.Millisecond, dispatcher.Execute, quietLogger())
	}()

	var childRunID string
	deadline := time.Now().Add(15 * time.Second)
	for {
		_ = pool.QueryRow(ctx, `SELECT id FROM runs WHERE parent_run_id = $1`, parentRunID).Scan(&childRunID)
		if childRunID != "" && nodeStatus(t, ctx, pool, parentRunID, "gate") == "waiting" &&
			nodeStatus(t, ctx, pool, childRunID, "hold") == "waiting" {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("parallel approval+subworkflow did not reach waiting: child=%q", childRunID)
		}
		time.Sleep(25 * time.Millisecond)
	}
	stop()
	<-done

	if err := eng.CancelWaitingApproval(ctx, parentRunID, "gate", "slack-user", "rejected in Slack"); err != nil {
		t.Fatalf("CancelWaitingApproval: %v", err)
	}
	var childStatus string
	_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, childRunID).Scan(&childStatus)
	if childStatus != "cancelled" {
		t.Fatalf("parallel subworkflow child status = %q, want cancelled", childStatus)
	}
}

type failChildCancelTx struct {
	store.DBTX
	targetRunID string
	triggered   *atomic.Bool
}

func (f *failChildCancelTx) Exec(ctx context.Context, sql string, args ...any) (pgconn.CommandTag, error) {
	if strings.Contains(sql, "name: CancelRun ") && len(args) > 0 && args[0] == f.targetRunID && f.triggered.CompareAndSwap(false, true) {
		return pgconn.CommandTag{}, errors.New("injected child cancel db error")
	}
	return f.DBTX.Exec(ctx, sql, args...)
}

func TestCancelParentSucceedsWhenChildCascadeErrorsAndReconcilerCleansUp(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	noopDoc := mustParse(t, `{"nodes":[{"id":"wait","type":"approval","config":{"message":"hold"}}],"edges":[]}`)

	parentID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: noopDoc})
	if err != nil {
		t.Fatalf("start parent: %v", err)
	}
	childID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: noopDoc,
		ParentRunID: parentID, ParentNodeID: "wait", ParentLinkKind: "subworkflow",
	})
	if err != nil {
		t.Fatalf("start child: %v", err)
	}

	var triggered atomic.Bool
	eng.wrapTx = func(tx store.DBTX) store.DBTX {
		return &failChildCancelTx{DBTX: tx, targetRunID: childID, triggered: &triggered}
	}

	res, err := eng.CancelRunWithResult(ctx, parentID, "operator", "cancel parent")
	if err != nil {
		t.Fatalf("parent cancel must not return error on child cascade failure: %v", err)
	}
	if !triggered.Load() {
		t.Fatal("injected child cancel failure was never triggered")
	}
	if res.CancelledChildren != 0 {
		t.Fatalf("cancelledChildren = %d, want 0 when child cancel failed", res.CancelledChildren)
	}

	var pStatus, cStatus string
	_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, parentID).Scan(&pStatus)
	_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, childID).Scan(&cStatus)
	if pStatus != "cancelled" || cStatus != "running" {
		t.Fatalf("after failed cascade: parent=%s child=%s, want cancelled/running", pStatus, cStatus)
	}

	// Reconciler cleans up the straggler child.
	eng.wrapTx = func(tx store.DBTX) store.DBTX { return tx }
	_, repaired, err := eng.ReconcileSubworkflowTerminals(ctx)
	if err != nil || repaired < 1 {
		t.Fatalf("reconciler: repaired=%d err=%v", repaired, err)
	}
	_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, childID).Scan(&cStatus)
	if cStatus != "cancelled" {
		t.Fatalf("child status after reconcile = %q, want cancelled", cStatus)
	}
}

func TestCancelDoesNotTouchRerunOrReplayAndRefusesRedriveUnderCancelledAncestor(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	noopDoc := mustParse(t, `{"nodes":[{"id":"step","type":"approval","config":{"message":"hold"}}],"edges":[]}`)

	parentID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: noopDoc})
	if err != nil {
		t.Fatalf("start parent: %v", err)
	}
	rerunID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: noopDoc,
		ParentRunID: parentID, ParentNodeID: "step", ParentLinkKind: "rerun",
	})
	if err != nil {
		t.Fatalf("start rerun: %v", err)
	}
	replayID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: noopDoc,
		ParentRunID: parentID, ParentNodeID: "step", ReplayMode: "validation",
	})
	if err != nil {
		t.Fatalf("start replay: %v", err)
	}
	failedChildID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: noopDoc,
		ParentRunID: parentID, ParentNodeID: "step", ParentLinkKind: "subworkflow",
	})
	if err != nil {
		t.Fatalf("start failed child: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE id = $1`, failedChildID); err != nil {
		t.Fatalf("mark failed child: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE run_nodes SET status = 'failed' WHERE run_id = $1 AND node_id = 'step'`, failedChildID); err != nil {
		t.Fatalf("mark failed child node: %v", err)
	}

	res, err := eng.CancelRunWithResult(ctx, parentID, "operator", "cancel parent")
	if err != nil {
		t.Fatalf("cancel parent: %v", err)
	}
	if res.CancelledChildren != 0 {
		t.Fatalf("cancelledChildren = %d, want 0 (rerun/replay/failed child must not count)", res.CancelledChildren)
	}

	// Reconciler must also leave rerun and replay untouched.
	if _, _, err := eng.ReconcileSubworkflowTerminals(ctx); err != nil {
		t.Fatalf("reconcile: %v", err)
	}
	for name, id := range map[string]string{"rerun": rerunID, "replay": replayID} {
		var status string
		_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, id).Scan(&status)
		if status != "running" {
			t.Fatalf("%s (%s) status = %q, want running", name, id, status)
		}
	}

	// Redriving a failed subworkflow child beneath a cancelled ancestor must conflict with a clear message.
	err = eng.RedriveRunNode(ctx, org, failedChildID, "step", "operator")
	if !errors.Is(err, ErrRedriveCancelledAncestor) || !errors.Is(err, ErrRedriveConflict) {
		t.Fatalf("RedriveRunNode under cancelled ancestor: err=%v, want ErrRedriveCancelledAncestor/ErrRedriveConflict", err)
	}
	if !strings.Contains(err.Error(), "parent workflow run was cancelled") {
		t.Fatalf("unexpected redrive conflict message: %q", err.Error())
	}
}

// The redrive passes its ancestor check, then the parent cancel commits before
// the redrive does.
func TestCancelCascadeCancelsAChildRedrivenDuringTheCancel(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	doc := mustParse(t, `{"nodes":[{"id":"step","type":"approval","config":{"message":"hold"}}],"edges":[]}`)
	parentID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: doc})
	if err != nil {
		t.Fatalf("start parent: %v", err)
	}
	childID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: doc,
		ParentRunID: parentID, ParentNodeID: "step", ParentLinkKind: "subworkflow",
	})
	if err != nil {
		t.Fatalf("start child: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'failed' WHERE id = $1`, childID); err != nil {
		t.Fatalf("fail child: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE run_nodes SET status = 'failed' WHERE run_id = $1`, childID); err != nil {
		t.Fatalf("fail child node: %v", err)
	}

	cancelDone := make(chan error, 1)
	eng.wrapTx = func(tx store.DBTX) store.DBTX {
		return &statementHookTx{DBTX: tx, name: "RedriveFailedRunNode", before: func() {
			go func() { cancelDone <- New(pool).CancelRun(context.Background(), parentID, "operator", "stop") }()
			waitForSQL(t, ctx, pool, "cancelled", `SELECT status FROM runs WHERE id = $1`, parentID)
			select {
			case err := <-cancelDone:
				cancelDone <- err
			case <-time.After(300 * time.Millisecond):
			}
		}}
	}
	if err := eng.RedriveRunNode(ctx, org, childID, "step", "operator"); err != nil {
		t.Fatalf("redrive child: %v", err)
	}
	if err := <-cancelDone; err != nil {
		t.Fatalf("cancel parent: %v", err)
	}
	var status string
	if err := pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, childID).Scan(&status); err != nil {
		t.Fatalf("read child: %v", err)
	}
	if status != "cancelled" {
		t.Fatalf("redriven child status = %q, want cancelled", status)
	}
}

func TestReconcilerCancelsAnOrphanBeforeItsOwnChildren(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	doc := mustParse(t, `{"nodes":[{"id":"wait","type":"approval","config":{"message":"hold"}}],"edges":[]}`)
	rootID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: doc})
	if err != nil {
		t.Fatalf("start root: %v", err)
	}
	// The leaf's id sorts before its parent's, so a sweep in id order would
	// settle the middle run as failed.
	suffix, n, restore := fmt.Sprint(time.Now().UnixNano()), 0, eng.newID
	defer func() { eng.newID = restore }()
	start := func(prefix, parentID string) string {
		eng.newID = func() string { n++; return fmt.Sprintf("%s-%s-%d", prefix, suffix, n) }
		id, err := eng.StartRun(ctx, StartInput{
			OrgID: org, Workflow: doc,
			ParentRunID: parentID, ParentNodeID: "wait", ParentLinkKind: "subworkflow",
		})
		if err != nil {
			t.Fatalf("start %s: %v", prefix, err)
		}
		return id
	}
	midID := start("ffff", rootID)
	leafID := start("0000", midID)
	if _, err := pool.Exec(ctx,
		`UPDATE run_nodes SET status = 'waiting', state_json = $2 WHERE run_id = $1 AND node_id = 'wait'`,
		midID, fmt.Sprintf(`{"waiting":{"kind":"subworkflow","childRunId":%q}}`, leafID)); err != nil {
		t.Fatalf("mark mid waiting: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = 'cancelled' WHERE id = $1`, rootID); err != nil {
		t.Fatalf("mark root cancelled: %v", err)
	}

	if _, _, err := eng.ReconcileSubworkflowTerminals(ctx); err != nil {
		t.Fatalf("reconcile: %v", err)
	}
	for name, id := range map[string]string{"mid": midID, "leaf": leafID} {
		var status string
		_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, id).Scan(&status)
		if status != "cancelled" {
			t.Fatalf("%s status = %q, want cancelled", name, status)
		}
	}
}

func TestCancelCascadeReachesALiveChildBehindFinishedOnes(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	doc := mustParse(t, `{"nodes":[{"id":"wait","type":"approval","config":{"message":"hold"}}],"edges":[]}`)
	parentID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: doc})
	if err != nil {
		t.Fatalf("start parent: %v", err)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO runs (id, org_id, workflow_version_id, status, input_json,
		parent_run_id, parent_node_id, parent_link_kind, created_at)
		SELECT $1 || '-done-' || g, org_id, workflow_version_id, 'succeeded', '{}',
		       $1, 'wait', 'subworkflow', now() - interval '1 hour'
		FROM runs, generate_series(1, $2::int) g WHERE id = $1`,
		parentID, subworkflowCancelCascadeMaxNodes); err != nil {
		t.Fatalf("seed finished children: %v", err)
	}
	liveID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: doc,
		ParentRunID: parentID, ParentNodeID: "wait", ParentLinkKind: "subworkflow",
	})
	if err != nil {
		t.Fatalf("start live child: %v", err)
	}
	res, err := eng.CancelRunWithResult(ctx, parentID, "operator", "stop")
	if err != nil || res.CancelledChildren != 1 {
		t.Fatalf("cancelledChildren = %d err = %v, want 1", res.CancelledChildren, err)
	}
	if got := nodeStatus(t, ctx, pool, liveID, "wait"); got != "cancelled" {
		t.Fatalf("live child node = %q, want cancelled", got)
	}
}

// Quarantine parks a run in `waiting`; it is still live under a cancelled parent.
func TestReconcilerCancelsAQuarantinedOrphan(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	doc := mustParse(t, `{"nodes":[{"id":"wait","type":"approval","config":{"message":"hold"}}],"edges":[]}`)
	parentID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: doc})
	if err != nil {
		t.Fatalf("start parent: %v", err)
	}
	childID, err := eng.StartRun(ctx, StartInput{
		OrgID: org, Workflow: doc,
		ParentRunID: parentID, ParentNodeID: "wait", ParentLinkKind: "subworkflow",
	})
	if err != nil {
		t.Fatalf("start child: %v", err)
	}
	if _, err := pool.Exec(ctx, `UPDATE runs SET status = CASE id WHEN $1 THEN 'cancelled' ELSE 'waiting' END
		WHERE id IN ($1, $2)`, parentID, childID); err != nil {
		t.Fatalf("seed statuses: %v", err)
	}
	if _, _, err := eng.ReconcileSubworkflowTerminals(ctx); err != nil {
		t.Fatalf("reconcile: %v", err)
	}
	var status string
	_ = pool.QueryRow(ctx, `SELECT status FROM runs WHERE id = $1`, childID).Scan(&status)
	if status != "cancelled" {
		t.Fatalf("quarantined child status = %q, want cancelled", status)
	}
}
