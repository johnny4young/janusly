package engine

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/secretstore"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/tools"
)

// templateSecretKind is the only credential kind {{secret.X}} resolves, so an
// admin opts each credential in. httpCredentialKind is additionally eligible
// for explicit http.auth bindings; other kinds stay pinned to their tools.
const (
	templateSecretKind = "template_secret"
	httpCredentialKind = "http_credential"
	// httpAuthUsageMetric is read by the credential health query.
	httpAuthUsageMetric        = "http.auth"
	defaultHTTPRateLimitPerMin = 600
)

// errTemplateSecretUnavailable keeps a store or key outage distinct from a
// missing secret without echoing any reference.
var errTemplateSecretUnavailable = errors.New("secret store unavailable")

// templateSecretLookup resolves {{secret.X}} for one node render against the
// claim's organization. A name resolves only when exactly one unexpired
// credential of templateSecretKind matches it case-insensitively.
type templateSecretLookup struct {
	ctx      context.Context
	queries  *store.Queries
	orgID    string
	now      time.Time
	resolved map[string]string
	err      error
}

func (e *Engine) newTemplateSecretLookup(ctx context.Context, orgID string) *templateSecretLookup {
	return &templateSecretLookup{
		ctx: ctx, queries: store.New(e.pool), orgID: orgID,
		now: e.now().UTC(), resolved: map[string]string{},
	}
}

// find receives the UPPERCASED name the renderer passes; false is the
// renderer's hard "Missing secret" failure.
func (l *templateSecretLookup) find(name string) (string, bool) {
	if value, ok := l.resolved[name]; ok {
		return value, true
	}
	// Reserved platform names read as unset, as they do for env refs.
	if l.err != nil || strings.HasPrefix(name, "JANUSLY_") {
		return "", false
	}
	rows, err := l.queries.ListTemplateSecretCredentials(l.ctx, store.ListTemplateSecretCredentialsParams{
		OrgID: l.orgID, Kind: templateSecretKind, UpperName: name,
	})
	if err != nil {
		l.err = errTemplateSecretUnavailable
		return "", false
	}
	if len(rows) != 1 || (rows[0].ExpiresAt != nil && !rows[0].ExpiresAt.After(l.now)) {
		return "", false
	}
	value, err := secretstore.ResolveCredentialSecretRefWithError(l.ctx, l.queries, l.orgID, rows[0].SecretRef)
	if err != nil {
		l.err = errTemplateSecretUnavailable
		return "", false
	}
	// A value below the redaction floor could not be scrubbed from outputs.
	if len(value) < grammar.MinRedactedLength {
		return "", false
	}
	l.resolved[name] = value
	return value, true
}

// resolveHTTPCredential resolves an org-scoped vault credential for an HTTP
// node's auth block, accepting only http_credential or template_secret kinds.
func (e *Engine) resolveHTTPCredential(ctx context.Context, orgID, name string, pinned map[string]tools.CredentialRevision) (string, error) {
	q := store.New(e.pool)
	row, err := q.GetCredentialByOrgName(ctx, store.GetCredentialByOrgNameParams{OrgID: orgID, Name: name})
	if err != nil {
		return "", fmt.Errorf("HTTP auth credential not found: %s", name)
	}
	if row.Kind != httpCredentialKind && row.Kind != templateSecretKind {
		return "", fmt.Errorf("credential %q has kind %q; HTTP auth requires kind %q or %q", name, row.Kind, httpCredentialKind, templateSecretKind)
	}
	if problem := credentialBindingProblem(name, row.ID, row.UpdatedAt, row.ExpiresAt, pinned, e.now().UTC()); problem != "" {
		return "", errors.New(problem)
	}
	value, err := secretstore.ResolveCredentialSecretRefWithError(ctx, q, orgID, row.SecretRef)
	if err != nil {
		return "", errTemplateSecretUnavailable
	}
	value = strings.TrimSpace(value)
	if value == "" || strings.ContainsAny(value, "\r\n") {
		return "", fmt.Errorf("HTTP auth credential %q has an invalid secret value", name)
	}
	if len(value) < grammar.MinRedactedLength {
		return "", fmt.Errorf("credential secret missing or too short for %s", name)
	}
	if limit := e.rateLimitPerMin(ctx, orgID, "http", defaultHTTPRateLimitPerMin); limit > 0 {
		limiter := ratelimit.New(e.pool, ratelimit.Hooks{})
		if e.now != nil {
			limiter.SetNow(e.now)
		}
		if err := limiter.Enforce(ctx, orgID, ratelimit.Options{
			Name: "http.auth." + name, Max: limit, Window: time.Minute,
		}); err != nil {
			if limitErr, ok := errors.AsType[*ratelimit.LimitError](err); ok {
				return "", &executors.ExecErrorShape{
					Name:       "HTTPRateLimitError",
					Code:       "HTTP_AUTH_RATE_LIMITED",
					StatusCode: 429,
					Message:    limitErr.Error(),
					Details: map[string]any{
						"bucket":        limitErr.Bucket,
						"retryAfterSec": limitErr.RetryAfterSec,
					},
					WriteSide: false,
				}
			}
			return "", err
		}
	}
	return value, nil
}

// recordHTTPAuthUsage logs one HTTP auth resolution so credential health
// shows when the credential was last used and why it last failed.
func (e *Engine) recordHTTPAuthUsage(orgID, runID, nodeID, name string, resolveErr error) {
	metadata := map[string]any{"credentialName": name, "ok": resolveErr == nil, "nodeId": nodeID}
	if resolveErr != nil {
		metadata["error"] = resolveErr.Error()
	}
	e.recordUsage(orgID, runID, httpAuthUsageMetric, metadata)
}

// credentialBindingProblem applies the approval pin and expiry checks every
// credential consumer shares. An approved call may only use the revision it
// was bound to; one it did not name, or named while absent, changes the call.
func credentialBindingProblem(name, id string, updatedAt time.Time, expiresAt *time.Time, pinned map[string]tools.CredentialRevision, now time.Time) string {
	if pinned != nil {
		expected, ok := pinned[name]
		if !ok || id != expected.ID || !updatedAt.Equal(expected.UpdatedAt) {
			return "credential changed after approval: " + name
		}
	}
	if expiresAt != nil && !expiresAt.After(now) {
		return "credential expired: " + name
	}
	return ""
}
