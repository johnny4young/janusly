package httpapi

import "testing"

func TestEffectiveLongContextFollowsTheBilledPrice(t *testing.T) {
	const env = "JANUSLY_LLM_PRICE_CLAUDE_HAIKU_5_5"
	if got := effectiveLongContext("claude-haiku-5-5"); got == nil ||
		*got != (longContextPrice{100_000, 0.10, 0.50, 0.50, 2.50}) {
		t.Fatalf("catalog tier = %+v", got)
	}
	if got := effectiveLongContext("claude-sonnet-5-5"); got != nil {
		t.Fatalf("a flat model has no tier: %+v", got)
	}
	t.Setenv(env, "1,2")
	if got := effectiveLongContext("claude-haiku-5-5"); got != nil {
		t.Fatalf("a flat override bills no tier: %+v", got)
	}
	t.Setenv(env, "1,2@5000:3,4")
	if got := effectiveLongContext("claude-haiku-5-5"); got == nil ||
		*got != (longContextPrice{5_000, 1, 2, 3, 4}) {
		t.Fatalf("overridden tier = %+v", got)
	}
}
