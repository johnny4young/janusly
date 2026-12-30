/* Synced with rust/crates/janusly-core/src/ai.rs MODEL_PRICES; verified by llm-pricing.test.ts. */

export const GENERATED_MODEL_PRICING_SNAPSHOT_DATE = "2026-12-13" as const

export type GeneratedModelPriceTier = {
  readonly thresholdTokens: number
  readonly inputUsdPer1M: number
  readonly outputUsdPer1M: number
}

export type GeneratedModelPrice = {
  readonly inputUsdPer1M: number
  readonly outputUsdPer1M: number
  readonly longContext?: GeneratedModelPriceTier
}

export const GENERATED_MODEL_PRICES: Readonly<Record<string, GeneratedModelPrice>> = Object.freeze({
  "claude-fable-5": Object.freeze({ inputUsdPer1M: 10, outputUsdPer1M: 50 }),
  "claude-fable-5-1": Object.freeze({ inputUsdPer1M: 10, outputUsdPer1M: 50 }),
  "claude-fable-5-2": Object.freeze({ inputUsdPer1M: 8, outputUsdPer1M: 40 }),
  "claude-haiku-4-5": Object.freeze({ inputUsdPer1M: 1, outputUsdPer1M: 5 }),
  "claude-haiku-4-5-20251001": Object.freeze({ inputUsdPer1M: 1, outputUsdPer1M: 5 }),
  "claude-haiku-5-5": Object.freeze({ inputUsdPer1M: 0.1, outputUsdPer1M: 0.5, longContext: Object.freeze({ thresholdTokens: 100000, inputUsdPer1M: 0.5, outputUsdPer1M: 2.5 }) }),
  "claude-mythos-5-1": Object.freeze({ inputUsdPer1M: 10, outputUsdPer1M: 50 }),
  "claude-mythos-5-2": Object.freeze({ inputUsdPer1M: 8, outputUsdPer1M: 40 }),
  "claude-opus-4-5": Object.freeze({ inputUsdPer1M: 5, outputUsdPer1M: 25 }),
  "claude-opus-4-5-20251101": Object.freeze({ inputUsdPer1M: 5, outputUsdPer1M: 25 }),
  "claude-opus-4-6": Object.freeze({ inputUsdPer1M: 5, outputUsdPer1M: 25 }),
  "claude-opus-4-7": Object.freeze({ inputUsdPer1M: 5, outputUsdPer1M: 25 }),
  "claude-opus-4-8": Object.freeze({ inputUsdPer1M: 5, outputUsdPer1M: 25 }),
  "claude-opus-5": Object.freeze({ inputUsdPer1M: 5, outputUsdPer1M: 25 }),
  "claude-opus-5-5": Object.freeze({ inputUsdPer1M: 4, outputUsdPer1M: 20 }),
  "claude-sonnet-4-5": Object.freeze({ inputUsdPer1M: 3, outputUsdPer1M: 15 }),
  "claude-sonnet-4-5-20250929": Object.freeze({ inputUsdPer1M: 3, outputUsdPer1M: 15 }),
  "claude-sonnet-4-6": Object.freeze({ inputUsdPer1M: 3, outputUsdPer1M: 15 }),
  "claude-sonnet-5": Object.freeze({ inputUsdPer1M: 2, outputUsdPer1M: 10 }),
  "claude-sonnet-5-5": Object.freeze({ inputUsdPer1M: 2, outputUsdPer1M: 10 }),
})
