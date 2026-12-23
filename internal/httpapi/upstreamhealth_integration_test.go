//go:build integration

package httpapi

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/upstream"
)

// The upstream-health loop: a degraded probe pauses the tagged workflow
// (auto-pause), /start rejects with the upstream_degraded row of the pause
// table while trigger ingest BUFFERS, a recovered probe resumes, and a
// fail-open status page (unreachable feed) never pauses anything.
func TestUpstreamHealthPauseResumeLoop(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	suffix := fmt.Sprint(time.Now().UnixNano())

	var healthy atomic.Bool
	healthy.Store(true)
	feed := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if healthy.Load() {
			w.WriteHeader(http.StatusOK)
			return
		}
		w.WriteHeader(http.StatusServiceUnavailable)
	}))
	defer feed.Close()

	sourceName := "billing-api-" + suffix
	res := h.call("POST", "/upstream/sources", map[string]any{
		"source": map[string]any{
			"name": sourceName, "kind": "http_probe", "url": feed.URL,
			"checkIntervalSeconds": 30, "failureThreshold": 1,
		},
	}, "")
	if res.status != 201 {
		t.Fatalf("create source: %d %+v", res.status, res.body)
	}
	sourceID := res.body["source"].(map[string]any)["id"].(string)

	// Separate status-page feed to test fail-open behavior independently of target edits.
	statusFeedName := "status-feed-" + suffix
	res = h.call("POST", "/upstream/sources", map[string]any{
		"source": map[string]any{
			"name": statusFeedName, "kind": "custom_feed", "url": "http://127.0.0.1:1",
			"checkIntervalSeconds": 30,
		},
	}, "")
	if res.status != 201 {
		t.Fatalf("create status feed: %d %+v", res.status, res.body)
	}
	statusFeedID := res.body["source"].(map[string]any)["id"].(string)

	wfID := "wf-upstream-" + suffix
	workflow := map[string]any{
		"id": wfID, "name": "Billing sync", "dslVersion": "1.0",
		"upstreamHealthSources": []any{sourceName, statusFeedName},
		"nodes": []any{
			map[string]any{"id": "inbox", "type": "webhook_received",
				"config": map[string]any{"endpointKey": "billing-" + suffix}},
			map[string]any{"id": "step", "type": "noop", "config": map[string]any{}},
		},
		"edges": []any{map[string]any{"from": "inbox", "to": "step"}},
	}
	if res := h.call("POST", "/v1/workflows/save", workflow, ""); res.status != 200 {
		t.Fatalf("save: %+v", res.body)
	}

	check := func(id string) map[string]any {
		res := h.call("POST", "/upstream/sources/"+id+"/check", nil, "")
		if res.status != 200 {
			t.Fatalf("check now: %d %+v", res.status, res.body)
		}
		return res.body
	}
	workflowStatus := func() string {
		var status string
		_ = pool.QueryRow(ctx, `SELECT status FROM workflows WHERE id = $1`, wfID).Scan(&status)
		return status
	}

	// Healthy probe and unreachable status-page feed keep the workflow active.
	if body := check(sourceID); body["degraded"] != false {
		t.Fatalf("healthy probe: %+v", body)
	}
	if body := check(statusFeedID); body["failedOpen"] != true {
		t.Fatalf("unreachable status feed must fail open: %+v", body)
	}
	if workflowStatus() != "active" {
		t.Fatalf("workflow must stay active: %s", workflowStatus())
	}

	// Degraded probe pauses the tagged workflow once.
	healthy.Store(false)
	body := check(sourceID)
	if body["degraded"] != true || len(body["pausedWorkflowIds"].([]any)) != 1 {
		t.Fatalf("degraded probe must pause: %+v", body)
	}
	if workflowStatus() != "paused_upstream_degraded" {
		t.Fatalf("workflow must be paused: %s", workflowStatus())
	}
	if body = check(sourceID); len(body["pausedWorkflowIds"].([]any)) != 0 {
		t.Fatalf("second degraded poll must not re-flip: %+v", body)
	}
	var pauseAudits int
	_ = pool.QueryRow(ctx,
		`SELECT count(*) FROM audit_logs WHERE org_id = $1 AND action = 'workflow.paused.upstream' AND target_id = $2`,
		h.org, wfID).Scan(&pauseAudits)
	if pauseAudits != 1 {
		t.Fatalf("exactly one pause audit: %d", pauseAudits)
	}

	// /start rejects upstream_degraded while inbound webhooks buffer.
	res = h.call("POST", "/v1/start", map[string]any{"workflow": workflow}, "")
	if res.status != 409 || res.body["error"].(map[string]any)["code"] != "upstream_degraded" {
		t.Fatalf("/start must reject upstream_degraded: %d %+v", res.status, res.body)
	}
	res = h.call("POST", "/v1/webhooks/"+wfID, map[string]any{
		"endpointKey": "billing-" + suffix, "eventId": "evt-paused-" + suffix,
	}, "")
	if res.status != 202 || res.body["data"].(map[string]any)["buffered"] != true {
		t.Fatalf("trigger must buffer while paused: %d %+v", res.status, res.body)
	}

	// Fail-open on the second status feed must not move the pause state.
	if body = check(statusFeedID); body["failedOpen"] != true {
		t.Fatalf("unreachable feed must fail open: %+v", body)
	}
	if workflowStatus() != "paused_upstream_degraded" {
		t.Fatalf("fail-open must not move the pause state: %s", workflowStatus())
	}

	// Recovered probe resumes the workflow.
	healthy.Store(true)
	body = check(sourceID)
	if len(body["resumedWorkflowIds"].([]any)) != 1 {
		t.Fatalf("recovered probe must resume: %+v", body)
	}
	if workflowStatus() != "active" {
		t.Fatalf("workflow must be active again: %s", workflowStatus())
	}
	res = h.call("POST", "/v1/start", map[string]any{"workflow": workflow}, "")
	if res.status != 200 {
		t.Fatalf("/start after resume: %d %+v", res.status, res.body)
	}
}

func TestUpstreamMultiSourceRecoveryAndBufferedBackfillSweep(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	suffix := fmt.Sprint(time.Now().UnixNano())
	logger := slog.New(slog.NewTextHandler(io.Discard, nil))

	var aHealthy, bHealthy atomic.Bool
	srvA := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		if aHealthy.Load() {
			w.WriteHeader(http.StatusOK)
			return
		}
		w.WriteHeader(http.StatusServiceUnavailable)
	}))
	defer srvA.Close()
	srvB := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		if bHealthy.Load() {
			w.WriteHeader(http.StatusOK)
			return
		}
		w.WriteHeader(http.StatusServiceUnavailable)
	}))
	defer srvB.Close()

	srcA := "src-a-" + suffix
	srcB := "src-b-" + suffix
	createSource := func(name, url string) string {
		res := h.call("POST", "/upstream/sources", map[string]any{
			"source": map[string]any{
				"name": name, "kind": "http_probe", "url": url,
				"checkIntervalSeconds": 30, "failureThreshold": 1,
			},
		}, "")
		if res.status != 201 {
			t.Fatalf("create %s: %d %+v", name, res.status, res.body)
		}
		return res.body["source"].(map[string]any)["id"].(string)
	}
	idA := createSource(srcA, srvA.URL)
	idB := createSource(srcB, srvB.URL)

	wfID := "wf-multi-" + suffix
	workflow := map[string]any{
		"id": wfID, "name": "Multi upstream", "dslVersion": "1.0",
		"upstreamHealthSources": []any{srcA, srcB},
		"nodes": []any{
			map[string]any{"id": "inbox", "type": "webhook_received",
				"config": map[string]any{"endpointKey": "multi-" + suffix}},
			map[string]any{"id": "step", "type": "noop", "config": map[string]any{}},
		},
		"edges": []any{map[string]any{"from": "inbox", "to": "step"}},
	}
	if res := h.call("POST", "/v1/workflows/save", workflow, ""); res.status != 200 {
		t.Fatalf("save: %+v", res.body)
	}

	// Both A and B degrade.
	if res := h.call("POST", "/upstream/sources/"+idA+"/check", nil, ""); res.status != 200 {
		t.Fatalf("check A: %d", res.status)
	}
	if res := h.call("POST", "/upstream/sources/"+idB+"/check", nil, ""); res.status != 200 {
		t.Fatalf("check B: %d", res.status)
	}
	if status, _ := workflowStatus(t, h.org, wfID); status != "paused_upstream_degraded" {
		t.Fatalf("expected paused, got %s", status)
	}

	// Buffer 55 events while paused (exceeds single backfillPageLimit=50).
	for i := range 55 {
		res := h.call("POST", "/v1/webhooks/"+wfID, map[string]any{
			"endpointKey": "multi-" + suffix, "eventId": fmt.Sprintf("evt-%d-%s", i, suffix),
		}, "")
		if res.status != 202 || res.body["data"].(map[string]any)["buffered"] != true {
			t.Fatalf("buffer event %d: %d %+v", i, res.status, res.body)
		}
	}

	// B recovers while A is still degraded → workflow MUST remain paused.
	bHealthy.Store(true)
	resB := h.call("POST", "/upstream/sources/"+idB+"/check", nil, "")
	if resB.status != 200 || len(resB.body["resumedWorkflowIds"].([]any)) != 0 {
		t.Fatalf("B recovery must not lift pause while A is degraded: %+v", resB.body)
	}
	if status, _ := workflowStatus(t, h.org, wfID); status != "paused_upstream_degraded" {
		t.Fatalf("workflow resumed prematurely: %s", status)
	}

	// A recovers via Sweep (with backfill wired) → workflow resumes and drains page 1 (50), then tick 2 drains remaining 5.
	aHealthy.Store(true)
	if _, err := pool.Exec(ctx, `UPDATE upstream_health_sources SET last_checked_at = NULL WHERE org_id = $1 AND id = $2`, h.org, idA); err != nil {
		t.Fatal(err)
	}
	eng := engine.New(pool)
	auditWriter := audit.NewWriter(grammar.Persister{})
	backfill := func(ctx context.Context, orgID, workflowID, actor string) (int, int, int) {
		out := eng.BackfillBufferedTriggerEvents(ctx, orgID, workflowID, actor)
		return out.Backfilled, out.Failed, out.Remaining
	}
	// Start at this org, so rows other tests left buffered stay out of the page.
	cursor := upstream.BackfillCursor{OrgID: h.org}
	if err := upstream.Sweep(ctx, pool, auditWriter, upstream.DefaultFetcher, backfill, &cursor, logger); err != nil {
		t.Fatalf("sweep tick 1: %v", err)
	}
	if status, _ := workflowStatus(t, h.org, wfID); status != "active" {
		t.Fatalf("workflow must be active after A recovers: %s", status)
	}
	var bufferedRemaining, startedRuns int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM trigger_events WHERE org_id = $1 AND workflow_id = $2 AND status = 'buffered'`, h.org, wfID).Scan(&bufferedRemaining)
	if bufferedRemaining != 5 {
		t.Fatalf("a tick must start one page of 50 against a provider that just recovered: %d left", bufferedRemaining)
	}
	cursor = upstream.BackfillCursor{OrgID: h.org}
	if err := upstream.Sweep(ctx, pool, auditWriter, upstream.DefaultFetcher, backfill, &cursor, logger); err != nil {
		t.Fatalf("sweep tick 2: %v", err)
	}
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM trigger_events WHERE org_id = $1 AND workflow_id = $2 AND status = 'buffered'`, h.org, wfID).Scan(&bufferedRemaining)
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM runs WHERE org_id = $1 AND workflow_id = $2`, h.org, wfID).Scan(&startedRuns)
	if bufferedRemaining != 0 || startedRuns != 55 {
		t.Fatalf("expected all 55 buffered events started once (remaining=%d runs=%d)", bufferedRemaining, startedRuns)
	}
}

func TestUpstreamBackfillSweepRoundRobinFairnessAndNoAuditSpam(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())
	logger := slog.New(slog.NewTextHandler(io.Discard, nil))

	// Create 21 active workflows with 1 buffered trigger event each:
	// first 20 fail backfill; 21st succeeds on the second sweep tick via cursor rotation.
	wfIDs := make([]string, 21)
	for i := range 21 {
		wfID := fmt.Sprintf("wf-rr-%02d-%s", i, suffix)
		wfIDs[i] = wfID
		doc := webhookWorkflow(wfID, fmt.Sprintf("rr-%02d", i))
		if res := h.call("POST", "/v1/workflows/save", doc, ""); res.status != 200 {
			t.Fatalf("save %s: %d", wfID, res.status)
		}
		if res := h.call("POST", "/v1/workflows/"+wfID+"/pause", map[string]any{}, ""); res.status != 200 {
			t.Fatalf("pause %s: %d", wfID, res.status)
		}
		if res := h.call("POST", "/v1/webhooks/"+wfID, map[string]any{
			"endpointKey": fmt.Sprintf("rr-%02d", i), "eventId": fmt.Sprintf("te-rr-%02d-%s", i, suffix),
		}, ""); res.status != 202 {
			t.Fatalf("buffer %s: %d %+v", wfID, res.status, res.body)
		}
		if _, err := pool.Exec(ctx, `UPDATE workflows SET status = 'active', paused_reason = NULL WHERE org_id = $1 AND id = $2`, h.org, wfID); err != nil {
			t.Fatal(err)
		}
	}

	eng := engine.New(pool)
	auditWriter := audit.NewWriter(grammar.Persister{})
	healthyWF := wfIDs[20]
	var healthyDrained atomic.Bool
	backfill := func(ctx context.Context, orgID, workflowID, actor string) (int, int, int) {
		if workflowID == healthyWF {
			healthyDrained.Store(true)
			out := eng.BackfillBufferedTriggerEvents(ctx, orgID, workflowID, actor)
			return out.Backfilled, out.Failed, out.Remaining
		}
		return 0, 1, 1
	}

	cursor := upstream.BackfillCursor{OrgID: h.org}
	if err := upstream.Sweep(ctx, pool, auditWriter, upstream.DefaultFetcher, backfill, &cursor, logger); err != nil {
		t.Fatalf("sweep tick 1: %v", err)
	}
	if err := upstream.Sweep(ctx, pool, auditWriter, upstream.DefaultFetcher, backfill, &cursor, logger); err != nil {
		t.Fatalf("sweep tick 2: %v", err)
	}
	if !healthyDrained.Load() {
		t.Fatalf("21st healthy workflow was starved by 20 failing workflows")
	}
	// Failing workflows (backfilled == 0) must not spam workflow.trigger_backfill audits.
	var failAudits int
	_ = pool.QueryRow(ctx, `
		SELECT count(*) FROM audit_logs
		WHERE org_id = $1 AND action = 'workflow.trigger_backfill' AND target_id <> $2`,
		h.org, healthyWF).Scan(&failAudits)
	if failAudits != 0 {
		t.Fatalf("expected 0 audit rows for failing-only backfills, got %d", failAudits)
	}
}

func TestUpstreamSourceReconciliationAndInFlightPollRace(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	suffix := fmt.Sprint(time.Now().UnixNano())

	downSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusInternalServerError)
	}))
	defer downSrv.Close()

	makeDegradedPair := func(tag string) (sourceID, sourceName, wfID string) {
		sourceName = fmt.Sprintf("rec-%s-%s", tag, suffix)
		wfID = fmt.Sprintf("wf-rec-%s-%s", tag, suffix)
		res := h.call("POST", "/upstream/sources", map[string]any{
			"source": map[string]any{
				"name": sourceName, "kind": "http_probe", "url": downSrv.URL,
				"checkIntervalSeconds": 30, "failureThreshold": 1,
			},
		}, "")
		if res.status != 201 {
			t.Fatalf("create source %s: %d %+v", tag, res.status, res.body)
		}
		sourceID = res.body["source"].(map[string]any)["id"].(string)
		doc := webhookWorkflow(wfID, "rec-"+tag)
		doc["upstreamHealthSources"] = []any{sourceName}
		if res := h.call("POST", "/v1/workflows/save", doc, ""); res.status != 200 {
			t.Fatalf("save %s: %d %+v", wfID, res.status, res.body)
		}
		if res := h.call("POST", "/upstream/sources/"+sourceID+"/check", nil, ""); res.status != 200 {
			t.Fatalf("check %s: %d %+v", tag, res.status, res.body)
		}
		if status, _ := workflowStatus(t, h.org, wfID); status != "paused_upstream_degraded" {
			t.Fatalf("%s expected paused, got %s", tag, status)
		}
		return sourceID, sourceName, wfID
	}

	// 1. Delete releases paused workflow.
	delSrcID, _, delWF := makeDegradedPair("delete")
	if res := h.call("DELETE", "/upstream/sources/"+delSrcID, nil, ""); res.status != 200 {
		t.Fatalf("delete source: %d %+v", res.status, res.body)
	}
	if status, _ := workflowStatus(t, h.org, delWF); status != "active" {
		t.Fatalf("delete must release workflow: %s", status)
	}

	// 2. Disable resets last_degraded and releases workflow; /check returns 409; re-enable does not resurrect last_degraded; omitting failureThreshold preserves it.
	disSrcID, disSrcName, disWF := makeDegradedPair("disable")
	if res := h.call("POST", "/upstream/sources/"+disSrcID, map[string]any{
		"source": map[string]any{
			"name": disSrcName, "kind": "http_probe", "url": downSrv.URL,
			"checkIntervalSeconds": 30, "enabled": false,
		},
	}, ""); res.status != 200 {
		t.Fatalf("disable source: %d %+v", res.status, res.body)
	} else {
		src := res.body["source"].(map[string]any)
		if src["lastDegraded"] != false || src["failureThreshold"].(float64) != 1 {
			t.Fatalf("disable must reset lastDegraded and preserve failureThreshold=1: %+v", src)
		}
	}
	if status, _ := workflowStatus(t, h.org, disWF); status != "active" {
		t.Fatalf("disable must release workflow: %s", status)
	}
	if res := h.call("POST", "/upstream/sources/"+disSrcID+"/check", nil, ""); res.status != 409 {
		t.Fatalf("check disabled source must return 409, got %d %+v", res.status, res.body)
	}
	// Re-enable keeps last_degraded=false.
	if res := h.call("POST", "/upstream/sources/"+disSrcID, map[string]any{
		"source": map[string]any{
			"name": disSrcName, "kind": "http_probe", "url": downSrv.URL,
			"checkIntervalSeconds": 30, "enabled": true,
		},
	}, ""); res.status != 200 || res.body["source"].(map[string]any)["lastDegraded"] != false {
		t.Fatalf("re-enable must not resurrect lastDegraded: %d %+v", res.status, res.body)
	}

	// 3. Rename releases paused workflow.
	renSrcID, renSrcName, renWF := makeDegradedPair("rename")
	if res := h.call("POST", "/upstream/sources/"+renSrcID, map[string]any{
		"source": map[string]any{
			"name": renSrcName + "-v2", "kind": "http_probe", "url": downSrv.URL,
			"checkIntervalSeconds": 30, "enabled": true,
		},
	}, ""); res.status != 200 {
		t.Fatalf("rename source: %d %+v", res.status, res.body)
	}
	if status, _ := workflowStatus(t, h.org, renWF); status != "active" {
		t.Fatalf("rename must release workflow: %s", status)
	}

	// 4. Dedicated POST /workflows/{id}/upstream-sources removes degraded subscription and releases paused workflow.
	_, _, routeWF := makeDegradedPair("route")
	if res := h.call("POST", "/workflows/"+routeWF+"/upstream-sources", map[string]any{
		"upstreamHealthSources": []string{},
	}, ""); res.status != 200 || res.body["resumed"] != true {
		t.Fatalf("POST /workflows/{id}/upstream-sources: %d %+v", res.status, res.body)
	}
	if status, _ := workflowStatus(t, h.org, routeWF); status != "active" {
		t.Fatalf("removing subscription via dedicated route must release workflow: %s", status)
	}

	// 5. POST /v1/workflows/save removing degraded subscription releases workflow in-tx.
	_, _, saveWF := makeDegradedPair("save")
	saveDoc := webhookWorkflow(saveWF, "rec-save")
	saveDoc["upstreamHealthSources"] = []any{}
	if res := h.call("POST", "/v1/workflows/save", saveDoc, ""); res.status != 200 {
		t.Fatalf("save removing source: %d %+v", res.status, res.body)
	}
	if status, _ := workflowStatus(t, h.org, saveWF); status != "active" {
		t.Fatalf("save removing subscription must release workflow: %s", status)
	}

	// 6. Manual POST /workflows/{id}/resume releases an orphaned paused_upstream_degraded workflow and audits workflow.resumed.upstream.
	orphanWF := "wf-orphan-" + suffix
	if res := h.call("POST", "/v1/workflows/save", webhookWorkflow(orphanWF, "orphan"), ""); res.status != 200 {
		t.Fatalf("save orphan: %d", res.status)
	}
	if _, err := pool.Exec(ctx, `UPDATE workflows SET status = 'paused_upstream_degraded' WHERE org_id = $1 AND id = $2`, h.org, orphanWF); err != nil {
		t.Fatal(err)
	}
	// A recovering source claims only the workflows subscribed to it.
	if ids, err := store.New(pool).ResumeUpstreamPausedWorkflows(ctx, store.ResumeUpstreamPausedWorkflowsParams{
		OrgID: h.org, SourceName: pgtype.Text{String: "unrelated", Valid: true},
	}); err != nil || len(ids) != 0 {
		t.Fatalf("unrelated source must not resume the orphan: %v %v", ids, err)
	}
	if res := h.call("POST", "/v1/workflows/"+orphanWF+"/resume", nil, ""); res.status != 200 {
		t.Fatalf("manual resume of orphaned upstream pause must succeed: %d %+v", res.status, res.body)
	}
	if status, _ := workflowStatus(t, h.org, orphanWF); status != "active" {
		t.Fatalf("orphan must be active: %s", status)
	}
	var orphanAudits int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM audit_logs WHERE org_id = $1 AND action = 'workflow.resumed.upstream' AND target_id = $2`, h.org, orphanWF).Scan(&orphanAudits)
	if orphanAudits != 1 {
		t.Fatalf("expected 1 workflow.resumed.upstream audit for orphan resume, got %d", orphanAudits)
	}

	// 7. In-flight poll race: if source is deleted while fetch is in flight, PollOneSource must NOT pause the workflow.
	raceSrcName := "race-src-" + suffix
	raceWF := "wf-race-" + suffix
	res := h.call("POST", "/upstream/sources", map[string]any{
		"source": map[string]any{
			"name": raceSrcName, "kind": "http_probe", "url": downSrv.URL,
			"checkIntervalSeconds": 30, "failureThreshold": 1,
		},
	}, "")
	if res.status != 201 {
		t.Fatalf("create race source: %d", res.status)
	}
	raceSrcID := res.body["source"].(map[string]any)["id"].(string)
	raceDoc := webhookWorkflow(raceWF, "race")
	raceDoc["upstreamHealthSources"] = []any{raceSrcName}
	if res := h.call("POST", "/v1/workflows/save", raceDoc, ""); res.status != 200 {
		t.Fatalf("save race wf: %d", res.status)
	}
	sourceRow, err := store.New(pool).GetUpstreamHealthSource(ctx, store.GetUpstreamHealthSourceParams{OrgID: h.org, ID: raceSrcID})
	if err != nil {
		t.Fatal(err)
	}
	racyFetcher := func(ctx context.Context, _, _ string) (int, string, error) {
		_, _ = store.New(pool).DeleteUpstreamHealthSource(ctx, store.DeleteUpstreamHealthSourceParams{OrgID: h.org, ID: raceSrcID})
		return http.StatusServiceUnavailable, "", nil
	}
	auditWriter := audit.NewWriter(grammar.Persister{})
	outcome := upstream.PollOneSource(ctx, pool, auditWriter, sourceRow, racyFetcher)
	if len(outcome.PausedWorkflowIDs) != 0 {
		t.Fatalf("deleted source mid-poll must not pause workflows: %+v", outcome)
	}
	if status, _ := workflowStatus(t, h.org, raceWF); status != "active" {
		t.Fatalf("workflow must remain active after racy poll: %s", status)
	}
}

func TestHTTPProbeFailureThresholdAndErrorClassification(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())

	srcName := "probe-thresh-" + suffix
	wfID := "wf-thresh-" + suffix
	res := h.call("POST", "/upstream/sources", map[string]any{
		"source": map[string]any{
			"name": srcName, "kind": "http_probe", "url": "https://probe.example.test/health",
			"checkIntervalSeconds": 30, "failureThreshold": 3,
		},
	}, "")
	if res.status != 201 {
		t.Fatalf("create source: %d %+v", res.status, res.body)
	}
	srcID := res.body["source"].(map[string]any)["id"].(string)
	doc := webhookWorkflow(wfID, "thresh")
	doc["upstreamHealthSources"] = []any{srcName}
	if res := h.call("POST", "/v1/workflows/save", doc, ""); res.status != 200 {
		t.Fatalf("save wf: %d", res.status)
	}

	getSource := func() store.UpstreamHealthSource {
		row, err := store.New(pool).GetUpstreamHealthSource(ctx, store.GetUpstreamHealthSourceParams{OrgID: h.org, ID: srcID})
		if err != nil {
			t.Fatal(err)
		}
		return row
	}

	auditWriter := audit.NewWriter(grammar.Persister{})
	// SSRF target_blocked never increments consecutive_failures or pauses.
	ssrfFetcher := func(_ context.Context, _, _ string) (int, string, error) {
		return 0, "", fmt.Errorf("wrapped: %w", executors.ErrTargetBlocked)
	}
	out := upstream.PollOneSource(ctx, pool, auditWriter, getSource(), ssrfFetcher)
	if !out.FailedOpen || out.Parse.Reason != "target_blocked" || getSource().ConsecutiveFailures != 0 {
		t.Fatalf("SSRF block must fail open with 0 consecutive_failures: %+v row=%+v", out, getSource())
	}

	// Cancelled context never mutates DB or increments consecutive_failures.
	cancelledCtx, cancel := context.WithCancel(ctx)
	cancel()
	unreachableFetcher := func(_ context.Context, _, _ string) (int, string, error) {
		return 0, "", errors.New("dial tcp: connection refused")
	}
	_ = upstream.PollOneSource(cancelledCtx, pool, auditWriter, getSource(), unreachableFetcher)
	if getSource().ConsecutiveFailures != 0 {
		t.Fatalf("cancelled ctx must not increment consecutive_failures: %d", getSource().ConsecutiveFailures)
	}

	// Failures 1 and 2 (< threshold=3) increment counter but do NOT pause or mark degraded.
	for want := int32(1); want <= 2; want++ {
		out = upstream.PollOneSource(ctx, pool, auditWriter, getSource(), unreachableFetcher)
		row := getSource()
		if row.ConsecutiveFailures != want || row.LastDegraded || len(out.PausedWorkflowIDs) != 0 {
			t.Fatalf("failure %d must not pause yet: out=%+v row=%+v", want, out, row)
		}
		if status, _ := workflowStatus(t, h.org, wfID); status != "active" {
			t.Fatalf("workflow paused before threshold: %s", status)
		}
	}

	// Failure 3 reaches threshold → marks degraded with closed reason "unreachable" and pauses workflow.
	out = upstream.PollOneSource(ctx, pool, auditWriter, getSource(), unreachableFetcher)
	row := getSource()
	if row.ConsecutiveFailures != 3 || !row.LastDegraded || row.LastStatus.String != "major_outage" || row.LastErrorReason.String != "unreachable" {
		t.Fatalf("failure 3 state mismatch: out=%+v row=%+v", out, row)
	}
	if len(out.PausedWorkflowIDs) != 1 {
		t.Fatalf("failure 3 must pause workflow: %+v", out)
	}
	if status, _ := workflowStatus(t, h.org, wfID); status != "paused_upstream_degraded" {
		t.Fatalf("expected paused after failure 3: %s", status)
	}

	// 2xx recovery resets consecutive_failures=0, clears last_error_reason, and resumes workflow.
	okFetcher := func(_ context.Context, _, _ string) (int, string, error) {
		return http.StatusOK, "", nil
	}
	out = upstream.PollOneSource(ctx, pool, auditWriter, getSource(), okFetcher)
	row = getSource()
	if row.ConsecutiveFailures != 0 || row.LastDegraded || row.LastErrorReason.Valid || len(out.ResumedWorkflowIDs) != 1 {
		t.Fatalf("2xx recovery mismatch: out=%+v row=%+v", out, row)
	}
	if status, _ := workflowStatus(t, h.org, wfID); status != "active" {
		t.Fatalf("workflow must be active after 2xx recovery: %s", status)
	}
}
