// The v1 API surface, shaped against captured reference goldens
// (conformance/goldens/node): every response wraps in the
// {apiVersion, requestId, data|error} envelope with an X-Request-Id header;
// unknown and cross-org runs are an indistinguishable 403 runs_forbidden;
// error bodies carry {code, message, params?}. Dev auth mirrors the
// contract's dev-header mode: x-org-id / x-user-id.
package httpapi

import (
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/authoring"
	"github.com/johnny4young/janusly/internal/authpolicy"
	"github.com/johnny4young/janusly/internal/browsersession"
	"github.com/johnny4young/janusly/internal/config"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/httpapi/agentclients"
	"github.com/johnny4young/janusly/internal/httpapi/agentsessions"
	"github.com/johnny4young/janusly/internal/httpapi/externalruntime"
	"github.com/johnny4young/janusly/internal/httpapi/oauth"
	"github.com/johnny4young/janusly/internal/httpapi/publishrequests"
	"github.com/johnny4young/janusly/internal/httpapi/runmap"
	"github.com/johnny4young/janusly/internal/httpapi/scim"
	"github.com/johnny4young/janusly/internal/mcpclient"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/webdist"
	"github.com/johnny4young/janusly/internal/workos"
)

type workosClient interface {
	BuildAuthorizeURL(connectionID, redirectURI, state string) (string, error)
	ExchangeCode(context.Context, string, string) (workos.Profile, error)
}

type readinessProbe func(context.Context) error

const readinessTimeout = time.Second

func writeOperationalStatus(w http.ResponseWriter, status int, ok bool) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	if ok {
		_, _ = w.Write([]byte(`{"ok":true}`))
		return
	}
	_, _ = w.Write([]byte(`{"ok":false}`))
}

func healthzHandler(w http.ResponseWriter, _ *http.Request) {
	writeOperationalStatus(w, http.StatusOK, true)
}

func readyzHandler(timeout time.Duration, probe readinessProbe) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if probe == nil {
			writeOperationalStatus(w, http.StatusServiceUnavailable, false)
			return
		}
		ctx, cancel := context.WithTimeout(r.Context(), timeout)
		defer cancel()
		if err := probe(ctx); err != nil {
			writeOperationalStatus(w, http.StatusServiceUnavailable, false)
			return
		}
		writeOperationalStatus(w, http.StatusOK, true)
	}
}

// V1Server owns the /v1 route surface over one engine and pool.
type V1Server struct {
	authoringExperienceEnabled bool
	authoringExperienceMode    config.AuthoringExperienceMode
	experienceReader           authoring.ExperienceReader
	audit                      audit.Writer
	engine                     *engine.Engine
	pool                       *pgxpool.Pool
	newID                      func() string
	hub                        *streamHub
	routeAuthz                 map[string]routeGate
	startRunLimit              ratelimit.Options
	statusPages                statusPageCache
	resolver                   *auth.Resolver
	authPolicy                 *authpolicy.Evaluator
	limiter                    *ratelimit.Limiter
	limiterTracker             *ratelimit.Tracker
	queueCache                 *queueHealthCache
	mcp                        *mcpclient.Client
	workos                     workosClient
	feedbackMemory             *feedbackMemoryPool
	oauthIssuer                string
	serverDone                 <-chan struct{}
	streamShutdownDone         <-chan struct{}
	evidenceAuditLimit         int
	evidenceAuditQuery         evidenceAuditQueryFn
}

// V1ServerOptions describes process-owned audit policy and feedback-memory work.
// Feedback-memory validation is
// repeated at the HTTP construction boundary so tests and future embedders
// cannot accidentally bypass the bounded runtime configuration.
type V1ServerOptions struct {
	// AuthoringExperienceEnabled is an explicit process gate, disabled by default.
	AuthoringExperienceEnabled bool
	// AuthoringExperienceMode defaults to off and does not enable the registry.
	AuthoringExperienceMode config.AuthoringExperienceMode
	// ExperienceReader is a process-owned scoped source reader, not a provider.
	ExperienceReader authoring.ExperienceReader
	// Audit carries the immutable process serialization policy.
	Audit                       audit.Writer
	FeedbackMemoryWorkers       int
	FeedbackMemoryQueueCapacity int
	FeedbackMemoryTaskTimeout   time.Duration
	Logger                      *slog.Logger
	// Supervise runs a named background loop under the process's sweep
	// group, so the stream hub restarts on panic and drains before pools
	// close like every other loop. nil (tests, ad-hoc handlers) falls back
	// to an owned goroutine that shutdown joins.
	Supervise func(name string, fn func(ctx context.Context))
	// StartRateLimitPerMinute bounds POST /v1/start per organization; 0
	// resolves JANUSLY_START_RATE_LIMIT_PER_MIN or the default.
	StartRateLimitPerMinute int
	// MCPHandler, when set, serves remote MCP at /mcp. It authenticates agent
	// tokens itself, so it bypasses the API's resolver chain.
	MCPHandler http.Handler
	// AgentHookHandler, when set, serves the hooks bridge ingest. Like
	// MCPHandler it authenticates agent tokens itself.
	AgentHookHandler http.Handler
	// AgentGateOpenHandler and AgentGatePollHandler serve the bridge's gate
	// requests under the same rules.
	AgentGateOpenHandler http.Handler
	AgentGatePollHandler http.Handler
	// OAuthIssuer, when set, mounts the OAuth authorization server for remote
	// MCP under this public base URL.
	OAuthIssuer string
	// ShutdownCtx, when cancelled, signals long-lived SSE streams to exit cleanly
	// so http.Server.Shutdown does not block until its deadline.
	ShutdownCtx context.Context
	// Limiter and LimiterTracker, when set, share the process-wide rate limiter
	// and degradation tracker across API, engine, and MCP surfaces. Nil creates
	// server-local defaults.
	Limiter        *ratelimit.Limiter
	LimiterTracker *ratelimit.Tracker
	// rateLimitNow is the package-local fixed-window clock seam for tests.
	rateLimitNow func() time.Time
}

// NewV1HandlerWithOptions builds the production surface with explicitly
// validated background-work bounds. Shutdown must run before either database
// pool closes because accepted tasks retain the API pool.
func NewV1HandlerWithOptions(
	eng *engine.Engine,
	pool *pgxpool.Pool,
	options V1ServerOptions,
) (http.Handler, func(context.Context) error, error) {
	return newV1HandlerWithWorkOS(eng, pool, workos.NewFromEnv(), options)
}

func newV1HandlerWithWorkOS(
	eng *engine.Engine,
	pool *pgxpool.Pool,
	client workosClient,
	options V1ServerOptions,
) (http.Handler, func(context.Context) error, error) {
	experienceMode, modeErr := config.ResolveAuthoringExperienceMode(string(options.AuthoringExperienceMode))
	if modeErr != nil {
		return nil, nil, modeErr
	}
	feedbackMemory, err := newFeedbackMemoryPool(feedbackMemoryPoolOptions{
		workers:       options.FeedbackMemoryWorkers,
		queueCapacity: options.FeedbackMemoryQueueCapacity,
		taskTimeout:   options.FeedbackMemoryTaskTimeout,
		logger:        options.Logger,
	})
	if err != nil {
		return nil, nil, fmt.Errorf("feedback memory pool options: %w", err)
	}
	serverCtx, cancelServer := context.WithCancel(context.Background())
	var streamShutdownDone <-chan struct{}
	if options.ShutdownCtx != nil {
		streamShutdownDone = options.ShutdownCtx.Done()
	}
	server := &V1Server{
		authoringExperienceEnabled: options.AuthoringExperienceEnabled,
		authoringExperienceMode:    experienceMode,
		experienceReader:           options.ExperienceReader,
		engine:                     eng, pool: pool, audit: options.Audit, resolver: auth.NewResolver(pool, auth.ConfigFromEnv()),
		oauthIssuer: options.OAuthIssuer,
		newID:       uuid.NewString, hub: newStreamHub(), workos: client, feedbackMemory: feedbackMemory,
		serverDone: serverCtx.Done(), streamShutdownDone: streamShutdownDone,
	}
	if server.experienceReader == nil {
		server.experienceReader = server.experienceRegistry()
	}
	server.authPolicy = authpolicy.New(pool, options.Audit)
	server.resolver.SetPolicyEvaluator(func(ctx context.Context, input auth.PolicyInput) bool {
		return server.authPolicy.Evaluate(ctx, authpolicy.Input{
			OrgID: input.OrgID, UserID: input.UserID, Email: input.Email, Mode: input.Mode,
		}).Allowed
	})
	if options.LimiterTracker != nil {
		server.limiterTracker = options.LimiterTracker
	} else {
		server.limiterTracker = ratelimit.NewTracker(pool, options.Audit)
	}
	if options.Limiter != nil {
		server.limiter = options.Limiter
	} else {
		server.limiter = ratelimit.New(pool, ratelimit.Hooks{
			OnError: server.limiterTracker.RecordError, OnSuccess: server.limiterTracker.RecordRecovery,
		})
	}
	if options.rateLimitNow != nil {
		server.limiter.SetNow(options.rateLimitNow)
	}
	server.queueCache = &queueHealthCache{read: server.readQueueSnapshot}
	server.mcp = mcpclient.New(pool, server.limiter, server.audit)
	// The hub reconnects on connection loss itself; supervision is what turns
	// a panic into a logged restart instead of a silent degradation to the
	// poll fallback, and what makes shutdown wait for the hijacked LISTEN
	// connection to be released before the pool closes.
	runHub := func(ctx context.Context) {
		for ctx.Err() == nil && serverCtx.Err() == nil {
			server.hub.listen(ctx, pool)
			select {
			case <-time.After(time.Second):
			case <-ctx.Done():
				return
			case <-serverCtx.Done():
				return
			}
		}
	}
	hubDone := make(chan struct{})
	hubLogger := options.Logger
	if options.Supervise != nil {
		close(hubDone)
		options.Supervise("stream-hub", runHub)
	} else {
		go func() {
			defer close(hubDone)
			defer func() {
				if cause := recover(); cause != nil && hubLogger != nil {
					hubLogger.Error("stream hub panic recovered", "panic", cause)
				}
			}()
			runHub(serverCtx)
		}()
	}
	server.routeAuthz = newRouteAuthz()
	server.startRunLimit = startRateLimit(options.StartRateLimitPerMinute)
	mux := http.NewServeMux()
	server.mountAPIRoutes(mux)
	if options.MCPHandler != nil {
		// One pattern per method: a method-less "/mcp" conflicts with "GET /".
		for _, method := range []string{"POST", "GET", "DELETE"} {
			mux.Handle(method+" /mcp", options.MCPHandler)
		}
	}
	if options.AgentHookHandler != nil {
		mux.Handle("POST "+hookwire.Path, options.AgentHookHandler)
	}
	if options.AgentGateOpenHandler != nil && options.AgentGatePollHandler != nil {
		mux.Handle("POST "+hookwire.GatesPath, options.AgentGateOpenHandler)
		mux.Handle("GET "+hookwire.GatesPath+"/{gateId}/decision", options.AgentGatePollHandler)
	}

	// The embedded Vite bundle rides the mux's own catch-all: every unmatched
	// GET serves a static asset or the SPA shell. API patterns above always win
	// by specificity, and static content is public by design.
	mux.Handle("GET /", webdist.Handler())
	shutdown := func(ctx context.Context) error {
		cancelServer()
		// Join the unsupervised hub (supervised ones drain with the runner).
		select {
		case <-hubDone:
		case <-ctx.Done():
			return fmt.Errorf("stream hub did not stop before shutdown deadline: %w", ctx.Err())
		}
		return server.feedbackMemory.shutdown(ctx)
	}
	// Browser headers resolve the request id first; the telemetry wrapper
	// inside them records metrics, one server span and the access log line.
	return WithBrowserHeaders(withRequestTelemetry(mux, options.Logger)), shutdown, nil
}

// mountAPIRoutes registers every API pattern without the SPA catch-all.
// Tests can therefore ask the real ServeMux whether a browser call resolves;
// the production handler mounts the static catch-all only after this method.
func (s *V1Server) mountAPIRoutes(mux *http.ServeMux) {
	// Every mount owns its table: the constructor seeds it, and a bare
	// server built by a test gets the same base rather than a nil-map panic.
	if s.routeAuthz == nil {
		s.routeAuthz = newRouteAuthz()
	}
	mux.HandleFunc("GET /healthz", healthzHandler)
	mux.HandleFunc("GET /readyz", readyzHandler(readinessTimeout, s.pool.Ping))
	// Public generated contract. Exact mux patterns win before the embedded
	// SPA catch-all and the bytes are the same artifact `make ci` drift-checks.
	mux.HandleFunc("GET /v1/openapi.json", serveOpenAPI)
	// Legacy public health — the web's OperationsPage polls this every 20s.
	// Public-safe shape from the contract: no raw bucket/error/key detail.
	// rateLimiter is the degradation tracker's public snapshot; queue
	// reflects a real bounded DB probe.
	mux.HandleFunc("GET /health", func(w http.ResponseWriter, r *http.Request) {
		ctx, cancel := context.WithTimeout(r.Context(), 2*time.Second)
		defer cancel()
		w.Header().Set("Content-Type", "application/json")
		payload, _ := json.Marshal(map[string]any{
			"ok":          true,
			"rateLimiter": s.limiterTracker.Public(),
			"queue":       s.publicQueueHealth(ctx),
		})
		_, _ = w.Write(payload)
	})
	// Org-config read: the full closed catalog with layered effective
	// values (tenant row → env → default) and provenance per key.
	mux.HandleFunc("GET /org/config", s.auth(func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.listOrgConfigCore(r, rc))
	}))
	s.route(mux, "POST /v1/workflows/save", routeGate{auth.RoleEditor, "workflows.write"}, s.saveWorkflow)
	s.route(mux, "POST /v1/workflows/rollback", routeGate{auth.RoleEditor, "workflows.write"}, s.rollbackWorkflow)
	s.route(mux, "POST /v1/workflows/readiness", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.readinessCore(r, rc))
	})
	s.route(mux, "POST /workflows/readiness", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.readinessCore(r, rc))
	})
	s.route(mux, "POST /v1/validate", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.validateCore(r, rc))
	})
	s.route(mux, "POST /validate", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.validateCore(r, rc))
	})
	s.route(mux, "POST /workflows/{id}/resume", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.resumeWorkflowCore(r, rc, r.PathValue("id")))
	})
	s.route(mux, "POST /v1/workflows/{id}/resume", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.resumeWorkflowCore(r, rc, r.PathValue("id")))
	})
	s.route(mux, "POST /workflows/{id}/pause", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.pauseWorkflowCore(r, rc, r.PathValue("id")))
	})
	s.route(mux, "POST /v1/workflows/{id}/pause", routeGate{auth.RoleEditor, "workflows.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.pauseWorkflowCore(r, rc, r.PathValue("id")))
	})
	s.route(mux, "GET /v1/workflows", routeGate{auth.RoleViewer, "workflows.read"}, s.listWorkflows)
	s.route(mux, "GET /v1/workflows/latest", routeGate{auth.RoleViewer, "workflows.read"}, s.latestWorkflowVersion)
	s.route(mux, "GET /v1/workflows/versions", routeGate{auth.RoleViewer, "workflows.read"}, s.listWorkflowVersions)
	s.route(mux, "GET /v1/workflows/versions/{versionId}", routeGate{auth.RoleViewer, "workflows.read"}, s.workflowVersionSnapshot)
	s.route(mux, "POST /v1/start", routeGate{auth.RoleEditor, "runs.start"}, s.startRun)
	s.route(mux, "POST /triggers/webhook/ingest", routeGate{auth.RoleEditor, "triggers.ingest"}, s.ingestWebhookBySelector)
	s.route(mux, "POST /v1/webhooks/{workflowId}", routeGate{auth.RoleEditor, "triggers.ingest"}, s.ingestWebhook)
	s.route(mux, "POST /v1/triggers/email/ingest", routeGate{auth.RoleEditor, "triggers.ingest"}, s.ingestEmail)
	s.route(mux, "POST /v1/triggers/file/ingest", routeGate{auth.RoleEditor, "triggers.ingest"}, s.ingestFileDropped)
	s.route(mux, "POST /v1/triggers/mcp/ingest", routeGate{auth.RoleEditor, "triggers.ingest"}, s.ingestMcpEvent)
	s.route(mux, "GET /v1/run", routeGate{auth.RoleViewer, "runs.read"}, s.getRun)
	s.route(mux, "GET /v1/status", routeGate{auth.RoleViewer, "runs.read"}, s.getRun)
	s.route(mux, "GET /v1/runs", routeGate{auth.RoleViewer, "runs.read"}, s.listRuns)
	s.route(mux, "POST /v1/resume", routeGate{auth.RoleEditor, "runs.start"}, s.resumeRun)
	s.route(mux, "POST /v1/run/cancel", routeGate{auth.RoleEditor, "runs.cancel"}, s.cancelRun)
	s.mountDLQContractRoutes(mux)
	s.route(mux, "GET /v1/dlq", routeGate{auth.RoleViewer, "dlq.read"}, s.listDeadLetters)
	s.route(mux, "POST /runs/redrive", routeGate{auth.RoleEditor, "runs.start"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.runsRedriveCore(r, rc))
	})
	s.route(mux, "POST /v1/runs/redrive", routeGate{auth.RoleEditor, "runs.start"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.runsRedriveCore(r, rc))
	})
	s.route(mux, "GET /v1/recovery/metrics", routeGate{auth.RoleViewer, "dlq.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.recoveryMetricsCore(r, rc))
	})
	s.route(mux, "GET /recovery/metrics", routeGate{auth.RoleViewer, "dlq.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.recoveryMetricsCore(r, rc))
	})
	s.route(mux, "GET /v1/dlq/clusters", routeGate{auth.RoleViewer, "dlq.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.clustersCore(r, rc))
	})
	s.route(mux, "GET /dlq/clusters", routeGate{auth.RoleViewer, "dlq.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeUnversioned(w, s.clustersCore(r, rc))
	})
	s.route(mux, "POST /v1/dlq/redrive", routeGate{auth.RoleEditor, "dlq.replay"}, s.redrive)
	s.route(mux, "POST /v1/dlq/replay", routeGate{auth.RoleEditor, "dlq.replay"}, s.replayAlias)
	s.route(mux, "GET /runs/{runId}/stream", routeGate{auth.RoleViewer, "runs.read"}, s.streamRun)
	mux.HandleFunc("GET /auth/context", s.identity(s.authContext))
	// The AI Studio's tool catalog; the web calls it through /v1.
	mux.HandleFunc("GET /v1/tools", s.auth(func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeV1Data(w, rc.id, executors.SharedToolRegistry().CatalogEntries())
	}))
	mux.HandleFunc("GET /tools", s.auth(func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(executors.SharedToolRegistry().CatalogEntries())
	}))
	s.unversionedRoutes(mux)
	s.mountCampaignRoutes(mux)
	s.mountMemberRoutes(mux)
	s.mountRoleRoutes(mux)
	s.mountAuditRoutes(mux)
	s.mountOrgConfigRoutes(mux)
	s.mountRunUsageRoutes(mux)
	s.mountRunComparisonRoutes(mux)
	s.mountSystemHealthRoutes(mux)
	s.mountAiGenerateRoutes(mux)
	s.mountAuthoringRoutes(mux)
	s.mountOperationsRoutes(mux)
	s.mountPromptRoutes(mux)
	s.mountMcpRoutes(mux)
	s.mountValidateFixRoutes(mux)
	s.mountPlaybookRoutes(mux)
	s.mountDrillRoutes(mux)
	s.mountFeedbackRoutes(mux)
	s.mountRecoveryItemRoutes(mux)
	s.mountRecoveryQueueRoutes(mux)
	s.mountBulkRecoveryRoutes(mux)
	s.mountRecoveryHomeRoutes(mux)
	s.mountAlertRoutes(mux)
	s.mountReportRoutes(mux)
	s.mountRolloutRoutes(mux)
	s.mountCredentialRoutes(mux)
	s.mountSlackInteractionRoutes(mux)
	externalruntime.Mount(mux, externalruntime.Deps{Pool: s.pool, Audit: s.audit, Routes: s})
	agentclients.Mount(mux, agentclients.Deps{Pool: s.pool, Audit: s.audit, Routes: s})
	publishrequests.Mount(mux, publishrequests.Deps{Pool: s.pool, Audit: s.audit, Engine: s.engine, Routes: s})
	runmap.Mount(mux, runmap.Deps{Pool: s.pool, Routes: s})
	agentsessions.Mount(mux, agentsessions.Deps{Audit: s.audit, Pool: s.pool, Routes: s})
	oauth.Mount(mux, oauth.Deps{
		Audit: s.audit, Pool: s.pool, Limiter: s.limiter, Routes: s, Issuer: s.oauthIssuer,
		MarkRoute: markRoutePattern,
	})
	s.mountUpstreamHealthRoutes(mux)
	s.mountAutoHealingRoutes(mux)
	s.mountProductSurfaceRoutes(mux)
	s.mountWorkflowHealthRoutes(mux)
	s.mountWorkflowMetadataRoutes(mux)
	s.mountInputPresetRoutes(mux)
	s.mountEvalRoutes(mux)
	scim.Mount(mux, scim.Deps{Pool: s.pool, Audit: s.audit, NewID: s.newID, Routes: s})
	s.mountF1SweepRoutes(mux)
	s.mountRunSearchRoutes(mux)
	s.mountStatusPageRoutes(mux)
	s.mountAiPatchRoutes(mux)
	s.mountAiSurfaceRoutes(mux)
	s.mountBillingRoutes(mux)
	s.mountReplayLabRoutes(mux)
	s.mountTriggerReplayRoutes(mux)
	s.mountRerunRoutes(mux)
	s.mountToolApprovalRoutes(mux)
	s.mountWriteKeyRoutes(mux)
	s.mountOrgCatalogRoutes(mux)
	s.mountDraftTestRoutes(mux)
	s.mountRecoveryReadRoutes(mux)
	s.mountSemanticRecoveryRoutes(mux)
	s.mountSsoRoutes(mux)
	s.mountBrowserSessionRoutes(mux)
	s.mountIdentityRoutes(mux)
	s.mountCausalRoutes(mux)
}

type v1Request struct {
	orgID  string
	userID string
	id     string
	// authContext carries mode/source/role for audit + permissions.
	authContext *auth.Context
}

type handlerFunc func(w http.ResponseWriter, r *http.Request, rc v1Request)

type identityRequest struct {
	userID   string
	id       string
	identity *auth.Identity
}

type identityHandlerFunc func(w http.ResponseWriter, r *http.Request, rc identityRequest)

func unsafeMethod(method string) bool {
	return method != http.MethodGet && method != http.MethodHead
}

func writeMiddlewareRejection(w http.ResponseWriter, r *http.Request, requestID string, rejection opResult) {
	if strings.HasPrefix(r.URL.Path, "/v1/") {
		writeVersioned(w, requestID, rejection)
	} else {
		writeUnversioned(w, rejection)
	}
}

func requireSessionCSRF(r *http.Request, mode auth.Mode) *opResult {
	if mode != auth.ModeJanuslySession || !unsafeMethod(r.Method) {
		return nil
	}
	if err := browsersession.RequireCSRF(r, isAllowedRequestOrigin); err != nil {
		rejection := opError(http.StatusForbidden, "server_request_failed", err.Error(), nil)
		return &rejection
	}
	return nil
}

// identity resolves only provider identity. It is intentionally incapable of
// producing an org scope and is restricted to the closed bootstrap registry.
func (s *V1Server) identity(next identityHandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		requestID := requestIDFrom(r)
		resolved, err := s.resolver.ResolveIdentity(r.Context(), r)
		if err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		if resolved == nil {
			writeUnversioned(w, opError(http.StatusUnauthorized, "server_request_failed",
				"Unauthorized: missing or invalid identity provider", nil))
			return
		}
		if !identityOnlyRoutes[r.Pattern] {
			writeUnversioned(w, opError(http.StatusInternalServerError, "route_not_registered",
				"route "+r.Pattern+" is mounted with identity but is not identity-only", nil))
			return
		}
		if rejection := requireSessionCSRF(r, resolved.Mode); rejection != nil {
			writeMiddlewareRejection(w, r, requestID, *rejection)
			return
		}
		next(w, r, identityRequest{userID: resolved.UserID, id: requestID, identity: resolved})
	}
}

// optionalIdentity is the signed-out browser probe: provider errors remain
// visible, but a missing/invalid provider is passed to the handler as nil.
func (s *V1Server) optionalIdentity(next identityHandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		requestID := requestIDFrom(r)
		resolved, err := s.resolver.ResolveIdentity(r.Context(), r)
		if err != nil {
			writeUnversioned(w, opError(http.StatusInternalServerError, "internal_error", "Internal error", nil))
			return
		}
		if !optionalIdentityRoutes[r.Pattern] {
			writeUnversioned(w, opError(http.StatusInternalServerError, "route_not_registered",
				"route "+r.Pattern+" is mounted with optional identity but is not registered", nil))
			return
		}
		next(w, r, identityRequest{userID: userIDOrEmpty(resolved), id: requestID, identity: resolved})
	}
}

func userIDOrEmpty(identity *auth.Identity) string {
	if identity == nil {
		return ""
	}
	return identity.UserID
}

// auth resolves provider identity through a real membership-authorized tenant
// context, then applies the closed role/permission registry.
func (s *V1Server) auth(next handlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		markRoutePattern(r)
		requestID := requestIDFrom(r)
		resolved, err := s.resolver.Resolve(r.Context(), r)
		if err != nil {
			writeV1Error(w, requestID, http.StatusInternalServerError, "internal_error",
				"Internal error", nil)
			return
		}
		if resolved == nil {
			// The contract's 401: message and code from the dispatcher's
			// curated-error path.
			writeV1Error(w, requestID, http.StatusUnauthorized, "server_request_failed",
				"Unauthorized: missing Supabase JWT or dev headers", nil)
			return
		}
		rc := v1Request{
			orgID: resolved.OrgID, userID: resolved.UserID, id: requestID,
			authContext: resolved,
		}
		// Central authorization: the matched mux pattern indexes the
		// annotated registry; role first, then permission — the
		// reference dispatcher's order. Wire-aware rejection bodies.
		if gate, gatedRoute := s.routeAuthz[r.Pattern]; gatedRoute {
			if rejection := s.checkGate(r, rc, gate); rejection != nil {
				if strings.HasPrefix(r.URL.Path, "/v1/") {
					writeVersioned(w, rc.id, *rejection)
				} else {
					writeUnversioned(w, *rejection)
				}
				return
			}
		} else if !authOnlyRoutes[r.Pattern] {
			// Fail CLOSED: an authenticated mount whose pattern is
			// in neither table is a missing registry entry, not a grant.
			rejection := opError(http.StatusInternalServerError, "route_not_registered",
				"route "+r.Pattern+" is mounted with auth but has no registry gate", nil)
			if strings.HasPrefix(r.URL.Path, "/v1/") {
				writeVersioned(w, rc.id, rejection)
			} else {
				writeUnversioned(w, rejection)
			}
			return
		}
		if rejection := requireSessionCSRF(r, resolved.Mode); rejection != nil {
			writeMiddlewareRejection(w, r, requestID, *rejection)
			return
		}
		next(w, r, rc)
	}
}
