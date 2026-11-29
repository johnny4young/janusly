package runmap

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"maps"
	"net/http"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/publishgate"
	"github.com/johnny4young/janusly/internal/store"
)

// maxDayStartAge bounds a caller's start of day: a day in any time zone
// started less than 48 hours ago.
const maxDayStartAge = 48 * time.Hour

// maxDayStartSkew tolerates a caller whose clock runs ahead, right after midnight.
const maxDayStartSkew = 5 * time.Minute

// grant is the viewer's live permissions, resolved the way the route gate
// resolves them, and whether they may decide at all: a person with at least
// editor rank, as every decision route requires.
func (s *service) grant(r *http.Request, rc httpkit.Request) (map[string]bool, bool) {
	if rc.Auth == nil {
		return map[string]bool{}, false
	}
	q := store.New(s.pool)
	role, err := auth.ResolveRoleFromMembership(r.Context(), q, rc.OrgID, rc.Auth.MembershipRole, rc.Auth.Mode)
	if err != nil || role == nil {
		return map[string]bool{}, false
	}
	permissions, err := auth.EffectivePermissions(r.Context(), q, rc.OrgID, role)
	if err != nil || permissions == nil {
		return map[string]bool{}, false
	}
	return permissions, auth.IsPersonMode(rc.Auth.Mode) && auth.Rank[role.InheritsFrom] >= auth.Rank[auth.RoleEditor]
}

// inboxEntry is one waiting decision: what every row renders, plus the
// fields of its kind.
type inboxEntry struct {
	fields       map[string]any
	title        string
	workflowName string
	requester    string
	since        *time.Time
	expiresAt    *time.Time
	onTimeout    string
	// askedBy is who asked for a handoff's draft.
	askedBy string
}

func (e inboxEntry) render(names names) map[string]any {
	view := maps.Clone(e.fields)
	view["title"] = e.title
	view["workflowName"] = optionalString(e.workflowName)
	view["requester"] = names.actor(e.requester)
	view["since"] = optionalTime(e.since)
	view["expiresAt"] = optionalTime(e.expiresAt)
	view["onTimeout"] = optionalString(e.onTimeout)
	if e.askedBy != "" {
		view["askedBy"] = names.actor(e.askedBy)
	}
	return view
}

// inboxScope is what every collector needs about the viewer.
type inboxScope struct {
	permissions  map[string]bool
	secondPerson bool
}

// needsYou lists the decisions waiting on the viewer: tool approvals they did
// not cause, approval and form steps (runs.start and runs.read, since each
// names a run), agent publish requests and gates, and recovery patches a
// person must approve. Each is one the viewer may decide.
func (s *service) needsYou(r *http.Request, rc httpkit.Request) httpkit.Result {
	since, ok := s.dayStart(r)
	if !ok {
		return httpkit.Error(http.StatusBadRequest, "invalid_day_start", "dayStart must be an RFC 3339 time within the last 48 hours", nil)
	}
	scope := inboxScope{permissions: map[string]bool{}}
	if permissions, decider := s.grant(r, rc); decider {
		scope.permissions = permissions
	}
	if scope.permissions["workflows.write"] || scope.permissions["agents.write"] {
		required, err := s.secondPersonRequired(r, rc)
		scope.secondPerson = required || err != nil
	}
	entries := []inboxEntry{}
	for _, collect := range []func(*http.Request, httpkit.Request, inboxScope) ([]inboxEntry, error){
		s.runDecisions, s.publishDecisions, s.gateDecisions, s.recoveryDecisions, s.handoffDecisions,
	} {
		found, err := collect(r, rc, scope)
		if err != nil {
			return internalError()
		}
		entries = append(entries, found...)
	}
	requesters := make([]string, 0, len(entries))
	for _, entry := range entries {
		requesters = append(requesters, entry.requester, entry.askedBy)
	}
	names, err := s.loadNames(r, rc, scope.permissions, requesters)
	if err != nil {
		return internalError()
	}
	slices.SortStableFunc(entries, byDeadline)
	items := make([]map[string]any, 0, len(entries))
	for _, entry := range entries {
		items = append(items, entry.render(names))
	}
	decided, err := store.New(s.pool).CountDecisionsSince(r.Context(), store.CountDecisionsSinceParams{
		OrgID: rc.OrgID, Viewer: rc.UserID, Since: since,
	})
	if err != nil {
		return internalError()
	}
	return httpkit.OK(map[string]any{"items": items, "decidedToday": map[string]any{
		"since": since.Format(time.RFC3339), "byYou": decided.ByYou, "byOthers": decided.ByOthers,
	}})
}

// byDeadline puts deadlines first, soonest on top, then the oldest waiting.
func byDeadline(a, b inboxEntry) int {
	if (a.expiresAt == nil) != (b.expiresAt == nil) {
		if a.expiresAt != nil {
			return -1
		}
		return 1
	}
	if a.expiresAt != nil && !a.expiresAt.Equal(*b.expiresAt) {
		return a.expiresAt.Compare(*b.expiresAt)
	}
	return compareSince(a.since, b.since)
}

func compareSince(a, b *time.Time) int {
	switch {
	case a == nil && b == nil:
		return 0
	case a == nil:
		return 1
	case b == nil:
		return -1
	}
	return a.Compare(*b)
}

// dayStart is the caller's start of day, so "today" follows their time zone;
// without one it is midnight UTC.
func (s *service) dayStart(r *http.Request) (time.Time, bool) {
	now := s.now().UTC()
	raw := r.URL.Query().Get("dayStart")
	if raw == "" {
		return now.Truncate(24 * time.Hour), true
	}
	at, err := time.Parse(time.RFC3339, raw)
	if err != nil || at.Sub(now) > maxDayStartSkew || now.Sub(at) > maxDayStartAge {
		return time.Time{}, false
	}
	if at.After(now) {
		return now, true
	}
	return at.UTC(), true
}

func (s *service) runDecisions(r *http.Request, rc httpkit.Request, scope inboxScope) ([]inboxEntry, error) {
	if !scope.permissions["runs.start"] || !scope.permissions["runs.read"] {
		return nil, nil
	}
	ctx := r.Context()
	q := store.New(s.pool)
	approvals, err := q.ListPendingToolApprovalsForOrg(ctx, store.ListPendingToolApprovalsForOrgParams{OrgID: rc.OrgID, Viewer: rc.UserID})
	if err != nil {
		return nil, err
	}
	entries := []inboxEntry{}
	for _, row := range approvals {
		entries = append(entries, inboxEntry{
			fields: map[string]any{"kind": "tool_approval", "id": row.ID, "runId": row.RunID, "nodeId": row.NodeID,
				"workflowId": row.WorkflowID, "tool": row.Tool},
			title: cmp.Or(row.StepLabel, row.Tool), workflowName: row.WorkflowName, requester: cmp.Or(row.ServicePrincipal, row.StartedBy),
			since: &row.CreatedAt, expiresAt: &row.ExpiresAt, onTimeout: domain.ToolApprovalOnTimeout,
		})
	}
	steps, err := q.ListWaitingPersonStepsForOrg(ctx, rc.OrgID)
	if err != nil {
		return nil, err
	}
	for _, row := range steps {
		entry := inboxEntry{
			fields: map[string]any{"kind": row.Kind, "runId": row.RunID, "nodeId": row.NodeID, "workflowId": row.WorkflowID},
			title:  cmp.Or(row.WaitingTitle, row.StepLabel, row.NodeID), workflowName: row.WorkflowName,
			requester: cmp.Or(row.ServicePrincipal, row.StartedBy), since: row.StartedAt,
		}
		if deadline := domain.ParseAbsoluteInstant(row.DeadlineAt); deadline != nil {
			entry.expiresAt, entry.onTimeout = deadline, stepTimeout(row.Kind, row.OnTimeout)
		}
		entries = append(entries, entry)
	}
	return entries, nil
}

// stepTimeout is what a lapsed person step does: a form's link stops
// working, and an approval follows its policy, failing by default.
func stepTimeout(kind, policy string) string {
	if kind == "human_form" {
		return "expire"
	}
	if slices.Contains(domain.DecisionTimeouts, policy) {
		return policy
	}
	return "fail"
}

func (s *service) publishDecisions(r *http.Request, rc httpkit.Request, scope inboxScope) ([]inboxEntry, error) {
	if !scope.permissions["workflows.write"] {
		return nil, nil
	}
	ctx := r.Context()
	q := store.New(s.pool)
	requests, err := q.ListPublishRequests(ctx, store.ListPublishRequestsParams{OrgID: rc.OrgID, FilterStatus: publishgate.OptionalText("pending")})
	if err != nil {
		return nil, err
	}
	var creators map[string]string
	if scope.secondPerson {
		drafters := make([]string, 0, len(requests))
		for _, row := range requests {
			drafters = append(drafters, row.DraftedBy)
		}
		// Unknown creators fail closed in accountableFor.
		creators, _ = s.creatorsOf(ctx, rc.OrgID, drafters)
	}
	now := s.now()
	open := []store.PublishRequest{}
	for _, row := range requests {
		if row.RequestedBy == rc.UserID || !now.Before(row.ExpiresAt) {
			continue
		}
		if scope.secondPerson && accountableFor(rc.UserID, row, creators) {
			continue
		}
		open = append(open, row)
	}
	if len(open) == 0 {
		return nil, nil
	}
	ids := make([]string, 0, len(open))
	for _, row := range open {
		ids = append(ids, row.ID)
	}
	rows, err := q.ListPublishRequestNames(ctx, store.ListPublishRequestNamesParams{OrgID: rc.OrgID, Ids: ids})
	if err != nil {
		return nil, err
	}
	workflowNames := map[string]string{}
	for _, row := range rows {
		workflowNames[row.ID] = row.Name
	}
	entries := make([]inboxEntry, 0, len(open))
	for _, row := range open {
		reasons := row.Reasons
		if reasons == nil {
			reasons = []string{}
		}
		entries = append(entries, inboxEntry{
			fields: map[string]any{"kind": "publish_request", "id": row.ID, "workflowId": row.WorkflowID,
				"reasons": reasons, "requestedBy": row.RequestedBy},
			title: cmp.Or(workflowNames[row.ID], row.WorkflowID), workflowName: workflowNames[row.ID], requester: row.RequestedBy,
			since: &row.CreatedAt, expiresAt: &row.ExpiresAt, onTimeout: "expire",
		})
	}
	return entries, nil
}

func (s *service) gateDecisions(r *http.Request, rc httpkit.Request, scope inboxScope) ([]inboxEntry, error) {
	if !scope.permissions["agents.write"] || !scope.permissions["agents.read"] {
		return nil, nil
	}
	// Under the second-person rule a creator is never offered their own
	// client's gates; filtered in the query so they cannot crowd the page.
	gates, err := store.New(s.pool).ListPendingAgentGatesForOrg(r.Context(), store.ListPendingAgentGatesForOrgParams{
		OrgID: rc.OrgID, Now: s.now().UTC(), ExcludeCreator: pgtype.Text{String: rc.UserID, Valid: scope.secondPerson},
	})
	if err != nil {
		return nil, err
	}
	entries := make([]inboxEntry, 0, len(gates))
	for _, gate := range gates {
		entries = append(entries, inboxEntry{
			fields: map[string]any{"kind": "agent_gate", "id": gate.ID, "sessionId": gate.SessionID, "tool": gate.Tool,
				"agentClientName": gate.AgentClientName},
			title: gate.Tool, requester: "agent:" + gate.AgentClientID,
			since: &gate.CreatedAt, expiresAt: &gate.ExpiresAt, onTimeout: "expire",
		})
	}
	return entries, nil
}

// recoveryDecisions mirrors the approve route: a person with recovery.write,
// never the creator of an agent that prepared the patch or its validation.
func (s *service) recoveryDecisions(r *http.Request, rc httpkit.Request, scope inboxScope) ([]inboxEntry, error) {
	if !scope.permissions["recovery.write"] || !scope.permissions["recovery.read"] || !scope.permissions["runs.read"] {
		return nil, nil
	}
	ctx := r.Context()
	cases, err := store.New(s.pool).ListRecoveryPatchesAwaitingApproval(ctx, rc.OrgID)
	if err != nil {
		return nil, err
	}
	actors := []string{}
	for _, row := range cases {
		actors = append(actors, row.CandidateActorID, row.ValidationActorID)
	}
	creators, err := s.creatorsOf(ctx, rc.OrgID, actors)
	if err != nil {
		return nil, err
	}
	entries := []inboxEntry{}
	for _, row := range cases {
		if creators[row.CandidateActorID] == rc.UserID || creators[row.ValidationActorID] == rc.UserID {
			continue
		}
		requester := row.CandidateActorID
		if row.CandidateActorKind == "system" {
			requester = ""
		}
		entries = append(entries, inboxEntry{
			fields: map[string]any{"kind": "recovery_patch", "id": row.ID, "runId": row.RunID, "nodeId": row.SourceNodeID,
				"workflowId": optionalString(row.WorkflowID)},
			title: cmp.Or(row.StepLabel, row.SourceNodeID), workflowName: row.WorkflowName, requester: requester,
			since: &row.UpdatedAt,
		})
	}
	return entries, nil
}

// handoffDecisions lists the questions Janusly AI is waiting on a person to
// answer, as the answer route allows: a person with ai.write.
func (s *service) handoffDecisions(r *http.Request, rc httpkit.Request, scope inboxScope) ([]inboxEntry, error) {
	if !scope.permissions["ai.write"] {
		return nil, nil
	}
	rows, err := store.New(s.pool).ListOpenHandoffsForOrg(r.Context(), rc.OrgID)
	if err != nil {
		return nil, err
	}
	entries := make([]inboxEntry, 0, len(rows))
	for _, row := range rows {
		entries = append(entries, inboxEntry{
			fields: map[string]any{"kind": "handoff", "id": row.ID, "handoffKind": row.Kind,
				"workflowId": optionalString(row.WorkflowID.String)},
			title: row.Question, workflowName: row.DraftName.String, requester: row.FromActor,
			since: &row.CreatedAt, askedBy: row.RequestedBy,
		})
	}
	return entries, nil
}

// creatorsOf maps each `agent:<clientId>` among actor ids to the member who
// created that client, in one query.
func (s *service) creatorsOf(ctx context.Context, orgID string, actorIDs []string) (map[string]string, error) {
	clients := map[string]struct{}{}
	for _, id := range actorIDs {
		if client, ok := strings.CutPrefix(id, "agent:"); ok {
			clients[client] = struct{}{}
		}
	}
	creators := map[string]string{}
	if len(clients) == 0 {
		return creators, nil
	}
	rows, err := store.New(s.pool).ListAgentClientCreators(ctx, store.ListAgentClientCreatorsParams{OrgID: orgID, Ids: slices.Collect(maps.Keys(clients))})
	for _, row := range rows {
		creators["agent:"+row.ID] = row.CreatedBy
	}
	return creators, err
}

// names resolves stored actor ids for display: members' emails need
// members.read and agent client names need agents.read.
type names struct {
	members map[string]string
	agents  map[string]string
}

func (n names) actor(id string) map[string]any {
	kind := domain.ActorKindOf(id)
	view := map[string]any{"kind": kind, "id": nil, "name": nil}
	switch kind {
	case domain.ActorAgent:
		view["id"] = id
		view["name"] = optionalString(n.agents[strings.TrimPrefix(id, "agent:")])
	case domain.ActorPerson:
		view["id"] = id
		view["name"] = optionalString(n.members[id])
	case domain.ActorAI:
		view["id"] = id
		if id == domain.JanuslyAIActor {
			view["name"] = domain.JanuslyAIName
		}
	}
	return view
}

func (s *service) loadNames(r *http.Request, rc httpkit.Request, permissions map[string]bool, ids []string) (names, error) {
	out := names{members: map[string]string{}, agents: map[string]string{}}
	clients, people := []string{}, []string{}
	for _, id := range ids {
		switch domain.ActorKindOf(id) {
		case domain.ActorAgent:
			clients = append(clients, strings.TrimPrefix(id, "agent:"))
		case domain.ActorPerson:
			people = append(people, id)
		}
	}
	q := store.New(s.pool)
	if len(people) > 0 && permissions["members.read"] {
		members, err := q.ListMemberEmails(r.Context(), store.ListMemberEmailsParams{OrgID: rc.OrgID, UserIds: people})
		if err != nil {
			return out, err
		}
		for _, member := range members {
			out.members[member.UserID] = member.Email
		}
	}
	if len(clients) > 0 && permissions["agents.read"] {
		agents, err := q.ListAgentClientNames(r.Context(), store.ListAgentClientNamesParams{OrgID: rc.OrgID, Ids: clients})
		if err != nil {
			return out, err
		}
		for _, agent := range agents {
			out.agents[agent.ID] = agent.Name
		}
	}
	return out, nil
}

// secondPersonRequired and accountableFor mirror the approval route, so the
// inbox never offers a decision that route would refuse.
func (s *service) secondPersonRequired(r *http.Request, rc httpkit.Request) (bool, error) {
	raw, err := store.New(s.pool).GetOrgConfigValue(r.Context(), store.GetOrgConfigValueParams{OrgID: rc.OrgID, Key: secondPersonKey})
	if errors.Is(err, pgx.ErrNoRows) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	// An unreadable value requires a second person, as the decide routes do.
	var required bool
	if err := json.Unmarshal(raw, &required); err != nil {
		return true, err
	}
	return required, nil
}

// accountableFor fails closed: a drafting agent whose creator is unknown
// counts as the viewer's.
func accountableFor(viewer string, row store.PublishRequest, creators map[string]string) bool {
	if row.OnBehalfOf == viewer || row.DraftedBy == viewer {
		return true
	}
	if domain.ActorKindOf(row.DraftedBy) != domain.ActorAgent {
		return false
	}
	creator, known := creators[row.DraftedBy]
	return !known || creator == viewer
}

// secondPersonKey is publishrequests.SecondPersonKey; feature packages do not
// import each other.
const secondPersonKey = "agents.publishRequiresSecondPerson"

func optionalString(value string) any {
	if value == "" {
		return nil
	}
	return value
}
