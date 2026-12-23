package grammar

import (
	"cmp"
	"errors"
	"fmt"
	"maps"
	"math"
	"regexp"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"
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

// Catalog reference limits. The catalog applies them to lookups and the
// grammar to literals, so a call that saves can also resolve.
const (
	MaxCatalogPathSegments = 3
	maxCatalogPathBytes    = 256
	maxCatalogKeyRunes     = 128
)

var (
	catalogSlugPattern    = regexp.MustCompile(`^[a-z0-9][a-z0-9_-]{0,63}$`)
	catalogSegmentPattern = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`)
)

// ValidateCatalogSlug checks a type or relation slug; label names it.
func ValidateCatalogSlug(label, slug string) error {
	if !catalogSlugPattern.MatchString(slug) {
		return fmt.Errorf("%s must match %s", label, catalogSlugPattern)
	}
	return nil
}

// ValidateCatalogKey checks an entry's external key.
func ValidateCatalogKey(key string) error {
	switch {
	case key == "" || strings.TrimSpace(key) != key:
		return errors.New("externalKey must be non-empty without leading or trailing whitespace")
	case utf8.RuneCountInString(key) > maxCatalogKeyRunes:
		return fmt.Errorf("externalKey must be at most %d characters", maxCatalogKeyRunes)
	case HasControlChars(key):
		return errors.New("externalKey must not contain control characters")
	}
	return nil
}

// HasControlChars reports control or invisible zero-width characters.
func HasControlChars(s string) bool {
	return strings.ContainsFunc(s, func(r rune) bool {
		return unicode.IsControl(r) || r == '\u200b' || r == '\u200c' || r == '\u200d' || r == '\ufeff'
	})
}

// ValidateCatalogPath checks a dotted lookup path; empty reads the entry.
func ValidateCatalogPath(path string) error {
	if path == "" {
		return nil
	}
	if len(path) > maxCatalogPathBytes {
		return fmt.Errorf("lookup path exceeds %d bytes", maxCatalogPathBytes)
	}
	segments := strings.Split(path, ".")
	if len(segments) > MaxCatalogPathSegments {
		return fmt.Errorf("path has %d segments (max %d relation hops plus 1 attribute)", len(segments), MaxCatalogPathSegments-1)
	}
	for _, segment := range segments {
		if !catalogSegmentPattern.MatchString(segment) || callPrototypeKeys[segment] {
			return fmt.Errorf("invalid path segment %q", segment)
		}
	}
	return nil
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
					return parsedCall{}, syntaxErrorf("Unbalanced brackets in %s() call", name)
				}
				closeIdx = i
			}
		case '[':
			bracketDepth++
		case ']':
			bracketDepth--
			if bracketDepth < 0 {
				return parsedCall{}, syntaxErrorf("Unbalanced brackets in %s() call", name)
			}
		}
		if closeIdx >= 0 {
			break
		}
	}
	if closeIdx < 0 || quote != 0 || parenDepth != 0 || bracketDepth != 0 {
		return parsedCall{}, syntaxErrorf("Unterminated %s() call", name)
	}

	rawSuffix := trimmed[closeIdx+1:]
	suffix := ""
	if rawSuffix != "" {
		if name != "catalog" {
			return parsedCall{}, syntaxErrorf("Unexpected trailing text after %s(): %s", name, rawSuffix)
		}
		if !catalogSuffixPattern.MatchString(rawSuffix) {
			return parsedCall{}, syntaxErrorf("Invalid catalog() property path: %s", rawSuffix)
		}
		suffix = rawSuffix[1:]
		for seg := range strings.SplitSeq(suffix, ".") {
			if callPrototypeKeys[seg] {
				return parsedCall{}, syntaxErrorf("Invalid catalog() property path: %s", rawSuffix)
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
			return parsedCall{}, syntaxErrorf("catalog() requires 2 or 3 arguments")
		}
		if len(args) == 3 && suffix != "" {
			return parsedCall{}, syntaxErrorf("catalog() with a path argument cannot also have a dotted suffix")
		}
	case "coalesce":
		if len(args) < 1 {
			return parsedCall{}, syntaxErrorf("coalesce() requires at least 1 argument")
		}
	}

	return parsedCall{name: name, args: args, suffix: suffix}, nil
}

// isSingleLiteral rejects arguments such as "a" + "b", which isQuoted accepts
// because stored comparisons may hold an unescaped inner quote.
func isSingleLiteral(quoted string) bool {
	if !isQuoted(quoted) {
		return false
	}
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
		return nil, syntaxErrorf("Expression call nesting exceeds maximum depth %d", maxCallDepth)
	}
	call, err := parseCall(trimmed)
	if err != nil {
		return nil, err
	}

	switch call.name {
	case "catalog":
		if scope.CatalogRefused != nil {
			return nil, scope.CatalogRefused
		}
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
			if !hasPathArg {
				pathVal = call.suffix
			}
			if err := validateCatalogStaticArgs(typeVal, keyVal, pathVal); err != nil {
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
		key := catalogKey(keyVal)
		if key == "" {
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

// catalogKey reads an external key from run data, where an id such as 123 is a
// JSON number. Anything else is no key.
func catalogKey(value any) string {
	switch v := value.(type) {
	case string:
		return v
	case float64:
		if !math.IsNaN(v) && !math.IsInf(v, 0) {
			return jsString(v)
		}
	}
	return ""
}

// validateCatalogStaticArgs checks the arguments known before a run; undef
// marks one that is not.
func validateCatalogStaticArgs(typeVal, keyVal, pathVal any) error {
	check := func(name string, value any, validate func(string) error) error {
		if isUndefined(value) {
			return nil
		}
		text, ok := value.(string)
		if !ok {
			return fmt.Errorf("catalog() %s must be a string", name)
		}
		if err := validate(text); err != nil {
			return fmt.Errorf("catalog() %s: %w", name, err)
		}
		return nil
	}
	return cmp.Or(
		check("type", typeVal, func(slug string) error { return ValidateCatalogSlug("slug", slug) }),
		check("key", keyVal, ValidateCatalogKey),
		check("path", pathVal, ValidateCatalogPath),
	)
}

// Scanners for env and secret references only see {{env.X}} / {{secret.X}}.
var errCallReadsSecret = errors.New("catalog() and coalesce() arguments cannot read env.* or secret.*; use {{env.NAME}} or {{secret.NAME}} on its own")

// inspectTemplateCall validates a call inside a {{...}} template without
// running lookups and reports whether any path root it reads is deferred.
func inspectTemplateCall(expr string, deferredRoots map[string]bool, depth int) (deferred bool, err error) {
	if depth > maxCallDepth {
		return false, syntaxErrorf("Expression call nesting exceeds maximum depth %d", maxCallDepth)
	}
	call, err := parseCall(expr)
	if err != nil {
		return false, err
	}
	static := make([]any, len(call.args), 3)
	for i, arg := range call.args {
		argDeferred, value, err := inspectTemplateArg(arg, deferredRoots, depth+1)
		if err != nil {
			return false, err
		}
		deferred = deferred || argDeferred
		static[i] = value
	}
	if call.name == "catalog" {
		if len(static) == 2 {
			static = append(static, call.suffix)
		}
		if err := validateCatalogStaticArgs(static[0], static[1], static[2]); err != nil {
			return false, err
		}
	}
	return deferred, nil
}

func inspectTemplateArg(token string, deferredRoots map[string]bool, depth int) (deferred bool, staticVal any, err error) {
	trimmed := stripOuterParens(strings.TrimSpace(token))
	switch trimmed {
	case "true":
		return false, true, nil
	case "false":
		return false, false, nil
	case "null":
		return false, nil, nil
	}
	if strings.HasPrefix(trimmed, "[") && strings.HasSuffix(trimmed, "]") {
		items, err := parsePrimitiveArray(trimmed, isQuoted)
		return false, items, err
	}
	if numberLiteralPattern.MatchString(trimmed) {
		return false, jsNumber(trimmed), nil
	}
	if isQuoted(trimmed) {
		return false, trimmed[1 : len(trimmed)-1], nil
	}
	if hasGrammarCallPrefix(trimmed) {
		deferred, err := inspectTemplateCall(trimmed, deferredRoots, depth)
		return deferred, undef, err
	}
	normalized := pathIndexPattern.ReplaceAllString(trimmed, ".$1")
	root := pathRoot(normalized)
	if root == "env" || root == "secret" {
		return false, undef, errCallReadsSecret
	}
	if !templatePathPattern.MatchString(trimmed) {
		return false, undef, fmt.Errorf("Unsupported expression token: %s", trimmed)
	}
	for segment := range strings.SplitSeq(normalized, ".") {
		if callPrototypeKeys[segment] {
			return false, undef, fmt.Errorf("Unsupported expression token: %s", trimmed)
		}
	}
	return deferredRoots[root], undef, nil
}

var templateCallOpen = regexp.MustCompile(`\{\{\s*(?:catalog|coalesce)\(`)

// ValidateTemplateCalls reports the first call inside a {{...}} template that
// could never resolve, at any depth of value.
func ValidateTemplateCalls(value any) error {
	switch v := value.(type) {
	case string:
		for _, open := range templateCallOpen.FindAllStringIndex(v, -1) {
			rest := v[open[0]:]
			match := multiRefPattern.FindStringSubmatchIndex(rest)
			if match == nil || match[0] != 0 {
				return errors.New("a template call must close with }} and cannot contain }")
			}
			if _, err := inspectTemplateCall(strings.TrimSpace(rest[match[2]:match[3]]), nil, 0); err != nil {
				return err
			}
		}
	case []any:
		for _, item := range v {
			if err := ValidateTemplateCalls(item); err != nil {
				return err
			}
		}
	case map[string]any:
		for _, key := range slices.Sorted(maps.Keys(v)) {
			if err := ValidateTemplateCalls(v[key]); err != nil {
				return err
			}
		}
	}
	return nil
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
		arr, err := parsePrimitiveArray(trimmed, isQuoted)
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
			key := catalogKey(keyVal)
			if !typeFound || !typeOK || typeSlug == "" || !keyFound || key == "" {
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

func parsePrimitiveArray(trimmed string, isLiteral func(string) bool) ([]any, error) {
	inner := strings.TrimSpace(trimmed[1 : len(trimmed)-1])
	if inner == "" {
		return []any{}, nil
	}
	items := splitTopLevel(inner, ",")
	out := make([]any, 0, len(items))
	for _, item := range items {
		parsed, err := readPrimitiveArrayItem(item, isLiteral)
		if err != nil {
			return nil, err
		}
		out = append(out, parsed)
	}
	return out, nil
}
