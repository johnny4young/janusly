package tools

import (
	"context"
	"encoding/json"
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

	// Path traversal and bad inputs must be rejected before egress.
	egressed := false
	guardDeps := &IntegrationDeps{
		Gate: func(_ context.Context, _, _, _ string, _ int) (string, string) { return "tok", "" },
		Fetch: func(_ context.Context, _, _ string, _ map[string]string, _ []byte, _ int) (int, string, string) {
			egressed = true
			return 200, "{}", ""
		},
	}
	for _, tc := range []struct {
		tool  string
		input map[string]any
	}{
		{"github.list_pull_requests", map[string]any{"credential": "gh", "owner": "..", "repo": "janusly"}},
		{"github.get_pull_request", map[string]any{"credential": "gh", "owner": "a", "repo": "b", "pullNumber": 1.5}},
		{"github.create_comment", map[string]any{"credential": "gh", "owner": "a", "repo": "b", "issueNumber": 1, "body": "   "}},
		{"github.add_labels", map[string]any{"credential": "gh", "owner": "a", "repo": "b", "issueNumber": 1, "labels": []any{}}},
		{"github.list_commits", map[string]any{"credential": "gh", "owner": "a", "repo": "b", "since": "not-a-date"}},
	} {
		res := ExecuteIntegrationTool(ctx, tc.tool, tc.input, guardDeps)
		if res["ok"] != false || egressed {
			t.Fatalf("%s invalid input should fail before egress: egressed=%v res=%+v", tc.tool, egressed, res)
		}
	}
}
