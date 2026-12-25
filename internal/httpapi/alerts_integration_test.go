//go:build integration

package httpapi

import (
	"cmp"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/http/httptrace"
	"sync/atomic"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/engine"
)

// The alerting pipeline end to end: policy CRUD with 422/409 contracts,
// the dlq.entry_created producer firing through the SSRF-guarded webhook
// channel, honest per-channel results, cooldown dedupe, the parameter
// filter, the recovery_item.created producer, and disable/delete.
func TestAlertingPipeline(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	suffix := fmt.Sprint(time.Now().UnixNano())

	var webhookHits atomic.Int64
	deliveryGate, releaseDelivery := context.WithCancel(t.Context())
	receiver := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if webhookHits.Add(1) == 1 {
			<-deliveryGate.Done()
		}
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer receiver.Close()
	defer releaseDelivery()
	broken := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusInternalServerError)
	}))
	defer broken.Close()

	// 422 with the structured error list; then a valid create; then 409.
	res := h.call("POST", "/alerts/policies", map[string]any{
		"name": "bad", "trigger": "nope", "channels": []any{},
	}, "")
	if res.status != 422 || res.body["code"] != "alert_policy_invalid" {
		t.Fatalf("invalid policy: %d %+v", res.status, res.body)
	}
	res = h.call("POST", "/alerts/policies", map[string]any{
		"name": "dlq-alert", "trigger": "dlq.entry_created",
		"channels": []any{
			map[string]any{"type": "webhook", "params": map[string]any{"url": receiver.URL}},
			map[string]any{"type": "slack", "params": map[string]any{"credential": "not-created-yet"}},
		},
		"cooldownSeconds": 60,
	}, "")
	if res.status != 200 {
		t.Fatalf("create policy: %d %+v", res.status, res.body)
	}
	policyID := res.body["policy"].(map[string]any)["id"].(string)
	if res = h.call("POST", "/alerts/policies", map[string]any{
		"name": "dlq-alert", "trigger": "dlq.entry_created",
		"channels": []any{map[string]any{"type": "webhook", "params": map[string]any{"url": receiver.URL}}},
	}, ""); res.status != 409 {
		t.Fatalf("duplicate name must 409: %d", res.status)
	}
	// A second policy whose signature pattern can never match.
	res = h.call("POST", "/alerts/policies", map[string]any{
		"name": "never-matches", "trigger": "dlq.entry_created",
		"parameters": map[string]any{"errorSignaturePattern": "zz-no-such-signature-zz"},
		"channels":   []any{map[string]any{"type": "webhook", "params": map[string]any{"url": receiver.URL}}},
	}, "")
	if res.status != 200 {
		t.Fatalf("pattern policy: %d %+v", res.status, res.body)
	}

	workflowDoc := func(id string) map[string]any {
		return map[string]any{
			"id": id, "name": "Alerts", "dslVersion": "1.0",
			"nodes": []any{map[string]any{"id": "call", "type": "http", "config": map[string]any{
				"url": broken.URL, "timeoutMs": 500,
			}}},
			"edges": []any{},
		}
	}
	runFailing := func(wfID string) string {
		res := h.call("POST", "/v1/start", map[string]any{"workflow": workflowDoc(wfID)}, "")
		runID := extractRunID(t, res)
		h.waitRun(runID, "failed")
		return runID
	}
	waitFor := func(what string, check func() bool) {
		deadline := time.Now().Add(10 * time.Second)
		for !check() {
			if time.Now().After(deadline) {
				t.Fatalf("timed out waiting for %s", what)
			}
			time.Sleep(50 * time.Millisecond)
		}
	}
	dispatchCount := func() int {
		res := h.call("GET", "/alerts/recent", nil, "")
		return len(res.body["dispatches"].([]any))
	}

	// Producer 1: the dead letter fires the matching policy only; the
	// webhook delivers for real, the slack channel records the honest miss.
	runID := runFailing("wf-alert-a-" + suffix)
	waitFor("first dispatch", func() bool { return dispatchCount() == 1 && webhookHits.Load() >= 1 })
	// The dedupe claim is visible before delivery settles. Hold the first
	// response to exercise that gap independently of scheduler timing.
	res = h.call("GET", "/alerts/recent", nil, "")
	pending := res.body["dispatches"].([]any)[0].(map[string]any)
	if pending["outcome"] != "failed" || len(pending["channelResults"].([]any)) != 0 {
		t.Fatalf("unsettled dispatch must retain its fail-safe claim: %+v", pending)
	}
	releaseDelivery()
	waitFor("settled first dispatch", func() bool {
		res := h.call("GET", "/alerts/recent", nil, "")
		dispatches := res.body["dispatches"].([]any)
		if len(dispatches) != 1 {
			return false
		}
		dispatch := dispatches[0].(map[string]any)
		return dispatch["outcome"] == "delivered" && len(dispatch["channelResults"].([]any)) == 2
	})
	res = h.call("GET", "/alerts/recent", nil, "")
	dispatch := res.body["dispatches"].([]any)[0].(map[string]any)
	if dispatch["policyId"] != policyID || dispatch["outcome"] != "delivered" ||
		dispatch["policyName"] != "dlq-alert" || dispatch["trigger"] != "dlq.entry_created" {
		t.Fatalf("dispatch: %+v", dispatch)
	}
	results := dispatch["channelResults"].([]any)
	if results[0].(map[string]any)["status"] != "delivered" ||
		results[1].(map[string]any)["error"] != "credential_not_found" {
		t.Fatalf("channel results: %+v", results)
	}

	// Cooldown: the same workflow+node dedupe key inside 60s suppresses.
	_ = runFailing("wf-alert-a-" + suffix)
	time.Sleep(300 * time.Millisecond)
	if dispatchCount() != 1 {
		t.Fatalf("cooldown must suppress the repeat dispatch")
	}
	// A different workflow = a different dedupe key → fires again.
	_ = runFailing("wf-alert-b-" + suffix)
	waitFor("second dispatch", func() bool { return dispatchCount() == 2 })

	// Producer 2: the redrive-opened incident fires recovery_item.created
	// when the severity filter matches.
	res = h.call("POST", "/alerts/policies", map[string]any{
		"name": "p3-items", "trigger": "recovery_item.created",
		"parameters": map[string]any{"severities": []any{"p3"}},
		"channels":   []any{map[string]any{"type": "webhook", "params": map[string]any{"url": receiver.URL}}},
	}, "")
	if res.status != 200 {
		t.Fatalf("item policy: %d %+v", res.status, res.body)
	}
	var dlqID string
	_ = pool.QueryRow(ctx, `SELECT id FROM dead_letters WHERE run_id = $1`, runID).Scan(&dlqID)
	if res = h.call("POST", "/dlq/replay", map[string]any{"deadLetterId": dlqID}, ""); res.status != 200 {
		t.Fatalf("replay: %d", res.status)
	}
	waitFor("item dispatch", func() bool { return dispatchCount() == 3 })

	// Disable stops future fires; delete removes; a second delete is 404.
	if res = h.call("POST", "/alerts/policies/"+policyID, map[string]any{"enabled": false}, ""); res.status != 200 ||
		res.body["policy"].(map[string]any)["enabled"] != false {
		t.Fatalf("disable: %d %+v", res.status, res.body)
	}
	_ = runFailing("wf-alert-c-" + suffix)
	time.Sleep(300 * time.Millisecond)
	if dispatchCount() != 3 {
		t.Fatalf("disabled policy must not fire")
	}
	if res = h.call("DELETE", "/alerts/policies/"+policyID, nil, ""); res.status != 200 {
		t.Fatalf("delete: %d", res.status)
	}
	if res = h.call("DELETE", "/alerts/policies/"+policyID, nil, ""); res.status != 404 {
		t.Fatalf("double delete must 404: %d", res.status)
	}
}

func TestAlertPolicyRejectsSettingsThatCannotWork(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	slack := map[string]any{"type": "slack", "params": map[string]any{"credential": "ops"}}
	type refusal struct {
		trigger string
		channel map[string]any
		path    string
	}
	refusals := []refusal{
		{"dlq.entry_created", map[string]any{"type": "slack", "params": map[string]any{"channel": "#ops"}}, "channels"},
		{"dlq.entry_created", map[string]any{"type": "slack", "params": map[string]any{"credential": "  "}}, "channels"},
		{"dlq.entry_created", map[string]any{"type": "email", "params": map[string]any{"to": "ops@example.com"}}, "channels"},
		{"dlq.entry_created", map[string]any{"type": "github", "params": map[string]any{"owner": "o", "repo": "r"}}, "channels"},
	}
	for _, trigger := range []string{
		"failure_cluster.threshold", "budget.blocked", "limiter.degraded", "workflow.slo_breach",
		"recovery_item.sla_breached", "workflow.schedule_anomaly", "credential.expiring",
	} {
		refusals = append(refusals, refusal{trigger, slack, "trigger"})
	}
	for _, tc := range refusals {
		res := h.call("POST", "/alerts/policies", map[string]any{
			"name": "refused", "trigger": tc.trigger, "channels": []any{tc.channel}, "enabled": false,
		}, "")
		params, _ := res.body["params"].(map[string]any)
		problems, _ := params["errors"].([]any)
		if res.status != 422 || len(problems) != 1 || problems[0].(map[string]any)["path"] != tc.path {
			t.Errorf("%s with %v: %d %+v", tc.trigger, tc.channel, res.status, res.body)
		}
	}
}

// Policies saved before a trigger or destination was refused stay listed and
// manageable; only turning one back on is refused.
func TestSavedUnsupportedAlertPolicyStaysManageable(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	seed := func(id, trigger, channels string, enabled bool) {
		if _, err := pool.Exec(t.Context(), `INSERT INTO alert_policies
			(id, org_id, name, trigger, parameters, channels, cooldown_seconds, enabled)
			VALUES ($1, $2, $1, $3, '{"warnDays":14}'::jsonb, $4::jsonb, 900, $5)`,
			id, h.org, trigger, channels, enabled); err != nil {
			t.Fatal(err)
		}
	}
	const slack = `[{"type":"slack","params":{"credential":"ops"}}]`
	deadTrigger, emailOnly := "dead-trigger-"+h.org, "email-only-"+h.org
	seed(deadTrigger, "credential.expiring", slack, true)
	seed(emailOnly, "dlq.entry_created", `[{"type":"email","params":{"to":"ops@example.com"}}]`, false)

	listed := h.call("GET", "/alerts/policies", nil, "").body["policies"].([]any)
	if len(listed) != 2 {
		t.Fatalf("saved policies must stay listed: %+v", listed)
	}
	for _, policy := range listed {
		if policy.(map[string]any)["supported"] != false {
			t.Fatalf("policy must be marked unsupported: %+v", policy)
		}
	}

	update := func(id string, body map[string]any, want int) {
		t.Helper()
		if res := h.call("POST", "/alerts/policies/"+id, body, ""); res.status != want {
			t.Fatalf("update %v: %d, want %d: %+v", body, res.status, want, res.body)
		}
	}
	update(deadTrigger, map[string]any{"name": "renamed-" + h.org, "enabled": true}, 200)
	update(deadTrigger, map[string]any{"enabled": false}, 200)
	update(deadTrigger, map[string]any{"enabled": true}, 422)
	update(deadTrigger, map[string]any{"enabled": false, "cooldownSeconds": 60}, 200)

	update(emailOnly, map[string]any{"enabled": true}, 422)
	update(emailOnly, map[string]any{"enabled": true, "channels": []any{
		map[string]any{"type": "slack", "params": map[string]any{"credential": "ops"}},
	}}, 200)

	if res := h.call("DELETE", "/alerts/policies/"+deadTrigger, nil, ""); res.status != 200 {
		t.Fatalf("delete: %d", res.status)
	}
}

// Saving, "supported" and the real delivery must agree on every URL.
func TestAlertWebhookURLCheckMatchesDelivery(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "false")
	var lookups atomic.Int64
	ctx := httptrace.WithClientTrace(t.Context(), &httptrace.ClientTrace{
		DNSStart: func(httptrace.DNSStartInfo) { lookups.Add(1) },
	})
	eng := engine.New(pool)
	for url, want := range alertWebhookURLs {
		channels := []any{map[string]any{"type": "webhook", "params": map[string]any{"url": url}}}
		res := h.call("POST", "/alerts/policies", map[string]any{
			"name": "new", "trigger": "dlq.entry_created", "channels": channels, "enabled": false,
		}, "")
		if accepted := res.status == 200; accepted != want || (!accepted && res.status != 422) {
			t.Errorf("%q: save answered %d, want accepted = %v", url, res.status, want)
		}

		// Older versions could save any of them.
		saved, _ := json.Marshal(channels)
		if _, err := pool.Exec(t.Context(), `DELETE FROM alert_policies WHERE org_id = $1`, h.org); err != nil {
			t.Fatal(err)
		}
		if _, err := pool.Exec(t.Context(), `INSERT INTO alert_policies
			(id, org_id, name, trigger, parameters, channels, enabled)
			VALUES ($1, $1, 'saved', 'dlq.entry_created', '{}'::jsonb, $2::jsonb, true)`, h.org, saved); err != nil {
			t.Fatal(err)
		}
		listed := h.call("GET", "/alerts/policies", nil, "").body["policies"].([]any)
		if len(listed) != 1 || listed[0].(map[string]any)["supported"] != want {
			t.Errorf("%q: want supported = %v: %+v", url, want, listed)
		}

		lookups.Store(0)
		eng.DispatchAlert(ctx, h.org, "dlq.entry_created", map[string]any{"dedupeKey": url})
		var code string
		if err := pool.QueryRow(t.Context(), `SELECT channel_results->0->>'error' FROM alert_dispatches
			WHERE org_id = $1 AND dedupe_key = $2`, h.org, cmp.Or(url, "dlq.entry_created")).Scan(&code); err != nil {
			t.Fatalf("%q: %v", url, err)
		}
		wantCode := "delivery_failed"
		if want {
			wantCode = "delivery_unreachable"
		}
		if code != wantCode || (want && lookups.Load() == 0) {
			t.Errorf("%q: delivery recorded %s after %d lookups, want %s", url, code, lookups.Load(), wantCode)
		}
	}
}

func TestRecentAlertsNeverNameAnotherOrganizationsPolicy(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	foreign := "foreign-" + h.org
	if _, err := pool.Exec(t.Context(), `INSERT INTO alert_policies
		(id, org_id, name, trigger, parameters, channels)
		VALUES ($1, $1, 'their policy', 'dlq.entry_created', '{}'::jsonb, '[]'::jsonb)`, foreign); err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Exec(t.Context(), `INSERT INTO alert_dispatches
		(id, org_id, policy_id, dedupe_key, outcome, channel_results, trigger_payload)
		VALUES ($1, $2, $1, 'k', 'failed', '[]'::jsonb, '{}'::jsonb)`, foreign, h.org); err != nil {
		t.Fatal(err)
	}
	dispatches := h.call("GET", "/alerts/recent", nil, "").body["dispatches"].([]any)
	if len(dispatches) != 1 {
		t.Fatalf("dispatches: %+v", dispatches)
	}
	if row := dispatches[0].(map[string]any); row["policyName"] != nil || row["trigger"] != nil {
		t.Fatalf("another organization's policy leaked: %+v", row)
	}
}
