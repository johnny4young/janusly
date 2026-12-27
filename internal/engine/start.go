// Package engine implements the durable execution core. Its founding
// invariant, inherited from the contract backend: starting a run persists
// the run row, every node row and the run.started event in ONE transaction,
// so a partially-started run can never escape to a worker.
package engine

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"math/rand/v2"
	"strings"
	"sync"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/config"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/tools"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/trace"

	"github.com/johnny4young/janusly/internal/observability"
)

// Engine owns run lifecycle operations over the shared schema.
type Engine struct {
	persistence grammar.Persister
	audit       audit.Writer
	dbPools     *tools.DBPools
	limiter     *ratelimit.Limiter
	reaper      config.Reaper
	pool        *pgxpool.Pool
	newID       func() string
	// wrapTx lets tests interpose on the transaction's statements to prove
	// atomicity; production keeps the identity wrapper.
	wrapTx func(store.DBTX) store.DBTX
	// now and randFloat are seams for deterministic retry-scheduling tests.
	now       func() time.Time
	randFloat func() float64
	// inFlight tracks active node executions so run cancellation can abort them
	// cooperatively on this replica or via LISTEN janusly_run_cancel.
	inFlightMu     sync.Mutex
	inFlight       map[string]map[uint64]context.CancelCauseFunc
	inFlightNextID uint64
	// Test seams for fast deadline/heartbeat integration tests; zero uses defaults.
	nodeHeartbeatInterval time.Duration
	nodeExecutionDeadline time.Duration
	claimCommitGrace      time.Duration
	onCancelListenReady   func()
}

// Option supplies immutable process settings when an engine is constructed.
type Option func(*Engine)

// WithPersistence copies the validated process policy into engine and audit writes.
func WithPersistence(policy grammar.Persister) Option {
	return func(e *Engine) { e.persistence = policy; e.audit = audit.NewWriter(policy) }
}

// WithReaper installs the process settings validated by config.Load. The value
// is copied; later environment changes cannot alter a running engine or drill.
func WithReaper(settings config.Reaper) Option {
	return func(e *Engine) { e.reaper = settings }
}

// WithDBPools shares the runtime-owned pool budget. The caller must close it
// after all engines and request handlers stop producing tool work.
func WithDBPools(pools *tools.DBPools) Option {
	return func(e *Engine) { e.dbPools = pools }
}

// WithRateLimiter shares the process-wide tracked rate limiter so engine and
// worker rate-limit failures surface in /health and degradation telemetry.
func WithRateLimiter(limiter *ratelimit.Limiter) Option {
	return func(e *Engine) { e.limiter = limiter }
}

// newEventID returns UUIDv7 ids, which ascend in generation order. Run events
// sort by (created_at, id) at millisecond precision, so a random id could put
// a step's same-millisecond events out of sequence.
func newEventID() string { return uuid.Must(uuid.NewV7()).String() }

// New builds an Engine over the given pool.
func New(pool *pgxpool.Pool, options ...Option) *Engine {
	e := &Engine{
		reaper:    config.DefaultReaper(),
		pool:      pool,
		newID:     uuid.NewString,
		wrapTx:    func(tx store.DBTX) store.DBTX { return tx },
		now:       time.Now,
		randFloat: rand.Float64,
	}
	for _, option := range options {
		option(e)
	}
	if e.limiter == nil && pool != nil {
		limiter := ratelimit.New(pool, ratelimit.Hooks{})
		limiter.SetNow(func() time.Time { return e.now() })
		e.limiter = limiter
	}
	return e
}

func (e *Engine) rateLimiter() *ratelimit.Limiter {
	if e.limiter != nil {
		return e.limiter
	}
	limiter := ratelimit.New(e.pool, ratelimit.Hooks{})
	limiter.SetNow(func() time.Time { return e.now() })
	return limiter
}

// InputValidationError reports a run-start payload that does not satisfy the
// workflow's declared inputs. The errors list is wire contract: the API
// returns it verbatim, matching the contract's 400 body.
type InputValidationError struct {
	Errors []string
}

func (e *InputValidationError) Error() string {
	return "Workflow input validation failed: " + strings.Join(e.Errors, "; ")
}

// StartInput carries everything one run start needs.
type StartInput struct {
	OrgID string
	// Workflow is the validated document to execute.
	Workflow *domain.Workflow
	// WorkflowVersionID pins a verified immutable version identity. An empty
	// value is an honest ad-hoc execution and falls back to the generated run
	// id; a workflow id must never masquerade as a version-row id.
	WorkflowVersionID string
	// Input is the caller's payload; nil means none was supplied.
	Input     any
	CreatedBy string
	// StartedBy is who run.started credits when the caller is not CreatedBy,
	// such as the service token behind a trigger ingest.
	StartedBy string
	// ServicePrincipal names the service token that started the run; such a
	// run has no person behind it for tool-approval purposes.
	ServicePrincipal string
	// ReplayMode marks a validation replay ("validation"): write-side
	// skips apply and the ai node never dials the SDK. Empty = production.
	ReplayMode string
	// TriggerEventID, when set, CAS-claims that trigger_events row inside
	// the start transaction: "event claimed" and "run exists" commit or
	// roll back together, so a concurrent relay retry can never spawn a
	// second run for the same inbound event.
	TriggerEventID string
	// IdempotencyKey, when set, claims (org, key) inside the start
	// transaction; a duplicate aborts the new run and the caller returns
	// the original via ErrStartIdempotencyReplay.
	IdempotencyKey         string
	IdempotencyRequestHash string
	IdempotencyActor       string
	// Parent lineage: ParentLinkKind "replay" marks TRACE-ONLY lineage (a
	// continuation/validation run points at the run it replays); depth and
	// terminal delivery follow only executable ("subworkflow") edges.
	ParentRunID    string
	ParentNodeID   string
	ParentLinkKind string
	// ParentCheckpoint, when set, commits the parent subworkflow node's
	// exact running→waiting checkpoint plus both parent events INSIDE this
	// start transaction — the child's roots become claimable only together
	// with the parent's pause.
	ParentCheckpoint *ParentCheckpoint
	// Rollout assignment captured AT START — the durable deployment choice
	// (variant + rollout id) rides the run row and the run.started event so
	// outcome receipts and audits read the frozen assignment, never a
	// mutable rollout row.
	WorkflowRolloutID      string
	WorkflowRolloutVariant string
	// TraceID, when set, carries the parent chain's correlation id
	// (subworkflow starts). Empty = a fresh id is stamped, so every root
	// run gets one up front — the contract start-run posture.
	TraceID string
	// SourceTriggerEventID names the stored event a validation replay copies.
	// It must still exist when the run starts, and it is not claimed.
	SourceTriggerEventID string
	// Rerun, when set, queues only its node, seeds the rest and links the source.
	Rerun *RerunSeed
	// DraftTest carries a validation run's pinned and mocked step outputs.
	DraftTest *DraftTest
}

// ErrStartIdempotencyReplay reports a duplicate Idempotency-Key: the
// original run id and stored fingerprint ride the error for callers to verify.
type ErrStartIdempotencyReplay struct {
	RunID       string
	RequestHash string
	Actor       string
}

func (e *ErrStartIdempotencyReplay) Error() string {
	return "idempotency key already used by run " + e.RunID
}

// TriggerEventStartConflictError reports a trigger-event start claim that
// lost the CAS: another start already consumed the event. Callers treat it
// as a duplicate delivery, not a failure.
type TriggerEventStartConflictError struct{}

func (e *TriggerEventStartConflictError) Error() string {
	return "trigger event was already claimed by another run start"
}

// ErrStartSourceGone reports that retention removed the run or the event that a
// new run was about to start from.
var ErrStartSourceGone = errors.New("the source run or event no longer exists")

// lockSourceRun keeps the source, and with it the files its new run shows, until
// the start commits. A caller that also takes the source's completion lock takes
// that one first.
func lockSourceRun(ctx context.Context, q *store.Queries, orgID, runID string) (status string, err error) {
	status, err = q.LockSourceRun(ctx, store.LockSourceRunParams{ID: runID, OrgID: orgID})
	if errors.Is(err, pgx.ErrNoRows) {
		return "", ErrStartSourceGone
	}
	if err != nil {
		return "", fmt.Errorf("lock source run: %w", err)
	}
	return status, nil
}

// StartRun resolves declared defaults, validates the payload, and commits
// the whole run skeleton atomically: run row, node rows (roots queued with
// their first attempt, the rest pending) and the run.started event. The
// worker wake-up NOTIFY rides the same transaction, so it fires only if the
// commit does.
func (e *Engine) StartRun(ctx context.Context, in StartInput) (string, error) {
	input := in.Input
	if input == nil {
		input = map[string]any{}
	}
	if in.Workflow.Inputs != nil {
		input = domain.ApplyInputDefaults(in.Workflow.Inputs, input)
		if errs := domain.ValidateInputValue(in.Workflow.Inputs, input, "$"); len(errs) > 0 {
			return "", &InputValidationError{Errors: errs}
		}
	}

	runID := e.newID()
	versionID := in.WorkflowVersionID
	if versionID == "" {
		versionID = runID
	}

	// The persisted input records the configuration the run actually used:
	// the snapshot plus the RESOLVED payload, so later readers see effective
	// values even after the workflow's defaults change. The snapshot is the
	// contract's workflow ENTITY shape — the doc enriched with orgId /
	// createdBy / metadata / input — pinned by the dual-run comparator.
	workflowSnapshot := map[string]any{}
	if raw, err := json.Marshal(in.Workflow); err == nil {
		_ = json.Unmarshal(raw, &workflowSnapshot)
	}
	orgIDForSnapshot := in.OrgID
	if orgIDForSnapshot == "" {
		orgIDForSnapshot = "default"
	}
	workflowSnapshot["orgId"] = orgIDForSnapshot
	if in.CreatedBy != "" {
		workflowSnapshot["createdBy"] = in.CreatedBy
	} else {
		workflowSnapshot["createdBy"] = nil
	}
	workflowSnapshot["input"] = input
	if _, present := workflowSnapshot["metadata"]; !present {
		workflowSnapshot["metadata"] = map[string]any{"tags": []any{}}
	}
	envelope := map[string]any{"workflow": workflowSnapshot, "input": input}
	if in.DraftTest != nil {
		envelope["draftTest"] = in.DraftTest
	}
	inputJSON, err := json.Marshal(envelope)
	if err != nil {
		return "", fmt.Errorf("marshal run input: %w", err)
	}

	roots := map[string]bool{}
	for _, node := range in.Workflow.Nodes {
		roots[node.ID] = true
	}
	for _, edge := range in.Workflow.Edges {
		delete(roots, edge.To)
	}
	if in.Rerun != nil {
		roots = map[string]bool{in.Rerun.NodeID: true}
		in.ParentRunID, in.ParentNodeID, in.ParentLinkKind = in.Rerun.SourceRunID, in.Rerun.NodeID, RerunLinkKind
	}
	stepScope := draftStepScope(in)
	if stepScope != nil {
		maps.DeleteFunc(roots, func(id string, _ bool) bool { return !stepScope[id] })
	}

	// Root span per run: a no-op without a registered provider.
	ctx, startSpan := observability.Tracer().Start(ctx, "run.start",
		trace.WithAttributes(
			attribute.String("janusly.run_id", runID),
			attribute.String("janusly.org_id", in.OrgID),
			attribute.String("janusly.workflow_version_id", versionID),
		))
	defer startSpan.End()

	tx, err := e.pool.Begin(ctx)
	if err != nil {
		return "", fmt.Errorf("begin: %w", err)
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(e.wrapTx(tx))

	if in.Rerun != nil {
		// Redrive takes this lock before it looks for a rerun, so one of the two
		// always sees the other and a failed write cannot run from both.
		if err := q.AcquireRunCompletionLock(ctx, in.Rerun.SourceRunID); err != nil {
			return "", fmt.Errorf("lock rerun source: %w", err)
		}
		sourceStatus, err := lockSourceRun(ctx, q, in.OrgID, in.Rerun.SourceRunID)
		if err != nil {
			return "", err
		}
		switch sourceStatus {
		case "succeeded", "failed", "cancelled", "timed_out":
		default:
			return "", ErrRerunSourceOpen
		}
		// A redrive that settled again leaves the run terminal but the plan stale.
		selected, err := q.GetRunNode(ctx, store.GetRunNodeParams{RunID: in.Rerun.SourceRunID, NodeID: in.Rerun.NodeID})
		if err != nil {
			return "", fmt.Errorf("read rerun step: %w", err)
		}
		if rerunRowMoved(in.Rerun, selected) {
			return "", ErrRerunSourceOpen
		}
	}

	if in.SourceTriggerEventID != "" {
		_, err := q.LockSourceTriggerEvent(ctx, store.LockSourceTriggerEventParams{ID: in.SourceTriggerEventID, OrgID: in.OrgID})
		if errors.Is(err, pgx.ErrNoRows) {
			return "", ErrStartSourceGone
		}
		if err != nil {
			return "", fmt.Errorf("lock source event: %w", err)
		}
	}

	evidenceLevel, triggerKind := "static", runTriggerKind(in.Input)
	if in.DraftTest != nil {
		// A draft test proves nothing and never reads as a schedule or webhook fire.
		evidenceLevel, triggerKind = DraftTestEvidence, pgtype.Text{}
	}
	traceID := in.TraceID
	if traceID == "" {
		traceID = uuid.NewString()
	}
	if err := q.InsertRun(ctx, store.InsertRunParams{
		ID: runID, OrgID: in.OrgID, WorkflowVersionID: versionID,
		Status: "running", InputJson: inputJSON,
		CreatedBy:  pgtype.Text{String: in.CreatedBy, Valid: in.CreatedBy != ""},
		ReplayMode: pgtype.Text{String: in.ReplayMode, Valid: in.ReplayMode != ""},
		// A validation replay carries its evidence level from birth: the
		// sandbox produced STATIC evidence (write sides skipped), and the
		// contract ladder reads this to decide what the run may prove.
		ValidationEvidenceLevel: pgtype.Text{String: evidenceLevel, Valid: in.ReplayMode == "validation"},
		ParentRunID:             pgtype.Text{String: in.ParentRunID, Valid: in.ParentRunID != ""},
		ParentNodeID:            pgtype.Text{String: in.ParentNodeID, Valid: in.ParentNodeID != ""},
		ParentLinkKind:          pgtype.Text{String: in.ParentLinkKind, Valid: in.ParentLinkKind != ""},
		WorkflowRolloutID:       pgtype.Text{String: in.WorkflowRolloutID, Valid: in.WorkflowRolloutID != ""},
		WorkflowRolloutVariant:  pgtype.Text{String: in.WorkflowRolloutVariant, Valid: in.WorkflowRolloutVariant != ""},
		TraceID:                 pgtype.Text{String: traceID, Valid: true},
		WorkflowID:              runWorkflowID(in.Workflow, versionID),
		TriggerKind:             triggerKind,
	}); err != nil {
		return "", fmt.Errorf("insert run: %w", err)
	}
	if err := recordRunActor(ctx, q, runID, "", "service", in.ServicePrincipal); err != nil {
		return "", err
	}

	if in.IdempotencyKey != "" {
		claimed, err := q.ClaimStartIdempotencyKey(ctx, store.ClaimStartIdempotencyKeyParams{
			OrgID:          in.OrgID,
			IdempotencyKey: in.IdempotencyKey,
			RunID:          runID,
			RequestHash:    pgtype.Text{String: in.IdempotencyRequestHash, Valid: in.IdempotencyRequestHash != ""},
			Actor:          pgtype.Text{String: in.IdempotencyActor, Valid: in.IdempotencyActor != ""},
		})
		if err != nil {
			return "", fmt.Errorf("claim idempotency key: %w", err)
		}
		if claimed == 0 {
			original, err := store.New(e.pool).GetStartIdempotencyRun(ctx, store.GetStartIdempotencyRunParams{
				OrgID: in.OrgID, IdempotencyKey: in.IdempotencyKey,
			})
			if err != nil {
				return "", fmt.Errorf("read idempotent run: %w", err)
			}
			return "", &ErrStartIdempotencyReplay{
				RunID:       original.RunID,
				RequestHash: original.RequestHash.String,
				Actor:       original.Actor.String,
			}
		}
	}

	if in.TriggerEventID != "" {
		claimed, err := q.ClaimTriggerEventStart(ctx, store.ClaimTriggerEventStartParams{
			OrgID: in.OrgID, ID: in.TriggerEventID,
			RunID: pgtype.Text{String: runID, Valid: true},
		})
		if err != nil {
			return "", fmt.Errorf("claim trigger event: %w", err)
		}
		if claimed == 0 {
			return "", &TriggerEventStartConflictError{}
		}
	}

	// One COPY for every node row: a start used to cost one round trip per
	// node.
	nodeRows := make([]store.InsertRunNodesParams, 0, len(in.Workflow.Nodes))
	for _, node := range in.Workflow.Nodes {
		row := store.InsertRunNodesParams{
			ID: e.newID(), RunID: runID, OrgID: in.OrgID, NodeID: node.ID,
			Status: "pending", Attempts: pgtype.Int4{Int32: 0, Valid: true},
			StateJson: json.RawMessage(`{}`),
		}
		if roots[node.ID] {
			row.Status, row.Attempts = "queued", pgtype.Int4{Int32: 1, Valid: true}
		} else if stepScope != nil && !stepScope[node.ID] {
			row.Status, row.StateJson = "skipped", json.RawMessage(`{"skipped":{"reason":"outside_draft_step"}}`)
		} else if in.Rerun != nil {
			if seed, ok := in.Rerun.Nodes[node.ID]; ok {
				row.Status, row.StateJson = seed.Status, seed.State
			}
		}
		nodeRows = append(nodeRows, row)
	}
	if err := insertRunNodeRows(ctx, q, nodeRows); err != nil {
		return "", err
	}

	startedFields := map[string]string{"workflowVersionId": versionID}
	if in.WorkflowRolloutID != "" {
		startedFields["workflowRolloutId"] = in.WorkflowRolloutID
		startedFields["workflowRolloutVariant"] = in.WorkflowRolloutVariant
	}
	if in.Rerun != nil {
		startedFields["sourceRunId"], startedFields["rerunNodeId"] = in.Rerun.SourceRunID, in.Rerun.NodeID
	}
	if in.DraftTest != nil {
		startedFields["draftTest"] = "true"
	}
	startedPayload, _ := json.Marshal(startedFields)
	startedAt := e.eventNow()
	// The contract's initial publication appends node.queued per root
	// (event-granularity consistency). Millisecond offsets keep the
	// (created_at, id) keyset from ever ordering a queued event before
	// run.started or shuffling roots between reads. All of it lands in one
	// COPY, like the completion path's event buffer.
	eventRows := []store.InsertRunEventsParams{{
		ID: newEventID(), RunID: runID, Type: "run.started", Payload: startedPayload,
		CreatedAt: &startedAt, Actor: domain.RunEventActorID(cmp.Or(in.StartedBy, in.ServicePrincipal, in.CreatedBy)),
	}}
	rootIndex := 0
	for _, node := range in.Workflow.Nodes {
		if !roots[node.ID] {
			continue
		}
		rootIndex++
		queuedAt := startedAt.Add(time.Duration(rootIndex) * time.Millisecond)
		eventRows = append(eventRows, store.InsertRunEventsParams{
			ID: newEventID(), RunID: runID,
			NodeID: pgtype.Text{String: node.ID, Valid: true},
			Type:   "node.queued", Payload: json.RawMessage(`{}`),
			CreatedAt: &queuedAt, Actor: domain.EngineActorID,
		})
	}
	if inserted, err := q.InsertRunEvents(ctx, eventRows); err != nil {
		return "", fmt.Errorf("insert start events: %w", err)
	} else if inserted != int64(len(eventRows)) {
		return "", fmt.Errorf("insert start events: %d of %d rows landed", inserted, len(eventRows))
	}

	if in.ParentCheckpoint != nil {
		if err := e.commitParentCheckpoint(ctx, q, in.ParentCheckpoint, runID); err != nil {
			return "", err
		}
	}

	if err := q.NotifyWake(ctx, store.NotifyWakeParams{RunID: runID, Ready: int32(max(len(roots), 1))}); err != nil {
		return "", fmt.Errorf("notify wake: %w", err)
	}
	if err := q.NotifyRunEvents(ctx, runID); err != nil {
		return "", fmt.Errorf("notify run events: %w", err)
	}
	if err := tx.Commit(ctx); err != nil {
		return "", fmt.Errorf("commit: %w", err)
	}
	return runID, nil
}

// insertRunNodeRows lands a seeded run's node rows in one COPY. Queued rows
// carry the publication stamp InsertRunNode computes in SQL (repair-after =
// now, generation 1) so the claim path sees them exactly as before.
func insertRunNodeRows(ctx context.Context, q *store.Queries, rows []store.InsertRunNodesParams) error {
	publishedAt := time.Now().UTC()
	for i := range rows {
		if rows[i].Status == "queued" {
			rows[i].QueuePublicationRepairAfter, rows[i].QueuePublicationGeneration = &publishedAt, 1
		}
	}
	inserted, err := q.InsertRunNodes(ctx, rows)
	if err != nil {
		return fmt.Errorf("insert run nodes: %w", err)
	}
	if inserted != int64(len(rows)) {
		return fmt.Errorf("insert run nodes: %d of %d rows landed", inserted, len(rows))
	}
	return nil
}

// runWorkflowID is the identity the run list filters and groups by: the
// saved workflow's id, or the run's own version identity for an ad-hoc
// document (mirrors the former input_json fallback).
func runWorkflowID(wf *domain.Workflow, versionID string) pgtype.Text {
	if wf != nil && wf.ID != "" {
		return pgtype.Text{String: wf.ID, Valid: true}
	}
	return pgtype.Text{String: versionID, Valid: versionID != ""}
}

// runTriggerKind lifts the start input's triggeredBy marker (scheduler,
// webhook, …) into a column so history queries stop reading input_json.
func runTriggerKind(input any) pgtype.Text {
	fields, _ := input.(map[string]any)
	kind, _ := fields["triggeredBy"].(string)
	return pgtype.Text{String: kind, Valid: kind != ""}
}
