// Audit-trail reads: a keyset page filtered by action prefix, actor and time,
// and an actor's counts for the last 24 hours. Admin-only compliance surface.
package httpapi

import (
	"net/http"
	"strings"
	"time"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	auditPageDefault  = 100
	auditPageMax      = 200
	auditActorMax     = 200
	auditActivitySpan = 24 * time.Hour
)

func invalidAuditInput(field string) opResult {
	return opError(http.StatusBadRequest, "invalid_input", "Invalid "+field, map[string]any{"field": field})
}

// auditActorFilter maps an actor to a user id or, for Janusly AI, to its
// action prefix narrowed by the caller's own. ok is false when the two
// prefixes cannot both match.
func auditActorFilter(actor, action string) (userID, prefix string, ok bool) {
	if actor != audit.JanuslyAIActor {
		return actor, action, true
	}
	switch {
	case strings.HasPrefix(action, audit.JanuslyAIActionPrefix):
		return "", action, true
	case strings.HasPrefix(audit.JanuslyAIActionPrefix, action):
		return "", audit.JanuslyAIActionPrefix, true
	}
	return "", "", false
}

func parseAuditTime(raw string) (*time.Time, bool) {
	if raw == "" {
		return nil, true
	}
	parsed, err := time.Parse(time.RFC3339Nano, raw)
	if err != nil {
		return nil, false
	}
	return &parsed, true
}

func (s *V1Server) auditTrailCore(r *http.Request, rc v1Request) opResult {
	query := r.URL.Query()
	limit := auditPageDefault
	if raw := query.Get("limit"); raw != "" {
		if n, err := parsePositiveInt(raw, auditPageMax); err == nil {
			limit = n
		}
	}
	actor := query.Get("actor")
	if len(actor) > auditActorMax {
		return invalidAuditInput("actor")
	}
	since, ok := parseAuditTime(query.Get("since"))
	if !ok {
		return invalidAuditInput("since")
	}
	until, ok := parseAuditTime(query.Get("until"))
	if !ok {
		return invalidAuditInput("until")
	}
	// An absent or malformed cursor reads from the top of the trail, like
	// the contract's null-on-invalid cursor parser.
	beforeCreatedAt := timeFarFuture()
	beforeID := "￿"
	if cursor := query.Get("cursor"); cursor != "" {
		if at, id, ok := parseEventsCursor(cursor); ok {
			beforeCreatedAt, beforeID = at, id
		}
	}
	// An exclusive upper bound is the keyset position just above it.
	if until != nil && !until.After(beforeCreatedAt) {
		beforeCreatedAt, beforeID = *until, ""
	}
	page := map[string]any{"rows": []map[string]any{}, "nextCursor": nil, "hasMore": false}
	userID, prefix, matchable := auditActorFilter(actor, query.Get("action"))
	if !matchable {
		return opOK(page)
	}

	// Over-fetch limit+1 to derive hasMore + the next (older) cursor.
	rows, err := store.New(s.pool).QueryAuditLogs(r.Context(), store.QueryAuditLogsParams{
		OrgID:           rc.orgID,
		ActionPrefix:    pgtype.Text{String: prefix, Valid: prefix != ""},
		Actor:           pgtype.Text{String: userID, Valid: userID != ""},
		Since:           since,
		BeforeCreatedAt: &beforeCreatedAt,
		BeforeID:        beforeID,
		PageLimit:       int32(limit + 1),
	})
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	hasMore := len(rows) > limit
	if hasMore {
		rows = rows[:limit]
	}
	views := make([]map[string]any, 0, len(rows))
	for _, row := range rows {
		views = append(views, map[string]any{
			"id": row.ID, "orgId": row.OrgID, "userId": textOrNull(row.UserID),
			"action": row.Action, "targetType": textOrNull(row.TargetType),
			"targetId": textOrNull(row.TargetID), "metadata": rawOrNull(row.Metadata),
			"createdAt": timeOrNull(row.CreatedAt),
		})
	}
	page["rows"], page["hasMore"] = views, hasMore
	if hasMore && len(rows) > 0 {
		last := rows[len(rows)-1]
		if last.CreatedAt != nil {
			page["nextCursor"] = isoMillis(*last.CreatedAt) + "|" + last.ID
		}
	}
	return opOK(page)
}

// auditActivityCore counts an actor's calls, the writes it was allowed and the
// calls refused in the last 24 hours. Calls are MCP tool calls, or Janusly
// AI's requests.
func (s *V1Server) auditActivityCore(r *http.Request, rc v1Request) opResult {
	actor := r.URL.Query().Get("actor")
	if actor == "" || len(actor) > auditActorMax {
		return invalidAuditInput("actor")
	}
	until := time.Now().UTC().Truncate(time.Millisecond)
	since := until.Add(-auditActivitySpan)
	q := store.New(s.pool)
	var calls, writes, refused int32
	if actor == audit.JanuslyAIActor {
		counts, err := q.CountAuditAICalls(r.Context(), store.CountAuditAICallsParams{
			OrgID: rc.orgID, ActionPrefix: audit.JanuslyAIActionPrefix, Since: &since, Until: &until,
		})
		if err != nil {
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		calls, refused = counts.Calls, counts.Refused
	} else {
		counts, err := q.CountAuditToolCalls(r.Context(), store.CountAuditToolCallsParams{
			OrgID: rc.orgID, Actor: actor, Since: &since, Until: &until,
		})
		if err != nil {
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		calls, writes, refused = counts.Calls, counts.Writes, counts.Refused
	}
	return opOK(map[string]any{
		"actor": actor, "since": isoMillis(since), "until": isoMillis(until),
		"calls": calls, "writes": writes, "refused": refused,
	})
}

func (s *V1Server) mountAuditRoutes(mux *http.ServeMux) {
	gate := routeGate{auth.RoleAdmin, "org.config.write"}
	s.route(mux, "GET /audit", gate, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.auditTrailCore(r, rc))
	})
	s.route(mux, "GET /v1/audit", gate, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.auditTrailCore(r, rc))
	})
	s.route(mux, "GET /v1/audit/activity", gate, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.auditActivityCore(r, rc))
	})
}
