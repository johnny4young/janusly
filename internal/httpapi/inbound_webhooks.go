// Public signature-authorized inbound webhook ingestion:
// POST /webhooks/inbound/{provider}/{workflowId}/{nodeId}.
package httpapi

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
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

func matchInboundWebhookTriggerNode(
	wf *domain.Workflow,
	nodeID string,
	adapter webhookproviders.Provider,
	verifiedCredential string,
	eventType string,
	accepted bool,
	noMatch opResult,
) (string, opResult) {
	verifiedCredential = strings.TrimSpace(verifiedCredential)
	if wf == nil || verifiedCredential == "" {
		return "", noMatch
	}
	configuredCredential, allowedEvents, ok := inboundWebhookNodeConfig(wf, nodeID, adapter.Name())
	if !ok || configuredCredential != verifiedCredential {
		return "", noMatch
	}
	if !accepted {
		if len(allowedEvents) > 0 {
			if !webhookproviders.EventMatchesAllowed(eventType, allowedEvents) {
				return "", opOK(map[string]any{"ok": true, "ignored": true, "eventType": eventType})
			}
		} else if adapter.IgnoredByDefault(eventType) {
			return "", opOK(map[string]any{"ok": true, "ignored": true, "eventType": eventType})
		}
	}
	return nodeID, opResult{}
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
) (bool, error) {
	secret, err := resolveInboundWebhookSecret(ctx, q, orgID, adapter.CredentialKind(), credentialName, now)
	if err != nil {
		return false, err
	}
	if secret == "" {
		return false, nil
	}
	return adapter.Verify(headers, rawBody, secret, now) == nil, nil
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
	notFound := opError(http.StatusNotFound, "inbound_webhook_not_found", "Inbound webhook trigger not found", nil)

	adapter, ok := webhookproviders.Get(providerName)
	if !ok {
		writeUnversioned(w, notFound)
		return
	}

	orgID, err := q.ResolvePublicCallbackWorkflowOrg(ctx, workflowID)
	if errors.Is(err, pgx.ErrNoRows) {
		writeUnversioned(w, notFound)
		return
	}
	if err != nil {
		writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
		return
	}

	rawBodyBytes, ok := readRawBody(w, r, inboundWebhookBodyMaxBytes)
	if !ok {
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
	if currentCredential != "" {
		currentVerified, err = verifyInboundWebhookCredential(
			ctx, q, orgID, adapter, currentCredential, now, r.Header, rawBodyBytes,
		)
		if err != nil {
			currentResolutionFailed = true
		}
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
		verified, verifyErr := verifyInboundWebhookCredential(
			ctx, q, orgID, adapter, capturedCredential, now, r.Header, rawBodyBytes,
		)
		if verifyErr != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		if !verified {
			switch {
			case currentInvalid:
				writeUnversioned(w, opError(http.StatusUnprocessableEntity, "inbound_webhook_invalid_request", "inbound webhook trigger is not configured", nil))
			case !currentConfigured:
				writeUnversioned(w, notFound)
			default:
				writeUnversioned(w, opError(http.StatusForbidden, "inbound_webhook_invalid_signature", "invalid webhook signature", nil))
			}
			return
		}
	} else if currentResolutionFailed {
		writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
		return
	} else if !currentVerified {
		switch {
		case currentInvalid:
			writeUnversioned(w, opError(http.StatusUnprocessableEntity, "inbound_webhook_invalid_request", "inbound webhook trigger is not configured", nil))
		case !currentConfigured:
			writeUnversioned(w, notFound)
		default:
			writeUnversioned(w, opError(http.StatusForbidden, "inbound_webhook_invalid_signature", "invalid webhook signature", nil))
		}
		return
	}
	if verifiedCredential == "" {
		writeUnversioned(w, opError(http.StatusForbidden, "inbound_webhook_invalid_signature", "invalid webhook signature", nil))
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
		noMatch:      notFound,
		matchNode: func(candidate *domain.Workflow, noMatch opResult) (string, opResult) {
			return matchInboundWebhookTriggerNode(candidate, nodeID, adapter, verifiedCredential, event.EventType, accepted, noMatch)
		},
	})
	writeUnversioned(w, result)
}
