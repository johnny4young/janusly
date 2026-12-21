//go:build integration

package engine

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/secretstore"
	"github.com/johnny4young/janusly/internal/store"
)

type templateCredential struct {
	name, kind, value string
	expired           bool
}

// The binaries build their dispatcher with empty RenderOptions, so this is the
// production resolution path for {{secret.X}}.
func TestTemplateSecretsResolveOptedInCredentials(t *testing.T) {
	ctx, pool, eng, org := newTemplateSecretHarness(t)
	const secret = "tmpl-secret-value-5821947"
	insertTemplateCredentials(t, ctx, pool, org, templateCredential{name: "billing_token", kind: "template_secret", value: secret})

	var seen atomic.Value
	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seen.Store(r.Header.Get("Authorization"))
		_ = json.NewEncoder(w).Encode(map[string]any{"echo": r.Header.Get("Authorization")})
	}))
	defer target.Close()

	runID := startTemplateSecretRun(t, ctx, eng, org, target.URL)
	status, failure := waitTemplateSecretRun(t, pool, runID)
	if status != "succeeded" {
		t.Fatalf("run %s: %s", status, failure)
	}
	if got, _ := seen.Load().(string); got != "Bearer "+secret {
		t.Fatalf("target did not receive the credential: %q", got)
	}

	var persisted string
	if err := pool.QueryRow(ctx, `
		SELECT concat_ws(E'\n',
			(SELECT string_agg(payload::text, E'\n') FROM run_events WHERE run_id = $1),
			(SELECT string_agg(concat_ws(' ', state_json::text, error_json::text), E'\n') FROM run_nodes WHERE run_id = $1),
			(SELECT output_json::text FROM runs WHERE id = $1))`, runID).Scan(&persisted); err != nil {
		t.Fatal(err)
	}
	if strings.Contains(persisted, secret) {
		t.Fatalf("resolved secret reached durable run state: %s", persisted)
	}
	if !strings.Contains(persisted, grammar.RedactedPlaceholder) {
		t.Fatalf("expected the echoed credential to be redacted: %s", persisted)
	}
}

func TestTemplateSecretsFailClosed(t *testing.T) {
	for _, tc := range []struct {
		name        string
		credentials []templateCredential
	}{
		{name: "absent"},
		{name: "generic kind", credentials: []templateCredential{{name: "billing_token", kind: "generic", value: "generic-value-1234"}}},
		{name: "provider-bound kind", credentials: []templateCredential{{name: "billing_token", kind: "github_token", value: "ghp-provider-token-1234"}}},
		{name: "expired", credentials: []templateCredential{{name: "billing_token", kind: "template_secret", value: "expired-value-1234", expired: true}}},
		{name: "ambiguous case", credentials: []templateCredential{
			{name: "billing_token", kind: "template_secret", value: "lower-value-1234"},
			{name: "BILLING_TOKEN", kind: "template_secret", value: "upper-value-1234"},
		}},
		{name: "shorter than the redaction floor", credentials: []templateCredential{{name: "billing_token", kind: "template_secret", value: "abc"}}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx, pool, eng, org := newTemplateSecretHarness(t)
			insertTemplateCredentials(t, ctx, pool, org, tc.credentials...)
			var calls atomic.Int32
			target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				calls.Add(1)
			}))
			defer target.Close()

			runID := startTemplateSecretRun(t, ctx, eng, org, target.URL)
			status, failure := waitTemplateSecretRun(t, pool, runID)
			if status != "failed" || !strings.Contains(failure, "Missing secret: BILLING_TOKEN") {
				t.Fatalf("want missing-secret failure, got %s: %s", status, failure)
			}
			if calls.Load() != 0 {
				t.Fatalf("request left the runtime %d time(s) without a resolvable secret", calls.Load())
			}
		})
	}
}

// An unreadable store is an outage, not a missing secret.
func TestTemplateSecretsReportStoreOutage(t *testing.T) {
	ctx, pool, eng, org := newTemplateSecretHarness(t)
	insertTemplateCredentials(t, ctx, pool, org, templateCredential{name: "billing_token", kind: "template_secret", value: "outage-value-1234"})
	secretstore.ResetForTests()
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY", "")
	var calls atomic.Int32
	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		calls.Add(1)
	}))
	defer target.Close()

	runID := startTemplateSecretRun(t, ctx, eng, org, target.URL)
	status, failure := waitTemplateSecretRun(t, pool, runID)
	if status != "failed" || !strings.Contains(failure, "secret store unavailable") || strings.Contains(failure, "Missing secret") {
		t.Fatalf("want store outage, got %s: %s", status, failure)
	}
	if calls.Load() != 0 {
		t.Fatal("request left the runtime without its secret")
	}
}

func TestTemplateSecretsKeepPlatformNamesUnresolved(t *testing.T) {
	ctx, pool, eng, org := newTemplateSecretHarness(t)
	insertTemplateCredentials(t, ctx, pool, org, templateCredential{
		name: runtimeDrillSecretName, kind: "template_secret", value: "must-stay-missing-1234",
	})
	wf := &domain.Workflow{
		ID: "wf-template-secret-reserved", Name: "Reserved secret", DSLVersion: "1.0",
		Nodes: []domain.Node{{ID: "probe", Type: "noop", Config: map[string]any{
			"probe": "{{secret." + runtimeDrillSecretName + "}}",
		}}},
		Edges: []domain.Edge{},
	}
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: wf})
	if err != nil {
		t.Fatal(err)
	}
	status, failure := waitTemplateSecretRun(t, pool, runID)
	if status != "failed" || !strings.Contains(failure, "Missing secret") {
		t.Fatalf("reserved name resolved: %s %s", status, failure)
	}
}

func newTemplateSecretHarness(t *testing.T) (context.Context, *pgxpool.Pool, *Engine, string) {
	t.Helper()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	secretstore.ResetForTests()
	t.Cleanup(secretstore.ResetForTests)
	t.Setenv("JANUSLY_CREDENTIAL_MASTER_KEY",
		base64.StdEncoding.EncodeToString([]byte("0123456789abcdef0123456789abcdef")))
	ctx, pool, eng, org := newHarness(t)
	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	workerCtx, stop := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = eng.RunWorkers(workerCtx, 1, 20*time.Millisecond, dispatcher.Execute, quietLogger())
	}()
	t.Cleanup(func() { stop(); <-done })
	return ctx, pool, eng, org
}

func insertTemplateCredentials(t *testing.T, ctx context.Context, pool *pgxpool.Pool, org string, credentials ...templateCredential) {
	t.Helper()
	q := store.New(pool)
	for i, credential := range credentials {
		id := org + "-cred-" + string(rune('a'+i))
		if err := q.InsertCredential(ctx, store.InsertCredentialParams{
			ID: id, OrgID: org, Name: credential.name, Kind: credential.kind, SecretRef: "PLACEHOLDER",
			CreatedBy: pgtype.Text{String: "test", Valid: true},
		}); err != nil {
			t.Fatalf("credential: %v", err)
		}
		_, _, secretRef, err := secretstore.CreateCredentialSecretVersion(ctx, q, struct {
			ID           string
			OrgID        string
			CredentialID string
			SecretValue  string
			CreatedBy    string
		}{OrgID: org, CredentialID: id, SecretValue: credential.value})
		if err != nil {
			t.Fatalf("secret: %v", err)
		}
		if err := q.UpdateCredentialSecretRef(ctx, store.UpdateCredentialSecretRefParams{
			OrgID: org, ID: id, SecretRef: secretRef,
		}); err != nil {
			t.Fatalf("ref: %v", err)
		}
		if credential.expired {
			if _, err := pool.Exec(ctx, `UPDATE credentials SET expires_at = now() - interval '1 minute' WHERE id = $1`, id); err != nil {
				t.Fatal(err)
			}
		}
	}
}

func startTemplateSecretRun(t *testing.T, ctx context.Context, eng *Engine, org, url string) string {
	t.Helper()
	wf := &domain.Workflow{
		ID: "wf-template-secret", Name: "Template secret", DSLVersion: "1.0",
		Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
			"url": url, "method": "GET",
			"headers": map[string]any{"Authorization": "Bearer {{secret.billing_token}}"},
		}}},
		Edges: []domain.Edge{},
	}
	runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: wf})
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	return runID
}

func waitTemplateSecretRun(t *testing.T, pool *pgxpool.Pool, runID string) (string, string) {
	t.Helper()
	deadline := time.Now().Add(30 * time.Second)
	for time.Now().Before(deadline) {
		var status, failure string
		if err := pool.QueryRow(context.Background(), `
			SELECT r.status, coalesce((SELECT string_agg(error_json::text, E'\n') FROM run_nodes WHERE run_id = r.id), '')
			FROM runs r WHERE r.id = $1`, runID).Scan(&status, &failure); err != nil {
			t.Fatal(err)
		}
		if status == "succeeded" || status == "failed" || status == "cancelled" {
			return status, failure
		}
		time.Sleep(25 * time.Millisecond)
	}
	t.Fatalf("run %s never finished", runID)
	return "", ""
}

// HTTP auth reports each resolution where credential health reads usage.
func TestHTTPAuthRecordsCredentialUsage(t *testing.T) {
	ctx, pool, eng, org := newTemplateSecretHarness(t)
	insertTemplateCredentials(t, ctx, pool, org,
		templateCredential{name: "api_token", kind: "http_credential", value: "usage-value-1234"},
		templateCredential{name: "old_token", kind: "http_credential", value: "expired-value-1234", expired: true})
	var seen atomic.Value
	target := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		seen.Store(r.Header.Get("Authorization"))
	}))
	defer target.Close()

	run := func(credential string) string {
		wf := &domain.Workflow{
			ID: "wf-http-auth-usage-" + credential, Name: "HTTP auth usage", DSLVersion: "1.0",
			Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
				"url": target.URL, "method": "GET", "auth": map[string]any{"type": "bearer", "credential": credential},
			}}},
			Edges: []domain.Edge{},
		}
		runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: wf})
		if err != nil {
			t.Fatalf("start: %v", err)
		}
		return runID
	}
	okRun, expiredRun := run("api_token"), run("old_token")
	if status, failure := waitTemplateSecretRun(t, pool, okRun); status != "succeeded" {
		t.Fatalf("authorized run: %s %s", status, failure)
	}
	if status, _ := waitTemplateSecretRun(t, pool, expiredRun); status != "failed" {
		t.Fatalf("expired credential run: %s", status)
	}
	if got, _ := seen.Load().(string); got != "Bearer usage-value-1234" {
		t.Fatalf("target saw %q", got)
	}

	rows, err := store.New(pool).ListCredentialUsageRows(ctx, store.ListCredentialUsageRowsParams{OrgID: org, CreatedAt: &time.Time{}})
	if err != nil {
		t.Fatal(err)
	}
	got := map[string]string{}
	for _, row := range rows {
		name, _ := row.CredentialName.(string)
		ok, _ := row.Ok.(bool)
		message, _ := row.ErrorMessage.(string)
		got[name] = fmt.Sprintf("%v %s", ok, message)
	}
	if got["api_token"] != "true " || got["old_token"] != "false credential expired: old_token" {
		t.Fatalf("credential usage: %v", got)
	}
	var payloads string
	if err := pool.QueryRow(ctx, `SELECT string_agg(metadata::text, ' ') FROM usage_events WHERE org_id = $1 AND metric = 'http.auth'`, org).Scan(&payloads); err != nil {
		t.Fatal(err)
	}
	if strings.Contains(payloads, "usage-value-1234") || strings.Contains(payloads, "expired-value-1234") {
		t.Fatalf("usage leaked a secret: %s", payloads)
	}
}

func TestHTTPAuthRateLimitScopedByOrgAndCredential(t *testing.T) {
	t.Setenv("JANUSLY_HTTP_RATE_LIMIT_PER_MIN", "2")
	ctx, pool, eng, orgA := newTemplateSecretHarness(t)
	orgB := "org-b-" + fmt.Sprintf("%d", time.Now().UnixNano())
	if _, err := pool.Exec(ctx, `INSERT INTO organizations (id, owner_user_id, name) VALUES ($1, 'owner-b', $1)`, orgB); err != nil {
		t.Fatalf("insert orgB: %v", err)
	}

	insertTemplateCredentials(t, ctx, pool, orgA,
		templateCredential{name: "cred_a", kind: "http_credential", value: "org-a-secret-aaaa"},
		templateCredential{name: "cred_b", kind: "http_credential", value: "org-a-secret-bbbb"},
	)
	insertTemplateCredentials(t, ctx, pool, orgB,
		templateCredential{name: "cred_a", kind: "http_credential", value: "org-b-secret-aaaa"},
	)

	var calls atomic.Int32
	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		calls.Add(1)
		w.WriteHeader(http.StatusOK)
	}))
	defer target.Close()

	runHTTPAuth := func(org, credential string) (string, string) {
		wf := &domain.Workflow{
			ID: "wf-rl-" + org + "-" + credential, Name: "HTTP auth RL", DSLVersion: "1.0",
			Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
				"url": target.URL, "method": "GET",
				"auth": map[string]any{"type": "bearer", "credential": credential},
			}}},
			Edges: []domain.Edge{},
		}
		runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: wf})
		if err != nil {
			t.Fatalf("start: %v", err)
		}
		return waitTemplateSecretRun(t, pool, runID)
	}

	// Two calls with cred_a in orgA succeed; the third fails before egress.
	for i := range 2 {
		if status, failure := runHTTPAuth(orgA, "cred_a"); status != "succeeded" {
			t.Fatalf("call %d with cred_a failed: %s %s", i+1, status, failure)
		}
	}
	status, failure := runHTTPAuth(orgA, "cred_a")
	if status != "failed" || !strings.Contains(failure, "HTTP_AUTH_RATE_LIMITED") || !strings.Contains(failure, `"statusCode": 429`) && !strings.Contains(failure, `"statusCode":429`) {
		t.Fatalf("expected 429 HTTP_AUTH_RATE_LIMITED failure, got %s: %s", status, failure)
	}
	if calls.Load() != 2 {
		t.Fatalf("rate-limited request still hit target: calls=%d", calls.Load())
	}

	// Another credential in orgA and the same credential name in orgB are unaffected.
	if status, failure := runHTTPAuth(orgA, "cred_b"); status != "succeeded" {
		t.Fatalf("cred_b in orgA affected by cred_a limit: %s %s", status, failure)
	}
	if status, failure := runHTTPAuth(orgB, "cred_a"); status != "succeeded" {
		t.Fatalf("cred_a in orgB affected by orgA limit: %s %s", status, failure)
	}

	// Credential health records the rate-limit failure for cred_a without leaking secret values.
	rows, err := store.New(pool).ListCredentialUsageRows(ctx, store.ListCredentialUsageRowsParams{OrgID: orgA, CreatedAt: &time.Time{}})
	if err != nil {
		t.Fatal(err)
	}
	var seenCredA, credAOk bool
	var credAErr string
	for _, row := range rows {
		if name, _ := row.CredentialName.(string); name == "cred_a" && !seenCredA {
			seenCredA = true
			credAOk, _ = row.Ok.(bool)
			credAErr, _ = row.ErrorMessage.(string)
		}
	}
	if !seenCredA || credAOk || !strings.Contains(credAErr, "Rate limit exceeded for http.auth.cred_a") {
		t.Fatalf("expected cred_a latest health failure, got seen=%v ok=%v err=%q", seenCredA, credAOk, credAErr)
	}
	if strings.Contains(credAErr, "org-a-secret-aaaa") {
		t.Fatalf("credential health leaked secret value: %q", credAErr)
	}
}

func TestHTTPAuthRateLimitOrgConfigOverridesEnv(t *testing.T) {
	t.Setenv("JANUSLY_HTTP_RATE_LIMIT_PER_MIN", "5")
	ctx, pool, eng, org := newTemplateSecretHarness(t)
	insertTemplateCredentials(t, ctx, pool, org,
		templateCredential{name: "api_key", kind: "http_credential", value: "override-secret-1234"},
	)
	if _, err := pool.Exec(ctx, `
		INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
		VALUES ($1, $2, 'http.rateLimitPerMin', '1'::jsonb, 'integrations', 'test', 'number')`, org+"-http-rl", org); err != nil {
		t.Fatalf("set org_configs: %v", err)
	}

	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusOK)
	}))
	defer target.Close()

	runOnce := func() (string, string) {
		wf := &domain.Workflow{
			ID: "wf-rl-override", Name: "HTTP auth override", DSLVersion: "1.0",
			Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
				"url": target.URL, "method": "GET",
				"auth": map[string]any{"type": "bearer", "credential": "api_key"},
			}}},
			Edges: []domain.Edge{},
		}
		runID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: wf})
		if err != nil {
			t.Fatalf("start: %v", err)
		}
		return waitTemplateSecretRun(t, pool, runID)
	}

	if status, failure := runOnce(); status != "succeeded" {
		t.Fatalf("first call failed: %s %s", status, failure)
	}
	if status, failure := runOnce(); status != "failed" || !strings.Contains(failure, "HTTP_AUTH_RATE_LIMITED") {
		t.Fatalf("expected org_config=1 to override env=5, got %s: %s", status, failure)
	}
}

func TestHTTPAuthRateLimitTriggersRetryPolicyAndForEachBound(t *testing.T) {
	t.Setenv("JANUSLY_HTTP_RATE_LIMIT_PER_MIN", "2")
	ctx, pool, eng, org := newTemplateSecretHarness(t)
	insertTemplateCredentials(t, ctx, pool, org,
		templateCredential{name: "retry_cred", kind: "http_credential", value: "retry-secret-12345"},
		templateCredential{name: "loop_cred", kind: "http_credential", value: "loop-secret-12345"},
	)

	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer target.Close()

	// Consume the 2-per-min budget for retry_cred, then verify a node declaring retryOn: ["429"] retries.
	for range 2 {
		if _, err := eng.resolveHTTPCredential(ctx, org, "retry_cred", nil); err != nil {
			t.Fatalf("pre-consume failed: %v", err)
		}
	}
	retryWF := &domain.Workflow{
		ID: "wf-rl-retry", Name: "HTTP auth retry", DSLVersion: "1.0",
		Nodes: []domain.Node{{ID: "call", Type: "http", Config: map[string]any{
			"url": target.URL, "method": "GET",
			"auth": map[string]any{"type": "bearer", "credential": "retry_cred"},
			"retry": map[string]any{
				"maxAttempts": 2, "delayMs": 10, "backoff": "fixed",
				"retryOn": []any{"429"},
			},
		}}},
		Edges: []domain.Edge{},
	}
	retryRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: retryWF})
	if err != nil {
		t.Fatalf("start retry run: %v", err)
	}
	status, failure := waitTemplateSecretRun(t, pool, retryRunID)
	if status != "failed" || !strings.Contains(failure, "HTTP_AUTH_RATE_LIMITED") {
		t.Fatalf("expected failed retry run, got %s: %s", status, failure)
	}
	var attempts int
	if err := pool.QueryRow(ctx, `SELECT attempts FROM run_nodes WHERE run_id = $1 AND node_id = 'call'`, retryRunID).Scan(&attempts); err != nil {
		t.Fatal(err)
	}
	if attempts < 2 {
		t.Fatalf("expected retry policy to execute attempt 2 on 429 HTTP_AUTH_RATE_LIMITED, got attempts=%d", attempts)
	}

	// Verify chained HTTP steps sharing one credential succeed within budget and stop once exceeding it.
	chainedWF := &domain.Workflow{
		ID: "wf-rl-chain", Name: "HTTP auth chain", DSLVersion: "1.0",
		Nodes: []domain.Node{
			{ID: "call1", Type: "http", Config: map[string]any{
				"url": target.URL, "method": "GET",
				"auth": map[string]any{"type": "bearer", "credential": "loop_cred"},
			}},
			{ID: "call2", Type: "http", Config: map[string]any{
				"url": target.URL, "method": "GET",
				"auth": map[string]any{"type": "bearer", "credential": "loop_cred"},
			}},
			{ID: "call3", Type: "http", Config: map[string]any{
				"url": target.URL, "method": "GET",
				"auth": map[string]any{"type": "bearer", "credential": "loop_cred"},
			}},
		},
		Edges: []domain.Edge{
			{From: "call1", To: "call2"},
			{From: "call2", To: "call3"},
		},
	}
	chainRunID, err := eng.StartRun(ctx, StartInput{OrgID: org, Workflow: chainedWF})
	if err != nil {
		t.Fatalf("start chained run: %v", err)
	}
	status, failure = waitTemplateSecretRun(t, pool, chainRunID)
	if status != "failed" || !strings.Contains(failure, "HTTP_AUTH_RATE_LIMITED") {
		t.Fatalf("expected chained HTTP steps to hit HTTP_AUTH_RATE_LIMITED on 3rd step, got %s: %s", status, failure)
	}
}
