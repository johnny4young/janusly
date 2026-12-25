package agentsession

import (
	"context"
	"encoding/json"
	"errors"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/signedingest"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	// MaxOpenGatesPerClient bounds pending gates; past it the call goes back to the runtime's own prompt.
	MaxOpenGatesPerClient = 20
	// defaultGateWait is how long a bridge that sends no wait holds a call.
	defaultGateWait = 2 * time.Minute
	minGateTTL      = time.Second
	maxGateTTL      = 10 * time.Minute
	// approvalWindow is how long an approval answers "allow" after it is given.
	approvalWindow = 2 * time.Minute
	// GateContentRetention is how long captured input outlives its gate.
	GateContentRetention = 7 * 24 * time.Hour
	maxGateContentBytes  = 8000
)

var (
	// ErrNotGated refuses a gate for a tool outside the client's gateTools.
	ErrNotGated = errors.New("this tool is not in the agent client's gateTools")
	// ErrGateSession refuses a gate for a session the client never reported.
	ErrGateSession = errors.New("agent session not found")
	// ErrGateContent refuses captured input from a client that does not capture content.
	ErrGateContent = errors.New("this agent client does not capture content")
	// ErrGateNotFound hides another client's gate.
	ErrGateNotFound = errors.New("gate not found")
)

// GateDecision maps a stored status to what the hook prints. An expired gate
// is "ask": never an allow by default.
func GateDecision(status string) string {
	switch status {
	case "approved":
		return hookwire.DecisionAllow
	case "denied":
		return hookwire.DecisionDeny
	case "pending":
		return hookwire.DecisionPending
	}
	return hookwire.DecisionAsk
}

// Gate is the bridge's reply plus what the server's own alerts and the
// escalation need.
type Gate struct {
	Reply hookwire.GateReply
	// Created is true only for the call that stored the gate, so a repeated
	// open never alerts again.
	Created   bool
	Tool      string
	ExpiresAt time.Time
	SessionID string
	// ExternalSessionID is the runtime's own id, the one a person recognizes.
	ExternalSessionID string
	Assignee          string
	EscalateTo        string
	// EscalateAt is nil once nothing is left to escalate.
	EscalateAt *time.Time
}

// EscalationDue reports whether a waiting gate has passed its first assignee's time.
func (g Gate) EscalationDue(now time.Time) bool {
	return g.Reply.Decision == hookwire.DecisionPending && g.EscalateAt != nil && !now.Before(*g.EscalateAt)
}

// OpenGate records a held tool call for the principal's client, or returns the
// gate that call already has.
func OpenGate(ctx context.Context, pool *pgxpool.Pool, principal *agentclient.Principal, request hookwire.GateRequest, now time.Time, newID func() string) (Gate, error) {
	if !agentclient.GateMatches(principal.GateTools, request.Tool) {
		return Gate{}, ErrNotGated
	}
	if request.Content != nil && !principal.CaptureContent {
		return Gate{}, ErrGateContent
	}
	now = now.UTC()
	tx, err := pool.Begin(ctx)
	if err != nil {
		return Gate{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(tx)
	sessionID, err := q.GetAgentSessionByExternal(ctx, store.GetAgentSessionByExternalParams{
		OrgID: principal.OrgID, AgentClientID: principal.ClientID, ExternalSessionID: request.SessionID,
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Gate{}, ErrGateSession
	}
	if err != nil {
		return Gate{}, err
	}
	call := store.GetAgentGateByCallParams{SessionID: sessionID, ToolUseID: request.ToolUseID}
	if existing, err := q.GetAgentGateByCall(ctx, call); err == nil {
		if err := tx.Commit(ctx); err != nil {
			return Gate{}, err
		}
		return sameCall(ctx, pool, principal, existing, request, now)
	} else if !errors.Is(err, pgx.ErrNoRows) {
		return Gate{}, err
	}
	if err := q.LockAgentClientSessions(ctx, principal.ClientID); err != nil {
		return Gate{}, err
	}
	if err := q.ExpireAgentGatesForClient(ctx, store.ExpireAgentGatesForClientParams{AgentClientID: principal.ClientID, Now: now}); err != nil {
		return Gate{}, err
	}
	open, err := q.CountPendingAgentGates(ctx, principal.ClientID)
	if err != nil {
		return Gate{}, err
	}
	if open >= MaxOpenGatesPerClient {
		return Gate{Reply: hookwire.GateReply{Decision: hookwire.DecisionAsk}}, tx.Commit(ctx)
	}
	var content json.RawMessage
	if request.Content != nil {
		content = grammar.SafePersistPayload(signedingest.Scrub(map[string]any{"input": request.Content.Input}),
			grammar.PersistOptions{MaxBytes: grammar.PersistUnbounded})
		// Input that does not fit is stored as not captured: the decider must
		// never read a cut-off argument as the whole call.
		if len(content) > maxGateContentBytes {
			content = nil
		}
	}
	assignee, escalateTo, err := principal.GatePeople(ctx, q)
	if err != nil {
		return Gate{}, err
	}
	var escalateAt *time.Time
	if escalateTo != "" {
		at := now.Add(escalationDelay(principal.GateEscalateAfter, request.WaitSeconds))
		escalateAt = &at
	}
	gate, err := q.InsertAgentGate(ctx, store.InsertAgentGateParams{
		ID: newID(), OrgID: principal.OrgID, AgentClientID: principal.ClientID, SessionID: sessionID,
		ToolUseID: request.ToolUseID, Tool: request.Tool, McpServer: text(request.MCPServer), AgentID: text(request.AgentID),
		Content: content, ExpiresAt: now.Add(gateTTL(request.WaitSeconds)),
		Assignee: text(assignee), EscalateTo: text(escalateTo), EscalateAt: escalateAt,
	})
	if errors.Is(err, pgx.ErrNoRows) {
		// The same call raced in; answer with its gate.
		existing, err := q.GetAgentGateByCall(ctx, call)
		if err != nil {
			return Gate{}, err
		}
		if err := tx.Commit(ctx); err != nil {
			return Gate{}, err
		}
		return sameCall(ctx, pool, principal, existing, request, now)
	}
	if err != nil {
		return Gate{}, err
	}
	return Gate{
		Reply: gateReply(gate, now), Created: true, Tool: gate.Tool, ExpiresAt: gate.ExpiresAt,
		SessionID: gate.SessionID, ExternalSessionID: request.SessionID, Assignee: gate.Assignee.String,
	}, tx.Commit(ctx)
}

// bridgeWait is how long the bridge really holds the call.
func bridgeWait(waitSeconds int) time.Duration {
	if waitSeconds <= 0 {
		return defaultGateWait
	}
	return time.Duration(waitSeconds)*time.Second - hookwire.GateWaitSlack
}

// gateTTL ends a gate just before its bridge gives up, so a decision is either
// accepted and read by the agent, or refused as too late.
func gateTTL(waitSeconds int) time.Duration {
	return min(max(bridgeWait(waitSeconds)-hookwire.GateCloseMargin, minGateTTL), maxGateTTL)
}

// escalationDelay keeps the escalation inside the first half of the bridge's
// real wait, so the second person has about as long as the first.
func escalationDelay(after time.Duration, waitSeconds int) time.Duration {
	return max(min(after, bridgeWait(waitSeconds)/2), time.Second)
}

func gateReply(gate store.AgentSessionGate, now time.Time) hookwire.GateReply {
	return hookwire.GateReply{GateID: gate.ID, Decision: liveDecision(gate.Status, gate.ExpiresAt, gate.DecidedAt, now), Reason: gate.Reason.String}
}

// sameCall answers a repeated open as a poll of the stored gate, only when it
// names the same tool: a decision never carries over to another call.
func sameCall(ctx context.Context, pool *pgxpool.Pool, principal *agentclient.Principal, gate store.AgentSessionGate, request hookwire.GateRequest, now time.Time) (Gate, error) {
	if gate.Tool != request.Tool || gate.McpServer.String != request.MCPServer {
		return Gate{Reply: hookwire.GateReply{Decision: hookwire.DecisionAsk}}, nil
	}
	return ReadGate(ctx, pool, principal, gate.ID, now)
}

// liveDecision never lets a decision outlive its moment: an unanswered gate
// past its expiry, and an approval older than approvalWindow, are "ask".
func liveDecision(status string, expiresAt time.Time, decidedAt *time.Time, now time.Time) string {
	switch {
	case status == "pending" && !now.Before(expiresAt):
		return hookwire.DecisionAsk
	case status == "approved" && (decidedAt == nil || now.Sub(*decidedAt) > approvalWindow):
		return hookwire.DecisionAsk
	}
	return GateDecision(status)
}

// ReadGate is what the agent reads, on a poll or a repeated open: only its own
// client's gate. It closes an expired gate before answering "ask", so no
// decision is accepted afterwards.
func ReadGate(ctx context.Context, pool *pgxpool.Pool, principal *agentclient.Principal, gateID string, now time.Time) (Gate, error) {
	q := store.New(pool)
	key := store.GetAgentGateForClientParams{OrgID: principal.OrgID, AgentClientID: principal.ClientID, ID: gateID}
	row, err := q.GetAgentGateForClient(ctx, key)
	if err == nil && row.Status == "pending" && !now.Before(row.ExpiresAt) {
		if err := q.ExpireAgentGate(ctx, store.ExpireAgentGateParams{
			OrgID: key.OrgID, AgentClientID: key.AgentClientID, ID: key.ID, Now: now.UTC(),
		}); err != nil {
			return Gate{}, err
		}
		row, err = q.GetAgentGateForClient(ctx, key)
	}
	if errors.Is(err, pgx.ErrNoRows) {
		return Gate{}, ErrGateNotFound
	}
	if err != nil {
		return Gate{}, err
	}
	gate := Gate{
		Reply: hookwire.GateReply{GateID: row.ID, Decision: liveDecision(row.Status, row.ExpiresAt, row.DecidedAt, now.UTC()), Reason: row.Reason.String},
		Tool:  row.Tool, ExpiresAt: row.ExpiresAt, SessionID: row.SessionID, ExternalSessionID: row.ExternalSessionID,
		Assignee: row.Assignee.String, EscalateTo: row.EscalateTo.String,
	}
	if row.EscalatedAt == nil {
		gate.EscalateAt = row.EscalateAt
	}
	return gate, nil
}
