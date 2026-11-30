//go:build integration

package httpapi

import (
	"fmt"
	"net/url"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/store"
)

// The audit-trail reader: keyset pages reassemble the exact trail with no
// repeats or skips (tight-loop writes share milliseconds, so the id
// tie-break is exercised for real), the action PREFIX filter narrows, and
// the wire is the contract's raw {rows, nextCursor, hasMore} page.
func TestAuditTrailKeysetRead(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)

	// Five rows in a tight loop: same-ms collisions are the interesting case.
	seeded := map[string]bool{}
	for i := range 5 {
		action := "org.role.created"
		if i%2 == 1 {
			action = "member.role.updated"
		}
		target := fmt.Sprintf("seed-%d", i)
		actor := &auth.Context{OrgID: h.org, UserID: "api-tester", Mode: auth.ModeDevHeaders, Source: auth.SourceDev}
		(audit.Writer{}).Write(t.Context(), pool, actor, audit.Action(action), audit.Options{
			TargetType: "seed", TargetID: target,
		})
		seeded[target] = true
	}

	// Page through with limit=2: 2+2+1, cursors chaining, no dupes/skips.
	collected := map[string]bool{}
	cursor := ""
	pages := 0
	for {
		path := "/audit?limit=2"
		if cursor != "" {
			path += "&cursor=" + cursor
		}
		res := h.call("GET", path, nil, "")
		if res.status != 200 {
			t.Fatalf("page %d: %d %+v", pages, res.status, res.body)
		}
		rows := res.body["rows"].([]any)
		for _, raw := range rows {
			row := raw.(map[string]any)
			target, _ := row["targetId"].(string)
			if collected[target] {
				t.Fatalf("duplicate row across pages: %s", target)
			}
			collected[target] = true
			if row["metadata"].(map[string]any)["actor"] == nil {
				t.Fatalf("row must surface the persisted metadata: %+v", row)
			}
		}
		pages++
		if res.body["hasMore"] != true {
			break
		}
		next, _ := res.body["nextCursor"].(string)
		if next == "" {
			t.Fatalf("hasMore without cursor: %+v", res.body)
		}
		cursor = next
		if pages > 5 {
			t.Fatal("cursor never exhausted")
		}
	}
	if pages != 3 || len(collected) != 5 {
		t.Fatalf("want 5 rows across 3 pages, got %d across %d", len(collected), pages)
	}
	for target := range seeded {
		if !collected[target] {
			t.Fatalf("keyset skipped %s", target)
		}
	}

	// PREFIX filter: `org.role` matches created rows only.
	filtered := h.call("GET", "/audit?action=org.role", nil, "")
	if rows := filtered.body["rows"].([]any); len(rows) != 3 {
		t.Fatalf("prefix filter: want 3 rows, got %d", len(rows))
	}
	if filtered.body["hasMore"] != false || filtered.body["nextCursor"] != nil {
		t.Fatalf("exhausted trail shape: %+v", filtered.body)
	}

	// The compliance gate is admin: a seeded viewer reads a verbatim 403.
	seedMemberRow(t, pool, h.org, "u-aud-viewer", "v@x.com", "viewer")
	denied := h.callWithHeaders("GET", "/audit", nil, "", map[string]string{"x-user-id": "u-aud-viewer"})
	if denied.status != 403 {
		t.Fatalf("viewer must not read the trail: %d %+v", denied.status, denied.body)
	}
}

// Actor and window filters on both wires, and an actor's 24-hour counts:
// tool calls with allowed writes and refusals for an agent, requests and
// guarded proposals for Janusly AI.
func TestAuditTrailActorWindowAndActivity(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	now := time.Now().UTC().Truncate(time.Millisecond)
	seed := func(userID, action string, ago time.Duration, metadata string) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), `INSERT INTO audit_logs (id, org_id, user_id, action, target_id, metadata, created_at)
			VALUES (gen_random_uuid()::text, $1, $2, $3, $4, $5::jsonb, $6)`,
			h.org, userID, action, fmt.Sprintf("%s-%s", action, ago), metadata, now.Add(-ago)); err != nil {
			t.Fatalf("seed %s: %v", action, err)
		}
	}
	seed("agent:c1", "mcp.tool.invoked", time.Hour, `{"write": true, "allowed": true}`)
	seed("agent:c1", "mcp.tool.invoked", 2*time.Hour, `{"write": false, "allowed": true}`)
	seed("agent:c1", "mcp.tool.invoked", 3*time.Hour, `{"write": true, "allowed": false,
		"refusedBy": {"result": "blocked_by_consent", "key": "mcp.writeConsent"}}`)
	seed("agent:c1", "mcp.tool.invoked", 30*time.Hour, `{"write": true, "allowed": true}`)
	seed("agent:c1", "workflow.saved", time.Hour, `{}`)
	seed("agent:c2", "mcp.tool.invoked", time.Hour, `{"write": false, "allowed": false}`)
	seed("api-tester", "ai.workflow.generated", time.Hour, `{}`)
	// A guarded proposal annotates the generation it guarded.
	seed("api-tester", "ai.workflow.generated", 2*time.Hour, `{}`)
	seed("api-tester", "ai.workflow.proposal_guarded", 2*time.Hour, `{}`)
	seed("api-tester", "ai.generation.candidates_backoff", 2*time.Hour, `{}`)
	seed("api-tester", "ai.run.explained", 26*time.Hour, `{}`)
	seed("api-tester", "org.role.created", time.Hour, `{}`)

	iso := func(d time.Duration) string { return url.QueryEscape(now.Add(-d).Format(time.RFC3339Nano)) }
	count := func(path string) int {
		t.Helper()
		res := h.call("GET", path, nil, "")
		if res.status != 200 {
			t.Fatalf("%s: %d %+v", path, res.status, res.body)
		}
		return len(res.body["rows"].([]any))
	}
	for path, want := range map[string]int{
		"/audit?actor=agent:c1":                                                              5,
		"/audit?actor=agent:c1&since=" + iso(24*time.Hour):                                   4,
		"/audit?actor=agent:c1&until=" + iso(90*time.Minute):                                 3,
		"/audit?actor=agent:c1&since=" + iso(24*time.Hour) + "&until=" + iso(90*time.Minute): 2,
		"/audit?actor=agent:c1&action=workflow.":                                             1,
		"/audit?actor=ai:janusly":                                                            5,
		"/audit?actor=ai:janusly&action=ai.workflow":                                         3,
		"/audit?actor=ai:janusly&action=a":                                                   5,
		"/audit?actor=ai:janusly&action=ai_":                                                 0,
		"/audit?action=ai_":                                                                  0,
		"/audit?action=ai.workflow.":                                                         3,
		"/audit?actor=ai:janusly&action=org":                                                 0,
		"/audit?actor=nobody":                                                                0,
	} {
		if got := count(path); got != want {
			t.Fatalf("%s: want %d rows, got %d", path, want, got)
		}
	}
	// An upper bound below the cursor wins; pages still chain under it.
	first := h.call("GET", "/audit?actor=agent:c1&limit=1&until="+iso(90*time.Minute), nil, "")
	next, _ := first.body["nextCursor"].(string)
	if first.body["hasMore"] != true || next == "" {
		t.Fatalf("bounded first page: %+v", first.body)
	}
	if got := count("/audit?actor=agent:c1&until=" + iso(90*time.Minute) + "&cursor=" + url.QueryEscape(next)); got != 2 {
		t.Fatalf("bounded second page: want 2 rows, got %d", got)
	}
	if bad := h.call("GET", "/audit?since=yesterday", nil, ""); bad.status != 400 || bad.body["code"] != "invalid_input" {
		t.Fatalf("a malformed window must not widen the trail: %d %+v", bad.status, bad.body)
	}

	versioned := h.call("GET", "/v1/audit?actor=agent:c1&since="+iso(24*time.Hour), nil, "")
	if versioned.status != 200 || len(versioned.body["data"].(map[string]any)["rows"].([]any)) != 4 {
		t.Fatalf("versioned trail: %d %+v", versioned.status, versioned.body)
	}

	activity := func(actor string) map[string]any {
		t.Helper()
		res := h.call("GET", "/v1/audit/activity?actor="+url.QueryEscape(actor), nil, "")
		if res.status != 200 {
			t.Fatalf("activity %s: %d %+v", actor, res.status, res.body)
		}
		return res.body["data"].(map[string]any)
	}
	for actor, want := range map[string][3]float64{
		"agent:c1":   {3, 1, 1},
		"agent:c2":   {1, 0, 1},
		"ai:janusly": {2, 0, 1},
		"agent:none": {0, 0, 0},
	} {
		got := activity(actor)
		if got["calls"] != want[0] || got["writes"] != want[1] || got["refused"] != want[2] || got["actor"] != actor {
			t.Fatalf("%s activity: want %v, got %+v", actor, want, got)
		}
		since, _ := time.Parse(time.RFC3339Nano, got["since"].(string))
		until, _ := time.Parse(time.RFC3339Nano, got["until"].(string))
		if until.Sub(since) != 24*time.Hour {
			t.Fatalf("activity window: %+v", got)
		}
	}
	if missing := h.call("GET", "/v1/audit/activity", nil, ""); missing.status != 400 {
		t.Fatalf("activity needs an actor: %d %+v", missing.status, missing.body)
	}
	seedMemberRow(t, pool, h.org, "u-act-viewer", "v@x.com", "viewer")
	for _, path := range []string{"/v1/audit", "/v1/audit/activity?actor=agent:c1"} {
		if denied := h.callWithHeaders("GET", path, nil, "", map[string]string{"x-user-id": "u-act-viewer"}); denied.status != 403 {
			t.Fatalf("viewer must not read %s: %d", path, denied.status)
		}
	}
}

// The trail cursor is millisecond precision, so every writer stamps
// milliseconds; a microsecond row could fall between two cursors.
func TestAuditRowsStampMilliseconds(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	q := store.New(pool)
	for i := range 20 {
		if err := q.InsertAuditLogRow(t.Context(), store.InsertAuditLogRowParams{
			ID: fmt.Sprintf("ms-%s-%d", h.org, i), OrgID: h.org, Action: "credential.created",
		}); err != nil {
			t.Fatalf("insert: %v", err)
		}
	}
	var sub int
	if err := pool.QueryRow(t.Context(), `SELECT count(*) FROM audit_logs
		WHERE org_id = $1 AND created_at <> date_trunc('milliseconds', created_at)`, h.org).Scan(&sub); err != nil || sub != 0 {
		t.Fatalf("rows below a millisecond: %d %v", sub, err)
	}
}
