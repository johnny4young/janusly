package httpapi

import (
	"encoding/json"
	"maps"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/store"
)

// The form must offer exactly what the API accepts.
func TestWebAlertCatalogMatchesTheAPI(t *testing.T) {
	source, err := os.ReadFile(filepath.Join(webSrcDir, "lib/alert-policy-values.ts"))
	if err != nil {
		t.Fatal(err)
	}
	for name, accepted := range map[string]map[string]bool{
		"ALERT_TRIGGERS": engine.AlertTriggers, "ALERT_DESTINATIONS": alertDestinations,
	} {
		list := regexp.MustCompile(`(?s)export const ` + name + ` = \[(.*?)\] as const`).FindSubmatch(source)
		if list == nil {
			t.Fatalf("%s not found in alert-policy-values.ts", name)
		}
		var offered []string
		for _, entry := range regexp.MustCompile(`'([^']+)'`).FindAllSubmatch(list[1], -1) {
			offered = append(offered, string(entry[1]))
		}
		slices.Sort(offered)
		if want := slices.Sorted(maps.Keys(accepted)); !slices.Equal(offered, want) {
			t.Errorf("%s offers %v, the API accepts %v", name, offered, want)
		}
	}
}

func TestAlertPolicySupported(t *testing.T) {
	const (
		slack   = `{"type":"slack","params":{"credential":"ops"}}`
		webhook = `{"type":"webhook","params":{"url":"https://hooks.example.com/a"}}`
		email   = `{"type":"email","params":{"to":"ops@example.com"}}`
	)
	for _, tc := range []struct {
		name, trigger, channels string
		want                    bool
	}{
		{"slack", "dlq.entry_created", "[" + slack + "]", true},
		{"webhook", "dlq.entry_created", "[" + webhook + "]", true},
		{"one channel of two delivers", "dlq.entry_created", "[" + email + "," + slack + "]", true},
		{"dead trigger", "credential.expiring", "[" + slack + "]", false},
		{"email only", "dlq.entry_created", "[" + email + "]", false},
		{"slack without a credential", "dlq.entry_created", `[{"type":"slack","params":{"channel":"#ops"}}]`, false},
		{"no channels", "dlq.entry_created", `[]`, false},
		{"unexpected shape", "dlq.entry_created", `{"type":"slack"}`, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := alertPolicySupported(tc.trigger, []byte(tc.channels)); got != tc.want {
				t.Fatalf("supported = %v, want %v", got, tc.want)
			}
		})
	}
}

// alertWebhookURLs says which URLs can be saved; the integration test sends to
// each one and expects the delivery to agree. The host never resolves.
var alertWebhookURLs = map[string]bool{
	"https://hooks.invalid/a?b=c":                      true,
	"http://hooks.invalid":                             true,
	"HTTPS://hooks.invalid/a":                          true,
	"https://hooks.invalid:/a":                         true,
	"https://hooks.invalid:65535/a":                    true,
	"https://hooks.invalid/{{secrets.hook}}":           true,
	"https://hooks.invalid/a?token={{secrets.hook}}":   true,
	"https://{{secrets.host}}/a":                       false,
	"https://hooks.invalid:{{secrets.port}}/a":         false,
	"{{secrets.hook}}":                                 false,
	"https://user:hunter2@hooks.invalid/a":             false,
	"https://user:hunter2@hooks.invalid/{{secrets.a}}": false,
	"https://hooks.invalid/hunter2#x":                  false,
	"https://hooks.invalid/{{secrets.a}}#hunter2":      false,
	"http://[::1/{{secrets.a}}":                        false,
	"https://hooks.invalid/hunter2 ":                   false,
	"https://hooks.invalid:0/a":                        false,
	"https://hooks.invalid:65536/a":                    false,
	"https://hooks.invalid:99999999999999999999/a":     false,
	"https://:443/a":                                   false,
	"https://./a":                                      false,
	"https://[]/a":                                     false,
	"https:///a":                                       false,
	"https://":                                         false,
	"ftp://hooks.invalid/a":                            false,
	"/a":                                               false,
	"":                                                 false,
}

func TestAlertWebhookURLs(t *testing.T) {
	for url, want := range alertWebhookURLs {
		channel := map[string]any{"type": "webhook", "params": map[string]any{"url": url}}
		problem := alertChannelProblem(channel)
		if (problem == "") != want || strings.Contains(problem, "hunter2") {
			t.Errorf("%q accepted = %v, want %v (%s)", url, problem == "", want, problem)
		}
		saved, _ := json.Marshal([]any{channel})
		if got := alertPolicySupported("dlq.entry_created", saved); got != want {
			t.Errorf("%q supported = %v, want %v", url, got, want)
		}
	}
}

// The web tests render alerts-wire.json, so it must be what the API sends.
func TestAlertViewsMatchTheWebFixture(t *testing.T) {
	at := func(hour int) time.Time { return time.Date(2026, 7, 1, hour, 0, 0, 0, time.UTC) }
	slack := json.RawMessage(`[{"type":"slack","params":{"credential":"ops-slack-hook"}}]`)
	policies := []map[string]any{
		alertPolicyView(store.AlertPolicy{
			ID: "policy-live", Name: "Payment failures", Trigger: "dlq.entry_created",
			Parameters: json.RawMessage(`{"errorSignaturePattern":"Missing secret: *"}`), Channels: slack,
			CooldownSeconds: 900, Enabled: true, CreatedBy: pgtype.Text{String: "admin-1", Valid: true},
			CreatedAt: at(8), UpdatedAt: at(8),
		}),
		alertPolicyView(store.AlertPolicy{
			ID: "policy-dead", Name: "Expiring credentials", Trigger: "credential.expiring",
			Parameters: json.RawMessage(`{"warnDays":14}`), Channels: slack,
			CooldownSeconds: 900, Enabled: true, CreatedAt: at(8), UpdatedAt: at(8),
		}),
	}
	dispatch := func(id, policyID, dedupeKey, outcome, results string, hour int) store.ListRecentAlertDispatchesRow {
		row := store.ListRecentAlertDispatchesRow{
			ID: id, PolicyID: policyID, DedupeKey: dedupeKey, Outcome: outcome, DispatchedAt: at(hour),
			ChannelResults: json.RawMessage(results), TriggerPayload: json.RawMessage(`{"workflowId":"wf-1"}`),
		}
		if policyID == "policy-live" {
			row.PolicyName = pgtype.Text{String: "Payment failures", Valid: true}
			row.Trigger = pgtype.Text{String: "dlq.entry_created", Valid: true}
		}
		return row
	}
	dispatches := []map[string]any{
		alertDispatchView(dispatch("dispatch-delivered", "policy-live", "dlq:wf-1:charge", "delivered",
			`[{"type":"slack","status":"delivered"}]`, 10)),
		alertDispatchView(dispatch("dispatch-failed", "policy-live", "dlq:wf-1:charge", "failed",
			`[{"type":"slack","status":"failed","error":"credential_not_found"}]`, 9)),
		alertDispatchView(dispatch("dispatch-orphan", "policy-gone", "breaker:wf-1", "failed", `[]`, 8)),
		alertDispatchView(dispatch("dispatch-raw-error", "policy-live", "dlq:wf-1:refund", "failed",
			`[{"type":"webhook","status":"failed","error":"Post \"https://hooks.example.com/token\": EOF"}]`, 7)),
	}

	sent, err := json.Marshal(map[string]any{"policies": policies, "dispatches": dispatches})
	if err != nil {
		t.Fatal(err)
	}
	fixture, err := os.ReadFile(filepath.Join(webSrcDir, "test/alerts-wire.json"))
	if err != nil {
		t.Fatal(err)
	}
	var got, want any
	if err := json.Unmarshal(sent, &got); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(fixture, &want); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("alerts-wire.json is not what the API sends:\n%s", sent)
	}
}

func TestAlertDispatchViewReadsUnexpectedResultsAsEmpty(t *testing.T) {
	view := alertDispatchView(store.ListRecentAlertDispatchesRow{ChannelResults: json.RawMessage(`{"error":"https://x"}`)})
	raw, err := json.Marshal(view["channelResults"])
	if err != nil || strings.TrimSpace(string(raw)) != "[]" {
		t.Fatalf("channelResults = %s, %v", raw, err)
	}
}
