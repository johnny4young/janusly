package agentsession

import (
	"testing"
	"time"
)

func TestEscalationLeavesTheSecondPersonHalfOfTheBridgesWait(t *testing.T) {
	const configured = 270 * time.Second
	cases := []struct {
		name        string
		after       time.Duration
		waitSeconds int
		want        time.Duration
	}{
		{"10 s wait", configured, 25, 5 * time.Second},
		{"30 s wait", configured, 45, 15 * time.Second},
		{"120 s wait", configured, 135, time.Minute},
		{"540 s wait", configured, 555, configured},
		{"configured sooner than half", 20 * time.Second, 135, 20 * time.Second},
		{"no wait sent", configured, 0, time.Minute},
		{"only the slack", configured, 15, time.Second},
		{"less than the slack", configured, 1, time.Second},
		{"one second past the slack", configured, 16, time.Second},
		{"longest accepted wait", configured, 3600, configured},
	}
	for _, tc := range cases {
		if got := escalationDelay(tc.after, tc.waitSeconds); got != tc.want {
			t.Errorf("%s: escalates after %s, want %s", tc.name, got, tc.want)
		}
	}
}
