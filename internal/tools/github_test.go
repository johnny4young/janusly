package tools

import (
	"context"
	"encoding/json"
	"maps"
	"strings"
	"testing"
)

func TestGitHubSuiteTools(t *testing.T) {
	ctx := context.Background()
	reg := NewRegistry()

	readTools := []string{"github.list_pull_requests", "github.get_pull_request", "github.list_issues", "github.list_commits"}
	writeTools := []string{"github.create_comment", "github.add_labels"}
	for _, entry := range reg.CatalogEntries() {
		for _, r := range readTools {
			if entry.Name == r && entry.WriteSide {
				t.Fatalf("%s must be read-side", r)
			}
		}
		for _, w := range writeTools {
			if entry.Name == w && !entry.WriteSide {
				t.Fatalf("%s must be write-side", w)
			}
		}
	}

	var gotMethod, gotURL string
	var gotBody []byte
	var gatedKind, gatedTool string

	makeDeps := func(status int, responseBody string) *IntegrationDeps {
		return &IntegrationDeps{
			Gate: func(_ context.Context, tool, kind, _ string, _ int) (string, string) {
				gatedTool, gatedKind = tool, kind
				return "ghp_test_secret_1234", ""
			},
			Fetch: func(_ context.Context, method, target string, headers map[string]string, body []byte, _ int) (int, string, string) {
				gotMethod, gotURL, gotBody = method, target, body
				if headers["authorization"] != "Bearer ghp_test_secret_1234" || headers["user-agent"] != "janusly" {
					t.Errorf("unexpected headers: %+v", headers)
				}
				return status, responseBody, ""
			},
		}
	}

	// 1. github.list_pull_requests
	prList := ExecuteIntegrationTool(ctx, "github.list_pull_requests", map[string]any{
		"credential": "gh", "owner": "johnny4young", "repo": "janusly", "state": "open", "perPage": 10, "base": "main",
	}, makeDeps(200, `[{"number":203,"title":"Solo approvals","state":"open","draft":false,"html_url":"https://github.com/johnny4young/janusly/pull/203","user":{"login":"johnny4young"},"labels":[{"name":"enhancement"}],"head":{"ref":"feat/a"},"base":{"ref":"main"},"created_at":"2026-12-01T00:00:00Z","updated_at":"2026-12-01T01:00:00Z"}]`))
	if prList["ok"] != true || gotMethod != "GET" || !strings.Contains(gotURL, "/repos/johnny4young/janusly/pulls?") || !strings.Contains(gotURL, "per_page=10") || !strings.Contains(gotURL, "base=main") {
		t.Fatalf("list_pull_requests failed: method=%s url=%s res=%+v", gotMethod, gotURL, prList)
	}
	if gatedKind != "github_token" || gatedTool != "github.list_pull_requests" {
		t.Fatalf("unexpected gate: %s %s", gatedTool, gatedKind)
	}

	// 2. github.get_pull_request
	prDetail := ExecuteIntegrationTool(ctx, "github.get_pull_request", map[string]any{
		"credential": "gh", "owner": "johnny4young", "repo": "janusly", "pullNumber": 203,
	}, makeDeps(200, `{"number":203,"title":"Solo approvals","body":"Details","state":"open","draft":false,"merged":false,"mergeable":true,"html_url":"https://github.com/johnny4young/janusly/pull/203","user":{"login":"johnny4young"},"labels":[],"additions":50,"deletions":10,"changed_files":4,"head":{"ref":"feat/a","sha":"abc123"},"base":{"ref":"main"}}`))
	if prDetail["ok"] != true || gotURL != "https://api.github.com/repos/johnny4young/janusly/pulls/203" {
		t.Fatalf("get_pull_request failed: url=%s res=%+v", gotURL, prDetail)
	}

	// 3. github.list_issues filters out pull_request items
	issueList := ExecuteIntegrationTool(ctx, "github.list_issues", map[string]any{
		"credential": "gh", "owner": "johnny4young", "repo": "janusly", "labels": []any{"bug", "p1"}, "since": "2026-11-01T00:00:00Z",
	}, makeDeps(200, `[{"number":1,"title":"Real issue","state":"open","html_url":"https://github.com/x/y/issues/1","user":{"login":"a"},"labels":[{"name":"bug"}]},{"number":2,"title":"PR disguised as issue","state":"open","pull_request":{"url":"https://api.github.com/x/y/pulls/2"}}]`))
	if issueList["ok"] != true || !strings.Contains(gotURL, "labels=bug%2Cp1") {
		t.Fatalf("list_issues failed: url=%s res=%+v", gotURL, issueList)
	}
	if count := issueList["result"].(map[string]any)["count"]; count != 1 {
		t.Fatalf("list_issues must exclude pull requests, got count=%v", count)
	}

	// 4. github.list_commits
	commits := ExecuteIntegrationTool(ctx, "github.list_commits", map[string]any{
		"credential": "gh", "owner": "johnny4young", "repo": "janusly", "sha": "main", "perPage": 5,
	}, makeDeps(200, `[{"sha":"deadbeef","html_url":"https://github.com/x/y/commit/deadbeef","author":{"login":"johnny4young"},"commit":{"message":"feat: ship\n\nmore details","author":{"name":"Johnny","date":"2026-12-01T00:00:00Z"}}}]`))
	if commits["ok"] != true || !strings.Contains(gotURL, "/commits?") || !strings.Contains(gotURL, "sha=main") {
		t.Fatalf("list_commits failed: url=%s res=%+v", gotURL, commits)
	}

	// 5. github.create_comment
	comment := ExecuteIntegrationTool(ctx, "github.create_comment", map[string]any{
		"credential": "gh", "owner": "johnny4young", "repo": "janusly", "issueNumber": 203, "body": "Looks good!",
	}, makeDeps(201, `{"id":98765,"html_url":"https://github.com/x/y/issues/203#issuecomment-98765","body":"Looks good!","user":{"login":"bot"},"created_at":"2026-12-01T02:00:00Z"}`))
	if comment["ok"] != true || gotMethod != "POST" || gotURL != "https://api.github.com/repos/johnny4young/janusly/issues/203/comments" {
		t.Fatalf("create_comment failed: method=%s url=%s res=%+v", gotMethod, gotURL, comment)
	}
	var sentComment map[string]any
	_ = json.Unmarshal(gotBody, &sentComment)
	if sentComment["body"] != "Looks good!" {
		t.Fatalf("comment payload: %s", gotBody)
	}

	// 6. github.add_labels
	labels := ExecuteIntegrationTool(ctx, "github.add_labels", map[string]any{
		"credential": "gh", "owner": "johnny4young", "repo": "janusly", "issueNumber": 203, "labels": []any{"triage", "ready"},
	}, makeDeps(200, `[{"name":"triage"},{"name":"ready"}]`))
	if labels["ok"] != true || gotMethod != "POST" || gotURL != "https://api.github.com/repos/johnny4young/janusly/issues/203/labels" {
		t.Fatalf("add_labels failed: method=%s url=%s res=%+v", gotMethod, gotURL, labels)
	}
}

func githubTestInput(extra map[string]any) map[string]any {
	input := map[string]any{"credential": "gh", "owner": "a", "repo": "b"}
	maps.Copy(input, extra)
	return input
}

func TestGitHubToolsRejectInvalidInputBeforeEgress(t *testing.T) {
	for _, tc := range []struct {
		name  string
		tool  string
		input map[string]any
	}{
		{"traversal owner", "github.list_pull_requests", map[string]any{"credential": "gh", "owner": "..", "repo": "janusly"}},
		{"slash in repo", "github.list_commits", map[string]any{"credential": "gh", "owner": "a", "repo": "b/c"}},
		{"invalid state", "github.list_pull_requests", githubTestInput(map[string]any{"state": "merged"})},
		{"perPage over max", "github.list_issues", githubTestInput(map[string]any{"perPage": 101})},
		{"page zero", "github.list_commits", githubTestInput(map[string]any{"page": 0})},
		{"fractional pullNumber", "github.get_pull_request", githubTestInput(map[string]any{"pullNumber": 1.5})},
		{"zero pullNumber", "github.get_pull_request", githubTestInput(map[string]any{"pullNumber": 0})},
		{"labels with CRLF", "github.list_issues", githubTestInput(map[string]any{"labels": "bug\r\nx"})},
		{"blank comment", "github.create_comment", githubTestInput(map[string]any{"issueNumber": 1, "body": "   "})},
		{"comment over GitHub limit", "github.create_comment", githubTestInput(map[string]any{"issueNumber": 1, "body": strings.Repeat("é", githubBodyMaxRunes+1)})},
		{"issue body over GitHub limit", "github.create_issue", githubTestInput(map[string]any{"title": "t", "body": strings.Repeat("é", githubBodyMaxRunes+1)})},
		{"empty labels", "github.add_labels", githubTestInput(map[string]any{"issueNumber": 1, "labels": []any{}})},
		{"empty typed labels", "github.add_labels", githubTestInput(map[string]any{"issueNumber": 1, "labels": []string{}})},
		{"invalid since", "github.list_commits", githubTestInput(map[string]any{"since": "not-a-date"})},
	} {
		t.Run(tc.name, func(t *testing.T) {
			egressed := false
			deps := &IntegrationDeps{
				Gate: func(_ context.Context, _, _, _ string, _ int) (string, string) { return "tok", "" },
				Fetch: func(_ context.Context, _, _ string, _ map[string]string, _ []byte, _ int) (int, string, string) {
					egressed = true
					return 200, "[]", ""
				},
			}
			res := ExecuteIntegrationTool(context.Background(), tc.tool, tc.input, deps)
			if res["ok"] != false || egressed {
				t.Fatalf("want failure before egress: egressed=%v res=%+v", egressed, res)
			}
		})
	}
}

func TestGitHubToolsFailureEnvelopes(t *testing.T) {
	const secret = "ghp_failure_secret_5678"
	for _, tc := range []struct {
		name      string
		tool      string
		extra     map[string]any
		status    int
		body      string
		transport string
		wantError string
		wantCap   int
	}{
		{name: "github message passes through", tool: "github.create_comment", extra: map[string]any{"issueNumber": 1, "body": "hi"},
			status: 422, body: `{"message":"Validation Failed","documentation_url":"https://docs.github.com"}`, wantError: "github responded 422: Validation Failed"},
		{name: "bare status without message", tool: "github.get_pull_request", extra: map[string]any{"pullNumber": 7},
			status: 404, body: `not json`, wantError: "github responded 404", wantCap: githubResponseMaxBytes},
		{name: "invalid list JSON", tool: "github.list_issues", status: 200, body: `{"not":"a list"}`, wantError: "github returned invalid issue list JSON"},
		{name: "invalid commit list JSON", tool: "github.list_commits", status: 200, body: `[`, wantError: "github returned invalid commit list JSON"},
		{name: "oversized list body", tool: "github.list_pull_requests", extra: map[string]any{"perPage": 100},
			transport: "HTTP response exceeds maxResponseBytes after 8388609 bytes (cap 8388608)",
			wantError: "github response exceeded 8388608 bytes", wantCap: githubListResponseMaxBytes},
		{name: "transport failure", tool: "github.list_commits", transport: "dial tcp: connection refused", wantError: "network error calling github"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var gotCap int
			deps := &IntegrationDeps{
				Gate: func(_ context.Context, _, _, _ string, _ int) (string, string) { return secret, "" },
				Fetch: func(_ context.Context, _, _ string, _ map[string]string, _ []byte, maxBytes int) (int, string, string) {
					gotCap = maxBytes
					return tc.status, tc.body, tc.transport
				},
			}
			res := ExecuteIntegrationTool(context.Background(), tc.tool, githubTestInput(tc.extra), deps)
			if res["ok"] != false || res["error"] != tc.wantError {
				t.Fatalf("error = %v, want %q (res=%+v)", res["error"], tc.wantError, res)
			}
			if tc.status >= 300 && res["statusCode"] != tc.status {
				t.Fatalf("statusCode = %v, want %d", res["statusCode"], tc.status)
			}
			if tc.wantCap != 0 && gotCap != tc.wantCap {
				t.Fatalf("response cap = %d, want %d", gotCap, tc.wantCap)
			}
			raw, _ := json.Marshal(res)
			if strings.Contains(string(raw), secret) {
				t.Fatalf("failure envelope leaks the token: %s", raw)
			}
		})
	}
}

func TestGitHubListReceiptsReportPageWindow(t *testing.T) {
	gate := func(_ context.Context, _, _, _ string, _ int) (string, string) { return "tok", "" }
	var gotURL string
	res := ExecuteIntegrationTool(context.Background(), "github.list_issues", githubTestInput(map[string]any{"perPage": 2, "page": 3}), &IntegrationDeps{
		Gate: gate,
		Fetch: func(_ context.Context, _, target string, _ map[string]string, _ []byte, _ int) (int, string, string) {
			gotURL = target
			return 200, `[{"number":1,"pull_request":{}},{"number":2,"pull_request":{}}]`, ""
		},
	})
	if res["ok"] != true || !strings.Contains(gotURL, "page=3") || !strings.Contains(gotURL, "per_page=2") {
		t.Fatalf("list_issues: url=%s res=%+v", gotURL, res)
	}
	result := res["result"].(map[string]any)
	if result["count"] != 0 || result["scanned"] != 2 || result["hasMore"] != true || result["page"] != int64(3) {
		t.Fatalf("a page of only pull requests must still report hasMore: %+v", result)
	}

	res = ExecuteIntegrationTool(context.Background(), "github.add_labels", githubTestInput(map[string]any{"issueNumber": 4, "labels": []string{"triage"}}), &IntegrationDeps{
		Gate: gate,
		Fetch: func(_ context.Context, _, _ string, _ map[string]string, body []byte, _ int) (int, string, string) {
			if string(body) != `{"labels":["triage"]}` {
				t.Errorf("labels payload = %s", body)
			}
			return 200, `[{"name":"triage"}]`, ""
		},
	})
	if res["ok"] != true {
		t.Fatalf("add_labels with []string: %+v", res)
	}
}
