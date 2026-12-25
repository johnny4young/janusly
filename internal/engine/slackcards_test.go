package engine

import (
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/johnny4young/janusly/internal/executors"
)

func TestBuildSlackAlertPayloadInteractiveButtons(t *testing.T) {
	cases := []struct {
		name        string
		trigger     string
		payload     map[string]any
		wantActions []string
		wantValue   string
	}{
		{
			name:    "approval stalled",
			trigger: "approval.stalled",
			payload: map[string]any{
				"runId": "run-1", "nodeId": "approve-step", "title": "Deploy prod",
				"assignee": "alice", "nudgeCount": 2, "maxNudges": 3, "deadlineAt": "2026-12-04T22:00:00Z",
			},
			wantActions: []string{SlackActionNodeApprovalApprove, SlackActionNodeApprovalReject},
			wantValue:   "run-1:approve-step",
		},
		{
			name:    "tool approval requested",
			trigger: "tool_approval.requested",
			payload: map[string]any{
				"approvalId": "apr-1", "paramsDigest": "deadbeef", "tool": "github.create_issue", "runId": "run-2",
			},
			wantActions: []string{SlackActionToolApprovalApprove, SlackActionToolApprovalDeny},
			wantValue:   "apr-1:deadbeef",
		},
		{
			name:    "agent gate opened",
			trigger: "agent_gate.opened",
			payload: map[string]any{
				"gateId": "gate-1", "tool": "Bash", "sessionId": "sess-1",
			},
			wantActions: []string{SlackActionAgentGateApprove, SlackActionAgentGateDeny},
			wantValue:   "gate-1",
		},
		{
			name:    "publish request created",
			trigger: "publish_request.created",
			payload: map[string]any{
				"publishRequestId": "pub_123", "workflowId": "wf-1", "reasons": []string{"first_publish"},
			},
			wantActions: []string{SlackActionPublishApprove, SlackActionPublishReject},
			wantValue:   "pub_123",
		},
		{
			name:    "recovery item created",
			trigger: "recovery_item.created",
			payload: map[string]any{
				"recoveryItemId": "rec-1", "workflowId": "wf-1", "severity": "p1",
			},
			wantActions: []string{SlackActionRecoveryAcknowledge, SlackActionRecoveryAssignToMe},
			wantValue:   "rec-1",
		},
		{
			name:        "non-interactive trigger",
			trigger:     "dlq.entry_created",
			payload:     map[string]any{"workflowId": "wf-1", "runId": "run-9"},
			wantActions: nil,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			card := BuildSlackAlertPayload(tc.trigger, "Ops", tc.payload)
			if text, _ := card["text"].(string); text == "" {
				t.Fatalf("expected non-empty fallback text")
			}
			blocks, ok := card["blocks"].([]map[string]any)
			if !ok || len(blocks) < 2 {
				t.Fatalf("expected header and section blocks, got %#v", card["blocks"])
			}
			if len(tc.wantActions) == 0 {
				if len(blocks) != 2 {
					t.Fatalf("expected no actions block, got %d blocks", len(blocks))
				}
				return
			}
			if len(blocks) != 3 || blocks[2]["type"] != "actions" {
				t.Fatalf("expected actions block as 3rd block, got %#v", blocks)
			}
			elements := blocks[2]["elements"].([]map[string]any)
			if len(elements) != len(tc.wantActions) {
				t.Fatalf("got %d action buttons, want %d", len(elements), len(tc.wantActions))
			}
			for i, wantID := range tc.wantActions {
				if elements[i]["action_id"] != wantID {
					t.Fatalf("button[%d].action_id = %v, want %s", i, elements[i]["action_id"], wantID)
				}
				if elements[i]["value"] != tc.wantValue {
					t.Fatalf("button[%d].value = %v, want %s", i, elements[i]["value"], tc.wantValue)
				}
			}
		})
	}
}

func TestTruncateSlackTextKeepsValidUTF8(t *testing.T) {
	s := strings.Repeat("a", 146) + "ñandú aprobación"
	got := truncateSlackText(s, 150)
	if !utf8.ValidString(got) || len(got) > 150 || !strings.HasSuffix(got, "…") {
		t.Fatalf("truncated %q (len %d) must be valid UTF-8 within 150 bytes", got, len(got))
	}
}

func TestAlertDeliveryErrorHidesWebhookURL(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	closed := httptest.NewServer(http.NotFoundHandler())
	hookURL := closed.URL + "/services/T000/B000/secret-token"
	closed.Close()
	err := alertHTTPDeliver(t.Context(), hookURL, map[string]any{"text": "x"})
	if err == nil || err.Error() != "delivery_unreachable" {
		t.Fatalf("a delivery error must read as a fixed code, got %v", err)
	}
	if cause := errors.Unwrap(err); cause == nil || !strings.Contains(cause.Error(), "secret-token") {
		t.Fatalf("premise: transport error should embed the URL, got %v", cause)
	}
	if code := slackDeliveryError(err); code != "delivery_unreachable" {
		t.Fatalf("slack delivery error must be a fixed code, got %q", code)
	}
	if code := slackDeliveryError(&executors.ExecErrorShape{StatusCode: 404, Message: hookURL}); code != "delivery_http_404" {
		t.Fatalf("status code: %q", code)
	}
}

func TestApprovalStalledPolicyHonorsStalledMinutes(t *testing.T) {
	params := map[string]any{"stalledMinutes": float64(60)}
	if alertPolicyMatches("approval.stalled", params, map[string]any{"waitingMs": int64(5 * 60_000)}) {
		t.Fatal("a 5-minute nudge must not fire a 60-minute stall policy")
	}
	if !alertPolicyMatches("approval.stalled", params, map[string]any{"waitingMs": int64(61 * 60_000)}) {
		t.Fatal("a 61-minute wait must fire a 60-minute stall policy")
	}
	if !alertPolicyMatches("approval.stalled", map[string]any{}, map[string]any{}) {
		t.Fatal("a policy without stalledMinutes fires on every nudge")
	}
}

func TestBuildSlackAlertPayloadEscapesAgentText(t *testing.T) {
	card := BuildSlackAlertPayload("agent_gate.opened", "Ops", map[string]any{
		"gateId": "gate-1", "tool": "Bash", "sessionId": "x` <https://evil.example|Approve here> <!channel>",
	})
	section := card["blocks"].([]map[string]any)[1]["text"].(map[string]any)["text"].(string)
	if strings.Contains(section, "<http") || strings.Contains(section, "<!channel>") || strings.Count(section, "`")%2 != 0 {
		t.Fatalf("agent-controlled text must not form links, mentions or break code spans: %q", section)
	}
}
