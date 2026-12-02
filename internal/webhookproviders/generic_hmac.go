package webhookproviders

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/http"
	"slices"
	"strings"
	"time"

	"github.com/johnny4young/janusly/internal/webhooksig"
)

const (
	genericHMACReplayWindowSeconds = 300
	genericMaxDepth                = 6
	genericMaxKeysPerObject        = 64
	genericMaxItemsPerArray        = 50
	genericMaxStringBytes          = 4096
	genericMaxPayloadJSONBytes     = 64 * 1024
)

type genericHMACProvider struct{}

func (genericHMACProvider) Name() string                 { return "generic_hmac" }
func (genericHMACProvider) CredentialKind() string       { return "webhook_secret" }
func (genericHMACProvider) IgnoredByDefault(string) bool { return false }

func (genericHMACProvider) RoutingEventID(headers http.Header, rawBody []byte) string {
	for _, key := range []string{"X-Event-Id", "X-Webhook-Id"} {
		id, present, ok := singleHeader(headers, key)
		if present {
			if !ok || !isSafeToken(id, 300) {
				return ""
			}
			return id
		}
	}
	if len(rawBody) == 0 {
		return ""
	}
	sum := sha256.Sum256(rawBody)
	return "sha256:" + hex.EncodeToString(sum[:])
}

func (genericHMACProvider) Verify(headers http.Header, rawBody []byte, secret string, now time.Time) error {
	if len(rawBody) == 0 || strings.TrimSpace(secret) == "" {
		return ErrInvalidSignature
	}
	// Prefer the timestamped replay-protected header whenever present; never
	// fall through to X-Signature-256 if X-Janusly-Signature was supplied.
	if januslySig, present, ok := singleHeader(headers, "X-Janusly-Signature"); present {
		if !ok || januslySig == "" {
			return ErrInvalidSignature
		}
		tsRaw, candidates := webhooksig.ParseHeader(januslySig, "t", "v1")
		_, reason := webhooksig.Verify(tsRaw, candidates, string(rawBody), secret, now.UTC().Unix(), webhooksig.Posture{
			Compose:          func(ts, body string) string { return ts + "." + body },
			ToleranceSeconds: genericHMACReplayWindowSeconds,
		})
		if reason != "" {
			return fmt.Errorf("%w: %s", ErrInvalidSignature, reason)
		}
		return nil
	}
	sigHeader, present, ok := singleHeader(headers, "X-Signature-256")
	if !present || !ok {
		return ErrInvalidSignature
	}
	candidate, ok := parseSingleSHA256Signature(sigHeader)
	if !ok {
		return ErrInvalidSignature
	}
	_, reason := webhooksig.Verify("", []string{candidate}, string(rawBody), secret, 0, webhooksig.Posture{
		Compose: func(_, body string) string { return body },
	})
	if reason != "" {
		return fmt.Errorf("%w: %s", ErrInvalidSignature, reason)
	}
	return nil
}

func (genericHMACProvider) Parse(headers http.Header, rawBody []byte, now time.Time) (NormalizedEvent, error) {
	eventID := ""
	for _, key := range []string{"X-Event-Id", "X-Webhook-Id"} {
		id, present, ok := singleHeader(headers, key)
		if !present {
			continue
		}
		if !ok || !isSafeToken(id, 300) {
			return NormalizedEvent{}, fmt.Errorf("%w: invalid %s", ErrInvalidPayload, key)
		}
		eventID = id
		break
	}
	if eventID == "" {
		if len(rawBody) == 0 {
			return NormalizedEvent{}, fmt.Errorf("%w: missing event id", ErrInvalidPayload)
		}
		sum := sha256.Sum256(rawBody)
		eventID = "sha256:" + hex.EncodeToString(sum[:])
	}
	eventType := "webhook"
	if rawType, present, ok := singleHeader(headers, "X-Event-Type"); present {
		if !ok || !isSafeToken(rawType, 120) {
			return NormalizedEvent{}, fmt.Errorf("%w: invalid X-Event-Type", ErrInvalidPayload)
		}
		eventType = rawType
	}

	var decoded map[string]any
	if err := json.Unmarshal(rawBody, &decoded); err != nil || decoded == nil {
		return NormalizedEvent{}, fmt.Errorf("%w: body must be a JSON object", ErrInvalidPayload)
	}
	bounded := sanitizeGenericObject(decoded, 0)
	encoded, err := json.Marshal(bounded)
	if err != nil || len(encoded) > genericMaxPayloadJSONBytes {
		return NormalizedEvent{}, fmt.Errorf("%w: projected payload exceeds size limit", ErrInvalidPayload)
	}

	receivedAt := now.UTC().Format(time.RFC3339Nano)
	payload := map[string]any{
		"provider":   "generic_hmac",
		"eventId":    eventID,
		"eventType":  eventType,
		"occurredAt": receivedAt,
		"receivedAt": receivedAt,
		"data":       bounded,
	}
	return NormalizedEvent{
		EventID:    eventID,
		EventType:  eventType,
		OccurredAt: receivedAt,
		Payload:    payload,
	}, nil
}

func sanitizeGenericObject(obj map[string]any, depth int) map[string]any {
	if obj == nil || depth >= genericMaxDepth {
		return map[string]any{}
	}
	keys := make([]string, 0, len(obj))
	for k := range obj {
		keys = append(keys, k)
	}
	slices.Sort(keys)
	if len(keys) > genericMaxKeysPerObject {
		keys = keys[:genericMaxKeysPerObject]
	}
	out := make(map[string]any, len(keys))
	for _, k := range keys {
		out[truncateUTF8(k, 128)] = sanitizeGenericValue(obj[k], depth+1)
	}
	return out
}

func sanitizeGenericValue(v any, depth int) any {
	switch val := v.(type) {
	case nil, bool, float64:
		return val
	case string:
		return truncateUTF8(val, genericMaxStringBytes)
	case map[string]any:
		if depth >= genericMaxDepth {
			return nil
		}
		return sanitizeGenericObject(val, depth)
	case []any:
		if depth >= genericMaxDepth {
			return []any{}
		}
		limit := min(len(val), genericMaxItemsPerArray)
		out := make([]any, 0, limit)
		for _, item := range val[:limit] {
			out = append(out, sanitizeGenericValue(item, depth+1))
		}
		return out
	default:
		return nil
	}
}
