// The `tool` node executor: renders its input, dispatches to the registry,
// and returns the contract's envelope shape {tool, result}. resultPolicy
// "require_ok" fails the node on an unsuccessful envelope; "envelope" hands
// the result downstream for the workflow to branch on. Write-side tools
// default to require_ok so a failed effect cannot finish as a success.
//
// executeRegisteredTool is the ONE interception ladder (vector seams →
// dry-run write-side skip → integration chokepoint → plain registry) —
// the tool node and the for_each loop both dispatch through it, so a tool
// behaves identically no matter which node invoked it.
package executors

import (
	"context"
	"errors"
	"fmt"
	"maps"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/tools"
)

// executeRegisteredTool runs one tool invocation through the shared
// interception ladder and ALWAYS answers an envelope map — a thrown
// registry error becomes {ok:false, error} (callers needing hard failure
// semantics, like require_ok, re-raise from the envelope).
func executeRegisteredTool(ctx context.Context, registry *tools.Registry, httpExec Func, name string, input map[string]any, in Input) map[string]any {
	// Validate the RENDERED input before every interception branch. Save-time
	// validation cannot know the native type of a whole template reference,
	// and neither vector seams nor dry-run skips may turn a type mismatch into
	// an apparently successful invocation.
	if err := registry.ValidateResolvedInput(name, input); err != nil {
		return map[string]any{"ok": false, "dispatched": false, "error": err.Error()}
	}
	if refusal := approvalRefusal(registry, name, input, in); refusal != nil {
		return refusal
	}
	// http.request must be semantically identical whether selected by a tool,
	// loop, or agent node. The shared HTTP executor is the only path that
	// applies tenant bounds, method-aware dry-run behavior, SSRF protection,
	// redirect policy, and write-side error classification together.
	if name == "http.request" {
		httpInput := in
		httpInput.Config = maps.Clone(input)
		output, err := httpExec(ctx, httpInput)
		if err != nil {
			result := map[string]any{"ok": false, "error": err.Error()}
			dispatched := false
			if shape, ok := errors.AsType[*ExecErrorShape](err); ok {
				if shape.Code != "" {
					result["code"] = shape.Code
				}
				if shape.StatusCode > 0 {
					result["statusCode"] = shape.StatusCode
					dispatched = true
				}
				if shape.Details != nil {
					result["details"] = shape.Details
				}
				if shape.WriteSide {
					result["writeSide"] = true
					dispatched = true
				}
			}
			// For mutating HTTP calls, httpExec marks WriteSide on every error
			// after client.Do; absence of both WriteSide and StatusCode proves
			// a pre-dispatch rejection (SSRF, URL parse, auth rate limit).
			if ToolCallWriteSide(registry, name, input) && !dispatched {
				result["dispatched"] = false
			}
			return result
		}
		result := map[string]any{"ok": true}
		if outputMap, ok := output.(map[string]any); ok {
			maps.Copy(result, outputMap)
		}
		return result
	}
	if name == "vector.search" || name == "vector.upsert" {
		return executeVectorTool(name, input, in.Memory)
	}
	if name == "catalog.lookup" {
		return executeCatalogLookupTool(ctx, input, in.Catalog)
	}
	// The sandbox gate: a validation replay must not produce external
	// effects — every registered write-side tool skips cooperatively.
	if in.DryRun && registry.IsWriteSide(name) {
		return map[string]any{"ok": true, "skipped": true, "reason": "validation_dry_run"}
	}
	// Integration tools ride the shared chokepoint seams (credential gate
	// + rate limit + usage + guarded egress).
	if tools.IsIntegrationTool(name) {
		return tools.ExecuteIntegrationTool(ctx, name, input, in.Integrations)
	}
	output, err := registry.Execute(ctx, name, input)
	if err != nil {
		return map[string]any{"ok": false, "error": err.Error()}
	}
	result := map[string]any{"ok": true}
	maps.Copy(result, output)
	return result
}

// approvalRefusal stops a tool the org lists unless it is the call its tool
// step already approved; loops and agents cannot reach it. A validation run
// still skips the write as usual.
func approvalRefusal(registry *tools.Registry, name string, input map[string]any, in Input) map[string]any {
	if in.ApprovalRequired == nil || !in.ApprovalRequired(name) || name == in.ApprovedTool ||
		(in.DryRun && ToolCallWriteSide(registry, name, input)) {
		return nil
	}
	return map[string]any{"ok": false, "dispatched": false, "code": "TOOL_APPROVAL_REQUIRED",
		"error": fmt.Sprintf("Tool %s needs a person's approval and runs only as an approved tool or http step", name)}
}

// ToolCallWriteSide classifies one call: http.request by its method, every
// other tool by its static capability metadata.
func ToolCallWriteSide(registry *tools.Registry, name string, input map[string]any) bool {
	if name == "http.request" {
		method, _ := input["method"].(string)
		return httpMethodWriteSide(method)
	}
	return registry.IsWriteSide(name)
}

func resultStatusCode(result map[string]any) int {
	switch value := result["statusCode"].(type) {
	case int:
		return value
	case float64:
		return int(value)
	}
	return 0
}

// writeNotApplied: only an unsent or rolled-back write, or a provider 4xx,
// proves there was no effect. A lost receipt, 5xx or unverifiable 2xx may
// follow an applied one, and so may a 4xx that answers the page a redirect
// led to instead of the write.
func writeNotApplied(result map[string]any) bool {
	if result["dispatched"] == false {
		return true
	}
	if details, ok := result["details"].(map[string]any); ok && details["effectOutcome"] == "unknown" {
		return false
	}
	statusCode := resultStatusCode(result)
	return statusCode >= 400 && statusCode < 500
}

// NewToolExecutor builds the tool-node executor over a registry.
func NewToolExecutor(registry *tools.Registry, httpExecutors ...Func) Func {
	httpExec := NewHTTPExecutor(HTTPOptions{})
	if len(httpExecutors) > 0 && httpExecutors[0] != nil {
		httpExec = httpExecutors[0]
	}
	return func(ctx context.Context, in Input) (any, error) {
		name, _ := in.Config["tool"].(string)
		if name == "" {
			return nil, fmt.Errorf("tool node requires config.tool")
		}
		input, _ := in.Config["input"].(map[string]any)
		if input == nil {
			input = map[string]any{}
		}
		writeSide := ToolCallWriteSide(registry, name, input)
		policy, _ := in.Config["resultPolicy"].(string)
		requireOK := policy == domain.ResultPolicyRequireOK || (writeSide && policy != domain.ResultPolicyEnvelope)

		result := executeRegisteredTool(ctx, registry, httpExec, name, input, in)
		if result["ok"] == false && requireOK {
			message, _ := result["error"].(string)
			statusCode := resultStatusCode(result)
			var details any
			if writeSide && !writeNotApplied(result) {
				details = map[string]any{"effectOutcome": "unknown"}
			}
			return nil, &ExecErrorShape{
				Message:    fmt.Sprintf("Tool %s returned an unsuccessful result: %s", name, message), //nolint:staticcheck // contract message is the wire contract
				Name:       "ToolResultError",
				Code:       "TOOL_RESULT_NOT_OK",
				StatusCode: statusCode,
				Details:    details,
				// The envelope does not prove whether a write-side provider failed
				// before or after accepting the effect. Conservatively suppress
				// whole-node retries; an operator can inspect and redrive.
				WriteSide: writeSide,
			}
		}
		return map[string]any{"tool": name, "result": result}, nil
	}
}

// executeVectorTool: thin wrappers over the memory substrate. Consent off
// (or no deps) answers {ok:false, error:"memory_disabled"} for upsert and
// an empty result for search — never a throw. A validation (dry-run)
// execution skips the WRITE side entirely.
func executeVectorTool(name string, input map[string]any, deps *MemoryDeps) map[string]any {
	if name == "vector.search" {
		query, _ := input["query"].(string)
		if deps == nil || deps.Recall == nil || query == "" {
			return map[string]any{"ok": true, "entries": []any{}}
		}
		entries := deps.Recall(query)
		anyEntries := make([]any, 0, len(entries))
		for _, entry := range entries {
			anyEntries = append(anyEntries, entry)
		}
		return map[string]any{"ok": true, "entries": anyEntries}
	}
	content, _ := input["content"].(string)
	if content == "" {
		return map[string]any{"ok": false, "dispatched": false, "error": "content is required"}
	}
	if deps == nil || deps.Commit == nil {
		return map[string]any{"ok": false, "dispatched": false, "error": "memory_disabled"}
	}
	if deps.DryRun {
		return map[string]any{"ok": true, "skipped": true, "reason": "validation_dry_run"}
	}
	metadata, _ := input["metadata"].(map[string]any)
	return deps.Commit(content, metadata)
}

func executeCatalogLookupTool(ctx context.Context, input map[string]any, deps *CatalogDeps) map[string]any {
	typeSlug, _ := input["type"].(string)
	key, _ := input["key"].(string)
	fallbackKey, _ := input["fallbackKey"].(string)
	path, _ := input["path"].(string)
	defaultVal, hasDefault := input["default"]

	if deps == nil || deps.Lookup == nil {
		out := map[string]any{
			"ok":            true,
			"found":         false,
			"type":          typeSlug,
			"key":           key,
			"resolvedKey":   nil,
			"path":          path,
			"hops":          0,
			"cycleDetected": false,
			"usedDefault":   hasDefault,
			"entry":         nil,
			"value":         nil,
		}
		if hasDefault {
			out["value"] = defaultVal
		}
		return out
	}

	lookedUp, err := deps.Lookup(ctx, CatalogLookupRequest{
		Type:        typeSlug,
		Key:         key,
		FallbackKey: fallbackKey,
		Path:        path,
		Default:     defaultVal,
		HasDefault:  hasDefault,
	})
	if err != nil {
		return map[string]any{"ok": false, "error": err.Error()}
	}
	result := map[string]any{"ok": true}
	maps.Copy(result, lookedUp)
	return result
}
