// Admin CRUD + force-run for upstream health sources (reference
// the API contract). The poller
// (internal/upstream) owns the derived status; these routes own the
// operator config and the "Check now" immediate poll.
package httpapi

import (
	"encoding/json"
	"errors"
	"net/http"
	"regexp"
	"strings"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/upstream"
)

var upstreamSourceNamePattern = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9 ._-]*$`)

type upstreamSourceBody struct {
	Source struct {
		Name                 string   `json:"name"`
		Kind                 string   `json:"kind"`
		URL                  string   `json:"url"`
		ExpectedComponents   []string `json:"expectedComponents"`
		CheckIntervalSeconds *int     `json:"checkIntervalSeconds"`
		FailureThreshold     *int     `json:"failureThreshold"`
		Enabled              *bool    `json:"enabled"`
	} `json:"source"`
}

func upstreamSourceView(row store.UpstreamHealthSource) map[string]any {
	return map[string]any{
		"id": row.ID, "name": row.Name, "kind": row.Kind, "url": row.Url,
		"expectedComponents":   upstream.ExpectedComponents(row.ExpectedComponents),
		"checkIntervalSeconds": row.CheckIntervalSeconds,
		"failureThreshold":     row.FailureThreshold,
		"consecutiveFailures":  row.ConsecutiveFailures,
		"enabled":              row.Enabled,
		"lastStatus":           textOrNull(row.LastStatus), "lastDegraded": row.LastDegraded,
		"lastCheckedAt": row.LastCheckedAt, "lastErrorReason": textOrNull(row.LastErrorReason),
	}
}

func (s *V1Server) parseUpstreamSourceBody(r *http.Request) (store.UpdateUpstreamHealthSourceParams, *opResult) {
	fail := func(message string) *opResult {
		res := opError(http.StatusBadRequest, "upstream_invalid_source", message, nil)
		return &res
	}
	var body upstreamSourceBody
	if err := decodeBody(r, &body); err != nil {
		return store.UpdateUpstreamHealthSourceParams{}, fail("invalid body")
	}
	source := body.Source
	name := strings.TrimSpace(source.Name)
	url := strings.TrimSpace(source.URL)
	if name == "" || len(name) > 80 || !upstreamSourceNamePattern.MatchString(name) ||
		!upstream.Kinds[source.Kind] ||
		url == "" || len(url) > 2048 || (!strings.HasPrefix(url, "https://") && !strings.HasPrefix(url, "http://")) ||
		len(source.ExpectedComponents) > upstream.MaxExpectedComponents {
		return store.UpdateUpstreamHealthSourceParams{}, fail("invalid upstream health source")
	}
	for _, component := range source.ExpectedComponents {
		if strings.TrimSpace(component) == "" || len(component) > 120 {
			return store.UpdateUpstreamHealthSourceParams{}, fail("invalid expected component")
		}
	}
	interval := upstream.DefaultCheckIntervalSeconds
	if source.CheckIntervalSeconds != nil {
		interval = *source.CheckIntervalSeconds
		if interval < upstream.MinCheckIntervalSeconds || interval > upstream.MaxCheckIntervalSeconds {
			return store.UpdateUpstreamHealthSourceParams{}, fail("checkIntervalSeconds out of range")
		}
	}
	var threshold pgtype.Int4
	if source.FailureThreshold != nil {
		if *source.FailureThreshold < upstream.MinFailureThreshold || *source.FailureThreshold > upstream.MaxFailureThreshold {
			return store.UpdateUpstreamHealthSourceParams{}, fail("failureThreshold out of range")
		}
		threshold = pgtype.Int4{Int32: int32(*source.FailureThreshold), Valid: true}
	}
	enabled := true
	if source.Enabled != nil {
		enabled = *source.Enabled
	}
	components := source.ExpectedComponents
	if components == nil {
		components = []string{}
	}
	componentsJSON, _ := json.Marshal(components)
	return store.UpdateUpstreamHealthSourceParams{
		Name: name, Kind: source.Kind, Url: url,
		ExpectedComponents:   componentsJSON,
		CheckIntervalSeconds: int32(interval),
		FailureThreshold:     threshold,
		Enabled:              enabled,
	}, nil
}

func (s *V1Server) mountUpstreamHealthRoutes(mux *http.ServeMux) {
	s.route(mux, "GET /upstream/sources", routeGate{auth.RoleViewer, "upstream.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		rows, err := store.New(s.pool).ListUpstreamHealthSources(r.Context(), rc.orgID)
		if err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		views := make([]map[string]any, 0, len(rows))
		for _, row := range rows {
			views = append(views, upstreamSourceView(row))
		}
		writeUnversioned(w, opOK(map[string]any{"sources": views}))
	})

	s.route(mux, "POST /upstream/sources", routeGate{auth.RoleAdmin, "upstream.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		params, bad := s.parseUpstreamSourceBody(r)
		if bad != nil {
			writeUnversioned(w, *bad)
			return
		}
		threshold := int32(upstream.DefaultFailureThreshold)
		if params.FailureThreshold.Valid {
			threshold = params.FailureThreshold.Int32
		}
		row, err := store.New(s.pool).InsertUpstreamHealthSource(r.Context(), store.InsertUpstreamHealthSourceParams{
			ID: uuid.NewString(), OrgID: rc.orgID,
			Name: params.Name, Kind: params.Kind, Url: params.Url,
			ExpectedComponents:   params.ExpectedComponents,
			CheckIntervalSeconds: params.CheckIntervalSeconds,
			FailureThreshold:     threshold,
			Enabled:              params.Enabled,
			CreatedBy:            pgtype.Text{String: rc.userID, Valid: rc.userID != ""},
		})
		if err != nil {
			if isUniqueViolation(err) {
				writeUnversioned(w, opError(http.StatusConflict, "upstream_source_conflict", "source name already exists", nil))
				return
			}
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		s.audit.Write(r.Context(), s.pool, rc.authContext, "upstream_health.source.created", audit.Options{
			TargetType: "upstream-health-source", TargetID: row.ID,
			Metadata: map[string]any{"name": row.Name, "kind": row.Kind},
		})
		writeUnversioned(w, opResult{status: http.StatusCreated, data: map[string]any{"source": upstreamSourceView(row)}})
	})

	s.route(mux, "POST /upstream/sources/{id}", routeGate{auth.RoleAdmin, "upstream.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		params, bad := s.parseUpstreamSourceBody(r)
		if bad != nil {
			writeUnversioned(w, *bad)
			return
		}
		params.OrgID, params.ID = rc.orgID, r.PathValue("id")
		tx, err := s.pool.Begin(r.Context())
		if err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		defer func() { _ = tx.Rollback(r.Context()) }()
		txq := store.New(tx)
		if _, err := txq.LockUpstreamHealthSourceForPoll(r.Context(), store.LockUpstreamHealthSourceForPollParams{
			OrgID: params.OrgID, ID: params.ID,
		}); err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				writeUnversioned(w, opError(http.StatusNotFound, "upstream_source_not_found", "source not found", nil))
				return
			}
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		row, err := txq.UpdateUpstreamHealthSource(r.Context(), params)
		if err != nil {
			if isUniqueViolation(err) {
				writeUnversioned(w, opError(http.StatusConflict, "upstream_source_conflict", "source name already exists", nil))
				return
			}
			if errors.Is(err, pgx.ErrNoRows) {
				writeUnversioned(w, opError(http.StatusNotFound, "upstream_source_not_found", "source not found", nil))
				return
			}
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		resumed, err := txq.ResumeOrphanedUpstreamPausedWorkflowsForOrg(r.Context(), rc.orgID)
		if err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		if err := tx.Commit(r.Context()); err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		s.audit.Write(r.Context(), s.pool, rc.authContext, "upstream_health.source.updated", audit.Options{
			TargetType: "upstream-health-source", TargetID: row.ID,
			Metadata: map[string]any{"name": row.Name, "kind": row.Kind},
		})
		for _, workflowID := range resumed {
			s.audit.Write(r.Context(), s.pool, rc.authContext, "workflow.resumed.upstream", audit.Options{
				TargetType: "workflow", TargetID: workflowID,
				Metadata: map[string]any{"via": "upstream_source_updated", "sourceName": row.Name},
			})
		}
		writeUnversioned(w, opOK(map[string]any{"source": upstreamSourceView(row)}))
	})

	s.route(mux, "DELETE /upstream/sources/{id}", routeGate{auth.RoleAdmin, "upstream.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		sourceID := r.PathValue("id")
		tx, err := s.pool.Begin(r.Context())
		if err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		defer func() { _ = tx.Rollback(r.Context()) }()
		txq := store.New(tx)
		if _, err := txq.LockUpstreamHealthSourceForPoll(r.Context(), store.LockUpstreamHealthSourceForPollParams{
			OrgID: rc.orgID, ID: sourceID,
		}); err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				writeUnversioned(w, opError(http.StatusNotFound, "upstream_source_not_found", "source not found", nil))
				return
			}
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		row, err := txq.DeleteUpstreamHealthSource(r.Context(), store.DeleteUpstreamHealthSourceParams{
			OrgID: rc.orgID, ID: sourceID,
		})
		if err != nil {
			if errors.Is(err, pgx.ErrNoRows) {
				writeUnversioned(w, opError(http.StatusNotFound, "upstream_source_not_found", "source not found", nil))
				return
			}
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		resumed, err := txq.ResumeOrphanedUpstreamPausedWorkflowsForOrg(r.Context(), rc.orgID)
		if err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		if err := tx.Commit(r.Context()); err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		s.audit.Write(r.Context(), s.pool, rc.authContext, "upstream_health.source.deleted", audit.Options{
			TargetType: "upstream-health-source", TargetID: row.ID,
			Metadata: map[string]any{"name": row.Name},
		})
		for _, workflowID := range resumed {
			s.audit.Write(r.Context(), s.pool, rc.authContext, "workflow.resumed.upstream", audit.Options{
				TargetType: "workflow", TargetID: workflowID,
				Metadata: map[string]any{"via": "upstream_source_deleted", "sourceName": row.Name},
			})
		}
		writeUnversioned(w, opOK(map[string]any{"ok": true}))
	})

	// "Check now": an immediate one-off poll of a single enabled source.
	s.route(mux, "POST /upstream/sources/{id}/check", routeGate{auth.RoleAdmin, "upstream.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		source, err := store.New(s.pool).GetUpstreamHealthSource(r.Context(), store.GetUpstreamHealthSourceParams{
			OrgID: rc.orgID, ID: r.PathValue("id"),
		})
		if err != nil {
			writeUnversioned(w, opError(http.StatusNotFound, "upstream_source_not_found", "source not found", nil))
			return
		}
		if !source.Enabled {
			writeUnversioned(w, opError(http.StatusConflict, "upstream_source_disabled", "source is disabled", nil))
			return
		}
		outcome := upstream.PollOneSource(r.Context(), s.pool, s.audit, source, upstream.DefaultFetcher, nil)
		paused, resumed := outcome.PausedWorkflowIDs, outcome.ResumedWorkflowIDs
		if paused == nil {
			paused = []string{}
		}
		if resumed == nil {
			resumed = []string{}
		}
		response := map[string]any{
			"failedOpen":          outcome.FailedOpen,
			"pausedWorkflowIds":   paused,
			"resumedWorkflowIds":  resumed,
			"consecutiveFailures": outcome.ConsecutiveFailures,
			"failureThreshold":    outcome.FailureThreshold,
		}
		if outcome.Parse.OK {
			response["status"] = outcome.Parse.Status
			response["degraded"] = outcome.Parse.Degraded
		} else {
			response["reason"] = outcome.Parse.Reason
		}
		writeUnversioned(w, opOK(response))
	})
}
