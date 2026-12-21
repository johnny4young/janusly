// Public signature-authorized inbound webhook ingestion:
// POST /webhooks/inbound/{provider}/{workflowId}/{nodeId}.
package httpapi

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/secretstore"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/webhookproviders"
)

const inboundWebhookBodyMaxBytes = 2 * 1024 * 1024

func inboundWebhookDedupeKey(providerName, workflowID, nodeID, providerEventID string) string {
	digest := sha256.Sum256([]byte(strings.Join(
		[]string{providerName, workflowID, nodeID, providerEventID}, "\x00",
	)))
	return "inbound:" + hex.EncodeToString(digest[:])
}

func inboundWebhookTriggerEventID(orgID, providerName, workflowID, nodeID, providerEventID string) string {
	digest := sha256.Sum256([]byte(strings.Join(
		[]string{orgID, providerName, workflowID, nodeID, providerEventID}, "\x00",
	)))
	return "inbound_" + hex.EncodeToString(digest[:])
}

func inboundWebhookNodeConfig(wf *domain.Workflow, nodeID, providerName string) (credential string, allowedEvents []string, ok bool) {
	if wf == nil {
		return "", nil, false
	}
	for _, node := range wf.Nodes {
		if node.ID != nodeID || node.Type != "webhook_received" {
			continue
		}
		if domain.ValidateWebhookReceivedConfig(node.Config) != nil {
			return "", nil, false
		}
		configuredProvider, err := domain.ResolveWebhookProvider(node.Config)
		if err != nil || configuredProvider != providerName {
			return "", nil, false
		}
		cred, _ := node.Config["webhookCredential"].(string)
		cred = strings.TrimSpace(cred)
		if cred == "" {
			return "", nil, false
		}
		allowed, _ := domain.ResolveWebhookAllowedEvents(node.Config)
		return cred, allowed, true
	}
	return "", nil, false
}

// matchInboundWebhookTriggerNode binds the delivery to the node whose
// credential verified it. Event filtering is separate (inboundWebhookEventFilter)
// so it runs only against the snapshot that serves the delivery.
func matchInboundWebhookTriggerNode(
	wf *domain.Workflow,
	nodeID string,
	adapter webhookproviders.Provider,
	verifiedCredential string,
	noMatch opResult,
) (string, opResult) {
	verifiedCredential = strings.TrimSpace(verifiedCredential)
	if wf == nil || verifiedCredential == "" {
		return "", noMatch
	}
	configuredCredential, _, ok := inboundWebhookNodeConfig(wf, nodeID, adapter.Name())
	if !ok || configuredCredential != verifiedCredential {
		return "", noMatch
	}
	return nodeID, opResult{}
}

// inboundWebhookEventFilter answers 200 ignored when the serving snapshot's
// allowedEvents (or the provider default) excludes eventType.
func inboundWebhookEventFilter(wf *domain.Workflow, nodeID string, adapter webhookproviders.Provider, eventType string) opResult {
	_, allowedEvents, ok := inboundWebhookNodeConfig(wf, nodeID, adapter.Name())
	if !ok {
		return opResult{}
	}
	ignored := adapter.IgnoredByDefault(eventType)
	if len(allowedEvents) > 0 {
		ignored = !webhookproviders.EventMatchesAllowed(eventType, allowedEvents)
	}
	if ignored {
		return opOK(map[string]any{"ok": true, "ignored": true, "eventType": eventType})
	}
	return opResult{}
}

func resolveInboundWebhookSecret(
	ctx context.Context,
	q *store.Queries,
	orgID string,
	credentialKind string,
	credentialName string,
	now time.Time,
) (string, error) {
	credential, err := q.GetCredentialByName(ctx, store.GetCredentialByNameParams{
		OrgID: orgID, Kind: credentialKind, Name: strings.TrimSpace(credentialName),
	})
	if errors.Is(err, pgx.ErrNoRows) || (err == nil && credential.ExpiresAt != nil && !credential.ExpiresAt.After(now)) {
		return "", nil
	}
	if err != nil {
		return "", fmt.Errorf("read inbound webhook credential: %w", err)
	}
	secret, err := secretstore.ResolveCredentialSecretRefWithError(ctx, q, orgID, credential.SecretRef)
	if err != nil {
		return "", fmt.Errorf("resolve inbound webhook credential: %w", err)
	}
	return secret, nil
}

func verifyInboundWebhookCredential(
	ctx context.Context,
	q *store.Queries,
	orgID string,
	adapter webhookproviders.Provider,
	credentialName string,
	now time.Time,
	headers http.Header,
	rawBody []byte,
) (string, error) {
	secret, err := resolveInboundWebhookSecret(ctx, q, orgID, adapter.CredentialKind(), credentialName, now)
	if err != nil {
		return "", err
	}
	if secret == "" {
		return "credential_unavailable", nil
	}
	if adapter.Verify(headers, rawBody, secret, now) != nil {
		return "invalid_signature", nil
	}
	return "", nil
}

// webhookRejectionLogFieldMaxBytes bounds caller-controlled path values so an
// unauthenticated flood cannot inflate each log line.
const webhookRejectionLogFieldMaxBytes = 128

// webhookRejectionLevel logs rejections decided before any database lookup at
// Debug: anyone can trigger them for free, so Warn would let a flood fill logs.
func webhookRejectionLevel(reason string) slog.Level {
	switch reason {
	case "unknown_provider", "precheck_failed", "body_read_failed":
		return slog.LevelDebug
	default:
		return slog.LevelWarn
	}
}

// logWebhookRejection keeps the rejection reason server-side; callers only see
// the uniform response. Never log secrets, signature headers, or bodies here.
func logWebhookRejection(provider, workflowID, nodeID, reason string) {
	slog.Log(context.Background(), webhookRejectionLevel(reason), "inbound webhook rejected",
		"provider", truncateUTF8Preview(provider, webhookRejectionLogFieldMaxBytes),
		"workflowId", truncateUTF8Preview(workflowID, webhookRejectionLogFieldMaxBytes),
		"nodeId", truncateUTF8Preview(nodeID, webhookRejectionLogFieldMaxBytes),
		"reason", reason,
	)
}

func rejectWebhook(w http.ResponseWriter, resp opResult, provider, workflowID, nodeID, reason string) {
	logWebhookRejection(provider, workflowID, nodeID, reason)
	writeUnversioned(w, resp)
}

func webhookVerificationRejectReason(configured, invalid bool, verifyReason string) string {
	switch {
	case invalid:
		return "invalid_config"
	case !configured:
		return "node_not_found"
	case verifyReason != "":
		return verifyReason
	default:
		return "invalid_signature"
	}
}

func capturedInboundWebhookCredential(
	ctx context.Context,
	q *store.Queries,
	orgID string,
	providerName string,
	workflowID string,
	nodeID string,
	providerEventID string,
) (string, bool, opResult) {
	if providerEventID == "" {
		return "", false, opResult{}
	}
	existing, err := q.FindTriggerEventByDedupe(ctx, store.FindTriggerEventByDedupeParams{
		OrgID: orgID,
		DedupeKey: pgtype.Text{
			String: inboundWebhookDedupeKey(providerName, workflowID, nodeID, providerEventID),
			Valid:  true,
		},
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return "", false, opResult{}
	}
	if err != nil {
		return "", false, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	if existing.OrgID != orgID || !existing.WorkflowID.Valid || existing.WorkflowID.String != workflowID ||
		existing.TriggerType != "webhook_received" || existing.NodeID != nodeID {
		return "", false, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	version, err := q.GetWorkflowVersionAnyWorkflow(ctx, store.GetWorkflowVersionAnyWorkflowParams{
		ID: existing.WorkflowVersionID, OrgID: orgID,
	})
	if err != nil || version.WorkflowID != workflowID {
		return "", false, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	wf, _ := domain.Parse(version.DagJson)
	credential, _, ok := inboundWebhookNodeConfig(wf, nodeID, providerName)
	if !ok {
		return "", false, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return credential, true, opResult{}
}

// inboundWebhookCallbackHandler handles public signature-authorized webhooks:
// POST /webhooks/inbound/{provider}/{workflowId}/{nodeId}.
func (s *V1Server) inboundWebhookCallbackHandler(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	q := store.New(s.pool)
	providerName := strings.TrimSpace(r.PathValue("provider"))
	workflowID := r.PathValue("workflowId")
	nodeID := r.PathValue("nodeId")
	rejected := opError(http.StatusForbidden, "inbound_webhook_rejected", "Webhook request rejected", nil)

	adapter, ok := webhookproviders.Get(providerName)
	if !ok {
		rejectWebhook(w, rejected, providerName, workflowID, nodeID, "unknown_provider")
		return
	}
	if adapter.Precheck(r.Header) != nil {
		rejectWebhook(w, rejected, adapter.Name(), workflowID, nodeID, "precheck_failed")
		return
	}

	// Read the bounded body before database lookup so body-size rejections (413)
	// cannot act as a workflow-existence oracle.
	rawBodyBytes, ok := readRawBody(w, r, inboundWebhookBodyMaxBytes)
	if !ok {
		logWebhookRejection(adapter.Name(), workflowID, nodeID, "body_read_failed")
		return
	}

	orgID, err := q.ResolvePublicCallbackWorkflowOrg(ctx, workflowID)
	if errors.Is(err, pgx.ErrNoRows) {
		rejectWebhook(w, rejected, adapter.Name(), workflowID, nodeID, "workflow_not_found")
		return
	}
	if err != nil {
		writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
		return
	}
	now := time.Now().UTC()

	currentCredential := ""
	currentConfigured := false
	currentInvalid := false
	currentResolutionFailed := false
	version, err := q.GetLatestWorkflowVersion(ctx, store.GetLatestWorkflowVersionParams{
		WorkflowID: workflowID, OrgID: orgID,
	})
	if err == nil {
		wf, _ := domain.Parse(version.DagJson)
		if wf == nil {
			currentResolutionFailed = true
		} else {
			for _, node := range wf.Nodes {
				if node.ID != nodeID || node.Type != "webhook_received" {
					continue
				}
				configuredProvider, provErr := domain.ResolveWebhookProvider(node.Config)
				if provErr != nil || configuredProvider != adapter.Name() {
					continue
				}
				currentConfigured = true
				if domain.ValidateWebhookReceivedConfig(node.Config) != nil {
					currentInvalid = true
					break
				}
				currentCredential, _, _ = inboundWebhookNodeConfig(wf, nodeID, adapter.Name())
				break
			}
		}
	} else if !errors.Is(err, pgx.ErrNoRows) {
		currentResolutionFailed = true
	}

	currentVerified := false
	currentReason := ""
	if currentCredential != "" {
		currentReason, err = verifyInboundWebhookCredential(
			ctx, q, orgID, adapter, currentCredential, now, r.Header, rawBodyBytes,
		)
		if err != nil {
			currentResolutionFailed = true
		}
		currentVerified = err == nil && currentReason == ""
	}

	// Preserve captured logical credential binding for retries of already-accepted deliveries.
	capturedCredential, accepted, capturedResult := capturedInboundWebhookCredential(
		ctx, q, orgID, adapter.Name(), workflowID, nodeID, adapter.RoutingEventID(r.Header, rawBodyBytes),
	)
	if capturedResult.status != 0 {
		writeUnversioned(w, capturedResult)
		return
	}

	verifiedCredential := currentCredential
	if accepted {
		verifiedCredential = capturedCredential
		capturedReason, verifyErr := verifyInboundWebhookCredential(
			ctx, q, orgID, adapter, capturedCredential, now, r.Header, rawBodyBytes,
		)
		if verifyErr != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		if capturedReason != "" {
			rejectWebhook(w, rejected, adapter.Name(), workflowID, nodeID, "captured_"+capturedReason)
			return
		}
	} else if currentResolutionFailed {
		writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
		return
	} else if !currentVerified {
		rejectWebhook(w, rejected, adapter.Name(), workflowID, nodeID,
			webhookVerificationRejectReason(currentConfigured, currentInvalid, currentReason))
		return
	}
	if verifiedCredential == "" {
		rejectWebhook(w, rejected, adapter.Name(), workflowID, nodeID, "invalid_signature")
		return
	}

	event, err := adapter.Parse(r.Header, rawBodyBytes, now)
	if err != nil {
		writeUnversioned(w, opError(http.StatusBadRequest, "inbound_webhook_invalid_request", "invalid webhook payload", nil))
		return
	}

	actor := "system:webhook:" + adapter.Name()
	result := s.ingestTriggerEventCore(ctx, triggerIngestRequest{
		orgID:        orgID,
		authContext:  &auth.Context{OrgID: orgID, UserID: actor},
		createdBy:    actor,
		workflowID:   workflowID,
		triggerType:  "webhook_received",
		eventPayload: event.Payload,
		eventID:      inboundWebhookTriggerEventID(orgID, adapter.Name(), workflowID, nodeID, event.EventID),
		dedupeKey:    inboundWebhookDedupeKey(adapter.Name(), workflowID, nodeID, event.EventID),
		noMatch:      rejected,
		matchNode: func(candidate *domain.Workflow, noMatch opResult) (string, opResult) {
			return matchInboundWebhookTriggerNode(candidate, nodeID, adapter, verifiedCredential, noMatch)
		},
		acceptEvent: func(effective *domain.Workflow, matchedNodeID string) opResult {
			return inboundWebhookEventFilter(effective, matchedNodeID, adapter, event.EventType)
		},
	})
	if result.status == rejected.status && result.code == rejected.code {
		logWebhookRejection(adapter.Name(), workflowID, nodeID, "no_match")
	}
	writeUnversioned(w, result)
}
