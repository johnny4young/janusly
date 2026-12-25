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
	for i, want := range []string{"<@UFIRST>", "<@USECOND>"} {
		card := fmt.Sprint(engine.BuildSlackAlertPayload(sent[i].trigger, "Ops", sent[i].payload))
		if !strings.Contains(card, "*Assigned to:* "+want) || strings.Contains(card, "escalated.") != (i == 1) ||
			!strings.Contains(card, engine.SlackActionAgentGateApprove) {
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
				agentsession.Gate{Reply: hookwire.GateReply{GateID: e.gateID}}, e.clock.now())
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

func TestOnlyOneCurrentSlackIdentityIsMentioned(t *testing.T) {
	h := newIngestHarness(t, false)
	type connection struct {
		org      string
		mappings string
		disabled bool
	}
	cases := []struct {
		name        string
		connections []connection
		removed     bool
		want        string
	}{
		{name: "one mapping", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"},{"slackUserId":"U9","userId":"ben"}]`}}, want: "<@U1>"},
		{name: "same id in two workspaces", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"}]`}, {mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}, want: "<@U1>"},
		{name: "a connection without mappings", connections: []connection{{mappings: `null`}, {mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}, want: "<@U1>"},
		{name: "two ids", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"},{"slackUserId":"U2","userId":"ana"}]`}}},
		{name: "disabled", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"}]`, disabled: true}}},
		{name: "another organization", connections: []connection{{org: "elsewhere", mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}},
		{name: "former member", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}, removed: true},
		{name: "malformed id", connections: []connection{{mappings: `[{"slackUserId":"U1> <!channel","userId":"ana"}]`}}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			tn := seedTenant(t, h.pool, "mention")
			if !tc.removed {
				if _, err := h.pool.Exec(t.Context(), `INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, 'ana', 'editor')`, uuid.NewString(), tn.org); err != nil {
					t.Fatal(err)
				}
			}
			for i, c := range tc.connections {
				if _, err := h.pool.Exec(t.Context(), `INSERT INTO slack_interaction_connections (id, org_id, name, team_id, signing_credential_name, user_mappings, enabled, created_by)
					VALUES ($1, $2, $3, $3, 'sig', $4::jsonb, $5, 'x')`, uuid.NewString(), tn.org+c.org, fmt.Sprint("T", i), c.mappings, !c.disabled); err != nil {
					t.Fatal(err)
				}
			}
			logs, alerts := &lockedLog{}, &alertLog{}
			deps := IngestDeps{Pool: h.pool, Logger: slog.New(slog.NewTextHandler(logs, nil))}
			alerts.install(&deps)
			notifyGate(t.Context(), deps, &agentclient.Principal{OrgID: tn.org}, agentsession.Gate{Assignee: "ana"}, false)
			raw, _ := json.Marshal(alerts.sent[0].payload)
			card := fmt.Sprint(engine.BuildSlackAlertPayload(alerts.sent[0].trigger, "Ops", alerts.sent[0].payload))
			if strings.Contains(card, "*Assigned to:* "+tc.want) != (tc.want != "") || strings.Contains(card, "<!") || logs.count("failed") != 0 {
				t.Fatalf("payload %s\ncard %s", raw, card)
			}
			if tc.want == "" && strings.Contains(card, "Assigned to") {
				t.Fatalf("mentioned nobody in particular: %s", card)
			}
		})
	}
}
