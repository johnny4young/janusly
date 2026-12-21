package engine

import (
	"errors"
	"slices"
	"testing"

	"github.com/johnny4young/janusly/internal/executors"
)

func TestHTTPAuthRateLimitErrorSurvivesRedactionAndRetryClassification(t *testing.T) {
	shape := &executors.ExecErrorShape{
		Name:       "HTTPRateLimitError",
		Code:       "HTTP_AUTH_RATE_LIMITED",
		StatusCode: 429,
		Message:    "Rate limit exceeded for http.auth.billing_api. Retry in 42s.",
		Details: map[string]any{
			"bucket":        "http.auth.billing_api",
			"retryAfterSec": 42,
		},
		WriteSide: false,
	}

	redacted := redactExecError(shape, []string{"super-secret-token"})
	execErr, ok := errors.AsType[*ExecError](redacted)
	if !ok {
		t.Fatalf("expected *ExecError after redaction, got %T (%v)", redacted, redacted)
	}
	if execErr.Name != "HTTPRateLimitError" || execErr.Code != "HTTP_AUTH_RATE_LIMITED" || execErr.StatusCode != 429 || execErr.WriteSide {
		t.Fatalf("unexpected redacted ExecError: %+v", execErr)
	}
	details, _ := execErr.Details.(map[string]any)
	if details["bucket"] != "http.auth.billing_api" || details["retryAfterSec"] != 42 {
		t.Fatalf("details lost during redaction: %#v", execErr.Details)
	}

	labels := classifyError(serializeError(redacted))
	for _, want := range []string{"HTTPRateLimitError", "HTTP_AUTH_RATE_LIMITED", "429", "4xx"} {
		if !slices.Contains(labels, want) {
			t.Fatalf("classifyError missing %q in %v", want, labels)
		}
	}
}
