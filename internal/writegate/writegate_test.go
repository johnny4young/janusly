package writegate

import (
	"slices"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
)

func TestParsePermissionCeilingDefaultsReadOnlyAndRejectsUnknown(t *testing.T) {
	permissions, err := ParsePermissionCeiling("")
	if err != nil {
		t.Fatal(err)
	}
	for _, permission := range []string{"workflows.read", "runs.read", "dlq.read", "recovery.read"} {
		if !permissions[permission] {
			t.Fatalf("default permission missing: %s", permission)
		}
	}
	for _, forbidden := range []string{"workflows.write", "runs.start", "recovery.write", "ai.write"} {
		if permissions[forbidden] {
			t.Fatalf("default ceiling unexpectedly grants %s", forbidden)
		}
	}
	if _, err := ParsePermissionCeiling("runs.read,made.up"); err == nil {
		t.Fatal("unknown permission must fail startup")
	}
}

func TestParsePermissionCeilingDoesNotEchoInvalidEntries(t *testing.T) {
	for _, invalid := range []string{"made.up", "postgres://user:SECRET@db.invalid/app", "SECRET\nforged-log-entry"} {
		permissions, err := ParsePermissionCeiling("runs.read," + invalid)
		if err == nil || permissions != nil {
			t.Fatalf("unknown permission must reject the entire ceiling: %v", err)
		}
		if !strings.Contains(err.Error(), "JANUSLY_MCP_PERMISSIONS") || strings.Contains(err.Error(), strings.Split(invalid, "\n")[0]) {
			t.Fatalf("expected key-only error: %q", err)
		}
	}
}

func TestCheckNamesTheFirstKeyThatIsOff(t *testing.T) {
	asked := 0
	consent := func(on bool) func(string) bool {
		return func(key string) bool {
			asked++
			if key != MCP.Consent {
				t.Fatalf("consent read %q", key)
			}
			return on
		}
	}
	t.Setenv(MCP.Setting, "")
	if got := MCP.Check(consent(true)); got != BlockedByServer || asked != 0 {
		t.Fatalf("server off: %s, consent read %d times", got, asked)
	}
	t.Setenv(MCP.Setting, "TRUE")
	if got := MCP.Check(consent(true)); got != BlockedByServer {
		t.Fatalf("only the literal true opens the server key: %s", got)
	}
	t.Setenv(MCP.Setting, "true")
	if got := MCP.Check(consent(false)); got != BlockedByConsent {
		t.Fatalf("consent off: %s", got)
	}
	if got := MCP.Check(consent(true)); got != Allowed {
		t.Fatalf("both on: %s", got)
	}
	if got := Allowed.WithCeiling(false); got != BlockedByCeiling {
		t.Fatalf("empty ceiling: %s", got)
	}
	if got := BlockedByConsent.WithCeiling(false); got != BlockedByConsent {
		t.Fatalf("a closed gate key is named before the ceiling: %s", got)
	}
}

func TestAgentStepWritesNeedsLiteralOptInAndApprovalOnEveryPath(t *testing.T) {
	wf, issues := domain.Parse([]byte(`{"nodes":[
		{"id":"start","type":"http","config":{"method":"GET","url":"https://x.invalid"}},
		{"id":"ok","type":"approval","config":{}},
		{"id":"settle","type":"agent","config":{"allowWriteTools":true}},
		{"id":"side","type":"agent","config":{"allowWriteTools":true}}
	],"edges":[{"from":"start","to":"ok"},{"from":"ok","to":"settle"},{"from":"start","to":"side"},{"from":"ok","to":"side"}]}`))
	if wf == nil {
		t.Fatalf("parse: %+v", issues)
	}
	if !AgentStepWrites(wf, domain.Node{ID: "settle", Type: "agent", Config: map[string]any{"allowWriteTools": true}}) {
		t.Fatal("an opted-in step behind an approval writes")
	}
	if AgentStepWrites(wf, domain.Node{ID: "side", Type: "multi_agent", Config: map[string]any{"allowWriteTools": true}}) {
		t.Fatal("a path around the approval must keep the step from writing")
	}
	for name, config := range map[string]map[string]any{
		"missing":  {},
		"false":    {"allowWriteTools": false},
		"template": {"allowWriteTools": "{{context.input.allowWrites}}"},
		"string":   {"allowWriteTools": "true"},
		"number":   {"allowWriteTools": float64(1)},
	} {
		if AgentStepWrites(wf, domain.Node{ID: "settle", Type: "agent", Config: config}) {
			t.Fatalf("%s: only a literal authored boolean may opt in", name)
		}
	}
	if AgentStepOptedIn(domain.Node{ID: "settle", Type: "http", Config: map[string]any{"allowWriteTools": true}}) {
		t.Fatal("only agent steps opt into write tools")
	}
	for id, want := range map[string]string{"settle": "", "side": CeilingApproval} {
		if got := AgentStepCeiling(wf, domain.Node{ID: id, Type: "agent", Config: map[string]any{"allowWriteTools": true}}); got != want {
			t.Fatalf("%s ceiling: %q", id, got)
		}
	}
	if got := AgentStepCeiling(wf, domain.Node{ID: "settle", Type: "agent"}); got != CeilingStepOptIn {
		t.Fatalf("an unopted step names its opt-in: %q", got)
	}
}

func TestRefusedByNamesTheKeyBehindEachResult(t *testing.T) {
	for result, want := range map[Result]string{
		BlockedByServer:  Client.Setting,
		BlockedByConsent: Client.Consent,
		BlockedByCeiling: CeilingCapabilities,
	} {
		got := Client.RefusedBy(result, CeilingCapabilities)
		if got["result"] != string(result) || got["key"] != want {
			t.Fatalf("%s: %+v", result, got)
		}
	}
	if got := Client.RefusedBy(Allowed, CeilingCapabilities); got != nil {
		t.Fatalf("an allowed write names no key: %+v", got)
	}
}

func TestMCPWriteToolsFollowTheCeiling(t *testing.T) {
	operator := MCPWriteTools(map[string]bool{"runs.start": true, "runs.cancel": true, "runs.read": true}, nil)
	if strings.Join(operator, ",") != "runs.cancel,runs.start" {
		t.Fatalf("operator ceiling: %v", operator)
	}
	agent := MCPWriteTools(map[string]bool{"workflows.write": true}, map[string]bool{"workflows.publish": true, "drafts.save": true})
	if strings.Join(agent, ",") != "workflows.publish" {
		t.Fatalf("a tool ceiling narrows the permissions: %v", agent)
	}
	if got := MCPWriteTools(nil, nil); len(got) != 0 || got == nil {
		t.Fatalf("no permissions reach no writes and encode as []: %#v", got)
	}
}

// Every business write is reachable by some agent capability that holds its
// permission, so the table and the capability map cannot drift apart.
func TestMCPWriteToolsMatchAgentCapabilities(t *testing.T) {
	all := agentclient.AllCapabilities
	reachable := MCPWriteTools(agentclient.CeilingPermissions(all), agentclient.CeilingTools(all))
	for tool, permission := range mcpWriteTools {
		if !auth.IsPermission(permission) {
			t.Fatalf("%s needs unknown permission %s", tool, permission)
		}
		if tool != "workflows.save" && !slices.Contains(reachable, tool) {
			t.Fatalf("%s is not reachable by any agent capability", tool)
		}
	}
}
