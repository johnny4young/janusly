// Package runstart owns the transport-neutral admission path for an external
// run start. HTTP and MCP must use this service so rollout choice, readiness,
// pause state, exact-version binding, and tenant saved-only policy cannot
// drift between operator surfaces.
package runstart

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/config"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/workflowreadiness"
	"github.com/johnny4young/janusly/internal/workflowvalidation"
)

const (
	CodeValidationFailed    = "workflows_validation_failed"
	CodeNotProductionReady  = "runs_not_production_ready"
	CodeCircuitPaused       = "workflow_circuit_breaker_paused"
	CodeWorkflowPaused      = "workflow_paused"
	CodeUpstreamDegraded    = "upstream_degraded"
	CodeVersionMismatch     = "workflow_version_mismatch"
	CodeAdhocDisabled       = "runs_adhoc_disabled"
	CodeIdempotencyMismatch = "idempotency_mismatch"
)

// ErrIdempotencyMismatch reports an idempotency key reused with a different
// workflow, version, input, or actor.
var ErrIdempotencyMismatch = errors.New("idempotency key was already used with a different request")

// Rejection is an expected policy outcome. It is safe for transports to map to
// their own error envelopes; unexpected storage/runtime failures remain plain
// errors and must not be exposed.
type Rejection struct {
	Code           string
	Message        string
	Issues         []domain.Issue
	WorkflowStatus string
	Err            error
}

func (r *Rejection) Error() string { return r.Message }
func (r *Rejection) Unwrap() error { return r.Err }

// Service carries the shared run-start dependencies.
type Service struct {
	Engine *engine.Engine
	Pool   *pgxpool.Pool
	NewID  func() string
}

// Request is the already-parsed caller intent. The service validates the
// executable document again after any rollout replacement before committing.
type Request struct {
	OrgID, CreatedBy string
	// ServicePrincipal is set when a service token started the run.
	ServicePrincipal   string
	Workflow           *domain.Workflow
	RequestedVersionID string
	// ByWorkflowID marks a start that named a saved workflow by id instead of
	// submitting an inline document, so retries after a new save still match.
	ByWorkflowID bool
	// PinVersion runs RequestedVersionID as asked even during a rollout. Only
	// an explicit saved-version start sets it; the Builder and MCP send the
	// version they hold and still take the assignment.
	PinVersion bool
	// VersionRequested marks a RequestedVersionID the caller named, not one the
	// transport resolved, so a key reused for another version is refused.
	VersionRequested bool
	Input            any
	IdempotencyKey   string
	// Rerun seeds a rerun's node rows. It pins the source run's document, so no
	// rollout may replace it.
	Rerun *engine.RerunSeed
	// DraftTest starts a validation run with stand-in step outputs. It keeps
	// every gate here, takes no rollout and never claims a version.
	DraftTest *engine.DraftTest
	// SourceTriggerEventID names the stored event a replay copies.
	SourceTriggerEventID string
}

// Result records the exact executable authority committed for the run.
type Result struct {
	RunID             string
	Workflow          *domain.Workflow
	Binding           engine.WorkflowVersionBinding
	RolloutAssignment *engine.RolloutAssignment
	Replayed          bool
}

// Start applies every external-start policy and then atomically creates the
// run skeleton. An existing org-scoped idempotency claim returns before
// mutable business policies are re-evaluated; the transport's authentication
// and permission gate has already run, and the retry performs no new write.
// For that replay shape only RunID and Replayed are authoritative. Start
// deliberately does not write an audit row: the calling transport owns
// actor/source provenance and audits the returned authority.
func (s Service) Start(ctx context.Context, request Request) (Result, error) {
	if s.Engine == nil || s.Pool == nil || request.Workflow == nil || request.OrgID == "" {
		return Result{}, fmt.Errorf("start run: invalid service input")
	}
	var reqHash, actor string
	if request.IdempotencyKey != "" {
		actor = startActor(request)
		var err error
		reqHash, err = requestHash(request, actor)
		if err != nil {
			return Result{}, fmt.Errorf("hash run idempotency request: %w", err)
		}
		original, err := store.New(s.Pool).GetStartIdempotencyRun(ctx, store.GetStartIdempotencyRunParams{
			OrgID: request.OrgID, IdempotencyKey: request.IdempotencyKey,
		})
		switch {
		case err == nil:
			if !idempotencyMatches(original.RequestHash.String, original.Actor.String, reqHash, actor) {
				return Result{}, idempotencyMismatch()
			}
			return Result{RunID: original.RunID, Replayed: true}, nil
		case errors.Is(err, pgx.ErrNoRows):
			// The engine's transactional claim remains the concurrency authority
			// when two first attempts race after this read.
		default:
			return Result{}, fmt.Errorf("read run idempotency claim: %w", err)
		}
	}
	newID := s.NewID
	if newID == nil {
		newID = uuid.NewString
	}
	wf := request.Workflow

	var rolloutAssignment *engine.RolloutAssignment
	pinned := request.PinVersion && request.RequestedVersionID != ""
	if wf.ID != "" && !pinned && request.Rerun == nil && request.DraftTest == nil {
		assignment, err := s.Engine.ResolveWorkflowRolloutAssignment(ctx, request.OrgID, wf.ID, newID())
		if err != nil {
			return Result{}, fmt.Errorf("resolve workflow rollout assignment: %w", err)
		}
		if assignment != nil {
			rolloutAssignment = assignment
			wf = assignment.Workflow
		}
	}

	validation := workflowvalidation.ValidateStored(wf)
	if !validation.Valid {
		return Result{}, &Rejection{
			Code: CodeValidationFailed, Message: "Validation failed", Issues: validation.Issues,
		}
	}
	if config.IsProduction(nil) {
		readiness, err := workflowreadiness.Evaluate(ctx, s.Pool, request.OrgID, wf)
		if err != nil {
			return Result{}, fmt.Errorf("evaluate workflow readiness: %w", err)
		}
		if readiness.Status == "fail" {
			return Result{}, &Rejection{
				Code: CodeNotProductionReady, Message: "Workflow not production-ready",
			}
		}
	}

	if wf.ID != "" {
		status, err := store.New(s.Pool).GetWorkflowBreakerStatus(ctx, store.GetWorkflowBreakerStatusParams{
			OrgID: request.OrgID, ID: wf.ID,
		})
		switch {
		case err == nil && status != "active":
			code := CodeUpstreamDegraded
			switch status {
			case "paused_circuit_breaker":
				code = CodeCircuitPaused
			case engine.WorkflowStatusPausedManual:
				code = CodeWorkflowPaused
			}
			return Result{}, &Rejection{
				Code: code, Message: "Workflow is paused — resume it before starting new runs",
				WorkflowStatus: status,
			}
		case err == nil:
		case errors.Is(err, pgx.ErrNoRows):
			// A document may carry a new caller-selected id and still be an honest
			// ad-hoc run. Version binding below decides that status.
		default:
			return Result{}, fmt.Errorf("read workflow start status: %w", err)
		}
	}

	binding := engine.WorkflowVersionBinding{}
	if rolloutAssignment != nil {
		binding = engine.WorkflowVersionBinding{VersionID: rolloutAssignment.VersionID, Bound: true}
	} else {
		var err error
		binding, err = s.Engine.ResolveWorkflowVersionBinding(
			ctx, request.OrgID, wf, request.RequestedVersionID,
		)
		if errors.Is(err, engine.ErrWorkflowVersionBindingMismatch) {
			return Result{}, &Rejection{
				Code:    CodeVersionMismatch,
				Message: "The requested workflow version does not match the submitted workflow",
			}
		}
		if err != nil {
			return Result{}, fmt.Errorf("resolve workflow version binding: %w", err)
		}
	}
	if !binding.Bound && orgconfig.LoadBool(ctx, s.Pool, request.OrgID, "runs.requireSavedWorkflow") {
		return Result{}, &Rejection{
			Code:    CodeAdhocDisabled,
			Message: "Ad-hoc workflows are disabled. Save the workflow first.",
		}
	}

	startInput := engine.StartInput{
		OrgID: request.OrgID, Workflow: wf, Input: request.Input,
		CreatedBy: request.CreatedBy, ServicePrincipal: request.ServicePrincipal,
		IdempotencyKey: request.IdempotencyKey, IdempotencyRequestHash: reqHash, IdempotencyActor: actor,
		WorkflowVersionID: binding.VersionID, Rerun: request.Rerun, SourceTriggerEventID: request.SourceTriggerEventID,
	}
	if request.DraftTest != nil {
		startInput.WorkflowVersionID, startInput.ReplayMode, startInput.DraftTest = "", "validation", request.DraftTest
	}
	if rolloutAssignment != nil {
		startInput.WorkflowRolloutID = rolloutAssignment.Rollout.ID
		startInput.WorkflowRolloutVariant = rolloutAssignment.Variant
	}
	runID, err := s.Engine.StartRun(ctx, startInput)
	if err != nil {
		if replay, ok := errors.AsType[*engine.ErrStartIdempotencyReplay](err); ok {
			if !idempotencyMatches(replay.RequestHash, replay.Actor, reqHash, actor) {
				return Result{}, idempotencyMismatch()
			}
			return Result{
				RunID: replay.RunID, Workflow: wf, Binding: binding,
				RolloutAssignment: rolloutAssignment, Replayed: true,
			}, nil
		}
		return Result{}, err
	}
	return Result{
		RunID: runID, Workflow: wf, Binding: binding,
		RolloutAssignment: rolloutAssignment,
	}, nil
}

type idempotencyFingerprint struct {
	Actor             string          `json:"actor"`
	Mode              string          `json:"mode"`
	ByWorkflowID      bool            `json:"byWorkflowId"`
	WorkflowID        string          `json:"workflowId"`
	WorkflowVersionID string          `json:"workflowVersionId,omitempty"`
	PinVersion        bool            `json:"pinVersion"`
	Workflow          json.RawMessage `json:"workflow,omitempty"`
	RerunSourceRunID  string          `json:"rerunSourceRunId,omitempty"`
	StepNodeID        string          `json:"stepNodeId,omitempty"`
	Input             json.RawMessage `json:"input"`
}

// startActor names the caller. ServicePrincipal carries a suffix of the current
// token, so a service start is named by who it acts for and survives rotation.
func startActor(request Request) string {
	if request.ServicePrincipal != "" {
		return "service:" + request.CreatedBy
	}
	if request.CreatedBy != "" {
		return "user:" + request.CreatedBy
	}
	return ""
}

func requestHash(request Request, actor string) (string, error) {
	canonicalInput, err := canonicalInputJSON(request.Input)
	if err != nil {
		return "", fmt.Errorf("canonicalize input: %w", err)
	}
	versionID := request.RequestedVersionID
	if request.ByWorkflowID && !request.PinVersion && !request.VersionRequested {
		// Unpinned workflowId starts follow the latest version, so retries after
		// a new save still match regardless of the version resolved at start.
		versionID = ""
	}
	// A rerun's seed and version and a draft test's pins are read from current
	// rows. Only what the caller sent belongs here; their routes bind the rest
	// of the body into the key.
	mode, rerunSource, stepNodeID := "start", "", ""
	switch {
	case request.Rerun != nil:
		mode, rerunSource, stepNodeID = "rerun", request.Rerun.SourceRunID, request.Rerun.NodeID
		versionID = ""
	case request.DraftTest != nil:
		mode, stepNodeID = "draft_test", request.DraftTest.StepNodeID
	}
	fp := idempotencyFingerprint{
		Actor:             actor,
		Mode:              mode,
		ByWorkflowID:      request.ByWorkflowID,
		WorkflowID:        request.Workflow.ID,
		WorkflowVersionID: versionID,
		PinVersion:        request.PinVersion,
		RerunSourceRunID:  rerunSource,
		StepNodeID:        stepNodeID,
		Input:             canonicalInput,
	}
	if !request.ByWorkflowID {
		canonicalWorkflow, err := canonicalJSON(request.Workflow)
		if err != nil {
			return "", fmt.Errorf("canonicalize workflow: %w", err)
		}
		fp.Workflow = canonicalWorkflow
	}
	raw, err := json.Marshal(fp)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(raw)
	return "v1:" + hex.EncodeToString(sum[:]), nil
}

func canonicalInputJSON(value any) ([]byte, error) {
	if value == nil {
		return []byte("{}"), nil
	}
	if raw, ok := value.(json.RawMessage); ok && len(bytes.TrimSpace(raw)) == 0 {
		return []byte("{}"), nil
	}
	encoded, err := canonicalJSON(value)
	if err != nil {
		return nil, err
	}
	if bytes.Equal(encoded, []byte("null")) {
		return []byte("{}"), nil
	}
	return encoded, nil
}

func canonicalJSON(value any) ([]byte, error) {
	raw, err := json.Marshal(value)
	if err != nil {
		return nil, err
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	var normalized any
	if err := dec.Decode(&normalized); err != nil {
		return nil, err
	}
	if err := dec.Decode(&struct{}{}); err != io.EOF {
		return nil, fmt.Errorf("unexpected trailing JSON token")
	}
	return json.Marshal(normalized)
}

// idempotencyMatches allows legacy rows with empty stored fields to replay.
func idempotencyMatches(storedHash, storedActor, currentHash, currentActor string) bool {
	if storedHash != "" && storedHash != currentHash {
		return false
	}
	if storedActor != "" && storedActor != currentActor {
		return false
	}
	return true
}

func idempotencyMismatch() error {
	return &Rejection{
		Code:    CodeIdempotencyMismatch,
		Message: ErrIdempotencyMismatch.Error(),
		Err:     ErrIdempotencyMismatch,
	}
}
