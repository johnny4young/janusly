//go:build integration

package engine

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

func seedAlertWebhookPolicy(ctx context.Context, t *testing.T, pool *pgxpool.Pool, org, url string) string {
	t.Helper()
	policyID := "policy-" + org
	channels := fmt.Sprintf(`[{"type":"webhook","params":{"url":%q}}]`, url)
	if _, err := pool.Exec(ctx, `INSERT INTO alert_policies
		(id, org_id, name, trigger, parameters, channels, cooldown_seconds, enabled)
		VALUES ($1, $2, 'dedupe-test', 'dlq.entry_created', '{}'::jsonb, $3::jsonb, 900, true)`,
		policyID, org, channels); err != nil {
		t.Fatalf("seed policy: %v", err)
	}
	return policyID
}

// Alert dedupe is a claim, not a read-then-write: concurrent producers
// (two replicas, or two reapers racing the same stalled node) must page
// exactly once for one dedupe key inside the cooldown window.
func TestAlertDispatchClaimsExactlyOnceUnderConcurrency(t *testing.T) {
	for _, tc := range []struct {
		name    string
		status  int
		outcome string
	}{
		{"delivered", http.StatusOK, "delivered"},
		{"failing receiver", http.StatusServiceUnavailable, "failed"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx, pool, eng, org := newHarness(t)
			t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")

			var hits atomic.Int64
			receiver := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				hits.Add(1)
				w.WriteHeader(tc.status)
				_, _ = w.Write([]byte(`{}`))
			}))
			defer receiver.Close()
			policyID := seedAlertWebhookPolicy(ctx, t, pool, org, receiver.URL)

			const producers = 8
			var wg sync.WaitGroup
			start := make(chan struct{})
			for range producers {
				wg.Go(func() {
					<-start
					eng.DispatchAlert(ctx, org, "dlq.entry_created", map[string]any{
						"dedupeKey": "same-failure", "deadLetterId": "dl-1",
					})
				})
			}
			close(start)
			wg.Wait()

			var rows int
			var outcome string
			if err := pool.QueryRow(ctx,
				`SELECT count(*), max(outcome) FROM alert_dispatches WHERE org_id = $1 AND policy_id = $2`,
				org, policyID).Scan(&rows, &outcome); err != nil {
				t.Fatalf("read dispatches: %v", err)
			}
			if rows != 1 || outcome != tc.outcome {
				t.Fatalf("the claim must admit one %s dispatch, got %d %q", tc.outcome, rows, outcome)
			}
			if got := hits.Load(); got != 1 {
				t.Fatalf("the webhook must be called exactly once, got %d", got)
			}
		})
	}
}

// A refused delivery holds its key for one minute, not for the whole cooldown:
// the next event after that must still page.
func TestRefusedAlertDeliveryReleasesItsKeyAfterAMinute(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")

	var hits atomic.Int64
	receiver := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		if hits.Add(1) == 1 {
			w.WriteHeader(http.StatusServiceUnavailable)
		}
		_, _ = w.Write([]byte(`{}`))
	}))
	defer receiver.Close()
	policyID := seedAlertWebhookPolicy(ctx, t, pool, org, receiver.URL)

	for _, step := range []struct {
		name     string
		ageFirst bool
		wantHits int64
	}{
		{"the first event fails", false, 1},
		{"a second event at once is held", false, 1},
		{"after a minute the next event is delivered", true, 2},
		{"a delivered alert keeps the whole cooldown", true, 2},
	} {
		if step.ageFirst {
			if _, err := pool.Exec(ctx, `UPDATE alert_dispatches
				SET dispatched_at = dispatched_at - interval '61 seconds' WHERE policy_id = $1`, policyID); err != nil {
				t.Fatal(err)
			}
		}
		eng.DispatchAlert(ctx, org, "dlq.entry_created", map[string]any{"dedupeKey": "same-failure"})
		if got := hits.Load(); got != step.wantHits {
			t.Fatalf("%s: %d requests, want %d", step.name, got, step.wantHits)
		}
	}
}

// Only a refusal that proves nobody received the alert frees its key early.
func TestAlertClaimAfterAMinuteDependsOnTheLastResult(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	for i, tc := range []struct {
		name, outcome, results string
		free                   bool
	}{
		{"still being sent", "failed", `[]`, false},
		{"delivered", "delivered", `[{"status":"delivered"}]`, false},
		{"one of two delivered", "delivered", `[{"status":"delivered"},{"error":"delivery_http_503"}]`, false},
		{"refused by status", "failed", `[{"error":"delivery_http_503"}]`, true},
		{"never reached", "failed", `[{"error":"delivery_unreachable"}]`, true},
		{"refused beside a channel that cannot send", "failed",
			`[{"error":"dispatcher_unavailable"},{"error":"delivery_http_503"}]`, true},
		{"no answer in time", "failed", `[{"error":"delivery_timeout"}]`, false},
		{"no answer from a gateway", "failed", `[{"error":"delivery_http_504"}]`, false},
		{"unreadable answer", "failed", `[{"error":"delivery_failed"}]`, false},
		{"refused beside an unknown", "failed", `[{"error":"delivery_http_503"},{"error":"delivery_timeout"}]`, false},
		{"cannot send", "failed", `[{"error":"dispatcher_unavailable"}]`, false},
		{"no credential", "failed", `[{"error":"credential_not_found"}]`, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			key := fmt.Sprintf("key-%d", i)
			if _, err := pool.Exec(ctx, `INSERT INTO alert_dispatches
				(id, org_id, policy_id, dedupe_key, dispatched_at, outcome, channel_results, trigger_payload)
				VALUES ($1, $2, 'p', $3, now() - interval '61 seconds', $4, $5::jsonb, '{}'::jsonb)`,
				org+key, org, key, tc.outcome, tc.results); err != nil {
				t.Fatal(err)
			}
			since := time.Now().Add(-15 * time.Minute)
			if free := eng.claimAlertDispatch(ctx, org+key+"-next", org, "p", key, since, []byte(`{}`)); free != tc.free {
				t.Fatalf("key free after a minute = %v, want %v", free, tc.free)
			}
		})
	}
}

// Once the request was sent, a bad answer does not prove the alert was lost.
func TestAlertReceiverWithABadAnswerIsNotPagedAgain(t *testing.T) {
	for _, tc := range []struct {
		name   string
		answer http.HandlerFunc
	}{
		{"drops the connection", func(http.ResponseWriter, *http.Request) { panic(http.ErrAbortHandler) }},
		{"body over the cap", func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("Content-Length", "99999999")
		}},
		{"redirects to a refusal", func(w http.ResponseWriter, r *http.Request) {
			if r.Method == http.MethodPost {
				http.Redirect(w, r, "/status", http.StatusSeeOther)
				return
			}
			w.WriteHeader(http.StatusNotFound)
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx, pool, eng, org := newHarness(t)
			t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
			var received atomic.Int64
			receiver := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method == http.MethodPost {
					received.Add(1)
				}
				tc.answer(w, r)
			}))
			defer receiver.Close()
			policyID := seedAlertWebhookPolicy(ctx, t, pool, org, receiver.URL)

			for range 2 {
				eng.DispatchAlert(ctx, org, "dlq.entry_created", map[string]any{"dedupeKey": "same-failure"})
				if _, err := pool.Exec(ctx, `UPDATE alert_dispatches
					SET dispatched_at = dispatched_at - interval '61 seconds' WHERE policy_id = $1`, policyID); err != nil {
					t.Fatal(err)
				}
			}
			if got := received.Load(); got != 1 {
				t.Fatalf("receiver was paged %d times, want 1", got)
			}
		})
	}
}

func TestFailedWebhookDeliveryNeverStoresItsURL(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	closed := httptest.NewServer(http.NotFoundHandler())
	closed.Close()
	policyID := seedAlertWebhookPolicy(ctx, t, pool, org, closed.URL+"/hook/secret-token")

	eng.DispatchAlert(ctx, org, "dlq.entry_created", map[string]any{"dedupeKey": "refused"})

	var results string
	if err := pool.QueryRow(ctx, `SELECT channel_results::text FROM alert_dispatches WHERE policy_id = $1`,
		policyID).Scan(&results); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(results, `"delivery_unreachable"`) || strings.Contains(results, "secret-token") {
		t.Fatalf("stored results must hold a fixed code only: %s", results)
	}
}
