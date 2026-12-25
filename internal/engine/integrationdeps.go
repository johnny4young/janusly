// Engine-built runtime seams for the integration-tool chokepoint: the
// credential gate (org-scoped lookup + SecretStore resolution + the
// org+credential rate limit), the usage recorder (one usage_events row
// per call, dropped silently on failure), and the guarded egress
// (executors.FetchHTTPTarget — the only door out). Built per node by the
// dispatcher, mirroring the memory-deps pattern.
package engine

import (
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"math/rand/v2"
	"os"
	"strconv"
	"sync"
	"time"

	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/objectstore"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/secretstore"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/storedobject"
	"github.com/johnny4young/janusly/internal/tools"
)

// resourceLockRetryDelay bounds the pause between advisory-lock attempts;
// the wait is jittered so contending workers do not retry in lockstep.
const resourceLockRetryDelay = 40 * time.Millisecond

// acquireResourceLock takes a session advisory lock on lockKey without
// pinning a pooled connection while it waits. A blocking pg_advisory_lock
// held one connection per waiting caller, so N contending callers on a pool
// of fewer than N connections starved the lock holder of the connection its
// own work needed and every waiter timed out (12 sheet.append writers on the
// 4-connection CI pool). Each attempt tries the lock and returns the
// connection on a miss; only the holder keeps one until release.
func acquireResourceLock(ctx context.Context, pool *pgxpool.Pool, lockKey string) (func(), string) {
	for {
		connection, err := pool.Acquire(ctx)
		if err != nil {
			return nil, "resource lock unavailable"
		}
		var locked bool
		if err := connection.QueryRow(ctx,
			`SELECT pg_try_advisory_lock(hashtextextended($1, 0))`, lockKey).Scan(&locked); err != nil {
			connection.Release()
			return nil, "resource lock unavailable"
		}
		if locked {
			var once sync.Once
			return func() {
				once.Do(func() {
					releaseCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
					defer cancel()
					if _, err := connection.Exec(releaseCtx,
						`SELECT pg_advisory_unlock(hashtextextended($1, 0))`, lockKey); err != nil {
						// Never return a connection that may still own a session
						// advisory lock to the pool.
						_ = connection.Conn().Close(releaseCtx)
					}
					connection.Release()
				})
			}, ""
		}
		connection.Release()
		delay := resourceLockRetryDelay/2 + time.Duration(rand.Int64N(int64(resourceLockRetryDelay)))
		select {
		case <-ctx.Done():
			return nil, "resource lock unavailable"
		case <-time.After(delay):
		}
	}
}

// integrationEnvBound reads JANUSLY_<FAMILY>_RATE_LIMIT_PER_MIN.
func integrationEnvBound(family string, fallback int) int {
	raw := os.Getenv("JANUSLY_" + toUpperSnake(family) + "_RATE_LIMIT_PER_MIN")
	if raw == "" {
		return fallback
	}
	value, err := strconv.Atoi(raw)
	if err != nil || value < 1 {
		return fallback
	}
	return value
}

func toUpperSnake(family string) string {
	out := make([]rune, 0, len(family))
	for _, r := range family {
		if r >= 'a' && r <= 'z' {
			out = append(out, r-32)
		} else {
			out = append(out, r)
		}
	}
	return string(out)
}

// rateLimitPerMin resolves a family's per-minute ceiling. Catalogued families
// use orgconfig (tenant -> env -> default); uncatalogued families fall back to
// JANUSLY_<FAMILY>_RATE_LIMIT_PER_MIN.
func (e *Engine) rateLimitPerMin(ctx context.Context, orgID, family string, fallback int) int {
	key := family + ".rateLimitPerMin"
	if orgconfig.Get(key) != nil {
		cfgCtx, cancel := context.WithTimeout(ctx, 3*time.Second)
		defer cancel()
		return int(orgconfig.LoadNumber(cfgCtx, e.pool, orgID, key))
	}
	return integrationEnvBound(family, fallback)
}

// buildIntegrationDeps wires the chokepoint for one node execution.
func (e *Engine) buildIntegrationDeps(orgID, runID, nodeID string) *tools.IntegrationDeps {
	limiter := ratelimit.New(e.pool, ratelimit.Hooks{})
	deps := &tools.IntegrationDeps{DBPools: e.dbPools}
	deps.Gate = func(ctx context.Context, tool, credentialKind, credentialName string, rateLimitPerMin int) (string, string) {
		q := store.New(e.pool)
		credential, err := q.GetCredentialByName(ctx, store.GetCredentialByNameParams{
			OrgID: orgID, Kind: credentialKind, Name: credentialName,
		})
		if err != nil {
			return "", "credential not found: " + credentialName
		}
		if problem := credentialBindingProblem(credentialName, credential.ID, credential.UpdatedAt, credential.ExpiresAt, deps.PinnedCredentials, e.now().UTC()); problem != "" {
			return "", problem
		}
		secret := secretstore.ResolveCredentialSecretRef(ctx, q, orgID, credential.SecretRef)
		if secret == "" {
			// Deliberately generic — never echo the managed/legacy ref.
			return "", "credential secret missing for " + credentialName
		}
		// The bucket is org+credential-scoped: one noisy credential
		// cannot starve the tenant's other integrations.
		if err := limiter.Enforce(ctx, orgID, ratelimit.Options{
			Name: "tool." + tool + "." + credentialName, Max: rateLimitPerMin, Window: time.Minute,
		}); err != nil {
			return "", err.Error()
		}
		return secret, ""
	}
	*deps = tools.IntegrationDeps{
		DBPools: deps.DBPools, Gate: deps.Gate,
		Record: func(tool, credentialName string, ok bool, statusCode int, errMessage string, latencyMs int) {
			metadata := map[string]any{
				"credentialName": credentialName, "ok": ok, "latencyMs": latencyMs, "nodeId": nodeID,
			}
			if statusCode > 0 {
				metadata["statusCode"] = statusCode
			}
			if errMessage != "" {
				metadata["error"] = errMessage
			}
			e.recordUsage(orgID, runID, "tool."+tool, metadata)
		},
		Post: func(ctx context.Context, url string, headers map[string]string, body []byte) (int, string, string) {
			// Integration writes never follow redirects: a 307/308 would
			// replay the body (webhook HMAC headers included) to a target
			// the caller did not sign for. The 3xx surfaces as the result.
			result, err := executors.FetchHTTPTarget(ctx, url, executors.FetchOptions{
				Method: "POST", Headers: headers, Body: body, DisableRedirects: true,
			})
			if err != nil {
				return 0, "", err.Error()
			}
			return result.StatusCode, result.Body, ""
		},
		Fetch: func(ctx context.Context, method, url string, headers map[string]string, body []byte, maxResponseBytes int) (int, string, string) {
			// PagerDuty requests carry a bearer token and PUT/POST bodies. Do not
			// replay either across a provider redirect; the caller must target the
			// configured regional API host directly.
			result, err := executors.FetchHTTPTarget(ctx, url, executors.FetchOptions{
				Method: method, Headers: headers, Body: body, MaxResponseBytes: maxResponseBytes,
				DisableRedirects: true,
			})
			if err != nil {
				return 0, "", err.Error()
			}
			return result.StatusCode, result.Body, ""
		},
		RateLimit: func(ctx context.Context, bucket string, perMin int) string {
			if err := limiter.Enforce(ctx, orgID, ratelimit.Options{
				Name: bucket, Max: perMin, Window: time.Minute,
			}); err != nil {
				return err.Error()
			}
			return ""
		},
		Email: func() tools.EmailSettings {
			ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			defer cancel()
			values := orgconfig.LoadValuesWithSources(ctx, e.pool, orgID, "email.provider", "email.from", "email.credential", "email.cloudflareAccountId")
			provider, _ := values["email.provider"].Value.(string)
			from, _ := values["email.from"].Value.(string)
			credential, _ := values["email.credential"].Value.(string)
			account := values["email.cloudflareAccountId"]
			accountID, _ := account.Value.(string)
			return tools.EmailSettings{
				Provider: provider, From: from, Credential: credential,
				CloudflareAccountID: accountID, CloudflareAccountIDFromEnv: account.Source == "env",
			}
		},
		PdfKey: func(filename string) string {
			return "orgs/" + orgID + "/pdf/" + e.newID() + "/" + filename
		},
		StoreRunObject: func(ctx context.Context, key string, body []byte, contentType string) objectstore.PutResult {
			result, err := storedobject.Put(ctx, store.New(e.pool), storedobject.Owner{OrgID: orgID, RunID: runID}, key, body, contentType)
			if err != nil {
				slog.WarnContext(ctx, "run file not stored", "runId", runID, "error", err)
			}
			return result
		},
		OrgID: func() string { return orgID },
		Lock: func(ctx context.Context, resource string) (func(), string) {
			return acquireResourceLock(ctx, e.pool, orgID+"\x1f"+resource)
		},
		RateLimitPerMin: func(family string, fallback int) int {
			return e.rateLimitPerMin(context.Background(), orgID, family, fallback)
		},
	}
	return deps
}

// ExecuteIntegrationTool routes API-level delivery surfaces through the same
// credential, rate-limit, usage, and guarded-egress chokepoint as workflow
// tool nodes. Route callers provide no node id because the usage belongs to
// the run-level operation rather than a run_nodes execution.
func (e *Engine) ExecuteIntegrationTool(
	ctx context.Context,
	orgID, runID, name string,
	input map[string]any,
) map[string]any {
	// Nobody approves a system delivery, so a tool the org lists never runs here.
	policy, err := e.ToolApprovalPolicy(ctx, orgID)
	if err != nil {
		return map[string]any{"ok": false, "code": "TOOL_APPROVAL_POLICY_UNAVAILABLE", "retryable": true,
			"error": "The tool approval policy could not be read; try again"}
	}
	if policy[name] {
		return map[string]any{"ok": false, "code": "TOOL_APPROVAL_REQUIRED",
			"error": fmt.Sprintf("%s needs a person's approval and cannot be sent from here", name)}
	}
	return tools.ExecuteIntegrationTool(ctx, name, input, e.buildIntegrationDeps(orgID, runID, ""))
}

// recordUsage writes one usage event. Telemetry never breaks the caller, so
// errors drop silently.
func (e *Engine) recordUsage(orgID, runID, metric string, metadata map[string]any) {
	metadataJSON, err := json.Marshal(metadata)
	if err != nil {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_ = store.New(e.pool).InsertUsageEvent(ctx, store.InsertUsageEventParams{
		ID: e.newID(), OrgID: orgID,
		RunID:    pgtype.Text{String: runID, Valid: runID != ""},
		Metric:   metric,
		Quantity: 1, Metadata: metadataJSON,
	})
}
