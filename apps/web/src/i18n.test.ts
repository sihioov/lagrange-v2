import { describe, expect, it } from "vitest";

import {
  STRATEGY_FAMILY_ORDER,
  skipReasonSchema,
  skippedStrategySchema,
} from "./api/schemas";
import {
  errorMessage,
  groupStrategiesByFamily,
  skipReasonLabel,
  type StrategyOptionLike,
} from "./i18n";

function option(
  strategyId: string,
  strategyFamily?: StrategyOptionLike["strategy_family"],
): StrategyOptionLike {
  return {
    strategy_id: strategyId,
    display_name_ko: strategyId,
    display_name_en: strategyId,
    ...(strategyFamily ? { strategy_family: strategyFamily } : {}),
  };
}

describe("groupStrategiesByFamily", () => {
  it("orders groups by the canonical family order and preserves option order", () => {
    const groups = groupStrategiesByFamily([
      option("ai_1", "AI_SIGNAL"),
      option("fund_1", "FUNDAMENTAL_FACTOR"),
      option("global_1", "GLOBAL_DAA_ETF"),
      option("baseline_1", "ETF11_BASELINE"),
      option("default_1"),
    ]);

    expect(groups.map((group) => group.family)).toEqual([
      ...STRATEGY_FAMILY_ORDER,
    ]);
    expect(groups.map((group) => group.options.map((item) => item.strategy_id)))
      .toEqual([
        ["baseline_1", "default_1"],
        ["global_1"],
        ["fund_1"],
        ["ai_1"],
      ]);
  });

  it("keeps canonical order for a subset of families", () => {
    const groups = groupStrategiesByFamily([
      option("ai_1", "AI_SIGNAL"),
      option("global_1", "GLOBAL_DAA_ETF"),
    ]);

    expect(groups.map((group) => group.family)).toEqual([
      "GLOBAL_DAA_ETF",
      "AI_SIGNAL",
    ]);
  });
});

describe("skipReasonSchema", () => {
  it("accepts all typed skip reasons", () => {
    for (const reason of [
      "UNKNOWN_STRATEGY",
      "NOT_RUST_BUILTIN",
      "MISSING_CURATED_BARS",
      "INVALID_DEFINITION",
    ]) {
      expect(skipReasonSchema.parse(reason)).toBe(reason);
    }
  });

  it("rejects unknown skip reasons", () => {
    expect(skipReasonSchema.safeParse("SOMETHING_ELSE").success).toBe(false);
  });

  it("parses skipped strategies and labels every reason", () => {
    const skipped = skippedStrategySchema.parse({
      strategy_id: "baa_g4_top2_kr",
      reason: "INVALID_DEFINITION",
    });
    expect(skipped.reason).toBe("INVALID_DEFINITION");
    expect(skipReasonLabel("ko", skipped.reason)).toBe("전략 정의 오류");
    expect(skipReasonLabel("en", skipped.reason)).toBe(
      "Invalid strategy definition",
    );
  });
});

describe("error messages", () => {
  it("provides Korean and English labels for newly typed error codes", () => {
    const unknownKo = errorMessage("ko", "UNKNOWN");
    const unknownEn = errorMessage("en", "UNKNOWN");
    for (const code of [
      "COMPARISON_FAILED",
      "SIMULATION_FAILED",
      "ETF11_DATA_NOT_FOUND",
      "EMPTY_RANGE",
      "INVALID_DATE",
      "INVALID_PROFILE",
      "INVALID_STRATEGY",
      "UNIVERSE_MISMATCH",
      "INVALID_DEFINITION",
    ]) {
      expect(errorMessage("ko", code)).not.toBe(unknownKo);
      expect(errorMessage("en", code)).not.toBe(unknownEn);
    }
  });
});
