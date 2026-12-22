// Command api boots Janusly: validated configuration, database pools,
// migration probe, and the public + internal HTTP servers, with a graceful
// shutdown that lets in-flight requests finish.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"net/http"
	"os"
	"os/signal"
	"slices"
	"strconv"
	"sync"
	"syscall"
	"time"

	"github.com/google/uuid"
	"github.com/prometheus/client_golang/prometheus"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/boot"
	"github.com/johnny4young/janusly/internal/buildinfo"
	"github.com/johnny4young/janusly/internal/catalogcli"
	"github.com/johnny4young/janusly/internal/config"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/hookbridge"
	"github.com/johnny4young/janusly/internal/hookwire"
	"github.com/johnny4young/janusly/internal/httpapi"
	"github.com/johnny4young/janusly/internal/httpapi/agentsessions"
	"github.com/johnny4young/janusly/internal/httpapi/oauth"
	"github.com/johnny4young/janusly/internal/mcpclient"
	"github.com/johnny4young/janusly/internal/mcpinstall"
	"github.com/johnny4young/janusly/internal/mcpserver"
	"github.com/johnny4young/janusly/internal/migrate"
	"github.com/johnny4young/janusly/internal/observability"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/secretstore"
	"github.com/johnny4young/janusly/internal/tokenhmac"
	"github.com/johnny4young/janusly/internal/tools"
	"github.com/johnny4young/janusly/internal/upstream"
	"github.com/johnny4young/janusly/internal/usage"
)

const (
	shutdownGrace            = 10 * time.Second
	feedbackMemoryDrainGrace = 5 * time.Minute
	serverReadHeaderTimeout  = 10 * time.Second
	serverReadTimeout        = 30 * time.Second
	serverIdleTimeout        = 2 * time.Minute
	serverMaxHeaderBytes     = 64 << 10
)

func newHTTPServer(addr string, handler http.Handler) *http.Server {
	return &http.Server{
		Addr:              addr,
		Handler:           handler,
		ReadHeaderTimeout: serverReadHeaderTimeout,
		ReadTimeout:       serverReadTimeout,
		IdleTimeout:       serverIdleTimeout,
		MaxHeaderBytes:    serverMaxHeaderBytes,
		// A process-wide WriteTimeout would terminate long-lived run SSE
		// streams. Non-streaming handlers own bounded contexts instead.
	}
}

// requireSigningSecret fails STARTUP when a production deployment has no
// dedicated token-signing secret. Without it the signer falls back to a
// constant that ships in the source tree, and the failure only surfaced
// lazily at the first token operation — long after the process began
// serving traffic. Same posture as the provenance gate above: refuse to
// start rather than run in an unverifiable configuration.
// refuseDevBypassInProduction stops a production boot when the SSO
// development escape hatch is set. It disables enforced SSO for real
// provider identities, so a value carried over from a staging
// environment would silently void an organization's SSO requirement for
// as long as the process runs. Loud at startup beats invisible at
// runtime; the evaluator ignores it in production regardless.
func refuseDevBypassInProduction(production bool) error {
	if production && os.Getenv("ALLOW_DEV_SSO_BYPASS") == "true" {
		return errors.New("ALLOW_DEV_SSO_BYPASS must not be set when JANUSLY_ENV=production")
	}
	return nil
}

func requireSigningSecret(production bool) error {
	return tokenhmac.ValidateStartup(production)
}

func requireBuildProvenance(production bool, identity buildinfo.Identity) error {
	if !production {
		return nil
	}
	if err := identity.Validate(); err != nil {
		return fmt.Errorf("production requires verified build provenance: %w", err)
	}
	return nil
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "hook" {
		os.Exit(runHook())
	}
	if len(os.Args) > 1 && os.Args[1] == "catalog" {
		os.Exit(runCatalog())
	}
	if len(os.Args) > 1 && os.Args[1] == "mcp" {
		os.Exit(runMCP())
	}
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, "fatal:", err)
		os.Exit(1)
	}
}

// runHook serves `janusly hook` inside an agent's hook runner: no
// configuration, database or logs. Observation-only hooks stay fail-open
// (exit 0), while `--gate` panics exit 2 to block and doctor/config exit 1.
func runHook() int {
	return runHookArgs(os.Args[2:], os.Stderr, func() int {
		return hookbridge.Main(context.Background(), os.Args[2:], os.Stdin, os.Stdout, os.Stderr, os.Getenv)
	})
}

func runHookArgs(args []string, stderr io.Writer, fn func() int) (code int) {
	defer func() {
		if recover() != nil {
			if len(args) > 0 && (args[0] == "doctor" || args[0] == "config") {
				code = 1
				return
			}
			if slices.Contains(args, "--gate") {
				if stderr != nil {
					_, _ = fmt.Fprintln(stderr, "janusly hook: internal error; blocking gated tool call")
				}
				code = 2
				return
			}
			code = 0
		}
	}()
	return fn()
}

// runCatalog serves `janusly catalog` without server configuration or database boot.
func runCatalog() int {
	return catalogcli.Main(context.Background(), os.Args[2:], os.Stdin, os.Stdout, os.Stderr, os.Getenv)
}

// runMCP serves `janusly mcp` without server configuration or database boot.
func runMCP() int {
	return mcpinstall.Main(os.Args[2:], os.Stdout, os.Stderr, os.Getenv)
}

func run() error {
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	identity, err := buildinfo.Current()
	if err != nil {
		return err
	}
	// The provenance command is deliberately database- and configuration-free:
	// CI verifies the finished bytes before publishing them, and operators can
	// inspect an artifact without granting it runtime credentials.
	if len(os.Args) > 1 && os.Args[1] == "provenance" {
		if err := identity.Validate(); err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(identity)
	}

	cfg, err := config.Load(nil)
	if err != nil {
		return err
	}
	// `janusly readyz` probes the serving process on the configured port so
	// the distroless image (no shell, no curl) can run its own healthcheck.
	if len(os.Args) > 1 && os.Args[1] == "readyz" {
		return probeReadiness(cfg.HTTPHost, cfg.Port)
	}
	if err := requireBuildProvenance(cfg.Production, identity); err != nil {
		return err
	}
	if err := requireSigningSecret(cfg.Production); err != nil {
		return err
	}
	if err := refuseDevBypassInProduction(cfg.Production); err != nil {
		return err
	}
	logger := boot.NewLogger()
	slog.SetDefault(logger)
	if configured, previousCount := tokenhmac.Status(); !configured {
		slog.Warn("signing secret not configured; using development fallback secret",
			"httpHost", cfg.HTTPHost, "allowDevSigningSecret", tokenhmac.DevFallbackExplicit())
	} else {
		slog.Info("signing secret configured", "previousKeys", previousCount)
	}

	// Tracing exports nothing unless console or OTLP/HTTP is explicitly selected.
	// Shutdown flushes the batch queue so spans are not dropped on SIGTERM.
	traceShutdown, err := observability.InitTracing(ctx)
	if err != nil {
		return err
	}
	defer func() {
		flushCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = traceShutdown(flushCtx)
	}()

	// Single-binary ops: `janusly migrate` applies the embedded goose
	// migrations and exits; the serving path refuses a stale schema.
	if len(os.Args) > 1 && os.Args[1] == "migrate" {
		if err := migrate.Up(ctx, cfg.DatabaseURL); err != nil {
			return err
		}
		logger.Info("migrations applied")
		return nil
	}
	// Only serving listens, so `migrate` keeps working on a wildcard bind.
	if err := tokenhmac.ValidateListener(cfg.HTTPHost); err != nil {
		return err
	}
	if err := migrate.AssertMigrated(ctx, cfg.DatabaseURL); err != nil {
		return err
	}
	// Secret Store boot probe: a malformed root key fails fast at deploy
	// time, not as the first credential write's 500. Unset stays legal
	// (legacy environment references only).
	if configured, err := secretstore.AssertCredentialRootKeyUsable(); err != nil {
		return err
	} else if !configured {
		slog.Info("credential root key not configured; managed secrets disabled (environment refs only)")
	}
	// Without Supabase configured,
	// production refuses to start unless dev headers are explicitly
	// allowed — never a silent anonymous fallback.
	if err := auth.ConfigFromEnv().BootError(); err != nil {
		return err
	}

	// Two pools, one truth from the load tests: API pollers and worker
	// transactions must not compete for the same connection budget.
	pool, err := boot.Connect(ctx, cfg.DatabaseURL, cfg.APIPoolSize, boot.PoolRoleAPI)
	if err != nil {
		return err
	}
	defer pool.Close()
	workerPool, err := boot.Connect(ctx, cfg.DatabaseURL, cfg.WorkerPoolSize, boot.PoolRoleWorker)
	if err != nil {
		return err
	}
	defer workerPool.Close()
	dbPools, err := tools.NewDBPools(cfg.DBToolMaxProcessPools)
	if err != nil {
		return err
	}
	// Registered before the runner: external tool pools drain after workers,
	// but before the runtime database pools close.
	defer func() {
		dbPools.Close()
		logger.Info("external database pools drained")
	}()
	if err := boot.ProbeMigrations(ctx, pool); err != nil {
		return err
	}
	// Process-global LLM telemetry recorder, registered before any
	// surface that could fire an LLM call.
	usage.SetRecorder(usage.NewDBRecorder(pool))
	logger.Info("boot", "http_host", cfg.HTTPHost, "port", cfg.Port, "internal_host", cfg.InternalHost,
		"internal_port", cfg.InternalPort,
		"build_verified", identity.Verified, "build_commit", identity.Commit,
		"build_tree", identity.Tree, "artifact_sha256", identity.ArtifactSHA256)

	// Janusly ships as one binary: public requests and supervised workers
	// share one lifecycle but use separately bounded database pools.
	persistence, err := grammar.NewPersister(cfg.PersistMaxBytes)
	if err != nil {
		return err
	}
	auditWriter := audit.NewWriter(persistence)
	eng := engine.New(workerPool, engine.WithReaper(cfg.Reaper), engine.WithPersistence(persistence), engine.WithDBPools(dbPools))
	prometheus.MustRegister(engine.NewQueueDepthCollector(pool))
	prometheus.MustRegister(engine.NewDeadLetterCollector(pool))
	prometheus.MustRegister(boot.NewPoolStatsCollector("api", pool))
	prometheus.MustRegister(boot.NewPoolStatsCollector("worker", workerPool))
	// Stable workflow queue series plus the OTel Resource rendered the
	// Prometheus way: a target_info
	// gauge carrying service name/namespace/instance.
	prometheus.MustRegister(engine.NewWorkflowQueueCollector(pool))
	prometheus.MustRegister(prometheus.NewGaugeFunc(prometheus.GaugeOpts{
		Name: "janusly_rate_limit_degraded_buckets",
		Help: "Rate-limiter buckets currently failing open in this process.",
	}, ratelimit.DegradedBucketCount))
	instanceID := resourceInstanceID()
	resourceInfo := prometheus.NewGauge(prometheus.GaugeOpts{
		Name: "target_info",
		Help: "OTel Resource identity for this process.",
		ConstLabels: prometheus.Labels{
			"service_name": "janusly", "service_namespace": "janusly",
			"service_instance_id": instanceID,
		},
	})
	resourceInfo.Set(1)
	prometheus.MustRegister(resourceInfo)
	dispatcher := eng.NewDispatcher(grammar.RenderOptions{})
	// Every background loop runs SUPERVISED: named start, panic →
	// recover + log + backoff restart (a sweep bug never takes the API
	// down), and one deterministic drain on shutdown BEFORE pools close.
	runner := boot.NewRunner(context.Background(), logger)
	runner.Go("workers", func(ctx context.Context) {
		_ = eng.RunWorkers(ctx, cfg.WorkerConcurrency, cfg.PollInterval, dispatcher.Execute, logger)
	})
	runner.Go("worker-heartbeat", func(ctx context.Context) {
		eng.RunWorkerHeartbeat(ctx, instanceID, cfg.WorkerConcurrency, identity.Commit, logger)
	})
	runner.Go(observability.SweepReplayCampaignPump, func(ctx context.Context) {
		eng.RunReplayCampaignPump(ctx, cfg.PollInterval, logger)
	})
	runner.Go(observability.SweepRetention, func(ctx context.Context) {
		eng.RunRetentionSweep(ctx, time.Hour, engine.RetentionDays(), logger)
	})
	runner.Go(observability.SweepUpstreamHealth, func(ctx context.Context) {
		upstream.RunSweep(ctx, pool, auditWriter, time.Minute, logger)
	})
	runner.Go(observability.SweepSubworkflowReconciler, func(ctx context.Context) {
		eng.RunSubworkflowTerminalReconciler(ctx, time.Minute, logger)
	})
	runner.Go(observability.SweepSchedule, func(ctx context.Context) {
		eng.RunScheduleSweep(ctx, 15*time.Second, logger)
	})
	runner.Go(observability.SweepAutoHealing, func(ctx context.Context) {
		eng.RunAutoHealingSweep(ctx, 5*time.Minute, logger)
	})
	runner.Go(observability.SweepCalibration, func(ctx context.Context) {
		eng.RunCalibrationLoop(ctx, 24*time.Hour, logger)
	})
	runner.Go(observability.SweepMemoryConsentPurge, func(ctx context.Context) {
		eng.RunMemoryConsentPurgeSweep(ctx, time.Hour, logger)
	})
	runner.Go(observability.SweepRunSummaryMemory, func(ctx context.Context) {
		eng.RunRunSummaryMemorySweep(ctx, time.Second, logger)
	})
	// Reaper cadence/threshold are env-tunable for HA deployments.
	runner.Go(observability.SweepStalledNodeReaper, func(ctx context.Context) {
		eng.StartReaper(ctx, logger)
	})
	defer runner.Shutdown()

	streamCtx, cancelStreams := context.WithCancel(context.Background())
	defer cancelStreams()

	var mcpHandler, hookHandler, gateOpenHandler, gatePollHandler http.Handler
	oauthIssuer := ""
	if cfg.MCPHTTP.Enabled {
		mcpTracker := ratelimit.NewTracker(pool, auditWriter)
		mcpLimiter := ratelimit.New(pool, ratelimit.Hooks{
			OnError: mcpTracker.RecordError, OnSuccess: mcpTracker.RecordRecovery,
		})
		agentHTTP := mcpserver.HTTPOptions{
			AllowedHosts: cfg.MCPHTTP.AllowedHosts, RefuseForwardedHTTP: cfg.MCPHTTP.RefuseForwardedHTTP, Logger: logger,
		}
		// With a public base URL, remote MCP also takes OAuth grants.
		if oauthIssuer = cfg.MCPHTTP.BaseURL; oauthIssuer != "" {
			agentHTTP.ResourceMetadataURL = oauth.ResourceMetadataURL(oauthIssuer)
		}
		mcpHandler = mcpserver.NewHTTPHandler(mcpserver.Deps{
			Audit: auditWriter, Engine: eng, Pool: pool, NewID: uuid.NewString,
			CatalogSource: mcpclient.New(pool, mcpLimiter, auditWriter), Limiter: mcpLimiter,
			WebBaseURL: os.Getenv("JANUSLY_WEB_BASE_URL"),
		}, agentHTTP)
		// The hooks bridge is the same remote agent surface: same switch,
		// transport rules and token checks.
		gateHub := agentsessions.NewGateHub()
		runner.Go("agent-gate-hub", func(ctx context.Context) {
			gateHub.Listen(ctx, pool)
		})
		hookAuth := mcpserver.Deps{Audit: auditWriter, Pool: pool, Limiter: mcpLimiter, Transport: "hooks", Logger: logger}
		hookDeps := agentsessions.IngestDeps{
			Pool: pool, Limiter: mcpLimiter, Logger: logger, NewID: uuid.NewString,
			ShutdownCtx: streamCtx, GateHub: gateHub,
			OnGateOpened: func(ctx context.Context, orgID string, payload map[string]any) {
				eng.DispatchAlert(ctx, orgID, "agent_gate.opened", payload)
			},
		}
		hookHandler = mcpserver.GuardAgentHTTP(mcpserver.AgentAuth(hookAuth, agentsessions.Ingest(hookDeps)), agentHTTP)
		gateOpenHandler = mcpserver.GuardAgentHTTP(mcpserver.AgentAuth(hookAuth, agentsessions.OpenGate(hookDeps)), agentHTTP)
		gatePollHandler = mcpserver.GuardAgentHTTP(mcpserver.AgentAuth(hookAuth, agentsessions.PollGate(hookDeps)), agentHTTP)
		logger.Info("remote mcp enabled", "path", "/mcp", "hooksPath", hookwire.Path, "allowedHosts", cfg.MCPHTTP.AllowedHosts)
	}
	publicAPI, shutdownPublicAPI, err := httpapi.NewV1HandlerWithOptions(eng, pool, httpapi.V1ServerOptions{
		MCPHandler:                  mcpHandler,
		AgentHookHandler:            hookHandler,
		AgentGateOpenHandler:        gateOpenHandler,
		AgentGatePollHandler:        gatePollHandler,
		OAuthIssuer:                 oauthIssuer,
		ShutdownCtx:                 streamCtx,
		AuthoringExperienceEnabled:  cfg.AuthoringExperienceEnabled,
		AuthoringExperienceMode:     cfg.AuthoringExperienceMode,
		Audit:                       auditWriter,
		FeedbackMemoryWorkers:       cfg.FeedbackMemoryWorkers,
		FeedbackMemoryQueueCapacity: cfg.FeedbackMemoryQueueCapacity,
		FeedbackMemoryTaskTimeout:   cfg.FeedbackMemoryTaskTimeout,
		Logger:                      logger,
		Supervise:                   runner.Go,
	})
	if err != nil {
		return err
	}
	var shutdownPublicOnce sync.Once
	runShutdownPublic := func(drainCtx context.Context) error {
		var shutdownErr error
		shutdownPublicOnce.Do(func() {
			shutdownErr = shutdownPublicAPI(drainCtx)
		})
		return shutdownErr
	}
	defer func() {
		drainCtx, cancelDrain := context.WithTimeout(context.Background(), feedbackMemoryDrainGrace)
		defer cancelDrain()
		if err := runShutdownPublic(drainCtx); err != nil {
			logger.Error("V1 server shutdown incomplete", "reason", "feedback_memory_drain")
		}
	}()
	api := newHTTPServer(net.JoinHostPort(cfg.HTTPHost, strconv.Itoa(cfg.Port)), publicAPI)
	internal := newHTTPServer(
		net.JoinHostPort(cfg.InternalHost, strconv.Itoa(cfg.InternalPort)),
		httpapi.NewInternalHandler(identity),
	)

	failures := make(chan error, 2)
	for _, srv := range []*http.Server{api, internal} {
		go func() {
			if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
				failures <- fmt.Errorf("%s: %w", srv.Addr, err)
			}
		}()
	}

	select {
	case err := <-failures:
		return err
	case <-ctx.Done():
	}

	logger.Info("shutdown", "grace", shutdownGrace.String())
	// Release long-lived SSE streams and agent-gate long-polls before closing HTTP servers.
	cancelStreams()
	graceCtx, cancel := context.WithTimeout(context.Background(), shutdownGrace)
	defer cancel()
	var problems []error
	for _, srv := range []*http.Server{api, internal} {
		if err := srv.Shutdown(graceCtx); err != nil {
			problems = append(problems, err)
		}
	}
	drainCtx, cancelDrain := context.WithTimeout(context.Background(), feedbackMemoryDrainGrace)
	defer cancelDrain()
	if err := runShutdownPublic(drainCtx); err != nil {
		problems = append(problems, err)
	}
	return errors.Join(problems...)
}

// resourceInstanceID resolves one boot identity. An explicit OTel instance ID
// is already required to be process-unique; automatic host/container fallbacks
// append a UUID so an immediate restart cannot inherit stale started/build
// metadata from a previous process on the same host.
func resourceInstanceID() string {
	if id := os.Getenv("OTEL_SERVICE_INSTANCE_ID"); id != "" {
		return id
	}
	base := os.Getenv("HOSTNAME")
	if base == "" {
		base, _ = os.Hostname()
	}
	if base == "" {
		base = "janusly"
	}
	return base + "-" + uuid.NewString()
}

const readinessProbeTimeout = 3 * time.Second

func probeReadiness(host string, port int) error {
	ctx, cancel := context.WithTimeout(context.Background(), readinessProbeTimeout)
	defer cancel()
	// An IPv6-only loopback listener does not answer on 127.0.0.1.
	target := "127.0.0.1"
	if host == "::1" {
		target = host
	}
	url := "http://" + net.JoinHostPort(target, strconv.Itoa(port)) + "/readyz"
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return err
	}
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		return fmt.Errorf("readyz: %w", err)
	}
	defer func() { _ = res.Body.Close() }()
	if res.StatusCode != http.StatusOK {
		return fmt.Errorf("readyz: %s", res.Status)
	}
	return nil
}
