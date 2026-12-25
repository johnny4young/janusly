//go:build integration

package agentclient

import (
	"context"
	"errors"
	"os"
	"slices"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/store"
)

func TestGateAssignmentTakesOnlyPeopleWhoCanDecide(t *testing.T) {
	if os.Getenv("JANUSLY_DATABASE_URL") == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	pool, err := pgxpool.New(context.Background(), os.Getenv("JANUSLY_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	exec := func(sql string, args ...any) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), sql, args...); err != nil {
			t.Fatal(err)
		}
	}
	suffix := uuid.NewString()[:8]
	org, strict, other := "assign-"+suffix, "assign-strict-"+suffix, "assign-other-"+suffix
	member := func(org, user, role string) {
		exec(`INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, $4)`, uuid.NewString(), org, user, role)
	}
	exec(`INSERT INTO org_roles (id, org_id, name, inherits_from, granted_permissions) VALUES
		($1, $3, 'no-agents', 'editor', '["runs.read"]'::jsonb), ($2, $3, 'below-editor', 'viewer', '["agents.write"]'::jsonb)`,
		uuid.NewString(), uuid.NewString(), org)
	exec(`INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type)
		VALUES ($1, $2, 'agents.publishRequiresSecondPerson', 'true', 'mcp', 'test', 'boolean')`, uuid.NewString(), strict)
	for _, tenant := range []string{org, strict} {
		member(tenant, "creator", "editor")
		member(tenant, "ana", "editor")
		member(tenant, "ben", "admin")
	}
	member(org, "viewer", "viewer")
	member(org, "custom", "no-agents")
	member(org, "low", "below-editor")
	member(org, "scim@example.test", "editor")
	member(other, "outsider", "admin")

	q := store.New(pool)
	cases := []struct {
		name string
		org  string
		in   IssueInput
		code string
		// field is the input a person must change.
		field string
	}{
		{name: "assignee only", in: IssueInput{GateAssignee: "ana"}},
		{name: "default delay", in: IssueInput{GateAssignee: "ana", GateEscalateTo: "ben"}},
		{name: "creator by default", in: IssueInput{GateAssignee: "creator", GateEscalateTo: "ben", EscalateAfterSeconds: 270}},
		{name: "unknown id", in: IssueInput{GateAssignee: "nobody"}, code: "gate_person_ineligible", field: "gateAssignee"},
		{name: "another organization's member", in: IssueInput{GateAssignee: "outsider"}, code: "gate_person_ineligible", field: "gateAssignee"},
		{name: "viewer", in: IssueInput{GateAssignee: "ana", GateEscalateTo: "viewer"}, code: "gate_person_ineligible", field: "gateEscalateTo"},
		{name: "editor role without agents.write", in: IssueInput{GateAssignee: "custom"}, code: "gate_person_ineligible", field: "gateAssignee"},
		{name: "agents.write below editor rank", in: IssueInput{GateAssignee: "low"}, code: "gate_person_ineligible", field: "gateAssignee"},
		{name: "creator under the second-person rule", org: strict, in: IssueInput{GateAssignee: "ana", GateEscalateTo: "creator"}, code: "gate_creator_excluded", field: "gateEscalateTo"},
		{name: "member who never signed in", in: IssueInput{GateAssignee: "scim@example.test"}, code: "gate_person_ineligible", field: "gateAssignee"},
		{name: "control character", in: IssueInput{GateAssignee: "ana\x00"}, code: "gate_person_ineligible", field: "gateAssignee"},
		{name: "same person twice", in: IssueInput{GateAssignee: "ana", GateEscalateTo: " ana "}, code: "invalid_gate_assignment", field: "gateEscalateTo"},
		{name: "escalation without an assignee", in: IssueInput{GateEscalateTo: "ben"}, code: "invalid_gate_assignment", field: "gateEscalateTo"},
		{name: "delay without an escalation", in: IssueInput{GateAssignee: "ana", EscalateAfterSeconds: 60}, code: "invalid_gate_assignment", field: "escalateAfterSeconds"},
		{name: "no gate tools", in: IssueInput{GateAssignee: "ana", GateTools: []string{}}, code: "invalid_gate_assignment", field: "gateAssignee"},
		{name: "9 seconds", in: IssueInput{GateAssignee: "ana", GateEscalateTo: "ben", EscalateAfterSeconds: 9}, code: "invalid_gate_assignment", field: "escalateAfterSeconds"},
		{name: "271 seconds", in: IssueInput{GateAssignee: "ana", GateEscalateTo: "ben", EscalateAfterSeconds: 271}, code: "invalid_gate_assignment", field: "escalateAfterSeconds"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			in := tc.in
			in.OrgID, in.CreatedBy, in.Name, in.Capabilities = org, "creator", "gated", []string{"report"}
			if tc.org != "" {
				in.OrgID = tc.org
			}
			if in.GateTools == nil {
				in.GateTools = []string{"Bash"}
			}
			held, err := CreatorPermissions(t.Context(), q, in.OrgID, "creator")
			if err != nil {
				t.Fatal(err)
			}
			issued, err := Issue(t.Context(), q, uuid.NewString(), time.Now(), in, held)
			if tc.code != "" {
				if input, ok := errors.AsType[*InputError](err); !ok || input.Code != tc.code || input.Field != tc.field {
					t.Fatalf("err = %#v, want %s on %s", err, tc.code, tc.field)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			wantDelay := int32(in.EscalateAfterSeconds)
			if in.GateEscalateTo != "" && wantDelay == 0 {
				wantDelay = 60
			}
			client := issued.Client
			if client.GateAssignee.String != in.GateAssignee || client.GateEscalateTo.String != in.GateEscalateTo ||
				client.GateEscalateTo.Valid != (in.GateEscalateTo != "") || client.GateEscalateAfterSeconds.Int32 != wantDelay {
				t.Fatalf("stored %+v %+v %+v", client.GateAssignee, client.GateEscalateTo, client.GateEscalateAfterSeconds)
			}
		})
	}

	// The form offers exactly the people the server accepts.
	for tenant, want := range map[string][]string{org: {"ana", "ben", "creator"}, strict: {"ana", "ben"}} {
		members, err := GateDeciders(t.Context(), q, tenant, "creator")
		if err != nil {
			t.Fatal(err)
		}
		got := []string{}
		for _, member := range members {
			got = append(got, member.UserID)
		}
		slices.Sort(got)
		if !slices.Equal(got, want) {
			t.Errorf("%s offers %v, want %v", tenant, got, want)
		}
	}
}
