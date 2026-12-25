// Historical trigger-event listing and 1-click validation-mode replay against
// either a supplied draft workflow or the workflow's latest saved version.
package httpapi

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/runstart"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/workflowvalidation"
)

func init() { audit.RegisterRuntimeAction("workflow.trigger_event.replayed") }

const (
	triggerEventsDefaultLimit = 25
	triggerEventsMaxLimit     = 100
	triggerPayloadPreviewMax  = 512
)

// TriggerEventListItemView is one bounded, secret-redacted historical trigger
// event returned by GET /v1/workflows/{id}/trigger-events.
type TriggerEventListItemView struct {
	ID             string  `json:"id"`
	NodeID         string  `json:"nodeId"`
	TriggerType    string  `json:"triggerType"`
	Provider       *string `json:"provider"`
	EventType      *string `json:"eventType"`
	Status         string  `json:"status"`
	RunID          *string `json:"runId"`
	SkippedReason  *string `json:"skippedReason"`
	PayloadPreview string  `json:"payloadPreview"`
	CreatedAt      *string `json:"createdAt"`
}

// TriggerEventListResponse is the closed envelope for recent workflow trigger events.
type TriggerEventListResponse struct {
	WorkflowID string                     `json:"workflowId"`
	Events     []TriggerEventListItemView `json:"events"`
}

// ReplayTriggerEventResponse is returned by POST /v1/workflows/{id}/replay-event.
type ReplayTriggerEventResponse struct {
	RunID                string `json:"runId"`
	ReplayMode           string `json:"replayMode"`
	SourceTriggerEventID string `json:"sourceTriggerEventId"`
}

func (s *V1Server) listWorkflowTriggerEventsCore(r *http.Request, rc v1Request, workflowID string) opResult {
	workflowID = strings.TrimSpace(workflowID)
	if workflowID == "" || len(workflowID) > 256 {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid workflow id", map[string]any{"field": "id"})
	}
	limit := triggerEventsDefaultLimit
	if raw := strings.TrimSpace(r.URL.Query().Get("limit")); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil && n >= 1 && n <= triggerEventsMaxLimit {
			limit = n
		}
	}
	ctx := r.Context()
	q := store.New(s.pool)
	if _, err := q.GetWorkflow(ctx, store.GetWorkflowParams{ID: workflowID, OrgID: rc.orgID}); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	rows, err := q.ListWorkflowTriggerEvents(ctx, store.ListWorkflowTriggerEventsParams{
		OrgID:      rc.orgID,
		WorkflowID: pgtype.Text{String: workflowID, Valid: true},
		Limit:      int32(limit),
	})
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	events := make([]TriggerEventListItemView, 0, len(rows))
	for _, row := range rows {
		events = append(events, newTriggerEventListItemView(row))
	}
	return opOK(TriggerEventListResponse{WorkflowID: workflowID, Events: events})
}

func newTriggerEventListItemView(row store.ListWorkflowTriggerEventsRow) TriggerEventListItemView {
	provider, eventType, preview := projectTriggerEventPreview(row.TriggerType, row.PayloadJson)
	return TriggerEventListItemView{
		ID:             row.ID,
		NodeID:         row.NodeID,
		TriggerType:    row.TriggerType,
		Provider:       provider,
		EventType:      eventType,
		Status:         row.Status,
		RunID:          nullableTextValue(row.RunID),
		SkippedReason:  nullableTextValue(row.SkippedReason),
		PayloadPreview: preview,
		CreatedAt:      nullableTimeValue(row.CreatedAt),
	}
}

func projectTriggerEventPreview(triggerType string, payloadJSON json.RawMessage) (provider, eventType *string, preview string) {
	var envelope struct {
		Event map[string]any `json:"event"`
	}
	if err := json.Unmarshal(payloadJSON, &envelope); err != nil || envelope.Event == nil {
		return nil, nil, "{}"
	}
	if p, ok := envelope.Event["provider"].(string); ok && strings.TrimSpace(p) != "" {
		v := strings.TrimSpace(p)
		provider = &v
	} else if triggerType == "pagerduty_incident" {
		v := "pagerduty"
		provider = &v
	}
	if et, ok := envelope.Event["eventType"].(string); ok && strings.TrimSpace(et) != "" {
		v := strings.TrimSpace(et)
		eventType = &v
	} else if en, ok := envelope.Event["eventName"].(string); ok && strings.TrimSpace(en) != "" {
		v := strings.TrimSpace(en)
		eventType = &v
	}
	redacted := grammar.RedactSensitiveKeys(envelope.Event)
	encoded, err := json.Marshal(redacted)
	if err != nil {
		return provider, eventType, "{}"
	}
	return provider, eventType, truncateUTF8Preview(string(encoded), triggerPayloadPreviewMax)
}

func truncateUTF8Preview(s string, maxBytes int) string {
	if len(s) <= maxBytes {
		return s
	}
	if maxBytes <= 3 {
		return s[:maxBytes]
	}
	cut := maxBytes - 3
	for cut > 0 && !utf8.RuneStart(s[cut]) {
		cut--
	}
	return s[:cut] + "..."
}

func (s *V1Server) replayWorkflowTriggerEventCore(r *http.Request, rc v1Request, workflowID string) opResult {
	if err := s.limiter.Enforce(r.Context(), rc.orgID, s.startRunLimit); err != nil {
		return limitedResult(err)
	}
	workflowID = strings.TrimSpace(workflowID)
	if workflowID == "" || len(workflowID) > 256 {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid workflow id", map[string]any{"field": "id"})
	}
	var body struct {
		TriggerEventID string          `json:"triggerEventId"`
		Workflow       json.RawMessage `json:"workflow"`
	}
	if err := decodeBody(r, &body); err != nil {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid request body", nil)
	}
	triggerEventID := strings.TrimSpace(body.TriggerEventID)
	if triggerEventID == "" || len(triggerEventID) > 256 {
		return opError(http.StatusBadRequest, "invalid_input", "triggerEventId is required",
			map[string]any{"field": "triggerEventId"})
	}

	ctx := r.Context()
	q := store.New(s.pool)
	if _, err := q.GetWorkflow(ctx, store.GetWorkflowParams{ID: workflowID, OrgID: rc.orgID}); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	eventRow, err := q.GetWorkflowTriggerEvent(ctx, store.GetWorkflowTriggerEventParams{
		OrgID:      rc.orgID,
		WorkflowID: pgtype.Text{String: workflowID, Valid: true},
		ID:         triggerEventID,
	})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return opError(http.StatusNotFound, "trigger_event_not_found", "Trigger event not found", nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}

	var persisted struct {
		Event map[string]any `json:"event"`
	}
	if err := json.Unmarshal(eventRow.PayloadJson, &persisted); err != nil || persisted.Event == nil {
		return opError(http.StatusUnprocessableEntity, "trigger_event_payload_invalid",
			"Persisted trigger event payload is invalid", nil)
	}
	redactedEvent, _ := grammar.RedactSensitiveKeys(persisted.Event).(map[string]any)
	if redactedEvent == nil {
		redactedEvent = map[string]any{}
	}

	trimmedWorkflow := strings.TrimSpace(string(body.Workflow))
	hasDraft := trimmedWorkflow != "" && trimmedWorkflow != "null"
	var wf *domain.Workflow
	var workflowVersionID string
	if hasDraft {
		parsed, issues := domain.Parse(body.Workflow)
		if parsed == nil {
			return opError(http.StatusBadRequest, runstart.CodeValidationFailed, "Validation failed",
				map[string]any{"issues": issues})
		}
		if parsed.ID != "" && parsed.ID != workflowID {
			return opError(http.StatusBadRequest, "invalid_input", "workflow.id must match route workflow id",
				map[string]any{"field": "workflow.id"})
		}
		parsed.ID = workflowID
		if validation := workflowvalidation.Validate(parsed); !validation.Valid {
			return runStartFailure(&runstart.Rejection{
				Code: runstart.CodeValidationFailed, Message: "Validation failed", Issues: validation.Issues,
			})
		}
		wf = parsed
	} else {
		latest, latestErr := q.GetLatestWorkflowVersion(ctx, store.GetLatestWorkflowVersionParams{
			WorkflowID: workflowID, OrgID: rc.orgID,
		})
		if latestErr != nil {
			if errors.Is(latestErr, pgx.ErrNoRows) {
				return opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
			}
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		parsed, _ := domain.Parse(latest.DagJson)
		if parsed == nil {
			return opError(http.StatusUnprocessableEntity, "trigger_invalid_payload",
				"Resolved workflow failed schema validation", nil)
		}
		if validation := workflowvalidation.ValidateStored(parsed); !validation.Valid {
			return runStartFailure(&runstart.Rejection{
				Code: runstart.CodeValidationFailed, Message: "Validation failed", Issues: validation.Issues,
			})
		}
		wf = parsed
		workflowVersionID = latest.ID
	}

	// A replay is a draft test without stand-ins: it passes every start gate
	// (pause, ad-hoc policy, readiness) and runs in validation mode, seeded with
	// the historical event without altering the stored trigger_events row.
	started, err := (runstart.Service{Engine: s.engine, Pool: s.pool, NewID: s.newID}).Start(ctx, runstart.Request{
		OrgID: rc.orgID, CreatedBy: rc.userID, ServicePrincipal: servicePrincipal(rc),
		Workflow: wf, RequestedVersionID: workflowVersionID, DraftTest: &engine.DraftTest{},
		SourceTriggerEventID: eventRow.ID,
		Input: map[string]any{
			"triggeredBy":          eventRow.TriggerType,
			"triggerEventId":       eventRow.ID,
			"sourceTriggerEventId": eventRow.ID,
			"event":                redactedEvent,
		},
	})
	if errors.Is(err, engine.ErrStartSourceGone) {
		return opError(http.StatusNotFound, "trigger_event_not_found", "Trigger event not found", nil)
	}
	if err != nil {
		return runStartFailure(err)
	}
	runID := started.RunID
	s.audit.Write(ctx, s.pool, rc.authContext, "workflow.trigger_event.replayed", audit.Options{
		TargetType: "trigger_event", TargetID: eventRow.ID,
		Metadata: map[string]any{
			"workflowId":           workflowID,
			"runId":                runID,
			"replayMode":           "validation",
			"sourceTriggerEventId": eventRow.ID,
			"usingDraft":           hasDraft,
		},
	})
	return opOK(ReplayTriggerEventResponse{
		RunID:                runID,
		ReplayMode:           "validation",
		SourceTriggerEventID: eventRow.ID,
	})
}

// Less-specific two-wildcard pattern avoids ServeMux ambiguity with
// GET /v1/workflows/versions/{versionId} while preserving central authz.
const v1WorkflowSubresourcePattern = "GET /v1/workflows/{id}/{subresource}"

func (s *V1Server) mountTriggerReplayRoutes(mux *http.ServeMux) {
	// Event previews are run input, so they carry the run read gate.
	triggerEventsGate := baseRouteAuthz["GET /v1/workflows/{id}/trigger-events"]
	if s.routeAuthz == nil {
		s.routeAuthz = newRouteAuthz()
	}
	authedListV1 := s.auth(func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.listWorkflowTriggerEventsCore(r, rc, r.PathValue("id")))
	})
	mux.HandleFunc(v1WorkflowSubresourcePattern, func(w http.ResponseWriter, r *http.Request) {
		if r.PathValue("subresource") != "trigger-events" {
			http.NotFound(w, r)
			return
		}
		r.Pattern = "GET /v1/workflows/{id}/trigger-events"
		authedListV1(w, r)
	})
	s.route(mux, "GET /workflows/{id}/trigger-events", triggerEventsGate, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.listWorkflowTriggerEventsCore(r, rc, r.PathValue("id")))
	})
	s.route(mux, "POST /v1/workflows/{id}/replay-event", routeGate{auth.RoleEditor, "runs.start"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.replayWorkflowTriggerEventCore(r, rc, r.PathValue("id")))
	})
	s.route(mux, "POST /workflows/{id}/replay-event", routeGate{auth.RoleEditor, "runs.start"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.replayWorkflowTriggerEventCore(r, rc, r.PathValue("id")))
	})
}
