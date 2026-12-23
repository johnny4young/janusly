// Dispatcher — the per-node execution pipeline the worker pool plugs in:
// build the run context, render the node config with secret/env tracking,
// record unresolved-path evidence (failing under a strict template policy),
// dispatch to the executor for the node type, and scrub every resolved
// secret/env value from outputs and errors before they reach persistence.
package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"net"
	"strings"
	"time"

	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/ai"
	"github.com/johnny4young/janusly/internal/aibudget"
	"github.com/johnny4young/janusly/internal/aiconfig"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/mcpclient"
	"github.com/johnny4young/janusly/internal/memory"
	"github.com/johnny4young/janusly/internal/orgcatalog"
	"github.com/johnny4young/janusly/internal/prompts"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/secretstore"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/tools"
	"github.com/johnny4young/janusly/internal/writegate"
)

const (
	executorEventTimeout       = 5 * time.Second
	inlineCatalogLookupTimeout = 5 * time.Second
)

// Dispatcher resolves and executes one claimed node at a time.
type Dispatcher struct {
	engine     *Engine
	registry   map[string]executors.Func
	renderOpts grammar.RenderOptions
	mcp        *mcpclient.Client
	aiLimiter  *ratelimit.Limiter
}

// RouterExecution carries the internal routing plan from deterministic
// dispatch into the specialized completion transaction. Only Decision is
// persisted; Candidates are retained solely to skip losing successors.
type RouterExecution struct {
	Decision     domain.DecisionOutput
	Candidates   []domain.DecisionCandidate
	SuccessorIDs map[string]bool
}

// literalAgentHTTPRequests binds agent egress to exact request templates with
// literal workflow-authored targets. A URL that contains any template is
// intentionally excluded: its runtime value may originate in run input,
// prior output, or memory and must be modeled as an explicit http node instead
// of planner-selected egress. The rendered request retains authored secret and
// context substitutions for execution; model-facing projections are redacted
// independently.
func literalAgentHTTPRequests(raw, rendered map[string]any) map[string]map[string]any {
	allowed := map[string]map[string]any{}
	add := func(rawValue, renderedValue any, request map[string]any) bool {
		rawURL, rawOK := rawValue.(string)
		renderedURL, renderedOK := renderedValue.(string)
		if !rawOK || !renderedOK || strings.Contains(rawURL, "{{") {
			return false
		}
		if target := strings.TrimSpace(renderedURL); target != "" {
			request = maps.Clone(request)
			request["url"] = target
			allowed[target] = request
			return true
		}
		return false
	}
	rawInput, _ := raw["input"].(map[string]any)
	renderedInput, _ := rendered["input"].(map[string]any)
	tool, _ := raw["tool"].(string)
	// An explicit http.request tool uses its input object as the sole request
	// contract. This mirrors the deterministic planner's precedence.
	if tool == "http.request" {
		if rawInput != nil && renderedInput != nil {
			add(rawInput["url"], renderedInput["url"], renderedInput)
		}
		return allowed
	}

	request := map[string]any{}
	for _, key := range []string{
		"url", "method", "headers", "body", "timeoutMs", "maxResponseBytes",
		"maxRedirects", "bodyMode", "streamPreviewBytes",
	} {
		if value, ok := rendered[key]; ok {
			request[key] = value
		}
	}
	if add(raw["url"], rendered["url"], request) {
		return allowed
	}
	// LLM-authored agents may declare the request under input without setting
	// config.tool. Accept it only when no top-level request exists, keeping the
	// per-agent authority unambiguous.
	if rawInput != nil && renderedInput != nil {
		add(rawInput["url"], renderedInput["url"], renderedInput)
	}
	return allowed
}

func literalMultiAgentHTTPRequests(raw, rendered map[string]any) []map[string]map[string]any {
	rawAgents, _ := raw["agents"].([]any)
	renderedAgents, _ := rendered["agents"].([]any)
	requests := make([]map[string]map[string]any, len(renderedAgents))
	for index := range renderedAgents {
		rawAgent, _ := valueAt(rawAgents, index).(map[string]any)
		renderedAgent, _ := renderedAgents[index].(map[string]any)
		if rawAgent != nil && renderedAgent != nil {
			requests[index] = literalAgentHTTPRequests(rawAgent, renderedAgent)
		}
	}
	return requests
}

func valueAt(values []any, index int) any {
	if index < 0 || index >= len(values) {
		return nil
	}
	return values[index]
}

// NewDispatcher wires the executor registry over this engine. Env access
// defaults to the process environment filtered through the credential policy;
// secrets default to the claim organization's template_secret credentials. Callers
// may still provide an explicit lookup.
func (e *Engine) NewDispatcher(opts grammar.RenderOptions) *Dispatcher {
	if opts.LookupEnv == nil {
		opts.LookupEnv = secretstore.LookupAllowedEnv
	}
	limiter := ratelimit.New(e.pool, ratelimit.Hooks{})
	return &Dispatcher{
		engine: e, registry: executors.Registry(), renderOpts: opts,
		mcp: mcpclient.New(e.pool, limiter, e.audit), aiLimiter: limiter,
	}
}

// Execute implements ExecuteFunc: the output it returns is what the engine
// commits under state_json.output.
func (d *Dispatcher) Execute(ctx context.Context, claim ClaimedNode, node domain.Node, wf *domain.Workflow, runInput map[string]any) (any, error) {
	q := store.New(d.engine.pool)
	rows, err := q.ListRunNodesByRun(ctx, claim.RunID)
	if err != nil {
		return nil, fmt.Errorf("load run context: %w", err)
	}
	runContext := runContextFromRows(rows)
	// The run's start/trigger input rides as context.input — unless a legacy
	// workflow claims a node literally named "input" (new saves reserve it).
	if _, taken := runContext["input"]; !taken {
		if runInput == nil {
			runInput = map[string]any{}
		}
		runContext["input"] = runInput
	}

	config := node.Config
	if config == nil {
		config = map[string]any{}
	}
	renderOpts := d.renderOpts
	var secrets *templateSecretLookup
	if renderOpts.LookupSecret == nil {
		secrets = d.engine.newTemplateSecretLookup(ctx, claim.OrgID)
		renderOpts.LookupSecret = secrets.find
	}
	if renderOpts.LookupCatalog == nil {
		renderOpts.LookupCatalog = newCatalogLookupFunc(ctx, orgcatalog.NewStoreReader(q), claim.OrgID)
	}
	if node.Type == "loop" {
		// The loop's item/index/idempotencyKey scopes bind per iteration inside
		// the executor; deferring them here keeps strict templates valid.
		renderOpts.DeferredRoots = append([]string{"item", "index", "idempotencyKey"}, renderOpts.DeferredRoots...)
	}
	if node.Type == "multi_agent" {
		// Sequential crews bind previousAgents PER COMPLETED AGENT inside
		// the executor; the parallel branch renders once before launch and
		// never defers past it.
		renderOpts.DeferredRoots = append([]string{"previousAgents"}, renderOpts.DeferredRoots...)
	}
	if domain.IsInboundTriggerType(node.Type) {
		// dedupeKeyExpr is evaluated at ingest against the raw event; the
		// run never binds a trigger root.
		renderOpts.DeferredRoots = append([]string{"trigger"}, renderOpts.DeferredRoots...)
	}
	// A condition renders its spans as values bound into the authored text,
	// so rendered data can never be read as expression syntax.
	conditionExpression, isCondition := config["expression"].(string)
	isCondition = isCondition && node.Type == "condition"
	if isCondition {
		if check := grammar.ValidateStoredExpression(conditionExpression); check.SyntaxError() {
			return nil, errors.New(check.Message)
		}
		spans := []any{}
		for _, span := range grammar.TemplateSpans(conditionExpression) {
			spans = append(spans, span)
		}
		config = maps.Clone(config)
		config["expression"] = spans
	}
	rendered, err := grammar.RenderTemplateWithRedactions(config, map[string]any{
		"context": runContext,
		"inputs":  config,
	}, renderOpts)
	if err != nil {
		if secrets != nil && secrets.err != nil {
			return nil, secrets.err
		}
		// A missing secret is already name-only — safe to surface verbatim.
		return nil, err
	}

	if len(rendered.UnresolvedPaths) > 0 {
		if err := d.recordUnresolvedPaths(ctx, q, claim, wf, rendered.UnresolvedPaths); err != nil {
			return nil, err
		}
	}

	renderedConfig, _ := rendered.Rendered.(map[string]any)
	if renderedConfig == nil {
		renderedConfig = map[string]any{}
	}
	var templateValues []any
	if isCondition {
		templateValues, _ = renderedConfig["expression"].([]any)
		renderedConfig["expression"] = conditionExpression
	}
	// The subworkflow node needs the engine (atomic child start + parent
	// checkpoint), so it dispatches here instead of the executors map.
	if node.Type == "subworkflow" {
		replayMode := claim.replayMode(ctx, q)
		return d.engine.executeSubworkflowNode(ctx, claim, renderedConfig,
			map[string]any{"input": runContext["input"]}, replayMode, rendered.RedactedValues)
	}
	if node.Type == "router" || node.Type == "router_llm" {
		candidates := domain.NormalizeDecisionCandidates(renderedConfig["candidates"])
		if len(candidates) == 0 {
			return nil, fmt.Errorf("%s node requires at least one valid routing candidate", node.Type)
		}
		candidateIDs := make([]string, 0, len(candidates))
		for _, candidate := range candidates {
			candidateIDs = append(candidateIDs, candidate.NodeID)
		}
		rows, err := q.ListRoutingStats(ctx, store.ListRoutingStatsParams{OrgID: claim.OrgID, NodeIds: candidateIDs})
		if err != nil {
			return nil, fmt.Errorf("load routing stats: %w", err)
		}
		stats := make(map[string]domain.RoutingStat, len(rows))
		for _, row := range rows {
			stats[row.NodeID] = domain.RoutingStat{
				Pulls: row.Pulls, MeanReward: float64(row.MeanReward),
			}
		}
		successorIDs := map[string]bool{}
		for _, edge := range wf.Edges {
			if edge.From == node.ID {
				successorIDs[edge.To] = true
			}
		}
		return RouterExecution{
			Decision: domain.Decide(domain.DecisionInput{
				Candidates:  candidates,
				Preferences: domain.DecisionPreferencesFromValue(runContext["preferences"]),
				Budget:      domain.DecisionBudgetFromValue(runContext["budget"]),
				RLStats:     stats,
				Strategy:    domain.NormalizeDecisionStrategy(renderedConfig["strategy"]),
			}),
			Candidates: candidates, SuccessorIDs: successorIDs,
		}, nil
	}
	execute, ok := d.registry[node.Type]
	if !ok {
		return nil, fmt.Errorf("No executor for node type: %s", node.Type) //nolint:staticcheck // contract message is the wire contract
	}
	var httpBounds *executors.HTTPBounds
	if node.Type == "http" || node.Type == "tool" || node.Type == "loop" || node.Type == "agent" || node.Type == "multi_agent" {
		bounds := d.engine.claimHTTPBounds(ctx, claim, d.renderOpts.LookupEnv)
		httpBounds = &bounds
	}
	dryRun := claim.replayMode(ctx, q) == "validation"
	var aiDeps *executors.AIDeps
	if node.Type == "ai" || node.Type == "agent" || node.Type == "multi_agent" {
		aiDeps = d.buildAIDeps(ctx, claim)
	}
	var memoryDeps *executors.MemoryDeps
	var catalogDeps *executors.CatalogDeps
	if node.Type == "tool" || node.Type == "loop" || node.Type == "agent" || node.Type == "multi_agent" {
		memoryDeps = d.buildMemoryDeps(ctx, claim, wf.ID, rendered.RedactedValues)
		catalogDeps = d.buildCatalogDeps(claim.OrgID)
	}
	var integrationDeps *tools.IntegrationDeps
	if node.Type == "tool" || node.Type == "loop" || node.Type == "agent" || node.Type == "multi_agent" {
		integrationDeps = d.engine.buildIntegrationDeps(claim.OrgID, claim.RunID, claim.NodeID)
	}
	var mcpDeps *executors.McpDeps
	if node.Type == "mcp_tool" {
		mcpDeps = &executors.McpDeps{
			Execute: func(execCtx context.Context, mcpCall executors.McpCall) executors.McpEnvelope {
				return d.mcp.Execute(execCtx, mcpclient.Call{
					OrgID: claim.OrgID, ConnectionAlias: mcpCall.ConnectionAlias,
					ToolName: mcpCall.ToolName, Input: mcpCall.Input,
					TimeoutMs: mcpCall.TimeoutMs, DryRun: dryRun,
					RunID: claim.RunID, NodeID: claim.NodeID, WorkflowID: wf.ID,
				})
			},
		}
	}
	agentWritesAuthorized := false
	var writeRefused func(tool string)
	var agentAllowedHTTPRequests map[string]map[string]any
	var agentAllowedHTTPRequestsByIndex []map[string]map[string]any
	if node.Type == "agent" || node.Type == "multi_agent" {
		if node.Type == "agent" {
			agentAllowedHTTPRequests = literalAgentHTTPRequests(config, renderedConfig)
		} else {
			agentAllowedHTTPRequestsByIndex = literalMultiAgentHTTPRequests(config, renderedConfig)
		}
		// The first key that is off, in table order: server, organization, step.
		ceiling := writegate.AgentStepCeiling(wf, node)
		result := writegate.Agent.Check(func(key string) bool { return d.engine.claimConfigBool(ctx, claim, key) }).
			WithCeiling(ceiling == "")
		agentWritesAuthorized = !dryRun && result == writegate.Allowed
		refusedBy := writegate.Agent.RefusedBy(result, ceiling)
		writeRefused = func(tool string) { d.auditRefusedAgentWrite(ctx, claim, wf.ID, tool, refusedBy) }
	}
	// The org policy names tools by the call actually rendered, so no node id
	// or document edit can move a listed call out of the gate.
	var approvalRequired func(string) bool
	approvedTool := ""
	var approvedPinned map[string]tools.CredentialRevision
	if node.Type == "tool" || node.Type == "http" || node.Type == "loop" || node.Type == "agent" || node.Type == "multi_agent" {
		policy, err := d.engine.ToolApprovalPolicy(ctx, claim.OrgID)
		if err != nil {
			return nil, err
		}
		approvalRequired = func(name string) bool { return policy[name] }
	}
	if node.Type == "tool" || node.Type == "http" {
		// An http step is the http.request call its rendered config describes.
		name, input := "http.request", renderedConfig
		if node.Type == "tool" {
			name, _ = renderedConfig["tool"].(string)
			input, _ = renderedConfig["input"].(map[string]any)
			if input == nil {
				input = map[string]any{}
			}
		}
		gated := approvalRequired(name) && (!dryRun || !executors.ToolCallWriteSide(executors.SharedToolRegistry(), name, input))
		if !gated {
			// A request already raised for this step still decides it, so
			// dropping a tool from the policy cannot run a denied or expired call.
			live, err := q.HasLiveToolApproval(ctx, store.HasLiveToolApprovalParams{RunID: claim.RunID, NodeID: claim.NodeID})
			if err != nil {
				return nil, fmt.Errorf("read tool approval: %w", err)
			}
			gated = live
		}
		if gated {
			waiting, paused, pinned, err := d.engine.gateToolCall(ctx, claim, name, input, rendered.RedactedValues)
			if err != nil {
				return nil, err
			}
			if paused {
				return waiting, nil
			}
			approvedTool = name
			approvedPinned = pinned
			if integrationDeps != nil {
				integrationDeps.PinnedCredentials = pinned
			}
		}
	}
	stepActor := stepEventActor(node)
	d.recordWriteAttempt(ctx, q, claim, node, renderedConfig, dryRun)
	redactedValues := append([]string{}, rendered.RedactedValues...)
	var resolveHTTPCredential func(context.Context, string) (string, error)
	if node.Type == "http" {
		resolveHTTPCredential = func(execCtx context.Context, name string) (string, error) {
			secret, credErr := d.engine.resolveHTTPCredential(execCtx, claim.OrgID, name, approvedPinned)
			d.engine.recordHTTPAuthUsage(claim.OrgID, claim.RunID, claim.NodeID, name, credErr)
			if credErr != nil {
				return "", credErr
			}
			redactedValues = append(redactedValues, secret)
			return secret, nil
		}
	}
	var loopItems *executors.LoopItemStore
	var loopConfigDigest string
	if node.Type == "loop" && !dryRun {
		loopItems = d.engine.newLoopItemStore(claim)
		loopConfigDigest = domain.LoopConfigDigest(node.Config)
	}
	output, execErr := execute(ctx, executors.Input{
		RunID: claim.RunID, NodeID: claim.NodeID,
		Config: renderedConfig, Context: runContext, HTTPBounds: httpBounds,
		RedactedValues: redactedValues,
		AI:             aiDeps, Memory: memoryDeps, Catalog: catalogDeps, LookupCatalog: renderOpts.LookupCatalog, CatalogRefused: refuseCatalog(node), TemplateValues: templateValues, DeferredCalls: rendered.DeferredCalls, Mcp: mcpDeps, Integrations: integrationDeps,
		ResolveHTTPCredential:           resolveHTTPCredential,
		AgentWritesAuthorized:           agentWritesAuthorized,
		WriteRefused:                    writeRefused,
		AgentAllowedHTTPRequests:        agentAllowedHTTPRequests,
		AgentAllowedHTTPRequestsByIndex: agentAllowedHTTPRequestsByIndex,
		DryRun:                          dryRun,
		ApprovalRequired:                approvalRequired,
		ApprovedTool:                    approvedTool,
		LoopItems:                       loopItems,
		LoopConfigDigest:                loopConfigDigest,
		Emit: func(eventType string, payload map[string]any) string {
			eventAt := d.engine.eventNow()
			raw := d.engine.persistence.Payload(payload, grammar.PersistOptions{
				RedactedValues: redactedValues,
			})
			eventID := newEventID()
			// A tool call that ended because of a cancel or deadline stays on record.
			eventCtx, cancelEvent := context.WithTimeout(context.WithoutCancel(ctx), executorEventTimeout)
			defer cancelEvent()
			if err := q.InsertRunEventAt(eventCtx, store.InsertRunEventAtParams{
				ID: eventID, RunID: claim.RunID, OrgID: claim.OrgID,
				NodeID: pgtype.Text{String: claim.NodeID, Valid: true},
				Type:   eventType, Payload: raw, CreatedAt: &eventAt, Actor: stepActor,
			}); err != nil {
				// Mirrors claimBatch: an executor timeline that silently
				// stops recording is worse than a warning per lost event.
				slog.Warn("executor event not recorded", "runId", claim.RunID, "nodeId", claim.NodeID, "type", eventType, "error", err)
			}
			return eventID
		},
		ReportUnresolved: func(paths []string) error {
			return d.recordUnresolvedPaths(ctx, q, claim, wf, paths)
		},
	})
	if execErr != nil {
		return nil, redactExecError(execErr, redactedValues)
	}
	if waiting, ok := output.(executors.Waiting); ok {
		waiting.Metadata, _ = grammar.RedactValues(waiting.Metadata, redactedValues).(map[string]any)
		return waiting, nil
	}
	return grammar.RedactValues(output, redactedValues), nil
}

// redactExecError scrubs resolved secret/env values from the message while
// preserving the error's classification identity (name/code/status) — the
// retry ladder reads those fields to match retryOn patterns like "5xx".
func redactExecError(execErr error, redactedValues []string) error {
	message := grammar.RedactString(execErr.Error(), redactedValues)
	if rich, ok := errors.AsType[richError](execErr); ok {
		out := &ExecError{
			Message: message, Name: rich.ErrorName(),
			Code: rich.ErrorCode(), StatusCode: rich.ErrorStatusCode(),
		}
		var detailed detailedError
		if errors.As(execErr, &detailed) && detailed.ErrorDetails() != nil {
			out.Details = grammar.RedactValues(detailed.ErrorDetails(), redactedValues)
		}
		if flagged, ok := execErr.(interface{ ErrorWriteSide() bool }); ok {
			out.WriteSide = flagged.ErrorWriteSide()
		}
		out.WriteSide = out.WriteSide || errorCarriesWriteSide(execErr)
		return out
	}
	if config, ok := errors.AsType[*executors.ConfigError](execErr); ok {
		return &ExecError{Message: message, Name: "WaitingConfigError", Code: config.Code}
	}
	return errors.New(message)
}

// errorCarriesWriteSide walks wrapped errors for the write-side marker.
func errorCarriesWriteSide(execErr error) bool {
	var shape *executors.ExecErrorShape
	return errors.As(execErr, &shape) && shape.WriteSide
}

// recordUnresolvedPaths appends the bounded, deduplicated evidence event and
// fails the node when the workflow pinned templatePolicy: "strict" — the
// same evidence either way, so lenient runs stay diagnosable.
func (d *Dispatcher) recordUnresolvedPaths(ctx context.Context, q *store.Queries, claim ClaimedNode, wf *domain.Workflow, paths []string) error {
	policy := wf.TemplatePolicy
	if policy == "" {
		policy = "lenient"
	}
	recorded := paths
	if len(recorded) > grammar.MaxRecordedUnresolvedPaths {
		recorded = recorded[:grammar.MaxRecordedUnresolvedPaths]
	}
	payload, err := json.Marshal(map[string]any{
		"count": len(paths), "paths": recorded,
		"truncated": len(paths) > len(recorded), "policy": policy,
	})
	if err != nil {
		return fmt.Errorf("marshal unresolved-path payload: %w", err)
	}
	eventAt := d.engine.eventNow()
	if err := q.InsertRunEventAt(ctx, store.InsertRunEventAtParams{
		ID: newEventID(), RunID: claim.RunID, OrgID: claim.OrgID,
		NodeID: pgtype.Text{String: claim.NodeID, Valid: true},
		Type:   "template.unresolved_path", Payload: payload, CreatedAt: &eventAt, Actor: domain.EngineActorID,
	}); err != nil {
		return fmt.Errorf("insert template.unresolved_path: %w", err)
	}
	if policy == "strict" {
		return grammar.NewUnresolvedTemplatePathError(paths)
	}
	return nil
}

// runContextFromRows projects node rows into the template/expression
// context: {status, attempts, state, output, error} per node id, with
// output falling back to {} when the node hasn't produced one.
func runContextFromRows(rows []store.ListRunNodesByRunRow) map[string]any {
	runContext := make(map[string]any, len(rows))
	for _, row := range rows {
		var state map[string]any
		if len(row.StateJson) > 0 {
			_ = json.Unmarshal(row.StateJson, &state)
		}
		if state == nil {
			state = map[string]any{}
		}
		output, ok := state["output"]
		if !ok || output == nil {
			output = map[string]any{}
		}
		var errValue any
		if len(row.ErrorJson) > 0 {
			_ = json.Unmarshal(row.ErrorJson, &errValue)
		}
		attempts := float64(0)
		if row.Attempts.Valid {
			attempts = float64(row.Attempts.Int32)
		}
		runContext[row.NodeID] = map[string]any{
			"status":   row.Status,
			"attempts": attempts,
			"state":    state,
			"output":   output,
			"error":    errValue,
		}
	}
	return runContext
}

// buildAIDeps resolves the tenant seams for an ai node: the catalog-built
// chokepoint client, the fail-soft budget check, the PromptOps resolver,
// and the dry-run flag from the run's replay mode (a validation replay
// must never touch the SDK).
func (d *Dispatcher) buildAIDeps(ctx context.Context, claim ClaimedNode) *executors.AIDeps {
	pool := d.engine.pool
	client, settings := aiconfig.Resolve(ctx, pool, claim.OrgID)
	workflowID, _ := store.New(pool).GetRunWorkflowID(ctx, claim.RunID)
	dryRun := claim.replayMode(ctx, store.New(pool)) == "validation"
	return &executors.AIDeps{
		Client: client, OrgID: claim.OrgID, WorkflowID: workflowID, DryRun: dryRun,
		PromptMaxChars: settings.PromptMaxChars,
		BudgetAllowed: func() (bool, map[string]any) {
			// Composite gate: the run's workflow override bites
			// before the org default; resolution failure degrades to org.
			result := aibudget.CheckScoped(ctx, pool, claim.OrgID, workflowID)
			budget := map[string]any{
				"monthlyUsdSpent": result.MonthlyUsdSpent, "monthlyUsdLimit": result.MonthlyUsdLimit,
				"policy": result.Policy, "exceededAt": result.ExceededAt,
			}
			return result.Allowed, budget
		},
		RateAllowed: func() *ai.AIError {
			if d.aiLimiter == nil {
				return nil
			}
			if err := d.aiLimiter.Enforce(ctx, claim.OrgID, ratelimit.Options{
				Name: "ai", Max: settings.RateLimitPerMin, Window: time.Minute,
			}); err != nil {
				return &ai.AIError{Class: "rate_limit", Message: err.Error(), BeforeEgress: true}
			}
			return nil
		},
		ResolvePrompt: func(name string, version int, variables map[string]string) (string, error) {
			return prompts.ResolveTemplate(ctx, pool, claim.OrgID, name, version, variables)
		},
	}
}

// buildMemoryDeps wires the vector tools to the memory substrate with
// the run's org/run identity and the validation dry-run flag.
func (d *Dispatcher) buildMemoryDeps(ctx context.Context, claim ClaimedNode, workflowID string, redactedValues []string) *executors.MemoryDeps {
	pool := d.engine.pool
	redactedValues = append([]string(nil), redactedValues...)
	dryRun := claim.replayMode(ctx, store.New(pool)) == "validation"
	return &executors.MemoryDeps{
		DryRun: dryRun,
		Commit: func(content string, metadata map[string]any) map[string]any {
			result := memory.Commit(ctx, pool, memory.CommitInput{
				OrgID: claim.OrgID, WorkflowID: workflowID, RunID: claim.RunID, Kind: "workflow_vector",
				Content: content, Metadata: metadata, RedactedValues: redactedValues,
			})
			out := map[string]any{"ok": result.OK}
			if result.Error != "" {
				out["error"] = result.Error
			}
			if result.ID != "" {
				out["id"] = result.ID
			}
			return out
		},
		RecallEpisodes: func(goal string) (string, int, []string) {
			recall := memory.RecallAgentEpisodes(ctx, pool, claim.OrgID, workflowID, claim.RunID, goal, redactedValues)
			return recall.Block, recall.Count, recall.Fingerprints
		},
		RecordEpisode: func(goal, outcome string, success bool, stepCount int) {
			memory.RecordAgentEpisode(ctx, pool, claim.OrgID, workflowID, claim.RunID, goal, outcome, success, stepCount, redactedValues)
		},
		Recall: func(query string) []map[string]any {
			entries := memory.Recall(ctx, pool, memory.RecallInput{
				OrgID: claim.OrgID, WorkflowID: workflowID, RunID: claim.RunID, Kind: "workflow_vector", Query: query,
				RedactedValues: redactedValues,
			})
			out := make([]map[string]any, 0, len(entries))
			for _, entry := range entries {
				out = append(out, map[string]any{
					"id": entry.ID, "kind": entry.Kind, "content": entry.Content,
					"metadata": entry.Metadata,
				})
			}
			return out
		},
	}
}

// catalogUnavailableError keeps a store outage distinct from a rejected
// lookup. Its text hides the driver error but names the fault, which is what
// a step's retryOn matches.
type catalogUnavailableError struct{ cause error }

func (e *catalogUnavailableError) Error() string {
	pgErr, answered := errors.AsType[*pgconn.PgError](e.cause)
	netErr, isNet := errors.AsType[net.Error](e.cause)
	switch {
	case isNet && netErr.Timeout(), answered && pgErr.Code == "57014":
		return "catalog lookup failed: timeout"
	case transientPersistenceError(e.cause) && (!answered || strings.HasPrefix(pgErr.Code, "08")):
		return "catalog lookup failed: network error"
	}
	return "catalog lookup failed"
}

func (e *catalogUnavailableError) Unwrap() error { return e.cause }

func isCatalogUnavailable(err error) bool {
	_, ok := errors.AsType[*catalogUnavailableError](err)
	return ok
}

// newCatalogLookupFunc adapts an org-scoped catalog Reader into
// grammar.CatalogLookupFunc with a bounded per-lookup timeout. Inside a
// transaction the reader must use it: a second pool connection can starve.
func newCatalogLookupFunc(ctx context.Context, reader orgcatalog.Reader, orgID string) grammar.CatalogLookupFunc {
	if orgID == "" {
		return nil
	}
	return func(typeSlug, key, path string) (any, bool, error) {
		lookupCtx, cancel := context.WithTimeout(ctx, inlineCatalogLookupTimeout)
		defer cancel()
		res, err := orgcatalog.Lookup(lookupCtx, reader, orgID, typeSlug, key, path)
		if err != nil {
			if errors.Is(err, orgcatalog.ErrInvalidInput) || errors.Is(err, orgcatalog.ErrHopLimitExceeded) {
				return nil, false, err
			}
			slog.Warn("inline catalog lookup failed", "orgId", orgID, "error", err)
			return nil, false, &catalogUnavailableError{cause: err}
		}
		if !res.Found {
			return nil, false, nil
		}
		return res.EngineValue(), true, nil
	}
}

var errTemplatedConditionCatalog = errors.New("catalog() cannot run in a condition that contains {{...}}; pass the path directly")

// refuseCatalog stops catalog() in a condition whose authored text has a
// template: run data rendered into it is parsed as part of the expression.
func refuseCatalog(node domain.Node) error {
	expression, _ := node.Config["expression"].(string)
	if node.Type == "condition" && strings.Contains(expression, "{{") {
		return errTemplatedConditionCatalog
	}
	return nil
}

// snapshotCatalog answers a repeated lookup from the first read, so one scan
// cannot see both sides of a concurrent catalog sync.
func snapshotCatalog(lookup grammar.CatalogLookupFunc) grammar.CatalogLookupFunc {
	if lookup == nil {
		return nil
	}
	type answer struct {
		value any
		found bool
	}
	seen := map[[3]string]answer{}
	return func(typeSlug, key, path string) (any, bool, error) {
		ref := [3]string{typeSlug, key, path}
		if known, ok := seen[ref]; ok {
			return known.value, known.found, nil
		}
		value, found, err := lookup(typeSlug, key, path)
		if err == nil {
			seen[ref] = answer{value, found}
		}
		return value, found, err
	}
}

func (d *Dispatcher) buildCatalogDeps(orgID string) *executors.CatalogDeps {
	pool := d.engine.pool
	return &executors.CatalogDeps{
		Lookup: func(ctx context.Context, req executors.CatalogLookupRequest) (map[string]any, error) {
			keys := []string{req.Key}
			if req.FallbackKey != "" {
				keys = append(keys, req.FallbackKey)
			}
			res, err := orgcatalog.LookupCoalesce(ctx, orgcatalog.NewStoreReader(store.New(pool)), orgID, req.Type, keys, req.Path, req.Default, req.HasDefault)
			if err != nil {
				if errors.Is(err, orgcatalog.ErrInvalidInput) || errors.Is(err, orgcatalog.ErrHopLimitExceeded) {
					return nil, err
				}
				// Node output is persisted and shown to operators: keep driver text in logs.
				slog.Warn("catalog lookup failed", "orgId", orgID, "error", err)
				return nil, errors.New("catalog lookup failed")
			}
			return res.EngineMap(), nil
		},
	}
}

// AgentWriteRefusedAction records a write-side tool an agent step picked
// without its write grant.
const AgentWriteRefusedAction audit.Action = "agent.write.refused"

func init() { audit.RegisterRuntimeAction(AgentWriteRefusedAction) }

func (d *Dispatcher) auditRefusedAgentWrite(ctx context.Context, claim ClaimedNode, workflowID, tool string, refusedBy map[string]any) {
	d.engine.audit.WriteAs(ctx, d.engine.pool, claim.OrgID, audit.EngineActor, AgentWriteRefusedAction, audit.Options{
		TargetType: "tool", TargetID: tool,
		Metadata: map[string]any{
			"runId": claim.RunID, "workflowId": workflowID, "nodeId": claim.NodeID,
			"write": true, "allowed": false, "refusedBy": refusedBy,
		},
	})
}
