// Package httpcontract owns the process-wide outbound HTTP resource limits.
// Keeping these values outside the executor and org-config packages prevents
// the authoring, tenant-default, and runtime boundaries from drifting.
package httpcontract

import (
	"encoding/json"
	"fmt"
	"math"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/johnny4young/janusly/internal/grammar"
	"golang.org/x/net/http/httpguts"
	"golang.org/x/net/publicsuffix"
)

const (
	DefaultTimeoutMS        = 30_000
	MaxTimeoutMS            = 600_000
	DefaultMaxResponseBytes = 1_000_000
	// MaxResponseBytes admits the documented 50 MB streaming use case while
	// retaining a process-wide ceiling for buffered responses and persisted
	// node output.
	MaxResponseBytes     = 64 * 1_048_576
	DefaultMaxRedirects  = 5
	MaxRedirects         = 20
	DefaultStreamPreview = 65_536
	MinStreamPreview     = 1_024
	MaxStreamPreview     = 1_048_576
	MaxURLBytes          = 4_096
	MaxHeaderCount       = 64
	MaxHeaderNameBytes   = 128
	// MaxCredentialNameBytes matches the vault's credential name limit.
	MaxCredentialNameBytes = 200
	MaxHeaderValueBytes    = 8 << 10
	MaxHeaderBytes         = 32 << 10
	MaxRequestBodyBytes    = 2 << 20
)

// Bounds are the tenant-effective outbound HTTP defaults.
type Bounds struct {
	TimeoutMs          float64
	MaxResponseBytes   int
	MaxRedirects       int
	StreamPreviewBytes int
}

// NodeConfigErrorKind lets workflow validation preserve the historic missing
// URL code while reporting every other HTTP shape failure as invalid config.
type NodeConfigErrorKind string

const (
	NodeConfigMissingURL NodeConfigErrorKind = "missing_url"
	NodeConfigInvalid    NodeConfigErrorKind = "invalid_config"
)

type NodeConfigError struct {
	Kind    NodeConfigErrorKind
	Message string
}

func (e *NodeConfigError) Error() string { return e.Message }

// AuthConfig binds an HTTP node to a vault credential (`http_credential` or
// `template_secret`) with an optional host allowlist to block secret exfiltration.
type AuthConfig struct {
	Type         string
	Credential   string
	HeaderName   string
	AllowedHosts []string
}

// NodeConfig is the concrete HTTP subset consumed by the executor. Optional
// pointer bounds distinguish an omitted node override from an explicit zero.
type NodeConfig struct {
	URL                string
	Method             string
	Headers            map[string]string
	Auth               *AuthConfig
	TimeoutMS          *int
	MaxResponseBytes   *int
	MaxRedirects       *int
	BodyMode           string
	StreamPreviewBytes *int
}

var methodTokenPattern = regexp.MustCompile(`^[!#$%&'*+\-.^_` + "`" + `|~0-9A-Za-z]+$`)

var forbiddenRequestHeaders = map[string]bool{
	"connection": true, "content-length": true, "host": true,
	"proxy-connection": true, "te": true, "trailer": true,
	"transfer-encoding": true, "upgrade": true,
}

func validateHeaders(headers map[string]any) (map[string]string, error) {
	if len(headers) > MaxHeaderCount {
		return nil, invalidNodeConfig(fmt.Sprintf("http.headers supports at most %d entries", MaxHeaderCount))
	}
	resolved := make(map[string]string, len(headers))
	seen := make(map[string]bool, len(headers))
	total := 0
	for name, rawValue := range headers {
		value, ok := rawValue.(string)
		if !ok {
			return nil, invalidNodeConfig(fmt.Sprintf("http.headers[%q] must be a string", name))
		}
		lower := strings.ToLower(name)
		total += len(name) + len(value)
		if name == "" || len(name) > MaxHeaderNameBytes || len(value) > MaxHeaderValueBytes ||
			!httpguts.ValidHeaderFieldName(name) || !httpguts.ValidHeaderFieldValue(value) {
			return nil, invalidNodeConfig("http.headers must use valid bounded HTTP names and values")
		}
		if forbiddenRequestHeaders[lower] {
			return nil, invalidNodeConfig(fmt.Sprintf("http.headers[%q] is controlled by the transport", name))
		}
		if seen[lower] {
			return nil, invalidNodeConfig("http.headers must be unique case-insensitively")
		}
		seen[lower] = true
		resolved[name] = value
	}
	if total > MaxHeaderBytes {
		return nil, invalidNodeConfig(fmt.Sprintf("http.headers exceeds %d bytes", MaxHeaderBytes))
	}
	return resolved, nil
}

// ResolveNodeConfig is the single shape/bounds grammar used at workflow-save
// and executor time. Save-time may accept one whole template reference for a
// value whose concrete type is checked again after rendering.
func ResolveNodeConfig(config map[string]any, allowWholeTemplates bool) (NodeConfig, error) {
	resolved := NodeConfig{Method: "GET", Headers: map[string]string{}, BodyMode: "buffer"}
	rawURL, present := config["url"]
	urlText, ok := rawURL.(string)
	if !present || !ok || strings.TrimSpace(urlText) == "" {
		return NodeConfig{}, &NodeConfigError{Kind: NodeConfigMissingURL, Message: "HTTP node requires config.url"}
	}
	if urlText != strings.TrimSpace(urlText) || !utf8.ValidString(urlText) || len(urlText) > MaxURLBytes {
		return NodeConfig{}, invalidNodeConfig(fmt.Sprintf("http.url must be trimmed UTF-8 of at most %d bytes", MaxURLBytes))
	}
	containsTemplate := strings.Contains(urlText, "{{") && strings.Contains(urlText, "}}")
	if !allowWholeTemplates || !containsTemplate {
		parsed, parseErr := url.ParseRequestURI(urlText)
		if parseErr != nil || parsed.Host == "" || parsed.User != nil || parsed.Fragment != "" || strings.Contains(urlText, "#") ||
			(parsed.Scheme != "http" && parsed.Scheme != "https") {
			return NodeConfig{}, invalidNodeConfig("http.url must be an absolute HTTP(S) URL without userinfo or fragments")
		}
	}
	resolved.URL = urlText

	if raw, present := config["method"]; present {
		method, ok := raw.(string)
		if !ok {
			return NodeConfig{}, invalidNodeConfig("http.method must be a string")
		}
		method = strings.TrimSpace(method)
		if method != "" {
			if allowWholeTemplates && isWholeTemplate(method) {
				resolved.Method = method
			} else if !methodTokenPattern.MatchString(method) {
				return NodeConfig{}, invalidNodeConfig("http.method must be a valid HTTP method token")
			} else {
				resolved.Method = strings.ToUpper(method)
			}
		}
	}

	if raw, present := config["headers"]; present {
		if text, ok := raw.(string); ok && allowWholeTemplates && isWholeTemplate(text) {
			// The rendered executor pass validates the resulting object.
		} else {
			headers, ok := raw.(map[string]any)
			if !ok || headers == nil {
				return NodeConfig{}, invalidNodeConfig("http.headers must be an object with string values")
			}
			resolvedHeaders, err := validateHeaders(headers)
			if err != nil {
				return NodeConfig{}, err
			}
			resolved.Headers = resolvedHeaders
		}
	}

	for _, spec := range []struct {
		field       string
		minimum     int
		maximum     int
		destination **int
	}{
		{field: "timeoutMs", minimum: 1, maximum: MaxTimeoutMS, destination: &resolved.TimeoutMS},
		{field: "maxResponseBytes", minimum: 1, maximum: MaxResponseBytes, destination: &resolved.MaxResponseBytes},
		{field: "maxRedirects", minimum: 0, maximum: MaxRedirects, destination: &resolved.MaxRedirects},
		{field: "streamPreviewBytes", minimum: MinStreamPreview, maximum: MaxStreamPreview, destination: &resolved.StreamPreviewBytes},
	} {
		raw, present := config[spec.field]
		if !present {
			continue
		}
		if text, ok := raw.(string); ok && allowWholeTemplates && isWholeTemplate(text) {
			continue
		}
		value, valid := WholeNumber(raw, spec.minimum, spec.maximum)
		if !valid {
			return NodeConfig{}, invalidNodeConfig(fmt.Sprintf("http.%s must be an integer between %d and %d", spec.field, spec.minimum, spec.maximum))
		}
		valueCopy := value
		*spec.destination = &valueCopy
	}

	if raw, present := config["bodyMode"]; present {
		mode, ok := raw.(string)
		if !ok {
			return NodeConfig{}, invalidNodeConfig("http.bodyMode must be buffer or stream")
		}
		if allowWholeTemplates && isWholeTemplate(mode) {
			resolved.BodyMode = mode
		} else if mode != "buffer" && mode != "stream" {
			return NodeConfig{}, invalidNodeConfig("http.bodyMode must be buffer or stream")
		} else {
			resolved.BodyMode = mode
		}
	}

	if raw, present := config["auth"]; present && raw != nil {
		authCfg, err := validateAuthConfig(raw, resolved.Headers)
		if err != nil {
			return NodeConfig{}, err
		}
		resolved.Auth = authCfg
	}
	return resolved, nil
}

var hostPattern = regexp.MustCompile(`^(\*\.)?[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$`)

func validateAuthConfig(raw any, headers map[string]string) (*AuthConfig, error) {
	obj, ok := raw.(map[string]any)
	if !ok || obj == nil {
		return nil, invalidNodeConfig("http.auth must be an object")
	}
	authType, ok := obj["type"].(string)
	if !ok || (authType != "bearer" && authType != "api_key_header") {
		return nil, invalidNodeConfig("http.auth.type must be bearer or api_key_header")
	}
	credRaw, ok := obj["credential"].(string)
	if !ok {
		return nil, invalidNodeConfig("http.auth.credential must be a string")
	}
	// A fixed name only: a template would let run data pick any org secret.
	cred := strings.TrimSpace(credRaw)
	if cred == "" || cred != credRaw || len(cred) > MaxCredentialNameBytes || strings.ContainsAny(cred, "\r\n") || strings.Contains(cred, "{{") {
		return nil, invalidNodeConfig("http.auth.credential must be a fixed, trimmed, non-empty credential name")
	}

	headerName := "Authorization"
	if authType == "api_key_header" {
		rawHeader, ok := obj["headerName"].(string)
		if !ok || strings.TrimSpace(rawHeader) == "" {
			return nil, invalidNodeConfig("http.auth.headerName is required for api_key_header")
		}
		headerName = strings.TrimSpace(rawHeader)
		if len(headerName) > MaxHeaderNameBytes || !httpguts.ValidHeaderFieldName(headerName) {
			return nil, invalidNodeConfig("http.auth.headerName must be a valid HTTP header name")
		}
		if forbiddenRequestHeaders[strings.ToLower(headerName)] {
			return nil, invalidNodeConfig(fmt.Sprintf("http.auth.headerName %q is controlled by the transport", headerName))
		}
	}
	for existing := range headers {
		if strings.EqualFold(existing, headerName) {
			return nil, invalidNodeConfig(fmt.Sprintf("http.headers must not also set %q when http.auth is configured", existing))
		}
	}

	var allowedHosts []string
	if rawHosts, present := obj["allowedHosts"]; present && rawHosts != nil {
		var items []string
		switch list := rawHosts.(type) {
		case []any:
			for _, item := range list {
				text, ok := item.(string)
				if !ok {
					return nil, invalidNodeConfig("http.auth.allowedHosts entries must be strings")
				}
				items = append(items, text)
			}
		case []string:
			items = append(items, list...)
		default:
			return nil, invalidNodeConfig("http.auth.allowedHosts must be an array of host patterns")
		}
		if len(items) > 20 {
			return nil, invalidNodeConfig("http.auth.allowedHosts supports at most 20 hosts")
		}
		for _, rawHost := range items {
			host := strings.ToLower(strings.TrimSpace(rawHost))
			if host == "" || len(host) > 253 || !hostPattern.MatchString(host) {
				return nil, invalidNodeConfig(fmt.Sprintf("http.auth.allowedHosts entry %q is not a valid host pattern", rawHost))
			}
			if suffix, wildcard := strings.CutPrefix(host, "*."); wildcard && !registrableWildcardSuffix(suffix) {
				return nil, invalidNodeConfig(fmt.Sprintf("http.auth.allowedHosts wildcard %q must be under a registrable domain", rawHost))
			}
			allowedHosts = append(allowedHosts, host)
		}
	}

	return &AuthConfig{
		Type:         authType,
		Credential:   cred,
		HeaderName:   headerName,
		AllowedHosts: allowedHosts,
	}, nil
}

// registrableWildcardSuffix refuses wildcards over a public suffix (com,
// co.uk, github.io) or an IP-like numeric tail.
func registrableWildcardSuffix(suffix string) bool {
	if !strings.Contains(suffix, ".") {
		return false
	}
	labels := strings.Split(suffix, ".")
	if _, err := strconv.Atoi(labels[len(labels)-1]); err == nil {
		return false
	}
	publicSuffix, _ := publicsuffix.PublicSuffix(suffix)
	return publicSuffix != suffix
}

// HostAllowed reports whether hostname matches the allowlist (empty allows any).
func HostAllowed(hostname string, allowed []string) bool {
	if len(allowed) == 0 {
		return true
	}
	normalized := strings.ToLower(strings.TrimSuffix(strings.TrimSpace(hostname), "."))
	if normalized == "" {
		return false
	}
	for _, pattern := range allowed {
		if suffix, wildcard := strings.CutPrefix(pattern, "*."); wildcard {
			if strings.HasSuffix(normalized, "."+suffix) && len(normalized) > len(suffix)+1 {
				return true
			}
			continue
		}
		if normalized == pattern {
			return true
		}
	}
	return false
}

func invalidNodeConfig(message string) *NodeConfigError {
	return &NodeConfigError{Kind: NodeConfigInvalid, Message: message}
}

func isWholeTemplate(value string) bool {
	_, whole := grammar.WholeTemplateReference(value)
	return whole
}

// WholeNumber accepts the concrete numeric representations used by decoded
// workflow JSON and internal callers, rejecting non-finite, fractional, and
// out-of-range values before an unsafe int conversion.
func WholeNumber(raw any, minimum, maximum int) (int, bool) {
	var value float64
	switch number := raw.(type) {
	case float64:
		value = number
	case float32:
		value = float64(number)
	case int:
		value = float64(number)
	case int8:
		value = float64(number)
	case int16:
		value = float64(number)
	case int32:
		value = float64(number)
	case int64:
		value = float64(number)
	case uint:
		value = float64(number)
	case uint8:
		value = float64(number)
	case uint16:
		value = float64(number)
	case uint32:
		value = float64(number)
	case uint64:
		value = float64(number)
	case json.Number:
		parsed, err := number.Float64()
		if err != nil {
			return 0, false
		}
		value = parsed
	default:
		return 0, false
	}
	if math.IsNaN(value) || math.IsInf(value, 0) || math.Trunc(value) != value ||
		value < float64(minimum) || value > float64(maximum) {
		return 0, false
	}
	return int(value), true
}

// Normalize returns safe defaults for malformed internal seams. Public tenant
// and workflow writes reject invalid values earlier; this remains the final
// defense for legacy rows and hand-built executor inputs.
func Normalize(input *Bounds) Bounds {
	resolved := Bounds{
		TimeoutMs: DefaultTimeoutMS, MaxResponseBytes: DefaultMaxResponseBytes,
		MaxRedirects: DefaultMaxRedirects, StreamPreviewBytes: DefaultStreamPreview,
	}
	if input == nil {
		return resolved
	}
	if value, ok := WholeNumber(input.TimeoutMs, 1, MaxTimeoutMS); ok {
		resolved.TimeoutMs = float64(value)
	}
	if value, ok := WholeNumber(input.MaxResponseBytes, 1, MaxResponseBytes); ok {
		resolved.MaxResponseBytes = value
	}
	if value, ok := WholeNumber(input.MaxRedirects, 0, MaxRedirects); ok {
		resolved.MaxRedirects = value
	}
	if value, ok := WholeNumber(input.StreamPreviewBytes, MinStreamPreview, MaxStreamPreview); ok {
		resolved.StreamPreviewBytes = value
	}
	return resolved
}
