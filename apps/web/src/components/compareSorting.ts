import type { StrategyComparisonRow } from "../api/schemas";
import {
  strategyLabel,
  type Locale,
  type StrategyOptionLike,
} from "../i18n";

export type SortKey =
  | "strategy"
  | "cagr"
  | "excess_sharpe"
  | "mdd"
  | "calmar"
  | "turnover"
  | "costs"
  | "lot_drag"
  | "cap_fit"
  | "walk_forward";

export type SortDirection = "asc" | "desc";

export interface SortState {
  key: SortKey;
  direction: SortDirection;
}

export function sortValue(
  row: StrategyComparisonRow,
  key: SortKey,
  locale: Locale,
  optionById: ReadonlyMap<string, StrategyOptionLike>,
): number | string | null {
  switch (key) {
    case "strategy":
      return strategyLabel(
        locale,
        row.strategy_id,
        optionById.get(row.strategy_id),
      );
    case "cagr":
      return row.full_period.cagr;
    case "excess_sharpe":
      return row.full_period.excess_sharpe;
    case "mdd":
      return row.full_period.max_drawdown;
    case "calmar":
      return row.full_period.calmar;
    case "turnover":
      return row.full_period.turnover;
    case "costs":
      return row.full_period.total_costs + row.full_period.total_tax_paid;
    case "lot_drag":
      return row.seed_1m.mean_lot_quantization_l1_drag;
    case "cap_fit":
      return (
        (row.seed_1m.cap_500k_compatible ? 1 : 0) +
        (row.seed_1m.cap_750k_compatible ? 1 : 0)
      );
    case "walk_forward":
      return row.walk_forward && row.walk_forward.total_folds > 0
        ? row.walk_forward.positive_excess_sharpe_folds /
            row.walk_forward.total_folds
        : null;
    default: {
      const exhaustive: never = key;
      return exhaustive;
    }
  }
}

export function compareSortValues(
  left: number | string | null,
  right: number | string | null,
  direction: SortDirection,
  locale: Locale,
): number {
  if (left === null && right === null) {
    return 0;
  }
  if (left === null) {
    return 1;
  }
  if (right === null) {
    return -1;
  }
  let result: number;
  if (typeof left === "number" && typeof right === "number") {
    result = left - right;
  } else {
    result = String(left).localeCompare(
      String(right),
      locale === "ko" ? "ko" : "en",
    );
  }
  return direction === "asc" ? result : -result;
}

export function sortComparisonRows(
  rows: readonly StrategyComparisonRow[],
  sort: SortState,
  locale: Locale,
  optionById: ReadonlyMap<string, StrategyOptionLike>,
): StrategyComparisonRow[] {
  return [...rows].sort((left, right) => {
    const comparison = compareSortValues(
      sortValue(left, sort.key, locale, optionById),
      sortValue(right, sort.key, locale, optionById),
      sort.direction,
      locale,
    );
    if (comparison !== 0) {
      return comparison;
    }
    return left.strategy_id.localeCompare(right.strategy_id);
  });
}
