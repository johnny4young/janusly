/**
 * Zero-dependency LLM cost-estimation helpers over the generated runtime
 * price catalog.
 *
 * `rust/crates/janusly-core/src/ai.rs` (`MODEL_PRICES`) is the source of truth;
 * `llm-pricing.test.ts` asserts `llm-pricing.generated.ts` stays in sync so
 * browser previews and server usage records cannot silently drift.
 *
 * Prices are USD per 1,000,000 tokens. Unknown models return `null` so
 * callers degrade to "(?)" rather than a misleading $0.
 *
 * Used by `web/src/components/AiStudioPanel.tsx` for preview labels.
 *
 * Invariants:
 * - Zero runtime deps (no node-only globals).
 * - No I/O. Synchronous pure functions.
 */

import type { UsageCosts } from './api-types.generated'
import {
  GENERATED_MODEL_PRICES,
  GENERATED_MODEL_PRICING_SNAPSHOT_DATE,
  type GeneratedModelPrice,
} from './llm-pricing.generated'

export type ModelPrice = GeneratedModelPrice

export const MODEL_PRICING_SNAPSHOT_DATE = GENERATED_MODEL_PRICING_SNAPSHOT_DATE
export const MODEL_PRICES: Readonly<Record<string, ModelPrice>> = GENERATED_MODEL_PRICES

/** Look up the static price entry for a model id. Returns `null` when
 *  unknown — callers handle "no price → no estimate" gracefully. */
export function lookupModelPrice(modelId: string): ModelPrice | null {
  return MODEL_PRICES[modelId.trim().toLowerCase()] ?? null;
}

/**
 * Estimate the USD cost of one LLM call given a model id + approximate
 * uncached input/output token counts. Returns `null` for unknown models. The
 * preview represents a cache miss without a cacheable system-prompt estimate;
 * measured server usage separately prices cache writes and reads exactly.
 */
export function estimatePromptCostUsd(
  modelId: string,
  estimatedInputTokens: number,
  estimatedOutputTokens: number,
): number | null {
  const price = lookupModelPrice(modelId);
  if (!price) return null;
  if (!Number.isFinite(estimatedInputTokens) || estimatedInputTokens < 0) return null;
  if (!Number.isFinite(estimatedOutputTokens) || estimatedOutputTokens < 0) return null;
  const tier =
    price.longContext &&
    price.longContext.thresholdTokens > 0 &&
    estimatedInputTokens > price.longContext.thresholdTokens
      ? price.longContext
      : price;
  const inUsd = (estimatedInputTokens * tier.inputUsdPer1M) / 1_000_000;
  const outUsd = (estimatedOutputTokens * tier.outputUsdPer1M) / 1_000_000;
  return inUsd + outUsd;
}

/** Format a per-1M USD rate cleanly (e.g. 0.5 → "$0.50", 0.125 → "$0.125"). */
export function formatUsdPer1M(usd: number): string {
  const [w, f = ''] = usd.toFixed(4).replace(/0+$/, '').split('.');
  return `$${w}.${f.padEnd(2, '0')}`;
}

/** Format a prompt-token threshold compactly (e.g. 100000 → "100K", 1500000 → "1.5M"). */
export function formatTokenThreshold(tokens: number, locale?: string): string {
  if (tokens >= 1e6 && tokens % 1e5 === 0) return `${tokens / 1e6}M`;
  if (tokens >= 1e3 && tokens < 1e6 && tokens % 1e3 === 0) return `${tokens / 1e3}K`;
  return tokens.toLocaleString(locale);
}

export type LongContextPrice = NonNullable<UsageCosts['models'][number]['longContext']>

/** i18n vars for the tier the server bills (env override included), or null. */
export function longContextTierVars(tier: LongContextPrice | undefined): { threshold: string; rates: string; base: string } | null {
  if (!tier || tier.thresholdTokens <= 0) return null;
  return {
    threshold: formatTokenThreshold(tier.thresholdTokens),
    rates: `${formatUsdPer1M(tier.longInputUsdPer1M)} / ${formatUsdPer1M(tier.longOutputUsdPer1M)}`,
    base: `${formatUsdPer1M(tier.inputUsdPer1M)} / ${formatUsdPer1M(tier.outputUsdPer1M)}`,
  };
}

/** Format an estimated cost as a short human label. Returns "(unknown)"
 *  when the cost is null (unknown model). */
export function formatEstimateLabel(usd: number | null): string {
  if (usd === null) return "~?";
  if (usd < 0.005) return "<$0.01";
  return `~$${usd.toFixed(2)}`;
}
