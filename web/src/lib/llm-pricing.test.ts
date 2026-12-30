import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

import {
  MODEL_PRICES,
  MODEL_PRICING_SNAPSHOT_DATE,
  estimatePromptCostUsd,
  formatEstimateLabel,
  formatTokenThreshold,
  formatUsdPer1M,
  lookupModelPrice,
} from "./llm-pricing";

describe("llm-pricing", () => {
  it("ships a frozen, non-empty MODEL_PRICES table", () => {
    expect(MODEL_PRICING_SNAPSHOT_DATE).toBe("2026-12-13");
    expect(Object.keys(MODEL_PRICES)).toHaveLength(20);
    expect(MODEL_PRICES["claude-haiku-4-5-20251001"]).toBeDefined();
    expect(MODEL_PRICES["claude-haiku-5-5"]).toEqual({
      inputUsdPer1M: 0.1,
      outputUsdPer1M: 0.5,
      longContext: { thresholdTokens: 100_000, inputUsdPer1M: 0.5, outputUsdPer1M: 2.5 },
    });
    expect(MODEL_PRICES["claude-sonnet-5"]).toEqual({
      inputUsdPer1M: 2, outputUsdPer1M: 10,
    });
    expect(MODEL_PRICES["claude-sonnet-5-5"]).toEqual({
      inputUsdPer1M: 2, outputUsdPer1M: 10,
    });
    expect(MODEL_PRICES["claude-fable-5-1"]).toEqual({
      inputUsdPer1M: 10, outputUsdPer1M: 50,
    });
    expect(MODEL_PRICES["claude-fable-5-2"]).toEqual({
      inputUsdPer1M: 8, outputUsdPer1M: 40,
    });
    expect(MODEL_PRICES["claude-mythos-5-1"]).toEqual({
      inputUsdPer1M: 10, outputUsdPer1M: 50,
    });
    expect(MODEL_PRICES["claude-mythos-5-2"]).toEqual({
      inputUsdPer1M: 8, outputUsdPer1M: 40,
    });
    expect(MODEL_PRICES["claude-opus-5-5"]).toEqual({
      inputUsdPer1M: 4, outputUsdPer1M: 20,
    });
    expect(MODEL_PRICES["claude-opus-4-5-20251101"]).toEqual({
      inputUsdPer1M: 5, outputUsdPer1M: 25,
    });
    expect(MODEL_PRICES["claude-opus-4"]).toBeUndefined();
    expect(MODEL_PRICES["gpt-4o-mini"]).toBeUndefined();
    expect(() => {
      // Frozen — assigning a new key throws in strict mode.
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      (MODEL_PRICES as any)["fake-model"] = { inputUsdPer1M: 1, outputUsdPer1M: 1 };
    }).toThrow();
    expect(() => {
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      (MODEL_PRICES["claude-haiku-5-5"] as any).longContext.inputUsdPer1M = 999;
    }).toThrow();
  });

  it("lookupModelPrice returns null for unknown ids", () => {
    expect(lookupModelPrice("does-not-exist")).toBeNull();
    expect(lookupModelPrice(" CLAUDE-SONNET-5 ")).toEqual({
      inputUsdPer1M: 2, outputUsdPer1M: 10,
    });
  });

  it("estimatePromptCostUsd computes input × inputRate + output × outputRate", () => {
    // claude-haiku: $1/M input, $5/M output. 1000 in + 500 out = 0.001 + 0.0025 = 0.0035
    const cost = estimatePromptCostUsd("claude-haiku-4-5-20251001", 1000, 500);
    expect(cost).toBeCloseTo(0.0035, 6);
  });

  it("estimatePromptCostUsd switches Haiku 5.5 to long-context rates above 100K input tokens", () => {
    expect(estimatePromptCostUsd("claude-haiku-5-5", 99_999, 1_000)).toBeCloseTo(
      (99_999 * 0.1 + 1_000 * 0.5) / 1_000_000,
      10,
    );
    expect(estimatePromptCostUsd("claude-haiku-5-5", 100_000, 1_000)).toBeCloseTo(
      (100_000 * 0.1 + 1_000 * 0.5) / 1_000_000,
      10,
    );
    expect(estimatePromptCostUsd("claude-haiku-5-5", 100_001, 1_000)).toBeCloseTo(
      (100_001 * 0.5 + 1_000 * 2.5) / 1_000_000,
      10,
    );
    expect(estimatePromptCostUsd("claude-haiku-5-5", 150_000, 4_000)).toBeCloseTo(
      (150_000 * 0.5 + 4_000 * 2.5) / 1_000_000,
      10,
    );
  });

  it("formats per-1M rates and token thresholds cleanly", () => {
    expect(formatUsdPer1M(0.1)).toBe("$0.10");
    expect(formatUsdPer1M(0.5)).toBe("$0.50");
    expect(formatUsdPer1M(2.5)).toBe("$2.50");
    expect(formatUsdPer1M(0.125)).toBe("$0.125");
    expect(formatTokenThreshold(100_000, "en-US")).toBe("100K");
    expect(formatTokenThreshold(1_000_000, "en-US")).toBe("1M");
    expect(formatTokenThreshold(128_500, "en-US")).toBe("128,500");
  });

  it("estimatePromptCostUsd returns null for unknown models", () => {
    expect(estimatePromptCostUsd("fake", 1000, 1000)).toBeNull();
  });

  it("estimatePromptCostUsd rejects negative / non-finite token counts", () => {
    expect(estimatePromptCostUsd("claude-haiku-4-5", -1, 100)).toBeNull();
    expect(estimatePromptCostUsd("claude-haiku-4-5", 100, Number.NaN)).toBeNull();
    expect(estimatePromptCostUsd("claude-haiku-4-5", Number.POSITIVE_INFINITY, 100)).toBeNull();
  });

  it("formatEstimateLabel formats cost into a short human label", () => {
    expect(formatEstimateLabel(null)).toBe("~?");
    expect(formatEstimateLabel(0.001)).toBe("<$0.01");
    expect(formatEstimateLabel(0.042)).toBe("~$0.04");
    expect(formatEstimateLabel(1.234)).toBe("~$1.23");
  });

  it("matches rust/crates/janusly-core/src/ai.rs MODEL_PRICES without drift", () => {
    const aiSource = readFileSync(
      resolve(__dirname, "../../../rust/crates/janusly-core/src/ai.rs"),
      "utf8",
    );
    const blockMatch = aiSource.match(
      /static MODEL_PRICES:[\s\S]*?HashMap::from\(\[([\s\S]*?)\]\)\s*\}\);/,
    );
    expect(blockMatch).not.toBeNull();
    const block = blockMatch![1];

    const baseRe = /anthropic_model_price\(\s*"([^"]+)",\s*([0-9._]+),\s*([0-9._]+),?\s*\)/g;
    const rustPrices: Record<
      string,
      {
        inputUsdPer1M: number;
        outputUsdPer1M: number;
        longContext?: { thresholdTokens: number; inputUsdPer1M: number; outputUsdPer1M: number };
      }
    > = {};
    for (const m of block.matchAll(baseRe)) {
      rustPrices[m[1]] = {
        inputUsdPer1M: Number(m[2].replaceAll("_", "")),
        outputUsdPer1M: Number(m[3].replaceAll("_", "")),
      };
    }

    const longRe =
      /with_long_context\(\s*anthropic_model_price\([^)]+\),\s*"([^"]+)",\s*([0-9_]+),\s*([0-9._]+),\s*([0-9._]+),?\s*\)/g;
    for (const m of block.matchAll(longRe)) {
      const entry = rustPrices[m[1]];
      expect(entry, `missing base entry for ${m[1]}`).toBeDefined();
      entry.longContext = {
        thresholdTokens: Number(m[2].replaceAll("_", "")),
        inputUsdPer1M: Number(m[3].replaceAll("_", "")),
        outputUsdPer1M: Number(m[4].replaceAll("_", "")),
      };
    }

    expect(Object.keys(rustPrices).sort()).toEqual(Object.keys(MODEL_PRICES).sort());
    for (const [model, price] of Object.entries(rustPrices)) {
      expect(MODEL_PRICES[model], `price mismatch for ${model}`).toEqual(price);
    }
  });
});
