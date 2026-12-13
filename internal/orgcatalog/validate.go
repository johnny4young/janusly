// Package orgcatalog manages an organization's non-secret operational context
// catalog (types, entries, and directed links) with atomic declarative sync
// and bounded 2-hop graph lookup.
package orgcatalog

import (
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"regexp"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/signature"
)

const (
	MaxSyncEntries     = 500
	MaxLinksPerEntry   = 50
	MaxLookupHops      = 2
	MaxPathSegments    = MaxLookupHops + 1
	MaxAttributesBytes = 16 << 10
	MaxAttributesDepth = 8
	MaxCoalesceKeys    = 10
	DefaultListLimit   = 100
	MaxListLimit       = 500
	maxReportedOwners  = 10
)

var (
	ErrInvalidInput      = errors.New("invalid catalog input")
	ErrTypeNotFound      = errors.New("catalog type not found")
	ErrUnknownLinkTarget = errors.New("catalog link target not found")
	ErrHopLimitExceeded  = errors.New("catalog lookup exceeds maximum 2 relation hops")
	ErrSourceConflict    = errors.New("catalog entries owned by another source")
)

// Escalation metadata leaks secrets the shared key pattern lets through:
// routing keys, webhook URLs, DSNs and credential-bearing connection URLs.
var (
	catalogSensitiveKeyParts = []string{
		"secret", "password", "passwd", "token", "apikey", "privatekey", "accesskey",
		"routingkey", "integrationkey", "signingkey", "webhook", "connectionstring", "credential",
	}
	keySeparators      = strings.NewReplacer("_", "", "-", "", ".", "", " ", "")
	secretValuePattern = regexp.MustCompile(`(?i)[a-z][a-z0-9+.-]*://[^/\s@]*:[^/\s@]+@|hooks\.slack\.com/services/|discord(?:app)?\.com/api/webhooks/`)
)

func isSensitiveAttributeKey(key string) bool {
	if grammar.IsSensitiveKey(key) {
		return true
	}
	normalized := strings.ToLower(keySeparators.Replace(key))
	for _, part := range catalogSensitiveKeyParts {
		if strings.Contains(normalized, part) {
			return true
		}
	}
	return strings.HasSuffix(normalized, "dsn")
}

var (
	slugPattern        = regexp.MustCompile(`^[a-z0-9][a-z0-9_-]{0,63}$`)
	pathSegmentPattern = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`)
	prototypeKeys      = map[string]bool{
		"__proto__":   true,
		"constructor": true,
		"prototype":   true,
	}
)

// ValidateSlug checks a catalog type slug or link relation name.
func ValidateSlug(slug string) error {
	if !slugPattern.MatchString(slug) {
		return fmt.Errorf("%w: slug must match ^[a-z0-9][a-z0-9_-]{0,63}$", ErrInvalidInput)
	}
	return nil
}

// ValidateRelation checks an outbound link relation name.
func ValidateRelation(relation string) error {
	if !slugPattern.MatchString(relation) {
		return fmt.Errorf("%w: relation must match ^[a-z0-9][a-z0-9_-]{0,63}$", ErrInvalidInput)
	}
	return nil
}

// ValidateExternalKey checks an entry external_key.
func ValidateExternalKey(key string) error {
	trimmed := strings.TrimSpace(key)
	if trimmed == "" || trimmed != key {
		return fmt.Errorf("%w: externalKey must be non-empty without leading or trailing whitespace", ErrInvalidInput)
	}
	if utf8.RuneCountInString(key) > 128 {
		return fmt.Errorf("%w: externalKey must be at most 128 characters", ErrInvalidInput)
	}
	if hasControlChars(key) {
		return fmt.Errorf("%w: externalKey must not contain control characters", ErrInvalidInput)
	}
	return nil
}

// ValidateTypeName checks a catalog type display name.
func ValidateTypeName(name string) (string, error) {
	trimmed := strings.TrimSpace(name)
	if trimmed == "" || utf8.RuneCountInString(trimmed) > 120 {
		return "", fmt.Errorf("%w: name must be 1 to 120 characters", ErrInvalidInput)
	}
	if hasControlChars(trimmed) {
		return "", fmt.Errorf("%w: name must not contain control characters", ErrInvalidInput)
	}
	return signature.ScrubSecretShapes(trimmed), nil
}

// ValidateEntryName checks a catalog entry display name.
func ValidateEntryName(name string) (string, error) {
	trimmed := strings.TrimSpace(name)
	if trimmed == "" || utf8.RuneCountInString(trimmed) > 200 {
		return "", fmt.Errorf("%w: entry name must be 1 to 200 characters", ErrInvalidInput)
	}
	if hasControlChars(trimmed) {
		return "", fmt.Errorf("%w: entry name must not contain control characters", ErrInvalidInput)
	}
	return signature.ScrubSecretShapes(trimmed), nil
}

// ValidateDescription checks and scrubs a catalog type description.
func ValidateDescription(description string) (string, error) {
	trimmed := strings.TrimSpace(description)
	if utf8.RuneCountInString(trimmed) > 500 {
		return "", fmt.Errorf("%w: description must be at most 500 characters", ErrInvalidInput)
	}
	return signature.ScrubSecretShapes(trimmed), nil
}

// ValidateSource checks a catalog entry sync source tag.
func ValidateSource(source string) (string, error) {
	trimmed := strings.TrimSpace(source)
	if trimmed == "" {
		return "api", nil
	}
	if utf8.RuneCountInString(trimmed) > 64 || hasControlChars(trimmed) {
		return "", fmt.Errorf("%w: source must be 1 to 64 printable characters", ErrInvalidInput)
	}
	return trimmed, nil
}

// ValidateLookupPath splits and validates a dot-separated lookup path.
// An empty path is valid and resolves the target entry itself.
func ValidateLookupPath(path string) ([]string, error) {
	if path == "" {
		return nil, nil
	}
	if len(path) > 256 {
		return nil, fmt.Errorf("%w: lookup path exceeds 256 bytes", ErrInvalidInput)
	}
	segments := strings.Split(path, ".")
	if len(segments) > MaxPathSegments {
		return nil, fmt.Errorf("%w: path has %d segments (max %d relation hops plus 1 attribute)",
			ErrHopLimitExceeded, len(segments), MaxLookupHops)
	}
	for _, seg := range segments {
		if !pathSegmentPattern.MatchString(seg) || prototypeKeys[seg] {
			return nil, fmt.Errorf("%w: invalid path segment %q", ErrInvalidInput, seg)
		}
	}
	return segments, nil
}

// SanitizeAttributes validates operational metadata bounds, rejects prototype
// keys, and redacts secret-shaped keys and values without mutating input.
func SanitizeAttributes(attrs map[string]any) (map[string]any, int, error) {
	if attrs == nil {
		return map[string]any{}, 0, nil
	}
	redacted := 0
	clean, err := sanitizeObject(attrs, 1, &redacted, true)
	if err != nil {
		return nil, 0, err
	}
	raw, err := json.Marshal(clean)
	if err != nil {
		return nil, 0, fmt.Errorf("%w: attributes must be valid JSON", ErrInvalidInput)
	}
	if len(raw)+fixedPointGrowth(clean) > MaxAttributesBytes {
		return nil, 0, fmt.Errorf("%w: attributes exceed %d bytes", ErrInvalidInput, MaxAttributesBytes)
	}
	return clean, redacted, nil
}

// fixedPointGrowth counts the bytes jsonb adds when it prints exponent
// numbers in fixed-point, so the cap also bounds what reads return.
func fixedPointGrowth(val any) int {
	switch typed := val.(type) {
	case json.Number:
		return fixedPointLen(string(typed)) - len(typed)
	case map[string]any:
		growth := 0
		for _, item := range typed {
			growth += fixedPointGrowth(item)
		}
		return growth
	case []any:
		growth := 0
		for _, item := range typed {
			growth += fixedPointGrowth(item)
		}
		return growth
	default:
		return 0
	}
}

func fixedPointLen(s string) int {
	idx := strings.IndexAny(s, "eE")
	if idx < 0 {
		return len(s)
	}
	exp, err := strconv.Atoi(s[idx+1:])
	if err != nil {
		return len(s)
	}
	mantissa, sign := s[:idx], 0
	if strings.HasPrefix(mantissa, "-") {
		mantissa, sign = mantissa[1:], 1
	}
	intPart, frac, _ := strings.Cut(mantissa, ".")
	n := sign + max(1, len(intPart)+exp)
	if scale := len(frac) - exp; scale > 0 {
		n += 1 + scale
	}
	return n
}

func sanitizeObject(in map[string]any, depth int, redacted *int, validateNumbers bool) (map[string]any, error) {
	if depth > MaxAttributesDepth {
		return nil, fmt.Errorf("%w: attributes exceed maximum nesting depth %d", ErrInvalidInput, MaxAttributesDepth)
	}
	out := make(map[string]any, len(in))
	for key, val := range in {
		if prototypeKeys[key] || hasControlChars(key) {
			return nil, fmt.Errorf("%w: invalid attribute key %q", ErrInvalidInput, key)
		}
		if isSensitiveAttributeKey(key) {
			out[key] = grammar.RedactedPlaceholder
			*redacted++
			continue
		}
		cleanVal, err := sanitizeValue(val, depth+1, redacted, validateNumbers)
		if err != nil {
			return nil, err
		}
		out[key] = cleanVal
	}
	return out, nil
}

func sanitizeValue(val any, depth int, redacted *int, validateNumbers bool) (any, error) {
	if depth > MaxAttributesDepth {
		return nil, fmt.Errorf("%w: attributes exceed maximum nesting depth %d", ErrInvalidInput, MaxAttributesDepth)
	}
	switch typed := val.(type) {
	case string:
		if secretValuePattern.MatchString(typed) {
			*redacted++
			return grammar.RedactedPlaceholder, nil
		}
		scrubbed := signature.ScrubSecretShapes(typed)
		if scrubbed != typed {
			*redacted++
		}
		return scrubbed, nil
	case json.Number:
		if validateNumbers {
			if err := validateJSONNumber(typed); err != nil {
				return nil, err
			}
		}
		return typed, nil
	case map[string]any:
		return sanitizeObject(typed, depth, redacted, validateNumbers)
	case []any:
		out := make([]any, len(typed))
		for i, item := range typed {
			cleanItem, err := sanitizeValue(item, depth+1, redacted, validateNumbers)
			if err != nil {
				return nil, err
			}
			out[i] = cleanItem
		}
		return out, nil
	default:
		return val, nil
	}
}

// Keep exact integer digits while rejecting extreme exponents that overflow
// PostgreSQL numeric (22003) or blow up fixed-point jsonb output.
func validateJSONNumber(n json.Number) error {
	s := string(n)
	f, err := n.Float64()
	if err != nil || math.IsInf(f, 0) || math.IsNaN(f) {
		return fmt.Errorf("%w: numeric attribute out of range", ErrInvalidInput)
	}
	if idx := strings.IndexAny(s, "eE"); idx >= 0 {
		exp, expErr := strconv.Atoi(s[idx+1:])
		if expErr != nil || exp < -324 || exp > 308 {
			return fmt.Errorf("%w: numeric attribute exponent out of range", ErrInvalidInput)
		}
	}
	return nil
}

func hasControlChars(s string) bool {
	for _, r := range s {
		if unicode.IsControl(r) || r == '\u200b' || r == '\u200c' || r == '\u200d' || r == '\ufeff' {
			return true
		}
	}
	return false
}
