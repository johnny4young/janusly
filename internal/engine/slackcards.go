package engine

import (
	"fmt"
	"strings"
)

// Shared Slack Block Kit action IDs used by outbound interactive cards and the
// inbound signed callback dispatcher in internal/httpapi/slackactions.go.
const (
	SlackActionRecoveryAcknowledge = "janusly_recovery_acknowledge"
	SlackActionRecoveryAssignToMe  = "janusly_recovery_assign_to_me"
	SlackActionRecoveryOpen        = "janusly_recovery_open"

	SlackActionToolApprovalApprove = "janusly_tool_approval_approve"
	SlackActionToolApprovalDeny    = "janusly_tool_approval_deny"

	SlackActionAgentGateApprove = "janusly_agent_gate_approve"
	SlackActionAgentGateDeny    = "janusly_agent_gate_deny"

	SlackActionPublishApprove = "janusly_publish_request_approve"
	SlackActionPublishReject  = "janusly_publish_request_reject"

	SlackActionNodeApprovalApprove = "janusly_node_approval_approve"
	SlackActionNodeApprovalReject  = "janusly_node_approval_reject"
)

const slackBlockTextMax = 1500

// BuildSlackAlertPayload formats an alert into a Slack Block Kit message.
// Human-decision triggers include interactive buttons bound to the exact
// target identifiers so operators can decide without leaving Slack.
func BuildSlackAlertPayload(trigger, policyName string, payload map[string]any) map[string]any {
	title, summary, actions := slackCardParts(trigger, policyName, payload)
	blocks := []map[string]any{
		{
			"type": "header",
			"text": map[string]any{"type": "plain_text", "text": truncateSlackText(title, 150)},
		},
		{
			"type": "section",
			"text": map[string]any{"type": "mrkdwn", "text": truncateSlackText(summary, slackBlockTextMax)},
		},
	}
	if len(actions) > 0 {
		blocks = append(blocks, map[string]any{
			"type":     "actions",
			"elements": actions,
		})
	}
	return map[string]any{
		"text":   truncateSlackText(title+" — "+summary, 500),
		"blocks": blocks,
	}
}

func slackCardParts(trigger, policyName string, payload map[string]any) (string, string, []map[string]any) {
	prefix := "Janusly"
	if name := strings.TrimSpace(policyName); name != "" {
		prefix = "Janusly · " + name
	}
	switch trigger {
	case "approval.stalled":
		runID := payloadText(payload, "runId")
		nodeID := payloadText(payload, "nodeId")
		lines := []string{"A workflow approval step is waiting for a human decision."}
		if title := payloadText(payload, "title"); title != "" {
			lines = append(lines, "*Step:* "+title)
		}
		if runID != "" && nodeID != "" {
			lines = append(lines, fmt.Sprintf("*Run:* `%s` · *Node:* `%s`", runID, nodeID))
		}
		if assignee := payloadText(payload, "assignee"); assignee != "" {
			lines = append(lines, "*Assignee:* "+assignee)
		}
		if nudgeCount := payloadInt(payload, "nudgeCount"); nudgeCount > 0 {
			if maxNudges := payloadInt(payload, "maxNudges"); maxNudges > 0 {
				lines = append(lines, fmt.Sprintf("*Reminder:* %d of %d", nudgeCount, maxNudges))
			} else {
				lines = append(lines, fmt.Sprintf("*Reminder:* #%d", nudgeCount))
			}
		}
		if deadline := payloadText(payload, "deadlineAt"); deadline != "" {
			lines = append(lines, "*Deadline:* `"+deadline+"`")
		}
		var actions []map[string]any
		if runID != "" && nodeID != "" {
			val := runID + ":" + nodeID
			if len(val) <= 256 {
				actions = []map[string]any{
					slackButton(SlackActionNodeApprovalApprove, "Approve", val, "primary"),
					slackButton(SlackActionNodeApprovalReject, "Reject", val, "danger"),
				}
			}
		}
		return prefix + " · Approval needed", strings.Join(lines, "\n"), actions

	case "tool_approval.requested":
		approvalID := payloadText(payload, "approvalId")
		digest := payloadText(payload, "paramsDigest")
		tool := payloadText(payload, "tool")
		runID := payloadText(payload, "runId")
		lines := []string{"A write-capable tool call is waiting for approval."}
		if tool != "" {
			lines = append(lines, "*Tool:* `"+tool+"`")
		}
		if runID != "" {
			lines = append(lines, "*Run:* `"+runID+"`")
		}
		if expiresAt := payloadText(payload, "expiresAt"); expiresAt != "" {
			lines = append(lines, "*Expires:* `"+expiresAt+"`")
		}
		var actions []map[string]any
		if approvalID != "" && digest != "" {
			val := approvalID + ":" + digest
			if len(val) <= 256 {
				actions = []map[string]any{
					slackButton(SlackActionToolApprovalApprove, "Approve tool", val, "primary"),
					slackButton(SlackActionToolApprovalDeny, "Deny", val, "danger"),
				}
			}
		}
		return prefix + " · Tool approval", strings.Join(lines, "\n"), actions

	case "agent_gate.opened":
		gateID := payloadText(payload, "gateId")
		tool := payloadText(payload, "tool")
		sessionID := payloadText(payload, "sessionId")
		lines := []string{"An external coding agent is paused on a gated tool call."}
		if tool != "" {
			lines = append(lines, "*Tool:* `"+tool+"`")
		}
		if sessionID != "" {
			lines = append(lines, "*Session:* `"+sessionID+"`")
		}
		if expiresAt := payloadText(payload, "expiresAt"); expiresAt != "" {
			lines = append(lines, "*Expires:* `"+expiresAt+"`")
		}
		var actions []map[string]any
		if gateID != "" && len(gateID) <= 256 {
			actions = []map[string]any{
				slackButton(SlackActionAgentGateApprove, "Approve gate", gateID, "primary"),
				slackButton(SlackActionAgentGateDeny, "Deny", gateID, "danger"),
			}
		}
		return prefix + " · Agent gate", strings.Join(lines, "\n"), actions

	case "publish_request.created":
		reqID := payloadText(payload, "publishRequestId")
		wfID := payloadText(payload, "workflowId")
		lines := []string{"An agent proposed a workflow publish request."}
		if wfID != "" {
			lines = append(lines, "*Workflow:* `"+wfID+"`")
		}
		if reasons := payloadStringSlice(payload, "reasons"); len(reasons) > 0 {
			lines = append(lines, "*Reasons:* `"+strings.Join(reasons, "`, `")+"`")
		}
		if expiresAt := payloadText(payload, "expiresAt"); expiresAt != "" {
			lines = append(lines, "*Expires:* `"+expiresAt+"`")
		}
		var actions []map[string]any
		if reqID != "" && len(reqID) <= 256 {
			actions = []map[string]any{
				slackButton(SlackActionPublishApprove, "Approve & publish", reqID, "primary"),
				slackButton(SlackActionPublishReject, "Reject", reqID, "danger"),
			}
		}
		return prefix + " · Publish request", strings.Join(lines, "\n"), actions

	case "recovery_item.created", "recovery_item.sla_breached":
		itemID := payloadText(payload, "recoveryItemId")
		lines := []string{fmt.Sprintf("*Trigger:* `%s`", trigger)}
		if wfID := payloadText(payload, "workflowId"); wfID != "" {
			lines = append(lines, "*Workflow:* `"+wfID+"`")
		}
		if severity := payloadText(payload, "severity"); severity != "" {
			lines = append(lines, "*Severity:* "+severity)
		}
		var actions []map[string]any
		if itemID != "" && len(itemID) <= 256 {
			actions = []map[string]any{
				slackButton(SlackActionRecoveryAcknowledge, "Acknowledge", itemID, "primary"),
				slackButton(SlackActionRecoveryAssignToMe, "Assign to me", itemID, ""),
			}
		}
		return prefix + " · Recovery alert", strings.Join(lines, "\n"), actions

	default:
		lines := []string{fmt.Sprintf("*Trigger:* `%s`", trigger)}
		if wfID := payloadText(payload, "workflowId"); wfID != "" {
			lines = append(lines, "*Workflow:* `"+wfID+"`")
		}
		if runID := payloadText(payload, "runId"); runID != "" {
			lines = append(lines, "*Run:* `"+runID+"`")
		}
		return prefix + " · Alert", strings.Join(lines, "\n"), nil
	}
}

func slackButton(actionID, label, value, style string) map[string]any {
	btn := map[string]any{
		"type":      "button",
		"action_id": actionID,
		"text":      map[string]any{"type": "plain_text", "text": label},
		"value":     value,
	}
	if style != "" {
		btn["style"] = style
	}
	return btn
}

func payloadText(payload map[string]any, key string) string {
	text, _ := payload[key].(string)
	return strings.TrimSpace(text)
}

func payloadInt(payload map[string]any, key string) int {
	switch v := payload[key].(type) {
	case int:
		return v
	case int64:
		return int(v)
	case float64:
		return int(v)
	default:
		return 0
	}
}

func payloadStringSlice(payload map[string]any, key string) []string {
	switch list := payload[key].(type) {
	case []string:
		return list
	case []any:
		out := make([]string, 0, len(list))
		for _, item := range list {
			if s, ok := item.(string); ok && strings.TrimSpace(s) != "" {
				out = append(out, strings.TrimSpace(s))
			}
		}
		return out
	default:
		return nil
	}
}

func truncateSlackText(s string, maxLen int) string {
	if len(s) <= maxLen {
		return s
	}
	if maxLen <= 1 {
		return s[:maxLen]
	}
	return s[:maxLen-1] + "…"
}
