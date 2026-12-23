// Webhook trigger ingestion. The contract route
// POST /triggers/webhook/ingest resolves one unique active workflow across
// the organization by endpoint key. The earlier runtime-specific
// POST /v1/webhooks/{workflowId} stays as a compatibility route, but both
// enter the same normalized payload validation, trigger_events replay anchor
// persisted BEFORE the run, (org, dedupe_key) idempotency, buffer-on-pause
// posture (202: the event is accepted, its run deferred), and start-claim CAS
// inside the run-start transaction.
//
// ingestTriggerEventCore is the shared durable pipeline: the authenticated
// webhook route and the provider-signed PagerDuty callback (pagerduty.go)
// both feed it after their own transport validation — one anchor/dedupe/
// storm-guard/buffer/start path, never two.
package httpapi

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/workflowvalidation"
)

func init() { audit.RegisterRuntimeAction("trigger.deduplicated") }

// webhookIngestMaxBytes mirrors the contract's trigger-ingest JSON cap.
const webhookIngestMaxBytes = 1 << 20

type webhookIngestBody struct {
	EndpointKey string         `json:"endpointKey"`
	EventID     string         `json:"eventId"`
	EventType   string         `json:"eventType"`
	Payload     map[string]any `json:"payload"`
	ReceivedAt  string         `json:"receivedAt"`
}

// triggerIngestRequest parameterizes the shared durable pipeline.
type triggerIngestRequest struct {
	orgID        string
	authContext  *auth.Context
	createdBy    string
	workflowID   string
	triggerType  string
	eventPayload map[string]any
	// dedupeKey "" means NO idempotency key: every delivery persists a new
	// event (the upstream is the de-dup point — the contract's mcp case).
	dedupeKey string
	// eventID overrides the generated trigger-event id — the email seam
	// derives it BEFORE insert so attachment object keys line up with the
	// persisted row.
	eventID string
	// noMatch is the caller's opaque miss result — unknown, cross-org, and
	// tombstoned workflows answer it identically so a caller learns nothing
	// about what exists outside its scope.
	noMatch opResult
	// matchNode selects the trigger node in a workflow snapshot; the
	// pipeline re-runs it against the rollout-assigned version so mutable
	// deployment state never redirects an event to a version that cannot
	// serve it.
	matchNode func(wf *domain.Workflow, noMatch opResult) (string, opResult)
	// acceptEvent, when set, filters a first delivery against the snapshot
	// that will serve it (the rollout-assigned one when a rollout is live);
	// a non-zero result answers the delivery without persisting it.
	acceptEvent func(effective *domain.Workflow, nodeID string) opResult
}

func (s *V1Server) ingestWebhook(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeVersioned(w, rc.id, s.webhookIngestCore(r, rc, r.PathValue("workflowId")))
}

func (s *V1Server) ingestWebhookBySelector(w http.ResponseWriter, r *http.Request, rc v1Request) {
	writeUnversioned(w, s.webhookSelectorIngestCore(r, rc))
}

func (s *V1Server) webhookSelectorIngestCore(r *http.Request, rc v1Request) opResult {
	body, invalid := decodeWebhookIngestBody(r)
	if invalid.status != 0 {
		return invalid
	}
	if invalid = validateWebhookIngestBody(body); invalid.status != 0 {
		return invalid
	}
	endpointKey := strings.TrimSpace(body.EndpointKey)
	resolved, ambiguous, err := resolveUniqueTriggerNode(
		r.Context(), store.New(s.pool), rc.orgID, "webhook_received",
		func(config map[string]any) bool {
			if domain.ValidateWebhookReceivedConfig(config) != nil {
				return false
			}
			if provider, _ := domain.ResolveWebhookProvider(config); provider != "" {
				return false
			}
			configured, configErr := domain.ResolveWebhookEndpointKey(config)
			return configErr == nil && strings.EqualFold(configured, endpointKey)
		},
	)
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	if ambiguous {
		return opError(http.StatusConflict, "trigger_selector_ambiguous",
			"Multiple active workflows use this webhook endpoint key", nil)
	}
	if resolved == nil {
		return opError(http.StatusNotFound, "trigger_no_matching_node",
			"No webhook_received trigger matches this endpoint key", nil)
	}
	return s.webhookIngestBodyCore(r.Context(), rc, resolved.workflowID, body)
}

func (s *V1Server) webhookIngestCore(r *http.Request, rc v1Request, workflowID string) opResult {
	body, invalid := decodeWebhookIngestBody(r)
	if invalid.status != 0 {
		return invalid
	}
	return s.webhookIngestBodyCore(r.Context(), rc, workflowID, body)
}

func decodeWebhookIngestBody(r *http.Request) (webhookIngestBody, opResult) {
	var body webhookIngestBody
	if err := decodeBodyBounded(r, &body, webhookIngestMaxBytes); err != nil {
		return webhookIngestBody{}, opError(http.StatusBadRequest, "trigger_invalid_payload", "Invalid webhook payload", nil)
	}
	return body, opResult{}
}

func (s *V1Server) webhookIngestBodyCore(
	ctx context.Context, rc v1Request, workflowID string, body webhookIngestBody,
) opResult {
	if invalid := validateWebhookIngestBody(body); invalid.status != 0 {
		return invalid
	}
	endpointKey := strings.TrimSpace(body.EndpointKey)
	eventID := strings.TrimSpace(body.EventID)
	eventType := strings.TrimSpace(body.EventType)
	receivedAt := strings.TrimSpace(body.ReceivedAt)
	if receivedAt == "" {
		receivedAt = time.Now().UTC().Format("2006-01-02T15:04:05.000Z")
	}
	if body.Payload == nil {
		body.Payload = map[string]any{}
	}

	eventPayload := map[string]any{
		"endpointKey": endpointKey,
		"eventId":     eventID,
		"payload":     body.Payload,
		"receivedAt":  receivedAt,
	}
	if eventType != "" {
		eventPayload["eventType"] = eventType
	}
	return s.ingestTriggerEventCore(ctx, triggerIngestRequest{
		orgID:        rc.orgID,
		authContext:  rc.authContext,
		createdBy:    rc.userID,
		workflowID:   workflowID,
		triggerType:  "webhook_received",
		eventPayload: eventPayload,
		dedupeKey:    "webhook:" + strings.ToLower(endpointKey) + ":" + eventID,
		noMatch: opError(http.StatusNotFound, "trigger_no_matching_node",
			"No webhook_received trigger matches this endpoint key", nil),
		matchNode: func(wf *domain.Workflow, noMatch opResult) (string, opResult) {
			return matchWebhookNode(wf, endpointKey, noMatch)
		},
	})
}

func validateWebhookIngestBody(body webhookIngestBody) opResult {
	endpointKey := strings.TrimSpace(body.EndpointKey)
	eventID := strings.TrimSpace(body.EventID)
	eventType := strings.TrimSpace(body.EventType)
	receivedAt := strings.TrimSpace(body.ReceivedAt)
	switch {
	case endpointKey == "" || len(endpointKey) > 128:
		return opError(http.StatusBadRequest, "trigger_invalid_payload", "endpointKey must be 1..128 characters", nil)
	case eventID == "" || len(eventID) > 256:
		return opError(http.StatusBadRequest, "trigger_invalid_payload", "eventId must be 1..256 characters", nil)
	case len(eventType) > 128:
		return opError(http.StatusBadRequest, "trigger_invalid_payload", "eventType must be at most 128 characters", nil)
	case len(receivedAt) > 64:
		return opError(http.StatusBadRequest, "trigger_invalid_payload", "receivedAt must be at most 64 characters", nil)
	}
	return opResult{}
}

// ingestTriggerEventCore is the shared durable trigger pipeline: resolve +
// scope the workflow, match the trigger node (in the rollout-assigned
// snapshot too), persist the replay anchor idempotently, apply the storm
// guard and buffer-on-pause postures, and start the run behind the
// event-claim CAS.
func (s *V1Server) ingestTriggerEventCore(ctx context.Context, in triggerIngestRequest) opResult {
	q := store.New(s.pool)

	// Unknown, cross-org, and tombstoned workflows are indistinguishable
	// from "no matching trigger" — a caller learns nothing about what
	// exists outside its scope.
	ownerState, err := q.GetWorkflowIngestState(ctx, store.GetWorkflowIngestStateParams{OrgID: in.orgID, ID: in.workflowID})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return in.noMatch
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	if ownerState.DeletedAt != nil {
		return in.noMatch
	}
	triggerEventID := in.eventID
	if triggerEventID == "" {
		triggerEventID = uuid.NewString()
	}
	eventPayload := in.eventPayload
	var wf *domain.Workflow
	var nodeID, effectiveVersionID string
	rolloutID, rolloutVariant := pgtype.Text{}, pgtype.Text{}
	created := int64(0)

	duplicateResult := func(existing store.FindTriggerEventByDedupeRow) opResult {
		return opOK(map[string]any{
			"ok": true, "duplicate": true,
			"triggerEventId": existing.ID, "runId": textOrNull(existing.RunID),
		})
	}
	adoptExisting := func(existing store.FindTriggerEventByDedupeRow) opResult {
		triggerEventID = existing.ID
		if existing.OrgID != in.orgID || !existing.WorkflowID.Valid || existing.WorkflowID.String != in.workflowID ||
			existing.TriggerType != in.triggerType || existing.NodeID == "" {
			return opError(http.StatusConflict, "trigger_event_identity_mismatch",
				"Persisted trigger event does not match this delivery", nil)
		}
		capturedVersion, loadErr := q.GetWorkflowVersionAnyWorkflow(ctx, store.GetWorkflowVersionAnyWorkflowParams{
			ID: existing.WorkflowVersionID, OrgID: in.orgID,
		})
		if loadErr != nil || capturedVersion.WorkflowID != in.workflowID {
			return opError(http.StatusInternalServerError, "internal_error",
				"Internal error", nil)
		}
		capturedWorkflow, _ := domain.Parse(capturedVersion.DagJson)
		if capturedWorkflow == nil {
			return opError(http.StatusInternalServerError, "internal_error",
				"Internal error", nil)
		}
		capturedNodeID, capturedResult := in.matchNode(capturedWorkflow, opError(
			http.StatusConflict, "trigger_no_matching_node",
			"Persisted workflow version no longer contains the trigger node", nil))
		if capturedNodeID == "" || capturedNodeID != existing.NodeID {
			return capturedResult
		}
		var persisted struct {
			Event map[string]any `json:"event"`
		}
		if unmarshalErr := json.Unmarshal(existing.PayloadJson, &persisted); unmarshalErr != nil || persisted.Event == nil {
			return opError(http.StatusInternalServerError, "internal_error",
				"Internal error", nil)
		}
		wf = capturedWorkflow
		nodeID = capturedNodeID
		effectiveVersionID = existing.WorkflowVersionID
		rolloutID = existing.WorkflowRolloutID
		rolloutVariant = existing.WorkflowRolloutVariant
		eventPayload = persisted.Event
		return opResult{}
	}

	// Look for an accepted delivery before resolving mutable latest/rollout
	// state. This is the only way a crash retry can remain bound to the exact
	// topology, credential identity and payload captured at ACCEPT time.
	existingFound := false
	if in.dedupeKey != "" {
		existing, findErr := q.FindTriggerEventByDedupe(ctx, store.FindTriggerEventByDedupeParams{
			OrgID: in.orgID, DedupeKey: pgtype.Text{String: in.dedupeKey, Valid: true},
		})
		switch {
		case findErr == nil:
			if existing.Status != "received" {
				return duplicateResult(existing)
			}
			if result := adoptExisting(existing); result.status != 0 {
				return result
			}
			existingFound = true
		case errors.Is(findErr, pgx.ErrNoRows):
			// First delivery continues through current deployment resolution.
		default:
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
	}

	if !existingFound {
		version, latestErr := q.GetLatestWorkflowVersion(ctx, store.GetLatestWorkflowVersionParams{
			WorkflowID: in.workflowID, OrgID: in.orgID,
		})
		if latestErr != nil {
			if errors.Is(latestErr, pgx.ErrNoRows) {
				return in.noMatch
			}
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		wf, _ = domain.Parse(version.DagJson)
		if wf == nil {
			return opError(http.StatusUnprocessableEntity, "trigger_invalid_payload",
				"Resolved workflow failed schema validation", nil)
		}
		var result opResult
		nodeID, result = in.matchNode(wf, in.noMatch)
		if nodeID == "" {
			return result
		}
		effectiveVersionID = version.ID

		// ACCEPT-time rollout assignment: the durable event id is the assignment
		// key and the selected snapshot is persisted before any run exists.
		if assignment, assignmentErr := s.engine.ResolveWorkflowRolloutAssignment(ctx, in.orgID, in.workflowID, triggerEventID); assignmentErr == nil && assignment != nil {
			exactNodeID, exactResult := in.matchNode(assignment.Workflow, opError(
				http.StatusConflict, "trigger_no_matching_node",
				"Assigned workflow version no longer contains the trigger node", nil))
			if exactNodeID == "" || exactNodeID != nodeID {
				return exactResult
			}
			wf = assignment.Workflow
			effectiveVersionID = assignment.VersionID
			rolloutID = pgtype.Text{String: assignment.Rollout.ID, Valid: true}
			rolloutVariant = pgtype.Text{String: assignment.Variant, Valid: true}
		} else if assignmentErr != nil {
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		if in.acceptEvent != nil {
			if filtered := in.acceptEvent(wf, nodeID); filtered.status != 0 {
				return filtered
			}
		}

		payloadJSON, marshalErr := json.Marshal(map[string]any{"event": eventPayload})
		if marshalErr != nil {
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		created, err = q.InsertTriggerEvent(ctx, store.InsertTriggerEventParams{
			ID: triggerEventID, OrgID: in.orgID, TriggerType: in.triggerType,
			WorkflowID:        pgtype.Text{String: in.workflowID, Valid: true},
			WorkflowVersionID: effectiveVersionID, NodeID: nodeID,
			DedupeKey:              pgtype.Text{String: in.dedupeKey, Valid: in.dedupeKey != ""},
			PayloadJson:            payloadJSON,
			WorkflowRolloutID:      rolloutID,
			WorkflowRolloutVariant: rolloutVariant,
		})
		if err != nil {
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		if created == 0 && in.dedupeKey != "" {
			existing, findErr := q.FindTriggerEventByDedupe(ctx, store.FindTriggerEventByDedupeParams{
				OrgID: in.orgID, DedupeKey: pgtype.Text{String: in.dedupeKey, Valid: true},
			})
			if findErr != nil {
				return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
			}
			if existing.Status != "received" {
				return duplicateResult(existing)
			}
			if result := adoptExisting(existing); result.status != 0 {
				return result
			}
		}
	}

	if created != 0 {
		s.audit.Write(ctx, s.pool, in.authContext, "trigger.event.received", audit.Options{
			TargetType: "trigger_event", TargetID: triggerEventID,
			Metadata: map[string]any{
				"triggerType": in.triggerType, "workflowId": in.workflowID,
				"nodeId": nodeID, "replay": false,
			},
		})
	}

	// Per-trigger storm guard (Node's step order: received → guard →
	// buffer). Over-limit records the event as skipped and answers 429
	// with the contract's exact body.
	var nodeConfig map[string]any
	for _, node := range wf.Nodes {
		if node.ID == nodeID {
			nodeConfig = node.Config
			break
		}
	}
	ratePerMin := domain.ResolveTriggerRateLimitPerMin(nodeConfig["rateLimitPerMin"])
	if limitErr := s.limiter.EnforceTriggerEvent(ctx, in.orgID, in.orgID, triggerEventID, ratelimit.Options{
		Name:   "trigger." + effectiveVersionID + "." + nodeID,
		Max:    ratePerMin,
		Window: time.Minute,
	}); limitErr != nil {
		if _, ok := errors.AsType[*ratelimit.TriggerEventSettledError](limitErr); ok {
			existing, getErr := q.GetTriggerEvent(ctx, store.GetTriggerEventParams{
				OrgID: in.orgID, ID: triggerEventID,
			})
			if getErr != nil {
				return opError(http.StatusInternalServerError, "internal_error",
					"Internal error", nil)
			}
			return opOK(map[string]any{
				"ok": true, "duplicate": true,
				"triggerEventId": existing.ID, "runId": textOrNull(existing.RunID),
			})
		}
		if _, ok := errors.AsType[*ratelimit.LimitError](limitErr); !ok {
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		s.audit.Write(ctx, s.pool, in.authContext, "trigger.event.skipped", audit.Options{
			TargetType: "trigger_event", TargetID: triggerEventID,
			Metadata: map[string]any{
				"triggerType": in.triggerType, "reason": "rate_limited", "ratePerMin": ratePerMin,
			},
		})
		return opResult{status: http.StatusTooManyRequests, data: map[string]any{
			"ok": false, "skipped": true, "reason": "rate_limited", "triggerEventId": triggerEventID,
		}}
	}

	// Dedupe before buffering, so events parked on a paused workflow collapse
	// the same way live ones do and the backfill starts one run per resource.
	resourceClaim, dedupeResult := s.claimTriggerResourceDedupe(ctx, q, in, nodeID, nodeConfig, eventPayload, triggerEventID)
	if dedupeResult.status != 0 || dedupeResult.data != nil {
		return dedupeResult
	}
	// Writes that settle the claim outlive a disconnected client.
	settleCtx := context.WithoutCancel(ctx)
	releaseClaim := func() {
		if resourceClaim != nil {
			_ = q.ReleaseTriggerResourceDedupe(settleCtx, store.ReleaseTriggerResourceDedupeParams{
				OrgID: in.orgID, WorkflowID: in.workflowID, NodeID: nodeID,
				ResourceKeyHash: resourceClaim.keyHash, TriggerEventID: triggerEventID,
			})
		}
	}

	// Buffer-on-pause: an inbound event is data the upstream system already
	// committed and will not re-send — a paused workflow parks it as
	// `buffered` (202: accepted, run deferred) instead of dropping it.
	if ownerState.Status != "" && ownerState.Status != "active" {
		if _, err := q.MarkTriggerEventOutcome(ctx, store.MarkTriggerEventOutcomeParams{
			OrgID: in.orgID, ID: triggerEventID, Status: "buffered",
			SkippedReason: pgtype.Text{String: ownerState.Status, Valid: true},
		}); err != nil {
			releaseClaim()
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
		s.audit.Write(ctx, s.pool, in.authContext, "trigger.event.buffered", audit.Options{
			TargetType: "trigger_event", TargetID: triggerEventID,
			Metadata: map[string]any{
				"triggerType": in.triggerType, "reason": ownerState.Status,
				"workflowId": in.workflowID, "nodeId": nodeID,
			},
		})
		return opResult{status: http.StatusAccepted, data: map[string]any{
			"ok": true, "buffered": true, "reason": ownerState.Status, "triggerEventId": triggerEventID,
		}}
	}

	if valid := workflowvalidation.ValidateStored(wf); !valid.Valid {
		releaseClaim()
		_, _ = q.MarkTriggerEventOutcome(ctx, store.MarkTriggerEventOutcomeParams{
			OrgID: in.orgID, ID: triggerEventID, Status: "failed",
			SkippedReason: pgtype.Text{String: "workflow_parse_failed", Valid: true},
		})
		return opError(http.StatusUnprocessableEntity, "trigger_invalid_payload",
			"Resolved workflow failed schema validation", nil)
	}

	ingestStart := engine.StartInput{
		OrgID: in.orgID, Workflow: wf, WorkflowVersionID: effectiveVersionID,
		CreatedBy: in.createdBy, StartedBy: engine.ApprovalActorID(in.authContext), TriggerEventID: triggerEventID,
		Input: map[string]any{
			"triggeredBy": in.triggerType, "triggerEventId": triggerEventID,
			"event": eventPayload,
		},
	}
	if rolloutID.Valid && rolloutVariant.Valid {
		ingestStart.WorkflowRolloutID = rolloutID.String
		ingestStart.WorkflowRolloutVariant = rolloutVariant.String
	}
	runID, err := s.engine.StartRun(ctx, ingestStart)
	if err != nil {
		if _, ok := errors.AsType[*engine.TriggerEventStartConflictError](err); ok {
			claimed, err := q.GetTriggerEvent(ctx, store.GetTriggerEventParams{OrgID: in.orgID, ID: triggerEventID})
			if err != nil {
				return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
			}
			if resourceClaim != nil && claimed.RunID.Valid {
				_ = q.SetTriggerResourceDedupeRunID(settleCtx, store.SetTriggerResourceDedupeRunIDParams{
					OrgID: in.orgID, WorkflowID: in.workflowID, NodeID: nodeID,
					ResourceKeyHash: resourceClaim.keyHash, RunID: claimed.RunID, TriggerEventID: triggerEventID,
				})
			}
			return opOK(map[string]any{
				"ok": true, "duplicate": true,
				"triggerEventId": claimed.ID, "runId": textOrNull(claimed.RunID),
			})
		}
		releaseClaim()
		// The event row stays `received` so the relay's retry converges.
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	if resourceClaim != nil {
		_ = q.SetTriggerResourceDedupeRunID(settleCtx, store.SetTriggerResourceDedupeRunIDParams{
			OrgID: in.orgID, WorkflowID: in.workflowID, NodeID: nodeID,
			ResourceKeyHash: resourceClaim.keyHash, RunID: pgtype.Text{String: runID, Valid: true}, TriggerEventID: triggerEventID,
		})
	}
	s.audit.Write(ctx, s.pool, in.authContext, "trigger.event.started", audit.Options{
		TargetType: "trigger_event", TargetID: triggerEventID,
		Metadata: map[string]any{
			"triggerType": in.triggerType, "runId": runID,
			"workflowId": in.workflowID, "nodeId": nodeID,
		},
	})
	return opOK(map[string]any{"ok": true, "triggerEventId": triggerEventID, "runId": runID})
}

type resourceDedupeClaim struct {
	keyHash       string
	windowSeconds int
}

func resourceDedupeHash(orgID, workflowID, nodeID, key string) string {
	digest := sha256.Sum256([]byte(strings.Join([]string{orgID, workflowID, nodeID, key}, "\x00")))
	return hex.EncodeToString(digest[:])
}

// claimTriggerResourceDedupe evaluates optional node-level dedupeKeyExpr
// strictly after signature verification and event projection, then atomically
// claims a PostgreSQL dedupe window slot.
func (s *V1Server) claimTriggerResourceDedupe(
	ctx context.Context,
	q *store.Queries,
	in triggerIngestRequest,
	nodeID string,
	nodeConfig map[string]any,
	eventPayload map[string]any,
	triggerEventID string,
) (*resourceDedupeClaim, opResult) {
	dedupeCfg, err := domain.ResolveTriggerDedupeConfig(in.triggerType, nodeConfig)
	if err != nil || dedupeCfg.KeyExpr == "" {
		return nil, opResult{}
	}
	resolvedKey, ok := grammar.EvaluateTriggerDedupeKey(dedupeCfg.KeyExpr, eventPayload, domain.TriggerDedupeResolvedKeyMaxBytes)
	if !ok {
		return nil, opResult{}
	}
	keyHash := resourceDedupeHash(in.orgID, in.workflowID, nodeID, resolvedKey)
	claimParams := store.ClaimTriggerResourceDedupeParams{
		OrgID: in.orgID, WorkflowID: in.workflowID, NodeID: nodeID,
		ResourceKeyHash: keyHash, TriggerEventID: triggerEventID,
		WindowSeconds: int32(dedupeCfg.WindowSeconds),
	}
	_, claimErr := q.ClaimTriggerResourceDedupe(ctx, claimParams)
	if claimErr == nil {
		return &resourceDedupeClaim{keyHash: keyHash, windowSeconds: dedupeCfg.WindowSeconds}, opResult{}
	}
	if !errors.Is(claimErr, pgx.ErrNoRows) {
		return nil, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}

	active, getErr := q.GetTriggerResourceDedupe(ctx, store.GetTriggerResourceDedupeParams{
		OrgID: in.orgID, WorkflowID: in.workflowID, NodeID: nodeID, ResourceKeyHash: keyHash,
	})
	if errors.Is(getErr, pgx.ErrNoRows) {
		// Prior owner released after a transient failure; retry claim once.
		if _, retryErr := q.ClaimTriggerResourceDedupe(ctx, claimParams); retryErr == nil {
			return &resourceDedupeClaim{keyHash: keyHash, windowSeconds: dedupeCfg.WindowSeconds}, opResult{}
		}
		return nil, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	if getErr != nil {
		return nil, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}

	existingRunID := active.RunID
	if !existingRunID.Valid && active.TriggerEventID != "" {
		if ownerEv, evErr := q.GetTriggerEvent(ctx, store.GetTriggerEventParams{
			OrgID: in.orgID, ID: active.TriggerEventID,
		}); evErr == nil && ownerEv.RunID.Valid {
			existingRunID = ownerEv.RunID
		}
	}
	_, _ = q.MarkTriggerEventOutcome(ctx, store.MarkTriggerEventOutcomeParams{
		OrgID: in.orgID, ID: triggerEventID, Status: "skipped",
		SkippedReason: pgtype.Text{String: "resource_deduplicated", Valid: true},
	})
	s.audit.Write(ctx, s.pool, in.authContext, "trigger.deduplicated", audit.Options{
		TargetType: "trigger_event", TargetID: triggerEventID,
		Metadata: map[string]any{
			"triggerType":            in.triggerType,
			"workflowId":             in.workflowID,
			"nodeId":                 nodeID,
			"resourceKeyHash":        keyHash,
			"dedupeWindowSeconds":    dedupeCfg.WindowSeconds,
			"existingRunId":          textOrNull(existingRunID),
			"existingTriggerEventId": active.TriggerEventID,
		},
	})
	return nil, opOK(map[string]any{
		"ok":             true,
		"deduplicated":   true,
		"triggerEventId": triggerEventID,
		"existingRunId":  textOrNull(existingRunID),
	})
}

// matchWebhookNode finds the unique webhook_received node whose configured
// endpoint key matches (case-insensitive, trimmed). Zero matches → the
// caller's no-match result; more than one → ambiguous.
func matchWebhookNode(wf *domain.Workflow, endpointKey string, noMatch opResult) (string, opResult) {
	var matched []string
	for _, node := range wf.Nodes {
		if node.Type != "webhook_received" {
			continue
		}
		if provider, provErr := domain.ResolveWebhookProvider(node.Config); provErr != nil || provider != "" {
			continue
		}
		key, err := domain.ResolveWebhookEndpointKey(node.Config)
		if err != nil || key == "" {
			continue
		}
		if strings.EqualFold(key, endpointKey) {
			matched = append(matched, node.ID)
		}
	}
	switch len(matched) {
	case 0:
		return "", noMatch
	case 1:
		return matched[0], opResult{}
	default:
		return "", opError(http.StatusConflict, "trigger_selector_ambiguous",
			"Multiple active workflows use this webhook endpoint key", nil)
	}
}

// runsRedriveCore adapts the web's POST /runs/redrive {runId, nodeId} to
// the runtime's revive-in-place redrive: resolve the node's open dead letter
// and claim it. The contract spawns a replay continuation run; the runtime
// revives the SAME run, so the returned runId equals the input and the web
// simply reopens it.
func (s *V1Server) runsRedriveCore(r *http.Request, rc v1Request) opResult {
	var body struct {
		RunID                string `json:"runId"`
		NodeID               string `json:"nodeId"`
		ConfirmChangedInputs bool   `json:"confirmChangedInputs"`
		ConfirmUnknownItems  bool   `json:"confirmUnknownItems"`
	}
	if err := decodeBody(r, &body); err != nil || body.RunID == "" || body.NodeID == "" {
		return opError(http.StatusBadRequest, "invalid_input", "Invalid request body",
			map[string]any{"field": "runId"})
	}
	deadLetterID, err := store.New(s.pool).FindOpenDeadLetterForNode(r.Context(),
		store.FindOpenDeadLetterForNodeParams{OrgID: rc.orgID, RunID: body.RunID, NodeID: body.NodeID})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return opError(http.StatusNotFound, "dlq_not_found", "Not found", nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	if err := s.engine.RedriveDeadLetterWithOptions(r.Context(), rc.orgID, deadLetterID, engine.RedriveOptions{
		Actor:                engine.ApprovalActorID(rc.authContext),
		ConfirmChangedInputs: body.ConfirmChangedInputs,
		ConfirmUnknownItems:  body.ConfirmUnknownItems,
	}); err != nil {
		if confirmRes, ok := loopReplayConfirmOpError(err); ok {
			return confirmRes
		}
		switch {
		case errors.Is(err, engine.ErrDeadLetterNotFound):
			return opError(http.StatusNotFound, "dlq_not_found", "Not found", nil)
		case errors.Is(err, engine.ErrRedriveConflict):
			return opError(http.StatusConflict, "dlq_replay_conflict", redriveConflictMessage(err, "Dead letter replay already claimed"), nil)
		default:
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
	}
	s.audit.Write(r.Context(), s.pool, rc.authContext, "run.redrive", audit.Options{
		TargetType: "run", TargetID: body.RunID,
		Metadata: map[string]any{"sourceRunId": body.RunID, "nodeId": body.NodeID},
	})
	return opOK(map[string]any{"ok": true, "runId": body.RunID})
}
