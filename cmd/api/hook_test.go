package main

import (
	"bytes"
	"strings"
	"testing"
)

func TestRunHookArgsPanicRecovery(t *testing.T) {
	panicFn := func() int { panic("secret=jly_agent_should_never_leak") }

	t.Run("gated exits 2 with sanitized stderr", func(t *testing.T) {
		var stderr bytes.Buffer
		code := runHookArgs([]string{"claude-code", "--gate"}, &stderr, panicFn)
		if code != 2 {
			t.Fatalf("exit code = %d, want 2", code)
		}
		if !strings.Contains(stderr.String(), "blocking gated tool call") {
			t.Fatalf("stderr = %q, want blocking diagnostic", stderr.String())
		}
		if strings.Contains(stderr.String(), "jly_agent_") {
			t.Fatalf("stderr leaked panic value: %q", stderr.String())
		}
	})

	t.Run("doctor and config exit 1 on panic", func(t *testing.T) {
		for _, sub := range []string{"doctor", "config"} {
			var stderr bytes.Buffer
			if code := runHookArgs([]string{sub, "claude-code", "--gate"}, &stderr, panicFn); code != 1 {
				t.Fatalf("%s panic exit code = %d, want 1", sub, code)
			}
		}
	})

	t.Run("observation-only stays exit 0 on panic", func(t *testing.T) {
		var stderr bytes.Buffer
		if code := runHookArgs([]string{"claude-code"}, &stderr, panicFn); code != 0 || stderr.Len() != 0 {
			t.Fatalf("observation panic: code=%d stderr=%q", code, stderr.String())
		}
	})
}
