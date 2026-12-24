import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";

import { compareStrategies } from "../api/client";
import {
  MAX_COMPARE_STRATEGIES,
  type ProfileId,
  type StrategyCompareRequest,
  type StrategyCompareResponse,
  type StrategyComparisonRow,
  type StrategyDefinition,
} from "../api/schemas";
import { describeError } from "../format";
import {
  FALLBACK_STRATEGY_OPTIONS,
  PROFILES,
  type Locale,
  type StrategyOptionLike,
  groupStrategiesByFamily,
  profileLabel,
  strategyFamilyLabel,
  strategyLabel,
  strategyStatusLabel,
  t,
} from "../i18n";
import { useLocale } from "../state";
import {
  type SortKey,
  type SortState,
  sortComparisonRows,
} from "./compareSorting";
import { StrategyCompareResults } from "./StrategyCompareResults";
import { statusTone } from "./strategyStatusTone";
import {
  Badge,
  EmptyState,
  ErrorNotice,
  LoadingBlock,
  Panel,
} from "./ui";

export function StrategyComparePanel({
  strategies,
  strategiesError,
  onRetryStrategies,
}: {
  strategies: readonly StrategyDefinition[];
  strategiesError?: unknown;
  onRetryStrategies?: () => void;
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
  const familyGroups = useMemo(
    () => groupStrategiesByFamily(options),
    [options],
  );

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
  const requestSeqRef = useRef(0);
  const [sort, setSort] = useState<SortState>({
    key: "cagr",
    direction: "desc",
  });

  const clearResult = () => {
    setReport(null);
    setExpandedId(null);
    setError(null);
  };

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
    clearResult();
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
    const requestSeq = ++requestSeqRef.current;
    setLoading(true);
    try {
      const result = await compareStrategies(request);
      if (requestSeq !== requestSeqRef.current) {
        return;
      }
      setReport(result);
      setExpandedId(null);
    } catch (caught) {
      if (requestSeq !== requestSeqRef.current) {
        return;
      }
      setReport(null);
      setError(caught);
    } finally {
      if (requestSeq === requestSeqRef.current) {
        setLoading(false);
      }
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

  const sortedRows = useMemo(
    () =>
      sortComparisonRows(report?.rows ?? [], sort, locale, optionById),
    [locale, optionById, report, sort],
  );

  const toggleExpanded = (row: StrategyComparisonRow) => {
    if (!row.walk_forward || row.walk_forward.folds.length === 0) {
      return;
    }
    setExpandedId((current) =>
      current === row.strategy_id ? null : row.strategy_id,
    );
  };

  return (
    <div className="stack-lg">
      {strategiesError != null && (
        <ErrorNotice
          message={describeError(locale, strategiesError)}
          onRetry={onRetryStrategies}
          retryLabel={t(locale, "common.retry")}
        />
      )}
      <Panel
        title={t(locale, "compare.title")}
        subtitle={t(locale, "compare.subtitle")}
      >
        <form className="stack-lg" onSubmit={handleSubmit}>
          <div className="subsection">
            <h3>{t(locale, "compare.selectTitle")}</h3>
            <p className="small muted">{t(locale, "compare.selectHint")}</p>
            <div className="compare-groups">
              {familyGroups.map(({ family, options: items }) => (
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
                            disabled={loading || disabled}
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
                  if (next && next !== profileId) {
                    clearResult();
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
                onChange={(event) => {
                  clearResult();
                  setInitialCapital(event.target.value);
                }}
                disabled={loading}
              />
            </label>
            <label className="field">
              <span>{t(locale, "home.startDate")}</span>
              <input
                className="input"
                type="date"
                value={startDate}
                onChange={(event) => {
                  clearResult();
                  setStartDate(event.target.value);
                }}
                disabled={loading}
              />
            </label>
            <label className="field">
              <span>{t(locale, "home.endDate")}</span>
              <input
                className="input"
                type="date"
                value={endDate}
                onChange={(event) => {
                  clearResult();
                  setEndDate(event.target.value);
                }}
                disabled={loading}
              />
            </label>
          </div>

          <label className="compare-checkbox">
            <input
              type="checkbox"
              checked={includeWalkForward}
              onChange={(event) => {
                clearResult();
                setIncludeWalkForward(event.target.checked);
              }}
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
        <StrategyCompareResults
          locale={locale}
          report={report}
          sortedRows={sortedRows}
          optionById={optionById}
          sort={sort}
          onSort={handleSort}
          expandedId={expandedId}
          onToggleExpanded={toggleExpanded}
        />
      )}
    </div>
  );
}
