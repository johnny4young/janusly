package actornames

import (
	"reflect"
	"testing"
)

func TestActorNamesNeedTheirGrants(t *testing.T) {
	known := Names{members: map[string]string{"u1": "ana@example.com"}, agents: map[string]string{"c1": "triage-agent"}}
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
		if got := known.Actor(tc.id); !reflect.DeepEqual(got, tc.want) {
			t.Errorf("Actor(%q) = %v, want %v", tc.id, got, tc.want)
		}
	}
}
