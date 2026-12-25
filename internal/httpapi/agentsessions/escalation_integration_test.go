//go:build integration

package agentsessions

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/agentsession"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/store"
)

type testClock struct{ skew atomic.Int64 }

func (c *testClock) now() time.Time          { return time.Now().Add(time.Duration(c.skew.Load())) }
func (c *testClock) advance(d time.Duration) { c.skew.Add(int64(d)) }

type lockedLog struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (l *lockedLog) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.buf.Write(p)
}

func (l *lockedLog) count(text string) int {
	l.mu.Lock()
	defer l.mu.Unlock()
	return strings.Count(l.buf.String(), text)
}

// escalation is one held call assigned to "first" that moves to "second".
type escalation struct {
	h             ingestHarness
	tn            tenant
	hub           *GateHub
	clock         *testClock
	alerts        *alertLog
	logs          *lockedLog
	token         string
	session       string
	gateID        string
	poll          string
	first, second string
	blockAlerts   func(func(context.Context))
}

func newEscalation(t *testing.T) *escalation {
	t.Helper()
	e := &escalation{hub: NewGateHub(), clock: &testClock{}, alerts: &alertLog{}, logs: &lockedLog{}}
	e.h = newIngestHarness(t, false, e.alerts.install, func(deps *IngestDeps) {
		record := deps.DispatchAlert
		var block atomic.Pointer[func(context.Context)]
		e.blockAlerts = func(wait func(context.Context)) { block.Store(&wait) }
		deps.DispatchAlert = func(ctx context.Context, orgID, trigger string, payload map[string]any) {
			record(ctx, orgID, trigger, payload)
			if wait := block.Load(); wait != nil {
				(*wait)(ctx)
			}
		}
		deps.Audit, deps.Now = audit.NewWriter(grammar.Persister{}), e.clock.now
		deps.Logger, deps.GateHub = slog.New(slog.NewTextHandler(e.logs, nil)), e.hub
	})
	e.tn = seedTenant(t, e.h.pool, "esc")
	e.first, e.second = "first-"+e.tn.org, "second-"+e.tn.org
	for _, user := range []string{e.first, e.second} {
		e.exec(t, `INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, 'editor')`, uuid.NewString(), e.tn.org, user)
	}
	e.exec(t, `INSERT INTO slack_interaction_connections (id, org_id, name, team_id, signing_credential_name, user_mappings, created_by)
		VALUES ($1, $2, 'ops', 'T1', 'sig', jsonb_build_array(jsonb_build_object('slackUserId', 'UFIRST', 'userId', $3::text), jsonb_build_object('slackUserId', 'USECOND', 'userId', $4::text)), 'x')`,
		uuid.NewString(), e.tn.org, e.first, e.second)
	q := store.New(e.h.pool)
	held, _ := agentclient.CreatorPermissions(t.Context(), q, e.tn.org, e.tn.creator)
	issued, err := agentclient.Issue(t.Context(), q, uuid.NewString(), time.Now(), agentclient.IssueInput{
		OrgID: e.tn.org, CreatedBy: e.tn.creator, Name: "assigned", Capabilities: []string{"report"}, GateTools: []string{"Bash"},
		GateAssignee: e.first, GateEscalateTo: e.second, EscalateAfterSeconds: 30,
	}, held)
	if err != nil {
		t.Fatal(err)
	}
	e.token, e.session = issued.Token, "gate-"+uuid.NewString()
	e.h.requested(t, e.token, e.session, "t1", "Bash")
	opened := e.h.gateCall(t, e.token, "POST", hookwire.GatesPath, gateBody(e.session, "t1", "Bash", nil))
	e.gateID, _ = opened.body["gateId"].(string)
	if e.gateID == "" {
		t.Fatalf("open: %s", opened.raw)
	}
	e.poll = hookwire.GatesPath + "/" + e.gateID + "/decision"
	return e
}

func (e *escalation) exec(t *testing.T, sql string, args ...any) {
	t.Helper()
	if _, err := e.h.pool.Exec(t.Context(), sql, args...); err != nil {
		t.Fatal(err)
	}
}

func (e *escalation) stored(t *testing.T) (assignee string, escalated bool, audits int) {
	t.Helper()
	if err := e.h.pool.QueryRow(t.Context(), `SELECT assignee, escalated_at IS NOT NULL,
		(SELECT count(*) FROM audit_logs a WHERE a.org_id = g.org_id AND a.target_id = g.id AND a.action = 'agent_gate.escalated')
		FROM agent_session_gates g WHERE id = $1`, e.gateID).Scan(&assignee, &escalated, &audits); err != nil {
		t.Fatal(err)
	}
	return assignee, escalated, audits
}

func TestUnansweredGateMovesToTheSecondPerson(t *testing.T) {
	e := newEscalation(t)
	e.clock.advance(25 * time.Second)
	if res := e.h.gateCall(t, e.token, "GET", e.poll, nil); res.body["decision"] != "pending" {
		t.Fatalf("poll: %s", res.raw)
	}
	if assignee, escalated, audits := e.stored(t); assignee != e.first || escalated || audits != 0 {
		t.Fatalf("escalated early: %s %v %d", assignee, escalated, audits)
	}
	e.clock.advance(6 * time.Second)
	for range 2 {
		if res := e.h.gateCall(t, e.token, "GET", e.poll, nil); res.status != http.StatusOK || res.body["decision"] != "pending" || res.body["gateId"] != e.gateID {
			t.Fatalf("poll: %d %s", res.status, res.raw)
		}
	}
	if assignee, escalated, audits := e.stored(t); assignee != e.second || !escalated || audits != 1 {
		t.Fatalf("stored escalation: %s %v %d", assignee, escalated, audits)
	}
	var metadata string
	if err := e.h.pool.QueryRow(t.Context(), `SELECT metadata::text FROM audit_logs WHERE org_id = $1 AND action = 'agent_gate.escalated'`, e.tn.org).Scan(&metadata); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(metadata, `"from": "`+e.first) || !strings.Contains(metadata, `"to": "`+e.second) || !strings.Contains(metadata, `"actor": "system"`) {
		t.Fatalf("audit metadata: %s", metadata)
	}

	sent := e.alerts.settled(e.h)
	if len(sent) != 2 {
		t.Fatalf("alerts: %+v", sent)
	}
	opened, escalated := sent[0].payload, sent[1].payload
	if opened["assigneeUserId"] != e.first || opened["escalated"] != false || escalated["assigneeUserId"] != e.second || escalated["escalated"] != true {
		t.Fatalf("assignees: %v then %v", opened, escalated)
	}
	if opened["sessionId"] != e.session || escalated["sessionId"] != e.session || opened["dedupeKey"] == escalated["dedupeKey"] || opened["expiresAt"] != escalated["expiresAt"] {
		t.Fatalf("the two notices name different calls: %v then %v", opened, escalated)
	}
	for i := range sent {
		if raw, _ := json.Marshal(sent[i].payload); strings.Contains(string(raw), "UFIRST") || strings.Contains(string(raw), "USECOND") {
			t.Fatalf("the shared payload carries a Slack id: %s", raw)
		}
		card := fmt.Sprint(engine.BuildSlackAlertPayload(sent[i].trigger, "Ops", sent[i].payload))
		if strings.Contains(card, "escalated.") != (i == 1) || !strings.Contains(card, engine.SlackActionAgentGateApprove) {
			t.Fatalf("card %d: %s", i, card)
		}
	}
}

func TestConcurrentPollsEscalateOnce(t *testing.T) {
	for _, wait := range []string{"", "?wait=1"} {
		t.Run("wait"+wait, func(t *testing.T) {
			e := newEscalation(t)
			e.clock.advance(31 * time.Second)
			var polls sync.WaitGroup
			for range 6 {
				polls.Go(func() {
					if res := e.h.gateCall(t, e.token, "GET", e.poll+wait, nil); res.body["decision"] != "pending" {
						t.Errorf("poll: %s", res.raw)
					}
				})
			}
			polls.Wait()
			if assignee, _, audits := e.stored(t); assignee != e.second || audits != 1 {
				t.Fatalf("stored %s with %d audit rows", assignee, audits)
			}
			if sent := e.alerts.settled(e.h); len(sent) != 2 {
				t.Fatalf("%d alerts, want the opening and one escalation", len(sent))
			}
		})
	}
}

// The escalating poll gives its slot back before a slow delivery, and once.
func TestEscalatingPollReleasesItsSlotOnce(t *testing.T) {
	e := newEscalation(t)
	delivered := make(chan struct{})
	e.blockAlerts(func(ctx context.Context) {
		select {
		case <-delivered:
		case <-ctx.Done():
		}
	})
	e.clock.advance(31 * time.Second)
	e.h.gateCall(t, e.token, "GET", e.poll+"?wait=1", nil)

	held := func() bool {
		started := time.Now()
		e.h.gateCall(t, e.token, "GET", e.poll+"?wait=3", nil)
		return time.Since(started) > 2*time.Second
	}
	var answeredEarly atomic.Int32
	var polls sync.WaitGroup
	for range agentsession.MaxOpenGatesPerClient {
		polls.Go(func() {
			if !held() {
				answeredEarly.Add(1)
			}
		})
	}
	time.Sleep(700 * time.Millisecond)
	close(delivered)
	time.Sleep(300 * time.Millisecond)
	if held() {
		t.Error("the finished delivery freed a second slot")
	}
	polls.Wait()
	if got := answeredEarly.Load(); got != 0 {
		t.Fatalf("%d polls found no slot during the delivery", got)
	}
}

// A poll already waiting escalates when the time comes, not at its next read.
func TestWaitingPollEscalatesOnTime(t *testing.T) {
	e := newEscalation(t)
	e.hub.listening.Store(true)
	e.clock.advance(29 * time.Second)
	started := time.Now()
	e.h.gateCall(t, e.token, "GET", e.poll+"?wait=5", nil)
	if took := time.Since(started); took > 3*time.Second {
		t.Fatalf("answered after %s", took)
	}
	if assignee, _, _ := e.stored(t); assignee != e.second {
		t.Fatalf("still assigned to %s", assignee)
	}
}

func TestGateIsNotEscalatedOnceSettledOrByAnotherClient(t *testing.T) {
	for name, settle := range map[string]string{
		"decided": `UPDATE agent_session_gates SET status = 'denied', decided_by = 'someone', decided_at = now() WHERE id = $1`,
		"expired": `UPDATE agent_session_gates SET expires_at = now() - interval '1 second' WHERE id = $1`,
	} {
		t.Run(name, func(t *testing.T) {
			e := newEscalation(t)
			e.exec(t, settle, e.gateID)
			e.clock.advance(31 * time.Second)
			if res := e.h.gateCall(t, e.token, "GET", e.poll, nil); res.body["decision"] == "pending" {
				t.Fatalf("settled gate still pending: %s", res.raw)
			}
			// The write refuses a settled gate too, for a decision that lands after the read.
			principal, err := agentclient.Resolver{Pool: e.h.pool}.Resolve(t.Context(), e.token)
			if err != nil {
				t.Fatal(err)
			}
			_, won, err := escalateGate(t.Context(), IngestDeps{Pool: e.h.pool}, principal,
				agentsession.Gate{Reply: hookwire.GateReply{GateID: e.gateID}, EscalateTo: e.second}, e.clock.now())
			if won || err != nil {
				t.Fatalf("a settled gate escalated: %v %v", won, err)
			}
			if assignee, escalated, audits := e.stored(t); assignee != e.first || escalated || audits != 0 {
				t.Fatalf("stored: %s %v %d", assignee, escalated, audits)
			}
			if sent := e.alerts.settled(e.h); len(sent) != 1 {
				t.Fatalf("alerts: %+v", sent)
			}
		})
	}
	t.Run("another client", func(t *testing.T) {
		e := newEscalation(t)
		e.clock.advance(31 * time.Second)
		peer := issueGated(t, e.h, e.tn, false, "Bash")
		foreign := issueGated(t, e.h, seedTenant(t, e.h.pool, "other"), false, "Bash")
		for _, token := range []string{peer.Token, foreign.Token} {
			if res := e.h.gateCall(t, token, "GET", e.poll, nil); res.status != http.StatusNotFound {
				t.Fatalf("another client polled the gate: %d", res.status)
			}
		}
		if _, escalated, audits := e.stored(t); escalated || audits != 0 {
			t.Fatal("another client's poll escalated the gate")
		}
	})
}

func TestFailedEscalationRollsBackAndStillAnswers(t *testing.T) {
	e := newEscalation(t)
	name := "refuse_escalation_" + strings.ReplaceAll(uuid.NewString()[:8], "-", "")
	e.exec(t, `CREATE FUNCTION `+name+`() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'audit unavailable'; END $$`)
	t.Cleanup(func() { _, _ = e.h.pool.Exec(context.Background(), `DROP FUNCTION `+name+`() CASCADE`) })
	e.exec(t, `CREATE TRIGGER `+name+` BEFORE INSERT ON audit_logs FOR EACH ROW
		WHEN (NEW.org_id = '`+e.tn.org+`' AND NEW.action = 'agent_gate.escalated') EXECUTE FUNCTION `+name+`()`)
	e.clock.advance(31 * time.Second)
	if res := e.h.gateCall(t, e.token, "GET", e.poll+"?wait=3", nil); res.status != http.StatusOK || res.body["decision"] != "pending" {
		t.Fatalf("poll: %d %s", res.status, res.raw)
	}
	if attempts := e.logs.count("agent gate escalation failed"); attempts != 1 {
		t.Fatalf("%d attempts in one poll", attempts)
	}
	if assignee, escalated, audits := e.stored(t); assignee != e.first || escalated || audits != 0 {
		t.Fatalf("a failed escalation was kept: %s %v %d", assignee, escalated, audits)
	}
	if sent := e.alerts.settled(e.h); len(sent) != 1 {
		t.Fatalf("a failed escalation alerted: %+v", sent)
	}
}

func TestEscalationSkipsSomeoneWhoCanNoLongerDecide(t *testing.T) {
	for name, change := range map[string]string{
		"demoted": `UPDATE org_members SET role = 'viewer' WHERE org_id = $1 AND user_id = $2`,
		"removed": `DELETE FROM org_members WHERE org_id = $1 AND user_id = $2`,
	} {
		t.Run(name, func(t *testing.T) {
			e := newEscalation(t)
			e.exec(t, change, e.tn.org, e.second)
			e.clock.advance(31 * time.Second)
			if res := e.h.gateCall(t, e.token, "GET", e.poll, nil); res.body["decision"] != "pending" {
				t.Fatalf("poll: %s", res.raw)
			}
			if assignee, escalated, audits := e.stored(t); assignee != e.first || escalated || audits != 0 {
				t.Fatalf("stored: %s %v %d", assignee, escalated, audits)
			}

			// A new gate opens without that person, and without the first one
			// once they cannot decide either.
			open := func(call string) (assignee, escalateTo string) {
				t.Helper()
				e.h.requested(t, e.token, e.session, call, "Bash")
				opened := e.h.gateCall(t, e.token, "POST", hookwire.GatesPath, gateBody(e.session, call, "Bash", nil))
				if err := e.h.pool.QueryRow(t.Context(), `SELECT coalesce(assignee, ''), coalesce(escalate_to, '') FROM agent_session_gates WHERE id = $1`,
					opened.body["gateId"]).Scan(&assignee, &escalateTo); err != nil {
					t.Fatal(err)
				}
				return assignee, escalateTo
			}
			if assignee, escalateTo := open("t2"); assignee != e.first || escalateTo != "" {
				t.Fatalf("opened for %q then %q", assignee, escalateTo)
			}
			e.exec(t, change, e.tn.org, e.first)
			if assignee, escalateTo := open("t3"); assignee != "" || escalateTo != "" {
				t.Fatalf("opened for %q then %q", assignee, escalateTo)
			}
			if sent := e.alerts.settled(e.h); len(sent) != 3 {
				t.Fatalf("%d alerts, want one per open", len(sent))
			}
		})
	}
	t.Run("first person", func(t *testing.T) {
		e := newEscalation(t)
		e.exec(t, `DELETE FROM org_members WHERE org_id = $1 AND user_id = $2`, e.tn.org, e.first)
		e.h.requested(t, e.token, e.session, "t2", "Bash")
		opened := e.h.gateCall(t, e.token, "POST", hookwire.GatesPath, gateBody(e.session, "t2", "Bash", nil))
		var assignee string
		var escalates bool
		if err := e.h.pool.QueryRow(t.Context(), `SELECT assignee, escalate_at IS NOT NULL FROM agent_session_gates WHERE id = $1`,
			opened.body["gateId"]).Scan(&assignee, &escalates); err != nil || assignee != e.second || escalates {
			t.Fatalf("assignee %q, escalates %v, %v", assignee, escalates, err)
		}
	})
}

// The waiting poll ends with the gate: a later decision is refused, so nobody
// is told they approved a call the agent stopped waiting for.
func TestGateClosesForTheAgentAndTheDeciderTogether(t *testing.T) {
	// With notifications on, a poll reads again only every few seconds.
	hub := NewGateHub()
	hub.listening.Store(true)
	h := newIngestHarness(t, false, func(deps *IngestDeps) { deps.GateHub = hub })
	tn := seedTenant(t, h.pool, "close")
	client := issueGated(t, h, tn, false, "Bash")
	session := "gate-" + uuid.NewString()
	h.requested(t, client.Token, session, "t1", "Bash")
	body, _ := json.Marshal(hookwire.GateRequest{SessionID: session, ToolUseID: "t1", Tool: "Bash", WaitSeconds: 20})
	opened := h.gateCall(t, client.Token, "POST", hookwire.GatesPath, body)
	gateID, _ := opened.body["gateId"].(string)
	started := time.Now()
	res := h.gateCall(t, client.Token, "GET", hookwire.GatesPath+"/"+gateID+"/decision?wait=4", nil)
	if took := time.Since(started); res.body["decision"] != "ask" || took > 3*time.Second {
		t.Fatalf("poll answered %s after %s", res.raw, took)
	}
	late := DecideGateByActor(t.Context(), h.pool, audit.NewWriter(grammar.Persister{}), nil, nil, tn.org, "someone", gateID, "approve", "", nil)
	if late.Status != http.StatusConflict {
		t.Fatalf("a late decision answered %d", late.Status)
	}
}

// agentReads are the two ways an agent learns the answer of a gate it opened.
var agentReads = map[string]func(*testing.T, *escalation) reply{
	"poll": func(t *testing.T, e *escalation) reply { return e.h.gateCall(t, e.token, "GET", e.poll, nil) },
	"repeated open": func(t *testing.T, e *escalation) reply {
		return e.h.gateCall(t, e.token, "POST", hookwire.GatesPath, gateBody(e.session, "t1", "Bash", nil))
	},
}

// A decision stamped in time can commit after the expiry: the read that closes
// the gate waits for it instead of answering "ask".
func TestDecisionSavedAcrossTheExpiryReachesTheAgent(t *testing.T) {
	for name, read := range agentReads {
		t.Run(name, func(t *testing.T) {
			e := newEscalation(t)
			inTime := e.clock.now().UTC()
			tx, err := e.h.pool.Begin(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = tx.Rollback(context.Background()) }()
			if _, err := store.New(tx).DecideAgentGate(t.Context(), store.DecideAgentGateParams{
				OrgID: e.tn.org, ID: e.gateID, Status: "approved", DecidedBy: pgtype.Text{String: e.first, Valid: true}, DecidedAt: &inTime,
			}); err != nil {
				t.Fatal(err)
			}
			// Past the default wait, inside the window in which an approval counts.
			e.clock.advance(119 * time.Second)
			answered := make(chan reply, 1)
			go func() { answered <- read(t, e) }()
			for blocked := false; !blocked; {
				select {
				case res := <-answered:
					t.Fatalf("answered %s while the decision was being saved", res.raw)
				case <-time.After(10 * time.Millisecond):
				}
				if err := e.h.pool.QueryRow(t.Context(), `SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1::int = ANY (pg_blocking_pids(pid)))`,
					int32(tx.Conn().PgConn().PID())).Scan(&blocked); err != nil {
					t.Fatal(err)
				}
			}
			if err := tx.Commit(t.Context()); err != nil {
				t.Fatal(err)
			}
			if res := <-answered; res.body["decision"] != "allow" {
				t.Fatalf("the accepted approval reached the agent as %s", res.raw)
			}
		})
	}
}

// Once the agent has "ask", not even a decider whose clock runs late is told
// that the decision was accepted.
func TestNoDecisionIsAcceptedAfterTheAgentHasAsk(t *testing.T) {
	for name, read := range agentReads {
		t.Run(name, func(t *testing.T) {
			e := newEscalation(t)
			late := e.clock.now()
			e.clock.advance(119 * time.Second)
			if res := read(t, e); res.body["decision"] != "ask" {
				t.Fatalf("read: %s", res.raw)
			}
			decided := DecideGateByActor(t.Context(), e.h.pool, audit.NewWriter(grammar.Persister{}), func() time.Time { return late }, nil, e.tn.org, e.first, e.gateID, "approve", "", nil)
			if decided.Status != http.StatusConflict {
				t.Fatalf("decision answered %d", decided.Status)
			}
		})
	}
}
