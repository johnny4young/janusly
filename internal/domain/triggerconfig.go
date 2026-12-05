package domain

import (
	"fmt"
	"regexp"
	"strings"

	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/webhookproviders"
)

var (
	webhookEndpointKeyPattern  = regexp.MustCompile(`^[a-zA-Z0-9._-]+$`)
	webhookEventTypePattern    = regexp.MustCompile(`^[a-zA-Z0-9._-]+$`)
	emailAliasKeyPattern       = regexp.MustCompile(`^[a-zA-Z0-9._+-]+$`)
	dedupePathSegmentPattern   = regexp.MustCompile(`^[a-zA-Z0-9_-]+$`)
	dedupeForbiddenPathSegment = map[string]bool{
		"__proto__":   true,
		"constructor": true,
		"prototype":   true,
	}
)

const (
	TriggerDefaultRateLimitPerMin    = 60
	TriggerRateLimitMaxPerMin        = 10_000
	TriggerDefaultDedupeWindowSec    = 3600
	TriggerMinDedupeWindowSec        = 1
	TriggerMaxDedupeWindowSec        = 2_592_000
	TriggerDedupeKeyExprMaxLen       = 256
	TriggerDedupePathMaxSegments     = 16
	TriggerDedupeResolvedKeyMaxBytes = 512
)

// TriggerDedupeConfig is the validated resource-scoped deduplication policy
// declared on a trigger node. An empty KeyExpr disables resource deduplication.
type TriggerDedupeConfig struct {
	KeyExpr       string
	WindowSeconds int
}

// IsInboundTriggerType reports whether nodeType is an event trigger whose
// config carries dedupeKeyExpr, evaluated against the inbound event.
func IsInboundTriggerType(nodeType string) bool {
	switch nodeType {
	case "webhook_received", "email_received", "file_dropped", "mcp_server_event", "pagerduty_incident":
		return true
	}
	return false
}

// ValidateTriggerConfig is the single shape grammar shared by workflow
// validation, inbound trigger lookup and the trigger executors.
func ValidateTriggerConfig(nodeType string, config map[string]any) error {
	switch nodeType {
	case "webhook_received":
		return ValidateWebhookReceivedConfig(config)
	case "email_received":
		return ValidateEmailReceivedConfig(config)
	case "file_dropped":
		return ValidateFileDroppedConfig(config)
	case "mcp_server_event":
		return ValidateMcpServerEventConfig(config)
	case "pagerduty_incident":
		return ValidatePagerDutyIncidentConfig(config)
	default:
		return fmt.Errorf("unsupported trigger node type %q", nodeType)
	}
}

func ValidateWebhookReceivedConfig(config map[string]any) error {
	provider, err := ResolveWebhookProvider(config)
	if err != nil {
		return err
	}
	key, err := ResolveWebhookEndpointKey(config)
	if err != nil {
		return err
	}
	if provider == "" {
		if key == "" {
			return fmt.Errorf("webhook_received.endpointKey is required")
		}
		if raw, present := config["webhookCredential"]; present && raw != nil {
			if s, ok := raw.(string); !ok || strings.TrimSpace(s) != "" {
				return fmt.Errorf("webhook_received.webhookCredential requires a signed provider")
			}
		}
		if raw, present := config["allowedEvents"]; present && raw != nil {
			switch list := raw.(type) {
			case []any:
				if len(list) > 0 {
					return fmt.Errorf("webhook_received.allowedEvents requires a signed provider")
				}
			case []string:
				if len(list) > 0 {
					return fmt.Errorf("webhook_received.allowedEvents requires a signed provider")
				}
			default:
				return fmt.Errorf("webhook_received.allowedEvents requires a signed provider")
			}
		}
		return validateTriggerCommon("webhook_received", config)
	}
	if key != "" {
		return fmt.Errorf("webhook_received.endpointKey cannot be combined with a signed provider")
	}
	rawCred, _ := config["webhookCredential"].(string)
	cred := strings.TrimSpace(rawCred)
	if cred == "" || len(cred) > 200 {
		return fmt.Errorf("webhook_received.webhookCredential is required for provider %q", provider)
	}
	if cred != rawCred {
		return fmt.Errorf("webhook_received.webhookCredential must not have leading or trailing whitespace")
	}
	if _, err := ResolveWebhookAllowedEvents(config); err != nil {
		return err
	}
	return validateTriggerCommon("webhook_received", config)
}

// ResolveWebhookProvider returns the optional signed inbound provider name
// (empty string for the default authenticated API mode).
func ResolveWebhookProvider(config map[string]any) (string, error) {
	value, present := config["provider"]
	if !present || value == nil {
		return "", nil
	}
	raw, ok := value.(string)
	if !ok {
		return "", fmt.Errorf("webhook_received.provider must be a string")
	}
	if raw == "" {
		return "", nil
	}
	provider := strings.TrimSpace(raw)
	if provider != raw {
		return "", fmt.Errorf("webhook_received.provider must not have leading or trailing whitespace")
	}
	if !webhookproviders.Supported(provider) {
		return "", fmt.Errorf("webhook_received.provider %q is not supported", provider)
	}
	return provider, nil
}

// ResolveWebhookAllowedEvents validates and returns the optional allowlist of
// inbound event types for a signed webhook_received trigger.
func ResolveWebhookAllowedEvents(config map[string]any) ([]string, error) {
	raw, present := config["allowedEvents"]
	if !present || raw == nil {
		return nil, nil
	}
	var items []string
	switch list := raw.(type) {
	case []string:
		items = list
	case []any:
		items = make([]string, 0, len(list))
		for _, entry := range list {
			s, ok := entry.(string)
			if !ok {
				return nil, fmt.Errorf("webhook_received.allowedEvents entries must be non-empty strings")
			}
			items = append(items, s)
		}
	default:
		return nil, fmt.Errorf("webhook_received.allowedEvents must be an array of strings")
	}
	if len(items) > 50 {
		return nil, fmt.Errorf("webhook_received.allowedEvents must list at most 50 entries")
	}
	seen := make(map[string]bool, len(items))
	out := make([]string, 0, len(items))
	for _, entry := range items {
		trimmed := strings.TrimSpace(entry)
		if trimmed == "" || len(entry) > 128 {
			return nil, fmt.Errorf("webhook_received.allowedEvents entries must be non-empty strings")
		}
		if entry != trimmed {
			return nil, fmt.Errorf("webhook_received.allowedEvents entries must not have leading or trailing whitespace")
		}
		if !webhookEventTypePattern.MatchString(entry) {
			return nil, fmt.Errorf("webhook_received.allowedEvents entries must use letters, numbers, dot, dash, or underscore")
		}
		key := strings.ToLower(entry)
		if seen[key] {
			return nil, fmt.Errorf("webhook_received.allowedEvents entries must be unique")
		}
		seen[key] = true
		out = append(out, entry)
	}
	return out, nil
}

// ResolveWebhookEndpointKey extracts the canonical endpoint key. An absent
// key is left to the caller to classify as required versus optional.
func ResolveWebhookEndpointKey(config map[string]any) (string, error) {
	value, present := config["endpointKey"]
	if !present || value == nil {
		return "", nil
	}
	raw, ok := value.(string)
	if !ok {
		return "", fmt.Errorf("webhook_received.endpointKey must be a string")
	}
	key := strings.TrimSpace(raw)
	if key == "" {
		return "", nil
	}
	if key != raw {
		return "", fmt.Errorf("webhook_received.endpointKey must not have leading or trailing whitespace")
	}
	if len(key) > 128 {
		return "", fmt.Errorf("webhook_received.endpointKey must be at most 128 characters")
	}
	if !webhookEndpointKeyPattern.MatchString(key) {
		return "", fmt.Errorf("webhook_received.endpointKey must use letters, numbers, dot, dash, or underscore")
	}
	return key, nil
}

func ValidateEmailReceivedConfig(config map[string]any) error {
	raw, _ := config["aliasKey"].(string)
	aliasKey := strings.TrimSpace(raw)
	if aliasKey == "" || len(aliasKey) > 128 || !emailAliasKeyPattern.MatchString(aliasKey) {
		return fmt.Errorf("email_received.aliasKey must be a valid email local-part")
	}
	if aliasKey != raw {
		return fmt.Errorf("email_received.aliasKey must not have leading or trailing whitespace")
	}
	if raw, present := config["dkimRequired"]; present {
		if _, ok := raw.(bool); !ok {
			return fmt.Errorf("email_received.dkimRequired must be a boolean")
		}
	}
	if raw, present := config["fromDomains"]; present {
		domains, ok := raw.([]any)
		if !ok || len(domains) > 50 {
			return fmt.Errorf("email_received.fromDomains must list at most 50 domains")
		}
		seen := map[string]bool{}
		for _, rawDomain := range domains {
			domain, ok := rawDomain.(string)
			trimmed := strings.TrimSpace(domain)
			if !ok || trimmed == "" {
				return fmt.Errorf("email_received.fromDomains entries must be non-empty strings")
			}
			if domain != trimmed {
				return fmt.Errorf("email_received.fromDomains entries must not have leading or trailing whitespace")
			}
			key := strings.ToLower(domain)
			if seen[key] {
				return fmt.Errorf("email_received.fromDomains entries must be unique")
			}
			seen[key] = true
		}
	}
	return validateTriggerCommon("email_received", config)
}

func ValidatePagerDutyIncidentConfig(config map[string]any) error {
	raw, _ := config["webhookCredential"].(string)
	credential := strings.TrimSpace(raw)
	if credential == "" || len(credential) > 200 {
		return fmt.Errorf("pagerduty_incident.webhookCredential is required")
	}
	if credential != raw {
		return fmt.Errorf("pagerduty_incident.webhookCredential must not have leading or trailing whitespace")
	}
	return validateTriggerCommon("pagerduty_incident", config)
}

func ValidateFileDroppedConfig(config map[string]any) error {
	bucket, _ := config["bucket"].(string)
	if strings.TrimSpace(bucket) == "" || len(bucket) > 256 {
		return fmt.Errorf("file_dropped.bucket is required")
	}
	if bucket != strings.TrimSpace(bucket) {
		return fmt.Errorf("file_dropped.bucket must not have leading or trailing whitespace")
	}
	if raw, present := config["prefix"]; present {
		if prefix, ok := raw.(string); !ok || len(prefix) > 1024 {
			return fmt.Errorf("file_dropped.prefix must be a string of at most 1024 characters")
		}
	}
	if raw, present := config["extensions"]; present {
		extensions, ok := raw.([]any)
		if !ok || len(extensions) > 50 {
			return fmt.Errorf("file_dropped.extensions must list at most 50 entries")
		}
		seen := map[string]bool{}
		for _, rawExtension := range extensions {
			extension, ok := rawExtension.(string)
			trimmed := strings.TrimSpace(extension)
			if !ok || trimmed == "" || len(extension) > 32 {
				return fmt.Errorf("file_dropped.extensions entries must be short non-empty strings")
			}
			if extension != trimmed || strings.HasPrefix(extension, ".") {
				return fmt.Errorf("file_dropped.extensions entries must be canonical suffixes without whitespace or a leading dot")
			}
			key := strings.ToLower(extension)
			if seen[key] {
				return fmt.Errorf("file_dropped.extensions entries must be unique")
			}
			seen[key] = true
		}
	}
	return validateTriggerCommon("file_dropped", config)
}

func ValidateMcpServerEventConfig(config map[string]any) error {
	alias, _ := config["connectionAlias"].(string)
	if strings.TrimSpace(alias) == "" || len(alias) > 128 {
		return fmt.Errorf("mcp_server_event.connectionAlias is required")
	}
	if alias != strings.TrimSpace(alias) {
		return fmt.Errorf("mcp_server_event.connectionAlias must not have leading or trailing whitespace")
	}
	resourceURI, _ := config["resourceUri"].(string)
	if strings.TrimSpace(resourceURI) == "" || len(resourceURI) > 2048 {
		return fmt.Errorf("mcp_server_event.resourceUri is required")
	}
	if resourceURI != strings.TrimSpace(resourceURI) {
		return fmt.Errorf("mcp_server_event.resourceUri must not have leading or trailing whitespace")
	}
	if raw, present := config["eventTypes"]; present {
		eventTypes, ok := raw.([]any)
		if !ok || len(eventTypes) > 20 {
			return fmt.Errorf("mcp_server_event.eventTypes must list at most 20 entries")
		}
		seen := map[string]bool{}
		for _, rawType := range eventTypes {
			eventType, ok := rawType.(string)
			trimmed := strings.TrimSpace(eventType)
			if !ok || trimmed == "" || len(eventType) > 128 {
				return fmt.Errorf("mcp_server_event.eventTypes entries must be non-empty strings")
			}
			if eventType != trimmed {
				return fmt.Errorf("mcp_server_event.eventTypes entries must not have leading or trailing whitespace")
			}
			if seen[eventType] {
				return fmt.Errorf("mcp_server_event.eventTypes entries must be unique")
			}
			seen[eventType] = true
		}
	}
	return validateTriggerCommon("mcp_server_event", config)
}

func validateTriggerCommon(nodeType string, config map[string]any) error {
	if err := validateTriggerRateLimit(nodeType, config); err != nil {
		return err
	}
	_, err := ResolveTriggerDedupeConfig(nodeType, config)
	return err
}

// ResolveTriggerDedupeConfig validates and resolves optional resource-scoped
// deduplication settings on any trigger node.
func ResolveTriggerDedupeConfig(nodeType string, config map[string]any) (TriggerDedupeConfig, error) {
	rawExpr, exprPresent := config["dedupeKeyExpr"]
	rawWindow, windowPresent := config["dedupeWindowSeconds"]

	expr := ""
	if exprPresent && rawExpr != nil {
		s, ok := rawExpr.(string)
		if !ok {
			return TriggerDedupeConfig{}, fmt.Errorf("%s.dedupeKeyExpr must be a string", nodeType)
		}
		trimmed := strings.TrimSpace(s)
		if trimmed == "" {
			return TriggerDedupeConfig{}, fmt.Errorf("%s.dedupeKeyExpr must be a non-empty string", nodeType)
		}
		if s != trimmed {
			return TriggerDedupeConfig{}, fmt.Errorf("%s.dedupeKeyExpr must not have leading or trailing whitespace", nodeType)
		}
		if len(s) > TriggerDedupeKeyExprMaxLen {
			return TriggerDedupeConfig{}, fmt.Errorf("%s.dedupeKeyExpr must be at most %d characters", nodeType, TriggerDedupeKeyExprMaxLen)
		}
		if err := validateDedupeKeyExpr(nodeType, s); err != nil {
			return TriggerDedupeConfig{}, err
		}
		expr = s
	}

	if windowPresent && rawWindow != nil {
		if expr == "" {
			return TriggerDedupeConfig{}, fmt.Errorf("%s.dedupeWindowSeconds requires dedupeKeyExpr", nodeType)
		}
		if !boundedWholeNumber(rawWindow, TriggerMinDedupeWindowSec, TriggerMaxDedupeWindowSec) {
			return TriggerDedupeConfig{}, fmt.Errorf("%s.dedupeWindowSeconds must be an integer between %d and %d",
				nodeType, TriggerMinDedupeWindowSec, TriggerMaxDedupeWindowSec)
		}
		value, _ := validationFiniteNumber(rawWindow)
		return TriggerDedupeConfig{KeyExpr: expr, WindowSeconds: int(value)}, nil
	}
	if expr == "" {
		return TriggerDedupeConfig{}, nil
	}
	return TriggerDedupeConfig{KeyExpr: expr, WindowSeconds: TriggerDefaultDedupeWindowSec}, nil
}

func validateDedupeKeyExpr(nodeType, expr string) error {
	for i := 0; i < len(expr); i++ {
		if expr[i] < 0x20 || expr[i] == 0x7f {
			return fmt.Errorf("%s.dedupeKeyExpr must not contain control characters", nodeType)
		}
	}
	if !strings.Contains(expr, "{{") && !strings.Contains(expr, "}}") {
		return validateDedupePath(nodeType, expr)
	}
	rest := expr
	refCount := 0
	for len(rest) > 0 {
		openIdx := strings.Index(rest, "{{")
		closeIdx := strings.Index(rest, "}}")
		if closeIdx >= 0 && (openIdx < 0 || closeIdx < openIdx) {
			return fmt.Errorf("%s.dedupeKeyExpr has unbalanced template braces", nodeType)
		}
		if openIdx < 0 {
			break
		}
		afterOpen := rest[openIdx+2:]
		inner, afterClose, found := strings.Cut(afterOpen, "}}")
		if !found {
			return fmt.Errorf("%s.dedupeKeyExpr has unbalanced template braces", nodeType)
		}
		if strings.Contains(inner, "{{") {
			return fmt.Errorf("%s.dedupeKeyExpr has unbalanced template braces", nodeType)
		}
		if err := validateDedupePath(nodeType, strings.TrimSpace(inner)); err != nil {
			return err
		}
		refCount++
		rest = afterClose
	}
	if refCount == 0 {
		return fmt.Errorf("%s.dedupeKeyExpr must contain a valid template or dotted path", nodeType)
	}
	return nil
}

func validateDedupePath(nodeType, path string) error {
	if path == "" {
		return fmt.Errorf("%s.dedupeKeyExpr contains an empty path reference", nodeType)
	}
	segments := strings.Split(path, ".")
	if len(segments) > TriggerDedupePathMaxSegments {
		return fmt.Errorf("%s.dedupeKeyExpr path exceeds maximum depth of %d", nodeType, TriggerDedupePathMaxSegments)
	}
	root := strings.ToLower(segments[0])
	if root == "secret" || root == "env" {
		return fmt.Errorf("%s.dedupeKeyExpr cannot reference secret or env values", nodeType)
	}
	for _, seg := range segments {
		if seg == "" || !dedupePathSegmentPattern.MatchString(seg) {
			return fmt.Errorf("%s.dedupeKeyExpr contains invalid path segment %q", nodeType, seg)
		}
		if dedupeForbiddenPathSegment[strings.ToLower(seg)] {
			return fmt.Errorf("%s.dedupeKeyExpr cannot reference reserved key %q", nodeType, seg)
		}
		// The key's hash is audited, so a low-entropy secret could be recovered.
		if grammar.IsSensitiveKey(seg) {
			return fmt.Errorf("%s.dedupeKeyExpr cannot reference sensitive key %q", nodeType, seg)
		}
	}
	return nil
}

func validateTriggerRateLimit(nodeType string, config map[string]any) error {
	if raw, present := config["rateLimitPerMin"]; present {
		if !boundedWholeNumber(raw, 1, TriggerRateLimitMaxPerMin) {
			return fmt.Errorf("%s.rateLimitPerMin must be an integer between 1 and %d", nodeType, TriggerRateLimitMaxPerMin)
		}
	}
	return nil
}

// ResolveTriggerRateLimitPerMin returns the bounded storm-guard value. Invalid
// persisted legacy input uses the default; save-time validation rejects it for
// new versions.
func ResolveTriggerRateLimitPerMin(rateLimitPerMin any) int {
	if !boundedWholeNumber(rateLimitPerMin, 1, TriggerRateLimitMaxPerMin) {
		return TriggerDefaultRateLimitPerMin
	}
	value, _ := validationFiniteNumber(rateLimitPerMin)
	return int(value)
}
