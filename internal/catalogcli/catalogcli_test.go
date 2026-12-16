package catalogcli

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
)

func envMap(pairs map[string]string) func(string) string {
	return func(key string) string { return pairs[key] }
}

// JANUSLY_URL follows one rule for every subcommand: a name such as localhost
// could resolve elsewhere, so only loopback IP literals may use plain http.
func TestServerURLFollowsTheHookRule(t *testing.T) {
	const manifest = `{"type":"service","entries":[{"externalKey":"api","name":"API"}]}`
	for raw, wantCode := range map[string]int{
		"https://janusly.example.com/prefix/": 0,
		"http://127.0.0.1:3001":               0,
		"http://localhost:3001":               1,
		"http://janusly.example.com":          1,
	} {
		var stdout, stderr bytes.Buffer
		code := Main(t.Context(), []string{"sync", "-f", "-", "--dry-run", "--url", raw},
			strings.NewReader(manifest), &stdout, &stderr, envMap(nil))
		if code != wantCode {
			t.Errorf("%q: code=%d want %d stderr=%q", raw, code, wantCode, stderr.String())
		}
	}
}

func TestYAMLAttributesMatchTheirJSONForm(t *testing.T) {
	plans, err := BuildPlan([]byte(`
type: service
entries:
  - externalKey: api
    name: API
    attributes:
      launched: 2026-01-31
      reviews: [2026-02-01T10:00:00Z]
      account: 9007199254740993
      version: 1.10
      serial: &serial 12345678901234567890123
      copy: {of: *serial}
`), PlanOptions{})
	if err != nil {
		t.Fatal(err)
	}
	got, err := json.Marshal(plans[0].Entries[0].Attributes)
	if err != nil {
		t.Fatal(err)
	}
	if want := `{"account":9007199254740993,"copy":{"of":12345678901234567890123},"launched":"2026-01-31",` +
		`"reviews":["2026-02-01T10:00:00Z"],"serial":12345678901234567890123,"version":1.10}`; string(got) != want {
		t.Fatalf("attributes = %s, want %s", got, want)
	}
	for attributes, want := range map[string]string{
		"{ratio: .inf}":           "quote this value",
		"{account: 012345670123}": "quote this value",
		"&loop {self: *loop}":     "contains itself",
	} {
		_, err = BuildPlan([]byte("type: service\nentries:\n  - externalKey: a\n    name: A\n    attributes: "+attributes+"\n"), PlanOptions{})
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("%s: %v", attributes, err)
		}
	}
}

func TestUniformlyIndentedYAMLIsAccepted(t *testing.T) {
	if _, err := BuildPlan([]byte("\n  type: service\n  entries:\n    - externalKey: a\n      name: A\n"), PlanOptions{}); err != nil {
		t.Fatal(err)
	}
}

func TestPositionalArgumentsAreNotEchoed(t *testing.T) {
	var stdout, stderr bytes.Buffer
	code := Main(t.Context(), []string{"sync", "-f", "-", "--prune", "false", "--token", "tok_secret"}, nil, &stdout, &stderr, envMap(nil))
	if code != 2 || strings.Contains(stdout.String()+stderr.String(), "tok_secret") {
		t.Fatalf("code=%d stderr=%q", code, stderr.String())
	}
}

func TestFailedBundleReportsAppliedTypes(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.Contains(r.URL.Path, "/service/") {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		_, _ = w.Write([]byte(`{"data":{"typeSlug":"team","upserted":1,"pruned":3}}`))
	}))
	defer server.Close()
	const manifest = `{"types":[{"slug":"team","entries":[{"externalKey":"a","name":"A"}]},{"slug":"service","entries":[{"externalKey":"b","name":"B"}]}]}`
	var stdout, stderr bytes.Buffer
	code := Main(t.Context(), []string{"sync", "-f", "-", "--prune", "--json", "--url", server.URL, "--token", "t"},
		strings.NewReader(manifest), &stdout, &stderr, envMap(nil))
	var out SyncOutput
	if err := json.Unmarshal(stdout.Bytes(), &out); err != nil {
		t.Fatalf("no summary of applied types: %v", err)
	}
	if code != 1 || !out.Partial || len(out.Types) != 1 || *out.Types[0].Pruned != 3 || !strings.Contains(stderr.String(), `sync "service" failed`) {
		t.Fatalf("code=%d out=%+v stderr=%q", code, out, stderr.String())
	}
}

func TestSyncSingleTypeYAMLAndJSONStdin(t *testing.T) {
	const secretToken = "tok_live_super_secret_catalog_value_999"

	var mu sync.Mutex
	var calls []string
	var lastAuth, lastOrg, lastUser string
	var lastSyncBody []byte

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		calls = append(calls, r.Method+" "+r.URL.Path)
		lastAuth = r.Header.Get("Authorization")
		lastOrg = r.Header.Get("x-org-id")
		lastUser = r.Header.Get("x-user-id")
		body, _ := io.ReadAll(r.Body)
		if strings.HasSuffix(r.URL.Path, "/entries/sync") {
			lastSyncBody = body
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"req-1","data":{"typeSlug":"service","upserted":2,"pruned":1,"links":1,"redactedFields":0}}`))
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"req-0","data":{"type":{"slug":"service","name":"Services"}}}`))
	}))
	defer server.Close()

	manifestPath := filepath.Join(t.TempDir(), "services.yaml")
	yamlManifest := `
type: service
name: Services
description: Production services
source: manifest-src
pruneMissing: false
entries:
  - externalKey: payments
    name: Payments API
    attributes:
      tier: tier-1
      billingId: 9007199254740993
    links:
      - relation: owned_by
        targetType: team
        targetKey: checkout
  - externalKey: ledger
    name: Ledger API
`
	if err := os.WriteFile(manifestPath, []byte(yamlManifest), 0o600); err != nil {
		t.Fatal(err)
	}

	var stdout, stderr bytes.Buffer
	code := Main(context.Background(),
		[]string{"sync", "-f", manifestPath, "--source", "git-ci", "--prune", "--org", "org-acme", "--user", "ci-bot"},
		nil, &stdout, &stderr,
		envMap(map[string]string{"JANUSLY_URL": server.URL, "JANUSLY_TOKEN": secretToken}),
	)
	if code != 0 {
		t.Fatalf("code=%d stderr=%q stdout=%q", code, stderr.String(), stdout.String())
	}
	if got := strings.TrimSpace(stdout.String()); got != "service: upserted=2 pruned=1 links=1 redacted=0" {
		t.Fatalf("stdout = %q", got)
	}
	if strings.Contains(stdout.String()+stderr.String(), secretToken) {
		t.Fatal("token leaked into CLI output")
	}
	if len(calls) != 2 || calls[0] != "PUT /v1/catalog/types/service" || calls[1] != "PUT /v1/catalog/types/service/entries/sync" {
		t.Fatalf("unexpected calls: %v", calls)
	}
	if lastAuth != "Bearer "+secretToken || lastOrg != "org-acme" || lastUser != "ci-bot" {
		t.Fatalf("headers: auth=%q org=%q user=%q", lastAuth, lastOrg, lastUser)
	}
	if !strings.Contains(string(lastSyncBody), `"source":"git-ci"`) ||
		!strings.Contains(string(lastSyncBody), `"pruneMissing":false`) ||
		!strings.Contains(string(lastSyncBody), `9007199254740993`) {
		t.Fatalf("unexpected sync payload: %s", lastSyncBody)
	}

	// JSON via stdin with --type override and no type upsert (name omitted).
	mu.Lock()
	calls = nil
	mu.Unlock()
	stdout.Reset()
	stderr.Reset()
	jsonManifest := `{"entries":[{"externalKey":"billing","name":"Billing API","attributes":{"big":9007199254740993}}]}`
	code = Main(context.Background(),
		[]string{"sync", "-f", "-", "--type", "service", "--json"},
		strings.NewReader(jsonManifest), &stdout, &stderr,
		envMap(map[string]string{"JANUSLY_URL": server.URL, "JANUSLY_TOKEN": secretToken}),
	)
	if code != 0 {
		t.Fatalf("json stdin failed: code=%d stderr=%q", code, stderr.String())
	}
	if len(calls) != 1 || calls[0] != "PUT /v1/catalog/types/service/entries/sync" {
		t.Fatalf("expected only entries sync without type upsert, got %v", calls)
	}
	var parsed SyncOutput
	if err := json.Unmarshal(stdout.Bytes(), &parsed); err != nil {
		t.Fatalf("invalid json output: %v\n%s", err, stdout.String())
	}
	if parsed.DryRun || len(parsed.Types) != 1 || parsed.Types[0].Slug != "service" || parsed.Types[0].TypeUpserted || parsed.Types[0].Upserted != 2 || *parsed.Types[0].Pruned != 1 {
		t.Fatalf("unexpected json summary: %+v", parsed)
	}
}

func TestSyncMultiTypeBundleFollowsLinksAndTypeSettings(t *testing.T) {
	var calls []string
	var syncBodies []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls = append(calls, r.Method+" "+r.URL.Path)
		body, _ := io.ReadAll(r.Body)
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/v1/catalog/types/team", "/v1/catalog/types/service":
			_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"r","data":{"type":{}}}`))
		case "/v1/catalog/types/team/entries/sync":
			syncBodies = append(syncBodies, string(body))
			_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"r","data":{"typeSlug":"team","upserted":1,"pruned":0,"links":0,"redactedFields":0}}`))
		case "/v1/catalog/types/service/entries/sync":
			syncBodies = append(syncBodies, string(body))
			_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"r","data":{"typeSlug":"service","upserted":1,"pruned":0,"links":1,"redactedFields":0}}`))
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer server.Close()

	bundle := `
source: git-ci
types:
  - slug: service
    name: Services
    source: terraform
    pruneMissing: false
    entries:
      - externalKey: payments
        name: Payments API
        links:
          - relation: owned_by
            targetType: team
            targetKey: checkout
  - slug: team
    name: Teams
    description: Ownership teams
    entries:
      - externalKey: checkout
        name: Checkout
`
	var stdout, stderr bytes.Buffer
	code := Main(context.Background(),
		[]string{"sync", "-f", "-", "--prune", "--json"},
		strings.NewReader(bundle), &stdout, &stderr,
		envMap(map[string]string{"JANUSLY_URL": server.URL, "JANUSLY_TOKEN": "tok-bundle"}),
	)
	if code != 0 {
		t.Fatalf("multi-type failed: code=%d stderr=%q", code, stderr.String())
	}
	wantCalls := []string{
		"PUT /v1/catalog/types/team",
		"PUT /v1/catalog/types/team/entries/sync",
		"PUT /v1/catalog/types/service",
		"PUT /v1/catalog/types/service/entries/sync",
	}
	if strings.Join(calls, "\n") != strings.Join(wantCalls, "\n") {
		t.Fatalf("calls = %v, want %v", calls, wantCalls)
	}
	if !strings.Contains(syncBodies[0], `"source":"git-ci"`) || !strings.Contains(syncBodies[0], `"pruneMissing":true`) {
		t.Fatalf("team body = %s", syncBodies[0])
	}
	if !strings.Contains(syncBodies[1], `"source":"terraform"`) || !strings.Contains(syncBodies[1], `"pruneMissing":false`) {
		t.Fatalf("service body = %s", syncBodies[1])
	}

	var out SyncOutput
	if err := json.Unmarshal(stdout.Bytes(), &out); err != nil {
		t.Fatalf("decode json output: %v", err)
	}
	if len(out.Types) != 2 || !out.Types[0].TypeUpserted || !out.Types[1].TypeUpserted || out.Types[0].Slug != "team" || out.Types[1].Slug != "service" {
		t.Fatalf("unexpected output: %+v", out)
	}
}

func TestBundleOrderKeepsDeclaredOrderAndNamesCycles(t *testing.T) {
	bundle := func(links ...string) []byte {
		types := make([]string, len(links))
		for i, link := range links {
			slug, target, _ := strings.Cut(link, ">")
			types[i] = fmt.Sprintf(`{"slug":%q,"entries":[{"externalKey":"k","name":"N","links":[{"relation":"uses","targetType":%q,"targetKey":"k"}]}]}`, slug, target)
		}
		return []byte(`{"types":[` + strings.Join(types, ",") + `]}`)
	}
	// Self links and links outside the bundle do not move a type.
	plans, err := BuildPlan(bundle("a>d", "b>b", "c>elsewhere", "d>elsewhere"), PlanOptions{})
	if err != nil {
		t.Fatal(err)
	}
	got := make([]string, len(plans))
	for i, plan := range plans {
		got[i] = plan.Slug
	}
	if strings.Join(got, "") != "dabc" {
		t.Fatalf("order = %v, want d a b c", got)
	}
	_, err = BuildPlan(bundle("x>a", "a>b", "b>a"), PlanOptions{})
	if err == nil || !strings.Contains(err.Error(), "a -> b -> a; sync them in two runs") || strings.Contains(err.Error(), "x") {
		t.Fatalf("cycle error = %v", err)
	}
}

func TestMissingOrganizationWarnsOnlyOnStderr(t *testing.T) {
	const manifest = `{"type":"service","entries":[{"externalKey":"api","name":"API"}]}`
	run := func(env map[string]string) (string, string) {
		var stdout, stderr bytes.Buffer
		if code := Main(t.Context(), []string{"sync", "-f", "-", "--dry-run", "--json", "--token", "tok_secret"},
			strings.NewReader(manifest), &stdout, &stderr, envMap(env)); code != 0 {
			t.Fatalf("code=%d stderr=%q", code, stderr.String())
		}
		return stdout.String(), stderr.String()
	}
	withOrg, quiet := run(map[string]string{"JANUSLY_ORG_ID": "org-acme"})
	without, warning := run(nil)
	if quiet != "" || without != withOrg {
		t.Fatalf("stderr with org = %q; stdout %q vs %q", quiet, withOrg, without)
	}
	if strings.Count(warning, "\n") != 1 || !strings.Contains(warning, `"default"`) || strings.Contains(warning, "tok_secret") {
		t.Fatalf("warning = %q", warning)
	}
}

func TestDryRunValidatesLocallyWithoutHTTPAndReportsRedactions(t *testing.T) {
	called := false
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		called = true
		w.WriteHeader(http.StatusInternalServerError)
	}))
	defer server.Close()

	manifest := `
type: service
name: Services
entries:
  - externalKey: payments
    name: Payments API
    attributes:
      tier: tier-1
      api_key: should-be-counted-as-redacted
    links:
      - relation: owned_by
        targetType: team
        targetKey: checkout
      - relation: owned_by
        targetType: team
        targetKey: checkout
`
	var stdout, stderr bytes.Buffer
	code := Main(context.Background(),
		[]string{"sync", "-f", "-", "--dry-run", "--json"},
		strings.NewReader(manifest), &stdout, &stderr,
		envMap(nil),
	)
	if code != 0 {
		t.Fatalf("dry-run failed: code=%d stderr=%q", code, stderr.String())
	}
	if called {
		t.Fatal("dry-run must not make HTTP calls")
	}
	var out SyncOutput
	if err := json.Unmarshal(stdout.Bytes(), &out); err != nil {
		t.Fatalf("decode dry-run json: %v", err)
	}
	if !out.DryRun || len(out.Types) != 1 || !out.Types[0].DryRun || !out.Types[0].TypeUpserted ||
		out.Types[0].Upserted != 1 || out.Types[0].Links != 1 || out.Types[0].RedactedFields != 1 {
		t.Fatalf("unexpected dry-run output: %+v", out)
	}

	// Human-readable dry-run output.
	stdout.Reset()
	code = Main(context.Background(),
		[]string{"sync", "-f", "-", "--dry-run", "--prune", "--reassign-source", "--url", server.URL},
		strings.NewReader(manifest), &stdout, &stderr,
		envMap(nil),
	)
	if code != 0 || called {
		t.Fatalf("human dry-run failed: code=%d called=%v stderr=%q", code, called, stderr.String())
	}
	if got := strings.TrimSpace(stdout.String()); got != "[dry-run] service: upserted=1 pruned=unknown links=1 redacted=1 reassigned=unknown" {
		t.Fatalf("human dry-run stdout = %q", got)
	}
}

func oversizedEntries() string {
	link := fmt.Sprintf(`{"relation":"uses","targetType":"team","targetKey":"%s"}`, strings.Repeat("k", 120))
	links := strings.TrimSuffix(strings.Repeat(link+",", 50), ",")
	entries := make([]string, 300)
	for i := range entries {
		entries[i] = fmt.Sprintf(`{"externalKey":"k%d","name":"N","links":[%s]}`, i, links)
	}
	return strings.Join(entries, ",")
}

func TestStrictFailureOnEmptyAndInvalidManifests(t *testing.T) {
	called := false
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		called = true
		w.WriteHeader(http.StatusOK)
	}))
	defer server.Close()

	tests := []struct {
		name     string
		manifest string
		args     []string
		wantErr  string
	}{
		{
			name:     "empty file",
			manifest: "",
			wantErr:  "manifest is empty",
		},
		{
			name:     "duplicate JSON key",
			manifest: `{"type":"service","entries":[{"externalKey":"a","name":"A"}],"entries":[{"externalKey":"b","name":"B"}]}`,
			wantErr:  `duplicate key "entries"`,
		},
		{
			name:     "over the server body limit",
			manifest: `{"type":"service","entries":[` + oversizedEntries() + `]}`,
			wantErr:  "the server accepts at most",
		},
		{name: "blank type flag", args: []string{"--type", ""}, wantErr: "--type must not be empty"},
		{name: "blank source flag", args: []string{"--source", " "}, wantErr: "--source must not be empty"},
		{name: "blank org flag", args: []string{"--org", ""}, wantErr: "--org must not be empty"},
		{
			name:     "whitespace and comments only",
			manifest: "# just a comment\n   \n",
			wantErr:  "manifest is empty",
		},
		{
			name:     "empty entries array",
			manifest: "type: service\nentries: []\n",
			wantErr:  "at least one entry",
		},
		{
			name:     "missing entries",
			manifest: "type: service\nname: Services\n",
			wantErr:  "at least one entry",
		},
		{
			name:     "empty types array",
			manifest: "types: []\n",
			wantErr:  "at least one type",
		},
		{
			name:     "missing type without flag",
			manifest: "entries:\n  - externalKey: a\n    name: A\n",
			wantErr:  "catalog type slug is required",
		},
		{
			name:     "multi-type with --type flag",
			manifest: "types:\n  - slug: team\n    entries:\n      - externalKey: a\n        name: A\n",
			args:     []string{"--type", "service"},
			wantErr:  "--type cannot be used",
		},
		{
			name:     "multi-type fails fast before HTTP when second type is invalid",
			manifest: "types:\n  - slug: team\n    entries:\n      - externalKey: a\n        name: A\n  - slug: service\n    entries: []\n",
			wantErr:  "at least one entry",
		},
		{
			name:     "unknown YAML key typo",
			manifest: "type: service\nentries:\n  - external_key: payments\n    name: Payments\n",
			wantErr:  "not found",
		},
		{
			name:     "unknown JSON key typo",
			manifest: `{"type":"service","entires":[{"externalKey":"payments","name":"Payments"}]}`,
			wantErr:  "unknown field",
		},
		{
			name:     "invalid slug",
			manifest: "type: BadSlug!\nentries:\n  - externalKey: a\n    name: A\n",
			wantErr:  "slug must match",
		},
		{
			name:     "description without name",
			manifest: "type: service\ndescription: Orphan desc\nentries:\n  - externalKey: a\n    name: A\n",
			wantErr:  "description requires name",
		},
		{
			name:     "prototype attribute key",
			manifest: "type: service\nentries:\n  - externalKey: a\n    name: A\n    attributes:\n      __proto__: bad\n",
			wantErr:  "invalid attribute key",
		},
		{
			name:     "multiple YAML documents",
			manifest: "type: service\nentries:\n  - externalKey: a\n    name: A\n---\ntype: team\n",
			wantErr:  "single document",
		},
		{
			name:     "mixed single and multi-type fields",
			manifest: "type: service\ntypes:\n  - slug: team\n    entries:\n      - externalKey: a\n        name: A\n",
			wantErr:  "cannot also set top-level",
		},
		{
			name:     "duplicate slug in multi-type",
			manifest: "types:\n  - slug: team\n    entries:\n      - externalKey: a\n        name: A\n  - slug: team\n    entries:\n      - externalKey: b\n        name: B\n",
			wantErr:  "duplicate catalog type slug",
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			called = false
			var stdout, stderr bytes.Buffer
			args := append([]string{"sync", "-f", "-"}, tc.args...)
			code := Main(context.Background(), args, strings.NewReader(tc.manifest), &stdout, &stderr,
				envMap(map[string]string{"JANUSLY_URL": server.URL, "JANUSLY_TOKEN": "tok-1"}))
			if code == 0 {
				t.Fatalf("expected non-zero exit, got 0 (stdout=%q stderr=%q)", stdout.String(), stderr.String())
			}
			if called {
				t.Fatal("invalid manifest must fail locally before making any HTTP call")
			}
			if !strings.Contains(stderr.String(), tc.wantErr) {
				t.Fatalf("stderr %q does not contain %q", stderr.String(), tc.wantErr)
			}
		})
	}
}

func TestAuthTransportErrorsAndSecretHygiene(t *testing.T) {
	const secretToken = "tok_ultra_secret_never_print_777"
	validManifest := "type: service\nentries:\n  - externalKey: payments\n    name: Payments API\n"

	// Missing token fails in non-dry-run.
	var stdout, stderr bytes.Buffer
	code := Main(context.Background(), []string{"sync", "-f", "-", "--url", "https://janusly.example.com"},
		strings.NewReader(validManifest), &stdout, &stderr, envMap(nil))
	if code == 0 || !strings.Contains(stderr.String(), "authentication token is required") {
		t.Fatalf("missing token: code=%d stderr=%q", code, stderr.String())
	}

	// Non-HTTPS remote URL fails.
	stderr.Reset()
	code = Main(context.Background(), []string{"sync", "-f", "-", "--url", "http://janusly.example.com", "--token", secretToken},
		strings.NewReader(validManifest), &stdout, &stderr, envMap(nil))
	if code == 0 || !strings.Contains(stderr.String(), "https") {
		t.Fatalf("plain remote URL: code=%d stderr=%q", code, stderr.String())
	}
	if strings.Contains(stdout.String()+stderr.String(), secretToken) {
		t.Fatal("token leaked on URL error")
	}

	// Token file takes precedence over JANUSLY_TOKEN.
	tokenPath := filepath.Join(t.TempDir(), "token")
	if err := os.WriteFile(tokenPath, []byte(secretToken+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	var gotAuth string
	okServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotAuth = r.Header.Get("Authorization")
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"r","data":{"typeSlug":"service","upserted":1,"pruned":0,"links":0,"redactedFields":0}}`))
	}))
	defer okServer.Close()

	stdout.Reset()
	stderr.Reset()
	code = Main(context.Background(), []string{"sync", "-f", "-"},
		strings.NewReader(validManifest), &stdout, &stderr,
		envMap(map[string]string{
			"JANUSLY_URL":        okServer.URL,
			"JANUSLY_TOKEN":      "ignored-env-token",
			"JANUSLY_TOKEN_FILE": tokenPath,
		}))
	if code != 0 || gotAuth != "Bearer "+secretToken {
		t.Fatalf("token file precedence: code=%d auth=%q stderr=%q", code, gotAuth, stderr.String())
	}

	// HTTP 401/403/422/500 responses fail cleanly and NEVER echo the token even if the server reflects it.
	for _, tc := range []struct {
		status int
		body   string
		want   string
	}{
		{http.StatusUnauthorized, `{"error":{"code":"unauthorized","message":"bad bearer ` + secretToken + `"}}`, "HTTP 401 (unauthorized)"},
		{http.StatusForbidden, `{"error":{"code":"forbidden","message":"org.config.write required"}}`, "HTTP 403 (forbidden)"},
		{http.StatusUnprocessableEntity, `{"error":{"code":"catalog_sync_invalid","message":"unknown link target"}}`, "HTTP 422 (catalog_sync_invalid)"},
		{http.StatusInternalServerError, `{"error":{"code":"internal_error","message":"Internal error"}}`, "HTTP 500 (internal_error)"},
		{http.StatusFound, ``, "HTTP 302"},
		{http.StatusOK, `{"ok":true}`, "unexpected sync response payload"},
		{http.StatusOK, `<html></html>`, "unexpected non-JSON response"},
	} {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			if tc.status == http.StatusFound {
				w.Header().Set("Location", "https://evil.example/steal")
			}
			w.WriteHeader(tc.status)
			_, _ = w.Write([]byte(tc.body))
		}))
		stdout.Reset()
		stderr.Reset()
		code = Main(context.Background(), []string{"sync", "-f", "-", "--url", srv.URL, "--token", secretToken},
			strings.NewReader(validManifest), &stdout, &stderr, envMap(nil))
		srv.Close()
		if code == 0 {
			t.Fatalf("HTTP %d unexpectedly succeeded", tc.status)
		}
		if !strings.Contains(stderr.String(), tc.want) {
			t.Fatalf("HTTP %d stderr %q missing %q", tc.status, stderr.String(), tc.want)
		}
		if strings.Contains(stdout.String()+stderr.String(), secretToken) {
			t.Fatalf("HTTP %d leaked secret token in output", tc.status)
		}
	}
}

func TestHelpAndUsageExitCodes(t *testing.T) {
	var stdout, stderr bytes.Buffer
	if code := Main(context.Background(), []string{"--help"}, nil, &stdout, &stderr, nil); code != 0 || !strings.Contains(stdout.String(), "janusly catalog") {
		t.Fatalf("catalog --help: code=%d out=%q err=%q", code, stdout.String(), stderr.String())
	}
	stdout.Reset()
	stderr.Reset()
	if code := Main(context.Background(), []string{"sync", "--help"}, nil, &stdout, &stderr, nil); code != 0 || !strings.Contains(stdout.String(), "--dry-run") {
		t.Fatalf("catalog sync --help: code=%d out=%q err=%q", code, stdout.String(), stderr.String())
	}
	stdout.Reset()
	stderr.Reset()
	if code := Main(context.Background(), nil, nil, &stdout, &stderr, nil); code != 2 {
		t.Fatalf("catalog with no subcommand: code=%d", code)
	}
	if code := Main(context.Background(), []string{"unknown"}, nil, &stdout, &stderr, nil); code != 2 {
		t.Fatalf("catalog unknown: code=%d", code)
	}
	if code := Main(context.Background(), []string{"sync"}, nil, &stdout, &stderr, nil); code != 2 {
		t.Fatalf("catalog sync without -f: code=%d", code)
	}
	if code := Main(context.Background(), []string{"sync", "-f", "a.yaml", "extra"}, nil, &stdout, &stderr, nil); code != 2 {
		t.Fatalf("catalog sync with positional arg: code=%d", code)
	}
	if code := Main(context.Background(), []string{"sync", "-f", "a.yaml", "--token", "a", "--token-file", "b"}, nil, &stdout, &stderr, nil); code != 2 {
		t.Fatalf("catalog sync with both --token and --token-file: code=%d", code)
	}
}
