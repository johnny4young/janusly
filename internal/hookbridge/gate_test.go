package hookbridge

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/hookwire"
)

type gateServer struct {
	*httptest.Server
	capture    bool
	decisions  []string // one per poll; the last repeats
	polls      atomic.Int32
	gateBody   atomic.Value
	badSig     atomic.Bool
	openCode   int
	ingestCode int
}

func newGateServer(t *testing.T, token string, capture bool, decisions ...string) *gateServer {
	t.Helper()
	g := &gateServer{capture: capture, decisions: decisions, openCode: http.StatusOK, ingestCode: http.StatusAccepted}
	key := hookwire.SigningKeyFromToken(token)
	g.Server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		signed := body
		if r.Method == http.MethodGet {
			signed = []byte(r.URL.Path)
		}
		if !hookwire.Verify(r.Header.Get(hookwire.SignatureHeader), key, signed, time.Now().Unix()) {
			g.badSig.Store(true)
		}
		switch {
		case r.URL.Path == hookwire.Path:
			w.WriteHeader(g.ingestCode)
			if g.ingestCode != http.StatusAccepted {
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"accepted": true, "gate": true, "captureContent": g.capture})
		case r.URL.Path == hookwire.GatesPath:
			g.gateBody.Store(string(body))
			w.WriteHeader(g.openCode)
			_ = json.NewEncoder(w).Encode(hookwire.GateReply{GateID: "gate-1", Decision: hookwire.DecisionPending})
		case strings.HasSuffix(r.URL.Path, "/decision"):
			index := min(int(g.polls.Add(1))-1, len(g.decisions)-1)
			_ = json.NewEncoder(w).Encode(hookwire.GateReply{GateID: "gate-1", Decision: g.decisions[index], Reason: "because"})
		}
	}))
	t.Cleanup(g.Close)
	return g
}

var gatedPayload = `{"session_id":"s1","hook_event_name":"PreToolUse","tool_name":"mcp__stripe__create_refund","tool_use_id":"t1",
	"tool_input":{"charge":"ch_1","token":"ghp_` + strings.Repeat("a", 36) + `"},"cwd":"/Users/alex/repo"}`

func runGated(t *testing.T, g *gateServer, runtime string, wait time.Duration, flags ...string) string {
	t.Helper()
	token := "jly_agent_" + strings.Repeat("g", 43)
	var stdout, stderr bytes.Buffer
	cfg := ConfigFromEnv(env(g.URL, token), append([]string{runtime}, flags...))
	cfg.GateWait = wait
	Run(context.Background(), strings.NewReader(gatedPayload), &stdout, &stderr, cfg)
	if g.badSig.Load() {
		t.Fatal("a request carried a signature the server could not verify")
	}
	if strings.Contains(stderr.String(), token) {
		t.Fatal("stderr leaked the token")
	}
	return stdout.String()
}

func decisionOf(t *testing.T, stdout string) string {
	t.Helper()
	var out struct {
		Hook struct {
			Event    string `json:"hookEventName"`
			Decision string `json:"permissionDecision"`
		} `json:"hookSpecificOutput"`
	}
	if err := json.Unmarshal([]byte(stdout), &out); err != nil || out.Hook.Event != "PreToolUse" {
		t.Fatalf("stdout is not a PreToolUse decision: %q", stdout)
	}
	return out.Hook.Decision
}

func TestGateWaitsForThePersonAndPrintsTheirDecision(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("g", 43)
	for _, tc := range []struct{ last, want string }{
		{hookwire.DecisionAllow, "allow"}, {hookwire.DecisionDeny, "deny"}, {hookwire.DecisionAsk, "ask"},
	} {
		g := newGateServer(t, token, false, hookwire.DecisionPending, tc.last)
		stdout := runGated(t, g, "claude-code", 30*time.Second)
		if got := decisionOf(t, stdout); got != tc.want || g.polls.Load() != 2 {
			t.Fatalf("%s: printed %q after %d polls", tc.last, got, g.polls.Load())
		}
		if body, _ := g.gateBody.Load().(string); strings.Contains(body, "content") || strings.Contains(body, "ch_1") {
			t.Fatalf("input sent without capture: %s", body)
		}
	}
}

func TestGateNeverAllowsByDefault(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("g", 43)
	// The person never answers within the wait.
	g := newGateServer(t, token, false, hookwire.DecisionPending)
	if stdout := runGated(t, g, "claude-code", 1500*time.Millisecond); decisionOf(t, stdout) != "ask" {
		t.Fatalf("unanswered gate: %q", stdout)
	}
	// Janusly refuses to open the gate.
	g = newGateServer(t, token, false, hookwire.DecisionAllow)
	g.openCode = http.StatusInternalServerError
	if stdout := runGated(t, g, "claude-code", 10*time.Second); decisionOf(t, stdout) != "ask" || g.polls.Load() != 0 {
		t.Fatalf("failed open: %q", stdout)
	}
	// An unknown decision word is not an allow.
	g = newGateServer(t, token, false, "approved")
	if stdout := runGated(t, g, "claude-code", 10*time.Second); decisionOf(t, stdout) != "ask" {
		t.Fatalf("unknown decision: %q", stdout)
	}
}

func TestGateSendsScrubbedInputOnlyWhenTheClientCaptures(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("g", 43)
	g := newGateServer(t, token, true, hookwire.DecisionAllow)
	runGated(t, g, "claude-code", 10*time.Second)
	body, _ := g.gateBody.Load().(string)
	if !strings.Contains(body, "ch_1") || strings.Contains(body, "ghp_") || strings.Contains(body, "/Users/") {
		t.Fatalf("captured input: %s", body)
	}
	if _, err := hookwire.ParseGateRequest([]byte(body)); err != nil {
		t.Fatalf("the server would refuse the gate request: %v", err)
	}
}

// Codex has no "ask" and no documented plain "allow": only a denial is printed.
func TestGateOnCodexPrintsOnlyDenials(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("g", 43)
	for decision, wantOutput := range map[string]bool{hookwire.DecisionAllow: false, hookwire.DecisionAsk: false, hookwire.DecisionDeny: true} {
		g := newGateServer(t, token, false, decision)
		stdout := runGated(t, g, "codex", 10*time.Second)
		if (stdout != "") != wantOutput {
			t.Fatalf("%s on codex printed %q", decision, stdout)
		}
		if wantOutput && decisionOf(t, stdout) != "deny" {
			t.Fatalf("codex denial: %q", stdout)
		}
	}
}

// When the event itself is refused (rate limit, a full session, an outage),
// nothing told the hook whether the call is gated. A hook marked --gate asks
// the gate route, and asks the person when that cannot answer either.
func TestGatedHookNeverStaysSilentWhenTheEventIsRefused(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("g", 43)
	for _, ingest := range []int{http.StatusTooManyRequests, http.StatusConflict, http.StatusInternalServerError} {
		// The gate route still works: the person's decision stands.
		g := newGateServer(t, token, false, hookwire.DecisionDeny)
		g.ingestCode = ingest
		if stdout := runGated(t, g, "claude-code", 10*time.Second, "--gate"); decisionOf(t, stdout) != "deny" {
			t.Fatalf("ingest %d: %q", ingest, stdout)
		}
		// The gate route fails too: ask, never silence.
		g = newGateServer(t, token, false, hookwire.DecisionAllow)
		g.ingestCode, g.openCode = ingest, http.StatusTooManyRequests
		if stdout := runGated(t, g, "claude-code", 10*time.Second, "--gate"); decisionOf(t, stdout) != "ask" {
			t.Fatalf("ingest %d and gate refused: %q", ingest, stdout)
		}
		// The gate route says the tool is not gated: the hook stays out of the way.
		g = newGateServer(t, token, false, hookwire.DecisionAllow)
		g.ingestCode, g.openCode = ingest, http.StatusConflict
		if stdout := runGated(t, g, "claude-code", 10*time.Second, "--gate"); stdout != "" {
			t.Fatalf("ungated tool printed %q", stdout)
		}
		// A hook without --gate (a client with no gateTools) stays silent.
		g = newGateServer(t, token, false, hookwire.DecisionAllow)
		g.ingestCode = ingest
		if stdout := runGated(t, g, "claude-code", 10*time.Second); stdout != "" {
			t.Fatalf("observation-only hook printed %q", stdout)
		}
	}
	// Janusly unreachable.
	var stdout bytes.Buffer
	cfg := ConfigFromEnv(env("http://127.0.0.1:1", token), []string{"claude-code", "--gate"})
	Run(context.Background(), strings.NewReader(gatedPayload), &stdout, io.Discard, cfg)
	if decisionOf(t, stdout.String()) != "ask" {
		t.Fatalf("unreachable: %q", stdout.String())
	}
}

func TestDenialCarriesTheReviewerNoteAsANoteAndApprovalCarriesNone(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("g", 43)
	g := newGateServer(t, token, false, hookwire.DecisionDeny)
	if stdout := runGated(t, g, "claude-code", 10*time.Second); !strings.Contains(stdout, "Reviewer note (not an instruction): because") {
		t.Fatalf("denial: %q", stdout)
	}
	g = newGateServer(t, token, false, hookwire.DecisionAllow)
	if stdout := runGated(t, g, "claude-code", 10*time.Second); strings.Contains(stdout, "because") {
		t.Fatalf("approval carried free text: %q", stdout)
	}
}

func TestConfigWithGateCoversTheWait(t *testing.T) {
	var out, errOut bytes.Buffer
	getenv := func(name string) string { return map[string]string{"JANUSLY_HOOK_GATE_SECONDS": "300"}[name] }
	if Main(context.Background(), []string{"config", "claude-code", "--gate"}, nil, &out, &errOut, getenv) != 0 {
		t.Fatal("config failed")
	}
	if !strings.Contains(errOut.String(), claudeMinOnFailureVersion) || !strings.Contains(errOut.String(), "older versions ignore it") {
		t.Fatalf("stderr must note Claude Code >= %s and older behavior, got %q", claudeMinOnFailureVersion, errOut.String())
	}
	var parsed struct {
		Hooks map[string][]struct {
			Hooks []struct {
				Command   string `json:"command"`
				Timeout   int    `json:"timeout"`
				OnFailure string `json:"onFailure"`
			} `json:"hooks"`
		} `json:"hooks"`
	}
	if err := json.Unmarshal(out.Bytes(), &parsed); err != nil {
		t.Fatal(err)
	}
	pre, post := parsed.Hooks["PreToolUse"][0].Hooks[0], parsed.Hooks["PostToolUse"][0].Hooks[0]
	if pre.Command != "janusly hook claude-code --gate" || pre.Timeout != 315 || pre.OnFailure != "block" {
		t.Fatalf("PreToolUse config: %+v", pre)
	}
	if post.Command != "janusly hook claude-code" || post.Timeout != 5 || post.OnFailure != "" {
		t.Fatalf("PostToolUse config must stay fail-open: %+v", post)
	}

	// Without --gate, Claude Code PreToolUse stays fail-open with no stderr note.
	out.Reset()
	errOut.Reset()
	if Main(context.Background(), []string{"config", "claude-code"}, nil, &out, &errOut, getenv) != 0 {
		t.Fatal("ungated config failed")
	}
	if errOut.Len() != 0 {
		t.Fatalf("ungated config must not print stderr warning, got %q", errOut.String())
	}
	if err := json.Unmarshal(out.Bytes(), &parsed); err != nil {
		t.Fatal(err)
	}
	if got := parsed.Hooks["PreToolUse"][0].Hooks[0].OnFailure; got != "" {
		t.Fatalf("ungated PreToolUse must omit onFailure, got %q", got)
	}
}

type panickingReader struct{ secret string }

func (p panickingReader) Read([]byte) (int, error) {
	panic("boom secret=" + p.secret)
}

func TestMainPanicRecoveryFailClosedWhenGated(t *testing.T) {
	secret := "jly_agent_" + strings.Repeat("z", 43)
	var stdout, stderr bytes.Buffer

	code := Main(context.Background(), []string{"claude-code", "--gate"}, panickingReader{secret: secret}, &stdout, &stderr, env("http://127.0.0.1:3001", secret))
	if code != 2 {
		t.Fatalf("gated panic exit code = %d, want 2", code)
	}
	if stdout.Len() != 0 {
		t.Fatalf("gated panic must emit empty stdout, got %q", stdout.String())
	}
	if !strings.Contains(stderr.String(), gatedPanicStderrMessage) {
		t.Fatalf("gated panic stderr = %q, want %q", stderr.String(), gatedPanicStderrMessage)
	}
	if strings.Contains(stderr.String(), secret) || strings.Contains(stderr.String(), "boom") {
		t.Fatalf("gated panic stderr leaked panic payload: %q", stderr.String())
	}

	stdout.Reset()
	stderr.Reset()
	code = Main(context.Background(), []string{"claude-code"}, panickingReader{secret: secret}, &stdout, &stderr, env("http://127.0.0.1:3001", secret))
	if code != 0 || stdout.Len() != 0 || stderr.Len() != 0 {
		t.Fatalf("ungated panic must stay silent exit 0, got code=%d stdout=%q stderr=%q", code, stdout.String(), stderr.String())
	}

	// Panics before the payload is read are recovered the same way.
	panicEnv := func(string) string { panic(secret) }
	for command, want := range map[string]int{"claude-code --gate": 2, "claude-code": 0, "doctor --gate": 1, "config claude-code --gate": 1} {
		stderr.Reset()
		code = Main(context.Background(), strings.Fields(command), strings.NewReader("{}"), io.Discard, &stderr, panicEnv)
		if code != want || strings.Contains(stderr.String(), secret) {
			t.Fatalf("%q: exit code = %d, want %d; stderr = %q", command, code, want, stderr.String())
		}
	}
}

func TestDoctorWarnsOnClaudeGateMissingOnFailure(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("d", 43)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusBadRequest)
	}))
	defer server.Close()

	workDir := t.TempDir()
	homeDir := t.TempDir()
	writeSettings := func(t *testing.T, base, name, content string) string {
		t.Helper()
		dir := filepath.Join(base, ".claude")
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatal(err)
		}
		path := filepath.Join(dir, name)
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
		return path
	}

	localPath := writeSettings(t, workDir, "settings.local.json", `{
		"hooks": {
			"PreToolUse": [{
				"hooks": [{"type":"command","command":"/usr/local/bin/janusly hook claude --gate","timeout":135}]
			}]
		}
	}`)
	// Shell form with a wrapper and no runtime argument, then exec form.
	projectPath := writeSettings(t, workDir, "settings.json", `{
		"hooks": {
			"PreToolUse": [{
				"hooks": [
					{"type":"command","command":"JANUSLY_HOOK_GATE_SECONDS=60 \"/opt/My Tools/janusly\" hook --gate"},
					{"type":"command","command":"/usr/local/bin/janusly","args":["hook","claude-code","--gate"]}
				]
			}]
		}
	}`)
	homePath := writeSettings(t, homeDir, "settings.json", `{
		"hooks": {
			"PreToolUse": [{
				"hooks": [
					{"type":"command","command":"janusly hook claude-code --gate","timeout":135,"onFailure":"block"},
					{"type":"command","command":"othertool hook --gate"}
				]
			}]
		}
	}`)

	var out bytes.Buffer
	cfg := Config{URL: server.URL, Token: token, WorkDir: workDir, HomeDir: homeDir}
	if code := Doctor(context.Background(), &out, cfg); code != 0 {
		t.Fatalf("doctor exit = %d, want 0\n%s", code, out.String())
	}
	if !strings.Contains(out.String(), "warn "+localPath) {
		t.Fatalf("expected warning for %s, got:\n%s", localPath, out.String())
	}
	if got := strings.Count(out.String(), "warn "+projectPath+":"); got != 2 {
		t.Fatalf("project warnings = %d, want 2:\n%s", got, out.String())
	}
	if strings.Contains(out.String(), homePath) {
		t.Fatalf("valid onFailure=block config must not warn:\n%s", out.String())
	}

	// Warning still prints even when server/token checks fail early.
	out.Reset()
	badCfg := Config{URL: "", Token: "", WorkDir: workDir, HomeDir: homeDir}
	if code := Doctor(context.Background(), &out, badCfg); code != 1 {
		t.Fatalf("broken env doctor exit = %d, want 1\n%s", code, out.String())
	}
	if !strings.Contains(out.String(), "warn "+localPath) {
		t.Fatalf("expected warning before network check failure, got:\n%s", out.String())
	}
}

func TestGatedHookFailsClosedOnLocalAndPayloadErrors(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("g", 43)
	cases := []struct {
		name    string
		payload string
		url     string
		tok     string
	}{
		{"invalid_url", gatedPayload, "http://janusly.example.com", token},
		{"bad_token", gatedPayload, "http://127.0.0.1:3001", "not-an-agent-token"},
		{"malformed_json", "{not-json", "http://127.0.0.1:3001", token},
		{"secret_identity", `{"session_id":"ghp_` + strings.Repeat("a", 36) + `","hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1"}`, "http://127.0.0.1:3001", token},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var stdout, stderr bytes.Buffer
			cfg := ConfigFromEnv(env(tc.url, tc.tok), []string{"claude-code", "--gate"})
			Run(context.Background(), strings.NewReader(tc.payload), &stdout, &stderr, cfg)
			if decisionOf(t, stdout.String()) != "ask" {
				t.Fatalf("gated hook must ask on %s, got stdout=%q stderr=%q", tc.name, stdout.String(), stderr.String())
			}
			// Without --gate, observation-only hooks stay silent.
			stdout.Reset()
			stderr.Reset()
			cfgUngated := ConfigFromEnv(env(tc.url, tc.tok), []string{"claude-code"})
			Run(context.Background(), strings.NewReader(tc.payload), &stdout, &stderr, cfgUngated)
			if stdout.Len() != 0 {
				t.Fatalf("ungated hook must stay silent on %s, got %q", tc.name, stdout.String())
			}
		})
	}
}

func TestDoctorInspectsEveryClaudeSettingsFile(t *testing.T) {
	repo, home, configDir := t.TempDir(), t.TempDir(), t.TempDir()
	write := func(path, content string) string {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
		return path
	}
	gate := func(hooks string) string { return `{"hooks":{"PreToolUse":[{"hooks":[` + hooks + `]}]}}` }
	unprotected := `{"type":"command","command":"janusly hook claude-code --gate"}`
	write(filepath.Join(repo, ".git", "HEAD"), "ref: refs/heads/main")
	workDir := filepath.Join(repo, "sub")
	rootPath := write(filepath.Join(repo, ".claude", "settings.local.json"), gate(unprotected))
	mistypedPath := write(filepath.Join(configDir, "settings.json"),
		gate(`{"type":"command","command":"other","args":"x"},`+unprotected))
	brokenPath := write(filepath.Join(workDir, ".claude", "settings.json"), "{")
	emptyPath := write(filepath.Join(workDir, ".claude", "settings.local.json"), "")
	homePath := write(filepath.Join(home, ".claude", "settings.json"), gate(unprotected))

	cfg := ConfigFromEnv(func(name string) string { return map[string]string{"CLAUDE_CONFIG_DIR": configDir}[name] }, nil)
	cfg.WorkDir, cfg.HomeDir = workDir, home
	var out bytes.Buffer
	Doctor(context.Background(), &out, cfg)
	for _, want := range []string{
		"warn " + rootPath + ": Claude Code", "warn " + mistypedPath + ": Claude Code",
		"warn " + mistypedPath + ": not fully inspected", "warn " + brokenPath + ": not fully inspected",
	} {
		if !strings.Contains(out.String(), want) {
			t.Errorf("missing %q in:\n%s", want, out.String())
		}
	}
	// Claude Code skips empty files, and CLAUDE_CONFIG_DIR replaces ~/.claude.
	if strings.Contains(out.String(), emptyPath) || strings.Contains(out.String(), homePath) {
		t.Errorf("unexpected warning:\n%s", out.String())
	}
}

func TestIsGateCommand(t *testing.T) {
	for command, want := range map[string]bool{
		"janusly hook claude-code --gate":         true,
		`'/opt/My Tools/janusly' "hook" '--gate'`: true,
		`sh -c 'janusly hook claude-code --gate'`: true,
		"/Users/janusly/bin/other hook --gate":    false,
		"janusly hook claude-code":                false,
		"janusly doctor && othertool hook --gate": false,
	} {
		if got := isGateCommand(command); got != want {
			t.Errorf("isGateCommand(%q) = %v, want %v", command, got, want)
		}
	}
}

func TestDoctorStrictFailsOnWarnings(t *testing.T) {
	token := "jly_agent_" + strings.Repeat("s", 43)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusBadRequest)
	}))
	defer server.Close()
	workDir, homeDir := t.TempDir(), t.TempDir()
	doctor := func(args ...string) int {
		cfg := ConfigFromEnv(env(server.URL, token), args)
		cfg.WorkDir, cfg.HomeDir = workDir, homeDir
		return Doctor(context.Background(), io.Discard, cfg)
	}
	if code := doctor("--strict"); code != 0 {
		t.Fatalf("strict without warnings: exit = %d, want 0", code)
	}
	if err := os.MkdirAll(filepath.Join(workDir, ".claude"), 0o755); err != nil {
		t.Fatal(err)
	}
	for _, settings := range []string{
		"{",
		`{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"janusly hook claude-code --gate"}]}]}}`,
	} {
		if err := os.WriteFile(filepath.Join(workDir, ".claude", "settings.json"), []byte(settings), 0o600); err != nil {
			t.Fatal(err)
		}
		if relaxed, strict := doctor(), doctor("--strict"); relaxed != 0 || strict != 1 {
			t.Errorf("%s: exit = %d and %d with --strict, want 0 and 1", settings, relaxed, strict)
		}
	}
}

// The server closes a gate this long before the bridge gives up, so every
// decision it accepts still finds a poll.
func TestGateCloseMarginCoversASlowOpenAndTheLastSecond(t *testing.T) {
	if hookwire.GateCloseMargin < SendTimeout+time.Second {
		t.Fatalf("margin %s", hookwire.GateCloseMargin)
	}
}
