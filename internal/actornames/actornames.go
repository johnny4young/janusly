// Package actornames resolves stored actor ids for display.
package actornames

import (
	"context"
	"slices"
	"strings"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/store"
)

// Names maps actor ids to display names: members' emails need members.read
// and agent client names need agents.read.
type Names struct {
	members map[string]string
	agents  map[string]string
}

// Load reads the names of the given actor ids the viewer may see.
func Load(ctx context.Context, q *store.Queries, orgID string, permissions map[string]bool, ids []string) (Names, error) {
	out := Names{members: map[string]string{}, agents: map[string]string{}}
	clients, people := []string{}, []string{}
	for _, id := range slices.Compact(slices.Sorted(slices.Values(ids))) {
		switch domain.ActorKindOf(id) {
		case domain.ActorAgent:
			clients = append(clients, strings.TrimPrefix(id, "agent:"))
		case domain.ActorPerson:
			people = append(people, id)
		}
	}
	if len(people) > 0 && permissions["members.read"] {
		members, err := q.ListMemberEmails(ctx, store.ListMemberEmailsParams{OrgID: orgID, UserIds: people})
		if err != nil {
			return out, err
		}
		for _, member := range members {
			out.members[member.UserID] = member.Email
		}
	}
	if len(clients) > 0 && permissions["agents.read"] {
		agents, err := q.ListAgentClientNames(ctx, store.ListAgentClientNamesParams{OrgID: orgID, Ids: clients})
		if err != nil {
			return out, err
		}
		for _, agent := range agents {
			out.agents[agent.ID] = agent.Name
		}
	}
	return out, nil
}

// Actor renders one id as the contract's DecisionActor.
func (n Names) Actor(id string) map[string]any {
	kind := domain.ActorKindOf(id)
	view := map[string]any{"kind": kind, "id": nil, "name": nil}
	switch kind {
	case domain.ActorAgent:
		view["id"] = id
		view["name"] = optional(n.agents[strings.TrimPrefix(id, "agent:")])
	case domain.ActorPerson:
		view["id"] = id
		view["name"] = optional(n.members[id])
	case domain.ActorAI:
		view["id"] = id
		if id == domain.JanuslyAIActorID {
			view["name"] = domain.JanuslyAIName
		}
	}
	return view
}

// RunEventActor renders a stored run event actor the way run activity does:
// people and agent clients by name, other ids only as a reader may see them.
func (n Names) RunEventActor(id string) map[string]any {
	id = domain.RunEventActorID(id)
	switch kind := domain.RunEventActorKindOf(id); kind {
	case domain.ActorPerson, domain.ActorAgent:
		return n.Actor(id)
	default:
		return map[string]any{"kind": kind, "id": domain.PublicRunEventActorID(id), "name": nil}
	}
}

func optional(value string) any {
	if value == "" {
		return nil
	}
	return value
}
