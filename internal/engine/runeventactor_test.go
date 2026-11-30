package engine

import (
	"testing"

	"github.com/johnny4young/janusly/internal/auth"
)

func TestRunEventActorOf(t *testing.T) {
	for name, tc := range map[string]struct {
		actor *auth.Context
		want  string
	}{
		"stdio operator": {&auth.Context{UserID: "mcp", Mode: auth.ModeServiceToken}, "mcp"},
		"service token":  {&auth.Context{UserID: "claimed", Mode: auth.ModeServiceToken, ServiceTokenSuffix: "ab12"}, "service-token:ab12"},
		"person":         {&auth.Context{UserID: "user-1"}, "user-1"},
		"nobody":         {nil, ""},
	} {
		if got := runEventActorOf(tc.actor); got != tc.want {
			t.Fatalf("%s: %q, want %q", name, got, tc.want)
		}
	}
}
