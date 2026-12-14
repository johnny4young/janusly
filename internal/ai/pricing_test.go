package ai

import (
	"math"
	"strings"
	"testing"
	"time"
)

func TestStaticModelPricesPinsSupportedAnthropicCatalog(t *testing.T) {
	prices := StaticModelPrices()
	if len(prices) != 20 {
		t.Fatalf("static model price count = %d, want 20", len(prices))
	}
	tests := map[string]ModelPrice{
		"claude-haiku-5-5":           {InputUsdPer1M: 0.10, OutputUsdPer1M: 0.50, CacheWrite5mUsdPer1M: 0.125, CacheReadUsdPer1M: 0.01},
		"claude-sonnet-5":            {InputUsdPer1M: 2, OutputUsdPer1M: 10, CacheWrite5mUsdPer1M: 2.5, CacheReadUsdPer1M: 0.2},
		"claude-sonnet-5-5":          {InputUsdPer1M: 2, OutputUsdPer1M: 10, CacheWrite5mUsdPer1M: 2.5, CacheReadUsdPer1M: 0.1},
		"claude-opus-5":              {InputUsdPer1M: 5, OutputUsdPer1M: 25, CacheWrite5mUsdPer1M: 6.25, CacheReadUsdPer1M: 0.5},
		"claude-opus-5-5":            {InputUsdPer1M: 4, OutputUsdPer1M: 20, CacheWrite5mUsdPer1M: 5, CacheReadUsdPer1M: 0.2},
		"claude-opus-4-5-20251101":   {InputUsdPer1M: 5, OutputUsdPer1M: 25, CacheWrite5mUsdPer1M: 6.25, CacheReadUsdPer1M: 0.5},
		"claude-sonnet-4-5-20250929": {InputUsdPer1M: 3, OutputUsdPer1M: 15, CacheWrite5mUsdPer1M: 3.75, CacheReadUsdPer1M: 0.3},
		"claude-fable-5-1":           {InputUsdPer1M: 10, OutputUsdPer1M: 50, CacheWrite5mUsdPer1M: 12.5, CacheReadUsdPer1M: 0.25},
		"claude-fable-5-2":           {InputUsdPer1M: 8, OutputUsdPer1M: 40, CacheWrite5mUsdPer1M: 10, CacheReadUsdPer1M: 0.2},
		"claude-mythos-5-1":          {InputUsdPer1M: 10, OutputUsdPer1M: 50, CacheWrite5mUsdPer1M: 12.5, CacheReadUsdPer1M: 0.25},
		"claude-mythos-5-2":          {InputUsdPer1M: 8, OutputUsdPer1M: 40, CacheWrite5mUsdPer1M: 10, CacheReadUsdPer1M: 0.2},
	}
	for model, want := range tests {
		got := prices[model]
		if got.InputUsdPer1M != want.InputUsdPer1M || got.OutputUsdPer1M != want.OutputUsdPer1M ||
			math.Abs(got.CacheWrite5mUsdPer1M-want.CacheWrite5mUsdPer1M) > 1e-12 ||
			math.Abs(got.CacheReadUsdPer1M-want.CacheReadUsdPer1M) > 1e-12 {
			t.Errorf("%s price = %+v, want %+v", model, got, want)
		}
	}
	if _, exists := prices["gpt-4o-mini"]; exists {
		t.Fatal("completion pricing must not advertise an unsupported provider")
	}
	if _, exists := prices["claude-opus-4"]; exists {
		t.Fatal("retired Claude Opus 4 must not be admitted for paid egress")
	}

	delete(prices, "claude-sonnet-5")
	if GetModelPrice("claude-sonnet-5") == nil {
		t.Fatal("StaticModelPrices must return a defensive copy")
	}
	haiku := prices["claude-haiku-5-5"]
	if haiku.LongContext == nil || haiku.LongContext.ThresholdTokens != 100_000 ||
		haiku.LongContext.InputUsdPer1M != 0.50 || haiku.LongContext.OutputUsdPer1M != 2.50 ||
		math.Abs(haiku.LongContext.CacheWrite5mUsdPer1M-0.625) > 1e-12 ||
		math.Abs(haiku.LongContext.CacheReadUsdPer1M-0.05) > 1e-12 {
		t.Fatalf("claude-haiku-5-5 long-context tier = %+v", haiku.LongContext)
	}
	haiku.LongContext.InputUsdPer1M = 999
	if got := GetModelPrice("claude-haiku-5-5"); got == nil || got.LongContext == nil || got.LongContext.InputUsdPer1M != 0.50 {
		t.Fatalf("StaticModelPrices must deep-copy LongContext: %+v", got)
	}
}

func TestModelPricingSnapshotIsRecent(t *testing.T) {
	const maxAge = 120 * 24 * time.Hour
	snapshot, err := time.Parse(time.DateOnly, ModelPricingSnapshotDate)
	if err != nil {
		t.Fatalf("ModelPricingSnapshotDate %q is not YYYY-MM-DD: %v", ModelPricingSnapshotDate, err)
	}
	if age := time.Since(snapshot); age > maxAge {
		t.Fatalf("price catalog snapshot %s is %d days old (max 120); run make pricing-check (scripts/pricing-check.sh), fix any mismatch, then bump ModelPricingSnapshotDate and log it in docs/architecture/ai-pipeline.md",
			ModelPricingSnapshotDate, int(age.Hours()/24))
	}
}

func TestGetModelPriceNormalizesAndRejectsNonFiniteOverride(t *testing.T) {
	if got := GetModelPrice(" CLAUDE-SONNET-5 "); got == nil || got.InputUsdPer1M != 2 || got.OutputUsdPer1M != 10 {
		t.Fatalf("normalized static lookup = %+v", got)
	}

	key := "JANUSLY_LLM_PRICE_CLAUDE_SONNET_5"
	t.Setenv(key, "7.5,12.25")
	if got := GetModelPrice("claude-sonnet-5"); got == nil || got.InputUsdPer1M != 7.5 || got.OutputUsdPer1M != 12.25 ||
		math.Abs(got.CacheWrite5mUsdPer1M-9.375) > 1e-12 || math.Abs(got.CacheReadUsdPer1M-0.75) > 1e-12 {
		t.Fatalf("finite override = %+v", got)
	}

	for _, invalid := range []string{"NaN,1", "1,+Inf", "-1,2", "0,2", "2,0", "0,0", "1", "x,2"} {
		t.Run(invalid, func(t *testing.T) {
			t.Setenv(key, invalid)
			got := GetModelPrice("claude-sonnet-5")
			if got == nil || math.IsNaN(got.InputUsdPer1M) || math.IsInf(got.OutputUsdPer1M, 0) ||
				got.InputUsdPer1M != 2 || got.OutputUsdPer1M != 10 {
				t.Fatalf("invalid override %q must fall back to static price, got %+v", invalid, got)
			}
		})
	}

	t.Setenv(key, "7.5,12.25,8.125,0.0625")
	if got := GetModelPrice("claude-sonnet-5"); got == nil || *got != (ModelPrice{
		InputUsdPer1M: 7.5, OutputUsdPer1M: 12.25,
		CacheWrite5mUsdPer1M: 8.125, CacheReadUsdPer1M: 0.0625,
	}) {
		t.Fatalf("explicit four-rate override = %+v", got)
	}
}

func TestUnknownModelRequiresEveryBillableRate(t *testing.T) {
	const key = "JANUSLY_LLM_PRICE_CLAUDE_NEW_MODEL"
	t.Setenv(key, "2,10")
	if got := GetModelPrice("claude-new-model"); got != nil {
		t.Fatalf("unknown model must not infer cache rates: %+v", got)
	}

	t.Setenv(key, "2,10,2.6,0.17")
	want := ModelPrice{
		InputUsdPer1M: 2, OutputUsdPer1M: 10,
		CacheWrite5mUsdPer1M: 2.6, CacheReadUsdPer1M: 0.17,
	}
	if got := GetModelPrice("claude-new-model"); got == nil || *got != want {
		t.Fatalf("complete unknown-model override = %+v, want %+v", got, want)
	}

	for _, invalid := range []string{"2,10,2.6", "2,10,2.6,0", "2,10,2.6,0.17,9"} {
		t.Run(invalid, func(t *testing.T) {
			t.Setenv(key, invalid)
			if got := GetModelPrice("claude-new-model"); got != nil {
				t.Fatalf("invalid complete override %q must fail closed, got %+v", invalid, got)
			}
		})
	}
}

func TestPriceOverrideKeyCannotCollideAcrossModelPunctuation(t *testing.T) {
	t.Setenv("JANUSLY_LLM_PRICE_CLAUDE_NEW_MODEL", "2,10,2.6,0.17")
	for _, model := range []string{"claude.new.model", "claude_new_model", "claude--new-model"} {
		if got := GetModelPrice(model); got != nil {
			t.Fatalf("invalid id %q collided with hyphenated model price: %+v", model, got)
		}
	}
}

func TestComputeCostUsdIncludesEveryPromptCacheTokenClass(t *testing.T) {
	price := GetModelPrice("claude-sonnet-5")
	cost := ComputeCostUsd(price, Usage{
		InputTokens: 100, OutputTokens: 50,
		CacheCreationInputTokens: 200, CachedInputTokens: 300,
	})
	// 100×$2 + 200×$2.50 + 300×$0.20 + 50×$10, per million.
	if cost == nil || math.Abs(*cost-0.00126) > 1e-12 {
		t.Fatalf("cache-aware cost = %v, want 0.00126", cost)
	}

	fable := ComputeCostUsd(GetModelPrice("claude-fable-5-1"), Usage{CachedInputTokens: 1000})
	if fable == nil || math.Abs(*fable-0.00025) > 1e-12 {
		t.Fatalf("Fable 5.1 cache read cost = %v, want 0.00025", fable)
	}
	if ComputeCostUsd(nil, Usage{InputTokens: 1}) != nil {
		t.Fatal("unknown price must remain unknown")
	}
	if ComputeCostUsd(price, Usage{InputTokens: -1}) != nil {
		t.Fatal("negative usage must not create negative recorded spend")
	}
	nonFinite := *price
	nonFinite.InputUsdPer1M = math.Inf(1)
	if ComputeCostUsd(&nonFinite, Usage{InputTokens: 1}) != nil {
		t.Fatal("non-finite price must not create non-finite recorded spend")
	}

	// Verify input, output, cache write, and cache read billing for newer families.
	usage := Usage{
		InputTokens: 1_000, OutputTokens: 500,
		CacheCreationInputTokens: 2_000, CachedInputTokens: 4_000,
	}
	for _, tc := range []struct {
		model string
		want  float64
	}{
		// 1000×$2 + 2000×$2.50 + 4000×$0.10 + 500×$10 = 12,400 / 1e6.
		{model: "claude-sonnet-5-5", want: 0.0124},
		// 1000×$8 + 2000×$10 + 4000×$0.20 + 500×$40 = 48,800 / 1e6.
		{model: "claude-fable-5-2", want: 0.0488},
		{model: "claude-mythos-5-2", want: 0.0488},
		// 1000×$10 + 2000×$12.50 + 4000×$0.25 + 500×$50 = 61,000 / 1e6.
		{model: "claude-mythos-5-1", want: 0.061},
	} {
		t.Run(tc.model, func(t *testing.T) {
			got := ComputeCostUsd(GetModelPrice(tc.model), usage)
			if got == nil || math.Abs(*got-tc.want) > 1e-12 {
				t.Fatalf("%s cost = %v, want %v", tc.model, got, tc.want)
			}
		})
	}
}

func TestCacheReadMultiplierCoversDatedSnapshotsAndTwoValueOverrides(t *testing.T) {
	for _, tc := range []struct {
		model string
		want  float64
	}{
		{model: "claude-sonnet-5-5", want: 0.05},
		{model: "claude-sonnet-5-5-20261201", want: 0.05},
		{model: "claude-fable-5-2", want: 0.025},
		{model: "claude-fable-5-2-20261201", want: 0.025},
		{model: "claude-mythos-5-1-20261201", want: 0.025},
		{model: "claude-mythos-5-2", want: 0.025},
		{model: "claude-mythos-5-2-20261201", want: 0.025},
		{model: "claude-sonnet-5", want: 0.1},
	} {
		if got := cacheReadMultiplier(tc.model); math.Abs(got-tc.want) > 1e-12 {
			t.Errorf("cacheReadMultiplier(%q) = %v, want %v", tc.model, got, tc.want)
		}
	}

	// Two-value overrides on catalogued models retain their family's cache multipliers.
	t.Setenv(PriceOverrideEnvKey("claude-sonnet-5-5"), "4,20")
	sonnet := GetModelPrice("claude-sonnet-5-5")
	if sonnet == nil || sonnet.InputUsdPer1M != 4 || sonnet.OutputUsdPer1M != 20 ||
		math.Abs(sonnet.CacheWrite5mUsdPer1M-5) > 1e-12 ||
		math.Abs(sonnet.CacheReadUsdPer1M-0.2) > 1e-12 {
		t.Fatalf("sonnet 5.5 two-value override = %+v", sonnet)
	}

	t.Setenv(PriceOverrideEnvKey("claude-fable-5-2"), "12,60")
	fable := GetModelPrice("claude-fable-5-2")
	if fable == nil || fable.InputUsdPer1M != 12 || fable.OutputUsdPer1M != 60 ||
		math.Abs(fable.CacheWrite5mUsdPer1M-15) > 1e-12 ||
		math.Abs(fable.CacheReadUsdPer1M-0.3) > 1e-12 {
		t.Fatalf("fable 5.2 two-value override = %+v", fable)
	}

	t.Setenv(PriceOverrideEnvKey("claude-mythos-5-2"), "16,80")
	mythos := GetModelPrice("claude-mythos-5-2")
	if mythos == nil || mythos.InputUsdPer1M != 16 || mythos.OutputUsdPer1M != 80 ||
		math.Abs(mythos.CacheWrite5mUsdPer1M-20) > 1e-12 ||
		math.Abs(mythos.CacheReadUsdPer1M-0.4) > 1e-12 {
		t.Fatalf("mythos 5.2 two-value override = %+v", mythos)
	}
}

func TestPriceOverrideEnvKeyEdgeCases(t *testing.T) {
	cases := []struct {
		in   string
		want string
	}{
		{"claude-sonnet-5-5", "JANUSLY_LLM_PRICE_CLAUDE_SONNET_5_5"},
		{"  Claude-Mythos-5-2  ", "JANUSLY_LLM_PRICE_CLAUDE_MYTHOS_5_2"},
		{"claude-mythos-5.2", ""},
		{"", ""},
		{"   ", ""},
		{"bad model id!", ""},
		{strings.Repeat("a", MaxModelIDBytes+1), ""},
	}
	for _, tc := range cases {
		if got := PriceOverrideEnvKey(tc.in); got != tc.want {
			t.Fatalf("PriceOverrideEnvKey(%q) = %q, want %q", tc.in, got, tc.want)
		}
	}
}

func TestComputeCostUsdHaikuLongContextTier(t *testing.T) {
	price := GetModelPrice("claude-haiku-5-5")
	if price == nil {
		t.Fatal("missing claude-haiku-5-5 price")
	}

	tests := []struct {
		name  string
		usage Usage
		want  float64
	}{
		{
			name:  "99_999 prompt tokens stays in standard tier",
			usage: Usage{InputTokens: 99_999, OutputTokens: 1_000},
			want:  (99_999*0.10 + 1_000*0.50) / 1_000_000,
		},
		{
			name:  "100_000 prompt tokens stays in standard tier even with output",
			usage: Usage{InputTokens: 100_000, OutputTokens: 10_000},
			want:  (100_000*0.10 + 10_000*0.50) / 1_000_000,
		},
		{
			name:  "100_001 prompt tokens bills all classes at long-context tier",
			usage: Usage{InputTokens: 100_001, OutputTokens: 1_000},
			want:  (100_001*0.50 + 1_000*2.50) / 1_000_000,
		},
		{
			name:  "150_000 prompt tokens bills at long-context tier",
			usage: Usage{InputTokens: 150_000, OutputTokens: 4_000},
			want:  (150_000*0.50 + 4_000*2.50) / 1_000_000,
		},
		{
			name: "cache tokens totaling 100_000 stay in standard tier",
			usage: Usage{
				InputTokens:              40_000,
				CacheCreationInputTokens: 30_000,
				CachedInputTokens:        30_000,
				OutputTokens:             2_000,
			},
			want: (40_000*0.10 + 30_000*0.125 + 30_000*0.01 + 2_000*0.50) / 1_000_000,
		},
		{
			name: "cache tokens pushing prompt over 100_000 activate long-context tier",
			usage: Usage{
				InputTokens:              40_000,
				CacheCreationInputTokens: 30_000,
				CachedInputTokens:        30_001,
				OutputTokens:             2_000,
			},
			want: (40_000*0.50 + 30_000*0.625 + 30_001*0.05 + 2_000*2.50) / 1_000_000,
		},
	}

	for _, testCase := range tests {
		t.Run(testCase.name, func(t *testing.T) {
			got := ComputeCostUsd(price, testCase.usage)
			if got == nil || math.Abs(*got-testCase.want) > 1e-12 {
				t.Fatalf("ComputeCostUsd(%+v) = %v, want %.12f", testCase.usage, got, testCase.want)
			}
		})
	}

	for name, badTier := range map[string]*ModelPriceTier{
		"zero threshold":     {ThresholdTokens: 0, InputUsdPer1M: 0.5, OutputUsdPer1M: 2.5, CacheWrite5mUsdPer1M: 0.625, CacheReadUsdPer1M: 0.05},
		"negative threshold": {ThresholdTokens: -1, InputUsdPer1M: 0.5, OutputUsdPer1M: 2.5, CacheWrite5mUsdPer1M: 0.625, CacheReadUsdPer1M: 0.05},
		"negative rate":      {ThresholdTokens: 100_000, InputUsdPer1M: -0.5, OutputUsdPer1M: 2.5, CacheWrite5mUsdPer1M: 0.625, CacheReadUsdPer1M: 0.05},
		"non-finite rate":    {ThresholdTokens: 100_000, InputUsdPer1M: 0.5, OutputUsdPer1M: math.NaN(), CacheWrite5mUsdPer1M: 0.625, CacheReadUsdPer1M: 0.05},
	} {
		t.Run("rejects "+name, func(t *testing.T) {
			bad := *price
			bad.LongContext = badTier
			if got := ComputeCostUsd(&bad, Usage{InputTokens: 10}); got != nil {
				t.Fatalf("malformed long-context tier %s must return nil, got %v", name, *got)
			}
		})
	}
}

func TestGetModelPriceLongContextOverrides(t *testing.T) {
	const knownKey = "JANUSLY_LLM_PRICE_CLAUDE_HAIKU_5_5"

	// Flat override replaces the static long-context tier.
	t.Setenv(knownKey, "0.20,1.00")
	flat := GetModelPrice("claude-haiku-5-5")
	if flat == nil || flat.InputUsdPer1M != 0.20 || flat.OutputUsdPer1M != 1.00 || flat.LongContext != nil {
		t.Fatalf("flat override on tiered model = %+v", flat)
	}

	// Known model with 2-rate long-context tier retains catalogued cache multipliers.
	t.Setenv(knownKey, "0.20,1.00@120000:0.80,4.00")
	twoRate := GetModelPrice("claude-haiku-5-5")
	if twoRate == nil || twoRate.LongContext == nil ||
		twoRate.LongContext.ThresholdTokens != 120_000 ||
		twoRate.LongContext.InputUsdPer1M != 0.80 || twoRate.LongContext.OutputUsdPer1M != 4.00 ||
		math.Abs(twoRate.LongContext.CacheWrite5mUsdPer1M-1.00) > 1e-12 ||
		math.Abs(twoRate.LongContext.CacheReadUsdPer1M-0.08) > 1e-12 {
		t.Fatalf("2-rate long-context override = %+v", twoRate)
	}

	// Known model with 4-rate long-context tier honors explicit cache rates.
	t.Setenv(knownKey, "0.20,1.00,0.30,0.02@150000:0.90,4.50,1.20,0.09")
	fourRate := GetModelPrice("claude-haiku-5-5")
	if fourRate == nil || fourRate.LongContext == nil ||
		*fourRate.LongContext != (ModelPriceTier{
			ThresholdTokens: 150_000, InputUsdPer1M: 0.90, OutputUsdPer1M: 4.50,
			CacheWrite5mUsdPer1M: 1.20, CacheReadUsdPer1M: 0.09,
		}) {
		t.Fatalf("4-rate long-context override = %+v", fourRate)
	}

	// Unknown model accepts complete 4-rate base + 4-rate long-context tier.
	const unknownKey = "JANUSLY_LLM_PRICE_CLAUDE_NEW_TIERED"
	t.Setenv(unknownKey, "0.10,0.50,0.125,0.01@100000:0.50,2.50,0.625,0.05")
	unknown := GetModelPrice("claude-new-tiered")
	if unknown == nil || unknown.LongContext == nil ||
		*unknown.LongContext != (ModelPriceTier{
			ThresholdTokens: 100_000, InputUsdPer1M: 0.50, OutputUsdPer1M: 2.50,
			CacheWrite5mUsdPer1M: 0.625, CacheReadUsdPer1M: 0.05,
		}) {
		t.Fatalf("unknown model 4-rate tiered override = %+v", unknown)
	}

	// Unknown model with 2-rate long tier must fail closed.
	t.Setenv(unknownKey, "0.10,0.50,0.125,0.01@100000:0.50,2.50")
	if got := GetModelPrice("claude-new-tiered"); got != nil {
		t.Fatalf("unknown model 2-rate long tier must fail closed: %+v", got)
	}

	// Malformed long-context suffixes fall back to static price on known models.
	for _, invalid := range []string{
		"0.20,1.00@",
		"0.20,1.00@100000",
		"0.20,1.00@0:0.50,2.50",
		"0.20,1.00@-100:0.50,2.50",
		"0.20,1.00@+100000:0.50,2.50",
		"0.20,1.00@100.5:0.50,2.50",
		"0.20,1.00@abc:0.50,2.50",
		"0.20,1.00@100000:0.50",
		"0.20,1.00@100000:-0.50,2.50",
		"0.20,1.00@100000:0,2.50",
		"0.20,1.00@100000:NaN,2.50",
		"0.20,1.00@100000:0.50,Inf",
		"0.20,1.00@100000:0.50,2.50@200000:1,5",
		"0.20,1.00@100000:0.50:2.50",
	} {
		t.Run("invalid "+invalid, func(t *testing.T) {
			t.Setenv(knownKey, invalid)
			got := GetModelPrice("claude-haiku-5-5")
			if got == nil || got.InputUsdPer1M != 0.10 || got.LongContext == nil || got.LongContext.ThresholdTokens != 100_000 {
				t.Fatalf("malformed override %q must fall back to static price, got %+v", invalid, got)
			}
		})
	}
}
