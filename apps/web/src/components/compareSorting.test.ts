import { describe, expect, it } from "vitest";

import type { StrategyComparisonRow } from "../api/schemas";
import { compareSortValues, sortComparisonRows, sortValue } from "./compareSorting";

function makeRow({
  strategyId,
  excessSharpe,
  cagr,
}: {
  strategyId: string;
  excessSharpe: number | null;
  cagr: number;
}): StrategyComparisonRow {
  return {
    strategy_id: strategyId,
    strategy_family: "GLOBAL_DAA_ETF",
    status: "SHADOW",
    max_active_positions: 2,
    max_single_weight_ppm: 495_000,
    full_period: {
      cagr,
      sharpe: 1,
      excess_sharpe: excessSharpe,
      max_drawdown: 0.08,
      calmar: 1.1,
      turnover: 0.5,
      total_costs: 10_000,
      total_tax_paid: 20_000,
      mean_lot_quantization_l1_drag: 0.02,
      max_lot_quantization_l1_drag: 0.04,
      halted_sell_rebalance_count: 0,
      unfilled_buy_order_count: 0,
      accounting_conservation_error: 0,
    },
    seed_1m: {
      mean_lot_quantization_l1_drag: 0.02,
      max_lot_quantization_l1_drag: 0.04,
      lot_drag_warning: false,
      cap_500k_compatible: true,
      cap_750k_compatible: true,
    },
    walk_forward: null,
  };
}

describe("compareSortValues", () => {
  it("keeps null last in both ascending and descending order", () => {
    expect(compareSortValues(null, 0.2, "asc", "en")).toBeGreaterThan(0);
    expect(compareSortValues(0.2, null, "asc", "en")).toBeLessThan(0);
    expect(compareSortValues(null, 0.2, "desc", "en")).toBeGreaterThan(0);
    expect(compareSortValues(0.2, null, "desc", "en")).toBeLessThan(0);
    expect(compareSortValues(null, null, "asc", "en")).toBe(0);
  });

  it("orders numbers and strings by direction", () => {
    expect(compareSortValues(0.1, 0.2, "asc", "en")).toBeLessThan(0);
    expect(compareSortValues(0.1, 0.2, "desc", "en")).toBeGreaterThan(0);
    expect(compareSortValues("alpha", "beta", "asc", "en")).toBeLessThan(0);
    expect(compareSortValues("alpha", "beta", "desc", "en")).toBeGreaterThan(0);
  });
});

describe("sortComparisonRows", () => {
  const rows = [
    makeRow({ strategyId: "none", excessSharpe: null, cagr: 0.12 }),
    makeRow({ strategyId: "tie_b", excessSharpe: 0.5, cagr: 0.1 }),
    makeRow({ strategyId: "high", excessSharpe: 0.9, cagr: 0.2 }),
    makeRow({ strategyId: "tie_a", excessSharpe: 0.5, cagr: 0.05 }),
  ];
  const noOptions = new Map<string, never>();

  it("sorts descending with null values last and strategy-id tie-breaks", () => {
    const sorted = sortComparisonRows(
      rows,
      { key: "excess_sharpe", direction: "desc" },
      "en",
      noOptions,
    );
    expect(sorted.map((row) => row.strategy_id)).toEqual([
      "high",
      "tie_a",
      "tie_b",
      "none",
    ]);
  });

  it("sorts ascending with null values still last", () => {
    const sorted = sortComparisonRows(
      rows,
      { key: "excess_sharpe", direction: "asc" },
      "en",
      noOptions,
    );
    expect(sorted.map((row) => row.strategy_id)).toEqual([
      "tie_a",
      "tie_b",
      "high",
      "none",
    ]);
  });

  it("reads metric sort values from the row", () => {
    expect(sortValue(rows[0], "cagr", "en", noOptions)).toBe(0.12);
    expect(sortValue(rows[0], "excess_sharpe", "en", noOptions)).toBeNull();
  });
});
