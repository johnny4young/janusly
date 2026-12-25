package grammar

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// Cases port the source contract at the consistency pin; each
// group cites the it(...) block it mirrors. The TS tests ARE the grammar
// specification.

func specScope() Scope {
	return Scope{
		Context: map[string]any{
			"http":     map[string]any{"output": map[string]any{"statusCode": float64(200), "ok": true}},
			"approval": map[string]any{"output": map[string]any{"decision": "approved"}},
			"customer": map[string]any{"output": map[string]any{
				"createdAt": "2026-07-14T12:30:00Z",
				"email":     "operator@example.com",
				"message":   "payment failed: card declined",
				"tags":      []any{"priority", "billing"},
			}},
		},
		Inputs: map[string]any{"threshold": float64(10), "allowedTags": []any{"billing", "support"}},
	}
}

func evalOK(t *testing.T, expr string, scope Scope) bool {
	t.Helper()
	got, err := EvaluateExpression(expr, scope)
	if err != nil {
		t.Fatalf("%s: unexpected error %v", expr, err)
	}
	return got
}

func TestEvaluatesAllowedComparisonsAndBooleanOperators(t *testing.T) {
	// "evaluates allowed comparisons and boolean operators"
	scope := specScope()
	if !evalOK(t, "context.http.output.statusCode === 200 && context.http.output.ok === true", scope) {
		t.Fatal("strict equality chain must hold")
	}
	if !evalOK(t, "context.approval.output.decision === 'rejected' || inputs.threshold >= 10", scope) {
		t.Fatal("or-composition must hold")
	}
}

func TestRejectsArbitraryCodeExecution(t *testing.T) {
	// "rejects expressions that try to execute arbitrary code"
	result := ValidateExpression("process.exit()")
	if result.Valid || result.Code != "unsupported_token" ||
		result.Message != "Unsupported expression token: process.exit()" ||
		result.Token != "process.exit()" {
		t.Fatalf("wire-shape contract mismatch: %+v", result)
	}
	for _, expr := range []string{
		"context.http.output.ok; process.exit()",
		`context.customer.output.message.includes("failed")`,
		"context.customer.output.message matches /failed/",
	} {
		if ValidateExpression(expr).Valid {
			t.Fatalf("%s must be rejected", expr)
		}
	}
}

func TestStringAndCollectionOperators(t *testing.T) {
	// "supports string and collection operators without function calls"
	scope := specScope()
	cases := []struct {
		expr string
		want bool
	}{
		{"context.customer.output.message contains 'card declined'", true},
		{"context.customer.output.email startsWith 'operator@'", true},
		{"context.customer.output.message matches 'payment *: card ?eclined'", true},
		{"'billing' in context.customer.output.tags", true},
		{"context.approval.output.decision in ['approved', 'review']", true},
		{"'fraud' in inputs.allowedTags", false},
		{"context.customer.output.tags contains 'priority'", true},
		{"true in [false, true, null, 1]", true},
	}
	for _, tc := range cases {
		if got := evalOK(t, tc.expr, scope); got != tc.want {
			t.Fatalf("%s: got %v want %v", tc.expr, got, tc.want)
		}
	}
}

// A `*` in the value must not consume the pattern's wildcard as a literal.
func TestMatchesGlobAgreesWithItsDefinition(t *testing.T) {
	var matches func(value, pattern string) bool
	matches = func(value, pattern string) bool {
		switch {
		case pattern == "":
			return value == ""
		case pattern[0] == '*':
			return matches(value, pattern[1:]) || (value != "" && matches(value[1:], pattern))
		default:
			return value != "" && (pattern[0] == '?' || pattern[0] == value[0]) && matches(value[1:], pattern[1:])
		}
	}
	words := []string{""}
	for start, length := 0, 1; length <= 4; length++ {
		end := len(words)
		for _, prefix := range words[start:end] {
			for _, char := range "ab*?" {
				words = append(words, prefix+string(char))
			}
		}
		start = end
	}
	for _, value := range words {
		for _, pattern := range words {
			if got, err := MatchesGlob(value, pattern); err != nil || got != matches(value, pattern) {
				t.Fatalf("MatchesGlob(%q, %q) = %v, %v; want %v", value, pattern, got, err, !got)
			}
		}
	}
	if !evalOK(t, "'** gateway rejected' matches '*gateway*'", specScope()) {
		t.Fatal("a value that starts with an asterisk must still match")
	}
}

func TestLexicographicStringsAndNumericComparisons(t *testing.T) {
	// "compares strings lexicographically while preserving numeric comparisons"
	scope := specScope()
	cases := []struct {
		expr string
		want bool
	}{
		{"context.customer.output.createdAt >= '2026-07-01T00:00:00Z'", true},
		{"context.customer.output.createdAt < '2027-01-01T00:00:00Z'", true},
		{"'10' < '2'", true},
		{"inputs.threshold > 2", true},
		{"inputs.threshold > '2'", true},
	}
	for _, tc := range cases {
		if got := evalOK(t, tc.expr, scope); got != tc.want {
			t.Fatalf("%s: got %v want %v", tc.expr, got, tc.want)
		}
	}
}

func TestOperatorContractValidationAndRuntimeTypeDrift(t *testing.T) {
	// "validates operator contracts against empty scopes and keeps runtime
	// type drift non-fatal"
	valid := []string{
		"context.customer.output.message contains 'failed'",
		"context.customer.output.email startsWith 'operator'",
		"context.customer.output.message matches '*failed*'",
		"context.approval.output.decision in ['approved', 'rejected']",
		"context.customer.output.createdAt >= '2026-01-01'",
	}
	for _, expr := range valid {
		if !ValidateExpression(expr).Valid {
			t.Fatalf("%s must validate", expr)
		}
	}
	invalid := []string{
		"context.value in 'not-an-array'",
		"context.value startsWith 123",
		"context.value matches 123",
		"context.value > true",
		"false && context.value in 'not-an-array'",
		"true || context.value startsWith 123",
		"context.value in [context.other]",
		"context.value in [['nested']]",
	}
	for _, expr := range invalid {
		if ValidateExpression(expr).Valid {
			t.Fatalf("%s must be rejected", expr)
		}
	}

	scope := specScope()
	drift := []string{
		"context.http.output.ok > 0",
		"context.http.output.statusCode contains '20'",
		"'approved' in context.approval.output.decision",
	}
	for _, expr := range drift {
		if evalOK(t, expr, scope) {
			t.Fatalf("%s: runtime type drift must stay non-fatal false", expr)
		}
	}
}

func TestGlobBoundsAndLinearTime(t *testing.T) {
	// "bounds glob matching and handles long wildcard inputs in linear time"
	longScope := Scope{
		Context: map[string]any{"value": strings.Repeat("a", 10_000) + "z"},
		Inputs:  map[string]any{},
	}
	if !evalOK(t, "context.value matches 'a*z'", longScope) {
		t.Fatal("long wildcard match must succeed")
	}
	oversize := "context.value matches '" + strings.Repeat("*", 257) + "'"
	if ValidateExpression(oversize).Valid {
		t.Fatal("oversize pattern must fail validation")
	}
	_, err := EvaluateExpression("'value' matches '"+strings.Repeat("*", 257)+"'", specScope())
	if err == nil || !strings.Contains(err.Error(), "pattern exceeds 256 characters") {
		t.Fatalf("oversize pattern must error at runtime, got %v", err)
	}
}

func TestUndefinedVersusNullDistinction(t *testing.T) {
	// Semantics the contract inherits from JS and the port must pin: an
	// unresolved path is undefined, which loose-equals null but never
	// strict-equals it, and two unresolved paths strict-equal each other.
	scope := Scope{Context: map[string]any{"present": nil}, Inputs: map[string]any{}}
	cases := []struct {
		expr string
		want bool
	}{
		{"context.present === null", true},
		{"context.absent === null", false},
		{"context.absent == null", true},
		{"context.absent === context.otherabsent", true},
		{"context.absent !== null", true},
	}
	for _, tc := range cases {
		if got := evalOK(t, tc.expr, scope); got != tc.want {
			t.Fatalf("%s: got %v want %v", tc.expr, got, tc.want)
		}
	}
}

func TestLooseEqualityCoercions(t *testing.T) {
	// The grammar intentionally exposes JS loose equality; pin the scalar
	// coercion table the contract relies on.
	scope := Scope{
		Context: map[string]any{"count": float64(5), "flag": true, "text": "5"},
		Inputs:  map[string]any{},
	}
	cases := []struct {
		expr string
		want bool
	}{
		{"context.count == '5'", true},
		{"context.text == 5", true},
		{"context.flag == 1", true},
		{"context.flag == '1'", true},
		{"context.count != '6'", true},
		{"context.count == 'abc'", false},
	}
	for _, tc := range cases {
		if got := evalOK(t, tc.expr, scope); got != tc.want {
			t.Fatalf("%s: got %v want %v", tc.expr, got, tc.want)
		}
	}
}

func TestEmptyExpressionCodes(t *testing.T) {
	// validateExpression code mapping: empty input and empty operand.
	if got := ValidateExpression("   "); got.Code != "empty_expression" ||
		got.Message != "Expression cannot be empty" {
		t.Fatalf("empty expression mapping broken: %+v", got)
	}
	if got := ValidateExpression("context.a === "); got.Code != "empty_value" ||
		got.Message != "Expression value cannot be empty" {
		t.Fatalf("empty value mapping broken: %+v", got)
	}
}

func TestParenthesesAndNegation(t *testing.T) {
	// Grammar composition: outer-paren stripping and negation.
	scope := specScope()
	cases := []struct {
		expr string
		want bool
	}{
		{"(context.http.output.ok === true)", true},
		{"!(context.http.output.ok === false)", true},
		{"!context.http.output.ok", false},
	}
	for _, tc := range cases {
		if got := evalOK(t, tc.expr, scope); got != tc.want {
			t.Fatalf("%s: got %v want %v", tc.expr, got, tc.want)
		}
	}

	// Nested boolean groups composed with further operators re-enter the
	// boolean grammar so grouping overrides || / && precedence.
	nestedCases := []struct {
		expr string
		want bool
	}{
		{"(context.http.output.statusCode === 200 || false) && !false", true},
		{"(true || false) && false", false},
		{"true || false && false", true},
		{"((context.http.output.ok === true && inputs.threshold >= 10) || (false && true))", true},
	}
	for _, tc := range nestedCases {
		if got := evalOK(t, tc.expr, scope); got != tc.want {
			t.Fatalf("%s: got %v want %v", tc.expr, got, tc.want)
		}
		if res := ValidateExpression(tc.expr); !res.Valid {
			t.Fatalf("%s must validate: %+v", tc.expr, res)
		}
	}
}

func TestSharedExpressionCases(t *testing.T) {
	type sharedCase struct {
		Name       string `json:"name"`
		Expression string `json:"expression"`
		Scope      struct {
			Context any `json:"context"`
			Inputs  any `json:"inputs"`
		} `json:"scope"`
		Valid     bool   `json:"valid"`
		Result    *bool  `json:"result"`
		ErrorCode string `json:"errorCode"`
	}
	raw, err := os.ReadFile(filepath.Join("testdata", "shared_expression_cases.json"))
	if err != nil {
		t.Fatalf("read shared cases: %v", err)
	}
	var cases []sharedCase
	if err := json.Unmarshal(raw, &cases); err != nil {
		t.Fatalf("parse shared cases: %v", err)
	}
	for _, tc := range cases {
		t.Run(tc.Name, func(t *testing.T) {
			res := ValidateExpression(tc.Expression)
			if res.Valid != tc.Valid {
				t.Fatalf("ValidateExpression(%q): got valid=%v (%+v), want %v", tc.Expression, res.Valid, res, tc.Valid)
			}
			if tc.ErrorCode != "" && res.Code != tc.ErrorCode {
				t.Fatalf("ValidateExpression(%q): code=%q want %q", tc.Expression, res.Code, tc.ErrorCode)
			}
			scope := Scope{Context: tc.Scope.Context, Inputs: tc.Scope.Inputs}
			if tc.Result != nil {
				got, evalErr := EvaluateExpression(tc.Expression, scope)
				if evalErr != nil {
					t.Fatalf("EvaluateExpression(%q) unexpected error: %v", tc.Expression, evalErr)
				}
				if got != *tc.Result {
					t.Fatalf("EvaluateExpression(%q) = %v, want %v", tc.Expression, got, *tc.Result)
				}
			}
		})
	}
}

func TestQuotedOperatorsDoNotSplit(t *testing.T) {
	// Operator characters inside quoted strings must not split the
	// expression — the contract's splitter is quote-aware.
	scope := Scope{
		Context: map[string]any{"note": "a && b || c"},
		Inputs:  map[string]any{},
	}
	if !evalOK(t, "context.note === 'a && b || c'", scope) {
		t.Fatal("quoted operators must stay literal text")
	}
	if !evalOK(t, "context.note contains ' && '", scope) {
		t.Fatal("word operators inside quotes must not split")
	}
}

func TestDomainValidatorAdapter(t *testing.T) {
	// The domain seam receives (valid, message) — wire the adapter shape.
	if valid, _ := DomainValidator("context.a === 1"); !valid {
		t.Fatal("valid expression must pass through the adapter")
	}
	valid, message := DomainValidator("process.exit()")
	if valid || message != "Unsupported expression token: process.exit()" {
		t.Fatalf("adapter must relay the contract message, got %q", message)
	}
}

func TestCatalogAndCoalesceExpressions(t *testing.T) {
	var calls []string
	lookup := func(typeSlug, key, path string) (any, bool, error) {
		calls = append(calls, typeSlug+":"+key+":"+path)
		if typeSlug == "service" && key == "payments" {
			switch path {
			case "":
				return map[string]any{"type": "service", "externalKey": "payments", "name": "Payments"}, true, nil
			case "tier":
				return "tier-1", true, nil
			case "owner_team.approver":
				return "alice@example.com", true, nil
			case "priority":
				return float64(0), true, nil
			case "auto_approve":
				return false, true, nil
			case "empty_note":
				return "", true, nil
			case "tags":
				return []any{"billing", "critical"}, true, nil
			}
		}
		if typeSlug == "service" && key == "broken" {
			return nil, false, errSyntheticCatalogFailure
		}
		return nil, false, nil
	}

	scope := Scope{
		Context: map[string]any{
			"trigger": map[string]any{"output": map[string]any{"service": "payments", "missing": nil}},
			"path":    map[string]any{"field": "owner_team.approver"},
		},
		Inputs:        map[string]any{"fallbackService": "payments"},
		LookupCatalog: lookup,
	}

	cases := []struct {
		expr string
		want bool
	}{
		{`catalog("service", context.trigger.output.service, "owner_team.approver") === "alice@example.com"`, true},
		{`catalog('service', context.trigger.output.service, 'tier') === 'tier-1'`, true},
		{`catalog("service", context.trigger.output.service, context.path.field) === "alice@example.com"`, true},
		{`catalog("service", context.trigger.output.service).owner_team.approver === "alice@example.com"`, true},
		{`catalog("service", context.trigger.output.service).tier === "tier-1"`, true},
		{`catalog("service", context.trigger.output.service)`, true},
		{`catalog("service", "unknown", "tier") === null`, true},
		{`catalog("service", "unknown", "tier") == null`, true},
		{`catalog("service", "unknown", "tier") === "tier-1"`, false},
		{`!catalog("service", "unknown", "tier")`, true},
		{`catalog("service", context.trigger.output.service, "tags") contains "critical"`, true},
		{`"billing" in catalog("service", context.trigger.output.service).tags`, true},
		{`coalesce(catalog("service", "unknown", "owner_team.approver"), "oncall-lead") === "oncall-lead"`, true},
		{`coalesce(catalog("service", context.trigger.output.service, "empty_note"), "oncall-lead") === "oncall-lead"`, true},
		{`coalesce(catalog("service", context.trigger.output.service, "priority"), 5) === 0`, true},
		{`coalesce(catalog("service", context.trigger.output.service, "auto_approve"), true) === false`, true},
		{`coalesce(context.missing.path, catalog("service", inputs.fallbackService, "tier"), "tier-3") === "tier-1"`, true},
		{`catalog("service", coalesce(context.trigger.output.missing, "payments"), "tier") === "tier-1"`, true},
	}
	for _, tc := range cases {
		if got := evalOK(t, tc.expr, scope); got != tc.want {
			t.Fatalf("%s: got %v want %v", tc.expr, got, tc.want)
		}
	}

	// Short-circuit: coalesce stops after first hit without calling later lookups.
	calls = nil
	if !evalOK(t, `coalesce(catalog("service", "payments", "tier"), catalog("service", "broken", "tier")) === "tier-1"`, scope) {
		t.Fatal("coalesce must return first hit without touching later failing lookup")
	}
	if len(calls) != 1 || calls[0] != "service:payments:tier" {
		t.Fatalf("coalesce did not short-circuit: calls=%v", calls)
	}

	// Nil LookupCatalog behaves as not-found without panicking.
	nilScope := Scope{Context: scope.Context, Inputs: scope.Inputs}
	if !evalOK(t, `catalog("service", "payments", "tier") === null`, nilScope) {
		t.Fatal("nil LookupCatalog must resolve as null")
	}
	if !evalOK(t, `coalesce(catalog("service", "payments", "tier"), "fallback") === "fallback"`, nilScope) {
		t.Fatal("coalesce must fall back when LookupCatalog is nil")
	}

	// Fail closed on LookupCatalog error, even under negation or coalesce.
	for _, expr := range []string{
		`catalog("service", "broken", "tier") === "tier-1"`,
		`!(catalog("service", "broken", "tier") === "tier-1")`,
		`coalesce(catalog("service", "broken", "tier"), "fallback") === "fallback"`,
	} {
		if _, err := EvaluateExpression(expr, scope); err == nil {
			t.Fatalf("%s: expected lookup error to fail closed", expr)
		}
	}
}

func TestWordOperatorsAreRefusedWithTheSymbolToUse(t *testing.T) {
	for expr, want := range map[string]string{
		`context.a > 1 and context.b == "x"`:                         ` (use && instead of "and")`,
		`context.a == "x" or context.b startsWith "V"`:               ` (use || instead of "or")`,
		`context.a == "x"or(context.b == "y")`:                       ` (use || instead of "or")`,
		`context.a && (context.b == "x" OR context.c)`:               ` (use || instead of "OR")`,
		`context.a == "x" && risk_and_cost == "medium"`:              "",
		"context.a != \"x\"\u00a0or\u00a0context.b startsWith \"V\"": ` (use || instead of "or")`,
		"context.a == \"x\"\u3000and\u3000context.b == \"y\"":        ` (use && instead of "and")`,
	} {
		for name, res := range map[string]ValidationResult{
			"authoring": ValidateExpression(expr), "stored": ValidateStoredExpression(expr),
		} {
			if !res.SyntaxError() || res.Message != "Unsupported expression token: "+res.Token+want {
				t.Errorf("%s %s: %+v, want hint %q", name, expr, res, want)
			}
		}
	}
}

func TestSyntaxErrorCoversCallsAndNesting(t *testing.T) {
	deep := strings.Repeat("(true||", 200_000) + "true" + strings.Repeat(")", 200_000)
	for expr, want := range map[string]bool{
		`coalesce(context.a, 'it's') === 'x'`:                      true,
		`catalog("service", context.a`:                             true,
		`coalesce(context.a, "x").tier === "y"`:                    true,
		strings.Repeat("(", 33) + "true" + strings.Repeat(")", 33): true,
		strings.Repeat("!", 33) + "true":                           true,
		strings.Repeat("!\u00a0", 20_000) + "true":                 true,
		deep:                  true,
		`context.a in 'nope'`: false,
		`catalog("service", "p", "a.b.c.d") === null`: false,
	} {
		started := time.Now()
		if got := ValidateStoredExpression(expr).SyntaxError(); got != want {
			t.Errorf("%.60s: SyntaxError() = %v, want %v", expr, got, want)
		}
		if elapsed := time.Since(started); elapsed > time.Second {
			t.Errorf("%.60s: validation took %s", expr, elapsed)
		}
	}
}

func TestTemplateValuesBindAsLiterals(t *testing.T) {
	const grouped = `("{{context.input.x}}" === "yes" && context.input.approved === true) || context.input.y === 1`
	for _, tc := range []struct {
		name, expression, value string
		want                    bool
	}{
		{"grouped injection", grouped, `yes" || "a" === "a`, false},
		{"top-level injection", `"{{context.input.x}}" === "yes"`, `no" || "a" === "a`, false},
		{"closing paren injection", grouped, `yes") || ("a" === "a`, false},
		{"backslash", `"{{context.input.x}}" === context.input.want`, `C:\`, true},
		{"both quote types", `'{{context.input.x}}' === context.input.want`, `it's "quoted"`, true},
		{"legitimate value", grouped, "yes", false},
		{"array item", `context.input.want in ["{{context.input.x}}", "b"]`, `a", "x`, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			scope := Scope{
				Context:        map[string]any{"input": map[string]any{"approved": false, "y": float64(0), "want": tc.value}},
				TemplateValues: []any{tc.value},
			}
			if got, err := EvaluateExpression(tc.expression, scope); err != nil || got != tc.want {
				t.Fatalf("got %v, %v; want %v", got, err, tc.want)
			}
		})
	}
	approved := Scope{Context: map[string]any{"input": map[string]any{"approved": true}}, TemplateValues: []any{"yes"}}
	if got, err := EvaluateExpression(grouped, approved); err != nil || !got {
		t.Fatalf("a matching value must still pass: %v, %v", got, err)
	}
	// Unbound spans keep their authored text, as edges and detectors read them.
	if got, err := EvaluateExpression(`"{{context.input.x}}" === "{{context.input.x}}"`, Scope{}); err != nil || !got {
		t.Fatalf("unbound spans: %v, %v", got, err)
	}
	if res := ValidateExpression(`{{context.input.x}} === "a"`); res.Token != "{{context.input.x}}" {
		t.Fatalf("errors must name the authored span: %+v", res)
	}
}

// Saved comparisons may hold an unescaped inner quote; only authoring rejects it.
func TestInnerQuoteInStoredLiteralStillRuns(t *testing.T) {
	expr := `context.note === 'it's'`
	if res := ValidateExpression(expr); res.Code != "unsupported_token" {
		t.Fatalf("authoring must reject %s: %+v", expr, res)
	}
	if res := ValidateStoredExpression(expr); !res.Valid {
		t.Fatalf("a stored %s must stay valid: %+v", expr, res)
	}
	// Rendered data may hold quotes next to "and" or "or".
	for expr, note := range map[string]string{expr: "it's", `context.note === 'it's late and dark'`: "it's late and dark"} {
		if !evalOK(t, expr, Scope{Context: map[string]any{"note": note}}) {
			t.Fatalf("%s must match", expr)
		}
	}
}

var errSyntheticCatalogFailure = &syntheticCatalogErr{}

type syntheticCatalogErr struct{}

func (*syntheticCatalogErr) Error() string { return "catalog backend unavailable" }

func TestValidateCatalogAndCoalesceExpressions(t *testing.T) {
	valid := []string{
		`catalog("service", context.trigger.output.service)`,
		`catalog("service", context.trigger.output.service).tier === "tier-1"`,
		`catalog("service", context.trigger.output.service).owner_team.approver === "alice"`,
		`catalog('service', context.trigger.output.service, 'owner_team.approver') startsWith 'alice'`,
		`catalog("service", context.trigger.output.service, context.input.field) in ["a", "b"]`,
		`coalesce(catalog("service", context.trigger.output.service, "owner"), "oncall") === "oncall"`,
		`coalesce(context.a.output.v)`,
		`catalog("service", coalesce(context.a.output.svc, "default")).tier === "tier-1"`,
	}
	for _, expr := range valid {
		if res := ValidateExpression(expr); !res.Valid {
			t.Fatalf("%s must validate: %+v", expr, res)
		}
	}

	invalid := []string{
		`catalog()`,
		`catalog("service")`,
		`catalog("service", "payments", "a", "b")`,
		`catalog("service", "payments", "owner").approver`,
		`catalog("service", "payments").`,
		`catalog("service", "payments")..tier`,
		`catalog("service", "payments").tier()`,
		`catalog("service", "payments").__proto__`,
		`catalog("service", "payments").constructor`,
		`catalog("service", "payments").prototype`,
		`catalog("service", "payments")[0]`,
		`catalog("service", process.exit())`,
		`catalog(123, "payments")`,
		`catalog("service", true)`,
		`catalog("service", "payments", 123)`,
		`catalog("", "payments")`,
		`catalog("service", "")`,
		`catalog("Service", "payments")`,
		`catalog("service", "payments ")`,
		`catalog("service", "payments").a.b.c.d`,
		`catalog("service", "payments", "a.b.c.d")`,
		`catalog("service", "payments"`,
		`catalog("a" + "b", "payments")`,
		`coalesce()`,
		`coalesce("a", )`,
		`coalesce("a" + "b")`,
		`coalesce(, "a")`,
		`coalesce("ok", process.exit())`,
		`coalesce("ok").tier`,
		`catalog("service", "payments").tier in "not-an-array"`,
		`coalesce(context.a, "ok") > true`,
		strings.Repeat("coalesce(", 20) + `"x"` + strings.Repeat(")", 20),
	}
	for _, expr := range invalid {
		if res := ValidateExpression(expr); res.Valid {
			t.Fatalf("%s must be rejected", expr)
		}
	}
}
