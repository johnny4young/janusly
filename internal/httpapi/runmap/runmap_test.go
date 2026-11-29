package runmap

import (
	"net/http"
	"net/http/httptest"
	"net/url"
	"reflect"
	"slices"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/store"
)

func TestIsStuck(t *testing.T) {
	cases := []struct {
		name       string
		elapsed    time.Duration
		medianMs   float64
		hasHistory bool
		want       bool
	}{
		{"no history waits ten minutes", 9 * time.Minute, 0, false, false},
		{"no history past ten minutes", 11 * time.Minute, 0, false, true},
		{"instant history uses the floor", 31 * time.Second, 0, true, true},
		{"under the floor", 20 * time.Second, 1000, true, false},
		{"three times the median", 31 * time.Minute, 10 * 60 * 1000, true, true},
		{"under three times the median", 29 * time.Minute, 10 * 60 * 1000, true, false},
	}
	for _, tc := range cases {
		if got := isStuck(tc.elapsed, tc.medianMs, tc.hasHistory); got != tc.want {
			t.Errorf("%s: isStuck = %v, want %v", tc.name, got, tc.want)
		}
	}
}

func TestCanDecide(t *testing.T) {
	starter := map[string]bool{"runs.start": true}
	cases := []struct {
		name        string
		kind        string
		permissions map[string]bool
		requesters  []string
		want        bool
	}{
		{"person step", "approval", starter, nil, true},
		{"form step", "human_form", starter, nil, true},
		{"without runs.start", "approval", map[string]bool{}, nil, false},
		{"tool approval by another person", "tool_approval", starter, []string{"someone"}, true},
		{"tool approval the viewer caused", "tool_approval", starter, []string{"viewer"}, false},
		{"tool approval without a live request", "tool_approval", starter, nil, false},
		{"unknown wait", "timer", starter, nil, false},
	}
	for _, tc := range cases {
		if got := canDecide(tc.kind, tc.permissions, tc.requesters, "viewer"); got != tc.want {
			t.Errorf("%s: canDecide = %v, want %v", tc.name, got, tc.want)
		}
	}
}

func TestFormResumable(t *testing.T) {
	now := time.Date(2026, 1, 1, 12, 0, 0, 0, time.UTC)
	live := map[string]any{"resumeTokenExpiresAt": "2026-01-01T12:05:00Z"}
	expired := map[string]any{"resumeTokenExpiresAt": "2026-01-01T11:55:00Z"}
	if !formResumable("human_form", live, now) || formResumable("human_form", expired, now) || formResumable("human_form", map[string]any{}, now) {
		t.Fatal("a form is resumable only while its resume token is live")
	}
	if !formResumable("approval", expired, now) {
		t.Fatal("an approval step has no resume token")
	}
}

func TestLaneStepKeepsOnlyTypedFields(t *testing.T) {
	got := laneStep(store.ListRunAgentEventsRow{Type: "multi_agent.agent.started",
		Payload: []byte(`{"name":"planner","index":1,"iteration":-1,"tool":7,"agent":"","goal":"secret","status":"ok"}`)})
	want := map[string]any{"type": "multi_agent.agent.started", "at": nil, "name": "planner", "index": int64(1), "status": "ok"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("laneStep = %#v, want %#v", got, want)
	}
	planned := laneStep(store.ListRunAgentEventsRow{Type: "agent.step.planned",
		Payload: []byte(`{"agent":"a","iteration":0,"plan":{"tool":"crm.lookup","input":{"secret":"x"}}}`)})
	if planned["tool"] != "crm.lookup" || planned["plan"] != nil || planned["input"] != nil {
		t.Fatalf("planned step must name only its tool: %#v", planned)
	}
}

func TestNodeViewIgnoresAPreviousAttemptsFinish(t *testing.T) {
	now := time.Date(2026, 11, 11, 12, 0, 0, 0, time.UTC)
	started, finished := now.Add(-40*time.Minute), now.Add(-time.Hour)
	view := (&service{}).nodeView(store.ListRunMapNodesRow{NodeID: "n", Status: "running", StartedAt: &started, FinishedAt: &finished},
		"http", store.ListRunNodeCostsRow{}, nil, nil, nil, "viewer", now)
	if view["finishedAt"] != nil || view["elapsedMs"] != (40*time.Minute).Milliseconds() || view["stuck"] != true {
		t.Fatalf("redriven running step: %v", view)
	}
}

func TestInboxSortsByDeadlineThenOldest(t *testing.T) {
	at := func(minutes int) *time.Time {
		value := time.Date(2026, 11, 29, 10, 0, 0, 0, time.UTC).Add(time.Duration(minutes) * time.Minute)
		return &value
	}
	entries := []inboxEntry{
		{title: "no-deadline-new", since: at(-5)},
		{title: "late", expiresAt: at(26), since: at(-1)},
		{title: "no-start"},
		{title: "soon", expiresAt: at(18), since: at(-2)},
		{title: "no-deadline-old", since: at(-240)},
	}
	slices.SortStableFunc(entries, byDeadline)
	got := []string{}
	for _, entry := range entries {
		got = append(got, entry.title)
	}
	want := []string{"soon", "late", "no-deadline-old", "no-deadline-new", "no-start"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("order = %v, want %v", got, want)
	}
}

func TestStepTimeoutFollowsTheStepPolicy(t *testing.T) {
	cases := map[[2]string]string{
		{"approval", "auto_reject"}: "auto_reject",
		{"approval", "escalate"}:    "escalate",
		{"approval", ""}:            "fail",
		{"approval", "bogus"}:       "fail",
		{"human_form", ""}:          "expire",
	}
	for in, want := range cases {
		if got := stepTimeout(in[0], in[1]); got != want {
			t.Errorf("stepTimeout(%q, %q) = %q, want %q", in[0], in[1], got, want)
		}
	}
}

func TestActorNamesNeedTheirGrants(t *testing.T) {
	known := names{members: map[string]string{"u1": "ana@example.com"}, agents: map[string]string{"c1": "triage-agent"}}
	cases := []struct {
		id   string
		want map[string]any
	}{
		{"u1", map[string]any{"kind": "person", "id": "u1", "name": "ana@example.com"}},
		{"u2", map[string]any{"kind": "person", "id": "u2", "name": nil}},
		{"agent:c1", map[string]any{"kind": "agent", "id": "agent:c1", "name": "triage-agent"}},
		{"agent:c2", map[string]any{"kind": "agent", "id": "agent:c2", "name": nil}},
		{"system:scheduler", map[string]any{"kind": "system", "id": nil, "name": nil}},
		{"service-token:abcd", map[string]any{"kind": "system", "id": nil, "name": nil}},
		{"", map[string]any{"kind": "system", "id": nil, "name": nil}},
	}
	for _, tc := range cases {
		if got := known.actor(tc.id); !reflect.DeepEqual(got, tc.want) {
			t.Errorf("actor(%q) = %v, want %v", tc.id, got, tc.want)
		}
	}
}

func TestDayStartIsBoundedToTwoDays(t *testing.T) {
	now := time.Date(2026, 11, 29, 15, 0, 0, 0, time.UTC)
	s := &service{now: func() time.Time { return now }}
	cases := map[string]struct {
		ok   bool
		want time.Time
	}{
		"":                          {true, time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC)},
		"2026-11-29T00:00:00-05:00": {true, time.Date(2026, 11, 29, 5, 0, 0, 0, time.UTC)},
		"2026-11-27T14:00:00Z":      {false, time.Time{}},
		"2026-11-29T15:02:00Z":      {true, now},
		"2026-11-30T00:00:00Z":      {false, time.Time{}},
		"yesterday":                 {false, time.Time{}},
	}
	for raw, tc := range cases {
		request := httptest.NewRequest(http.MethodGet, "/needs-you?dayStart="+url.QueryEscape(raw), nil)
		got, ok := s.dayStart(request)
		if ok != tc.ok || !got.Equal(tc.want) {
			t.Errorf("dayStart(%q) = %v %v, want %v %v", raw, got, ok, tc.want, tc.ok)
		}
	}
}
