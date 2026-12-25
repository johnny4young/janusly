package engine

import (
	"fmt"
	"regexp"
	"strings"
	"unicode/utf8"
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

var slackUserID = regexp.MustCompile(`^[A-Z0-9]+$`)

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
		"text":   truncateSlackText(slackEscape(title)+" — "+summary, 500),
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
			lines = append(lines, "*Step:* "+slackEscape(title))
		}
		if runID != "" && nodeID != "" {
			lines = append(lines, "*Run:* "+slackCode(runID)+" · *Node:* "+slackCode(nodeID))
		}
		if assignee := payloadText(payload, "assignee"); assignee != "" {
			lines = append(lines, "*Assignee:* "+slackEscape(assignee))
		}
		if nudgeCount := payloadInt(payload, "nudgeCount"); nudgeCount > 0 {
			if maxNudges := payloadInt(payload, "maxNudges"); maxNudges > 0 {
				lines = append(lines, fmt.Sprintf("*Reminder:* %d of %d", nudgeCount, maxNudges))
			} else {
				lines = append(lines, fmt.Sprintf("*Reminder:* #%d", nudgeCount))
			}
		}
		if deadline := payloadText(payload, "deadlineAt"); deadline != "" {
			lines = append(lines, "*Deadline:* "+slackCode(deadline))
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
			lines = append(lines, "*Tool:* "+slackCode(tool))
		}
		if runID != "" {
			lines = append(lines, "*Run:* "+slackCode(runID))
		}
		if expiresAt := payloadText(payload, "expiresAt"); expiresAt != "" {
			lines = append(lines, "*Expires:* "+slackCode(expiresAt))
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
		if escalated, _ := payload["escalated"].(bool); escalated {
			lines = append(lines, "Nobody answered in time; escalated.")
		}
		// Mappings are stored unchecked, so only a real id becomes a mention.
		if id := payloadText(payload, "assigneeSlackId"); slackUserID.MatchString(id) {
			lines = append(lines, "*Assigned to:* <@"+id+">")
		} else if payloadText(payload, "assigneeUserId") != "" {
			// A channel can hold people who may not read the member list.
			lines = append(lines, "*Assigned to:* a member; see who in Janusly")
		}
		if tool != "" {
			lines = append(lines, "*Tool:* "+slackCode(tool))
		}
		if sessionID != "" {
			lines = append(lines, "*Session:* "+slackCode(sessionID))
		}
		if expiresAt := payloadText(payload, "expiresAt"); expiresAt != "" {
			lines = append(lines, "*Expires:* "+slackCode(expiresAt))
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
			lines = append(lines, "*Workflow:* "+slackCode(wfID))
		}
		if reasons := payloadStringSlice(payload, "reasons"); len(reasons) > 0 {
			codes := make([]string, 0, len(reasons))
			for _, reason := range reasons {
				codes = append(codes, slackCode(reason))
			}
			lines = append(lines, "*Reasons:* "+strings.Join(codes, ", "))
		}
		if expiresAt := payloadText(payload, "expiresAt"); expiresAt != "" {
			lines = append(lines, "*Expires:* "+slackCode(expiresAt))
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
		lines := []string{"*Trigger:* " + slackCode(trigger)}
		if wfID := payloadText(payload, "workflowId"); wfID != "" {
			lines = append(lines, "*Workflow:* "+slackCode(wfID))
		}
		if severity := payloadText(payload, "severity"); severity != "" {
			lines = append(lines, "*Severity:* "+slackEscape(severity))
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
		lines := []string{"*Trigger:* " + slackCode(trigger)}
		if wfID := payloadText(payload, "workflowId"); wfID != "" {
			lines = append(lines, "*Workflow:* "+slackCode(wfID))
		}
		if runID := payloadText(payload, "runId"); runID != "" {
			lines = append(lines, "*Run:* "+slackCode(runID))
		}
		return prefix + " · Alert", strings.Join(lines, "\n"), nil
	}
}

// slackEscape neutralizes mrkdwn control characters so values written by
// agents or workflow authors cannot inject links or mentions into a card.
func slackEscape(s string) string {
	return strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;", "`", "'").Replace(s)
}

func slackCode(s string) string {
	return "`" + slackEscape(s) + "`"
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

// truncateSlackText caps s at maxLen bytes without splitting a UTF-8 rune.
func truncateSlackText(s string, maxLen int) string {
	if len(s) <= maxLen {
		return s
	}
	const ellipsis = "…"
	cut := maxLen - len(ellipsis)
	if cut <= 0 {
		return ""
	}
	for cut > 0 && !utf8.RuneStart(s[cut]) {
		cut--
	}
	return s[:cut] + ellipsis
}
