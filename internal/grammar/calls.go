package grammar

import (
	"fmt"
	"regexp"
	"slices"
	"strings"
)

// CatalogLookupFunc resolves one org-scoped catalog entry or 2-hop attribute path.
// A nil lookup behaves as not-found; a non-nil error fails closed.
type CatalogLookupFunc func(typeSlug, key, path string) (value any, found bool, err error)

const maxCallDepth = 16

var (
	catalogSuffixPattern = regexp.MustCompile(`^(\.[A-Za-z0-9][A-Za-z0-9_-]*)+$`)
	templatePathPattern  = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_$-]*(\.[A-Za-z0-9_$-]+|\[\d+\])*$`)
	envRefInlinePattern  = regexp.MustCompile(`\b(env|secret)\.[A-Za-z0-9_$-]+`)
)

var callPrototypeKeys = map[string]bool{
	"__proto__":   true,
	"constructor": true,
	"prototype":   true,
}

type parsedCall struct {
	name   string
	args   []string
	suffix string
}

func hasGrammarCallPrefix(s string) bool {
	return strings.HasPrefix(s, "catalog(") || strings.HasPrefix(s, "coalesce(")
}

func parseCall(trimmed string) (parsedCall, error) {
	var name string
	switch {
	case strings.HasPrefix(trimmed, "catalog("):
		name = "catalog"
	case strings.HasPrefix(trimmed, "coalesce("):
		name = "coalesce"
	default:
		return parsedCall{}, fmt.Errorf("Unsupported expression token: %s", trimmed)
	}

	openIdx := len(name)
	parenDepth, bracketDepth := 0, 0
	var quote byte
	closeIdx := -1
	for i := openIdx; i < len(trimmed); i++ {
		ch := trimmed[i]
		if (ch == '"' || ch == '\'') && !isEscaped(trimmed, i) {
			switch quote {
			case ch:
				quote = 0
			case 0:
				quote = ch
			}
			continue
		}
		if quote != 0 {
			continue
		}
		switch ch {
		case '(':
			parenDepth++
		case ')':
			parenDepth--
			if parenDepth == 0 {
				if bracketDepth != 0 {
					return parsedCall{}, fmt.Errorf("Unbalanced brackets in %s() call", name)
				}
				closeIdx = i
			}
		case '[':
			bracketDepth++
		case ']':
			bracketDepth--
			if bracketDepth < 0 {
				return parsedCall{}, fmt.Errorf("Unbalanced brackets in %s() call", name)
			}
		}
		if closeIdx >= 0 {
			break
		}
	}
	if closeIdx < 0 || quote != 0 || parenDepth != 0 || bracketDepth != 0 {
		return parsedCall{}, fmt.Errorf("Unterminated %s() call", name)
	}

	rawSuffix := trimmed[closeIdx+1:]
	suffix := ""
	if rawSuffix != "" {
		if name != "catalog" {
			return parsedCall{}, fmt.Errorf("Unexpected trailing text after %s(): %s", name, rawSuffix)
		}
		if !catalogSuffixPattern.MatchString(rawSuffix) {
			return parsedCall{}, fmt.Errorf("Invalid catalog() property path: %s", rawSuffix)
		}
		suffix = rawSuffix[1:]
		for seg := range strings.SplitSeq(suffix, ".") {
			if callPrototypeKeys[seg] {
				return parsedCall{}, fmt.Errorf("Invalid catalog() property path: %s", rawSuffix)
			}
		}
	}

	argsRaw := strings.TrimSpace(trimmed[openIdx+1 : closeIdx])
	var args []string
	if argsRaw != "" {
		args = splitTopLevel(argsRaw, ",")
		if slices.Contains(args, "") {
			return parsedCall{}, fmt.Errorf("Expression value cannot be empty")
		}
		for _, arg := range args {
			if literal := stripOuterParens(arg); isQuoted(literal) && !isSingleLiteral(literal) {
				return parsedCall{}, fmt.Errorf("Unsupported expression token: %s", arg)
			}
		}
	}

	switch name {
	case "catalog":
		if len(args) < 2 || len(args) > 3 {
			return parsedCall{}, fmt.Errorf("catalog() requires 2 or 3 arguments")
		}
		if len(args) == 3 && suffix != "" {
			return parsedCall{}, fmt.Errorf("catalog() with a path argument cannot also have a dotted suffix")
		}
	case "coalesce":
		if len(args) < 1 {
			return parsedCall{}, fmt.Errorf("coalesce() requires at least 1 argument")
		}
	}

	return parsedCall{name: name, args: args, suffix: suffix}, nil
}

// isSingleLiteral rejects arguments such as "a" + "b", which isQuoted accepts
// because stored comparisons may hold an unescaped inner quote.
func isSingleLiteral(quoted string) bool {
	for i := 1; i < len(quoted); i++ {
		if quoted[i] == quoted[0] && !isEscaped(quoted, i) {
			return i == len(quoted)-1
		}
	}
	return false
}

// isCoalesceHit reports whether a resolved value stops coalesce evaluation:
// any found, non-nil, non-empty-string value (including false and 0) matches.
func isCoalesceHit(v any, found bool) bool {
	if !found || v == nil || isUndefined(v) {
		return false
	}
	if s, ok := v.(string); ok && s == "" {
		return false
	}
	return true
}

func evalExpressionCall(trimmed string, scope Scope, validateOnly bool, depth int) (any, error) {
	if depth > maxCallDepth {
		return nil, fmt.Errorf("Expression call nesting exceeds maximum depth %d", maxCallDepth)
	}
	call, err := parseCall(trimmed)
	if err != nil {
		return nil, err
	}

	switch call.name {
	case "catalog":
		typeVal, err := readValueDepth(call.args[0], scope, validateOnly, depth+1)
		if err != nil {
			return nil, err
		}
		keyVal, err := readValueDepth(call.args[1], scope, validateOnly, depth+1)
		if err != nil {
			return nil, err
		}
		hasPathArg := len(call.args) == 3
		var pathVal any
		if hasPathArg {
			pathVal, err = readValueDepth(call.args[2], scope, validateOnly, depth+1)
			if err != nil {
				return nil, err
			}
		}
		if validateOnly {
			if err := validateCatalogStaticArgs(typeVal, keyVal, pathVal, hasPathArg); err != nil {
				return nil, err
			}
			// Return undef so operator-contract checks still validate the
			// partner operand while treating catalog results as dynamic.
			return undef, nil
		}
		typeSlug, ok := typeVal.(string)
		if !ok || typeSlug == "" {
			return nil, nil
		}
		key, ok := keyVal.(string)
		if !ok || key == "" {
			return nil, nil
		}
		path := call.suffix
		if hasPathArg {
			p, ok := pathVal.(string)
			if !ok {
				return nil, nil
			}
			path = p
		}
		if scope.LookupCatalog == nil {
			return nil, nil
		}
		val, found, err := scope.LookupCatalog(typeSlug, key, path)
		if err != nil {
			return nil, err
		}
		if !found {
			return nil, nil
		}
		return val, nil

	case "coalesce":
		if validateOnly {
			for _, arg := range call.args {
				if _, err := readValueDepth(arg, scope, true, depth+1); err != nil {
					return nil, err
				}
			}
			return undef, nil
		}
		for _, arg := range call.args {
			val, err := readValueDepth(arg, scope, false, depth+1)
			if err != nil {
				return nil, err
			}
			if isCoalesceHit(val, true) {
				return val, nil
			}
		}
		return nil, nil
	}

	return nil, fmt.Errorf("Unsupported expression token: %s", trimmed)
}

func validateCatalogStaticArgs(typeVal, keyVal, pathVal any, hasPathArg bool) error {
	if !isUndefined(typeVal) {
		if s, ok := typeVal.(string); !ok || s == "" {
			return fmt.Errorf("catalog() type must be a non-empty string")
		}
	}
	if !isUndefined(keyVal) {
		if s, ok := keyVal.(string); !ok || s == "" {
			return fmt.Errorf("catalog() key must be a non-empty string")
		}
	}
	if hasPathArg && !isUndefined(pathVal) {
		if _, ok := pathVal.(string); !ok {
			return fmt.Errorf("catalog() path must be a string")
		}
	}
	return nil
}

// inspectTemplateCall validates call syntax inside a {{...}} template without
// invoking any lookups and reports whether any referenced path root is deferred.
func inspectTemplateCall(expr string, deferredRoots map[string]bool, depth int) (valid bool, deferred bool) {
	if depth > maxCallDepth {
		return false, false
	}
	call, err := parseCall(expr)
	if err != nil {
		return false, false
	}
	for i, arg := range call.args {
		argValid, argDeferred, staticVal := inspectTemplateArg(arg, deferredRoots, depth+1)
		if !argValid {
			return false, false
		}
		if argDeferred {
			deferred = true
		}
		if call.name == "catalog" && !isUndefined(staticVal) {
			switch i {
			case 0:
				if s, ok := staticVal.(string); !ok || s == "" {
					return false, false
				}
			case 1:
				if s, ok := staticVal.(string); !ok || s == "" {
					return false, false
				}
			case 2:
				if _, ok := staticVal.(string); !ok {
					return false, false
				}
			}
		}
	}
	return true, deferred
}

func inspectTemplateArg(token string, deferredRoots map[string]bool, depth int) (valid bool, deferred bool, staticVal any) {
	trimmed := stripOuterParens(strings.TrimSpace(token))
	if trimmed == "" {
		return false, false, undef
	}
	switch trimmed {
	case "true":
		return true, false, true
	case "false":
		return true, false, false
	case "null":
		return true, false, nil
	}
	if strings.HasPrefix(trimmed, "[") && strings.HasSuffix(trimmed, "]") {
		arr, err := parsePrimitiveArray(trimmed)
		if err != nil {
			return false, false, undef
		}
		return true, false, arr
	}
	if numberLiteralPattern.MatchString(trimmed) {
		return true, false, jsNumber(trimmed)
	}
	if isQuoted(trimmed) {
		return true, false, trimmed[1 : len(trimmed)-1]
	}
	if hasGrammarCallPrefix(trimmed) {
		ok, def := inspectTemplateCall(trimmed, deferredRoots, depth)
		return ok, def, undef
	}
	if !templatePathPattern.MatchString(trimmed) {
		return false, false, undef
	}
	normalized := pathIndexPattern.ReplaceAllString(trimmed, ".$1")
	for seg := range strings.SplitSeq(normalized, ".") {
		if callPrototypeKeys[seg] {
			return false, false, undef
		}
	}
	root := pathRoot(normalized)
	// Scanners for env and secret references only see {{env.X}} / {{secret.X}}.
	if root == "env" || root == "secret" {
		return false, false, undef
	}
	return true, deferredRoots[root], undef
}

// CallReadsEnv reports whether any string in value has a template call with an
// env reference among its arguments.
func CallReadsEnv(value any) bool {
	switch v := value.(type) {
	case string:
		for _, match := range multiRefPattern.FindAllStringSubmatch(v, -1) {
			if callArgsReadEnv(strings.TrimSpace(match[1]), 0) {
				return true
			}
		}
	case []any:
		return slices.ContainsFunc(v, CallReadsEnv)
	case map[string]any:
		for _, item := range v {
			if CallReadsEnv(item) {
				return true
			}
		}
	}
	return false
}

func callArgsReadEnv(expr string, depth int) bool {
	if depth > maxCallDepth || !hasGrammarCallPrefix(expr) {
		return false
	}
	call, err := parseCall(expr)
	if err != nil {
		return false
	}
	return slices.ContainsFunc(call.args, func(arg string) bool {
		arg = stripOuterParens(arg)
		return pathRoot(pathIndexPattern.ReplaceAllString(arg, ".$1")) == "env" || callArgsReadEnv(arg, depth+1)
	})
}

func evalTemplateValue(token string, scope map[string]any, state *renderState, depth int) (any, bool, error) {
	if depth > maxCallDepth {
		return nil, false, nil
	}
	trimmed := stripOuterParens(strings.TrimSpace(token))
	switch trimmed {
	case "true":
		return true, true, nil
	case "false":
		return false, true, nil
	case "null":
		return nil, true, nil
	}
	if strings.HasPrefix(trimmed, "[") && strings.HasSuffix(trimmed, "]") {
		arr, err := parsePrimitiveArray(trimmed)
		if err != nil {
			return nil, false, nil
		}
		return arr, true, nil
	}
	if numberLiteralPattern.MatchString(trimmed) {
		return jsNumber(trimmed), true, nil
	}
	if isQuoted(trimmed) {
		return trimmed[1 : len(trimmed)-1], true, nil
	}
	if hasGrammarCallPrefix(trimmed) {
		call, err := parseCall(trimmed)
		if err != nil {
			return nil, false, nil
		}
		switch call.name {
		case "catalog":
			typeVal, typeFound, err := evalTemplateValue(call.args[0], scope, state, depth+1)
			if err != nil {
				return nil, false, err
			}
			keyVal, keyFound, err := evalTemplateValue(call.args[1], scope, state, depth+1)
			if err != nil {
				return nil, false, err
			}
			path := call.suffix
			if len(call.args) == 3 {
				pathVal, pathFound, err := evalTemplateValue(call.args[2], scope, state, depth+1)
				if err != nil {
					return nil, false, err
				}
				p, ok := pathVal.(string)
				if !pathFound || !ok {
					return nil, false, nil
				}
				path = p
			}
			typeSlug, typeOK := typeVal.(string)
			key, keyOK := keyVal.(string)
			if !typeFound || !typeOK || typeSlug == "" || !keyFound || !keyOK || key == "" {
				return nil, false, nil
			}
			if state.opts.LookupCatalog == nil {
				return nil, false, nil
			}
			return state.opts.LookupCatalog(typeSlug, key, path)

		case "coalesce":
			for _, arg := range call.args {
				val, found, err := evalTemplateValue(arg, scope, state, depth+1)
				if err != nil {
					return nil, false, err
				}
				if isCoalesceHit(val, found) {
					return val, true, nil
				}
			}
			return nil, false, nil
		}
	}
	normalized := pathIndexPattern.ReplaceAllString(trimmed, ".$1")
	val, found := GetByPath(scope, normalized)
	return val, found, nil
}

func parsePrimitiveArray(trimmed string) ([]any, error) {
	inner := strings.TrimSpace(trimmed[1 : len(trimmed)-1])
	if inner == "" {
		return []any{}, nil
	}
	items := splitTopLevel(inner, ",")
	out := make([]any, 0, len(items))
	for _, item := range items {
		parsed, err := readPrimitiveArrayItem(item)
		if err != nil {
			return nil, err
		}
		out = append(out, parsed)
	}
	return out, nil
}
