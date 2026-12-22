package grammar

import (
	"errors"
	"reflect"
	"slices"
	"testing"
)

// Cases port the source contract at the consistency pin; each
// cites the it(...) block it mirrors.

func fakeEnv(vars map[string]string) func(string) (string, bool) {
	return func(name string) (string, bool) {
		v, ok := vars[name]
		return v, ok
	}
}

func fakeSecrets(vars map[string]string) func(string) (string, bool) {
	return fakeEnv(vars)
}

func TestGetByPathReadsNestedPaths(t *testing.T) {
	// "reads nested paths" + "returns undefined when the path does not
	// exist" + "handles null sources without throwing"
	source := map[string]any{"a": map[string]any{"b": map[string]any{"c": float64(42)}}}
	if v, ok := GetByPath(source, "a.b.c"); !ok || v != float64(42) {
		t.Fatalf("nested read broken: %v %v", v, ok)
	}
	if _, ok := GetByPath(map[string]any{"a": float64(1)}, "a.b.c"); ok {
		t.Fatal("missing path must read as absent")
	}
	if _, ok := GetByPath(nil, "a.b"); ok {
		t.Fatal("nil source must read as absent")
	}
}

func TestGetByPathReadsNumericArraySegments(t *testing.T) {
	// "reads numeric array segments"
	source := map[string]any{"items": []any{map[string]any{"id": "first"}}}
	if v, ok := GetByPath(source, "items.0.id"); !ok || v != "first" {
		t.Fatalf("array segment read broken: %v %v", v, ok)
	}
}

func renderScope() map[string]any {
	return map[string]any{
		"context": map[string]any{"http": map[string]any{"output": map[string]any{"statusCode": float64(200)}}},
		"inputs":  map[string]any{"name": "Ada"},
	}
}

func TestReplacesSimplePlaceholders(t *testing.T) {
	// "replaces simple placeholders with values from scope"
	got, err := RenderTemplate("hello {{inputs.name}}", renderScope())
	if err != nil || got != "hello Ada" {
		t.Fatalf("got %v err %v", got, err)
	}
}

func TestSerializesObjectsAsJSONInsideStrings(t *testing.T) {
	// "serializes objects as JSON inside strings"
	got, err := RenderTemplate("payload {{context.http.output}}", renderScope())
	if err != nil || got != `payload {"statusCode":200}` {
		t.Fatalf("got %v err %v", got, err)
	}
}

func TestRecursiveRenderPreservesNativeTypesForSingleRefs(t *testing.T) {
	// "recursively renders arrays and objects, preserving raw value types
	// for single-reference strings" — statusCode survives as a number.
	value := map[string]any{"items": []any{
		"{{inputs.name}}",
		map[string]any{"code": "{{context.http.output.statusCode}}"},
	}}
	got, err := RenderTemplate(value, renderScope())
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	want := map[string]any{"items": []any{"Ada", map[string]any{"code": float64(200)}}}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %#v want %#v", got, want)
	}
}

func TestSingleRefPreservesArrayReference(t *testing.T) {
	// "preserves an array reference when the entire string is one template"
	scope := map[string]any{
		"context": map[string]any{"trigger": map[string]any{"output": map[string]any{
			"customers": []any{map[string]any{"id": "c1"}, map[string]any{"id": "c2"}},
		}}},
		"inputs": map[string]any{},
	}
	got, err := RenderTemplate("{{context.trigger.output.customers}}", scope)
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	want := []any{map[string]any{"id": "c1"}, map[string]any{"id": "c2"}}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("array identity lost: %#v", got)
	}
}

func TestWholeTemplateReferenceDistinguishesNativeReferencesFromInterpolation(t *testing.T) {
	tests := []struct {
		value      string
		expression string
		whole      bool
	}{
		{value: "{{context.step.output.value}}", expression: "context.step.output.value", whole: true},
		{value: "  {{ inputs.payload }}  ", expression: "inputs.payload", whole: true},
		{value: "{{item}}", expression: "item", whole: true},
		{value: "prefix {{context.step.output.value}}", whole: false},
		{value: "{{context.a}} {{context.b}}", whole: false},
		{value: "{{   }}", whole: false},
		{value: "plain text", whole: false},
	}
	for _, test := range tests {
		expression, whole := WholeTemplateReference(test.value)
		if expression != test.expression || whole != test.whole {
			t.Fatalf("WholeTemplateReference(%q) = (%q, %t), want (%q, %t)",
				test.value, expression, whole, test.expression, test.whole)
		}
	}
}

func TestSubstitutesEnvAndSecretPlaceholders(t *testing.T) {
	// "substitutes env and secret placeholders when available" — names are
	// uppercased before lookup.
	result, err := RenderTemplateWithRedactions(
		"{{env.foo_value}}-{{secret.secret_token}}",
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		RenderOptions{
			LookupEnv:    fakeEnv(map[string]string{"FOO_VALUE": "bar"}),
			LookupSecret: fakeSecrets(map[string]string{"SECRET_TOKEN": "s3cret"}),
		},
	)
	if err != nil || result.Rendered != "bar-s3cret" {
		t.Fatalf("got %v err %v", result.Rendered, err)
	}
}

func TestMapInputAcceptsNil(t *testing.T) {
	// "mapInput accepts empty or null mappings"
	got, err := MapInput(nil, map[string]any{})
	if err != nil || !reflect.DeepEqual(got, map[string]any{}) {
		t.Fatalf("got %v err %v", got, err)
	}
}

func TestCollectsUnresolvedPathsOnceAndAnonymizesEnvNames(t *testing.T) {
	// "collects unresolved paths once and normalizes missing env reference
	// names" — insertion-ordered, deduplicated, env name never leaks.
	result, err := RenderTemplateWithRedactions(
		map[string]any{
			"first":    "{{context.fetch.output.json.customer.id}}",
			"repeated": "id={{ context.fetch.output.json.customer.id }}",
			"env":      "{{env.MISSING_PRIVATE_ENDPOINT}}",
		},
		map[string]any{
			"context": map[string]any{"fetch": map[string]any{"output": map[string]any{}}},
			"inputs":  map[string]any{},
		},
		RenderOptions{LookupEnv: fakeEnv(nil)},
	)
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	want := map[string]any{"first": "", "repeated": "id=", "env": ""}
	if !reflect.DeepEqual(result.Rendered, want) {
		t.Fatalf("rendered %#v", result.Rendered)
	}
	wantPaths := []string{"context.fetch.output.json.customer.id", "env.*"}
	if !reflect.DeepEqual(result.UnresolvedPaths, wantPaths) {
		t.Fatalf("expected stable anonymized entries %v, got %v", wantPaths, result.UnresolvedPaths)
	}
}

func TestPresentNullAndDefinedEmptyEnvAreNotMissing(t *testing.T) {
	// "does not classify present null values or defined empty env values
	// as missing"
	result, err := RenderTemplateWithRedactions(
		map[string]any{
			"nullable": "{{context.record.nullable}}",
			"emptyEnv": "{{env.EMPTY_BUT_DEFINED}}",
			"missing":  "{{context.record.absent}}",
		},
		map[string]any{
			"context": map[string]any{"record": map[string]any{"nullable": nil}},
			"inputs":  map[string]any{},
		},
		RenderOptions{LookupEnv: fakeEnv(map[string]string{"EMPTY_BUT_DEFINED": ""})},
	)
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	want := map[string]any{"nullable": "", "emptyEnv": "", "missing": ""}
	if !reflect.DeepEqual(result.Rendered, want) {
		t.Fatalf("rendered %#v", result.Rendered)
	}
	if len(result.UnresolvedPaths) != 1 || result.UnresolvedPaths[0] != "context.record.absent" {
		t.Fatalf("only the truly absent path counts: %v", result.UnresolvedPaths)
	}
}

func TestDeferredRootsStayVerbatim(t *testing.T) {
	// "preserves deferred roots while resolving immediate values in the
	// same mapping" — the loop executor's item/index bind later.
	result, err := RenderTemplateWithRedactions(
		map[string]any{"line": "{{context.prefix}}-{{item.id}}-{{index}}"},
		map[string]any{"context": map[string]any{"prefix": "customer"}, "inputs": map[string]any{}},
		RenderOptions{DeferredRoots: []string{"item", "index"}},
	)
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	want := map[string]any{"line": "customer-{{item.id}}-{{index}}"}
	if !reflect.DeepEqual(result.Rendered, want) {
		t.Fatalf("rendered %#v", result.Rendered)
	}
	if len(result.UnresolvedPaths) != 0 {
		t.Fatalf("deferred roots are not unresolved: %v", result.UnresolvedPaths)
	}
}

func TestMissingSecretIsAHardFailure(t *testing.T) {
	// "preserves the existing hard failure for a missing secret reference"
	// — an empty-string secret is missing too.
	_, err := RenderTemplateWithRedactions(
		map[string]any{"secret": "{{secret.MISSING_CUSTOMER_TOKEN}}"},
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		RenderOptions{LookupSecret: fakeSecrets(map[string]string{"MISSING_CUSTOMER_TOKEN": ""})},
	)
	var missing *MissingSecretError
	if !errors.As(err, &missing) || err.Error() != "Missing secret: MISSING_CUSTOMER_TOKEN" {
		t.Fatalf("expected the hard failure, got %v", err)
	}
}

func TestEnvValuesMeetingTheLengthFloorAreRedacted(t *testing.T) {
	// "captures env values that meet the length floor" + "skips env values
	// shorter than the 4-char floor" + "does not add the empty string when
	// the env var is unset"
	long, err := RenderTemplateWithRedactions(
		map[string]any{"token": "{{env.OPENAI_API_KEY}}"},
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		RenderOptions{LookupEnv: fakeEnv(map[string]string{"OPENAI_API_KEY": "sk-fake-secret-123456"})},
	)
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	if !reflect.DeepEqual(long.Rendered, map[string]any{"token": "sk-fake-secret-123456"}) ||
		len(long.RedactedValues) != 1 || long.RedactedValues[0] != "sk-fake-secret-123456" {
		t.Fatalf("long env value must be tracked: %+v", long)
	}

	short, _ := RenderTemplateWithRedactions(
		map[string]any{"mode": "{{env.NODE_ENV}}"},
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		RenderOptions{LookupEnv: fakeEnv(map[string]string{"NODE_ENV": "dev"})},
	)
	if !reflect.DeepEqual(short.Rendered, map[string]any{"mode": "dev"}) || len(short.RedactedValues) != 0 {
		t.Fatalf("short toy values must render verbatim untracked: %+v", short)
	}

	unset, _ := RenderTemplateWithRedactions(
		map[string]any{"token": "{{env.TOTALLY_UNSET_VAR}}"},
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		RenderOptions{LookupEnv: fakeEnv(nil)},
	)
	for _, v := range unset.RedactedValues {
		if v == "" {
			t.Fatal("the empty string must never enter the redaction list")
		}
	}
}

func TestRedactValuesScrubsSimulatedExecutorOutput(t *testing.T) {
	// "redactValues scrubs env-derived values from a simulated executor
	// output (end-to-end)"
	result, err := RenderTemplateWithRedactions(
		map[string]any{"token": "{{env.OPENAI_API_KEY}}"},
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		RenderOptions{LookupEnv: fakeEnv(map[string]string{"OPENAI_API_KEY": "sk-leaky-key-abcdef-987654321"})},
	)
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	executorOutput := map[string]any{
		"message": "used token sk-leaky-key-abcdef-987654321 to call upstream",
		"nested":  map[string]any{"copied": "sk-leaky-key-abcdef-987654321"},
	}
	want := map[string]any{
		"message": "used token [redacted] to call upstream",
		"nested":  map[string]any{"copied": "[redacted]"},
	}
	if got := RedactValues(executorOutput, result.RedactedValues); !reflect.DeepEqual(got, want) {
		t.Fatalf("scrub broken: %#v", got)
	}
}

func TestCapturesEnvAndSecretValuesInTheSamePass(t *testing.T) {
	// "captures env AND secret values in the same render pass"
	result, err := RenderTemplateWithRedactions(
		"env={{env.SOME_API_KEY}} secret={{secret.SECRET_TOKEN}}",
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		RenderOptions{
			LookupEnv:    fakeEnv(map[string]string{"SOME_API_KEY": "env-key-12345678"}),
			LookupSecret: fakeSecrets(map[string]string{"SECRET_TOKEN": "secret-value-87654321"}),
		},
	)
	if err != nil {
		t.Fatalf("render: %v", err)
	}
	seen := map[string]bool{}
	for _, v := range result.RedactedValues {
		seen[v] = true
	}
	if !seen["env-key-12345678"] || !seen["secret-value-87654321"] {
		t.Fatalf("both channels must be tracked: %v", result.RedactedValues)
	}
}

func TestUnresolvedTemplatePathErrorEnvelope(t *testing.T) {
	// The strict-policy envelope: exact message, bounded paths, truncation
	// marker — the contract's UnresolvedTemplatePathError contract.
	one := NewUnresolvedTemplatePathError([]string{"context.a.output.x"})
	if one.Error() != "Node config contains 1 unresolved template path" || one.Truncated {
		t.Fatalf("singular envelope broken: %v", one)
	}
	if one.ErrorName() != "UnresolvedTemplatePathError" ||
		one.ErrorCode() != "UNRESOLVED_TEMPLATE_PATH" || one.ErrorStatusCode() != 0 {
		t.Fatalf("structured identity broken: name=%q code=%q status=%d",
			one.ErrorName(), one.ErrorCode(), one.ErrorStatusCode())
	}
	many := make([]string, 25)
	for i := range many {
		many[i] = "context.n.output.f"
	}
	bounded := NewUnresolvedTemplatePathError(many)
	if bounded.Error() != "Node config contains 25 unresolved template paths" ||
		len(bounded.Paths) != MaxRecordedUnresolvedPaths || !bounded.Truncated {
		t.Fatalf("bounded envelope broken: %+v", bounded)
	}
}

func TestRenderTemplateCatalogAndCoalesce(t *testing.T) {
	var calls []string
	lookup := func(typeSlug, key, path string) (any, bool, error) {
		calls = append(calls, typeSlug+":"+key+":"+path)
		if typeSlug == "service" && key == "payments" {
			switch path {
			case "":
				return map[string]any{"type": "service", "externalKey": "payments", "name": "Payments"}, true, nil
			case "owner_team.approver":
				return "alice@example.com", true, nil
			case "priority":
				return float64(0), true, nil
			case "auto_approve":
				return false, true, nil
			case "empty":
				return "", true, nil
			case "nullable":
				return nil, true, nil
			}
		}
		if typeSlug == "service" && key == "broken" {
			return nil, false, errors.New("catalog lookup failed")
		}
		return nil, false, nil
	}

	scope := map[string]any{
		"context": map[string]any{
			"trigger": map[string]any{"output": map[string]any{"service": "payments", "missing": ""}},
		},
		"inputs": map[string]any{},
	}
	opts := RenderOptions{LookupCatalog: lookup}

	// 3-arg, 2-arg+suffix, 2-arg entry, and native type preservation.
	result, err := RenderTemplateWithRedactions(map[string]any{
		"approver3": `{{catalog("service", context.trigger.output.service, "owner_team.approver")}}`,
		"approver2": `{{catalog("service", context.trigger.output.service).owner_team.approver}}`,
		"entry":     `{{catalog("service", context.trigger.output.service)}}`,
		"priority":  `{{coalesce(catalog("service", context.trigger.output.service, "priority"), 5)}}`,
		"auto":      `{{coalesce(catalog("service", context.trigger.output.service, "auto_approve"), true)}}`,
		"message":   `Notify {{coalesce(catalog('service', context.trigger.output.service, 'owner_team.approver'), 'oncall-lead')}}`,
		"fallback":  `{{coalesce(catalog("service", "unknown", "owner_team.approver"), "oncall-lead")}}`,
		"emptyHit":  `{{coalesce(catalog("service", context.trigger.output.service, "empty"), "oncall-lead")}}`,
		"nullHit":   `{{coalesce(catalog("service", context.trigger.output.service, "nullable"), "oncall-lead")}}`,
		"missKey":   `{{coalesce(catalog("service", context.trigger.output.absent, "owner_team.approver"), "oncall-lead")}}`,
	}, scope, opts)
	if err != nil {
		t.Fatalf("render failed: %v", err)
	}
	if len(result.UnresolvedPaths) != 0 {
		t.Fatalf("fallback-covered coalesce must not taint UnresolvedPaths: %v", result.UnresolvedPaths)
	}
	got := result.Rendered.(map[string]any)
	if got["approver3"] != "alice@example.com" || got["approver2"] != "alice@example.com" {
		t.Fatalf("approver mismatch: %#v", got)
	}
	if entry, ok := got["entry"].(map[string]any); !ok || entry["name"] != "Payments" {
		t.Fatalf("2-arg whole reference must preserve entry map: %#v", got["entry"])
	}
	if got["priority"] != float64(0) || got["auto"] != false {
		t.Fatalf("coalesce must preserve 0 and false hits: priority=%#v auto=%#v", got["priority"], got["auto"])
	}
	if got["message"] != "Notify alice@example.com" || got["fallback"] != "oncall-lead" ||
		got["emptyHit"] != "oncall-lead" || got["nullHit"] != "oncall-lead" || got["missKey"] != "oncall-lead" {
		t.Fatalf("coalesce fallback mismatch: %#v", got)
	}

	// Standalone missing catalog and all-missing coalesce record unresolved paths (with env anonymized).
	missing, err := RenderTemplateWithRedactions(map[string]any{
		"standalone": `{{catalog("service", "unknown", "owner_team.approver")}}`,
		"allMissing": `{{coalesce(catalog("service", "unknown", "owner"), env.SECRET_FALLBACK)}}`,
	}, scope, opts)
	if err != nil {
		t.Fatalf("missing catalog must not error in lenient render: %v", err)
	}
	if !reflect.DeepEqual(missing.Rendered, map[string]any{"standalone": "", "allMissing": ""}) {
		t.Fatalf("missing catalog must render empty strings: %#v", missing.Rendered)
	}
	wantUnresolved := []string{
		`catalog("service", "unknown", "owner_team.approver")`,
		`coalesce(catalog("service", "unknown", "owner"), env.*)`,
	}
	if !reflect.DeepEqual(missing.UnresolvedPaths, wantUnresolved) {
		t.Fatalf("unresolved paths = %v, want %v", missing.UnresolvedPaths, wantUnresolved)
	}

	// A call never reads env, not even as a fallback; a plain reference still does.
	envRead := false
	envOpts := RenderOptions{LookupCatalog: lookup, LookupEnv: func(string) (string, bool) {
		envRead = true
		return "env-value", true
	}}
	for _, tmpl := range []string{
		`{{coalesce(env.TOKEN, "x")}}`, `{{coalesce(context.none, (env.TOKEN))}}`,
		`{{catalog("service", coalesce(env.TOKEN))}}`, `{{coalesce(env[0], "x")}}`, `{{coalesce(secret.TOKEN, "x")}}`,
	} {
		res, err := RenderTemplateWithRedactions(tmpl, scope, envOpts)
		if err != nil || res.Rendered != "" || len(res.UnresolvedPaths) != 1 || envRead {
			t.Fatalf("%s: rendered=%v unresolved=%v envRead=%v err=%v", tmpl, res.Rendered, res.UnresolvedPaths, envRead, err)
		}
		if !errors.Is(ValidateTemplateCalls(map[string]any{"a": []any{"x " + tmpl}}), errCallReadsSecret) {
			t.Fatalf("%s must be reported at validation", tmpl)
		}
	}
	plain, err := RenderTemplateWithRedactions("{{env.TOKEN}}", scope, envOpts)
	if err != nil || plain.Rendered != "env-value" || !slices.Equal(plain.RedactedValues, []string{"env-value"}) {
		t.Fatalf("plain env reference changed: %+v err=%v", plain, err)
	}
	for _, tmpl := range []string{
		"{{env.TOKEN}} {{secret.TOKEN}}", `{{coalesce(context.env.output, "env.TOKEN")}}`, "{{context.a}} } catalog(",
		`{{catalog("service", item.id)}} {{coalesce(catalog("team", "Core Team").a.b.c, 1)}}`,
	} {
		if err := ValidateTemplateCalls(tmpl); err != nil {
			t.Fatalf("%s must stay valid: %v", tmpl, err)
		}
	}
	for _, tmpl := range []string{
		`{{catalog("service")}}`, `{{catalog("Bad Type", "k")}}`, `{{catalog("service", " k")}}`,
		`{{catalog("service", "k").a.b.c.d}}`, `ok {{context.a}} {{catalog("service", "a}b")}}`, `{{coalesce("a"`,
	} {
		if ValidateTemplateCalls([]any{tmpl}) == nil {
			t.Fatalf("%s must be rejected", tmpl)
		}
	}

	// An id that run data carries as a number still names its entry.
	calls = nil
	numeric := map[string]any{"context": map[string]any{"id": float64(123)}}
	if _, err := RenderTemplateWithRedactions(`{{catalog("service", context.id)}}`, numeric, opts); err != nil {
		t.Fatal(err)
	}
	if _, err := EvaluateExpression(`catalog("service", context.id)`, Scope{Context: numeric["context"], LookupCatalog: lookup}); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(calls, []string{"service:123:", "service:123:"}) {
		t.Fatalf("numeric key lookups = %v", calls)
	}

	// Coalesce short-circuits on first hit.
	calls = nil
	shortCircuit, err := RenderTemplateWithRedactions(
		`{{coalesce(catalog("service", "payments", "owner_team.approver"), catalog("service", "broken", "owner"))}}`,
		scope, opts,
	)
	if err != nil || shortCircuit.Rendered != "alice@example.com" || len(calls) != 1 {
		t.Fatalf("short-circuit failed: rendered=%v err=%v calls=%v", shortCircuit.Rendered, err, calls)
	}

	// LookupCatalog error propagates fail-closed even inside coalesce and interpolation.
	for _, tmpl := range []string{
		`{{catalog("service", "broken", "tier")}}`,
		`{{coalesce(catalog("service", "broken", "tier"), "fallback")}}`,
		`prefix {{coalesce(catalog("service", "broken", "tier"), "fallback")}}`,
	} {
		if _, err := RenderTemplateWithRedactions(tmpl, scope, opts); err == nil {
			t.Fatalf("%s: expected catalog error to fail closed", tmpl)
		}
	}

	// Deferred roots inside catalog/coalesce stay verbatim until the executor's second pass.
	calls = nil
	deferred, err := RenderTemplateWithRedactions(
		`{{coalesce(catalog("service", item.service, "owner_team.approver"), "oncall-lead")}}`,
		scope,
		RenderOptions{LookupCatalog: lookup, DeferredRoots: []string{"item", "index"}},
	)
	if err != nil {
		t.Fatalf("deferred render failed: %v", err)
	}
	wantDeferred := `{{coalesce(catalog("service", item.service, "owner_team.approver"), "oncall-lead")}}`
	if deferred.Rendered != wantDeferred || len(deferred.UnresolvedPaths) != 0 || len(calls) != 0 {
		t.Fatalf("deferred call should stay verbatim untouched: rendered=%q unresolved=%v calls=%v",
			deferred.Rendered, deferred.UnresolvedPaths, calls)
	}

	// Nil LookupCatalog behaves as not-found without panicking.
	nilRes, err := RenderTemplateWithRedactions(
		`{{coalesce(catalog("service", "payments", "tier"), "default-tier")}}`,
		scope, RenderOptions{},
	)
	if err != nil || nilRes.Rendered != "default-tier" || len(nilRes.UnresolvedPaths) != 0 {
		t.Fatalf("nil LookupCatalog fallback failed: %+v err=%v", nilRes, err)
	}
}

// Authoring rejects the inner quote; a saved template must still render it.
func TestSavedTemplateArrayLiteralKeepsInnerQuote(t *testing.T) {
	rendered, err := RenderTemplateWithRedactions(`{{coalesce(context.fetch.output.tags, ['rock'n'roll', 'b'])}}`,
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}}, RenderOptions{})
	if err != nil || !reflect.DeepEqual(rendered.Rendered, []any{"rock'n'roll", "b"}) {
		t.Fatalf("rendered %#v, err %v", rendered.Rendered, err)
	}
}
