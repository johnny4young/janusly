// Recovery feedback loop: operators label patch suggestions
// (accept/reject + the model's raw self-rated confidence); the daily
// sweep fits per-approach calibration curves; the patch route applies valid
// tenant curves before sending suggestions to the dialog.
package httpapi

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"math"
	"net/http"
	"slices"
	"strings"
	"time"
	"unicode/utf16"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/aiconfig"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/memory"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/signature"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	feedbackTextMaxCodeUnits        = 2000
	recoveryMemoryCommentMaxRunes   = 60
	recoveryMemorySignatureMaxRunes = 120
	patchMemoryRationaleMaxRunes    = 1200
	feedbackRecordTimeout           = 5 * time.Second
	// The audit row gets its own time, so a slow store does not spend it. Both fit
	// in the shutdown grace.
	feedbackAuditTimeout = 2 * time.Second
)

var errFeedbackMemoryCommitFailed = errors.New("feedback memory commit failed")

// feedbackApproachLabels is also the closed answer list an experiment run offers.
var feedbackApproachLabels = []string{"add_retry", "raise_timeout", "swap_secret_ref", "add_approval", "fix_url", "other"}

func isFeedbackApproachLabel(value string) bool {
	return slices.Contains(feedbackApproachLabels, value)
}

func isFeedbackSuggestionMode(value string) bool {
	switch value {
	case "ai", "fallback", "playbook":
		return true
	default:
		return false
	}
}

// optionalJSON distinguishes omission from an explicit null. Zod optional
// fields accept the former and reject the latter, while encoding/json's plain
// pointers collapse both states.
type optionalJSON[T any] struct {
	Value   T
	Present bool
	Null    bool
}

func (value *optionalJSON[T]) UnmarshalJSON(raw []byte) error {
	value.Present = true
	if bytes.Equal(bytes.TrimSpace(raw), []byte("null")) {
		value.Null = true
		return nil
	}
	return json.Unmarshal(raw, &value.Value)
}

type recoveryFeedbackBody struct {
	DeadLetterID   string                `json:"deadLetterId"`
	SuggestionMode string                `json:"suggestionMode"`
	ApproachLabel  string                `json:"approachLabel"`
	Accepted       optionalJSON[bool]    `json:"accepted"`
	Comment        optionalJSON[string]  `json:"comment"`
	EvalConsent    optionalJSON[bool]    `json:"evalConsent"`
	Rationale      optionalJSON[string]  `json:"rationale"`
	RawConfidence  optionalJSON[float64] `json:"rawConfidence"`
}

func jsStringLength(value string) int {
	length := 0
	for _, r := range value {
		length += utf16.RuneLen(r)
	}
	return length
}

func validRecoveryFeedbackBody(body recoveryFeedbackBody) bool {
	if body.DeadLetterID == "" || jsStringLength(body.DeadLetterID) > 256 ||
		!isFeedbackSuggestionMode(body.SuggestionMode) || !isFeedbackApproachLabel(body.ApproachLabel) ||
		!body.Accepted.Present || body.Accepted.Null {
		return false
	}
	if body.Comment.Null || body.Rationale.Null || body.EvalConsent.Null || body.RawConfidence.Null {
		return false
	}
	if body.Comment.Present && jsStringLength(body.Comment.Value) > feedbackTextMaxCodeUnits {
		return false
	}
	if body.Rationale.Present && jsStringLength(body.Rationale.Value) > feedbackTextMaxCodeUnits {
		return false
	}
	return !body.RawConfidence.Present || (body.RawConfidence.Value >= 0 && body.RawConfidence.Value <= 100 &&
		!math.IsNaN(body.RawConfidence.Value) && !math.IsInf(body.RawConfidence.Value, 0) &&
		math.Trunc(body.RawConfidence.Value) == body.RawConfidence.Value)
}

func workflowIDFromFeedbackSnapshot(raw json.RawMessage) string {
	var snapshot struct {
		ID string `json:"id"`
	}
	if json.Unmarshal(raw, &snapshot) != nil {
		return ""
	}
	return snapshot.ID
}

func truncateMemoryText(value string, maxRunes int) string {
	count, cutoff := 0, len(value)
	for index := range value {
		if count == maxRunes-1 {
			cutoff = index
		}
		if count == maxRunes {
			return strings.TrimRight(value[:cutoff], " \t\r\n") + "…"
		}
		count++
	}
	return value
}

func composeRecoveryMemoryContent(approachLabel, comment, failureSignature string) string {
	safeSignature := truncateMemoryText(signature.ScrubSecretShapes(failureSignature), recoveryMemorySignatureMaxRunes)
	comment = strings.TrimSpace(comment)
	commentSegment := "(none)"
	if comment != "" {
		commentSegment = truncateMemoryText(signature.ScrubSecretShapes(comment), recoveryMemoryCommentMaxRunes)
	}
	return "approachLabel=" + approachLabel + " — operator accepted. Failure signature: " +
		safeSignature + ". Comment: " + commentSegment
}

func composePatchMemoryContent(approachLabel, rationale string) string {
	safe := truncateMemoryText(signature.ScrubSecretShapes(strings.TrimSpace(rationale)), patchMemoryRationaleMaxRunes)
	return "approachLabel=" + approachLabel + ". Rationale: " + safe
}

func feedbackNodeContext(raw json.RawMessage) (nodeType, toolName string) {
	var node struct {
		Type   string `json:"type"`
		Config struct {
			Tool string `json:"tool"`
		} `json:"config"`
	}
	_ = json.Unmarshal(raw, &node)
	return node.Type, node.Config.Tool
}

func feedbackFailureSignature(nodeID string, nodeJSON, errorJSON json.RawMessage) string {
	return signature.NormalizeJSON(errorJSON, failureContext(nodeID, nodeJSON)).Signature
}

func failureContext(nodeID string, nodeJSON json.RawMessage) signature.Context {
	nodeType, toolName := feedbackNodeContext(nodeJSON)
	return signature.Context{NodeID: nodeID, NodeType: nodeType, ToolName: toolName}
}

// safeFailureSignature takes a fixed label from the original error. A signature
// that quotes the error is built from scrubbed text instead, before it is cut:
// no pattern recognizes half a credential.
func safeFailureSignature(errorJSON json.RawMessage, node signature.Context) string {
	result := signature.NormalizeJSON(errorJSON, node)
	switch result.Category {
	case "http_error", "network_timeout", "ai_provider", "parse_error":
	default:
		result = signature.NormalizeJSON(scrubFailureText(errorJSON), node)
	}
	return scrubEvidenceText(strings.TrimRight(result.Signature, "…"))
}

// scrubFailureText scrubs the fields of an error that a signature or a report quotes.
func scrubFailureText(errorJSON json.RawMessage) json.RawMessage {
	var failure any
	_ = json.Unmarshal(errorJSON, &failure)
	switch typed := failure.(type) {
	case string:
		failure = scrubEvidenceText(typed)
	case map[string]any:
		for _, key := range []string{"message", "error", "code"} {
			if text, ok := typed[key].(string); ok {
				typed[key] = scrubEvidenceText(text)
			}
		}
	}
	scrubbed, _ := json.Marshal(failure)
	return scrubbed
}

// feedbackDecisionID gives a user's repeated decision the same id, so a retry
// after a lost response does not count twice.
func feedbackDecisionID(rc v1Request, body recoveryFeedbackBody) string {
	decision, _ := json.Marshal([]any{
		rc.orgID, rc.userID, body.DeadLetterID, body.SuggestionMode, body.ApproachLabel,
		body.Accepted.Value, body.EvalConsent.Value, body.RawConfidence,
		scrubEvidenceText(body.Comment.Value), scrubEvidenceText(body.Rationale.Value),
	})
	sum := sha256.Sum256(decision)
	return "feedback:" + hex.EncodeToString(sum[:])
}

func (s *V1Server) scheduleFeedbackMemory(
	rc v1Request,
	dlq store.GetDeadLetterRow,
	body recoveryFeedbackBody,
	workflowID, safeComment string,
) {
	if !body.Accepted.Value || s.feedbackMemory == nil {
		return
	}
	failureSignature := feedbackFailureSignature(dlq.NodeID, dlq.NodeJson, dlq.ErrorJson)
	recoveryContent := composeRecoveryMemoryContent(body.ApproachLabel, safeComment, failureSignature)
	patchContent := ""
	if body.Rationale.Present && body.Rationale.Value != "" {
		patchContent = composePatchMemoryContent(body.ApproachLabel, body.Rationale.Value)
	}
	s.feedbackMemory.enqueue(func(background context.Context) error {
		// Checked here so the answer does not wait. The pool logs a check that reaches
		// the task deadline; any other failed settings read means off, without a log.
		if !memory.Enabled(background, s.pool, rc.orgID) {
			return nil
		}
		failed := false
		if result := memory.Commit(background, s.pool, memory.CommitInput{
			OrgID: rc.orgID, WorkflowID: workflowID, RunID: dlq.RunID,
			Kind: "recovery_rationale", Content: recoveryContent,
			Metadata: map[string]any{
				"approachLabel": body.ApproachLabel, "accepted": true,
				"suggestionMode": body.SuggestionMode, "deadLetterId": body.DeadLetterID,
			},
		}); !result.OK {
			failed = true
		}
		if patchContent == "" {
			if failed {
				return errFeedbackMemoryCommitFailed
			}
			return nil
		}
		if result := memory.Commit(background, s.pool, memory.CommitInput{
			OrgID: rc.orgID, WorkflowID: workflowID, RunID: dlq.RunID,
			Kind: "patch_rationale", Content: patchContent,
			Metadata: map[string]any{
				"approachLabel":  body.ApproachLabel,
				"suggestionMode": body.SuggestionMode, "deadLetterId": body.DeadLetterID,
			},
		}); !result.OK {
			failed = true
		}
		if failed {
			return errFeedbackMemoryCommitFailed
		}
		return nil
	})
}

func (s *V1Server) recordFeedbackCore(r *http.Request, rc v1Request) opResult {
	_, settings := aiconfig.Resolve(r.Context(), s.pool, rc.orgID)
	if limitErr := s.limiter.Enforce(r.Context(), rc.orgID, ratelimit.Options{
		Name: "ai", Max: settings.RateLimitPerMin, Window: time.Minute,
	}); limitErr != nil {
		return opError(http.StatusTooManyRequests, "rate_limited", limitErr.Error(), nil)
	}

	var body recoveryFeedbackBody
	if err := decodeBody(r, &body); err != nil || !validRecoveryFeedbackBody(body) {
		return opError(http.StatusBadRequest, "recovery_invalid_feedback_body", "Invalid feedback body", nil)
	}

	ctx := r.Context()
	q := store.New(s.pool)
	dlq, err := q.GetDeadLetter(ctx, store.GetDeadLetterParams{ID: body.DeadLetterID, OrgID: rc.orgID})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return opError(http.StatusNotFound, "dlq_not_found", "DLQ entry not found", nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	workflowID := workflowIDFromFeedbackSnapshot(dlq.WorkflowJson)
	if workflowID == "" {
		return opError(http.StatusUnprocessableEntity, "recovery_feedback_saved_only",
			"Feedback is only recorded for saved workflows", nil)
	}

	rawConfidence := pgtype.Int4{}
	if body.RawConfidence.Present {
		rawConfidence = pgtype.Int4{Int32: int32(body.RawConfidence.Value), Valid: true}
	}
	safeComment := ""
	if body.Comment.Present && body.Comment.Value != "" {
		safeComment = signature.ScrubSecretShapes(body.Comment.Value)
	}
	evalConsent := body.EvalConsent.Present && body.EvalConsent.Value
	failureSignature := ""
	if evalConsent && body.Accepted.Value {
		failureSignature = safeFailureSignature(dlq.ErrorJson, failureContext(dlq.NodeID, dlq.NodeJson))
	}
	// A retry finds the stored row and skips the memory, so a client that leaves
	// must not stop what follows. Shutdown waits for this request within its grace.
	ctx = context.WithoutCancel(ctx)
	recordCtx, cancel := context.WithTimeout(ctx, feedbackRecordTimeout)
	defer cancel()
	recorded, err := q.RecordRecoveryFeedback(recordCtx, store.RecordRecoveryFeedbackParams{
		ID: feedbackDecisionID(rc, body), HealthID: s.newID(), OrgID: rc.orgID,
		UserID:       pgtype.Text{String: rc.userID, Valid: rc.userID != ""},
		DeadLetterID: body.DeadLetterID, WorkflowID: workflowID,
		SuggestionMode: body.SuggestionMode, ApproachLabel: body.ApproachLabel,
		Accepted: body.Accepted.Value, RawConfidence: rawConfidence,
		Comment:          pgtype.Text{String: safeComment, Valid: safeComment != ""},
		EvalConsent:      evalConsent,
		FailureSignature: pgtype.Text{String: failureSignature, Valid: failureSignature != ""},
	})
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}

	auditCtx, cancel := context.WithTimeout(ctx, feedbackAuditTimeout)
	defer cancel()
	s.audit.Write(auditCtx, s.pool, rc.authContext, "recovery.feedback", audit.Options{
		TargetType: "dead_letter", TargetID: body.DeadLetterID,
		Metadata: map[string]any{
			"approachLabel": body.ApproachLabel, "suggestionMode": body.SuggestionMode,
			"accepted": body.Accepted.Value, "evalConsent": evalConsent,
		},
	})
	if recorded {
		s.scheduleFeedbackMemory(rc, dlq, body, workflowID, safeComment)
	}
	return opOK(map[string]any{"ok": true})
}

func (s *V1Server) listCalibrationsCore(r *http.Request, rc v1Request) opResult {
	rows, err := store.New(s.pool).ListConfidenceCalibrations(r.Context(), rc.orgID)
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	items := make([]map[string]any, 0, len(rows))
	now := time.Now().UTC()
	for _, row := range rows {
		if activeCalibrationCurve(row, now) == nil {
			continue
		}
		items = append(items, map[string]any{
			"approachLabel": row.ApproachLabel,
			"acceptRate":    row.AcceptRate, "sampleSize": row.SampleSize,
			"curveSlope": row.CurveSlope, "curveIntercept": row.CurveIntercept,
			"lastComputedAt": row.LastComputedAt,
		})
	}
	return opOK(map[string]any{"calibrations": items})
}

func (s *V1Server) mountFeedbackRoutes(mux *http.ServeMux) {
	s.route(mux, "POST /recovery/feedback", routeGate{auth.RoleEditor, "recovery.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.recordFeedbackCore(r, rc))
	})
	s.route(mux, "GET /recovery/calibrations", routeGate{auth.RoleViewer, "recovery.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.listCalibrationsCore(r, rc))
	})
}
