package webhookproviders

import (
	"encoding/json"
	"fmt"
	"net/http"
	"slices"
	"strconv"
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

func (genericHMACProvider) Precheck(headers http.Header) error {
	if januslySig, present, ok := singleHeader(headers, "X-Janusly-Signature"); present {
		if !ok || januslySig == "" {
			return ErrInvalidSignature
		}
		ts, candidates := webhooksig.ParseHeader(januslySig, "t", "v1")
		if seconds, err := strconv.ParseInt(ts, 10, 64); err != nil || seconds <= 0 || !webhooksig.HasSHA256Candidate(candidates) {
			return ErrInvalidSignature
		}
		return nil
	}
	return precheckSHA256Header(headers, "X-Signature-256")
}

// RoutingEventID mirrors Parse. Only the body and the signed timestamp
// identify an event: X-Event-Id and X-Event-Type are not signed.
func (genericHMACProvider) RoutingEventID(headers http.Header, rawBody []byte) string {
	id, _ := genericSignedIdentity(headers, rawBody)
	return id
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
	return verifySHA256Header(headers, "X-Signature-256", rawBody, secret)
}

// genericSignedIdentity reads the event id and type from the signed body
// ("id", "type"); without an id it hashes the signed timestamp and body, so a
// replay inside the window dedupes and a resend outside it fails the check.
func genericSignedIdentity(headers http.Header, rawBody []byte) (eventID, eventType string) {
	if len(rawBody) == 0 {
		return "", ""
	}
	var envelope struct {
		ID   json.RawMessage `json:"id"`
		Type string          `json:"type"`
	}
	_ = json.Unmarshal(rawBody, &envelope)
	eventType = "webhook"
	if candidate := strings.TrimSpace(envelope.Type); isSafeToken(candidate, 120) {
		eventType = candidate
	}
	if id := genericBodyID(envelope.ID); id != "" {
		return "id:" + id, eventType
	}
	timestamp := ""
	if januslySig, present, ok := singleHeader(headers, "X-Janusly-Signature"); present && ok {
		timestamp, _ = webhooksig.ParseHeader(januslySig, "t", "v1")
	}
	return signedDigestID(timestamp, string(rawBody)), eventType
}

func genericBodyID(raw json.RawMessage) string {
	var text string
	if json.Unmarshal(raw, &text) != nil {
		var number json.Number
		if json.Unmarshal(raw, &number) != nil {
			return ""
		}
		text = number.String()
	}
	text = strings.TrimSpace(text)
	if !isSafeToken(text, 300) {
		return ""
	}
	return text
}

func (genericHMACProvider) Parse(headers http.Header, rawBody []byte, now time.Time) (NormalizedEvent, error) {
	eventID, eventType := genericSignedIdentity(headers, rawBody)
	if eventID == "" {
		return NormalizedEvent{}, fmt.Errorf("%w: missing event id", ErrInvalidPayload)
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
