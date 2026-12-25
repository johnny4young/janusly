// Recovery alerting dispatcher — the runtime's port of the contract's
// alert subsystem core: enabled policies for (org, trigger) evaluate
// their per-trigger parameters against the event payload, a cooldown
// dedupe (policy + dedupe key) suppresses repeat noise, and delivery
// runs through the SAME SSRF-guarded HTTP chokepoint the `http` node
// uses (webhook and Slack channels; any other saved channel type records
// dispatcher_unavailable). Producers NEVER break their primary flow:
// DispatchAlert swallows every error and is called strictly AFTER the
// producing transaction commits.
package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"net/http/httptrace"
	"net/url"
	"os"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/httpcontract"
	"github.com/johnny4young/janusly/internal/secretstore"
	"github.com/johnny4young/janusly/internal/store"
)

// AlertTriggers is the closed trigger catalog: exactly the triggers some
// producer dispatches.
var AlertTriggers = map[string]bool{
	"dlq.entry_created":                true,
	"approval.stalled":                 true,
	"tool_approval.requested":          true,
	"agent_gate.opened":                true,
	"publish_request.created":          true,
	"recovery_item.created":            true,
	"workflow.circuit_breaker_tripped": true,
}

const (
	// AlertSettleTimeout bounds recording a dispatch after its deliveries end.
	AlertSettleTimeout = time.Second
	// maxAlertDeliveries bounds the channels one alert calls at a time.
	maxAlertDeliveries = 32
)

// alertDeliveryTimeout bounds one channel, DNS lookup included: the five a
// policy can have finish within a minute, the shortest cooldown.
var alertDeliveryTimeout = 10 * time.Second

// AlertURLUsable reports whether delivery can ever send to the URL as written.
// The http node allows an empty host: with private targets on, "http://:8080"
// reaches this machine.
func AlertURLUsable(rawURL string) bool {
	if _, err := httpcontract.ResolveNodeConfig(map[string]any{"url": rawURL}, false); err != nil {
		return false
	}
	parsed, err := url.Parse(rawURL)
	if err != nil || strings.TrimSuffix(parsed.Hostname(), ".") == "" {
		return false
	}
	port, err := strconv.ParseUint(parsed.Port(), 10, 16)
	return parsed.Port() == "" || (err == nil && port > 0)
}

// alertHTTPDeliver posts one JSON payload through the http-node
// chokepoint (SSRF validation + pinned dial + bounded body inherited).
var alertHTTPDeliver = func(ctx context.Context, url string, payload map[string]any) error {
	ctx, cancel := context.WithTimeout(ctx, alertDeliveryTimeout)
	defer cancel()
	var connected atomic.Bool
	ctx = httptrace.WithClientTrace(ctx, &httptrace.ClientTrace{
		GotConn: func(httptrace.GotConnInfo) { connected.Store(true) },
	})
	execute := executors.NewHTTPExecutor(executors.HTTPOptions{})
	_, err := execute(ctx, executors.Input{Config: map[string]any{
		"url": url, "method": "POST", "body": payload, "timeoutMs": 5000,
	}})
	if err != nil {
		// An unusable or blocked URL fails every time, so its key holds.
		refused := !AlertURLUsable(url) || executors.IsTargetBlocked(err)
		return alertDeliveryError{cause: err, unreached: !connected.Load() && !refused}
	}
	return nil
}

// alertDeliveryError reads as a fixed code: the transport error embeds the
// URL, which often holds a token. unreached means the lookup, dial or TLS
// handshake failed.
type alertDeliveryError struct {
	cause     error
	unreached bool
}

func (e alertDeliveryError) Error() string { return slackDeliveryError(e) }
func (e alertDeliveryError) Unwrap() error { return e.cause }

func alertStringList(params map[string]any, key string) []string {
	raw, _ := params[key].([]any)
	out := make([]string, 0, len(raw))
	for _, entry := range raw {
		if s, ok := entry.(string); ok {
			out = append(out, s)
		}
	}
	return out
}

func alertListAllows(list []string, value string) bool {
	if len(list) == 0 {
		return true
	}
	return slices.Contains(list, value)
}

// alertPatternMatches treats the pattern as a glob found anywhere in the
// signature. Past the matcher's length limit it is plain text, because saved
// patterns were never bounded.
func alertPatternMatches(signature, pattern string) bool {
	matched, err := grammar.MatchesGlob(signature, "*"+pattern+"*")
	if err != nil {
		return strings.Contains(signature, pattern)
	}
	return matched
}

// alertPolicyMatches evaluates the runtime-supported per-trigger parameter
// filters against the payload; an unknown parameter never blocks (the
// policy write validated shape, matching stays permissive-by-default).
func alertPolicyMatches(trigger string, params map[string]any, payload map[string]any) bool {
	workflowID, _ := payload["workflowId"].(string)
	if !alertListAllows(alertStringList(params, "workflowIds"), workflowID) {
		return false
	}
	switch trigger {
	case "dlq.entry_created":
		if pattern, ok := params["errorSignaturePattern"].(string); ok && pattern != "" {
			sig, _ := payload["errorSignature"].(string)
			if !alertPatternMatches(sig, pattern) {
				return false
			}
		}
	case "approval.stalled":
		// Nudges fire on the node's own cadence; a policy still waits out its
		// configured stall threshold before paging.
		if minutes, ok := params["stalledMinutes"].(float64); ok && minutes > 0 {
			waited, _ := payload["waitingMs"].(int64)
			if float64(waited) < minutes*float64(time.Minute/time.Millisecond) {
				return false
			}
		}
	case "recovery_item.created":
		severity, _ := payload["severity"].(string)
		if !alertListAllows(alertStringList(params, "severities"), severity) {
			return false
		}
	}
	return true
}

// DispatchAlert evaluates every enabled policy for (org, trigger) and
// records one alert_dispatches row per fired policy. Channels are called in
// parallel, so a slow one delays no other. Never returns an error — alerting
// must not break the producer.
func (e *Engine) DispatchAlert(ctx context.Context, orgID, trigger string, payload map[string]any) {
	if !AlertTriggers[trigger] {
		return
	}
	q := store.New(e.pool)
	policies, err := q.ListEnabledAlertPolicies(ctx, store.ListEnabledAlertPoliciesParams{
		OrgID: orgID, Trigger: trigger,
	})
	if err != nil {
		slog.Warn("[alerts] policy scan failed", "trigger", trigger, "error", err)
		return
	}
	dedupeKey, _ := payload["dedupeKey"].(string)
	if dedupeKey == "" {
		dedupeKey = trigger
	}
	payloadJSON, err := json.Marshal(payload)
	if err != nil {
		return
	}
	slots := make(chan struct{}, maxAlertDeliveries)
	var deliveries sync.WaitGroup
	defer deliveries.Wait()
	for _, policy := range policies {
		var params map[string]any
		_ = json.Unmarshal(policy.Parameters, &params)
		if !alertPolicyMatches(trigger, params, payload) {
			continue
		}
		// Cooldown: a same-key dispatch inside the window suppresses this
		// one. The slot is CLAIMED before delivery so concurrent replicas
		// cannot both pass the window and both page.
		since := time.Now().UTC().Add(-time.Duration(policy.CooldownSeconds) * time.Second)
		dispatchID := e.newID()
		if !e.claimAlertDispatch(ctx, dispatchID, orgID, policy.ID, dedupeKey, since, payloadJSON) {
			continue
		}
		deliveries.Go(func() { e.deliverAlert(ctx, dispatchID, orgID, trigger, policy, payload, slots) })
	}
}

// deliverAlert sends one claimed dispatch to its policy's channels, each with
// its own time, and records what happened.
func (e *Engine) deliverAlert(
	ctx context.Context, dispatchID, orgID, trigger string, policy store.AlertPolicy,
	payload map[string]any, slots chan struct{},
) {
	var channels []map[string]any
	_ = json.Unmarshal(policy.Channels, &channels)
	q := store.New(e.pool)
	results := make([]map[string]any, len(channels))
	var sending sync.WaitGroup
	for i, channel := range channels {
		channelType, _ := channel["type"].(string)
		results[i] = map[string]any{"type": channelType, "status": "failed", "error": "delivery_failed"}
		sending.Go(func() {
			// Outside the caller's goroutine nothing else stops a panic.
			defer func() {
				if cause := recover(); cause != nil {
					slog.Error("[alerts] delivery panicked", "policyId", policy.ID, "panic", cause)
				}
			}()
			slots <- struct{}{}
			defer func() { <-slots }()
			if failure := deliverAlertChannel(ctx, q, orgID, trigger, policy.Name, channelType, channel, payload); failure != "" {
				results[i]["error"] = failure
				return
			}
			results[i] = map[string]any{"type": channelType, "status": "delivered"}
		})
	}
	sending.Wait()
	outcome := "failed"
	if slices.ContainsFunc(results, func(result map[string]any) bool { return result["status"] == "delivered" }) {
		outcome = "delivered"
	}
	resultsJSON, _ := json.Marshal(results)
	// A delivery that used all of ctx is still recorded.
	settleCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), AlertSettleTimeout)
	defer cancel()
	if err := q.SettleAlertDispatch(settleCtx, store.SettleAlertDispatchParams{
		ID: dispatchID, Outcome: outcome, ChannelResults: resultsJSON,
	}); err != nil {
		slog.Warn("[alerts] dispatch record failed", "policyId", policy.ID, "error", err)
	}
}

// deliverAlertChannel returns why the channel failed, or "" once delivered.
func deliverAlertChannel(
	ctx context.Context, q *store.Queries, orgID, trigger, policyName, channelType string,
	channel, payload map[string]any,
) string {
	params, _ := channel["params"].(map[string]any)
	switch channelType {
	case "webhook":
		hookURL, _ := params["url"].(string)
		if err := alertHTTPDeliver(ctx, hookURL, map[string]any{
			"trigger": trigger, "policy": policyName, "payload": payload,
		}); err != nil {
			return err.Error()
		}
		return ""
	case "slack":
		credName := strings.TrimSpace(payloadText(params, "credential"))
		if credName == "" {
			return "dispatcher_unavailable"
		}
		hookURL, errCode := resolveSlackAlertWebhook(ctx, q, orgID, credName)
		if errCode != "" {
			return errCode
		}
		card := BuildSlackAlertPayload(trigger, policyName, withSlackAssignee(ctx, q, orgID, payload))
		if err := alertHTTPDeliver(ctx, hookURL, card); err != nil {
			return slackDeliveryError(err)
		}
		return ""
	}
	// Email/github delivery needs the integrations wave — the durable record
	// stays honest (same posture as the recovery-item handoff).
	return "dispatcher_unavailable"
}

// withSlackAssignee adds the assignee's Slack id for a card only: the mapping
// never reaches the stored payload or another channel.
func withSlackAssignee(ctx context.Context, q *store.Queries, orgID string, payload map[string]any) map[string]any {
	userID := payloadText(payload, "assigneeUserId")
	if userID == "" {
		return payload
	}
	ids, err := q.ListSlackUserIDsForMember(ctx, store.ListSlackUserIDsForMemberParams{OrgID: orgID, UserID: userID})
	if err != nil {
		slog.Warn("[alerts] assignee lookup failed", "error", err)
	}
	// Two different Slack ids name nobody in particular.
	if len(ids) != 1 {
		return payload
	}
	card := maps.Clone(payload)
	card["assigneeSlackId"] = ids[0]
	return card
}

// claimAlertDispatch takes the (org, policy, dedupe key) advisory lock and
// inserts the dispatch row only when the cooldown window is genuinely
// empty. Reports whether THIS caller owns the delivery.
func (e *Engine) claimAlertDispatch(
	ctx context.Context, dispatchID, orgID, policyID, dedupeKey string,
	since time.Time, payloadJSON []byte,
) bool {
	tx, err := e.pool.Begin(ctx)
	if err != nil {
		slog.Warn("[alerts] dispatch claim failed", "policyId", policyID, "error", err)
		return false
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(e.wrapTx(tx))
	if err := q.AcquireAlertDedupeLock(ctx, orgID+"|"+policyID+"|"+dedupeKey); err != nil {
		slog.Warn("[alerts] dispatch lock failed", "policyId", policyID, "error", err)
		return false
	}
	claimed, err := q.ClaimAlertDispatch(ctx, store.ClaimAlertDispatchParams{
		ID: dispatchID, OrgID: orgID, PolicyID: policyID, DedupeKey: dedupeKey,
		TriggerPayload: payloadJSON, Since: since,
	})
	if err != nil {
		slog.Warn("[alerts] dispatch claim failed", "policyId", policyID, "error", err)
		return false
	}
	if claimed == 0 {
		return false
	}
	if err := tx.Commit(ctx); err != nil {
		slog.Warn("[alerts] dispatch claim commit failed", "policyId", policyID, "error", err)
		return false
	}
	return true
}

// slackDeliveryError names a failed Slack delivery without echoing the
// transport error, which embeds the secret webhook URL. ClaimAlertDispatch
// reads these codes to tell a refusal from an unknown result.
func slackDeliveryError(err error) string {
	if delivery, ok := errors.AsType[alertDeliveryError](err); ok && delivery.unreached {
		return "delivery_unreachable"
	}
	if shaped, ok := errors.AsType[*executors.ExecErrorShape](err); ok {
		if shaped.Code == "ETIMEDOUT" {
			return "delivery_timeout"
		}
		// Details mark a status that answered a redirect, not the alert.
		if shaped.StatusCode > 0 && shaped.Details == nil {
			return fmt.Sprintf("delivery_http_%d", shaped.StatusCode)
		}
	}
	return "delivery_failed"
}

func resolveSlackAlertWebhook(ctx context.Context, q *store.Queries, orgID, credName string) (string, string) {
	cred, err := q.GetCredentialByName(ctx, store.GetCredentialByNameParams{
		OrgID: orgID, Kind: "slack_webhook", Name: credName,
	})
	if err != nil {
		return "", "credential_not_found"
	}
	if cred.ExpiresAt != nil && !cred.ExpiresAt.After(time.Now().UTC()) {
		return "", "credential_expired"
	}
	hookURL := strings.TrimSpace(secretstore.ResolveCredentialSecretRef(ctx, q, orgID, cred.SecretRef))
	if hookURL == "" {
		return "", "credential_unresolvable"
	}
	parsed, err := url.Parse(hookURL)
	if err != nil || parsed.Host == "" {
		return "", "invalid_slack_webhook_url"
	}
	host := strings.ToLower(parsed.Hostname())
	allowPrivate := strings.EqualFold(strings.TrimSpace(os.Getenv("ALLOW_PRIVATE_HTTP_TARGETS")), "true")
	if parsed.Scheme == "https" && host == "hooks.slack.com" {
		return hookURL, ""
	}
	if allowPrivate && (parsed.Scheme == "http" || parsed.Scheme == "https") {
		return hookURL, ""
	}
	return "", "slack_webhook_host_refused"
}
