package mcpinstall

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BurntSushi/toml"

	"github.com/johnny4young/janusly/internal/hookbridge"
	"github.com/johnny4young/janusly/internal/hookwire"
)

func chdirTemp(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	orig, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chdir(dir); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chdir(orig) })
	return dir
}

func mapEnv(pairs map[string]string) func(string) string {
	return func(k string) string { return pairs[k] }
}

func TestNormalizeMCPURL(t *testing.T) {
	good := map[string]string{
		"https://janusly.example.com":         "https://janusly.example.com/mcp",
		"https://janusly.example.com/":        "https://janusly.example.com/mcp",
		"https://janusly.example.com/mcp":     "https://janusly.example.com/mcp",
		"https://janusly.example.com/mcp/":    "https://janusly.example.com/mcp",
		"https://janusly.example.com/sub":     "https://janusly.example.com/sub/mcp",
		"https://janusly.example.com/sub/mcp": "https://janusly.example.com/sub/mcp",
		"http://127.0.0.1:3001":               "http://127.0.0.1:3001/mcp",
		"http://[::1]:3001/mcp/":              "http://[::1]:3001/mcp",
	}
	for in, want := range good {
		got, err := NormalizeMCPURL(in)
		if err != nil || got != want {
			t.Errorf("NormalizeMCPURL(%q) = (%q, %v), want (%q, nil)", in, got, err, want)
		}
	}

	bad := []string{
		"",
		"http://localhost:3001",
		"http://janusly.example.com",
		"https://user:pass@janusly.example.com",
		"https://janusly.example.com?token=abc",
		"https://janusly.example.com#frag",
		"ftp://janusly.example.com",
	}
	for _, in := range bad {
		if got, err := NormalizeMCPURL(in); err == nil {
			t.Errorf("NormalizeMCPURL(%q) unexpectedly succeeded with %q", in, got)
		}
	}
}

func TestFlagValidationAndOAuthRules(t *testing.T) {
	cases := []struct {
		name string
		args []string
		want int
	}{
		{"missing target", []string{"install", "--url", "https://janusly.example.com"}, 2},
		{"unknown target", []string{"install", "--target", "windsurf", "--url", "https://janusly.example.com"}, 2},
		{"bad scope", []string{"install", "--target", "codex", "--scope", "global", "--url", "https://janusly.example.com"}, 2},
		{"bad name injection", []string{"install", "--target", "codex", "--name", "a]\n[evil", "--url", "https://janusly.example.com"}, 2},
		{"bad token-env", []string{"install", "--target", "codex", "--token-env", "bad-var", "--url", "https://janusly.example.com"}, 2},
		{"oauth and token-env", []string{"install", "--target", "codex", "--oauth", "--token-env", "MY_TOK", "--url", "https://janusly.example.com"}, 2},
		{"oauth cursor rejected", []string{"install", "--target", "cursor", "--oauth", "--url", "https://janusly.example.com"}, 2},
		{"oauth multi with cursor rejected", []string{"install", "--target", "claude-code,cursor", "--oauth", "--url", "https://janusly.example.com"}, 2},
		{"config with multi-target", []string{"install", "--target", "claude-code,cursor", "--config", "/tmp/x.json", "--url", "https://janusly.example.com"}, 2},
		{"http localhost refused", []string{"install", "--target", "claude-code", "--url", "http://localhost:3001"}, 2},
		{"extra positional arg", []string{"install", "--target", "claude-code", "--url", "https://janusly.example.com", "extra"}, 2},
		{"unknown subcommand", []string{"bogus"}, 2},
	}
	for _, tc := range cases {
		var out, errOut bytes.Buffer
		if code := Main(tc.args, &out, &errOut, mapEnv(nil)); code != tc.want {
			t.Errorf("%s: exit=%d, want %d (stderr=%q)", tc.name, code, tc.want, errOut.String())
		}
	}
}

func TestGoldenTargetsAndIdempotencyAndNoLiteralSecret(t *testing.T) {
	dir := chdirTemp(t)
	home := t.TempDir()
	const liveSecret = "jly_agent_super_secret_token_never_persist"
	env := mapEnv(map[string]string{
		"HOME":                home,
		"JANUSLY_URL":         "https://janusly.example.com/",
		DefaultTokenEnv:       liveSecret,
		DefaultCursorTokenEnv: liveSecret,
	})

	var out, errOut bytes.Buffer
	code := Main([]string{"install", "--target", "claude-code,cursor,codex"}, &out, &errOut, env)
	if code != 0 {
		t.Fatalf("install failed: code=%d stderr=%q stdout=%q", code, errOut.String(), out.String())
	}

	claudePath := filepath.Join(dir, ".mcp.json")
	cursorPath := filepath.Join(dir, ".cursor", "mcp.json")
	codexPath := filepath.Join(dir, ".codex", "config.toml")

	claudeBytes, err := os.ReadFile(claudePath)
	if err != nil {
		t.Fatal(err)
	}
	wantClaude := "{\n  \"mcpServers\": {\n    \"janusly\": {\n      \"headers\": {\n        \"Authorization\": \"Bearer ${" + DefaultTokenEnv + "}\"\n      },\n      \"type\": \"http\",\n      \"url\": \"https://janusly.example.com/mcp\"\n    }\n  }\n}\n"
	if string(claudeBytes) != wantClaude {
		t.Fatalf("claude-code golden mismatch:\ngot:\n%s\nwant:\n%s", claudeBytes, wantClaude)
	}

	cursorBytes, err := os.ReadFile(cursorPath)
	if err != nil {
		t.Fatal(err)
	}
	wantCursor := "{\n  \"mcpServers\": {\n    \"janusly\": {\n      \"headers\": {\n        \"Authorization\": \"Bearer ${env:" + DefaultCursorTokenEnv + "}\"\n      },\n      \"url\": \"https://janusly.example.com/mcp\"\n    }\n  }\n}\n"
	if string(cursorBytes) != wantCursor {
		t.Fatalf("cursor golden mismatch:\ngot:\n%s\nwant:\n%s", cursorBytes, wantCursor)
	}

	codexBytes, err := os.ReadFile(codexPath)
	if err != nil {
		t.Fatal(err)
	}
	wantCodex := "[mcp_servers.janusly]\nurl = \"https://janusly.example.com/mcp\"\nbearer_token_env_var = \"" + DefaultTokenEnv + "\"\n"
	if string(codexBytes) != wantCodex {
		t.Fatalf("codex golden mismatch:\ngot:\n%s\nwant:\n%s", codexBytes, wantCodex)
	}

	// Never persist literal secret tokens on disk or in output.
	for label, content := range map[string]string{
		"claude": string(claudeBytes), "cursor": string(cursorBytes), "codex": string(codexBytes),
		"stdout": out.String(), "stderr": errOut.String(),
	} {
		if strings.Contains(content, liveSecret) {
			t.Fatalf("%s leaked literal secret token", label)
		}
	}

	// Second run must be byte-identical for all three files.
	out.Reset()
	errOut.Reset()
	if code := Main([]string{"install", "--target", "claude-code,cursor,codex"}, &out, &errOut, env); code != 0 {
		t.Fatalf("second run failed: code=%d stderr=%q", code, errOut.String())
	}
	for path, first := range map[string][]byte{
		claudePath: claudeBytes, cursorPath: cursorBytes, codexPath: codexBytes,
	} {
		second, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(first, second) {
			t.Fatalf("%s changed on second run:\nfirst:\n%s\nsecond:\n%s", path, first, second)
		}
	}
}

func TestOAuthClaudeCodeAndCodexAndUserScopeClaudePrintsCommand(t *testing.T) {
	dir := chdirTemp(t)
	home := t.TempDir()
	env := mapEnv(map[string]string{"HOME": home})

	var out, errOut bytes.Buffer
	if code := Main([]string{"install", "--target", "claude-code,codex", "--oauth", "--url", "https://janusly.example.com/mcp"}, &out, &errOut, env); code != 0 {
		t.Fatalf("oauth install failed: code=%d stderr=%q", code, errOut.String())
	}
	claudeBytes, _ := os.ReadFile(filepath.Join(dir, ".mcp.json"))
	if strings.Contains(string(claudeBytes), "Authorization") || !strings.Contains(string(claudeBytes), `"type": "http"`) {
		t.Fatalf("unexpected oauth .mcp.json:\n%s", claudeBytes)
	}
	codexBytes, _ := os.ReadFile(filepath.Join(dir, ".codex", "config.toml"))
	if strings.Contains(string(codexBytes), "bearer_token_env_var") {
		t.Fatalf("oauth codex config must omit bearer_token_env_var:\n%s", codexBytes)
	}
	if !strings.Contains(errOut.String(), "codex mcp login janusly") {
		t.Fatalf("expected codex mcp login next step in stderr, got: %q", errOut.String())
	}

	// Claude Code --scope user without --config must NOT create ~/.claude.json.
	out.Reset()
	errOut.Reset()
	if code := Main([]string{"install", "--target", "claude-code", "--scope", "user", "--url", "https://janusly.example.com"}, &out, &errOut, env); code != 0 {
		t.Fatalf("claude user scope failed: code=%d stderr=%q", code, errOut.String())
	}
	if _, err := os.Stat(filepath.Join(home, ".claude.json")); !os.IsNotExist(err) {
		t.Fatal("~/.claude.json must not be created or edited without explicit --config")
	}
	if !strings.Contains(out.String(), `claude mcp add --scope user --transport http janusly 'https://janusly.example.com/mcp' --header 'Authorization: Bearer ${`+DefaultTokenEnv+`}'`) {
		t.Fatalf("expected official claude mcp add command in stdout, got: %q", out.String())
	}
}

func TestJSONMergePreservesSiblingsNullAndNoHTMLEscape(t *testing.T) {
	existing := []byte(`{
  "extraTop": 42,
  "mcpServers": {
    "other": {"command": "npx", "args": ["foo"]},
    "janusly": {
      "url": "https://old.example.com/mcp",
      "customFlag": true,
      "headers": {
        "X-Keep": "a&b<c>",
        "authorization": "Bearer stale"
      }
    }
  }
}`)
	out, err := mergeJSONConfig(existing, jsonClientClaudeCode, "janusly", "https://janusly.example.com/mcp", DefaultTokenEnv, false)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(out), `\u0026`) || strings.Contains(string(out), `\u003c`) {
		t.Fatalf("SetEscapeHTML(false) was not applied:\n%s", out)
	}
	var parsed map[string]any
	if err := json.Unmarshal(out, &parsed); err != nil {
		t.Fatal(err)
	}
	if parsed["extraTop"] != float64(42) {
		t.Fatalf("lost top-level key: %v", parsed)
	}
	servers := parsed["mcpServers"].(map[string]any)
	if _, ok := servers["other"]; !ok {
		t.Fatal("lost sibling MCP server")
	}
	j := servers["janusly"].(map[string]any)
	if j["customFlag"] != true || j["type"] != "http" {
		t.Fatalf("unexpected janusly entry: %v", j)
	}
	hdrs := j["headers"].(map[string]any)
	if hdrs["X-Keep"] != "a&b<c>" || hdrs["Authorization"] != "Bearer ${"+DefaultTokenEnv+"}" || len(hdrs) != 2 {
		t.Fatalf("unexpected headers: %v", hdrs)
	}

	// "mcpServers": null must be treated as empty object; non-object must fail.
	outNull, err := mergeJSONConfig([]byte(`{"mcpServers": null}`), jsonClientCursor, "janusly", "https://janusly.example.com/mcp", DefaultCursorTokenEnv, false)
	if err != nil || !strings.Contains(string(outNull), `"Bearer ${env:`+DefaultCursorTokenEnv+`}"`) {
		t.Fatalf("null mcpServers failed: err=%v out=%s", err, outNull)
	}
	if _, err := mergeJSONConfig([]byte(`{"mcpServers": ["bad"]}`), jsonClientCursor, "janusly", "https://janusly.example.com/mcp", DefaultCursorTokenEnv, false); err == nil {
		t.Fatal("non-object mcpServers must be rejected")
	}
	if _, err := mergeJSONConfig([]byte(`{"mcpServers": {"janusly": {"command": "janusly-mcp"}}}`), jsonClientClaudeCode, "janusly", "https://janusly.example.com/mcp", DefaultTokenEnv, false); err == nil {
		t.Fatal("existing stdio entry must be rejected instead of mixed with url")
	}
}

func TestCodexTOMLPreservesPoliciesCleansAuthAndRejectsAmbiguousSyntax(t *testing.T) {
	existing := `# Top comment
model = "gpt-5"

[mcp_servers.other]
url = "https://other.example.com/mcp"

[mcp_servers.janusly]
# Keep user safety policy
url = "https://old.example.com/mcp"
enabled = true
disabled_tools = ["workflows.save"]
default_tools_approval_mode = "ask"
http_headers = { Authorization = "Bearer literal_secret", "X-Team" = "platform" }
env_http_headers = { Authorization = "OLD_VAR" }
http_headers_helper = "/usr/local/bin/helper"
auth = "legacy"

[mcp_servers.janusly.tools."runs.start"]
approval_mode = "auto"
`
	merged, err := mergeCodexTOML([]byte(existing), "janusly", "https://janusly.example.com/mcp", DefaultTokenEnv, false)
	if err != nil {
		t.Fatalf("mergeCodexTOML failed: %v", err)
	}
	text := string(merged)
	if strings.Contains(text, "literal_secret") || strings.Contains(text, "OLD_VAR") || strings.Contains(text, "http_headers_helper") {
		t.Fatalf("conflicting credentials were not cleaned:\n%s", text)
	}
	if !strings.Contains(text, "# Keep user safety policy") || !strings.Contains(text, `disabled_tools = ["workflows.save"]`) ||
		!strings.Contains(text, `[mcp_servers.janusly.tools."runs.start"]`) || !strings.Contains(text, `approval_mode = "auto"`) {
		t.Fatalf("user policy or comments were lost:\n%s", text)
	}
	var parsed map[string]any
	if _, err := toml.Decode(text, &parsed); err != nil {
		t.Fatalf("merged TOML invalid: %v\n%s", err, text)
	}
	j := parsed["mcp_servers"].(map[string]any)["janusly"].(map[string]any)
	hdrs := j["http_headers"].(map[string]any)
	if hdrs["X-Team"] != "platform" || len(hdrs) != 1 {
		t.Fatalf("expected X-Team preserved and Authorization removed, got %v", hdrs)
	}
	if _, stillEnv := j["env_http_headers"]; stillEnv {
		t.Fatalf("empty env_http_headers should have been removed: %v", j)
	}

	// Ambiguous/non-canonical TOML shapes must be detected and safely rejected without writing duplicates.
	ambiguous := map[string]string{
		"inline under mcp_servers": "[mcp_servers]\njanusly = { url = \"https://old.example.com/mcp\" }\n",
		"dotted under mcp_servers": "[mcp_servers]\njanusly.url = \"https://old.example.com/mcp\"\n",
		"spaced table header":      "[ mcp_servers . janusly ]\nurl = \"https://old.example.com/mcp\"\n",
		"quoted parent header":     "[\"mcp_servers\".janusly]\nurl = \"https://old.example.com/mcp\"\n",
		"quoted name header":       "[mcp_servers.\"janusly\"]\nurl = \"https://old.example.com/mcp\"\n",
		"auth subtable conflict":   "[mcp_servers.janusly]\nurl = \"https://old.example.com/mcp\"\n[mcp_servers.janusly.auth]\ntype = \"oauth\"\n",
		"stdio command conflict":   "[mcp_servers.janusly]\ncommand = \"janusly-mcp\"\n",
	}
	for label, src := range ambiguous {
		if _, err := mergeCodexTOML([]byte(src), "janusly", "https://janusly.example.com/mcp", DefaultTokenEnv, false); err == nil {
			t.Errorf("%s: expected rejection, got nil", label)
		} else if !strings.Contains(err.Error(), "[mcp_servers.janusly]") {
			t.Errorf("%s: expected suggested snippet in error, got %q", label, err.Error())
		}
	}
}

func TestTwoPhaseMultiTargetNoPartialWriteOnPhase1Failure(t *testing.T) {
	dir := chdirTemp(t)
	if err := os.MkdirAll(filepath.Join(dir, ".codex"), 0o755); err != nil {
		t.Fatal(err)
	}
	// Make codex config invalid TOML so target #2 fails in Phase 1.
	badToml := []byte("[mcp_servers.janusly\nbroken = true\n")
	if err := os.WriteFile(filepath.Join(dir, ".codex", "config.toml"), badToml, 0o644); err != nil {
		t.Fatal(err)
	}

	var out, errOut bytes.Buffer
	code := Main([]string{"install", "--target", "claude-code,codex", "--url", "https://janusly.example.com"}, &out, &errOut, mapEnv(nil))
	if code == 0 {
		t.Fatal("expected failure when second target has invalid TOML")
	}
	if _, err := os.Stat(filepath.Join(dir, ".mcp.json")); !os.IsNotExist(err) {
		t.Fatal("target #1 (.mcp.json) must not be written when target #2 fails validation")
	}
}

func TestDryRunCursorWarningAndSymlinkPreservation(t *testing.T) {
	dir := chdirTemp(t)

	// Dry-run must not create files and warns on Cursor _TOKEN suffix.
	var out, errOut bytes.Buffer
	code := Main([]string{"install", "--target", "cursor", "--token-env", DefaultTokenEnv, "--dry-run", "--url", "https://janusly.example.com"}, &out, &errOut, mapEnv(nil))
	if code != 0 {
		t.Fatalf("dry-run failed: code=%d stderr=%q", code, errOut.String())
	}
	if !strings.Contains(errOut.String(), DefaultCursorTokenEnv) {
		t.Fatalf("expected cursor suffix warning in stderr, got: %q", errOut.String())
	}
	if _, err := os.Stat(filepath.Join(dir, ".cursor", "mcp.json")); !os.IsNotExist(err) {
		t.Fatal("--dry-run must not create files")
	}

	// Symlink preservation: writing through a symlink updates its target and keeps the symlink intact.
	realTarget := filepath.Join(t.TempDir(), "real-mcp.json")
	if err := os.WriteFile(realTarget, []byte(`{"mcpServers":{"other":{"url":"https://o.example.com"}}}`), 0o644); err != nil {
		t.Fatal(err)
	}
	linkPath := filepath.Join(dir, ".mcp.json")
	if err := os.Symlink(realTarget, linkPath); err != nil {
		t.Fatal(err)
	}
	out.Reset()
	errOut.Reset()
	if code := Main([]string{"install", "--target", "claude-code", "--url", "https://janusly.example.com"}, &out, &errOut, mapEnv(nil)); code != 0 {
		t.Fatalf("symlink install failed: code=%d stderr=%q", code, errOut.String())
	}
	info, err := os.Lstat(linkPath)
	if err != nil || info.Mode()&os.ModeSymlink == 0 {
		t.Fatalf(".mcp.json symlink was replaced instead of preserved: err=%v mode=%v", err, info)
	}
	updated, err := os.ReadFile(realTarget)
	if err != nil || !strings.Contains(string(updated), `"janusly"`) || !strings.Contains(string(updated), `"other"`) {
		t.Fatalf("symlink target not updated cleanly: err=%v content=%s", err, updated)
	}
}

func TestPrintedClaudeCommandQuotesShellMetacharacters(t *testing.T) {
	mcpURL, err := NormalizeMCPURL("https://ex$(id).com/a;b")
	if err != nil {
		t.Fatal(err)
	}
	got := claudeUserAddCommand("janusly", mcpURL, "T", false)
	if !strings.Contains(got, " 'https://ex$(id).com/a;b/mcp' ") {
		t.Fatalf("URL must be single-quoted for the shell: %s", got)
	}
}

func TestInvalidCodexTOMLErrorOmitsConfigText(t *testing.T) {
	_, err := mergeCodexTOML([]byte("token = deadbeefcafebabe1234abcd\n"), "janusly", "https://janusly.example.com/mcp", "T", false)
	if err == nil || strings.Contains(err.Error(), "deadbeef") || !strings.Contains(err.Error(), "line 1") {
		t.Fatalf("error must give the line without echoing config text: %v", err)
	}
}

func TestDryRunPrintsOnlyTheJanuslyEntry(t *testing.T) {
	dir := chdirTemp(t)
	const secret = "ghp_literal_secret_in_another_entry"
	codex := filepath.Join(dir, ".codex", "config.toml")
	if err := os.MkdirAll(filepath.Dir(codex), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(codex, []byte("[mcp_servers.gh]\nurl = \"https://gh.example.com\"\nhttp_headers = { Authorization = \"Bearer "+secret+"\" }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	var out, errOut bytes.Buffer
	if code := Main([]string{"install", "--target", "codex", "--dry-run", "--url", "https://janusly.example.com"}, &out, &errOut, mapEnv(nil)); code != 0 {
		t.Fatalf("dry-run failed: code=%d stderr=%q", code, errOut.String())
	}
	if strings.Contains(out.String(), secret) || !strings.Contains(out.String(), "[mcp_servers.janusly]") {
		t.Fatalf("dry-run must print the Janusly entry and nothing else from the file:\n%s", out.String())
	}
}

func TestDefaultTokenEnvIsNotTheHookToken(t *testing.T) {
	for _, target := range []string{hookwire.RuntimeClaudeCode, hookwire.RuntimeCodex, hookwire.RuntimeCursor} {
		if got := tokenEnvForTarget(Options{}, target); got == hookbridge.TokenEnv {
			t.Errorf("%s defaults to the hooks' report-only %s", target, got)
		}
	}
}

func TestCodexUserScopeHonorsCodexHome(t *testing.T) {
	chdirTemp(t)
	home, codexHome := t.TempDir(), t.TempDir()
	env := mapEnv(map[string]string{"HOME": home, "CODEX_HOME": codexHome})
	var out, errOut bytes.Buffer
	if code := Main([]string{"install", "--target", "codex", "--scope", "user", "--url", "https://janusly.example.com"}, &out, &errOut, env); code != 0 {
		t.Fatalf("install failed: code=%d stderr=%q", code, errOut.String())
	}
	if _, err := os.Stat(filepath.Join(codexHome, "config.toml")); err != nil {
		t.Fatalf("expected config in CODEX_HOME: %v", err)
	}
	if _, err := os.Stat(filepath.Join(home, ".codex")); !os.IsNotExist(err) {
		t.Fatal("must not write ~/.codex when CODEX_HOME is set")
	}
}

func TestTargetsSharingOneFileAreRefusedBeforeWriting(t *testing.T) {
	dir := chdirTemp(t)
	if err := os.WriteFile(filepath.Join(dir, ".mcp.json"), []byte("{}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(dir, ".cursor"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("../.mcp.json", filepath.Join(dir, ".cursor", "mcp.json")); err != nil {
		t.Fatal(err)
	}
	var out, errOut bytes.Buffer
	if code := Main([]string{"install", "--target", "claude-code,cursor", "--url", "https://janusly.example.com"}, &out, &errOut, mapEnv(nil)); code == 0 {
		t.Fatal("two targets resolving to one file must be refused")
	}
	if got, _ := os.ReadFile(filepath.Join(dir, ".mcp.json")); string(got) != "{}\n" {
		t.Fatalf("shared file was written: %s", got)
	}
}

func TestInlineHeaderParseErrorOmitsEntryText(t *testing.T) {
	_, _, err := stripAuthFromInlineHeaderTable("http_headers", "{ Bearer_sekret }", "")
	if err == nil || strings.Contains(err.Error(), "sekret") {
		t.Fatalf("error must not echo entry text: %v", err)
	}
}
