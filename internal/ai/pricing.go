// Server-side cost computation from the static model catalog overlaid by
// JANUSLY_LLM_PRICE_<MODEL> (<rates>[@<threshold>:<rates>]). Unknown or
// incomplete paid prices yield nil so egress fails closed; simulators cost 0.
package ai

import (
	"math"
	"os"
	"regexp"
	"strconv"
	"strings"
)

// ModelPriceTier holds USD per one million tokens applied to every token class
// in a call whose prompt tokens exceed ThresholdTokens.
type ModelPriceTier struct {
	ThresholdTokens      int64
	InputUsdPer1M        float64
	OutputUsdPer1M       float64
	CacheWrite5mUsdPer1M float64
	CacheReadUsdPer1M    float64
}

// ModelPrice is USD per one million tokens.
type ModelPrice struct {
	InputUsdPer1M        float64
	OutputUsdPer1M       float64
	CacheWrite5mUsdPer1M float64
	CacheReadUsdPer1M    float64
	LongContext          *ModelPriceTier
}

// ModelPricingSnapshotDate is the date the static Anthropic price catalog was
// checked against the vendor's published pricing. Runtime env overrides remain
// available for changes between source updates.
const ModelPricingSnapshotDate = "2026-12-13"

// modelPrices is the completion runtime's single pricing source. Keys are
// lowercase; cmd/pricing generates the browser copy from this map.
var modelPrices = map[string]ModelPrice{
	"claude-haiku-4-5-20251001": anthropicModelPrice("claude-haiku-4-5-20251001", 1.0, 5.0),
	"claude-haiku-4-5":          anthropicModelPrice("claude-haiku-4-5", 1.0, 5.0),
	"claude-haiku-5-5": withLongContext(
		anthropicModelPrice("claude-haiku-5-5", 0.10, 0.50),
		"claude-haiku-5-5", 100_000, 0.50, 2.50,
	),
	"claude-sonnet-4-5-20250929": anthropicModelPrice("claude-sonnet-4-5-20250929", 3.0, 15.0),
	"claude-sonnet-4-5":          anthropicModelPrice("claude-sonnet-4-5", 3.0, 15.0),
	"claude-sonnet-4-6":          anthropicModelPrice("claude-sonnet-4-6", 3.0, 15.0),
	// Anthropic retained Sonnet 5's $2/$10 introductory rate as its standard
	// rate instead of the previously announced September increase.
	"claude-sonnet-5":          anthropicModelPrice("claude-sonnet-5", 2.0, 10.0),
	"claude-sonnet-5-5":        anthropicModelPrice("claude-sonnet-5-5", 2.0, 10.0),
	"claude-opus-4-5-20251101": anthropicModelPrice("claude-opus-4-5-20251101", 5.0, 25.0),
	"claude-opus-4-5":          anthropicModelPrice("claude-opus-4-5", 5.0, 25.0),
	"claude-opus-4-6":          anthropicModelPrice("claude-opus-4-6", 5.0, 25.0),
	"claude-opus-4-7":          anthropicModelPrice("claude-opus-4-7", 5.0, 25.0),
	"claude-opus-4-8":          anthropicModelPrice("claude-opus-4-8", 5.0, 25.0),
	"claude-opus-5":            anthropicModelPrice("claude-opus-5", 5.0, 25.0),
	"claude-opus-5-5":          anthropicModelPrice("claude-opus-5-5", 4.0, 20.0),
	"claude-fable-5":           anthropicModelPrice("claude-fable-5", 10.0, 50.0),
	"claude-fable-5-1":         anthropicModelPrice("claude-fable-5-1", 10.0, 50.0),
	"claude-fable-5-2":         anthropicModelPrice("claude-fable-5-2", 8.0, 40.0),
	"claude-mythos-5-1":        anthropicModelPrice("claude-mythos-5-1", 10.0, 50.0),
	"claude-mythos-5-2":        anthropicModelPrice("claude-mythos-5-2", 8.0, 40.0),
}

func anthropicModelPrice(model string, input, output float64) ModelPrice {
	return ModelPrice{
		InputUsdPer1M: input, OutputUsdPer1M: output,
		// Janusly sends ephemeral cache controls without a custom TTL, which
		// selects Anthropic's five-minute write tier.
		CacheWrite5mUsdPer1M: input * 1.25,
		CacheReadUsdPer1M:    input * cacheReadMultiplier(model),
	}
}

func withLongContext(price ModelPrice, model string, thresholdTokens int64, input, output float64) ModelPrice {
	long := anthropicModelPrice(model, input, output)
	price.LongContext = &ModelPriceTier{
		ThresholdTokens:      thresholdTokens,
		InputUsdPer1M:        long.InputUsdPer1M,
		OutputUsdPer1M:       long.OutputUsdPer1M,
		CacheWrite5mUsdPer1M: long.CacheWrite5mUsdPer1M,
		CacheReadUsdPer1M:    long.CacheReadUsdPer1M,
	}
	return price
}

func cloneModelPrice(price ModelPrice) ModelPrice {
	if price.LongContext != nil {
		tier := *price.LongContext
		price.LongContext = &tier
	}
	return price
}

func cacheReadMultiplier(model string) float64 {
	normalized := strings.ToLower(strings.TrimSpace(model))
	for _, family := range []struct {
		prefix     string
		multiplier float64
	}{
		{"claude-fable-5-1", 0.025}, {"claude-mythos-5-1", 0.025},
		{"claude-fable-5-2", 0.025}, {"claude-mythos-5-2", 0.025},
		// Opus 5.5 and Sonnet 5.5 read cache at 0.05x base, half the standard 0.1x.
		{"claude-opus-5-5", 0.05}, {"claude-sonnet-5-5", 0.05},
	} {
		if normalized == family.prefix || strings.HasPrefix(normalized, family.prefix+"-") {
			return family.multiplier
		}
	}
	return 0.1
}

var priceOverrideKeyPattern = regexp.MustCompile(`[^A-Z0-9]+`)

// StaticModelPrices returns a defensive copy for deterministic build-time
// consumers such as the browser-table generator.
func StaticModelPrices() map[string]ModelPrice {
	copied := make(map[string]ModelPrice, len(modelPrices))
	for model, price := range modelPrices {
		copied[model] = cloneModelPrice(price)
	}
	return copied
}

// PriceOverrideEnvKey returns the JANUSLY_LLM_PRICE_* environment variable
// name for a valid model id, or "" when the id is invalid.
func PriceOverrideEnvKey(model string) string {
	trimmed := strings.TrimSpace(model)
	if len(trimmed) > MaxModelIDBytes {
		return ""
	}
	normalized, valid := NormalizeModelID(strings.ToLower(trimmed))
	if !valid {
		return ""
	}
	return "JANUSLY_LLM_PRICE_" + priceOverrideKeyPattern.ReplaceAllString(strings.ToUpper(normalized), "_")
}

// GetModelPrice resolves the price for a model id: the env override wins,
// the static table follows, unknown models return nil.
func GetModelPrice(model string) *ModelPrice {
	trimmed := strings.TrimSpace(model)
	if len(trimmed) > MaxModelIDBytes {
		return nil
	}
	normalizedModel, valid := NormalizeModelID(strings.ToLower(trimmed))
	if !valid {
		return nil
	}
	overrideKey := PriceOverrideEnvKey(normalizedModel)
	staticPrice, knownModel := modelPrices[normalizedModel]
	if raw := os.Getenv(overrideKey); raw != "" {
		if price, ok := parseModelPriceOverride(raw, staticPrice, knownModel); ok {
			return &price
		}
	}
	if knownModel {
		copied := cloneModelPrice(staticPrice)
		return &copied
	}
	return nil
}

func parseModelPriceOverride(raw string, staticPrice ModelPrice, knownModel bool) (ModelPrice, bool) {
	baseRaw, tierRaw, hasTier := strings.Cut(raw, "@")
	if hasTier && strings.Contains(tierRaw, "@") {
		return ModelPrice{}, false
	}
	inRate, outRate, writeRate, readRate, ok := parseRateQuad(baseRaw, staticPrice, knownModel)
	if !ok {
		return ModelPrice{}, false
	}
	price := ModelPrice{
		InputUsdPer1M:        inRate,
		OutputUsdPer1M:       outRate,
		CacheWrite5mUsdPer1M: writeRate,
		CacheReadUsdPer1M:    readRate,
	}
	if !hasTier {
		return price, true
	}
	thresholdRaw, longRatesRaw, ok := strings.Cut(tierRaw, ":")
	if !ok || strings.Contains(longRatesRaw, ":") {
		return ModelPrice{}, false
	}
	trimmedThreshold := strings.TrimSpace(thresholdRaw)
	if strings.HasPrefix(trimmedThreshold, "+") {
		return ModelPrice{}, false
	}
	threshold, err := strconv.ParseInt(trimmedThreshold, 10, 64)
	if err != nil || threshold <= 0 {
		return ModelPrice{}, false
	}
	longIn, longOut, longWrite, longRead, ok := parseRateQuad(longRatesRaw, staticPrice, knownModel)
	if !ok {
		return ModelPrice{}, false
	}
	price.LongContext = &ModelPriceTier{
		ThresholdTokens:      threshold,
		InputUsdPer1M:        longIn,
		OutputUsdPer1M:       longOut,
		CacheWrite5mUsdPer1M: longWrite,
		CacheReadUsdPer1M:    longRead,
	}
	return price, true
}

func parseRateQuad(raw string, staticPrice ModelPrice, knownModel bool) (input, output, cacheWrite, cacheRead float64, ok bool) {
	parts := strings.Split(raw, ",")
	if len(parts) != 2 && len(parts) != 4 {
		return 0, 0, 0, 0, false
	}
	rates := make([]float64, len(parts))
	for index, part := range parts {
		rate, err := strconv.ParseFloat(strings.TrimSpace(part), 64)
		if err != nil || rate <= 0 || math.IsNaN(rate) || math.IsInf(rate, 0) {
			return 0, 0, 0, 0, false
		}
		rates[index] = rate
	}
	if len(rates) == 4 {
		return rates[0], rates[1], rates[2], rates[3], true
	}
	if !knownModel || staticPrice.InputUsdPer1M <= 0 {
		// An unknown model may have different cache tiers or multipliers. Do not
		// guess them from its name: incomplete paid pricing must fail closed.
		return 0, 0, 0, 0, false
	}
	cacheWrite = rates[0] * (staticPrice.CacheWrite5mUsdPer1M / staticPrice.InputUsdPer1M)
	cacheRead = rates[0] * (staticPrice.CacheReadUsdPer1M / staticPrice.InputUsdPer1M)
	if cacheWrite <= 0 || math.IsNaN(cacheWrite) || math.IsInf(cacheWrite, 0) ||
		cacheRead <= 0 || math.IsNaN(cacheRead) || math.IsInf(cacheRead, 0) {
		return 0, 0, 0, 0, false
	}
	return rates[0], rates[1], cacheWrite, cacheRead, true
}

func validRateQuad(input, output, cacheWrite, cacheRead float64) bool {
	for _, rate := range [...]float64{input, output, cacheWrite, cacheRead} {
		if rate < 0 || math.IsNaN(rate) || math.IsInf(rate, 0) {
			return false
		}
	}
	return true
}

// ComputeCostUsd multiplies every measured billable token class by its exact
// rate; nil price = nil cost (unknown stays unknown). InputTokens is the
// provider's uncached input count, while cache creation and read counts are
// reported separately. When prompt tokens exceed LongContext.ThresholdTokens,
// the long-context tier applies to all token classes in the call.
func ComputeCostUsd(price *ModelPrice, usage Usage) *float64 {
	if price == nil {
		return nil
	}
	if !validRateQuad(price.InputUsdPer1M, price.OutputUsdPer1M, price.CacheWrite5mUsdPer1M, price.CacheReadUsdPer1M) {
		return nil
	}
	if price.LongContext != nil {
		tier := price.LongContext
		if tier.ThresholdTokens <= 0 ||
			!validRateQuad(tier.InputUsdPer1M, tier.OutputUsdPer1M, tier.CacheWrite5mUsdPer1M, tier.CacheReadUsdPer1M) {
			return nil
		}
	}
	if usage.InputTokens < 0 || usage.OutputTokens < 0 || usage.CachedInputTokens < 0 ||
		usage.CacheCreationInputTokens < 0 {
		return nil
	}
	promptTokens := int64(usage.InputTokens)
	if int64(usage.CacheCreationInputTokens) > math.MaxInt64-promptTokens {
		return nil
	}
	promptTokens += int64(usage.CacheCreationInputTokens)
	if int64(usage.CachedInputTokens) > math.MaxInt64-promptTokens {
		return nil
	}
	promptTokens += int64(usage.CachedInputTokens)

	inputRate := price.InputUsdPer1M
	outputRate := price.OutputUsdPer1M
	cacheWriteRate := price.CacheWrite5mUsdPer1M
	cacheReadRate := price.CacheReadUsdPer1M
	if price.LongContext != nil && promptTokens > price.LongContext.ThresholdTokens {
		inputRate = price.LongContext.InputUsdPer1M
		outputRate = price.LongContext.OutputUsdPer1M
		cacheWriteRate = price.LongContext.CacheWrite5mUsdPer1M
		cacheReadRate = price.LongContext.CacheReadUsdPer1M
	}
	cost := (float64(usage.InputTokens)*inputRate +
		float64(usage.CacheCreationInputTokens)*cacheWriteRate +
		float64(usage.CachedInputTokens)*cacheReadRate +
		float64(usage.OutputTokens)*outputRate) / 1_000_000
	if math.IsNaN(cost) || math.IsInf(cost, 0) || cost < 0 {
		return nil
	}
	return &cost
}
