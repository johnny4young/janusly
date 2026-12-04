package grammar

import (
	"encoding/json"
	"math"
	"strings"
)

// EvaluateTriggerDedupeKey evaluates a validated trigger dedupeKeyExpr
// (either a {{...}} template or a plain dotted path) against a projected
// trigger event payload. Returns ("", false) when any path is unresolved,
// resolves to a non-scalar/empty value, or exceeds maxKeyBytes.
func EvaluateTriggerDedupeKey(expr string, eventPayload map[string]any, maxKeyBytes int) (string, bool) {
	expr = strings.TrimSpace(expr)
	if expr == "" || eventPayload == nil || maxKeyBytes <= 0 {
		return "", false
	}
	normalized, ok := normalizeJSONValue(eventPayload).(map[string]any)
	if !ok || normalized == nil {
		return "", false
	}

	scope := make(map[string]any, len(normalized)+2)
	for k, v := range normalized {
		scope[k] = v
	}
	scope["trigger"] = normalized
	if _, exists := scope["event"]; !exists {
		scope["event"] = normalized
	}

	var raw any
	if strings.Contains(expr, "{{") {
		rendered, err := RenderTemplateWithRedactions(expr, scope, RenderOptions{})
		if err != nil || len(rendered.UnresolvedPaths) > 0 {
			return "", false
		}
		raw = rendered.Rendered
	} else {
		val, found := GetByPath(scope, expr)
		if !found {
			return "", false
		}
		raw = val
	}

	resolved, ok := scalarDedupeString(raw)
	if !ok {
		return "", false
	}
	resolved = strings.TrimSpace(resolved)
	if resolved == "" || len(resolved) > maxKeyBytes {
		return "", false
	}
	return resolved, true
}

func scalarDedupeString(v any) (string, bool) {
	switch t := v.(type) {
	case nil:
		return "", false
	case string:
		return t, true
	case bool:
		return jsString(t), true
	case float64:
		if math.IsNaN(t) || math.IsInf(t, 0) {
			return "", false
		}
		return jsString(t), true
	default:
		return "", false
	}
}

// normalizeJSONValue coerces typed Go integers/slices from provider projections
// into the JSON value domain (float64, []any, map[string]any) so first-delivery
// and persisted-JSON retry evaluations behave identically.
func normalizeJSONValue(v any) any {
	switch t := v.(type) {
	case nil, bool, string, float64:
		return t
	case float32:
		return float64(t)
	case int:
		return float64(t)
	case int32:
		return float64(t)
	case int64:
		return float64(t)
	case uint:
		return float64(t)
	case uint32:
		return float64(t)
	case uint64:
		return float64(t)
	case json.Number:
		if f, err := t.Float64(); err == nil {
			return f
		}
		return t.String()
	case []string:
		out := make([]any, len(t))
		for i, item := range t {
			out[i] = item
		}
		return out
	case []any:
		out := make([]any, len(t))
		for i, item := range t {
			out[i] = normalizeJSONValue(item)
		}
		return out
	case map[string]any:
		out := make(map[string]any, len(t))
		for k, item := range t {
			out[k] = normalizeJSONValue(item)
		}
		return out
	default:
		return nil
	}
}
