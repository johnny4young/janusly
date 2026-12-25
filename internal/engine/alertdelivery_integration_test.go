//go:build integration

package engine

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"

	"github.com/johnny4young/janusly/internal/store"
)

// Channels that never answer take neither another channel's time, nor another
// policy's, nor the record of what was delivered.
func TestSlowAlertChannelsDelayNoOther(t *testing.T) {
	ctx, pool, eng, org := newHarness(t)
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	fast := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write([]byte(`{}`)) }))
	defer fast.Close()
	released := make(chan struct{})
	slow := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { <-released }))
	defer slow.Close()
	defer close(released)

	for name, urls := range map[string][]string{"a": {slow.URL, slow.URL, fast.URL}, "b": {fast.URL}} {
		channels := make([]map[string]any, 0, len(urls))
		for _, url := range urls {
			channels = append(channels, map[string]any{"type": "webhook", "params": map[string]any{"url": url}})
		}
		raw, _ := json.Marshal(channels)
		if _, err := pool.Exec(ctx, `INSERT INTO alert_policies (id, org_id, name, trigger, parameters, channels, cooldown_seconds, enabled)
			VALUES ($1, $2, $3, 'agent_gate.opened', '{}', $4, 60, true)`, uuid.NewString(), org, name, raw); err != nil {
			t.Fatal(err)
		}
	}
	bounded, cancel := context.WithTimeout(ctx, time.Second)
	defer cancel()
	started := time.Now()
	eng.DispatchAlert(bounded, org, "agent_gate.opened", map[string]any{"dedupeKey": "g1"})
	if took := time.Since(started); took > time.Second+AlertSettleTimeout {
		t.Fatalf("dispatch took %s", took)
	}
	for name, want := range map[string]string{"a": "failed failed delivered", "b": "delivered"} {
		var outcome, statuses string
		if err := pool.QueryRow(ctx, `SELECT d.outcome, (SELECT string_agg(r->>'status', ' ' ORDER BY n) FROM jsonb_array_elements(d.channel_results) WITH ORDINALITY AS c(r, n))
			FROM alert_dispatches d JOIN alert_policies p ON p.id = d.policy_id WHERE d.org_id = $1 AND p.name = $2`, org, name).Scan(&outcome, &statuses); err != nil {
			t.Fatalf("policy %s: %v", name, err)
		}
		if outcome != "delivered" || statuses != want {
			t.Errorf("policy %s settled as %s with %s, want %s", name, outcome, statuses, want)
		}
	}
}

func TestSlackCardMentionsOnlyOneCurrentIdentity(t *testing.T) {
	ctx, pool, _, base := newHarness(t)
	type connection struct {
		elsewhere, disabled bool
		mappings            string
	}
	const neutral = "a member; see who in Janusly"
	cases := []struct {
		name        string
		connections []connection
		removed     bool
		want        string
	}{
		{name: "one mapping", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"},{"slackUserId":"U9","userId":"ben"}]`}}, want: "<@U1>"},
		{name: "same id in two workspaces", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"}]`}, {mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}, want: "<@U1>"},
		{name: "a connection without mappings", connections: []connection{{mappings: `null`}, {mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}, want: "<@U1>"},
		{name: "two ids", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"},{"slackUserId":"U2","userId":"ana"}]`}}, want: neutral},
		{name: "disabled", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"}]`, disabled: true}}, want: neutral},
		{name: "another organization", connections: []connection{{elsewhere: true, mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}, want: neutral},
		{name: "unmapped", want: neutral},
		{name: "malformed id", connections: []connection{{mappings: `[{"slackUserId":"U1> <!channel","userId":"ana"}]`}}, want: neutral},
		{name: "former member", connections: []connection{{mappings: `[{"slackUserId":"U1","userId":"ana"}]`}}, removed: true, want: neutral},
	}
	for i, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			org := fmt.Sprintf("%s-mention-%d", base, i)
			if !tc.removed {
				if _, err := pool.Exec(ctx, `INSERT INTO org_members (id, org_id, user_id, email, role) VALUES ($1, $2, 'ana', 'ana@example.test', 'editor')`,
					uuid.NewString(), org); err != nil {
					t.Fatal(err)
				}
			}
			for n, c := range tc.connections {
				owner := org
				if c.elsewhere {
					owner += "-elsewhere"
				}
				if _, err := pool.Exec(ctx, `INSERT INTO slack_interaction_connections (id, org_id, name, team_id, signing_credential_name, user_mappings, enabled, created_by)
					VALUES ($1, $2, $3, $3, 'sig', $4::jsonb, $5, 'x')`, uuid.NewString(), owner, fmt.Sprint("T", n), c.mappings, !c.disabled); err != nil {
					t.Fatal(err)
				}
			}
			payload := map[string]any{"gateId": "g1", "assigneeUserId": "ana"}
			card := fmt.Sprint(BuildSlackAlertPayload("agent_gate.opened", "Ops", withSlackAssignee(ctx, store.New(pool), org, payload)))
			if !strings.Contains(card, "*Assigned to:* "+tc.want) || strings.Contains(card, "<!") {
				t.Fatalf("want %q in %s", tc.want, card)
			}
			// A channel can hold people who may not read the member list.
			if strings.Contains(card, "example.test") || strings.Contains(card, "ana") {
				t.Fatalf("the card identifies the member: %s", card)
			}
			if len(payload) != 2 {
				t.Fatalf("the shared payload changed: %v", payload)
			}
		})
	}
}
