import {
  Fragment,
  useEffect,
  useMemo,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";

import { compareStrategies } from "../api/client";
import type {
  ProfileId,
  StrategyCompareRequest,
  StrategyCompareResponse,
  StrategyComparisonRow,
  StrategyDefinition,
  StrategyFamily,
} from "../api/schemas";
import {
  describeError,
  formatDate,
  formatKrw,
  formatNumber,
  formatPercent,
} from "../format";
import {
  FALLBACK_STRATEGY_OPTIONS,
  PROFILES,
  type Locale,
  type StrategyOptionLike,
  profileLabel,
  skipReasonLabel,
  strategyFamilyLabel,
  strategyLabel,
  strategyStatusLabel,
  t,
} from "../i18n";
import { useLocale } from "../state";
import {
  Badge,
  EmptyState,
  ErrorNotice,
  KeyValue,
  LoadingBlock,
  Panel,
  type BadgeTone,
} from "./ui";

const MAX_COMPARE_STRATEGIES = 12;
const FAMILY_ORDER: readonly StrategyFamily[] = [
  "ETF11_BASELINE",
  "GLOBAL_DAA_ETF",
  "FUNDAMENTAL_FACTOR",
  "AI_SIGNAL",
];

type SortKey =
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

type SortDirection = "asc" | "desc";

interface SortState {
  key: SortKey;
  direction: SortDirection;
}

function statusTone(status: string): BadgeTone {
  switch (status) {
    case "VTS_ELIGIBLE":
    case "LIVE_ELIGIBLE":
      return "success";
    case "SHADOW":
      return "accent";
    case "RESEARCH":
      return "info";
    case "DEPRECATED":
      return "neutral";
    default:
      return "neutral";
  }
}

function sortValue(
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

function compareSortValues(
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

export function StrategyComparePanel({
  strategies,
}: {
  strategies: readonly StrategyDefinition[];
}) {
  const { locale } = useLocale();
  const options: readonly StrategyOptionLike[] = useMemo(
    () =>
      strategies.length > 0 ? strategies : FALLBACK_STRATEGY_OPTIONS,
    [strategies],
  );
  const optionById = useMemo(
    () => new Map(options.map((item) => [item.strategy_id, item])),
    [options],
  );
  const familyGroups = useMemo(() => {
    const grouped = new Map<string, StrategyOptionLike[]>();
    for (const option of options) {
      const family = option.strategy_family ?? "ETF11_BASELINE";
      const group = grouped.get(family);
      if (group) {
        group.push(option);
      } else {
        grouped.set(family, [option]);
      }
    }
    const ordered: Array<[string, StrategyOptionLike[]]> = [];
    for (const family of FAMILY_ORDER) {
      const group = grouped.get(family);
      if (group && group.length > 0) {
        ordered.push([family, group]);
        grouped.delete(family);
      }
    }
    for (const entry of grouped.entries()) {
      ordered.push(entry);
    }
    return ordered;
  }, [options]);

  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [profileId, setProfileId] = useState<ProfileId>("isa_15bp_buf200");
  const [initialCapital, setInitialCapital] = useState("10000000");
  const [startDate, setStartDate] = useState("");
  const [endDate, setEndDate] = useState("");
  const [includeWalkForward, setIncludeWalkForward] = useState(true);
  const [report, setReport] = useState<StrategyCompareResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [sort, setSort] = useState<SortState>({
    key: "cagr",
    direction: "desc",
  });

  useEffect(() => {
    if (strategies.length === 0) {
      return;
    }
    setSelectedIds((current) => {
      if (current.length > 0) {
        return current;
      }
      return strategies
        .filter((item) => item.engine_kind === "RUST_BUILTIN")
        .slice(0, MAX_COMPARE_STRATEGIES)
        .map((item) => item.strategy_id);
    });
  }, [strategies]);

  const toggleStrategy = (strategyId: string, checked: boolean) => {
    setSelectedIds((current) => {
      if (!checked) {
        return current.filter((item) => item !== strategyId);
      }
      if (
        current.includes(strategyId) ||
        current.length >= MAX_COMPARE_STRATEGIES
      ) {
        return current;
      }
      return [...current, strategyId];
    });
  };

  const runComparison = async () => {
    setError(null);
    if (selectedIds.length === 0) {
      setError(new Error(t(locale, "compare.selectRequired")));
      return;
    }
    const capital = Number(initialCapital);
    if (!Number.isInteger(capital) || capital <= 0) {
      setError(new Error(t(locale, "compare.invalidCapital")));
      return;
    }
    if (startDate && endDate && startDate > endDate) {
      setError(new Error(t(locale, "compare.invalidDateRange")));
      return;
    }
    const request: StrategyCompareRequest = {
      strategy_ids: selectedIds,
      profile_id: profileId,
      initial_capital_krw: capital,
      include_walk_forward: includeWalkForward,
    };
    if (startDate) {
      request.start_date = startDate;
    }
    if (endDate) {
      request.end_date = endDate;
    }
    setLoading(true);
    try {
      const result = await compareStrategies(request);
      setReport(result);
      setExpandedId(null);
    } catch (caught) {
      setReport(null);
      setError(caught);
    } finally {
      setLoading(false);
    }
  };

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    void runComparison();
  };

  const handleSort = (key: SortKey) => {
    setSort((current) => {
      if (current.key === key) {
        return {
          key,
          direction: current.direction === "asc" ? "desc" : "asc",
        };
      }
      return { key, direction: key === "strategy" ? "asc" : "desc" };
    });
  };

  const sortedRows = useMemo(() => {
    const rows = report?.rows ?? [];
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
  }, [locale, optionById, report, sort]);

  const toggleExpanded = (row: StrategyComparisonRow) => {
    if (!row.walk_forward || row.walk_forward.folds.length === 0) {
      return;
    }
    setExpandedId((current) =>
      current === row.strategy_id ? null : row.strategy_id,
    );
  };

  const handleRowKey = (
    event: KeyboardEvent<HTMLTableRowElement>,
    row: StrategyComparisonRow,
  ) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      toggleExpanded(row);
    }
  };

  return (
    <div className="stack-lg">
      <Panel
        title={t(locale, "compare.title")}
        subtitle={t(locale, "compare.subtitle")}
      >
        <form className="stack-lg" onSubmit={handleSubmit}>
          <div className="subsection">
            <h3>{t(locale, "compare.selectTitle")}</h3>
            <p className="small muted">{t(locale, "compare.selectHint")}</p>
            <div className="compare-groups">
              {familyGroups.map(([family, items]) => (
                <fieldset key={family} className="compare-group">
                  <legend>{strategyFamilyLabel(locale, family)}</legend>
                  <div className="compare-checkbox-grid">
                    {items.map((item) => {
                      const checked = selectedIds.includes(item.strategy_id);
                      const disabled =
                        !checked &&
                        selectedIds.length >= MAX_COMPARE_STRATEGIES;
                      return (
                        <label
                          key={item.strategy_id}
                          className="compare-checkbox"
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            disabled={disabled}
                            onChange={(event) =>
                              toggleStrategy(
                                item.strategy_id,
                                event.target.checked,
                              )
                            }
                          />
                          <span>
                            {strategyLabel(locale, item.strategy_id, item)}
                          </span>
                          {item.status && (
                            <Badge tone={statusTone(item.status)}>
                              {strategyStatusLabel(locale, item.status)}
                            </Badge>
                          )}
                        </label>
                      );
                    })}
                  </div>
                </fieldset>
              ))}
            </div>
            <div className="badge-row">
              <span className="small muted">
                {t(locale, "compare.selectedCount", {
                  count: selectedIds.length,
                  max: MAX_COMPARE_STRATEGIES,
                })}
              </span>
              {selectedIds.length >= MAX_COMPARE_STRATEGIES && (
                <Badge tone="warning">{t(locale, "compare.maxReached")}</Badge>
              )}
            </div>
          </div>

          <div className="form-grid">
            <label className="field">
              <span>{t(locale, "home.profileLabel")}</span>
              <select
                className="select"
                value={profileId}
                onChange={(event) => {
                  const next = PROFILES.find(
                    (item) => item === event.target.value,
                  );
                  if (next) {
                    setProfileId(next);
                  }
                }}
                disabled={loading}
              >
                {PROFILES.map((item) => (
                  <option key={item} value={item}>
                    {profileLabel(locale, item)}
                  </option>
                ))}
              </select>
            </label>
            <label className="field">
              <span>{t(locale, "home.initialCapital")}</span>
              <input
                className="input"
                type="number"
                min={1}
                step={1}
                value={initialCapital}
                onChange={(event) => setInitialCapital(event.target.value)}
                disabled={loading}
              />
            </label>
            <label className="field">
              <span>{t(locale, "home.startDate")}</span>
              <input
                className="input"
                type="date"
                value={startDate}
                onChange={(event) => setStartDate(event.target.value)}
                disabled={loading}
              />
            </label>
            <label className="field">
              <span>{t(locale, "home.endDate")}</span>
              <input
                className="input"
                type="date"
                value={endDate}
                onChange={(event) => setEndDate(event.target.value)}
                disabled={loading}
              />
            </label>
          </div>

          <label className="compare-checkbox">
            <input
              type="checkbox"
              checked={includeWalkForward}
              onChange={(event) => setIncludeWalkForward(event.target.checked)}
              disabled={loading}
            />
            <span>{t(locale, "compare.includeWalkForward")}</span>
          </label>

          <div className="form-actions">
            <button type="submit" className="btn btn-primary" disabled={loading}>
              {loading
                ? t(locale, "compare.running")
                : t(locale, "compare.run")}
            </button>
          </div>
        </form>
      </Panel>

      {loading && <LoadingBlock label={t(locale, "compare.loading")} />}
      {error !== null && !loading && (
        <ErrorNotice
          message={describeError(locale, error)}
          onRetry={() => void runComparison()}
          retryLabel={t(locale, "common.retry")}
        />
      )}
      {!loading && error === null && !report && (
        <EmptyState>{t(locale, "compare.empty")}</EmptyState>
      )}

      {!loading && report && (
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
                        onSort={handleSort}
                      />
                      <SortHeader
                        label={t(locale, "compare.colCagr")}
                        sortKey="cagr"
                        sort={sort}
                        onSort={handleSort}
                        className="num"
                      />
                      <SortHeader
                        label={t(locale, "compare.colExcessSharpe")}
                        sortKey="excess_sharpe"
                        sort={sort}
                        onSort={handleSort}
                        className="num"
                      />
                      <SortHeader
                        label={t(locale, "compare.colMdd")}
                        sortKey="mdd"
                        sort={sort}
                        onSort={handleSort}
                        className="num"
                      />
                      <SortHeader
                        label={t(locale, "compare.colCalmar")}
                        sortKey="calmar"
                        sort={sort}
                        onSort={handleSort}
                        className="num"
                      />
                      <SortHeader
                        label={t(locale, "compare.colTurnover")}
                        sortKey="turnover"
                        sort={sort}
                        onSort={handleSort}
                        className="num"
                      />
                      <SortHeader
                        label={t(locale, "compare.colCostsTax")}
                        sortKey="costs"
                        sort={sort}
                        onSort={handleSort}
                        className="num"
                      />
                      <SortHeader
                        label={t(locale, "compare.colLotDrag")}
                        sortKey="lot_drag"
                        sort={sort}
                        onSort={handleSort}
                        className="num"
                      />
                      <SortHeader
                        label={t(locale, "compare.colCapFit")}
                        sortKey="cap_fit"
                        sort={sort}
                        onSort={handleSort}
                      />
                      <SortHeader
                        label={t(locale, "compare.colWalkForward")}
                        sortKey="walk_forward"
                        sort={sort}
                        onSort={handleSort}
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
                            onClick={() => toggleExpanded(row)}
                            onKeyDown={(event) => handleRowKey(event, row)}
                            tabIndex={canExpand ? 0 : undefined}
                            aria-expanded={
                              canExpand ? expanded : undefined
                            }
                          >
                            <td>
                              <div>
                                <strong>
                                  {strategyLabel(
                                    locale,
                                    row.strategy_id,
                                    option,
                                  )}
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
                                {formatKrw(row.full_period.total_costs, locale)}{" "}
                                +{" "}
                                {formatKrw(
                                  row.full_period.total_tax_paid,
                                  locale,
                                )}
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
                                      row.walk_forward
                                        .positive_excess_sharpe_folds,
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
                                <div className="compare-folds">
                                  <h4>
                                    {t(locale, "compare.foldTitle", {
                                      strategy: strategyLabel(
                                        locale,
                                        row.strategy_id,
                                        option,
                                      ),
                                    })}
                                  </h4>
                                  {folds.length === 0 ? (
                                    <EmptyState>
                                      {t(locale, "compare.foldEmpty")}
                                    </EmptyState>
                                  ) : (
                                    <div className="table-wrap">
                                      <table className="data-table">
                                        <thead>
                                          <tr>
                                            <th>
                                              {t(locale, "compare.colFold")}
                                            </th>
                                            <th>
                                              {t(
                                                locale,
                                                "compare.colTestStart",
                                              )}
                                            </th>
                                            <th>
                                              {t(locale, "compare.colTestEnd")}
                                            </th>
                                            <th className="num">
                                              {t(locale, "compare.colFoldCagr")}
                                            </th>
                                            <th className="num">
                                              {t(
                                                locale,
                                                "compare.colFoldExcessSharpe",
                                              )}
                                            </th>
                                            <th className="num">
                                              {t(locale, "compare.colFoldMdd")}
                                            </th>
                                            <th className="num">
                                              {t(
                                                locale,
                                                "compare.colFoldTurnover",
                                              )}
                                            </th>
                                            <th className="num">
                                              {t(locale, "compare.colFoldTax")}
                                            </th>
                                            <th className="num">
                                              {t(
                                                locale,
                                                "compare.colFoldLotDrag",
                                              )}
                                            </th>
                                          </tr>
                                        </thead>
                                        <tbody>
                                          {folds.map((fold) => (
                                            <tr key={fold.fold_index}>
                                              <td className="mono">
                                                {fold.fold_index + 1}
                                              </td>
                                              <td className="mono">
                                                {formatDate(
                                                  fold.test_start_date,
                                                )}
                                              </td>
                                              <td className="mono">
                                                {formatDate(fold.test_end_date)}
                                              </td>
                                              <td className="num">
                                                {formatPercent(fold.cagr)}
                                              </td>
                                              <td className="num">
                                                {formatNumber(
                                                  fold.excess_sharpe,
                                                  2,
                                                )}
                                              </td>
                                              <td className="num">
                                                {formatPercent(
                                                  fold.max_drawdown,
                                                )}
                                              </td>
                                              <td className="num">
                                                {formatPercent(fold.turnover)}
                                              </td>
                                              <td className="num">
                                                {formatKrw(
                                                  fold.total_tax_paid,
                                                  locale,
                                                )}
                                              </td>
                                              <td className="num">
                                                {formatPercent(
                                                  fold.mean_lot_quantization_l1_drag,
                                                )}
                                              </td>
                                            </tr>
                                          ))}
                                        </tbody>
                                      </table>
                                    </div>
                                  )}
                                </div>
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
      )}
    </div>
  );
}
