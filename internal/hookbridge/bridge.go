// Package hookbridge is `janusly hook`: it reduces one Claude Code, Codex or
// Cursor hook payload on the user's machine and sends it as a signed Janusly
// event. Observation-only hooks never block the agent (exit 0); gated hooks
// (--gate) fail closed, exiting 2 on an internal panic.
package hookbridge

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"strconv"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/signedingest"
)

const (
	// SendTimeout bounds the whole request so a slow server never holds the agent.
	SendTimeout = 2 * time.Second
	// maxPayloadBytes bounds what is parsed; a larger payload is dropped.
	maxPayloadBytes = 8 << 20
	tokenPrefix     = "jly_agent_"
)

// Config is read from the hook process environment.
type Config struct {
	URL   string
	Token string
	// Runtime forces the adapter; empty detects it from the payload.
	Runtime string
	Client  *http.Client
	Now     func() time.Time
	// GateWait bounds how long a gated tool call waits for a person.
	GateWait time.Duration
	// Gated marks a hook whose client lists gateTools: when Janusly cannot
	// say whether a call is gated, the hook asks instead of staying silent.
	Gated bool
	// WorkDir and HomeDir override the directories Doctor inspects for local
	// Claude Code settings; empty defaults to os.Getwd and os.UserHomeDir.
	// ClaudeConfigDir, from CLAUDE_CONFIG_DIR, replaces HomeDir/.claude.
	WorkDir         string
	HomeDir         string
	ClaudeConfigDir string
	// Strict makes Doctor exit non-zero when it prints a warning.
	Strict bool
}

// TokenEnv holds the hooks bridge token, a report-only agent client.
const TokenEnv = "JANUSLY_AGENT_TOKEN"

// ConfigFromEnv reads JANUSLY_URL and the token from JANUSLY_AGENT_TOKEN_FILE
// or JANUSLY_AGENT_TOKEN; args may name the runtime (claude-code, codex, cursor).
func ConfigFromEnv(getenv func(string) string, args []string) Config {
	cfg := Config{URL: strings.TrimSpace(getenv("JANUSLY_URL")), Token: strings.TrimSpace(getenv(TokenEnv))}
	if path := strings.TrimSpace(getenv("JANUSLY_AGENT_TOKEN_FILE")); path != "" {
		if raw, err := os.ReadFile(path); err == nil && len(raw) < 1024 {
			cfg.Token = strings.TrimSpace(string(raw))
		}
	}
	cfg.ClaudeConfigDir = strings.TrimSpace(getenv("CLAUDE_CONFIG_DIR"))
	cfg.GateWait = DefaultGateWait
	if seconds, err := strconv.Atoi(strings.TrimSpace(getenv("JANUSLY_HOOK_GATE_SECONDS"))); err == nil {
		cfg.GateWait = min(max(time.Duration(seconds)*time.Second, 0), MaxGateWait)
	}
	for _, arg := range args {
		switch arg {
		case "--gate":
			cfg.Gated = true
		case "--strict":
			cfg.Strict = true
		case hookwire.RuntimeClaudeCode, "claude":
			cfg.Runtime = hookwire.RuntimeClaudeCode
		case hookwire.RuntimeCodex:
			cfg.Runtime = hookwire.RuntimeCodex
		case hookwire.RuntimeCursor:
			cfg.Runtime = hookwire.RuntimeCursor
		}
	}
	return cfg
}

func (c Config) now() time.Time {
	if c.Now != nil {
		return c.Now()
	}
	return time.Now()
}

func askIfGated(stdout io.Writer, cfg Config, raw []byte) {
	if !cfg.Gated {
		return
	}
	runtime := cfg.Runtime
	if runtime == "" {
		if looksLikeCursorPayload(raw) {
			runtime = hookwire.RuntimeCursor
		} else {
			runtime = hookwire.RuntimeClaudeCode
		}
	}
	printDecision(stdout, runtime, hookwire.DecisionAsk, "")
}

func looksLikeCursorPayload(raw []byte) bool {
	var probe struct {
		ConversationID string   `json:"conversation_id"`
		CursorVersion  string   `json:"cursor_version"`
		WorkspaceRoots []string `json:"workspace_roots"`
		HookEvent      string   `json:"hook_event_name"`
	}
	if len(raw) == 0 || json.Unmarshal(raw, &probe) != nil {
		return false
	}
	if probe.ConversationID != "" || probe.CursorVersion != "" || len(probe.WorkspaceRoots) > 0 {
		return true
	}
	switch probe.HookEvent {
	case "sessionStart", "beforeSubmitPrompt", "preToolUse", "beforeMCPExecution", "beforeShellExecution",
		"postToolUse", "afterMCPExecution", "afterShellExecution", "postToolUseFailure",
		"subagentStart", "subagentStop", "stop", "sessionEnd":
		return true
	}
	return false
}

// Run reads one payload and sends it. Problems go to stderr as one line that
// never carries the token or the payload. stdout carries only a gate's decision.
func Run(ctx context.Context, stdin io.Reader, stdout, stderr io.Writer, cfg Config) {
	raw, err := io.ReadAll(io.LimitReader(stdin, maxPayloadBytes+1))
	if err != nil || len(raw) > maxPayloadBytes {
		note(stderr, "payload not read")
		askIfGated(stdout, cfg, nil)
		return
	}
	endpoint, err := Endpoint(cfg.URL)
	if err != nil {
		note(stderr, err.Error())
		askIfGated(stdout, cfg, raw)
		return
	}
	if !strings.HasPrefix(cfg.Token, tokenPrefix) {
		note(stderr, "JANUSLY_AGENT_TOKEN is not an agent token")
		askIfGated(stdout, cfg, raw)
		return
	}
	event, err := Build(raw, cfg.Runtime, cfg.now())
	if errors.Is(err, errIgnored) {
		return
	}
	if err != nil {
		note(stderr, err.Error())
		askIfGated(stdout, cfg, raw)
		return
	}
	body, err := json.Marshal(event)
	if err != nil {
		note(stderr, "event not encoded")
		askIfGated(stdout, cfg, raw)
		return
	}
	status, reply, err := send(ctx, cfg, http.MethodPost, endpoint, body, SendTimeout)
	reported := err == nil && (status == http.StatusAccepted || status == http.StatusOK)
	if event.Type == hookwire.TypeToolRequested {
		var accepted struct {
			Gate           bool `json:"gate"`
			CaptureContent bool `json:"captureContent"`
		}
		switch {
		case reported && json.Unmarshal(reply, &accepted) == nil && accepted.Gate:
			holdForDecision(ctx, cfg, endpoint, event, raw, accepted.CaptureContent, true, stdout, stderr)
		case !reported && cfg.Gated:
			// The event was not stored, so nothing said whether this call is
			// gated: ask the gate route itself, and ask the person if it cannot say.
			holdForDecision(ctx, cfg, endpoint, event, raw, false, false, stdout, stderr)
		}
	}
	if err != nil {
		note(stderr, err.Error())
	} else if !reported {
		note(stderr, "event refused with HTTP "+strconv.Itoa(status))
	}
}

func note(stderr io.Writer, message string) {
	if stderr != nil {
		_, _ = fmt.Fprintln(stderr, "janusly hook: "+message)
	}
}

// Endpoint resolves the ingest URL.
func Endpoint(base string) (string, error) {
	if base == "" {
		return "", errors.New("JANUSLY_URL is not set")
	}
	base, err := BaseURL(base)
	if err != nil {
		return "", err
	}
	return base + hookwire.Path, nil
}

// BaseURL validates a Janusly server URL that will receive a bearer token.
// Plain http is accepted only for loopback, so the bearer never crosses a
// network in clear.
func BaseURL(base string) (string, error) {
	parsed, err := url.Parse(base)
	if err != nil || parsed.Host == "" || parsed.User != nil || parsed.RawQuery != "" || parsed.ForceQuery || parsed.Fragment != "" {
		return "", errors.New("server URL (JANUSLY_URL) must be an absolute URL without credentials or query")
	}
	switch parsed.Scheme {
	case "https":
	case "http":
		// An IP literal, not "localhost": name resolution could send the token elsewhere.
		if ip := net.ParseIP(parsed.Hostname()); ip == nil || !ip.IsLoopback() {
			return "", errors.New("server URL (JANUSLY_URL) must use https unless it is a loopback address such as http://127.0.0.1")
		}
	default:
		return "", errors.New("server URL (JANUSLY_URL) must use https")
	}
	return strings.TrimRight(parsed.String(), "/"), nil
}

// Send posts one signed body, never retries and never follows redirects.
func Send(ctx context.Context, cfg Config, endpoint string, body []byte) (int, error) {
	status, _, err := send(ctx, cfg, http.MethodPost, endpoint, body, SendTimeout)
	return status, err
}

// send signs the body, or the path of a GET, and returns a bounded reply.
func send(ctx context.Context, cfg Config, method, endpoint string, body []byte, timeout time.Duration) (int, []byte, error) {
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, method, endpoint, bytes.NewReader(body))
	if err != nil {
		return 0, nil, errors.New("request not built")
	}
	signed := body
	if method == http.MethodGet {
		signed = []byte(req.URL.Path)
	} else {
		req.Header.Set("Content-Type", "application/json")
	}
	req.Header.Set("Authorization", "Bearer "+cfg.Token)
	req.Header.Set(hookwire.SignatureHeader, hookwire.Sign(hookwire.SigningKeyFromToken(cfg.Token), cfg.now().Unix(), signed))
	client := http.Client{}
	if cfg.Client != nil {
		client = *cfg.Client
	}
	client.Timeout = timeout
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	res, err := client.Do(req)
	if err != nil {
		return 0, nil, errors.New("no answer from Janusly")
	}
	defer func() { _ = res.Body.Close() }()
	reply, _ := io.ReadAll(io.LimitReader(res.Body, 64<<10))
	return res.StatusCode, reply, nil
}

var (
	errIgnored  = errors.New("hook event not reported")
	errNotAHook = errors.New("payload is not a hook event")
	errIdentity = errors.New("payload identity looks like a secret; event not sent")
)

// payload holds only the fields the bridge reads; everything else, including
// transcript paths, tool inputs and responses, never leaves this function.
type payload struct {
	SessionID      string          `json:"session_id"`
	ConversationID string          `json:"conversation_id"`
	HookEvent      string          `json:"hook_event_name"`
	CursorVersion  string          `json:"cursor_version"`
	Cwd            string          `json:"cwd"`
	WorkspaceRoots []string        `json:"workspace_roots"`
	Model          any             `json:"model"`
	AgentID        string          `json:"agent_id"`
	AgentType      string          `json:"agent_type"`
	ToolName       string          `json:"tool_name"`
	ToolUseID      string          `json:"tool_use_id"`
	MCPServer      string          `json:"mcp_server"`
	MCPServerName  string          `json:"mcp_server_name"`
	Command        string          `json:"command"`
	DurationMs     *float64        `json:"duration_ms"`
	TurnID         string          `json:"turn_id"`
	PromptID       string          `json:"prompt_id"`
	GenerationID   string          `json:"generation_id"`
	Source         string          `json:"source"`
	ToolResponse   json.RawMessage `json:"tool_response"`
}

// toolInput is read only for a gated call of a client that captures content.
type toolInput struct {
	ToolInput any `json:"tool_input"`
}

// Build maps one hook payload onto the wire event.
func Build(raw []byte, runtime string, now time.Time) (hookwire.Event, error) {
	var p payload
	if err := json.Unmarshal(raw, &p); err != nil {
		return hookwire.Event{}, errNotAHook
	}
	if p.SessionID == "" {
		p.SessionID = p.ConversationID
	}
	if p.Cwd == "" && len(p.WorkspaceRoots) > 0 {
		p.Cwd = p.WorkspaceRoots[0]
	}
	if p.SessionID == "" || p.HookEvent == "" {
		return hookwire.Event{}, errNotAHook
	}
	if runtime == "" {
		switch {
		case p.CursorVersion != "" || p.ConversationID != "":
			runtime = hookwire.RuntimeCursor
		case p.TurnID != "":
			runtime = hookwire.RuntimeCodex
		default:
			runtime = hookwire.RuntimeClaudeCode
		}
	}
	eventType, status, ok := mapEvent(p.HookEvent)
	if !ok {
		return hookwire.Event{}, errIgnored
	}
	data := hookwire.Data{SessionID: bounded(p.SessionID, 200), AgentID: bounded(p.AgentID, 200)}
	switch eventType {
	case hookwire.TypeSessionStarted:
		if project := bounded(lastSegment(p.Cwd), 120); project != "." && project != ".." {
			data.Project = project
		}
		data.RuntimeVersion = bounded(p.CursorVersion, 40)
		data.Model = bounded(modelName(p.Model), 120)
	case hookwire.TypeToolRequested, hookwire.TypeToolCompleted:
		toolName := p.ToolName
		if toolName == "" && (p.HookEvent == "beforeShellExecution" || p.HookEvent == "afterShellExecution") && strings.TrimSpace(p.Command) != "" {
			toolName = "Shell"
		}
		mcpServer := p.MCPServer
		if mcpServer == "" {
			mcpServer = p.MCPServerName
		}
		data.Tool = bounded(toolName, 200)
		data.ToolUseID = bounded(p.ToolUseID, 200)
		data.ToolKind, data.MCPServer = toolKind(toolName, mcpServer, p.HookEvent)
		if eventType == hookwire.TypeToolCompleted {
			data.Status = status
			if p.DurationMs != nil && *p.DurationMs >= 0 && *p.DurationMs <= 7*24*3600*1000 {
				ms := int64(*p.DurationMs)
				data.DurationMs = &ms
			}
			isJanuslyTool := strings.HasPrefix(toolName, "mcp__janusly__") ||
				strings.HasPrefix(toolName, "MCP:janusly:") ||
				p.HookEvent == "afterMCPExecution"
			if isJanuslyTool && data.MCPServer == "janusly" && status == "ok" {
				data.JanuslyRefs = januslyRefs(p.ToolResponse)
			}
		}
	case hookwire.TypeSubagentStarted:
		data.AgentType = bounded(p.AgentType, 120)
	case hookwire.TypeSubagentStopped, hookwire.TypeSessionEnded:
		data.Status = status
	}
	if data.SessionID == "" || ((eventType == hookwire.TypeToolRequested || eventType == hookwire.TypeToolCompleted) && data.Tool == "") ||
		((eventType == hookwire.TypeSubagentStarted || eventType == hookwire.TypeSubagentStopped) && data.AgentID == "") {
		return hookwire.Event{}, errNotAHook
	}
	if signedingest.IdentitySensitive(data.SessionID, data.AgentID, data.AgentType, data.ToolUseID, data.Tool,
		data.MCPServer, data.Project, data.Model) {
		return hookwire.Event{}, errIdentity
	}
	// A retried hook carries the same id; a turn marker keeps repeated
	// per-turn events apart, and the millisecond keeps others apart.
	turn := p.TurnID
	if turn == "" {
		turn = p.PromptID
	}
	if turn == "" {
		turn = p.GenerationID
	}
	isToolEvent := eventType == hookwire.TypeToolRequested || eventType == hookwire.TypeToolCompleted
	if (turn == "" && data.ToolUseID == "") || (isToolEvent && data.ToolUseID == "" && p.GenerationID != "" && turn == p.GenerationID) {
		ts := strconv.FormatInt(now.UnixMilli(), 10)
		if turn != "" {
			turn += ":" + ts
		} else {
			turn = ts
		}
	}
	event := hookwire.Event{
		SpecVersion: "1.0", ID: hookwire.EventID(data.SessionID, p.HookEvent, data.ToolUseID, data.AgentID, turn, p.Source),
		Source: hookwire.Source(runtime), Type: eventType, Time: now.UTC().Truncate(time.Millisecond),
		DataContentType: "application/json", Data: data,
	}
	return event, nil
}

// mapEvent names the wire type and status for a native hook event. Claude Code
// and Codex emit PascalCase names; Cursor emits camelCase equivalents.
func mapEvent(hook string) (string, string, bool) {
	switch hook {
	case "SessionStart", "sessionStart":
		return hookwire.TypeSessionStarted, "", true
	case "UserPromptSubmit", "beforeSubmitPrompt":
		return hookwire.TypePromptSubmitted, "", true
	case "PreToolUse", "preToolUse", "beforeMCPExecution", "beforeShellExecution":
		return hookwire.TypeToolRequested, "", true
	case "PostToolUse", "postToolUse", "afterMCPExecution", "afterShellExecution":
		return hookwire.TypeToolCompleted, "ok", true
	case "PostToolUseFailure", "postToolUseFailure":
		return hookwire.TypeToolCompleted, "error", true
	case "PermissionDenied":
		return hookwire.TypeToolCompleted, "denied", true
	case "SubagentStart", "subagentStart":
		return hookwire.TypeSubagentStarted, "", true
	case "SubagentStop", "subagentStop":
		return hookwire.TypeSubagentStopped, "ok", true
	case "Stop", "stop":
		return hookwire.TypeTurnStopped, "", true
	case "SessionEnd", "sessionEnd":
		return hookwire.TypeSessionEnded, "ok", true
	}
	return "", "", false
}

func toolKind(name, server, hookEvent string) (string, string) {
	switch {
	case strings.HasPrefix(name, "mcp__"):
		if server == "" {
			server, _, _ = strings.Cut(strings.TrimPrefix(name, "mcp__"), "__")
		}
		return hookwire.ToolMCP, bounded(server, 120)
	case strings.HasPrefix(name, "MCP:"):
		if server == "" {
			server, _, _ = strings.Cut(strings.TrimPrefix(name, "MCP:"), ":")
		}
		return hookwire.ToolMCP, bounded(server, 120)
	case hookEvent == "beforeMCPExecution" || hookEvent == "afterMCPExecution":
		return hookwire.ToolMCP, bounded(server, 120)
	case name == "Agent" || name == "Task":
		return hookwire.ToolAgent, ""
	}
	return hookwire.ToolBuiltin, ""
}

// modelName accepts the string or {id, display_name} forms runtimes send.
func modelName(value any) string {
	switch typed := value.(type) {
	case string:
		return typed
	case map[string]any:
		if id, ok := typed["id"].(string); ok {
			return id
		}
	}
	return ""
}

// januslyRefs reads only well-formed ids from a Janusly tool result, so a
// session links to what it built without sending the result itself.
func januslyRefs(raw json.RawMessage) *hookwire.Refs {
	refs := hookwire.Refs{}
	var walk func(value any, depth int)
	walk = func(value any, depth int) {
		if depth > 4 {
			return
		}
		switch typed := value.(type) {
		case string:
			var decoded any
			if depth < 4 && strings.HasPrefix(strings.TrimSpace(typed), "{") && json.Unmarshal([]byte(typed), &decoded) == nil {
				walk(decoded, depth+1)
			}
		case []any:
			for _, item := range typed[:min(len(typed), 20)] {
				walk(item, depth+1)
			}
		case map[string]any:
			for key, target := range map[string]*string{"workflowId": &refs.WorkflowID, "draftId": &refs.DraftID, "runId": &refs.RunID} {
				if id, ok := typed[key].(string); ok && *target == "" && refID(id) {
					*target = id
				}
			}
			for _, key := range []string{"content", "text", "structuredContent", "result", "draft", "run", "workflow"} {
				if nested, ok := typed[key]; ok {
					walk(nested, depth+1)
				}
			}
		}
	}
	var decoded any
	if len(raw) > 0 && len(raw) < 1<<20 && json.Unmarshal(raw, &decoded) == nil {
		walk(decoded, 0)
	}
	if refs == (hookwire.Refs{}) {
		return nil
	}
	return &refs
}

var refPattern = regexp.MustCompile(`^[A-Za-z0-9_.:-]{1,128}$`)

func refID(value string) bool {
	return refPattern.MatchString(value) && !signedingest.IdentitySensitive(value)
}

// lastSegment keeps the folder name only, on either path separator.
func lastSegment(path string) string {
	path = strings.TrimRight(path, `/\`)
	if index := strings.LastIndexAny(path, `/\`); index >= 0 {
		path = path[index+1:]
	}
	return path
}

// bounded drops control and invisible format characters and truncates to maxChars runes.
func bounded(value string, maxChars int) string {
	value = strings.TrimSpace(strings.Map(func(r rune) rune {
		if unicode.IsControl(r) || unicode.Is(unicode.Cf, r) {
			return -1
		}
		return r
	}, value))
	if !utf8.ValidString(value) {
		value = strings.ToValidUTF8(value, "")
	}
	if runes := []rune(value); len(runes) > maxChars {
		value = strings.TrimSpace(string(runes[:maxChars]))
	}
	return value
}
