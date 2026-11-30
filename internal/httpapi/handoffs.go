package httpapi

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/authoring"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/store"
)

func init() {
	audit.RegisterRuntimeAction("handoff.created")
	audit.RegisterRuntimeAction("handoff.answered")
}

const (
	maxHandoffAnswerChars = 1000
	maxHandoffDraftName   = 80
	// One requester cannot fill the organization's inbox with questions.
	maxOpenHandoffsPerRequester = 25
)

// handoffContext is what resumes a draft: the request as it was asked, the
// answers so far and the questions still open.
type handoffContext struct {
	Prompt          string                      `json:"prompt"`
	Brief           authoring.IntentBrief       `json:"brief"`
	CurrentWorkflow map[string]any              `json:"currentWorkflow,omitempty"`
	CatalogVersion  string                      `json:"catalogVersion,omitempty"`
	Model           string                      `json:"model,omitempty"`
	ExperienceEdits []authoring.DescriptiveEdit `json:"experienceEdits,omitempty"`
	Answers         []string                    `json:"answers"`
	Questions       []string                    `json:"questions"`
}

// prompt appends the answers the way AI Studio appends inline clarifications.
func (c handoffContext) prompt() string {
	base := strings.TrimSpace(c.Prompt)
	if len(c.Answers) == 0 {
		return base
	}
	lines := make([]string, 0, len(c.Answers))
	for i, answer := range c.Answers {
		lines = append(lines, fmt.Sprintf("Clarification %d: %s", i+1, answer))
	}
	return base + "\n\n" + strings.Join(lines, "\n")
}

// digest identifies the draft context; the open questions derive from it.
func (c handoffContext) digest() (string, error) {
	c.Questions = nil
	raw, err := json.Marshal(c)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(raw)
	return hex.EncodeToString(sum[:]), nil
}

func newHandoffContext(request workflowProposalRequest, questions []string) handoffContext {
	return handoffContext{
		Prompt: request.Prompt, Brief: request.Brief, CurrentWorkflow: request.CurrentWorkflow,
		CatalogVersion: request.CatalogVersion, Model: request.Model, ExperienceEdits: request.ExperienceEdits,
		Answers: []string{}, Questions: questions,
	}
}

func (c handoffContext) request() workflowProposalRequest {
	return workflowProposalRequest{
		Prompt: c.prompt(), Brief: c.Brief, CurrentWorkflow: c.CurrentWorkflow,
		CatalogVersion: c.CatalogVersion, Model: c.Model, ExperienceEdits: c.ExperienceEdits,
	}
}

// handOffAuthoringQuestion asks a person the first open question instead of
// failing the draft. Asking again with the same context returns the same handoff.
func (s *V1Server) handOffAuthoringQuestion(r *http.Request, rc v1Request, request workflowProposalRequest, compiled authoring.BriefCompilation) opResult {
	if len(compiled.ClarifyingQuestions) == 0 {
		return briefIncomplete()
	}
	draft := newHandoffContext(request, compiled.ClarifyingQuestions)
	if raw, err := json.Marshal(draft); err != nil || bytes.Contains(raw, []byte(`\u0000`)) {
		return opError(http.StatusBadRequest, "authoring_proposal_invalid", "Invalid workflow proposal request", nil)
	}
	workflowID, draftName := s.handoffDraft(r, rc, request.CurrentWorkflow, compiled.Brief)
	var row store.Handoff
	err := s.audit.WithAuditTx(r.Context(), s.pool, rc.authContext, func(tx pgx.Tx, txAudit audit.TxAudit) error {
		var err error
		row, err = s.openHandoff(r, tx, txAudit, rc.orgID, engine.ApprovalActorID(rc.authContext), draft, workflowID, draftName, true)
		return err
	})
	switch {
	case errors.Is(err, errHandoffBusy):
		return opError(http.StatusTooManyRequests, "rate_limited", "Another request from you is opening a question; try again", nil)
	case errors.Is(err, errHandoffLimit):
		return opError(http.StatusTooManyRequests, "handoff_limit",
			"Too many questions are waiting for an answer; answer one before asking again", map[string]any{"limit": maxOpenHandoffsPerRequester})
	case err != nil:
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return opResult{status: http.StatusAccepted, data: map[string]any{"handoff": handoffView(row)}}
}

var (
	errHandoffLimit = errors.New("handoff limit reached")
	errHandoffBusy  = errors.New("handoff requester busy")
)

// openHandoff returns the open handoff for this requester and context,
// writing it when none exists.
func (s *V1Server) openHandoff(r *http.Request, tx pgx.Tx, txAudit audit.TxAudit, orgID, requester string,
	draft handoffContext, workflowID, draftName pgtype.Text, limited bool) (store.Handoff, error) {
	ctx := r.Context()
	q := store.New(tx)
	digest, err := draft.digest()
	if err != nil {
		return store.Handoff{}, err
	}
	existing, err := q.GetOpenHandoffByContext(ctx, store.GetOpenHandoffByContextParams{OrgID: orgID, RequestedBy: requester, ContextDigest: digest})
	if err == nil {
		return existing, nil
	}
	if !errors.Is(err, pgx.ErrNoRows) {
		return store.Handoff{}, err
	}
	if limited {
		// Count and insert as one step per requester; a concurrent request waits for none.
		var locked bool
		if err := tx.QueryRow(ctx, `SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))`,
			"handoffs:"+orgID+":"+requester).Scan(&locked); err != nil {
			return store.Handoff{}, err
		}
		if !locked {
			return store.Handoff{}, errHandoffBusy
		}
		open, err := q.CountOpenHandoffsByRequester(ctx, store.CountOpenHandoffsByRequesterParams{OrgID: orgID, RequestedBy: requester})
		if err != nil {
			return store.Handoff{}, err
		}
		if open >= maxOpenHandoffsPerRequester {
			return store.Handoff{}, errHandoffLimit
		}
	}
	raw, err := json.Marshal(draft)
	if err != nil {
		return store.Handoff{}, err
	}
	row, err := q.InsertHandoff(ctx, store.InsertHandoffParams{
		ID: s.newID(), OrgID: orgID, Kind: domain.HandoffAuthoringQuestion, FromActor: domain.JanuslyAIActorID,
		RequestedBy: requester, Question: truncateMemoryText(draft.Questions[0], 300), Context: raw, ContextDigest: digest,
		WorkflowID: workflowID, DraftName: draftName,
	})
	if errors.Is(err, pgx.ErrNoRows) {
		// A concurrent request opened it first.
		return q.GetOpenHandoffByContext(ctx, store.GetOpenHandoffByContextParams{OrgID: orgID, RequestedBy: requester, ContextDigest: digest})
	}
	if err != nil {
		return store.Handoff{}, err
	}
	metadata := map[string]any{"kind": row.Kind, "requestedBy": requester, "answers": len(draft.Answers)}
	if workflowID.Valid {
		metadata["workflowId"] = workflowID.String
	}
	return row, txAudit("handoff.created", audit.Options{TargetType: "handoff", TargetID: row.ID, Metadata: metadata})
}

// handoffDraft names what the question is about: the saved workflow when the
// caller is editing one, else the draft's own name or the start of its objective.
func (s *V1Server) handoffDraft(r *http.Request, rc v1Request, current map[string]any, brief authoring.IntentBrief) (pgtype.Text, pgtype.Text) {
	if id, _ := current["id"].(string); id != "" {
		if workflow, err := store.New(s.pool).GetWorkflow(r.Context(), store.GetWorkflowParams{ID: id, OrgID: rc.orgID}); err == nil {
			return pgtype.Text{String: workflow.ID, Valid: true}, draftLabel(workflow.Name)
		}
	}
	if name, _ := current["name"].(string); strings.TrimSpace(name) != "" {
		return pgtype.Text{}, draftLabel(name)
	}
	firstLine, _, _ := strings.Cut(brief.Objective, "\n")
	return pgtype.Text{}, draftLabel(firstLine)
}

func draftLabel(value string) pgtype.Text {
	return identityText(truncateMemoryText(strings.TrimSpace(value), maxHandoffDraftName))
}

func (s *V1Server) loadHandoff(r *http.Request, rc v1Request) (store.Handoff, *opResult) {
	row, err := store.New(s.pool).GetHandoff(r.Context(), store.GetHandoffParams{OrgID: rc.orgID, ID: r.PathValue("handoffId")})
	if errors.Is(err, pgx.ErrNoRows) {
		failure := opError(http.StatusNotFound, "handoff_not_found", "Handoff not found", nil)
		return row, &failure
	}
	if err != nil {
		failure := opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		return row, &failure
	}
	return row, nil
}

func (s *V1Server) getHandoffCore(r *http.Request, rc v1Request) opResult {
	row, failure := s.loadHandoff(r, rc)
	if failure != nil {
		return *failure
	}
	return opOK(map[string]any{"handoff": handoffView(row)})
}

// answerHandoffCore resumes the draft with a person's answer: a complete
// brief becomes a proposal, otherwise the next question opens as a new
// handoff. Nothing is recorded when drafting fails, so the question stays open.
func (s *V1Server) answerHandoffCore(r *http.Request, rc v1Request) opResult {
	if rc.authContext == nil || !auth.IsPersonMode(rc.authContext.Mode) || rc.userID == "" {
		return opError(http.StatusForbidden, "person_required", "Only a person can answer Janusly AI", nil)
	}
	var body struct {
		Answer string `json:"answer"`
	}
	if err := decodeBody(r, &body); err != nil {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid request body", nil)
	}
	answer := strings.TrimSpace(body.Answer)
	if answer == "" || utf8.RuneCountInString(answer) > maxHandoffAnswerChars || strings.ContainsRune(answer, 0) {
		return handoffAnswerInvalid(maxHandoffAnswerChars)
	}
	row, failure := s.loadHandoff(r, rc)
	if failure != nil {
		return *failure
	}
	if row.Status != domain.HandoffOpen {
		return handoffAlreadyAnswered()
	}
	var draft handoffContext
	if err := json.Unmarshal(row.Context, &draft); err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	draft.Answers = append(slices.Clone(draft.Answers), answer)
	request := draft.request()
	// The answer joins the prompt, so it may only use the room the prompt has left.
	if over := utf8.RuneCountInString(request.Prompt) - authoring.MaxBriefPromptChars; over > 0 {
		return handoffAnswerInvalid(max(0, utf8.RuneCountInString(answer)-over))
	}
	compiled, err := authoring.CompileBrief(authoring.CompileBriefRequest{Prompt: request.Prompt, Brief: request.Brief})
	if err != nil {
		return opError(http.StatusRequestEntityTooLarge, "ai_prompt_too_long", err.Error(), nil)
	}
	var proposal any
	if compiled.Complete {
		drafted := s.buildWorkflowProposal(r, rc, request, compiled)
		if drafted.status < 200 || drafted.status >= 300 {
			return drafted
		}
		proposal = drafted.data
	} else if len(compiled.ClarifyingQuestions) == 0 {
		return briefIncomplete()
	}
	var answered store.Handoff
	err = s.audit.WithAuditTx(r.Context(), s.pool, rc.authContext, func(tx pgx.Tx, txAudit audit.TxAudit) error {
		outcome := map[string]any{"kind": domain.HandoffOutcomeProposal, "proposal": proposal}
		metadata := map[string]any{"kind": row.Kind, "requestedBy": row.RequestedBy, "outcome": domain.HandoffOutcomeProposal}
		if proposal == nil {
			draft.Questions = compiled.ClarifyingQuestions
			next, err := s.openHandoff(r, tx, txAudit, rc.orgID, row.RequestedBy, draft, row.WorkflowID, row.DraftName, false)
			if err != nil {
				return err
			}
			outcome = map[string]any{"kind": domain.HandoffOutcomeHandoff, "handoffId": next.ID}
			metadata["outcome"], metadata["nextHandoffId"] = domain.HandoffOutcomeHandoff, next.ID
		}
		raw, err := json.Marshal(outcome)
		if err != nil {
			return err
		}
		answered, err = store.New(tx).AnswerHandoff(r.Context(), store.AnswerHandoffParams{
			OrgID: rc.orgID, ID: row.ID, AnsweredBy: pgtype.Text{String: rc.userID, Valid: true},
			Answer: pgtype.Text{String: answer, Valid: true}, Outcome: raw,
		})
		if err != nil {
			return err
		}
		return txAudit("handoff.answered", audit.Options{TargetType: "handoff", TargetID: row.ID, Metadata: metadata})
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return handoffAlreadyAnswered()
	}
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return opOK(map[string]any{"handoff": handoffView(answered)})
}

// briefIncomplete is a brief with nothing left to ask that still cannot be drafted.
func briefIncomplete() opResult {
	return opError(http.StatusUnprocessableEntity, "authoring_brief_incomplete",
		"Workflow intent requires clarification before proposal generation",
		map[string]any{"clarifyingQuestions": []string{}})
}

func handoffAnswerInvalid(limit int) opResult {
	return opError(http.StatusBadRequest, "handoff_answer_invalid", "The answer must be 1 to {{max}} characters",
		map[string]any{"max": limit})
}

func handoffAlreadyAnswered() opResult {
	return opError(http.StatusConflict, "handoff_answered", "Someone already answered this question", nil)
}

func handoffView(row store.Handoff) map[string]any {
	// Only the questions and answers are shown; the rest of the context resumes the draft.
	var draft struct {
		Questions []string `json:"questions"`
		Answers   []string `json:"answers"`
	}
	_ = json.Unmarshal(row.Context, &draft)
	if draft.Questions == nil {
		draft.Questions = []string{}
	}
	if draft.Answers == nil {
		draft.Answers = []string{}
	}
	var outcome any
	if len(row.Outcome) > 0 {
		outcome = json.RawMessage(row.Outcome)
	}
	return map[string]any{
		"id": row.ID, "kind": row.Kind, "status": row.Status, "from": row.FromActor, "requestedBy": row.RequestedBy,
		"question": row.Question, "questions": draft.Questions, "answers": draft.Answers,
		"workflowId": textOrNull(row.WorkflowID), "draftName": textOrNull(row.DraftName),
		"createdAt": timeOrNull(&row.CreatedAt),
		"answer":    textOrNull(row.Answer), "answeredBy": textOrNull(row.AnsweredBy), "answeredAt": timeOrNull(row.AnsweredAt),
		"outcome": outcome,
	}
}

func (s *V1Server) mountHandoffRoutes(mux *http.ServeMux) {
	read := routeGate{role: auth.RoleViewer, permission: "ai.write"}
	answer := routeGate{role: auth.RoleEditor, permission: "ai.write"}
	s.route(mux, "GET /handoffs/{handoffId}", read, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.getHandoffCore(r, rc))
	})
	s.route(mux, "GET /v1/handoffs/{handoffId}", read, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.getHandoffCore(r, rc))
	})
	s.route(mux, "POST /handoffs/{handoffId}/answer", answer, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.answerHandoffCore(r, rc))
	})
	s.route(mux, "POST /v1/handoffs/{handoffId}/answer", answer, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.answerHandoffCore(r, rc))
	})
}
