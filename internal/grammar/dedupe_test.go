package grammar

import (
	"strings"
	"testing"
)

func TestEvaluateTriggerDedupeKey(t *testing.T) {
	ghPayload := map[string]any{
		"provider":  "github",
		"event":     "pull_request",
		"eventType": "pull_request.opened",
		"repository": map[string]any{
			"fullName": "acme/janusly",
		},
		"pullRequest": map[string]any{
			"id":     int64(987654),
			"number": int64(42),
			"draft":  false,
		},
		"payload": map[string]any{
			"incident": map[string]any{
				"id": "inc-101",
			},
		},
	}

	cases := []struct {
		name    string
		expr    string
		payload map[string]any
		maxLen  int
		want    string
		wantOK  bool
	}{
		{
			name:    "template whole ref integer",
			expr:    "{{trigger.pullRequest.id}}",
			payload: ghPayload,
			maxLen:  512,
			want:    "987654",
			wantOK:  true,
		},
		{
			name:    "template composite multi ref",
			expr:    "pr:{{trigger.repository.fullName}}#{{trigger.pullRequest.number}}",
			payload: ghPayload,
			maxLen:  512,
			want:    "pr:acme/janusly#42",
			wantOK:  true,
		},
		{
			name:    "plain dotted path",
			expr:    "payload.incident.id",
			payload: ghPayload,
			maxLen:  512,
			want:    "inc-101",
			wantOK:  true,
		},
		{
			name:    "plain dotted path boolean",
			expr:    "trigger.pullRequest.draft",
			payload: ghPayload,
			maxLen:  512,
			want:    "false",
			wantOK:  true,
		},
		{
			name:    "generic_hmac nested data path",
			expr:    "{{trigger.data.pull_request.id}}",
			payload: map[string]any{"provider": "generic_hmac", "data": map[string]any{"pull_request": map[string]any{"id": float64(77)}}},
			maxLen:  512,
			want:    "77",
			wantOK:  true,
		},
		{
			name:    "missing path fails closed",
			expr:    "{{trigger.pullRequest.missing}}",
			payload: ghPayload,
			maxLen:  512,
			wantOK:  false,
		},
		{
			name:    "partial unresolved composite fails closed",
			expr:    "pr:{{trigger.repository.fullName}}#{{trigger.pullRequest.missing}}",
			payload: ghPayload,
			maxLen:  512,
			wantOK:  false,
		},
		{
			name:    "object value rejected",
			expr:    "{{trigger.pullRequest}}",
			payload: ghPayload,
			maxLen:  512,
			wantOK:  false,
		},
		{
			name:    "whitespace only value rejected",
			expr:    "payload.blank",
			payload: map[string]any{"payload": map[string]any{"blank": "   "}},
			maxLen:  512,
			wantOK:  false,
		},
		{
			name:    "exceeds maxKeyBytes rejected",
			expr:    "payload.long",
			payload: map[string]any{"payload": map[string]any{"long": strings.Repeat("x", 600)}},
			maxLen:  512,
			wantOK:  false,
		},
		{
			name:    "secret reference cannot resolve",
			expr:    "{{secret.TOKEN}}",
			payload: ghPayload,
			maxLen:  512,
			wantOK:  false,
		},
		{
			name:    "env reference cannot resolve",
			expr:    "{{env.PATH}}",
			payload: ghPayload,
			maxLen:  512,
			wantOK:  false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got, ok := EvaluateTriggerDedupeKey(tc.expr, tc.payload, tc.maxLen)
			if ok != tc.wantOK || got != tc.want {
				t.Fatalf("EvaluateTriggerDedupeKey(%q) = (%q, %v), want (%q, %v)", tc.expr, got, ok, tc.want, tc.wantOK)
			}
		})
	}
}

func TestEvaluateTriggerDedupeKeyFailsClosedOnNullParts(t *testing.T) {
	payload := map[string]any{"data": map[string]any{"orderId": "42", "lineId": nil, "blank": "  "}}
	for _, expr := range []string{
		"order:{{trigger.data.orderId}}:{{trigger.data.lineId}}",
		"{{trigger.data.lineId}}:{{trigger.data.lineId}}",
		"order:{{trigger.data.orderId}}:{{trigger.data.blank}}",
	} {
		if key, ok := EvaluateTriggerDedupeKey(expr, payload, 512); ok {
			t.Errorf("%s: a null or blank part must fail closed, got %q", expr, key)
		}
	}
	if key, ok := EvaluateTriggerDedupeKey("order:{{trigger.data.orderId}}", payload, 512); !ok || key != "order:42" {
		t.Fatalf("resolved composite key: %q %v", key, ok)
	}
}
