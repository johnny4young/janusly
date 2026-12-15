package catalogcli

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/johnny4young/janusly/internal/orgcatalog"
)

const (
	defaultTimeout   = 30 * time.Second
	maxResponseBytes = 1 << 20
)

// ClientConfig holds validated transport and authentication settings for sync.
type ClientConfig struct {
	BaseURL string
	Token   string
	OrgID   string
	UserID  string
	Timeout time.Duration
	Client  *http.Client
}

// TypeResult is the outcome of syncing one catalog type.
type TypeResult struct {
	Slug               string `json:"slug"`
	Source             string `json:"source"`
	TypeUpserted       bool   `json:"typeUpserted"`
	Upserted           int    `json:"upserted"`
	Pruned             int    `json:"pruned"`
	PrunedInboundLinks int    `json:"prunedInboundLinks,omitempty"`
	Reassigned         int    `json:"reassigned,omitempty"`
	Links              int    `json:"links"`
	RedactedFields     int    `json:"redactedFields"`
	DryRun             bool   `json:"dryRun"`
}

// SyncOutput is the structured summary returned in --json mode.
type SyncOutput struct {
	DryRun bool         `json:"dryRun"`
	Types  []TypeResult `json:"types"`
}

// ValidateBaseURL enforces HTTPS for non-loopback targets and rejects embedded
// credentials, query strings, and fragments.
func ValidateBaseURL(raw string) (string, error) {
	base := strings.TrimSpace(raw)
	if base == "" {
		return "", errors.New("server URL is required (set --url or JANUSLY_URL)")
	}
	parsed, err := url.Parse(base)
	if err != nil || parsed.Host == "" || parsed.User != nil || parsed.RawQuery != "" || parsed.ForceQuery || parsed.Fragment != "" {
		return "", errors.New("server URL must be an absolute URL without credentials, query, or fragment")
	}
	switch parsed.Scheme {
	case "https":
	case "http":
		host := parsed.Hostname()
		ip := net.ParseIP(host)
		if !strings.EqualFold(host, "localhost") && (ip == nil || !ip.IsLoopback()) {
			return "", errors.New("server URL must use https unless targeting a loopback host (127.0.0.1, localhost, [::1])")
		}
	default:
		return "", errors.New("server URL must use https")
	}
	return strings.TrimRight(parsed.String(), "/"), nil
}

// ExecutePlan runs each validated type plan in declared order against Janusly.
func ExecutePlan(ctx context.Context, cfg ClientConfig, plans []TypePlan) (SyncOutput, error) {
	baseURL, err := ValidateBaseURL(cfg.BaseURL)
	if err != nil {
		return SyncOutput{}, err
	}
	if strings.TrimSpace(cfg.Token) == "" {
		return SyncOutput{}, errors.New("authentication token is required (set --token-file, --token, JANUSLY_TOKEN_FILE, or JANUSLY_TOKEN)")
	}
	timeout := cfg.Timeout
	if timeout <= 0 {
		timeout = defaultTimeout
	}
	httpClient := http.Client{}
	if cfg.Client != nil {
		httpClient = *cfg.Client
	}
	httpClient.Timeout = timeout
	// Refuse redirects on mutating PUTs so bearer tokens never cross origins.
	httpClient.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }

	results := make([]TypeResult, 0, len(plans))
	for _, plan := range plans {
		if plan.UpsertType {
			if err := upsertType(ctx, &httpClient, baseURL, cfg, plan); err != nil {
				return SyncOutput{}, err
			}
		}
		res, err := syncEntries(ctx, &httpClient, baseURL, cfg, plan)
		if err != nil {
			return SyncOutput{}, err
		}
		results = append(results, res)
	}
	return SyncOutput{DryRun: false, Types: results}, nil
}

type upsertTypePayload struct {
	Name        string `json:"name"`
	Description string `json:"description"`
}

type syncEntriesPayload struct {
	Source         string                      `json:"source"`
	PruneMissing   bool                        `json:"pruneMissing"`
	ReassignSource bool                        `json:"reassignSource,omitempty"`
	Entries        []orgcatalog.SyncEntryInput `json:"entries"`
}

func upsertType(ctx context.Context, client *http.Client, baseURL string, cfg ClientConfig, plan TypePlan) error {
	endpoint := baseURL + "/v1/catalog/types/" + url.PathEscape(plan.Slug)
	body, err := json.Marshal(upsertTypePayload{
		Name:        plan.Name,
		Description: plan.Description,
	})
	if err != nil {
		return fmt.Errorf("encode type %q: %w", plan.Slug, err)
	}
	status, reply, err := doJSONPut(ctx, client, endpoint, cfg, body)
	if err != nil {
		return fmt.Errorf("upsert type %q: %w", plan.Slug, err)
	}
	if status < 200 || status >= 300 {
		return fmt.Errorf("upsert type %q failed: %s", plan.Slug, formatAPIError(status, reply, cfg.Token))
	}
	return nil
}

func syncEntries(ctx context.Context, client *http.Client, baseURL string, cfg ClientConfig, plan TypePlan) (TypeResult, error) {
	endpoint := baseURL + "/v1/catalog/types/" + url.PathEscape(plan.Slug) + "/entries/sync"
	body, err := json.Marshal(syncEntriesPayload{
		Source:         plan.Source,
		PruneMissing:   plan.PruneMissing,
		ReassignSource: plan.ReassignSource,
		Entries:        plan.Entries,
	})
	if err != nil {
		return TypeResult{}, fmt.Errorf("encode entries for %q: %w", plan.Slug, err)
	}
	status, reply, err := doJSONPut(ctx, client, endpoint, cfg, body)
	if err != nil {
		return TypeResult{}, fmt.Errorf("sync %q: %w", plan.Slug, err)
	}
	if status < 200 || status >= 300 {
		return TypeResult{}, fmt.Errorf("sync %q failed: %s", plan.Slug, formatAPIError(status, reply, cfg.Token))
	}
	parsed, err := decodeSyncResponse(reply)
	if err != nil {
		return TypeResult{}, fmt.Errorf("sync %q: %w", plan.Slug, err)
	}
	slug := parsed.TypeSlug
	if slug == "" {
		slug = plan.Slug
	}
	return TypeResult{
		Slug:               slug,
		Source:             plan.Source,
		TypeUpserted:       plan.UpsertType,
		Upserted:           parsed.Upserted,
		Pruned:             parsed.Pruned,
		PrunedInboundLinks: parsed.PrunedInboundLinks,
		Reassigned:         parsed.Reassigned,
		Links:              parsed.Links,
		RedactedFields:     parsed.RedactedFields,
		DryRun:             false,
	}, nil
}

func doJSONPut(ctx context.Context, client *http.Client, endpoint string, cfg ClientConfig, body []byte) (int, []byte, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPut, endpoint, bytes.NewReader(body))
	if err != nil {
		return 0, nil, errors.New("build HTTP request failed")
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json")
	req.Header.Set("Authorization", "Bearer "+cfg.Token)
	if orgID := strings.TrimSpace(cfg.OrgID); orgID != "" {
		req.Header.Set("x-org-id", orgID)
	}
	if userID := strings.TrimSpace(cfg.UserID); userID != "" {
		req.Header.Set("x-user-id", userID)
	}
	res, err := client.Do(req)
	if err != nil {
		return 0, nil, errors.New(scrubSecret(err.Error(), cfg.Token))
	}
	defer func() { _ = res.Body.Close() }()
	reply, err := io.ReadAll(io.LimitReader(res.Body, maxResponseBytes))
	if err != nil {
		return res.StatusCode, nil, errors.New(scrubSecret(err.Error(), cfg.Token))
	}
	return res.StatusCode, reply, nil
}

type syncResponseData struct {
	TypeSlug           string `json:"typeSlug"`
	Upserted           int    `json:"upserted"`
	Pruned             int    `json:"pruned"`
	PrunedInboundLinks int    `json:"prunedInboundLinks"`
	Reassigned         int    `json:"reassigned"`
	Links              int    `json:"links"`
	RedactedFields     int    `json:"redactedFields"`
}

func decodeSyncResponse(reply []byte) (syncResponseData, error) {
	var envelope struct {
		Data *syncResponseData `json:"data"`
	}
	if err := json.Unmarshal(reply, &envelope); err != nil {
		return syncResponseData{}, errors.New("unexpected non-JSON response from server")
	}
	if envelope.Data != nil {
		return *envelope.Data, nil
	}
	var flat syncResponseData
	if err := json.Unmarshal(reply, &flat); err != nil {
		return syncResponseData{}, errors.New("unexpected sync response payload")
	}
	return flat, nil
}

func formatAPIError(status int, reply []byte, token string) string {
	var parsed struct {
		Code  string          `json:"code"`
		Error json.RawMessage `json:"error"`
	}
	if json.Unmarshal(reply, &parsed) == nil && len(parsed.Error) > 0 {
		var nested struct {
			Code    string `json:"code"`
			Message string `json:"message"`
		}
		if json.Unmarshal(parsed.Error, &nested) == nil && (nested.Code != "" || nested.Message != "") {
			return scrubSecret(formatCodeMessage(status, nested.Code, nested.Message), token)
		}
		var plain string
		if json.Unmarshal(parsed.Error, &plain) == nil && plain != "" {
			return scrubSecret(formatCodeMessage(status, parsed.Code, plain), token)
		}
	}
	return fmt.Sprintf("HTTP %d", status)
}

func formatCodeMessage(status int, code, message string) string {
	switch {
	case code != "" && message != "":
		return fmt.Sprintf("HTTP %d (%s): %s", status, code, message)
	case message != "":
		return fmt.Sprintf("HTTP %d: %s", status, message)
	case code != "":
		return fmt.Sprintf("HTTP %d (%s)", status, code)
	default:
		return fmt.Sprintf("HTTP %d", status)
	}
}

func scrubSecret(text, secret string) string {
	if secret == "" {
		return text
	}
	return strings.ReplaceAll(text, secret, "[redacted]")
}
