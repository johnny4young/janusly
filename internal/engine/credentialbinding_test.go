package engine

import (
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/tools"
)

func TestCredentialBindingProblem(t *testing.T) {
	now := time.Date(2026, 12, 2, 12, 0, 0, 0, time.UTC)
	updated := now.Add(-time.Hour)
	past, future := now.Add(-time.Minute), now.Add(time.Minute)
	pinned := map[string]tools.CredentialRevision{"api": {ID: "c1", UpdatedAt: updated}}
	cases := []struct {
		name      string
		id        string
		updatedAt time.Time
		expiresAt *time.Time
		pinned    map[string]tools.CredentialRevision
		want      string
	}{
		{"unpinned live", "c1", updated, &future, nil, ""},
		{"pinned match", "c1", updated, nil, pinned, ""},
		{"rotated after approval", "c1", updated.Add(time.Second), nil, pinned, "credential changed after approval: api"},
		{"recreated after approval", "c2", updated, nil, pinned, "credential changed after approval: api"},
		{"not named by approval", "c1", updated, nil, map[string]tools.CredentialRevision{}, "credential changed after approval: api"},
		{"expired", "c1", updated, &past, nil, "credential expired: api"},
		{"expires now", "c1", updated, &now, nil, "credential expired: api"},
	}
	for _, tc := range cases {
		if got := credentialBindingProblem("api", tc.id, tc.updatedAt, tc.expiresAt, tc.pinned, now); got != tc.want {
			t.Errorf("%s: got %q, want %q", tc.name, got, tc.want)
		}
	}
}
