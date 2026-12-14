//go:build integration

package httpapi

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/aibudget"
)

// Bounded usage reporting + the composite budget (workflow
// override bites before the org default) + the per-workflow budget write.

func seedUsage(t *testing.T, org, workflowID, model string, quantity int, costUsd float64, mode string) {
	t.Helper()
	pool := testPool(t)
	metadata := fmt.Sprintf(`{"provider":"anthropic","model":%q,"mode":%q,"costUsd":%v,"latencyMs":120,"workflowId":%q}`,
		model, mode, costUsd, workflowID)
	if _, err := pool.Exec(context.Background(),
		`INSERT INTO usage_events (id, org_id, metric, quantity, metadata)
		 VALUES ($1, $2, 'llm.completion', $3, $4::jsonb)`,
		fmt.Sprintf("ue-%d-%d", time.Now().UnixNano(), quantity), org, quantity, metadata); err != nil {
		t.Fatalf("seed usage: %v", err)
	}
}

func TestBillingUsageSurfaces(t *testing.T) {
	h := newAPIHarness(t)
	seedUsage(t, h.org, "wf-bill-a", "claude-haiku-4-5", 100, 0.5, "ai")
	seedUsage(t, h.org, "wf-bill-a", "claude-haiku-4-5", 40, 0.2, "fallback")
	seedUsage(t, h.org, "wf-bill-b", "claude-haiku-4-5", 60, 0.3, "ai")

	// Flat summary (back-compat shape): Record<metric, quantity>.
	flat := h.call("GET", "/billing/usage", nil, "")
	if flat.status != 200 || flat.body["llm.completion"] != float64(200) {
		t.Fatalf("summary: %d %+v", flat.status, flat.body)
	}

	// Dimensional breakdown: buckets keyed dim=value|…, fallback counted,
	// cost summed, latency aggregated, exact eventCount and truncation flag.
	broken := h.call("GET", "/billing/usage?breakdown=workflow,mode", nil, "")
	if broken.status != 200 || broken.body["windowDays"] != float64(30) ||
		broken.body["eventCount"] != float64(3) || broken.body["truncated"] != false {
		t.Fatalf("breakdown envelope: %d %+v", broken.status, broken.body)
	}
	buckets := broken.body["breakdown"].([]any)
	if len(buckets) != 3 {
		t.Fatalf("expected 3 buckets, got %d: %+v", len(buckets), buckets)
	}
	// Highest-cost group comes first deterministically.
	if first := buckets[0].(map[string]any); first["workflow"] != "wf-bill-a" || first["mode"] != "ai" {
		t.Fatalf("expected highest-cost bucket first, got %+v", first)
	}
	var sawFallback bool
	for _, raw := range buckets {
		bucket := raw.(map[string]any)
		if bucket["workflow"] == "wf-bill-a" && bucket["mode"] == "fallback" {
			sawFallback = true
			if bucket["quantity"] != float64(40) || bucket["fallbackCount"] != float64(1) || bucket["costUsd"] != 0.2 {
				t.Fatalf("fallback bucket: %+v", bucket)
			}
			if bucket["latency"].(map[string]any)["p50Ms"] != float64(120) {
				t.Fatalf("latency: %+v", bucket["latency"])
			}
		}
	}
	if !sawFallback {
		t.Fatalf("missing wf-bill-a fallback bucket: %+v", buckets)
	}

	// Unknown dimension: the contract's stable error code.
	if res := h.call("GET", "/billing/usage?breakdown=color", nil, ""); res.status != 400 {
		t.Fatalf("unknown dimension must 400: %d %+v", res.status, res.body)
	}

	// CSV export: header + truncation header + audit metadata.
	req, _ := http.NewRequest("GET", h.server.URL+"/billing/usage/export?breakdown=workflow", nil)
	req.Header.Set("x-org-id", h.org)
	req.Header.Set("x-user-id", "api-tester")
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("export: %v", err)
	}
	defer res.Body.Close()
	raw, _ := io.ReadAll(res.Body)
	csv := string(raw)
	if res.StatusCode != 200 || !strings.HasPrefix(csv, "workflow,quantity,callCount") {
		t.Fatalf("csv shape: %d %q", res.StatusCode, csv[:min(80, len(csv))])
	}
	if !strings.Contains(res.Header.Get("Content-Disposition"), "janusly-usage-") {
		t.Fatalf("attachment header: %q", res.Header.Get("Content-Disposition"))
	}
	if got := res.Header.Get("X-Janusly-Truncated"); got != "false" {
		t.Fatalf("X-Janusly-Truncated: got %q want false", got)
	}
	var auditMetaRaw []byte
	if err := testPool(t).QueryRow(context.Background(), `SELECT metadata FROM audit_logs
		WHERE org_id = $1 AND action = 'billing.usage.exported'
		ORDER BY created_at DESC LIMIT 1`, h.org).Scan(&auditMetaRaw); err != nil {
		t.Fatalf("export must audit: %v", err)
	}
	var auditMeta map[string]any
	if err := json.Unmarshal(auditMetaRaw, &auditMeta); err != nil {
		t.Fatalf("unmarshal audit metadata: %v", err)
	}
	if auditMeta["rowCount"] != float64(2) || auditMeta["eventCount"] != float64(3) || auditMeta["truncated"] != false {
		t.Fatalf("unexpected export audit metadata: %+v", auditMeta)
	}
}

func TestBillingUsageSQLAggregationAndTruncation(t *testing.T) {
	ctx := context.Background()
	pool := testPool(t)

	fetchCSV := func(h *apiHarness, query string) (int, http.Header, []byte) {
		t.Helper()
		req, err := http.NewRequest("GET", h.server.URL+"/billing/usage/export"+query, nil)
		if err != nil {
			t.Fatalf("build request: %v", err)
		}
		req.Header.Set("x-org-id", h.org)
		req.Header.Set("x-user-id", "api-tester")
		res, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatalf("export: %v", err)
		}
		defer res.Body.Close()
		body, err := io.ReadAll(res.Body)
		if err != nil {
			t.Fatalf("read csv: %v", err)
		}
		return res.StatusCode, res.Header, body
	}

	t.Run("aggregates over 10001+ events accurately without truncation under group cap", func(t *testing.T) {
		h := newAPIHarness(t)
		const bulkCount = 10001
		// 10,001 llm.completion events: 10,000 for wf-bulk-a + 1 for wf-bulk-b.
		if _, err := pool.Exec(ctx, `
			INSERT INTO usage_events (id, org_id, metric, quantity, metadata, created_at)
			SELECT $1 || '-bulk-' || i, $1, 'llm.completion', 3,
				'{"provider":"anthropic","model":"claude-haiku-4-5","mode":"ai","costUsd":0.01,"latencyMs":100,"workflowId":"wf-bulk-a"}'::jsonb,
				now() - interval '1 hour'
			FROM generate_series(1, 10000) AS i`, h.org); err != nil {
			t.Fatalf("bulk insert: %v", err)
		}
		if _, err := pool.Exec(ctx, `
			INSERT INTO usage_events (id, org_id, metric, quantity, metadata, created_at)
			VALUES
				($1 || '-extra-1', $1, 'llm.completion', 7,
				 '{"provider":"anthropic","model":"claude-sonnet-4-6","mode":"fallback","costUsd":0.5,"latencyMs":250,"workflowId":"wf-bulk-b"}'::jsonb,
				 now() - interval '30 minutes'),
				($1 || '-extra-2', $1, 'email.sent', 2,
				 '{"costUsd":"not-a-number","latencyMs":"bad","workflowId":"wf-nocost"}'::jsonb,
				 now() - interval '15 minutes')`, h.org); err != nil {
			t.Fatalf("insert extra events: %v", err)
		}

		// Flat summary covers all 10,002 events.
		flat := h.call("GET", "/billing/usage", nil, "")
		if flat.status != 200 || flat.body["llm.completion"] != float64(30007) || flat.body["email.sent"] != float64(2) {
			t.Fatalf("flat summary over >10k events: %d %+v", flat.status, flat.body)
		}

		// Breakdown returns exact summary, exact eventCount, truncated=false, and deterministic group order.
		res := h.call("GET", "/billing/usage?breakdown=workflow", nil, "")
		if res.status != 200 {
			t.Fatalf("breakdown: %d %+v", res.status, res.body)
		}
		summary := res.body["summary"].(map[string]any)
		if summary["llm.completion"] != float64(30007) || summary["email.sent"] != float64(2) {
			t.Fatalf("breakdown summary: %+v", summary)
		}
		if res.body["eventCount"] != float64(bulkCount+1) || res.body["truncated"] != false {
			t.Fatalf("eventCount/truncated: %+v", res.body)
		}
		buckets := res.body["breakdown"].([]any)
		if len(buckets) != 3 {
			t.Fatalf("expected 3 buckets, got %d", len(buckets))
		}
		first := buckets[0].(map[string]any)
		if first["workflow"] != "wf-bulk-a" || first["callCount"] != float64(10000) || first["quantity"] != float64(30000) ||
			math.Abs(first["costUsd"].(float64)-100.0) > 1e-9 {
			t.Fatalf("first bucket: %+v", first)
		}
		third := buckets[2].(map[string]any)
		if third["workflow"] != "wf-nocost" || third["costUsd"] != nil {
			t.Fatalf("unpriced bucket must sort last with nil cost: %+v", third)
		}
		lat := third["latency"].(map[string]any)
		if lat["p50Ms"] != nil || lat["p95Ms"] != nil || lat["avgMs"] != nil {
			t.Fatalf("non-numeric latency must stay nil: %+v", lat)
		}

		// Two consecutive CSV exports must be byte-for-byte identical.
		s1, h1, b1 := fetchCSV(h, "?breakdown=workflow")
		s2, h2, b2 := fetchCSV(h, "?breakdown=workflow")
		if s1 != 200 || s2 != 200 || h1.Get("X-Janusly-Truncated") != "false" || h2.Get("X-Janusly-Truncated") != "false" {
			t.Fatalf("csv headers: %d/%d %q/%q", s1, s2, h1.Get("X-Janusly-Truncated"), h2.Get("X-Janusly-Truncated"))
		}
		if !bytes.Equal(b1, b2) {
			t.Fatalf("consecutive CSV exports differed:\n---1---\n%s\n---2---\n%s", b1, b2)
		}
		var auditMetaRaw []byte
		if err := pool.QueryRow(ctx, `SELECT metadata FROM audit_logs
			WHERE org_id = $1 AND action = 'billing.usage.exported'
			ORDER BY created_at DESC LIMIT 1`, h.org).Scan(&auditMetaRaw); err != nil {
			t.Fatalf("audit lookup: %v", err)
		}
		var auditMeta map[string]any
		if err := json.Unmarshal(auditMetaRaw, &auditMeta); err != nil {
			t.Fatalf("unmarshal audit: %v", err)
		}
		if auditMeta["eventCount"] != float64(bulkCount+1) || auditMeta["truncated"] != false || auditMeta["rowCount"] != float64(3) {
			t.Fatalf("audit metadata: %+v", auditMeta)
		}
	})

	t.Run("caps the page breakdown but exports every group", func(t *testing.T) {
		h := newAPIHarness(t)
		totalGroups := usageBreakdownGroupCap + 5
		if _, err := pool.Exec(ctx, `
			INSERT INTO usage_events (id, org_id, metric, quantity, metadata, created_at)
			SELECT $1 || '-grp-' || i, $1, 'llm.completion', i,
				jsonb_build_object(
					'provider', 'anthropic',
					'model', 'claude-haiku-4-5',
					'workflowId', 'wf-' || lpad(i::text, 4, '0'),
					'costUsd', round((i * 0.01)::numeric, 2),
					'latencyMs', i * 10
				),
				now() - interval '1 hour'
			FROM generate_series(1, $2::int) AS i`, h.org, totalGroups); err != nil {
			t.Fatalf("insert group cap rows: %v", err)
		}

		res := h.call("GET", "/billing/usage?breakdown=workflow", nil, "")
		if res.status != 200 {
			t.Fatalf("breakdown: %d %+v", res.status, res.body)
		}
		wantTotalQty := totalGroups * (totalGroups + 1) / 2
		summary := res.body["summary"].(map[string]any)
		if summary["llm.completion"] != float64(wantTotalQty) {
			t.Fatalf("summary must cover all groups past cap: got %v want %d", summary["llm.completion"], wantTotalQty)
		}
		if res.body["eventCount"] != float64(totalGroups) || res.body["truncated"] != true {
			t.Fatalf("expected truncated=true and eventCount=%d, got %+v", totalGroups, res.body)
		}
		buckets := res.body["breakdown"].([]any)
		if len(buckets) != usageBreakdownGroupCap {
			t.Fatalf("expected %d buckets, got %d", usageBreakdownGroupCap, len(buckets))
		}
		wantFirst := fmt.Sprintf("wf-%04d", totalGroups)
		wantLast := fmt.Sprintf("wf-%04d", totalGroups-usageBreakdownGroupCap+1)
		if buckets[0].(map[string]any)["workflow"] != wantFirst ||
			buckets[len(buckets)-1].(map[string]any)["workflow"] != wantLast {
			t.Fatalf("deterministic ordering violated: first=%v last=%v want %s..%s",
				buckets[0].(map[string]any)["workflow"], buckets[len(buckets)-1].(map[string]any)["workflow"], wantFirst, wantLast)
		}

		// The export holds the groups the page leaves out and stays byte-identical across retries.
		s1, h1, b1 := fetchCSV(h, "?breakdown=workflow")
		s2, h2, b2 := fetchCSV(h, "?breakdown=workflow")
		if s1 != 200 || s2 != 200 || h1.Get("X-Janusly-Truncated") != "false" || h2.Get("X-Janusly-Truncated") != "false" {
			t.Fatalf("expected X-Janusly-Truncated=false: %d/%d %q/%q", s1, s2, h1.Get("X-Janusly-Truncated"), h2.Get("X-Janusly-Truncated"))
		}
		if !bytes.Equal(b1, b2) {
			t.Fatalf("CSV exports differed across consecutive calls")
		}
		// Header + one row per group (+ trailing CRLF).
		csvLines := strings.Split(strings.TrimSuffix(string(b1), "\r\n"), "\r\n")
		if len(csvLines) != totalGroups+1 {
			t.Fatalf("expected %d CSV lines, got %d", totalGroups+1, len(csvLines))
		}
		// Verify rendered CSV cell values for the top row (wf-1005: qty=1005, calls=1, fallback=0, cost=10.05).
		wantTopRow := fmt.Sprintf("%s,%d,1,0,%.2f,%d,%d,%d", wantFirst, totalGroups, float64(totalGroups)*0.01, totalGroups*10, totalGroups*10, totalGroups*10)
		if csvLines[1] != wantTopRow {
			t.Fatalf("top CSV row mismatch:\n got: %s\nwant: %s", csvLines[1], wantTopRow)
		}
		var auditMetaRaw []byte
		if err := pool.QueryRow(ctx, `SELECT metadata FROM audit_logs
			WHERE org_id = $1 AND action = 'billing.usage.exported'
			ORDER BY created_at DESC LIMIT 1`, h.org).Scan(&auditMetaRaw); err != nil {
			t.Fatalf("audit lookup: %v", err)
		}
		var auditMeta map[string]any
		if err := json.Unmarshal(auditMetaRaw, &auditMeta); err != nil {
			t.Fatalf("unmarshal audit: %v", err)
		}
		if auditMeta["eventCount"] != float64(totalGroups) || auditMeta["truncated"] != false ||
			auditMeta["rowCount"] != float64(totalGroups) {
			t.Fatalf("export audit metadata: %+v", auditMeta)
		}
	})

	t.Run("flags an export past its own cap in the header and the audit", func(t *testing.T) {
		h := newAPIHarness(t)
		if _, err := pool.Exec(ctx, `
			INSERT INTO usage_events (id, org_id, metric, quantity, metadata, created_at)
			SELECT $1 || '-export-' || i, $1, 'llm.completion', 1, jsonb_build_object('workflowId', 'wf-' || i),
				now() - interval '1 hour'
			FROM generate_series(1, $2::int) AS i`, h.org, usageExportGroupCap+1); err != nil {
			t.Fatalf("insert export rows: %v", err)
		}
		status, header, body := fetchCSV(h, "?breakdown=workflow")
		if status != 200 || header.Get("X-Janusly-Truncated") != "true" || bytes.Count(body, []byte("\r\n")) != usageExportGroupCap+1 {
			t.Fatalf("export past the cap: %d truncated=%q lines=%d", status, header.Get("X-Janusly-Truncated"), bytes.Count(body, []byte("\r\n")))
		}
		var truncated bool
		var rowCount, eventCount int
		if err := pool.QueryRow(ctx, `SELECT (metadata->>'truncated')::bool, (metadata->>'rowCount')::int, (metadata->>'eventCount')::int
			FROM audit_logs WHERE org_id = $1 AND action = 'billing.usage.exported'`, h.org).Scan(&truncated, &rowCount, &eventCount); err != nil {
			t.Fatalf("audit lookup: %v", err)
		}
		if !truncated || rowCount != usageExportGroupCap || eventCount != usageExportGroupCap+1 {
			t.Fatalf("audit: truncated=%v rows=%d events=%d", truncated, rowCount, eventCount)
		}
	})

	t.Run("handles extreme jsonb numbers, formula-escaped CSV cells, exact cap boundary, and late-UTC day buckets", func(t *testing.T) {
		h := newAPIHarness(t)
		lateUTC := time.Now().UTC().Truncate(24 * time.Hour).Add(-30 * time.Minute) // 23:30:00Z previous UTC day
		if _, err := pool.Exec(ctx, `
			INSERT INTO usage_events (id, org_id, metric, quantity, metadata, created_at)
			VALUES
				($1 || '-overflow', $1, 'llm.completion', 5, '{"workflowId":"wf-extreme","costUsd":1e400,"latencyMs":1e400}'::jsonb, $2::timestamptz),
				($1 || '-underflow', $1, 'llm.completion', 7, '{"workflowId":"wf-subnormal","costUsd":1e-400,"latencyMs":1e-400}'::jsonb, $2::timestamptz),
				($1 || '-formula', $1, 'llm.completion', 9, '{"workflowId":"=HYPERLINK(\"http://evil\")","costUsd":1.5,"latencyMs":42}'::jsonb, $2::timestamptz)`,
			h.org, lateUTC); err != nil {
			t.Fatalf("insert edge rows: %v", err)
		}
		res := h.call("GET", "/billing/usage?breakdown=workflow,day", nil, "")
		if res.status != 200 || res.body["truncated"] != false || res.body["eventCount"] != float64(3) {
			t.Fatalf("edge breakdown failed: %d %+v", res.status, res.body)
		}
		status, hdr, csvBody := fetchCSV(h, "?breakdown=workflow,day")
		if status != 200 || hdr.Get("X-Janusly-Truncated") != "false" {
			t.Fatalf("edge CSV export failed: %d truncated=%q", status, hdr.Get("X-Janusly-Truncated"))
		}
		csvText := string(csvBody)
		if !strings.Contains(csvText, `"'=HYPERLINK(""http://evil"")",`+lateUTC.Format("2006-01-02")+`,9,1,0,1.5,42,42,42`) {
			t.Fatalf("expected formula-escaped CSV row with late-UTC day, got:\n%s", csvText)
		}
		if !strings.Contains(csvText, "wf-extreme,"+lateUTC.Format("2006-01-02")+",5,1,0,,,,") {
			t.Fatalf("expected overflow jsonb row to degrade to empty cost/latency cells, got:\n%s", csvText)
		}
	})

	t.Run("exact group cap is not truncated", func(t *testing.T) {
		h := newAPIHarness(t)
		if _, err := pool.Exec(ctx, `
			INSERT INTO usage_events (id, org_id, metric, quantity, metadata, created_at)
			SELECT $1 || '-exact-' || i, $1, 'llm.completion', 1,
				jsonb_build_object('workflowId', 'wf-' || lpad(i::text, 4, '0')),
				now() - interval '1 hour'
			FROM generate_series(1, $2::int) AS i`, h.org, usageBreakdownGroupCap); err != nil {
			t.Fatalf("insert exact cap rows: %v", err)
		}
		res := h.call("GET", "/billing/usage?breakdown=workflow", nil, "")
		if res.status != 200 || res.body["truncated"] != false || len(res.body["breakdown"].([]any)) != usageBreakdownGroupCap {
			t.Fatalf("exact cap must not truncate: status=%d truncated=%v len=%d",
				res.status, res.body["truncated"], len(res.body["breakdown"].([]any)))
		}
	})

	t.Run("computes discrete latency percentiles and UTC day buckets in SQL", func(t *testing.T) {
		h := newAPIHarness(t)
		day := time.Now().UTC().Truncate(24 * time.Hour)
		if _, err := pool.Exec(ctx, `
			INSERT INTO usage_events (id, org_id, metric, quantity, metadata, created_at)
			SELECT $1 || '-lat-' || i, $1, 'llm.completion', 10,
				jsonb_build_object('provider', 'anthropic', 'nodeId', 'n1', 'latencyMs', i * 10),
				$2::timestamptz
			FROM generate_series(1, 20) AS i`, h.org, day); err != nil {
			t.Fatalf("insert latency rows: %v", err)
		}
		res := h.call("GET", "/billing/usage?breakdown=day,node", nil, "")
		if res.status != 200 {
			t.Fatalf("breakdown: %d %+v", res.status, res.body)
		}
		buckets := res.body["breakdown"].([]any)
		if len(buckets) != 1 {
			t.Fatalf("expected 1 bucket, got %d: %+v", len(buckets), buckets)
		}
		b := buckets[0].(map[string]any)
		if b["day"] != day.Format("2006-01-02") || b["node"] != "n1" {
			t.Fatalf("day/node bucket: %+v", b)
		}
		lat := b["latency"].(map[string]any)
		if lat["p50Ms"] != float64(100) || lat["p95Ms"] != float64(190) || lat["avgMs"] != float64(105) {
			t.Fatalf("latency percentiles: %+v", lat)
		}
	})
}

func TestWorkflowBudgetCompositeGate(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	suffix := fmt.Sprint(time.Now().UnixNano())
	workflowID := "wf-budget-" + suffix

	// A saved workflow to own the budget.
	saved := h.call("POST", "/workflows/save", map[string]any{
		"id": workflowID, "name": "Budgeted", "dslVersion": "1.0",
		"nodes": []any{map[string]any{"id": "a", "type": "noop", "config": map[string]any{}}},
		"edges": []any{},
	}, "")
	if saved.status != 200 {
		t.Fatalf("save: %d %+v", saved.status, saved.body)
	}

	// Validation ladder + tenancy.
	if res := h.call("POST", "/workflows/"+workflowID+"/budget", map[string]any{}, ""); res.status != 400 {
		t.Fatalf("missing monthlyUsd must 400: %d", res.status)
	}
	if res := h.call("POST", "/workflows/"+workflowID+"/budget", map[string]any{
		"monthlyUsd": 10, "warnPercent": 12.5,
	}, ""); res.status != 400 {
		t.Fatalf("fractional warnPercent must 400: %d", res.status)
	}
	if res := h.call("POST", "/workflows/"+workflowID+"/budget", map[string]any{
		"monthlyUsd": 10, "policy": "explode",
	}, ""); res.status != 400 {
		t.Fatalf("bad policy must 400: %d", res.status)
	}
	if res := h.call("POST", "/workflows/nope/budget", map[string]any{"monthlyUsd": 10}, ""); res.status != 404 {
		t.Fatalf("foreign workflow must 404: %d", res.status)
	}

	// Upsert: response row + audit with before/after.
	created := h.call("POST", "/workflows/"+workflowID+"/budget", map[string]any{
		"monthlyUsd": 1.0, "warnPercent": 50, "policy": "block",
	}, "")
	if created.status != 200 || created.body["workflowId"] != workflowID || created.body["policy"] != "block" {
		t.Fatalf("upsert: %d %+v", created.status, created.body)
	}
	var audited int
	_ = pool.QueryRow(context.Background(), `SELECT count(*) FROM audit_logs
		WHERE org_id = $1 AND action = 'billing.budget.configured'`, h.org).Scan(&audited)
	if audited != 1 {
		t.Fatalf("budget write must audit, got %d", audited)
	}

	// Spend past the WORKFLOW limit while the ORG stays unlimited: the
	// override bites first — blocked at workflow scope.
	seedUsage(t, h.org, workflowID, "claude-haiku-4-5", 500, 2.0, "ai")
	envelope := h.call("GET", "/billing/budget?workflowId="+workflowID, nil, "")
	if envelope.status != 200 || envelope.body["allowed"] != false ||
		envelope.body["resolvedScope"] != "workflow" || envelope.body["exceededAt"] != "workflow" {
		t.Fatalf("workflow budget must bite before org: %+v", envelope.body)
	}
	// The org-scope read stays open (no org budget configured).
	orgEnvelope := h.call("GET", "/billing/budget", nil, "")
	if orgEnvelope.status != 200 || orgEnvelope.body["allowed"] != true {
		t.Fatalf("org scope must stay open: %+v", orgEnvelope.body)
	}
	// Direct composite check (the dispatcher's gate).
	if result := aibudget.CheckScoped(context.Background(), pool, h.org, workflowID); result.Allowed {
		t.Fatalf("CheckScoped must block: %+v", result)
	}
	// A second upsert relaxes it and the gate follows.
	if res := h.call("POST", "/workflows/"+workflowID+"/budget", map[string]any{
		"monthlyUsd": 100.0, "policy": "block",
	}, ""); res.status != 200 {
		t.Fatalf("relax: %d", res.status)
	}
	if result := aibudget.CheckScoped(context.Background(), pool, h.org, workflowID); !result.Allowed {
		t.Fatalf("relaxed budget must allow: %+v", result)
	}
}
