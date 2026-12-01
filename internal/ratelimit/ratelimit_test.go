package ratelimit

import (
	"errors"
	"testing"
)

func TestErrorShapes(t *testing.T) {
	limitErr := &LimitError{Bucket: "api:start", RetryAfterSec: 12}
	if got := limitErr.Error(); got != "Rate limit exceeded for api:start. Retry in 12s." {
		t.Fatalf("LimitError.Error() = %q", got)
	}
	settled := &TriggerEventSettledError{Status: "started"}
	if got := settled.Error(); got != "trigger event was already settled as started" {
		t.Fatalf("TriggerEventSettledError.Error() = %q", got)
	}
	cause := errors.New("connection reset")
	indeterminate := &TriggerAdmissionIndeterminateError{Cause: cause}
	if !errors.Is(indeterminate, cause) {
		t.Fatal("TriggerAdmissionIndeterminateError must unwrap cause")
	}
}

func TestFireHookAbsorbsPanicsAndRespectsSkip(t *testing.T) {
	called := false
	fireHook(func() { called = true }, true)
	if called {
		t.Fatal("skipped hook must not run")
	}
	fireHook(func() { panic("boom") }, false)
	fireHook(func() { called = true }, false)
	if !called {
		t.Fatal("hook did not run")
	}
}
