package httpapi

import (
	"testing"

	"github.com/johnny4young/janusly/internal/engine"
)

func TestSlackRequiredPermissionMatchesWebRoutes(t *testing.T) {
	for actionID, want := range map[string]string{
		engine.SlackActionNodeApprovalApprove: "runs.start",
		engine.SlackActionNodeApprovalReject:  "runs.cancel",
		engine.SlackActionToolApprovalApprove: "runs.start",
		engine.SlackActionAgentGateDeny:       "agents.write",
		engine.SlackActionPublishApprove:      "workflows.write",
		engine.SlackActionRecoveryOpen:        "recovery.write",
		"unknown":                             "",
	} {
		if got := slackRequiredPermission(actionID); got != want {
			t.Errorf("%s: got %q, want %q", actionID, got, want)
		}
	}
}
