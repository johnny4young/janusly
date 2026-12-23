// Package executors holds the per-node-type execution functions. Each
// executor receives its RENDERED config (templates already substituted by
// the dispatcher) plus the run context, and returns the output that lands
// under state_json.output. Pure with respect to persistence: executors never
// touch the database — the engine owns every status transition.
//
// Scope contract inherited from the contract: inside a node, the `inputs.`
// template/expression root means that node's own config; the run input is
// reachable as `context.input.*`.
package executors

import (
	"context"
	"errors"
	"fmt"

	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/httpcontract"
	"github.com/johnny4young/janusly/internal/tools"
)

// Input carries one execution's rendered config and run context, plus the
// claim identity waiting-node executors embed in resume metadata.
type Input struct {
	RunID   string
	NodeID  string
	Config  map[string]any
	Context map[string]any
	// Emit appends one run event through the engine (the contract's
	// appendEvent seam); nil in unit tests that don't observe events.
	Emit func(eventType string, payload map[string]any) string
	// ReportUnresolved feeds late-bound unresolved template paths back to
	// the dispatcher's evidence/policy machinery; a strict template policy
	// surfaces here as the returned error.
	ReportUnresolved func(paths []string) error
	// HTTPBounds carries the per-tenant outbound defaults the dispatcher
	// resolved from org config; nil keeps the platform constants. Node
	// config always wins over these.
	HTTPBounds *HTTPBounds
	// RedactedValues are the exact secret/env literals resolved while the
	// dispatcher rendered config. Executors keep the real config for the
	// intended call but must scrub these values from every model-facing
	// projection. Persistence is independently protected by the engine.
	RedactedValues []string
	// AI carries the tenant-resolved seams for `ai`/`agent` nodes; nil
	// behaves as "no provider configured" (the $0 fallback).
	AI *AIDeps
	// Memory carries the org-scoped memory seams for the vector tools;
	// nil behaves as consent-off (search empty, upsert memory_disabled).
	Memory *MemoryDeps
	// Catalog carries the org-scoped lookup seam for catalog.lookup; nil
	// behaves as an empty catalog (found=false or caller default).
	Catalog *CatalogDeps
	// LookupCatalog resolves org-scoped inline catalog(...) calls in condition
	// expressions and deferred templates (loop mapping/input, crew goals).
	LookupCatalog grammar.CatalogLookupFunc
	// CatalogRefused, when set, fails any catalog() a condition evaluates.
	CatalogRefused error
	// TemplateValues are the rendered {{...}} spans of a condition's
	// expression, which stays authored text in Config.
	TemplateValues []any
	// DeferredCalls are the authored calls the dispatcher's render left for the
	// executor; nil means none.
	DeferredCalls map[string]bool
	// Mcp carries the dispatcher-built MCP client seam (mcp_tool nodes).
	Mcp *McpDeps
	// Integrations carries the engine-built chokepoint seams (credential
	// gate + usage recorder + guarded egress) for integration tools.
	Integrations *tools.IntegrationDeps
	// ResolveHTTPCredential resolves an org-scoped vault credential (`http_credential`
	// or `template_secret`) for an HTTP node's first-class auth block and records
	// its value in the node's redaction set.
	ResolveHTTPCredential func(ctx context.Context, name string) (string, error)
	// AgentWritesAuthorized is the dispatcher's four-part grant for an
	// agent or multi_agent node: explicit workflow capability, process
	// enablement, tenant consent, and a dominating human approval. The
	// executor still checks the selected tool's static write metadata at
	// the last responsible moment. False is the fail-closed default.
	AgentWritesAuthorized bool
	// WriteRefused hears each write-side tool an agent picked without that
	// grant, so the dispatcher can audit the key that refused it. Nil is fine.
	WriteRefused func(tool string)
	// AgentAllowedHTTPRequests maps each literal workflow-authored URL to the
	// exact rendered HTTP request that may execute. The model may choose a
	// request, but cannot manufacture its target, method, headers, or body.
	// Nil/empty denies http.request while explicit http nodes remain available
	// for dynamic endpoint patterns governed by their own contract.
	AgentAllowedHTTPRequests map[string]map[string]any
	// AgentAllowedHTTPRequestsByIndex carries the same authority scoped to
	// each child of a multi_agent crew. runMultiAgent installs only the current
	// child's map before entering its planner loop, so siblings cannot borrow
	// each other's egress targets.
	AgentAllowedHTTPRequestsByIndex []map[string]map[string]any
	// DryRun marks a validation (sandbox) execution: write-side tools and
	// sensitive http methods SKIP instead of producing external effects.
	DryRun bool
	// ApprovalRequired reports the org's approval policy for a tool name.
	// Only ApprovedTool, already approved at the tool-step gate, may run.
	ApprovalRequired func(name string) bool
	ApprovedTool     string
	// LoopItems persists per-item checkpoints for for_each loops that write,
	// without coupling executors to pgx. Nil (or DryRun) skips them.
	LoopItems *LoopItemStore
	// LoopConfigDigest is the authored tool/items/input digest of a loop node,
	// recorded alongside checkpoints so redrive detects workflow edits.
	LoopConfigDigest string
}

// LoopItemCheckpoint is one persisted for_each write loaded at loop start or
// written back as items run. Error text stays out: only the failure budget
// details carry it, redacted.
type LoopItemCheckpoint struct {
	Index           int
	Tool            string
	InputHash       string
	Status          string // in_flight | succeeded | failed | unknown
	Result          any
	ResultTruncated bool
}

// LoopExecutionState carries the fenced execution token, one-shot replay
// confirmations consumed on start, and prior checkpoints.
type LoopExecutionState struct {
	ExecutionID          string
	ConfirmChangedInputs bool
	ConfirmUnknownItems  bool
	Items                []LoopItemCheckpoint
}

// LoopSupersededCode marks an execution that lost its node to a newer claim:
// its outcome must be dropped, never persisted over the newer one.
const LoopSupersededCode = "LOOP_EXECUTION_SUPERSEDED"

// ErrLoopSuperseded is StartExecution's answer to a claim that is no longer current.
var ErrLoopSuperseded = errors.New("Loop execution superseded by a newer attempt") //nolint:staticcheck // contract message is the wire contract

// LoopItemStore wraps org-scoped loop item persistence without coupling
// executors to database packages.
type LoopItemStore struct {
	StartExecution func(ctx context.Context, itemCount int, configDigest string) (LoopExecutionState, error)
	MarkInFlight   func(ctx context.Context, executionID string, item LoopItemCheckpoint) (bool, error)
	SaveOutcome    func(ctx context.Context, executionID string, item LoopItemCheckpoint) (bool, error)
	SettleReplay   func(ctx context.Context, executionID string, configDigest string) error
}

// MemoryDeps are thin closures over the memory substrate — the vector
// tools NEVER re-implement embedding or DB access.
type MemoryDeps struct {
	DryRun bool
	Commit func(content string, metadata map[string]any) map[string]any
	Recall func(query string) []map[string]any
	// Episodic seams (agent loop): recall renders the DATA-framed block;
	// record commits one goal+outcome episode. Nil = memory off.
	RecallEpisodes func(goal string) (block string, count int, fingerprints []string)
	RecordEpisode  func(goal, outcome string, success bool, stepCount int)
}

// CatalogLookupRequest carries the validated arguments for catalog.lookup.
type CatalogLookupRequest struct {
	Type        string
	Key         string
	FallbackKey string
	Path        string
	Default     any
	HasDefault  bool
}

// CatalogDeps wraps org-scoped catalog reads without coupling executors to pgx.
type CatalogDeps struct {
	Lookup func(ctx context.Context, req CatalogLookupRequest) (map[string]any, error)
}

// HTTPBounds are the tenant-effective outbound HTTP defaults.
type HTTPBounds = httpcontract.Bounds

// Func executes one node and returns its output value.
type Func func(ctx context.Context, in Input) (any, error)

// Registry returns the executable subset: node types outside this map fail
// dispatch with the contract's "No executor" error.
func Registry() map[string]Func {
	toolRegistry := NewToolRegistry()
	httpExec := NewHTTPExecutor(HTTPOptions{})
	return map[string]Func{
		"tool":               NewToolExecutor(toolRegistry, httpExec),
		"agent":              NewAgentExecutor(toolRegistry, httpExec),
		"multi_agent":        NewMultiAgentExecutor(toolRegistry, httpExec),
		"noop":               executeNoop,
		"ai":                 executeAiNode,
		"condition":          executeCondition,
		"transform":          executeTransform,
		"wait_until":         executeWaitUntil,
		"webhook":            executeWebhook,
		"approval":           executeApproval,
		"human_form":         executeHumanForm,
		"http":               httpExec,
		"parallel_fork":      executeParallelFork,
		"loop":               NewLoopExecutor(toolRegistry, httpExec),
		"join":               executeJoin,
		"webhook_received":   executeWebhookReceived,
		"pagerduty_incident": executePagerDutyIncident,
		"email_received":     executeEmailReceived,
		"file_dropped":       executeFileDropped,
		"mcp_server_event":   executeMcpServerEvent,
		"schedule":           executeSchedule,
		"mcp_tool":           NewMcpToolExecutor(),
	}
}

func executeNoop(context.Context, Input) (any, error) {
	return map[string]any{}, nil
}

// executeCondition evaluates config.expression and emits {result: bool}.
// An evaluation error fails the node — the authoring validator rejects
// out-of-grammar expressions at save, so a runtime error means real drift.
func executeCondition(_ context.Context, in Input) (any, error) {
	expression, ok := in.Config["expression"].(string)
	if !ok {
		return nil, fmt.Errorf("condition expression must be a string")
	}
	result, err := grammar.EvaluateExpression(expression, grammar.Scope{
		Context: in.Context, Inputs: in.Config, LookupCatalog: in.LookupCatalog, CatalogRefused: in.CatalogRefused,
		TemplateValues: in.TemplateValues,
	})
	if err != nil {
		return nil, err
	}
	return map[string]any{"result": result}, nil
}

// secondPass renders config the dispatcher already rendered, at the given
// position in it.
func (in Input) secondPass(path ...any) grammar.RenderOptions {
	return grammar.RenderOptions{
		LookupCatalog: in.LookupCatalog,
		SecondPass:    &grammar.SecondPass{DeferredCalls: in.DeferredCalls, Path: grammar.ConfigPath(path...)},
	}
}

// executeTransform renders config.mapping against {context, inputs: own
// config} — the rendered mapping IS the node output.
func executeTransform(_ context.Context, in Input) (any, error) {
	return grammar.MapInput(in.Config["mapping"], map[string]any{
		"context": in.Context, "inputs": in.Config,
	})
}
