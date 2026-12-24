import { Fragment, type KeyboardEvent } from "react";

import type {
  StrategyComparisonRow,
  StrategyCompareResponse,
} from "../api/schemas";
import {
  formatDate,
  formatKrw,
  formatNumber,
  formatPercent,
} from "../format";
import {
  profileLabel,
  skipReasonLabel,
  strategyFamilyLabel,
  strategyLabel,
  strategyStatusLabel,
  t,
  type Locale,
  type StrategyOptionLike,
} from "../i18n";
import type { SortKey, SortState } from "./compareSorting";
import { statusTone } from "./strategyStatusTone";
import { WalkForwardFoldsTable } from "./WalkForwardFoldsTable";
import { Badge, EmptyState, KeyValue, Panel } from "./ui";

function SortHeader({
  label,
  sortKey,
  sort,
  onSort,
  className,
}: {
  label: string;
  sortKey: SortKey;
  sort: SortState;
  onSort: (key: SortKey) => void;
  className?: string;
}) {
  const active = sort.key === sortKey;
  const arrow = active ? (sort.direction === "asc" ? " ▲" : " ▼") : "";
  return (
    <th
      className={className}
      aria-sort={
        active ? (sort.direction === "asc" ? "ascending" : "descending") : "none"
      }
    >
      <button
        type="button"
        className="sort-button"
        onClick={() => onSort(sortKey)}
      >
        {label}
        {arrow}
      </button>
    </th>
  );
}

export function StrategyCompareResults({
  locale,
  report,
  sortedRows,
  optionById,
  sort,
  onSort,
  expandedId,
  onToggleExpanded,
}: {
  locale: Locale;
  report: StrategyCompareResponse;
  sortedRows: readonly StrategyComparisonRow[];
  optionById: ReadonlyMap<string, StrategyOptionLike>;
  sort: SortState;
  onSort: (key: SortKey) => void;
  expandedId: string | null;
  onToggleExpanded: (row: StrategyComparisonRow) => void;
}) {
  const handleRowKey = (
    event: KeyboardEvent<HTMLTableRowElement>,
    row: StrategyComparisonRow,
  ) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      onToggleExpanded(row);
    }
  };

  return (
    <Panel
      title={t(locale, "compare.commonRange")}
      subtitle={`${formatDate(report.common_start_date)} ~ ${formatDate(report.common_end_date)}`}
    >
      <div className="stack-lg">
        <dl className="meta-grid">
          <KeyValue label={t(locale, "compare.commonRange")} mono>
            {formatDate(report.common_start_date)} ~{" "}
            {formatDate(report.common_end_date)}
          </KeyValue>
          <KeyValue label={t(locale, "compare.benchmark")} mono>
            {report.benchmark_instrument}
          </KeyValue>
          <KeyValue label={t(locale, "home.profileLabel")}>
            {profileLabel(locale, report.profile_id)}
          </KeyValue>
          <KeyValue label={t(locale, "home.initialCapital")}>
            {formatKrw(report.initial_capital_krw, locale)}
          </KeyValue>
        </dl>

        {report.skipped_strategies.length > 0 && (
          <div className="info-banner" role="status">
            <strong>{t(locale, "compare.skipped")}</strong>
            <ul className="plain-list">
              {report.skipped_strategies.map((skipped) => (
                <li key={`${skipped.strategy_id}-${skipped.reason}`}>
                  {strategyLabel(
                    locale,
                    skipped.strategy_id,
                    optionById.get(skipped.strategy_id),
                  )}{" "}
                  — {skipReasonLabel(locale, skipped.reason)} (
                  <span className="mono">{skipped.strategy_id}</span>)
                </li>
              ))}
            </ul>
          </div>
        )}

        <p className="small muted">{t(locale, "compare.wfExpandHint")}</p>

        {sortedRows.length === 0 ? (
          <EmptyState>{t(locale, "compare.foldEmpty")}</EmptyState>
        ) : (
          <div className="table-wrap">
            <table className="data-table data-table-clickable">
              <thead>
                <tr>
                  <SortHeader
                    label={t(locale, "compare.colStrategy")}
                    sortKey="strategy"
                    sort={sort}
                    onSort={onSort}
                  />
                  <SortHeader
                    label={t(locale, "compare.colCagr")}
                    sortKey="cagr"
                    sort={sort}
                    onSort={onSort}
                    className="num"
                  />
                  <SortHeader
                    label={t(locale, "compare.colExcessSharpe")}
                    sortKey="excess_sharpe"
                    sort={sort}
                    onSort={onSort}
                    className="num"
                  />
                  <SortHeader
                    label={t(locale, "compare.colMdd")}
                    sortKey="mdd"
                    sort={sort}
                    onSort={onSort}
                    className="num"
                  />
                  <SortHeader
                    label={t(locale, "compare.colCalmar")}
                    sortKey="calmar"
                    sort={sort}
                    onSort={onSort}
                    className="num"
                  />
                  <SortHeader
                    label={t(locale, "compare.colTurnover")}
                    sortKey="turnover"
                    sort={sort}
                    onSort={onSort}
                    className="num"
                  />
                  <SortHeader
                    label={t(locale, "compare.colCostsTax")}
                    sortKey="costs"
                    sort={sort}
                    onSort={onSort}
                    className="num"
                  />
                  <SortHeader
                    label={t(locale, "compare.colLotDrag")}
                    sortKey="lot_drag"
                    sort={sort}
                    onSort={onSort}
                    className="num"
                  />
                  <SortHeader
                    label={t(locale, "compare.colCapFit")}
                    sortKey="cap_fit"
                    sort={sort}
                    onSort={onSort}
                  />
                  <SortHeader
                    label={t(locale, "compare.colWalkForward")}
                    sortKey="walk_forward"
                    sort={sort}
                    onSort={onSort}
                  />
                </tr>
              </thead>
              <tbody>
                {sortedRows.map((row) => {
                  const option = optionById.get(row.strategy_id);
                  const expanded = expandedId === row.strategy_id;
                  const folds = row.walk_forward?.folds ?? [];
                  const canExpand = folds.length > 0;
                  return (
                    <Fragment key={row.strategy_id}>
                      <tr
                        className={expanded ? "is-selected" : undefined}
                        onClick={() => onToggleExpanded(row)}
                        onKeyDown={(event) => handleRowKey(event, row)}
                        tabIndex={canExpand ? 0 : undefined}
                        aria-expanded={canExpand ? expanded : undefined}
                      >
                        <td>
                          <div>
                            <strong>
                              {strategyLabel(locale, row.strategy_id, option)}
                            </strong>
                            <div className="badge-row">
                              <span className="mono small muted">
                                {row.strategy_id}
                              </span>
                              <Badge tone="neutral">
                                {strategyFamilyLabel(
                                  locale,
                                  row.strategy_family,
                                )}
                              </Badge>
                              <Badge tone={statusTone(row.status)}>
                                {strategyStatusLabel(locale, row.status)}
                              </Badge>
                            </div>
                          </div>
                        </td>
                        <td className="num">
                          {formatPercent(row.full_period.cagr)}
                        </td>
                        <td className="num">
                          {formatNumber(row.full_period.excess_sharpe, 2)}
                        </td>
                        <td className="num">
                          {formatPercent(row.full_period.max_drawdown)}
                        </td>
                        <td className="num">
                          {formatNumber(row.full_period.calmar, 2)}
                        </td>
                        <td className="num">
                          {formatPercent(row.full_period.turnover)}
                        </td>
                        <td className="num">
                          <div>
                            {formatKrw(
                              row.full_period.total_costs +
                                row.full_period.total_tax_paid,
                              locale,
                            )}
                          </div>
                          <div className="small muted">
                            {formatKrw(row.full_period.total_costs, locale)} +{" "}
                            {formatKrw(row.full_period.total_tax_paid, locale)}
                          </div>
                        </td>
                        <td className="num">
                          <div>
                            {formatPercent(
                              row.seed_1m.mean_lot_quantization_l1_drag,
                            )}
                          </div>
                          {row.seed_1m.lot_drag_warning && (
                            <Badge tone="warning">
                              {t(locale, "compare.lotDragWarning")}
                            </Badge>
                          )}
                        </td>
                        <td>
                          <div className="badge-row">
                            <Badge
                              tone={
                                row.seed_1m.cap_500k_compatible
                                  ? "success"
                                  : "neutral"
                              }
                            >
                              {t(
                                locale,
                                row.seed_1m.cap_500k_compatible
                                  ? "compare.cap500kOk"
                                  : "compare.cap500kNo",
                              )}
                            </Badge>
                            <Badge
                              tone={
                                row.seed_1m.cap_750k_compatible
                                  ? "success"
                                  : "neutral"
                              }
                            >
                              {t(
                                locale,
                                row.seed_1m.cap_750k_compatible
                                  ? "compare.cap750kOk"
                                  : "compare.cap750kNo",
                              )}
                            </Badge>
                          </div>
                        </td>
                        <td>
                          {row.walk_forward ? (
                            <Badge
                              tone={
                                row.walk_forward.total_folds > 0 &&
                                row.walk_forward
                                  .positive_excess_sharpe_folds ===
                                  row.walk_forward.total_folds
                                  ? "success"
                                  : "accent"
                              }
                            >
                              {t(locale, "compare.wfFolds", {
                                positive:
                                  row.walk_forward.positive_excess_sharpe_folds,
                                total: row.walk_forward.total_folds,
                              })}
                            </Badge>
                          ) : (
                            <span className="small muted">
                              {t(locale, "compare.wfNone")}
                            </span>
                          )}
                        </td>
                      </tr>
                      {expanded && (
                        <tr className="compare-expand-row">
                          <td colSpan={10}>
                            <WalkForwardFoldsTable
                              locale={locale}
                              strategyName={strategyLabel(
                                locale,
                                row.strategy_id,
                                option,
                              )}
                              folds={folds}
                            />
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </Panel>
  );
}
