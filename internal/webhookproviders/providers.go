// Package webhookproviders verifies provider-signed inbound webhooks over raw
// bodies and projects payloads into bounded, non-secret trigger events.
package webhookproviders

import (
	"errors"
	"net/http"
	"slices"
	"strings"
	"time"
	"unicode/utf8"
)

var (
	// ErrInvalidSignature reports a missing, malformed, expired, or mismatched signature.
	ErrInvalidSignature = errors.New("invalid webhook signature")
	// ErrInvalidPayload reports a malformed or unusable webhook body/headers.
	ErrInvalidPayload = errors.New("invalid webhook payload")
)

// NormalizedEvent is the bounded, non-secret projection returned by a provider
// adapter after signature verification succeeds.
type NormalizedEvent struct {
	EventID    string
	EventType  string
	OccurredAt string
	Payload    map[string]any
}

// Provider verifies and parses signed inbound webhooks for one external source.
type Provider interface {
	// Name is the stable lowercase identifier used in URLs and node config.
	Name() string
	// CredentialKind is the vault credential kind required to verify signatures.
	CredentialKind() string
	// RoutingEventID extracts only a bounded delivery identifier before signature
	// verification. Untrusted: may only select a scoped dedupe row for captured
	// credential binding on retries.
	RoutingEventID(headers http.Header, rawBody []byte) string
	// Verify checks the cryptographic signature over rawBody using secret.
	Verify(headers http.Header, rawBody []byte, secret string, now time.Time) error
	// Parse extracts a bounded, non-secret trigger event after Verify succeeds.
	Parse(headers http.Header, rawBody []byte, now time.Time) (NormalizedEvent, error)
	// IgnoredByDefault reports whether an event type (such as GitHub's ping)
	// should return 200 ignored when allowedEvents does not explicitly include it.
	IgnoredByDefault(eventType string) bool
}

var registry = map[string]Provider{
	"github":       githubProvider{},
	"generic_hmac": genericHMACProvider{},
}

// Get returns the registered provider adapter for name.
func Get(name string) (Provider, bool) {
	p, ok := registry[strings.TrimSpace(name)]
	return p, ok
}

// Supported reports whether name is a registered inbound webhook provider.
func Supported(name string) bool {
	_, ok := Get(name)
	return ok
}

// Names returns all registered provider names in sorted order.
func Names() []string {
	names := make([]string, 0, len(registry))
	for name := range registry {
		names = append(names, name)
	}
	slices.Sort(names)
	return names
}

// EventMatchesAllowed reports whether eventType matches any entry in allowed.
// Entries match either exact eventType (case-insensitive) or the base event
// prefix before the first dot (e.g. "pull_request" matches "pull_request.opened").
func EventMatchesAllowed(eventType string, allowed []string) bool {
	eventType = strings.TrimSpace(eventType)
	if eventType == "" {
		return false
	}
	base, _, _ := strings.Cut(eventType, ".")
	for _, entry := range allowed {
		entry = strings.TrimSpace(entry)
		if entry == "" {
			continue
		}
		if strings.EqualFold(entry, eventType) || strings.EqualFold(entry, base) {
			return true
		}
	}
	return false
}

func truncateUTF8(value string, maxBytes int) string {
	if len(value) <= maxBytes {
		return value
	}
	cut := maxBytes
	for cut > 0 && !utf8.RuneStart(value[cut]) {
		cut--
	}
	return value[:cut]
}

func isSafeToken(value string, maxLen int) bool {
	if value == "" || len(value) > maxLen {
		return false
	}
	for i := 0; i < len(value); i++ {
		c := value[i]
		if c < 0x21 || c > 0x7e {
			return false
		}
	}
	return true
}

func singleHeader(headers http.Header, key string) (value string, present bool, ok bool) {
	vals := headers.Values(key)
	switch len(vals) {
	case 0:
		return "", false, true
	case 1:
		return strings.TrimSpace(vals[0]), true, true
	default:
		return "", true, false
	}
}

func parseSingleSHA256Signature(header string) (string, bool) {
	trimmed := strings.TrimSpace(header)
	if trimmed == "" || strings.Contains(trimmed, ",") {
		return "", false
	}
	hexSig, ok := strings.CutPrefix(trimmed, "sha256=")
	if !ok || len(hexSig) != 64 {
		return "", false
	}
	return strings.ToLower(hexSig), true
}
