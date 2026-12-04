package engine

import (
	"testing"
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
