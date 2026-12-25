package agentsessions

import (
	"context"
	"encoding/json"
	"errors"
	"maps"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/agentsession"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	gateDecidedAction   = "agent_gate.decided"
	gateEscalatedAction = "agent_gate.escalated"
)

func init() {
	audit.RegisterRuntimeAction(gateDecidedAction)
	audit.RegisterRuntimeAction(gateEscalatedAction)
}

// GateAlertTimeout bounds a delivery that outlives its answer. It stays under
// the server's shutdown grace, so the delivery ends before the pools close.
const GateAlertTimeout = 8 * time.Second

const (
	gateOpenedTrigger        = "agent_gate.opened"
	gateNotifyChannel        = "janusly_agent_gates"
	gatePollInterval         = time.Second
	gatePollIntervalListenOK = 5 * time.Second
	gateListenPingInterval   = 90 * time.Second
	gateConnCloseTimeout     = 2 * time.Second
)

// GateHub fans Postgres gate-decision notifications to active long-pollers.
// Loss degrades cleanly to per-request polling.
type GateHub struct {
	mu        sync.Mutex
	subs      map[string][]chan struct{}
	listening atomic.Bool
}

// NewGateHub returns a ready notification hub for agent gates.
func NewGateHub() *GateHub {
	return &GateHub{subs: map[string][]chan struct{}{}}
}

func (h *GateHub) subscribe(gateID string) (<-chan struct{}, func()) {
	ch := make(chan struct{}, 1)
	h.mu.Lock()
	h.subs[gateID] = append(h.subs[gateID], ch)
	h.mu.Unlock()
	return ch, func() {
		h.mu.Lock()
		defer h.mu.Unlock()
		subs := h.subs[gateID]
		for i, candidate := range subs {
			if candidate == ch {
				h.subs[gateID] = append(subs[:i], subs[i+1:]...)
				break
			}
		}
		if len(h.subs[gateID]) == 0 {
			delete(h.subs, gateID)
		}
	}
}

func (h *GateHub) wake(gateID string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, ch := range h.subs[gateID] {
		select {
		case ch <- struct{}{}:
		default:
		}
	}
}

// Listen owns one hijacked LISTEN connection until ctx is cancelled.
func (h *GateHub) Listen(ctx context.Context, pool *pgxpool.Pool) {
	for {
		if ctx.Err() != nil {
			return
		}
		pooled, err := pool.Acquire(ctx)
		if err == nil {
			conn := pooled.Hijack()
			if _, listenErr := conn.Exec(ctx, "listen "+gateNotifyChannel); listenErr == nil {
				h.listening.Store(true)
				for {
					waitCtx, cancelWait := context.WithTimeout(ctx, gateListenPingInterval)
					notification, waitErr := conn.WaitForNotification(waitCtx)
					cancelWait()
					if waitErr != nil {
						if errors.Is(waitErr, context.DeadlineExceeded) && ctx.Err() == nil {
							pingCtx, cancelPing := context.WithTimeout(ctx, gateConnCloseTimeout)
							pingErr := conn.Ping(pingCtx)
							cancelPing()
							if pingErr == nil {
								continue
							}
						}
						break
					}
					h.wake(notification.Payload)
				}
				h.listening.Store(false)
			}
			closeCtx, cancelClose := context.WithTimeout(context.Background(), gateConnCloseTimeout)
			_ = conn.Close(closeCtx)
			cancelClose()
		}
		if ctx.Err() != nil {
			return
		}
		select {
		case <-time.After(time.Second):
		case <-ctx.Done():
			return
		}
	}
}

// pollSlots bounds the long polls one client holds open in this process, so
// polling costs at most that many queries a second per client.
type pollSlots struct {
	mu   sync.Mutex
	held map[string]int
}

func (p *pollSlots) take(clientID string) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.held[clientID] >= agentsession.MaxOpenGatesPerClient {
		return false
	}
	if p.held == nil {
		p.held = map[string]int{}
	}
	p.held[clientID]++
	return true
}

func (p *pollSlots) release(clientID string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.held[clientID]--; p.held[clientID] <= 0 {
		delete(p.held, clientID)
	}
}

// OpenGate handles POST /agent-sessions/gates for an authenticated principal.
func OpenGate(deps IngestDeps) func(http.ResponseWriter, *http.Request, *agentclient.Principal) {
	now := clock(deps.Now)
	return func(w http.ResponseWriter, r *http.Request, principal *agentclient.Principal) {
		raw, at, ok := admit(w, r, principal, deps.Limiter, now, hookwire.MaxGateBodyBytes)
		if !ok {
			return
		}
		request, err := hookwire.ParseGateRequest(raw)
		if err != nil {
			httpkit.WriteUnversioned(w, httpkit.Error(http.StatusBadRequest, "agent_gate_invalid_request", err.Error(), nil))
			return
		}
		opened, err := agentsession.OpenGate(r.Context(), deps.Pool, principal, request, at, deps.NewID)
		if err != nil || !opened.Created {
			writeGate(w, deps, opened.Reply, err)
			return
		}
		answerThen(w, r, opened.Reply, func(ctx context.Context) { notifyGate(ctx, deps, principal, opened, false) })
	}
}

// notifyGate alerts that a gate waits on a person: when it opens, and again
// when it escalates, through the same policies under another dedupe key.
func notifyGate(ctx context.Context, deps IngestDeps, principal *agentclient.Principal, gate agentsession.Gate, escalated bool) {
	if deps.DispatchAlert == nil {
		return
	}
	payload := map[string]any{
		"dedupeKey":     "agent_gate:" + gate.Reply.GateID,
		"gateId":        gate.Reply.GateID,
		"tool":          gate.Tool,
		"sessionId":     gate.ExternalSessionID,
		"agentClientId": principal.ClientID,
		"expiresAt":     gate.ExpiresAt.UTC().Format(time.RFC3339),
	}
	if escalated {
		payload["dedupeKey"] = "agent_gate:" + gate.Reply.GateID + ":escalated"
	}
	if gate.Assignee != "" {
		payload["assigneeUserId"], payload["escalated"] = gate.Assignee, escalated
		// Two different Slack ids name nobody in particular.
		ids, err := store.New(deps.Pool).ListSlackUserIDsForMember(ctx, store.ListSlackUserIDsForMemberParams{
			OrgID: principal.OrgID, UserID: gate.Assignee,
		})
		if err != nil {
			logGateError(deps, "agent gate mention lookup failed", err)
		} else if len(ids) == 1 {
			payload["assigneeSlackId"] = ids[0]
		}
	}
	deps.DispatchAlert(ctx, principal.OrgID, gateOpenedTrigger, payload)
}

// escalateGate hands a due gate to its second person, with the audit row in
// the same transaction. It reports false when another poll escalated it first
// or a person decided meanwhile.
func escalateGate(ctx context.Context, deps IngestDeps, principal *agentclient.Principal, gate agentsession.Gate, at time.Time) (agentsession.Gate, bool, error) {
	tx, err := deps.Pool.Begin(ctx)
	if err != nil {
		return gate, false, err
	}
	defer func() { _ = tx.Rollback(ctx) }()
	row, err := store.New(tx).EscalateAgentGate(ctx, store.EscalateAgentGateParams{
		OrgID: principal.OrgID, AgentClientID: principal.ClientID, ID: gate.Reply.GateID, Now: at.UTC(),
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return gate, false, nil
	}
	if err != nil {
		return gate, false, err
	}
	if err := deps.Audit.SystemWriteInTx(ctx, tx, principal.OrgID, "system", gateEscalatedAction, audit.Options{
		TargetType: "agent_gate", TargetID: row.ID,
		Metadata: map[string]any{
			"tool": row.Tool, "sessionId": row.SessionID, "agentClientId": row.AgentClientID,
			"from": gate.Assignee, "to": row.Assignee.String,
		},
	}); err != nil {
		return gate, false, err
	}
	if err := tx.Commit(ctx); err != nil {
		return gate, false, err
	}
	gate.Assignee, gate.EscalateAt = row.Assignee.String, nil
	return gate, true, nil
}

// answerThen sends the reply and then runs deliver inside the same request: a
// slow channel never holds the agent, and Shutdown still waits for it.
func answerThen(w http.ResponseWriter, r *http.Request, reply hookwire.GateReply, deliver func(context.Context)) {
	body, _ := json.Marshal(reply)
	w.Header().Set("Content-Type", "application/json")
	// With its length the answer is complete before the handler returns; with
	// the close the next poll does not queue behind the delivery.
	w.Header().Set("Content-Length", strconv.Itoa(len(body)))
	w.Header().Set("Connection", "close")
	_, _ = w.Write(body)
	_ = http.NewResponseController(w).Flush()
	ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), GateAlertTimeout)
	defer cancel()
	deliver(ctx)
}

// PollGate handles GET /agent-sessions/gates/{gateId}/decision: it answers as soon as
// the gate is decided, or after `wait` seconds (at most 25) with "pending".
// It holds nothing beyond the request itself.
func PollGate(deps IngestDeps) func(http.ResponseWriter, *http.Request, *agentclient.Principal) {
	now := clock(deps.Now)
	slots := &pollSlots{}
	return func(w http.ResponseWriter, r *http.Request, principal *agentclient.Principal) {
		if _, _, ok := admit(w, r, principal, deps.Limiter, now, 0); !ok {
			return
		}
		wait, _ := strconv.Atoi(r.URL.Query().Get("wait"))
		wait = min(max(wait, 0), hookwire.MaxGateWaitSeconds)
		// Past the cap the poll answers at once instead of waiting.
		release := func() {}
		if wait > 0 && slots.take(principal.ClientID) {
			release = sync.OnceFunc(func() { slots.release(principal.ClientID) })
			defer release()
		} else {
			wait = 0
		}
		gateID := r.PathValue("gateId")
		var wake <-chan struct{}
		if deps.GateHub != nil && wait > 0 {
			var unsubscribe func()
			wake, unsubscribe = deps.GateHub.subscribe(gateID)
			defer unsubscribe()
		}
		var shutdownDone <-chan struct{}
		if deps.ShutdownCtx != nil {
			shutdownDone = deps.ShutdownCtx.Done()
		}
		deadline := time.Now().Add(time.Duration(wait) * time.Second)
		// One try per poll: a failing write waits for the next poll.
		mayEscalate := true
		for {
			at := now()
			gate, err := agentsession.ReadGate(r.Context(), deps.Pool, principal, gateID, at)
			if err == nil && mayEscalate && gate.EscalationDue(at) {
				mayEscalate = false
				escalated, won, err := escalateGate(r.Context(), deps, principal, gate, at)
				if won {
					release()
					answerThen(w, r, escalated.Reply, func(ctx context.Context) { notifyGate(ctx, deps, principal, escalated, true) })
					return
				}
				if err == nil {
					continue
				}
				logGateError(deps, "agent gate escalation failed", err)
			}
			remaining := time.Until(deadline)
			if err != nil || gate.Reply.Decision != hookwire.DecisionPending || remaining <= 0 {
				writeGate(w, deps, gate.Reply, err)
				return
			}
			interval := gatePollInterval
			if deps.GateHub != nil && deps.GateHub.listening.Load() {
				interval = gatePollIntervalListenOK
			}
			if remaining < interval {
				interval = remaining
			}
			if mayEscalate && gate.EscalateAt != nil {
				interval = min(interval, gate.EscalateAt.Sub(at))
			}
			timer := time.NewTimer(interval)
			select {
			case <-r.Context().Done():
				timer.Stop()
				return
			case <-shutdownDone:
				timer.Stop()
				// Return pending immediately so the bridge re-polls cleanly without holding shutdown.
				writeGate(w, deps, gate.Reply, nil)
				return
			case <-wake:
				timer.Stop()
			case <-timer.C:
			}
		}
	}
}

func clock(now func() time.Time) func() time.Time {
	if now == nil {
		return time.Now
	}
	return now
}

func logGateError(deps IngestDeps, message string, err error) {
	if deps.Logger != nil {
		deps.Logger.Error(message, "error", err)
	}
}

func writeGate(w http.ResponseWriter, deps IngestDeps, reply hookwire.GateReply, err error) {
	switch {
	case errors.Is(err, agentsession.ErrNotGated):
		httpkit.WriteUnversioned(w, httpkit.Error(http.StatusConflict, "agent_gate_not_gated", err.Error(), nil))
	case errors.Is(err, agentsession.ErrGateContent):
		httpkit.WriteUnversioned(w, httpkit.Error(http.StatusBadRequest, "agent_gate_content_refused", err.Error(), nil))
	case errors.Is(err, agentsession.ErrGateSession), errors.Is(err, agentsession.ErrGateNotFound):
		httpkit.WriteUnversioned(w, httpkit.Error(http.StatusNotFound, "agent_gate_not_found", "gate or session not found", nil))
	case err != nil:
		logGateError(deps, "agent gate failed", err)
		httpkit.WriteUnversioned(w, httpkit.Error(http.StatusInternalServerError, "internal_error", "Internal error", nil))
	default:
		httpkit.WriteUnversioned(w, httpkit.OK(reply))
	}
}

type decideBody struct {
	Decision string `json:"decision"`
	Reason   string `json:"reason"`
}

// decide is a person's answer to a held tool call. Agent and service tokens
// never decide; the client's creator may, unless the organization requires a
// second person.
func (s *service) decide(r *http.Request, rc httpkit.Request) httpkit.Result {
	if rc.Auth == nil || !auth.IsPersonMode(rc.Auth.Mode) {
		return httpkit.Error(http.StatusForbidden, "person_required", "only a signed-in person decides a gate", nil)
	}
	var body decideBody
	if err := httpkit.DecodeBodyBounded(r, &body, 4<<10); err != nil {
		return httpkit.Error(http.StatusBadRequest, "invalid_body", "request body is not a valid gate decision", nil)
	}
	return DecideGateByActor(r.Context(), s.pool, s.audit, s.now, rc.Auth, rc.OrgID, rc.UserID, r.PathValue("gateId"), body.Decision, body.Reason, nil)
}

// DecideGateByActor records one person's approve/deny decision on a pending
// agent gate, shared by both the web API and signed Slack interactions.
func DecideGateByActor(
	ctx context.Context,
	pool *pgxpool.Pool,
	auditWriter audit.Writer,
	nowFn func() time.Time,
	actorAuth *auth.Context,
	orgID, userID, gateID, decision, rawReason string,
	extraAudit map[string]any,
) httpkit.Result {
	status := map[string]string{"approve": "approved", "deny": "denied"}[decision]
	reason := strings.TrimSpace(rawReason)
	if status == "" || len(reason) > 500 {
		return httpkit.Error(http.StatusBadRequest, "invalid_decision", "decision must be approve or deny, with a reason of at most 500 characters", nil)
	}
	if uuid.Validate(gateID) != nil {
		return gateNotFound()
	}
	q := store.New(pool)
	gate, err := q.GetAgentGate(ctx, store.GetAgentGateParams{OrgID: orgID, ID: gateID})
	if errors.Is(err, pgx.ErrNoRows) {
		return gateNotFound()
	}
	if err != nil {
		return internalError()
	}
	if gate.ClientCreatedBy == userID && orgconfig.AgentCreatorExcluded(ctx, q, orgID) {
		return httpkit.Error(http.StatusForbidden, "agent_gate_self_decision",
			"this organization requires someone other than the agent client's creator to decide", nil)
	}
	now := time.Now().UTC()
	if nowFn != nil {
		now = nowFn().UTC()
	}
	decided, err := q.DecideAgentGate(ctx, store.DecideAgentGateParams{
		OrgID: orgID, ID: gateID, Status: status, DecidedBy: pgtype.Text{String: userID, Valid: true},
		DecidedAt: &now, Reason: pgtype.Text{String: reason, Valid: reason != ""},
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return httpkit.Error(http.StatusConflict, "agent_gate_settled", "this gate was already decided or has expired", nil)
	}
	if err != nil {
		return internalError()
	}
	// Best-effort wake-up for any long-poller waiting on this gate.
	_, _ = pool.Exec(ctx, "SELECT pg_notify($1, $2)", gateNotifyChannel, decided.ID)
	meta := map[string]any{
		"decision": decided.Status, "tool": decided.Tool, "sessionId": decided.SessionID,
		"agentClientId": decided.AgentClientID, "contentCaptured": len(gate.Content) > 0,
	}
	maps.Copy(meta, extraAudit)
	auditWriter.Write(ctx, pool, actorAuth, gateDecidedAction, audit.Options{
		TargetType: "agent_gate", TargetID: decided.ID,
		Metadata: meta,
	})
	return httpkit.OK(map[string]any{"gate": map[string]any{"id": decided.ID, "status": decided.Status}})
}

func gateNotFound() httpkit.Result {
	return httpkit.Error(http.StatusNotFound, "agent_gate_not_found", "gate not found", nil)
}

func (s *service) secondPerson(r *http.Request, rc httpkit.Request) bool {
	return orgconfig.AgentCreatorExcluded(r.Context(), store.New(s.pool), rc.OrgID)
}

// pendingGates lists the session's open gates; canDecide says whether this
// viewer's decision would be accepted.
func (s *service) pendingGates(r *http.Request, rc httpkit.Request, sessionID, clientCreatedBy string) ([]map[string]any, error) {
	rows, err := store.New(s.pool).ListPendingAgentGatesForSession(r.Context(), store.ListPendingAgentGatesForSessionParams{
		OrgID: rc.OrgID, SessionID: sessionID, Now: s.now().UTC(),
	})
	if err != nil {
		return nil, err
	}
	// Captured input is for people of the deciding role only; a reader sees
	// that it exists, not what it holds.
	decider := len(rows) > 0 && rc.Auth != nil && auth.IsPersonMode(rc.Auth.Mode) &&
		holds(r, s.pool, rc, "agents.write", auth.RoleEditor)
	canDecide := decider && (clientCreatedBy != rc.UserID || !s.secondPerson(r, rc))
	gates := make([]map[string]any, 0, len(rows))
	for _, row := range rows {
		var input any
		if decider && len(row.Content) > 0 {
			var content struct {
				Input any `json:"input"`
			}
			_ = json.Unmarshal(row.Content, &content)
			input = content.Input
		}
		gates = append(gates, map[string]any{
			"id": row.ID, "tool": row.Tool, "mcpServer": optionalText(row.McpServer), "agentId": optionalText(row.AgentID),
			"contentCaptured": len(row.Content) > 0, "input": input,
			"createdAt": row.CreatedAt.UTC().Format(time.RFC3339Nano),
			"expiresAt": row.ExpiresAt.UTC().Format(time.RFC3339Nano), "needsYou": canDecide,
		})
	}
	return gates, nil
}
