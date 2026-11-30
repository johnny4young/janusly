// Workflow lifecycle handlers: save (with the upstream-health carrier),
// list/latest/versions reads, rollback, and circuit-breaker resume. The
// contract and dual-run suites guard the preserved wire behavior.
package httpapi

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"slices"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/actornames"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/workflowvalidation"
)

func (s *V1Server) saveWorkflow(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeVersioned(w, rc.id, s.saveCore(r, rc))
}

func (s *V1Server) saveCore(r *http.Request, rc v1Request) opResult {

	var raw json.RawMessage
	if err := decodeBody(r, &raw); err != nil {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid request body", nil)
	}
	var rawDocument map[string]json.RawMessage
	_ = json.Unmarshal(raw, &rawDocument)
	if field := unknownWorkflowSaveField(rawDocument); field != "" {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid request body",
			map[string]any{"field": field})
	}
	source := domain.VersionSourceEditor
	if sourceRaw, provided := rawDocument["source"]; provided {
		if json.Unmarshal(sourceRaw, &source) != nil || !slices.Contains(domain.VersionSaveSources, source) {
			return opError(http.StatusBadRequest, "invalid_input", "Invalid request body",
				map[string]any{"field": "source"})
		}
	}
	upstreamTagsRaw, upstreamTagsProvided := rawDocument["upstreamHealthSources"]
	if upstreamTagsProvided && bytes.Equal(bytes.TrimSpace(upstreamTagsRaw), []byte("null")) {
		return opError(http.StatusBadRequest, "invalid_input", "upstreamHealthSources must be an array", nil)
	}
	var upstreamTagValues []string
	if upstreamTagsProvided {
		if json.Unmarshal(upstreamTagsRaw, &upstreamTagValues) != nil || upstreamTagValues == nil {
			return opError(http.StatusBadRequest, "invalid_input", "upstreamHealthSources must be an array of strings", nil)
		}
	}
	upstreamTags, tagIssue := validateUpstreamTags(upstreamTagValues)
	if tagIssue != "" {
		return opError(http.StatusBadRequest, "invalid_input", tagIssue, nil)
	}
	wf, issues := domain.Parse(raw)
	if wf == nil {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid request body",
			map[string]any{"field": contractField(issues)})
	}
	// Save accepts the full platform vocabulary — a node type this backend
	// cannot execute yet is a START-time concern, not a save-time one.
	result := workflowvalidation.Validate(wf)
	var blocking []domain.Issue
	for _, issue := range result.Issues {
		if issue.Code != domain.CodeNodeTypeNotExecutable {
			blocking = append(blocking, issue)
		}
	}
	if len(blocking) > 0 {
		rejection := opError(http.StatusBadRequest, "workflows_validation_failed",
			"Validation failed", map[string]any{"issues": blocking})
		rejection.unversionedExtras = map[string]any{"issues": blocking}
		return rejection
	}

	workflowID := wf.ID
	if workflowID == "" || len(workflowID) > 256 {
		workflowID = s.newID()
	}
	name := wf.Name
	if name == "" {
		name = workflowID
	}
	wf.ID = workflowID
	wf.Name = name
	committed, rejection := s.persistWorkflowVersion(
		r.Context(), rc, wf, upstreamTags, upstreamTagsProvided, source,
	)
	if rejection != nil {
		return *rejection
	}
	s.audit.Write(r.Context(), s.pool, rc.authContext, "workflow.saved", audit.Options{
		TargetType: "workflow", TargetID: workflowID,
		Metadata: map[string]any{"version": committed.Version, "attempts": committed.Attempts, "versionSource": source},
	})
	return opOK(map[string]any{
		"workflowId": workflowID, "versionId": committed.VersionID, "version": committed.Version,
	})
}

var workflowSaveTopLevelFields = map[string]bool{
	"dslVersion": true, "id": true, "name": true, "metadata": true,
	"inputs": true, "outputs": true, "templatePolicy": true, "recovery": true,
	"ui": true, "nodes": true, "edges": true, "upstreamHealthSources": true, "source": true,
}

func unknownWorkflowSaveField(document map[string]json.RawMessage) string {
	var unknown []string
	for field := range document {
		if !workflowSaveTopLevelFields[field] {
			unknown = append(unknown, field)
		}
	}
	sort.Strings(unknown)
	if len(unknown) == 0 {
		return ""
	}
	return unknown[0]
}

type workflowSaveCommit struct {
	VersionID string
	Version   int32
	Attempts  int
}

// persistWorkflowVersion translates the shared engine operation into the HTTP
// error contract. The engine owns the transaction so API and MCP saves cannot
// drift on locking, reliability inheritance or schedule reconciliation.
func (s *V1Server) persistWorkflowVersion(
	ctx context.Context,
	rc v1Request,
	wf *domain.Workflow,
	upstreamTags json.RawMessage,
	upstreamTagsProvided bool,
	source string,
) (workflowSaveCommit, *opResult) {
	committed, err := s.engine.SaveWorkflowVersion(ctx, engine.SaveWorkflowVersionInput{
		OrgID: rc.orgID, UserID: rc.userID, Workflow: wf,
		UpstreamHealthSources: upstreamTags, UpstreamHealthSourcesProvided: upstreamTagsProvided,
		NewID: s.newID, Source: source,
	})
	switch {
	case err == nil:
		return workflowSaveCommit{
			VersionID: committed.VersionID, Version: committed.Version, Attempts: committed.Attempts,
		}, nil
	case errors.Is(err, engine.ErrWorkflowSaveNotFound):
		result := opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
		return workflowSaveCommit{}, &result
	case errors.Is(err, engine.ErrWorkflowSaveIDTaken):
		result := opError(http.StatusConflict, "workflows_save_conflict", "Workflow id is already taken", nil)
		return workflowSaveCommit{}, &result
	case errors.Is(err, engine.ErrWorkflowSaveRolloutActive):
		result := opError(http.StatusConflict, "workflow_rollout_active",
			"Finish the active workflow rollout before saving a new version", nil)
		return workflowSaveCommit{}, &result
	case errors.Is(err, engine.ErrWorkflowSaveConflict):
		result := opError(http.StatusConflict, "workflows_save_conflict",
			"Concurrent save conflict — please retry", map[string]any{"attempts": engine.WorkflowVersionWriteAttempts})
		return workflowSaveCommit{}, &result
	default:
		result := opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		return workflowSaveCommit{}, &result
	}
}

func (s *V1Server) listWorkflows(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeVersioned(w, rc.id, s.listWorkflowsCore(r, rc))
}

func (s *V1Server) listWorkflowsCore(r *http.Request, rc v1Request) opResult {
	query := r.URL.Query()
	limit := 100
	if raw := query.Get("limit"); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil && n > 0 && n <= 200 {
			limit = n
		}
	}
	beforeCreatedAt := time.Now().Add(time.Hour)
	beforeID := "￿"
	if cursor := query.Get("before"); cursor != "" {
		at, id, ok := parseEventsCursor(cursor)
		if !ok {
			return opError(http.StatusBadRequest, "invalid_input", "Invalid request body",
				map[string]any{"field": "before"})
		}
		beforeCreatedAt, beforeID = at, id
	}
	tags := make([]string, 0, 20)
	seenTags := make(map[string]struct{}, 20)
	for _, raw := range query["tag"] {
		tag := strings.TrimSpace(raw)
		if tag == "" || len(tag) > 40 {
			continue
		}
		if _, seen := seenTags[tag]; seen {
			continue
		}
		seenTags[tag] = struct{}{}
		tags = append(tags, tag)
		if len(tags) == 20 {
			break
		}
	}
	tagsJSON, _ := json.Marshal(tags)

	folder := pgtype.Text{}
	if value := strings.TrimSpace(query.Get("folder")); value != "" && len(value) <= 60 {
		folder = pgtype.Text{String: value, Valid: true}
	}
	searchPattern := pgtype.Text{}
	search, bad := parseTextSearchQuery(query.Get("q"), "q")
	if bad != nil {
		return *bad
	}
	if search != "" {
		searchPattern = pgtype.Text{String: "%" + escapeTextSearchLikePattern(search) + "%", Valid: true}
	}
	rows, err := store.New(s.pool).ListWorkflowRows(r.Context(), store.ListWorkflowRowsParams{
		OrgID: rc.orgID, PageLimit: int32(limit),
		BeforeCreatedAt: beforeCreatedAt, BeforeID: beforeID,
		Tags: tagsJSON, Folder: folder, SearchPattern: searchPattern,
	})
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	items := make([]WorkflowListItemView, 0, len(rows))
	for _, row := range rows {
		items = append(items, newWorkflowListItemView(row))
	}
	return opOK(items)
}

// versionView emits the contract's WorkflowVersion key set; columns the
// runtime does not populate surface as explicit nulls.
// versionViews resolves who saved each version with the viewer's own
// permissions, as the decision inbox does.
func (s *V1Server) versionViews(r *http.Request, rc v1Request, rows []versionRow) ([]VersionView, *opResult) {
	permissions, rejection := s.effectivePermissions(r, rc)
	if rejection != nil {
		return nil, rejection
	}
	ids := make([]string, 0, len(rows))
	for _, row := range rows {
		ids = append(ids, row.CreatedBy.String)
	}
	names, err := actornames.Load(r.Context(), store.New(s.pool), rc.orgID, permissions, ids)
	if err != nil {
		failed := opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		return nil, &failed
	}
	views := make([]VersionView, 0, len(rows))
	for _, row := range rows {
		views = append(views, newVersionView(row, names))
	}
	return views, nil
}

// requireActiveWorkflow implements the shared parent gate: missing or
// tombstoned parents read as the same workflow_not_found.
func (s *V1Server) requireActiveWorkflow(r *http.Request, rc v1Request) (string, *opResult) {
	workflowID := strings.TrimSpace(r.URL.Query().Get("workflowId"))
	if workflowID == "" || len(workflowID) > 256 {
		result := opError(http.StatusBadRequest, "invalid_input", "Invalid request body",
			map[string]any{"field": "workflowId"})
		return "", &result
	}
	if _, err := store.New(s.pool).GetWorkflow(r.Context(), store.GetWorkflowParams{
		ID: workflowID, OrgID: rc.orgID,
	}); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			result := opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
			return "", &result
		}
		result := opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		return "", &result
	}
	return workflowID, nil
}

func (s *V1Server) latestWorkflowVersion(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeVersioned(w, rc.id, s.latestWorkflowVersionCore(r, rc))
}

func (s *V1Server) latestWorkflowVersionCore(r *http.Request, rc v1Request) opResult {
	workflowID, rejection := s.requireActiveWorkflow(r, rc)
	if rejection != nil {
		return *rejection
	}
	row, err := store.New(s.pool).GetLatestWorkflowVersion(r.Context(), store.GetLatestWorkflowVersionParams{
		WorkflowID: workflowID, OrgID: rc.orgID,
	})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			// The contract's response is nullable: an active workflow with no
			// versions reads as null, not an error.
			return opOK(nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	views, rejection := s.versionViews(r, rc, []versionRow{{
		ID: row.ID, OrgID: row.OrgID, WorkflowID: row.WorkflowID, Version: row.Version,
		DagJSON: row.DagJson, CreatedBy: row.CreatedBy, CreatedAt: row.CreatedAt, Source: row.Source,
	}})
	if rejection != nil {
		return *rejection
	}
	return opOK(views[0])
}

// A workflow's history used to come back whole, every dag_json included.
// The list is now a keyset page (newest first, `beforeVersion` cursor,
// `limit` up to 200) and `version` pins one exact row.
const (
	workflowVersionsPageDefault = 50
	workflowVersionsPageMax     = 200
)

func (s *V1Server) listWorkflowVersions(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeVersioned(w, rc.id, s.listWorkflowVersionsCore(r, rc))
}

func (s *V1Server) listWorkflowVersionsCore(r *http.Request, rc v1Request) opResult {
	workflowID, rejection := s.requireActiveWorkflow(r, rc)
	if rejection != nil {
		return *rejection
	}
	params := store.ListWorkflowVersionsParams{
		WorkflowID: workflowID, OrgID: rc.orgID, PageLimit: workflowVersionsPageDefault,
	}
	query := r.URL.Query()
	if raw := query.Get("limit"); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil && n > 0 && n <= workflowVersionsPageMax {
			params.PageLimit = int32(n)
		}
	}
	if raw := query.Get("beforeVersion"); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil && n > 0 {
			params.BeforeVersion = pgtype.Int4{Int32: int32(n), Valid: true}
		}
	}
	if raw := query.Get("version"); raw != "" {
		if n, err := strconv.Atoi(raw); err == nil && n > 0 {
			params.ExactVersion = pgtype.Int4{Int32: int32(n), Valid: true}
		}
	}
	rows, err := store.New(s.pool).ListWorkflowVersions(r.Context(), params)
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	versions := make([]versionRow, 0, len(rows))
	for _, row := range rows {
		versions = append(versions, versionRow{
			ID: row.ID, OrgID: row.OrgID, WorkflowID: row.WorkflowID, Version: row.Version,
			DagJSON: row.DagJson, CreatedBy: row.CreatedBy, CreatedAt: row.CreatedAt, Source: row.Source,
		})
	}
	items, rejection := s.versionViews(r, rc, versions)
	if rejection != nil {
		return *rejection
	}
	return opOK(items)
}

// workflowVersionSnapshot reads one immutable workflow document by its exact
// version id. Recovery and authoring use this bounded endpoint instead of
// downloading every historical DAG and then guessing which one was attached
// to an incident. The active parent check keeps deleted and cross-tenant
// workflows indistinguishable from missing ones.
func (s *V1Server) workflowVersionSnapshot(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeVersioned(w, rc.id, s.workflowVersionSnapshotCore(r, rc))
}

func (s *V1Server) workflowVersionSnapshotCore(r *http.Request, rc v1Request) opResult {
	workflowID, rejection := s.requireActiveWorkflow(r, rc)
	if rejection != nil {
		return *rejection
	}
	versionID := strings.TrimSpace(r.PathValue("versionId"))
	if versionID == "" || len(versionID) > 256 {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid request body",
			map[string]any{"field": "versionId"})
	}
	row, err := store.New(s.pool).GetWorkflowVersionByID(r.Context(), store.GetWorkflowVersionByIDParams{
		ID: versionID, OrgID: rc.orgID, WorkflowID: workflowID,
	})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return opError(http.StatusNotFound, "workflow_version_not_found",
				"Workflow version not found", nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return opOK(map[string]any{
		"id": row.ID, "workflowId": row.WorkflowID,
		"version": row.Version, "dagJson": normalizedRaw(row.DagJson),
	})
}

// cancelRun ports the contract guards exactly — and note the asymmetry
// with run READS: cancel distinguishes a missing run (404) from a cross-org
// one (403), while reads keep both indistinguishable.

func (s *V1Server) rollbackCore(r *http.Request, rc v1Request) opResult {
	var body struct {
		WorkflowID      string `json:"workflowId"`
		SourceVersionID string `json:"sourceVersionId"`
	}
	if err := decodeBody(r, &body); err != nil || body.WorkflowID == "" || body.SourceVersionID == "" {
		return opError(http.StatusBadRequest, "workflows_rollback_ids_required",
			"workflowId and sourceVersionId are required", nil)
	}
	committed, rejection := s.persistWorkflowRollback(r.Context(), rc, body.WorkflowID, body.SourceVersionID)
	if rejection != nil {
		return *rejection
	}
	s.audit.Write(r.Context(), s.pool, rc.authContext, "workflow.rolled_back", audit.Options{
		TargetType: "workflow", TargetID: body.WorkflowID,
		Metadata: map[string]any{
			"sourceVersionId": body.SourceVersionID, "sourceVersion": committed.SourceVersion,
			"newVersion": committed.Version, "attempts": committed.Attempts,
		},
	})
	return opOK(map[string]any{
		"workflowId": body.WorkflowID, "versionId": committed.VersionID,
		"version": committed.Version, "sourceVersion": committed.SourceVersion,
	})
}

// persistWorkflowRollback maps the shared engine rollback onto the HTTP
// error contract.
func (s *V1Server) persistWorkflowRollback(
	ctx context.Context, rc v1Request, workflowID, sourceVersionID string,
) (engine.RollbackWorkflowResult, *opResult) {
	committed, err := s.engine.RollbackWorkflowVersion(ctx, engine.RollbackWorkflowInput{
		OrgID: rc.orgID, UserID: rc.userID, WorkflowID: workflowID,
		SourceVersionID: sourceVersionID, NewID: s.newID,
	})
	var result opResult
	switch {
	case err == nil:
		return committed, nil
	case errors.Is(err, engine.ErrWorkflowLifecycleNotFound):
		result = opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
	case errors.Is(err, engine.ErrWorkflowRollbackRolloutLive):
		result = opError(http.StatusConflict, "workflow_rollout_active",
			"Finish the active workflow rollout before creating a rollback version", nil)
	case errors.Is(err, engine.ErrRollbackSourceNotFound):
		result = opError(http.StatusNotFound, "workflows_source_version_not_found", "Source version not found", nil)
	case errors.Is(err, engine.ErrWorkflowVersionMalformed):
		result = opError(http.StatusUnprocessableEntity, "workflows_version_malformed", "Workflow version is malformed", nil)
	case errors.Is(err, engine.ErrWorkflowRollbackConflict):
		result = opError(http.StatusConflict, "workflows_rollback_conflict",
			"Concurrent rollback conflict — please retry", map[string]any{"attempts": engine.WorkflowVersionWriteAttempts})
	default:
		result = opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return engine.RollbackWorkflowResult{}, &result
}

func (s *V1Server) rollbackWorkflow(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeVersioned(w, rc.id, s.rollbackCore(r, rc))
}

// replayCore is the shared engine redrive with the contract's replay wire
// (success {ok:true}); the runtime-own redrive route reuses it with a richer
// body.

func (s *V1Server) resumeWorkflowCore(r *http.Request, rc v1Request, workflowID string) opResult {
	if workflowID == "" {
		return opError(http.StatusBadRequest, "workflows_workflow_id_required", "workflowId is required", nil)
	}
	outcome, lifted, err := s.engine.ResumeWorkflow(r.Context(), rc.orgID, workflowID, rc.authContext)
	if err != nil {
		var notResumable *engine.ErrWorkflowNotResumable
		switch {
		case errors.Is(err, engine.ErrWorkflowNotFoundForResume):
			return opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
		case errors.Is(err, engine.ErrBreakerResumeNeedsPerson):
			return opError(http.StatusForbidden, "workflow_circuit_breaker_resume_requires_person",
				"Only a person can resume a workflow its circuit breaker paused", nil)
		case errors.As(err, &notResumable) && notResumable.Status == "paused_upstream_degraded":
			return opError(http.StatusConflict, "upstream_degraded",
				"An upstream this workflow depends on is degraded; it resumes when the upstream recovers",
				map[string]any{"status": notResumable.Status})
		case errors.As(err, &notResumable):
			return opError(http.StatusConflict, "workflow_not_circuit_breaker_paused",
				"Workflow pause clears on its own (status: "+notResumable.Status+")",
				map[string]any{"status": notResumable.Status})
		default:
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
	}
	if lifted == engine.WorkflowStatusPausedManual {
		s.audit.Write(r.Context(), s.pool, rc.authContext, "workflow.resumed", audit.Options{
			TargetType: "workflow", TargetID: workflowID,
		})
	}
	if outcome.Backfilled > 0 || outcome.Failed > 0 {
		s.audit.Write(r.Context(), s.pool, rc.authContext, "workflow.trigger_backfill", audit.Options{
			TargetType: "workflow", TargetID: workflowID,
			Metadata: map[string]any{
				"backfilled": outcome.Backfilled, "failed": outcome.Failed, "remaining": outcome.Remaining,
			},
		})
	}
	return opOK(map[string]any{
		"ok": true, "workflowId": workflowID, "status": "active",
		"backfilled": outcome.Backfilled, "failed": outcome.Failed, "remaining": outcome.Remaining,
	})
}

func (s *V1Server) pauseWorkflowCore(r *http.Request, rc v1Request, workflowID string) opResult {
	if workflowID == "" {
		return opError(http.StatusBadRequest, "workflows_workflow_id_required", "workflowId is required", nil)
	}
	body, rejection := decodeJSONRecord(r)
	if rejection != nil {
		return *rejection
	}
	reason, _ := body["reason"].(string)
	if raw, present := body["reason"]; present && raw != nil {
		if _, isString := raw.(string); !isString {
			return opError(http.StatusBadRequest, "workflows_pause_reason_invalid", "reason must be a string", nil)
		}
	}
	if len([]rune(reason)) > engine.MaxPauseReasonRunes {
		return opError(http.StatusBadRequest, "workflows_pause_reason_invalid", "reason must be at most 500 characters", nil)
	}
	pause, err := s.engine.PauseWorkflow(r.Context(), rc.orgID, workflowID, reason)
	switch {
	case err == nil:
	case errors.Is(err, engine.ErrWorkflowLifecycleNotFound):
		return opError(http.StatusNotFound, "workflow_not_found", "Workflow not found", nil)
	default:
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	changed := pause.Previous != pause.Status
	if changed {
		s.audit.Write(r.Context(), s.pool, rc.authContext, "workflow.paused", audit.Options{
			TargetType: "workflow", TargetID: workflowID,
			Metadata: map[string]any{"previousStatus": pause.Previous, "hasReason": pause.Reason != ""},
		})
	}
	return opOK(map[string]any{
		"ok": true, "workflowId": workflowID, "status": pause.Status, "changed": changed,
	})
}

// validateUpstreamTags bounds the workflow-level upstream subscription
// list (≤50 names, each 1..80 chars); nil in → nil out (column NULL).
func validateUpstreamTags(tags []string) (json.RawMessage, string) {
	if tags == nil {
		return nil, ""
	}
	if len(tags) > 50 {
		return nil, "upstreamHealthSources allows at most 50 names"
	}
	normalized := make([]string, len(tags))
	for index, tag := range tags {
		trimmed := strings.TrimSpace(tag)
		if trimmed == "" || len(trimmed) > 80 {
			return nil, "upstreamHealthSources entries must be 1..80 characters"
		}
		normalized[index] = trimmed
	}
	serialized, err := json.Marshal(normalized)
	if err != nil {
		return nil, "upstreamHealthSources not serializable"
	}
	return serialized, ""
}
