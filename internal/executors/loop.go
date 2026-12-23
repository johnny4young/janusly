// Bounded execution modes for the workflow `loop` node (reference
// loop-executor.ts). Legacy `map` mode (mode omitted) remains a pure
// per-item template projection — no tools, no side effects. `for_each`
// renders EVERY item input before side effects begin (strict template
// policy fails the whole node without partially processing a batch), then
// invokes one registered tool per item through an ordered worker pool
// inside the SAME node — the node owns the concurrency; it never adds a
// queue primitive. Items ≤1,000; concurrency 1..20 (default 4); exactly
// one count-or-percentage failure budget; throws and {ok:false} envelopes
// both count as failures; per-item and aggregate diagnostics stay
// bounded. A write-side budget breach carries WriteSide=true so the
// engine never whole-node retries it.
package executors

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"maps"
	"math"
	"regexp"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/tools"
)

const (
	loopMaxItems             = 1_000
	loopDefaultConcurrency   = 4
	loopMaxConcurrency       = 20
	loopItemResultMaxBytes   = 64_000
	loopResultItemsMaxBytes  = 700_000
	loopFailureSampleLimit   = 50
	loopErrorMessageMaxChars = 300
	loopCheckpointTimeout    = 5 * time.Second
)

var loopIdempotencyKeyPattern = regexp.MustCompile(`\{\{\s*idempotencyKey\s*\}\}`)

// normalizeItems: arrays pass through; strings split on commas with
// trimmed, empty-dropped entries; anything else is no items.
func normalizeItems(raw any) []any {
	switch value := raw.(type) {
	case []any:
		return value
	case string:
		var items []any
		for part := range strings.SplitSeq(value, ",") {
			if trimmed := strings.TrimSpace(part); trimmed != "" {
				items = append(items, trimmed)
			}
		}
		return items
	default:
		return nil
	}
}

// NewLoopExecutor builds the loop executor over the shared tool registry
// (for_each dispatches through the same interception ladder as the tool
// node).
func NewLoopExecutor(registry *tools.Registry, httpExecutors ...Func) Func {
	httpExec := NewHTTPExecutor(HTTPOptions{})
	if len(httpExecutors) > 0 && httpExecutors[0] != nil {
		httpExec = httpExecutors[0]
	}
	return func(ctx context.Context, in Input) (any, error) {
		mode, _ := in.Config["mode"].(string)
		if mode != "" && mode != "map" && mode != "for_each" {
			return nil, fmt.Errorf("loop mode %q is not executable by this backend yet", mode)
		}
		rawItems, err := grammar.MapInput(in.Config["items"], map[string]any{
			"context": in.Context, "inputs": in.Config,
		})
		if err != nil {
			return nil, err
		}
		items := normalizeItems(rawItems)
		if len(items) > loopMaxItems {
			return nil, &ExecErrorShape{
				Message: fmt.Sprintf("Loop contains %d items; maximum is %d", len(items), loopMaxItems),
				Name:    "LoopItemLimitError", Code: "LOOP_ITEM_LIMIT_EXCEEDED",
				Details: map[string]any{"count": len(items), "maxItems": loopMaxItems},
			}
		}
		if mode == "for_each" {
			return executeForEachLoop(ctx, registry, httpExec, in, items)
		}
		return executeMapLoop(in, items)
	}
}

func executeMapLoop(in Input, items []any) (any, error) {
	mapping := in.Config["mapping"]
	if mapping == nil {
		mapping = map[string]any{"item": "{{item}}", "index": "{{index}}"}
	}
	unresolvedSeen := map[string]bool{}
	var unresolved []string
	results := make([]any, 0, len(items))
	for index, item := range items {
		rendered, err := grammar.RenderTemplateWithRedactions(mapping, map[string]any{
			"context": in.Context, "inputs": in.Config,
			"item": item, "index": float64(index),
		}, in.secondPass("mapping"))
		if err != nil {
			return nil, err
		}
		for _, path := range rendered.UnresolvedPaths {
			if !unresolvedSeen[path] {
				unresolvedSeen[path] = true
				unresolved = append(unresolved, path)
			}
		}
		results = append(results, rendered.Rendered)
	}
	if len(unresolved) > 0 && in.ReportUnresolved != nil {
		if err := in.ReportUnresolved(unresolved); err != nil {
			return nil, err
		}
	}
	if in.Emit != nil {
		in.Emit("loop.completed", map[string]any{"count": len(results), "items": results})
	}
	return map[string]any{"count": len(results), "items": results}, nil
}

/* ------------------------------ for_each ------------------------------- */

type loopItemOutcome struct {
	index   int
	status  string // succeeded | skipped | failed | unknown
	reused  bool
	result  any
	trunc   bool
	message string
	code    string
}

func loopBoundedText(value string, max int) string {
	if len(value) <= max {
		return value
	}
	return value[:max-1] + "…"
}

// boundLoopValue caps one value through the safe-persist chokepoint with
// secret redaction and reports whether the sentinel replaced it.
func boundLoopValue(value any, maxBytes int, redactedValues []string) (any, bool) {
	raw := grammar.SafePersistPayload(value, grammar.PersistOptions{
		MaxBytes:       maxBytes,
		RedactedValues: redactedValues,
	})
	var decoded any
	if err := json.Unmarshal(raw, &decoded); err != nil {
		return map[string]any{"__truncated": true}, true
	}
	if record, ok := decoded.(map[string]any); ok && record["__truncated"] == true {
		return decoded, true
	}
	return decoded, false
}

func loopBudgetExceeded(failedCount, totalCount int, toleratedCount, toleratedPercentage *float64) bool {
	if toleratedCount == nil && toleratedPercentage == nil {
		return failedCount > 0
	}
	if toleratedCount != nil && float64(failedCount) > *toleratedCount {
		return true
	}
	if toleratedPercentage != nil {
		failedPercentage := 0.0
		if totalCount > 0 {
			failedPercentage = float64(failedCount) / float64(totalCount) * 100
		}
		return failedPercentage > *toleratedPercentage
	}
	return false
}

// forEachConfig is the validated shape of a for_each loop node: the tool it
// fans out to, its concurrency, and exactly one failure budget.
type forEachConfig struct {
	tool                string
	concurrency         int
	toleratedCount      *float64
	toleratedPercentage *float64
}

// forEachSummary is the aggregate a run reports: counts, the bounded
// diagnostics, and the per-item entries kept within the result budget.
type forEachSummary struct {
	details      map[string]any
	items        []any
	failedCount  int
	unknownCount int
	skippedCount int
}

func parseForEachConfig(in Input) (forEachConfig, error) {
	tool, _ := in.Config["tool"].(string)
	if tool == "" {
		return forEachConfig{}, fmt.Errorf("loop for_each requires config.tool")
	}
	cfg := forEachConfig{tool: tool, concurrency: loopDefaultConcurrency}
	if raw, present := in.Config["concurrency"]; present {
		value, ok := raw.(float64)
		if !ok || value != math.Trunc(value) || value < 1 || value > loopMaxConcurrency {
			return forEachConfig{}, fmt.Errorf("loop concurrency must be an integer between 1 and %d", loopMaxConcurrency)
		}
		cfg.concurrency = int(value)
	}
	// Exactly ONE failure budget: count or percentage, never both.
	if raw, present := in.Config["toleratedFailureCount"]; present {
		value, ok := raw.(float64)
		if !ok || math.IsNaN(value) || math.IsInf(value, 0) || value != math.Trunc(value) || value < 0 || value > loopMaxItems {
			return forEachConfig{}, fmt.Errorf("loop toleratedFailureCount must be an integer between 0 and %d", loopMaxItems)
		}
		cfg.toleratedCount = &value
	}
	if raw, present := in.Config["toleratedFailurePercentage"]; present {
		value, ok := raw.(float64)
		if !ok || math.IsNaN(value) || math.IsInf(value, 0) || value < 0 || value > 100 {
			return forEachConfig{}, fmt.Errorf("loop toleratedFailurePercentage must be between 0 and 100")
		}
		cfg.toleratedPercentage = &value
	}
	if cfg.toleratedCount != nil && cfg.toleratedPercentage != nil {
		return forEachConfig{}, fmt.Errorf("loop accepts exactly one failure budget: toleratedFailureCount or toleratedFailurePercentage")
	}
	return cfg, nil
}

func hashLoopInput(input map[string]any, redactedValues []string) string {
	scrubbed := grammar.RedactValues(input, redactedValues)
	raw, err := json.Marshal(scrubbed)
	if err != nil {
		return ""
	}
	sum := sha256.Sum256(raw)
	return hex.EncodeToString(sum[:])
}

func deriveLoopIdempotencyKey(runID, nodeID string, index int, inputHash string) string {
	sum := sha256.Sum256([]byte(fmt.Sprintf("%s:%s:%d:%s", runID, nodeID, index, inputHash)))
	return "jly_loop_" + hex.EncodeToString(sum[:])[:32]
}

// substituteLoopIdempotencyKey replaces only {{idempotencyKey}} placeholders
// without touching catalog() calls or unrelated {{...}} literals inside data.
func substituteLoopIdempotencyKey(value any, key string) any {
	switch typed := value.(type) {
	case string:
		if !strings.Contains(typed, "idempotencyKey") {
			return typed
		}
		return loopIdempotencyKeyPattern.ReplaceAllString(typed, key)
	case map[string]any:
		out := make(map[string]any, len(typed))
		for k, v := range typed {
			out[k] = substituteLoopIdempotencyKey(v, key)
		}
		return out
	case []any:
		out := make([]any, len(typed))
		for i, v := range typed {
			out[i] = substituteLoopIdempotencyKey(v, key)
		}
		return out
	default:
		return value
	}
}

// renderForEachInputs resolves EVERY per-item template before any side
// effect starts — strict mode fails the entire node without partially
// processing. Pass 1 defers {{idempotencyKey}} so catalog() runs once and
// inputHash hashes redacted inputs; Pass 2 substitutes only idempotencyKey.
func renderForEachInputs(in Input, items []any) ([]map[string]any, []string, error) {
	inputTemplate := in.Config["input"]
	if inputTemplate == nil {
		inputTemplate = map[string]any{}
	}
	unresolvedSeen := map[string]bool{}
	var unresolved []string
	renderedInputs := make([]map[string]any, len(items))
	inputHashes := make([]string, len(items))
	pass1Opts := in.secondPass("input")
	pass1Opts.DeferredRoots = append([]string{"idempotencyKey"}, pass1Opts.DeferredRoots...)

	for index, item := range items {
		rendered, err := grammar.RenderTemplateWithRedactions(inputTemplate, map[string]any{
			"context": in.Context, "inputs": in.Config,
			"item": item, "index": float64(index),
		}, pass1Opts)
		if err != nil {
			return nil, nil, err
		}
		for _, path := range rendered.UnresolvedPaths {
			if !unresolvedSeen[path] {
				unresolvedSeen[path] = true
				unresolved = append(unresolved, path)
			}
		}
		asMap, ok := rendered.Rendered.(map[string]any)
		if !ok {
			asMap = map[string]any{}
		}
		redacted := in.RedactedValues
		if len(rendered.RedactedValues) > 0 {
			redacted = append(append([]string{}, in.RedactedValues...), rendered.RedactedValues...)
		}
		inputHash := hashLoopInput(asMap, redacted)
		inputHashes[index] = inputHash
		idempotencyKey := deriveLoopIdempotencyKey(in.RunID, in.NodeID, index, inputHash)
		substituted, _ := substituteLoopIdempotencyKey(asMap, idempotencyKey).(map[string]any)
		if substituted == nil {
			substituted = map[string]any{}
		}
		renderedInputs[index] = substituted
	}
	if len(unresolved) > 0 && in.ReportUnresolved != nil {
		if err := in.ReportUnresolved(unresolved); err != nil {
			return nil, nil, err
		}
	}
	return renderedInputs, inputHashes, nil
}

func classifyLoopItemResult(result map[string]any, isWrite bool, index int, redactedValues []string) loopItemOutcome {
	outcome := loopItemOutcome{index: index}
	switch {
	case result["skipped"] == true:
		outcome.status = "skipped"
	case result["ok"] == false:
		message, _ := result["error"].(string)
		if message == "" {
			message = "Tool returned ok=false"
		}
		outcome.message = loopBoundedText(message, loopErrorMessageMaxChars)
		statusCode := 0
		switch value := result["statusCode"].(type) {
		case int:
			statusCode = value
		case float64:
			statusCode = int(value)
		}
		dispatchedFalse := result["dispatched"] == false
		// Read-side calls, explicit pre-dispatch refusals, and HTTP 4xx/5xx
		// rejections are safely retryable ("failed"). Any other write-side
		// error (timeout, transport fault, unverifiable 2xx) is ambiguous.
		if !isWrite || dispatchedFalse || statusCode >= 400 {
			outcome.status = "failed"
		} else {
			outcome.status = "unknown"
		}
		if code, ok := result["code"].(string); ok && code != "" {
			outcome.code = code
		} else if outcome.status == "unknown" {
			outcome.code = "TOOL_EFFECT_UNKNOWN"
		} else {
			outcome.code = "TOOL_RETURNED_NOT_OK"
		}
	default:
		outcome.status = "succeeded"
		outcome.result, outcome.trunc = boundLoopValue(result, loopItemResultMaxBytes, redactedValues)
	}
	return outcome
}

func checkpointFromOutcome(outcome loopItemOutcome, tool string, writeSide bool, inputHash string) LoopItemCheckpoint {
	return LoopItemCheckpoint{
		Index:           outcome.index,
		Tool:            tool,
		WriteSide:       writeSide,
		InputHash:       inputHash,
		Status:          outcome.status,
		Result:          outcome.result,
		ResultTruncated: outcome.trunc,
		ErrorCode:       outcome.code,
		ErrorMessage:    outcome.message,
	}
}

type forEachRunPlan struct {
	loopWriteSide bool
	persistActive bool
	executionID   string
	reused        map[int]loopItemOutcome
}

// runForEachItems fans the items across an ordered worker pool: the node
// owns the concurrency, and a cancelled context stops dequeuing NEW items
// cooperatively.
func runForEachItems(
	ctx context.Context,
	registry *tools.Registry,
	httpExec Func,
	in Input,
	cfg forEachConfig,
	items []any,
	renderedInputs []map[string]any,
	inputHashes []string,
	plan forEachRunPlan,
) ([]loopItemOutcome, error) {
	outcomes := make([]loopItemOutcome, len(items))
	pendingIndices := make([]int, 0, len(items))
	for index := range items {
		if reused, ok := plan.reused[index]; ok {
			outcomes[index] = reused
			continue
		}
		pendingIndices = append(pendingIndices, index)
	}

	var nextPos atomic.Int64
	var fencingLost atomic.Bool
	var persistErrMu sync.Mutex
	var persistErr error
	setPersistErr := func(err error) {
		persistErrMu.Lock()
		if persistErr == nil {
			persistErr = err
		}
		persistErrMu.Unlock()
	}
	hasPersistErr := func() bool {
		persistErrMu.Lock()
		defer persistErrMu.Unlock()
		return persistErr != nil
	}

	var readMu sync.Mutex
	var readCheckpoints []LoopItemCheckpoint

	workerCount := min(cfg.concurrency, len(pendingIndices))
	var wg sync.WaitGroup
	for range workerCount {
		wg.Go(func() {
			for {
				pos := int(nextPos.Add(1)) - 1
				if pos >= len(pendingIndices) || ctx.Err() != nil || fencingLost.Load() || hasPersistErr() {
					return
				}
				index := pendingIndices[pos]
				isWrite := ToolCallWriteSide(registry, cfg.tool, renderedInputs[index])
				if isWrite && plan.persistActive && in.LoopItems.MarkInFlight != nil {
					acquired, err := in.LoopItems.MarkInFlight(ctx, plan.executionID, LoopItemCheckpoint{
						Index:     index,
						Tool:      cfg.tool,
						WriteSide: true,
						InputHash: inputHashes[index],
						Status:    "in_flight",
					})
					if err != nil {
						setPersistErr(err)
						return
					}
					if !acquired {
						fencingLost.Store(true)
						return
					}
				}

				result := executeRegisteredTool(ctx, registry, httpExec, cfg.tool, renderedInputs[index], in)
				outcome := classifyLoopItemResult(result, isWrite, index, in.RedactedValues)
				outcomes[index] = outcome

				if plan.persistActive && outcome.status != "skipped" {
					cp := checkpointFromOutcome(outcome, cfg.tool, isWrite, inputHashes[index])
					if isWrite && in.LoopItems.SaveWriteOutcome != nil {
						// Persist with a detached context so an item that finished
						// right as the node timed out does not stay in_flight.
						saveCtx, cancelSave := context.WithTimeout(context.WithoutCancel(ctx), loopCheckpointTimeout)
						saved, err := in.LoopItems.SaveWriteOutcome(saveCtx, plan.executionID, cp)
						cancelSave()
						if err != nil {
							setPersistErr(err)
							return
						}
						if !saved {
							fencingLost.Store(true)
							return
						}
					} else if !isWrite && in.LoopItems.SaveReadOutcomes != nil {
						readMu.Lock()
						readCheckpoints = append(readCheckpoints, cp)
						readMu.Unlock()
					}
				}
			}
		})
	}
	wg.Wait()

	if plan.persistActive && len(readCheckpoints) > 0 && in.LoopItems.SaveReadOutcomes != nil {
		saveCtx, cancelSave := context.WithTimeout(context.WithoutCancel(ctx), loopCheckpointTimeout)
		err := in.LoopItems.SaveReadOutcomes(saveCtx, plan.executionID, readCheckpoints)
		cancelSave()
		if err != nil {
			setPersistErr(err)
		}
	}

	if fencingLost.Load() {
		return nil, &ExecErrorShape{
			Message:   "Loop execution superseded by a newer attempt",
			Name:      "LoopExecutionSupersededError",
			Code:      "LOOP_EXECUTION_SUPERSEDED",
			WriteSide: !in.DryRun && plan.loopWriteSide,
		}
	}
	if persistErr != nil {
		return nil, &ExecErrorShape{
			Message:   fmt.Sprintf("Loop checkpoint persistence failed: %v", persistErr),
			Name:      "LoopCheckpointError",
			Code:      "LOOP_CHECKPOINT_FAILED",
			WriteSide: !in.DryRun && plan.loopWriteSide,
		}
	}
	if ctx.Err() != nil {
		return nil, &ExecErrorShape{
			Message:   "Loop execution aborted",
			Name:      "LoopExecutionAbortedError",
			Code:      "LOOP_EXECUTION_ABORTED",
			WriteSide: !in.DryRun && plan.loopWriteSide,
		}
	}
	return outcomes, nil
}

// summarizeForEach aggregates the outcomes into counts, bounded failure
// samples and per-item entries that fit the result budget.
func summarizeForEach(cfg forEachConfig, items []any, outcomes []loopItemOutcome) forEachSummary {
	succeededCount, reusedCount, skippedCount := 0, 0, 0
	var failedIndices []any
	var unknownIndices []any
	var failureSample []any
	resultTruncatedCount := 0
	usedBytes := 2
	boundedItems := make([]any, 0, len(outcomes))
	for _, outcome := range outcomes {
		switch outcome.status {
		case "succeeded":
			succeededCount++
			if outcome.reused {
				reusedCount++
			}
			if outcome.trunc {
				resultTruncatedCount++
			}
		case "skipped":
			skippedCount++
		case "unknown":
			unknownIndices = append(unknownIndices, outcome.index)
			if len(failureSample) < loopFailureSampleLimit {
				failureSample = append(failureSample, map[string]any{
					"index": outcome.index,
					"error": map[string]any{"message": outcome.message, "code": outcome.code},
				})
			}
		case "failed":
			failedIndices = append(failedIndices, outcome.index)
			if len(failureSample) < loopFailureSampleLimit {
				failureSample = append(failureSample, map[string]any{
					"index": outcome.index,
					"error": map[string]any{"message": outcome.message, "code": outcome.code},
				})
			}
		}
		entry := loopItemEntry(outcome)
		serialized, _ := json.Marshal(entry)
		if usedBytes+len(serialized)+1 > loopResultItemsMaxBytes {
			entry = loopItemBudgetEntry(outcome)
			serialized, _ = json.Marshal(entry)
		}
		usedBytes += len(serialized) + 1
		boundedItems = append(boundedItems, entry)
	}
	failedCount := len(failedIndices)
	unknownCount := len(unknownIndices)
	unsuccessfulCount := failedCount + unknownCount
	failedPercentage := 0.0
	if len(items) > 0 {
		failedPercentage = float64(unsuccessfulCount) / float64(len(items)) * 100
	}
	if failedIndices == nil {
		failedIndices = []any{}
	}
	if unknownIndices == nil {
		unknownIndices = []any{}
	}
	if failureSample == nil {
		failureSample = []any{}
	}
	details := map[string]any{
		"tool": cfg.tool, "count": len(items),
		"succeededCount": succeededCount, "reusedCount": reusedCount, "skippedCount": skippedCount,
		"failedCount": failedCount, "unknownCount": unknownCount,
		"failedPercentage": failedPercentage,
		"failedIndices":    failedIndices, "unknownIndices": unknownIndices,
		"failures":                failureSample,
		"failureDetailsTruncated": unsuccessfulCount > len(failureSample),
		"resultTruncatedCount":    resultTruncatedCount,
	}
	if cfg.toleratedCount != nil {
		details["toleratedFailureCount"] = *cfg.toleratedCount
	}
	if cfg.toleratedPercentage != nil {
		details["toleratedFailurePercentage"] = *cfg.toleratedPercentage
	}
	return forEachSummary{
		details: details, items: boundedItems,
		failedCount: failedCount, unknownCount: unknownCount, skippedCount: skippedCount,
	}
}

func executeForEachLoop(ctx context.Context, registry *tools.Registry, httpExec Func, in Input, items []any) (any, error) {
	cfg, err := parseForEachConfig(in)
	if err != nil {
		return nil, err
	}
	renderedInputs, inputHashes, err := renderForEachInputs(in, items)
	if err != nil {
		return nil, err
	}

	loopWriteSide := false
	if len(items) == 0 {
		loopWriteSide = registry.IsWriteSide(cfg.tool)
	} else {
		for index := range items {
			if ToolCallWriteSide(registry, cfg.tool, renderedInputs[index]) {
				loopWriteSide = true
				break
			}
		}
	}

	configDigest := in.LoopConfigDigest
	if configDigest == "" {
		configDigest = domain.LoopConfigDigest(in.Config)
	}

	plan := forEachRunPlan{
		loopWriteSide: loopWriteSide,
		persistActive: !in.DryRun && in.LoopItems != nil && in.LoopItems.StartExecution != nil,
		reused:        map[int]loopItemOutcome{},
	}

	var execState LoopExecutionState
	if plan.persistActive {
		execState, err = in.LoopItems.StartExecution(ctx, len(items), loopWriteSide, configDigest)
		if err != nil {
			return nil, &ExecErrorShape{
				Message:   fmt.Sprintf("Loop checkpoint start failed: %v", err),
				Name:      "LoopCheckpointError",
				Code:      "LOOP_CHECKPOINT_FAILED",
				WriteSide: loopWriteSide,
			}
		}
		plan.executionID = execState.ExecutionID

		var changedIndices []any
		var unknownIndices []any
		for _, cp := range execState.Items {
			switch cp.Status {
			case "succeeded":
				if cp.Index < 0 || cp.Index >= len(items) || cp.Tool != cfg.tool || cp.InputHash != inputHashes[cp.Index] {
					changedIndices = append(changedIndices, cp.Index)
				} else {
					plan.reused[cp.Index] = loopItemOutcome{
						index:  cp.Index,
						status: "succeeded",
						reused: true,
						result: cp.Result,
						trunc:  cp.ResultTruncated,
					}
				}
			case "unknown", "in_flight":
				unknownIndices = append(unknownIndices, cp.Index)
			}
		}

		if len(changedIndices) > 0 && !execState.ConfirmChangedInputs {
			return nil, &ExecErrorShape{
				Message: fmt.Sprintf("Loop inputs changed for %d previously succeeded item(s); explicit replay confirmation is required", len(changedIndices)),
				Name:    "LoopInputsChangedError",
				Code:    "LOOP_INPUTS_CHANGED",
				Details: map[string]any{
					"tool":           cfg.tool,
					"count":          len(items),
					"changedIndices": changedIndices,
				},
				WriteSide: loopWriteSide,
			}
		}
		if len(unknownIndices) > 0 && !execState.ConfirmUnknownItems {
			return nil, &ExecErrorShape{
				Message: fmt.Sprintf("Loop has %d item(s) with unknown write outcome; explicit replay confirmation is required before retrying them", len(unknownIndices)),
				Name:    "LoopAmbiguousItemsError",
				Code:    "LOOP_AMBIGUOUS_ITEMS",
				Details: map[string]any{
					"tool":           cfg.tool,
					"count":          len(items),
					"unknownCount":   len(unknownIndices),
					"unknownIndices": unknownIndices,
				},
				WriteSide: loopWriteSide,
			}
		}
	}

	if in.Emit != nil {
		payload := map[string]any{
			"tool": cfg.tool, "count": len(items), "concurrency": cfg.concurrency,
			"reusedCount": len(plan.reused),
		}
		if cfg.toleratedCount != nil {
			payload["toleratedFailureCount"] = *cfg.toleratedCount
		}
		if cfg.toleratedPercentage != nil {
			payload["toleratedFailurePercentage"] = *cfg.toleratedPercentage
		}
		in.Emit("loop.for_each.started", payload)
	}
	outcomes, err := runForEachItems(ctx, registry, httpExec, in, cfg, items, renderedInputs, inputHashes, plan)
	if err != nil {
		return nil, err
	}

	// Once every item in a confirmed changed-inputs replay has been processed,
	// advance loop_config_digest so subsequent retries do not re-prompt.
	if plan.persistActive && execState.ConfirmChangedInputs && in.LoopItems.UpdateConfigDigest != nil {
		saveCtx, cancelSave := context.WithTimeout(context.WithoutCancel(ctx), loopCheckpointTimeout)
		_ = in.LoopItems.UpdateConfigDigest(saveCtx, plan.executionID, configDigest)
		cancelSave()
	}

	summary := summarizeForEach(cfg, items, outcomes)
	if summary.skippedCount > 0 && in.Emit != nil {
		in.Emit("loop.dry_run.skipped", map[string]any{
			"tool": cfg.tool, "skippedCount": summary.skippedCount, "count": len(items),
		})
	}

	unsuccessfulCount := summary.failedCount + summary.unknownCount
	if loopBudgetExceeded(unsuccessfulCount, len(items), cfg.toleratedCount, cfg.toleratedPercentage) {
		if in.Emit != nil {
			in.Emit("loop.failure_budget.exceeded", summary.details)
		}
		return nil, &ExecErrorShape{
			Message: fmt.Sprintf("Loop failure budget exceeded: %d of %d items failed", unsuccessfulCount, len(items)),
			Name:    "LoopFailureBudgetExceededError", Code: "LOOP_FAILURE_BUDGET_EXCEEDED",
			Details: summary.details,
			// Effects may already have happened: never whole-node retry.
			WriteSide: !in.DryRun && loopWriteSide,
		}
	}

	output := map[string]any{"mode": "for_each"}
	maps.Copy(output, summary.details)
	if in.Emit != nil {
		in.Emit("loop.completed", output)
	}
	output["items"] = summary.items
	return output, nil
}

func loopItemEntry(outcome loopItemOutcome) map[string]any {
	switch outcome.status {
	case "succeeded":
		entry := map[string]any{"index": outcome.index, "status": "succeeded", "result": outcome.result}
		if outcome.trunc {
			entry["resultTruncated"] = true
		}
		if outcome.reused {
			entry["reused"] = true
		}
		return entry
	case "skipped":
		return map[string]any{"index": outcome.index, "status": "skipped", "dryRun": true}
	case "unknown":
		return map[string]any{"index": outcome.index, "status": "unknown",
			"error": map[string]any{"message": outcome.message, "code": outcome.code}}
	default:
		return map[string]any{"index": outcome.index, "status": "failed",
			"error": map[string]any{"message": outcome.message, "code": outcome.code}}
	}
}

// loopItemBudgetEntry replaces an over-budget entry with the contract's
// compact sentinel so the aggregate stays persistable.
func loopItemBudgetEntry(outcome loopItemOutcome) map[string]any {
	switch outcome.status {
	case "succeeded":
		entry := map[string]any{"index": outcome.index, "status": "succeeded",
			"result":          map[string]any{"__truncated": true, "reason": "loop_result_budget_exceeded"},
			"resultTruncated": true}
		if outcome.reused {
			entry["reused"] = true
		}
		return entry
	case "failed", "unknown":
		return map[string]any{"index": outcome.index, "status": outcome.status,
			"error": map[string]any{
				"message": "Failure details omitted from the per-item list; inspect the failure sample",
				"code":    "LOOP_RESULT_BUDGET_EXCEEDED",
			},
			"errorTruncated": true}
	default:
		return map[string]any{"index": outcome.index, "status": "skipped", "dryRun": true}
	}
}
