package agentclient

import (
	"context"
	"errors"
	"strings"
	"unicode"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	refusalIneligible = "gate_person_ineligible"
	refusalCreator    = "gate_creator_excluded"
)

// gateDeciders answers who can decide one client's gates right now, with the
// rules of the decision route. Creating a client, opening a gate, escalating
// it and the form's list of people all ask it.
type gateDeciders struct {
	q     *store.Queries
	orgID string
	// excluded is the client's creator when the organization wants someone else.
	excluded string
	roles    map[string]bool
}

func newGateDeciders(ctx context.Context, q *store.Queries, orgID, creator string) gateDeciders {
	d := gateDeciders{q: q, orgID: orgID, roles: map[string]bool{}}
	if orgconfig.AgentCreatorExcluded(ctx, q, orgID) {
		d.excluded = creator
	}
	return d
}

// refusal is why userID cannot decide, or "" when they can.
func (d gateDeciders) refusal(ctx context.Context, userID string) (string, error) {
	// PostgreSQL refuses a NUL, and no user id holds a control character.
	if strings.ContainsFunc(userID, unicode.IsControl) {
		return refusalIneligible, nil
	}
	membership, err := d.q.GetOrgMembership(ctx, store.GetOrgMembershipParams{OrgID: d.orgID, UserID: userID})
	if errors.Is(err, pgx.ErrNoRows) {
		return refusalIneligible, nil
	}
	if err != nil {
		return "", err
	}
	return d.member(ctx, userID, membership.Role)
}

func (d gateDeciders) member(ctx context.Context, userID, role string) (string, error) {
	// A member provisioned before their first sign-in is stored under their
	// email, which that sign-in replaces with the real id.
	if strings.Contains(userID, "@") {
		return refusalIneligible, nil
	}
	able, known := d.roles[role]
	if !known {
		resolved, err := auth.ResolveRoleFromMembership(ctx, d.q, d.orgID, role, auth.ModeSupabase)
		if err != nil {
			return "", err
		}
		if resolved != nil && auth.Rank[resolved.InheritsFrom] >= auth.Rank[auth.RoleEditor] {
			permissions, err := auth.EffectivePermissions(ctx, d.q, d.orgID, resolved)
			if err != nil {
				return "", err
			}
			able = permissions["agents.write"]
		}
		d.roles[role] = able
	}
	switch {
	case !able:
		return refusalIneligible, nil
	case userID == d.excluded:
		return refusalCreator, nil
	}
	return "", nil
}

// GateDeciders lists the members a client created by creator can assign its
// gates to.
func GateDeciders(ctx context.Context, q *store.Queries, orgID, creator string) ([]store.ListOrgMembersRow, error) {
	members, err := q.ListOrgMembers(ctx, orgID)
	if err != nil {
		return nil, err
	}
	d := newGateDeciders(ctx, q, orgID, creator)
	able := make([]store.ListOrgMembersRow, 0, len(members))
	for _, member := range members {
		refusal, err := d.member(ctx, member.UserID, member.Role)
		if err != nil {
			return nil, err
		}
		if refusal == "" {
			able = append(able, member)
		}
	}
	return able, nil
}

// CanDecideGates reports whether userID can decide this client's gates now.
func (p *Principal) CanDecideGates(ctx context.Context, q *store.Queries, userID string) (bool, error) {
	refusal, err := newGateDeciders(ctx, q, p.OrgID, p.CreatedBy).refusal(ctx, userID)
	return refusal == "" && err == nil, err
}

// GatePeople is who a new gate is assigned to and who it escalates to. Someone
// who can no longer decide is skipped: the second person takes the first one's
// place, and with nobody left the gate opens unassigned.
func (p *Principal) GatePeople(ctx context.Context, q *store.Queries) (assignee, escalateTo string, err error) {
	if p.GateAssignee == "" {
		return "", "", nil
	}
	d := newGateDeciders(ctx, q, p.OrgID, p.CreatedBy)
	people := make([]string, 0, 2)
	for _, userID := range []string{p.GateAssignee, p.GateEscalateTo} {
		if userID == "" {
			continue
		}
		refusal, err := d.refusal(ctx, userID)
		if err != nil {
			return "", "", err
		}
		if refusal == "" {
			people = append(people, userID)
		}
	}
	people = append(people, "", "")
	return people[0], people[1], nil
}
