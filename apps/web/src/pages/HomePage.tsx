import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import { Warning } from "@phosphor-icons/react";

import {
  fetchOpsStatus,
  fetchRecommendation,
  fetchStrategies,
  fetchVtsState,
  runSimulation as runSimulationApi,
} from "../api/client";
import type {
  Etf11Target,
  ProfileId,
  SimulationRequest,
  SimulationResponse,
} from "../api/schemas";
import { EquityCurveChart } from "../components/EquityCurveChart";
import { FreshnessStrip } from "../components/FreshnessStrip";
import { StrategyComparePanel } from "../components/StrategyComparePanel";
import {
  Badge,
  EmptyState,
  ErrorNotice,
  KpiCard,
  LoadingBlock,
  Panel,
  Tabs,
} from "../components/ui";
import {
  describeError,
  formatDate,
  formatKrw,
  formatNumber,
  formatPercent,
  formatPpm,
  LOT_DRAG_WARNING_THRESHOLD,
  shortHash,
} from "../format";
import { useAsync } from "../hooks/useAsync";
import {
  FALLBACK_STRATEGY_OPTIONS,
  PROFILES,
  type Locale,
  type StrategyOptionLike,
  groupStrategiesByFamily,
  profileLabel,
  reasonCodeText,
  reasonText,
  strategyDescription,
  strategyFamilyLabel,
  strategyLabel,
  strategyStatusLabel,
  t,
} from "../i18n";
import { useLocale } from "../state";

type HomeTab = "recommendations" | "simulations" | "compare";

function StrategySelectOptions({
  options,
  locale,
}: {
  options: readonly StrategyOptionLike[];
  locale: Locale;
}) {
  const groups = groupStrategiesByFamily(options);
  return (
    <>
      {groups.map(({ family, options: items }) => (
        <optgroup key={family} label={strategyFamilyLabel(locale, family)}>
          {items.map((item) => (
            <option key={item.strategy_id} value={item.strategy_id}>
              {strategyLabel(locale, item.strategy_id, item)}
              {item.status
                ? ` · ${strategyStatusLabel(locale, item.status)}`
                : ""}
            </option>
          ))}
        </optgroup>
      ))}
    </>
  );
}

function TargetReasons({
  target,
  locale,
}: {
  target: Etf11Target;
  locale: "ko" | "en";
}) {
  const covered = new Set(target.reasons.map((reason) => reason.code));
  const extra = target.reason_codes.filter((code) => !covered.has(code));
  if (target.reasons.length === 0 && extra.length === 0) {
    return <span className="muted">—</span>;
  }
  return (
    <ul className="reason-list">
      {target.reasons.map((reason, index) => (
        <li key={`${reason.code}-${index}`} className="reason-chip">
          <span className="reason-code mono">{reason.code}</span>
          <span>{reasonText(locale, reason)}</span>
        </li>
      ))}
      {extra.map((code) => (
        <li key={code} className="reason-chip">
          <span className="reason-code mono">{code}</span>
          <span>{reasonCodeText(locale, code)}</span>
        </li>
      ))}
    </ul>
  );
}

export function HomePage() {
  const { locale } = useLocale();
  const [strategy, setStrategy] = useState("buy_and_hold");
  const [tab, setTab] = useState<HomeTab>("recommendations");
  const [asOf, setAsOf] = useState("");

  const ops = useAsync(() => fetchOpsStatus(), []);
  const vtsState = useAsync(() => fetchVtsState(), []);
  const strategies = useAsync(() => fetchStrategies(), []);
  const strategyOptions =
    strategies.data && strategies.data.length > 0
      ? strategies.data
      : FALLBACK_STRATEGY_OPTIONS;
  const selectedStrategy = strategyOptions.find(
    (item) => item.strategy_id === strategy,
  );
  const recommendation = useAsync(
    () => fetchRecommendation(strategy, asOf || undefined),
    [strategy, asOf],
  );

  const [profileId, setProfileId] = useState<ProfileId>("isa_15bp_buf200");
  const [initialCapital, setInitialCapital] = useState("10000000");
  const [monthlyInflow, setMonthlyInflow] = useState("0");
  const [startDate, setStartDate] = useState("");
  const [endDate, setEndDate] = useState("");
  const [simulation, setSimulation] = useState<SimulationResponse | null>(null);
  const [simError, setSimError] = useState<unknown>(null);
  const [simLoading, setSimLoading] = useState(false);
  const [simAttempted, setSimAttempted] = useState(false);

  const handleStrategyChange = (next: string) => {
    setStrategy(next);
    setAsOf("");
    setSimulation(null);
    setSimError(null);
    setSimAttempted(false);
  };

  const executeSimulation = useCallback(async () => {
    setSimLoading(true);
    setSimError(null);
    setSimAttempted(true);
    try {
      const capital = Number(initialCapital);
      const inflow = Number(monthlyInflow || "0");
      if (!Number.isFinite(capital) || !Number.isInteger(capital) || capital <= 0) {
        throw new Error(t(locale, "home.invalidCapital"));
      }
      if (!Number.isFinite(inflow) || !Number.isInteger(inflow) || inflow < 0) {
        throw new Error(t(locale, "home.invalidInflow"));
      }
      if (startDate && endDate && startDate > endDate) {
        throw new Error(t(locale, "home.invalidDateRange"));
      }
      const request: SimulationRequest = {
        strategy_id: strategy,
        profile_id: profileId,
        initial_capital_krw: capital,
        monthly_inflow_krw: inflow,
      };
      if (startDate) {
        request.start_date = startDate;
      }
      if (endDate) {
        request.end_date = endDate;
      }
      const result = await runSimulationApi(request);
      setSimulation(result);
    } catch (caught) {
      setSimError(caught);
      setSimulation(null);
    } finally {
      setSimLoading(false);
    }
  }, [endDate, initialCapital, locale, monthlyInflow, profileId, startDate, strategy]);

  useEffect(() => {
    if (tab === "simulations" && !simAttempted && !simLoading) {
      void executeSimulation();
    }
  }, [executeSimulation, simAttempted, simLoading, tab]);

  const handleSimulationSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    void executeSimulation();
  };

  const sortedTargets = useMemo(() => {
    const targets = recommendation.data?.targets ?? [];
    return [...targets].sort((a, b) => {
      if (b.weight_ppm !== a.weight_ppm) {
        return b.weight_ppm - a.weight_ppm;
      }
      return a.instrument_id.localeCompare(b.instrument_id);
    });
  }, [recommendation.data]);

  const equityData = useMemo(
    () =>
      (simulation?.daily_nav ?? []).map((point) => ({
        date: point.date,
        nav: point.nav,
      })),
    [simulation],
  );

  const rebalances = useMemo(
    () => [...(simulation?.rebalances ?? [])].reverse(),
    [simulation],
  );

  const drag = simulation?.metrics.mean_lot_quantization_l1_drag ?? 0;
  const dragWarning = drag > LOT_DRAG_WARNING_THRESHOLD;

  const availableDates = recommendation.data?.available_dates ?? [];
  const selectedAsOf = asOf || recommendation.data?.as_of || "";

  return (
    <div className="page stack-lg">
      <header className="page-header">
        <div>
          <h1>{t(locale, "home.title")}</h1>
          <p className="muted">{t(locale, "home.subtitle")}</p>
        </div>
      </header>

      <FreshnessStrip
        ops={ops.data}
        loading={ops.loading}
        error={ops.error ? describeError(locale, ops.error) : null}
        onRefresh={ops.reload}
        vtsKillSwitch={vtsState.data?.control?.kill_switch ?? null}
      />

      <Panel className="strategy-panel">
        <div className="strategy-row">
          <label className="field field-inline">
            <span>{t(locale, "home.strategyLabel")}</span>
            <select
              className="select"
              value={strategy}
              onChange={(event) => {
                const next = event.target.value;
                if (next) {
                  handleStrategyChange(next);
                }
              }}
            >
              <StrategySelectOptions options={strategyOptions} locale={locale} />
            </select>
          </label>
          <div className="strategy-meta">
            <p className="strategy-description">
              {strategyDescription(locale, strategy)}
            </p>
            <div className="badge-row">
              {selectedStrategy?.strategy_family && (
                <Badge tone="neutral">
                  {strategyFamilyLabel(
                    locale,
                    selectedStrategy.strategy_family,
                  )}
                </Badge>
              )}
              {selectedStrategy?.status && (
                <Badge tone="accent">
                  {strategyStatusLabel(locale, selectedStrategy.status)}
                </Badge>
              )}
              <Badge tone="accent">{t(locale, "home.priceOnlyBadge")}</Badge>
            </div>
          </div>
        </div>
      </Panel>

      {strategies.error !== null && !strategies.loading && (
        <ErrorNotice
          message={describeError(locale, strategies.error)}
          onRetry={strategies.reload}
          retryLabel={t(locale, "common.retry")}
        />
      )}

      <div className="tabs-row">
        <Tabs<HomeTab>
          ariaLabel={t(locale, "home.title")}
          active={tab}
          onChange={setTab}
          items={[
            { id: "recommendations", label: t(locale, "home.tab.recommendations") },
            { id: "simulations", label: t(locale, "home.tab.simulations") },
            { id: "compare", label: t(locale, "home.tab.compare") },
          ]}
        />
      </div>

      {tab === "recommendations" && (
        <div className="stack-lg">
          <Panel
            title={t(locale, "home.targetsTitle")}
            actions={
              <label className="field field-inline field-compact">
                <span>{t(locale, "home.asOf")}</span>
                <select
                  className="select"
                  value={asOf}
                  onChange={(event) => setAsOf(event.target.value)}
                  disabled={recommendation.loading}
                >
                  <option value="">{t(locale, "home.latest")}</option>
                  {availableDates.map((date) => (
                    <option key={date} value={date}>
                      {date}
                    </option>
                  ))}
                </select>
              </label>
            }
          >
            {recommendation.loading && (
              <LoadingBlock label={t(locale, "home.loadingRecommendation")} />
            )}
            {recommendation.error !== null && !recommendation.loading && (
              <ErrorNotice
                message={describeError(locale, recommendation.error)}
                onRetry={recommendation.reload}
                retryLabel={t(locale, "common.retry")}
              />
            )}
            {!recommendation.loading && !recommendation.error && recommendation.data && (
              <div className="stack-lg">
                <dl className="meta-grid">
                  <div className="kv-item">
                    <dt>{t(locale, "home.dataDate")}</dt>
                    <dd className="mono">{formatDate(recommendation.data.as_of)}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t(locale, "home.publication")}</dt>
                    <dd className="mono">{recommendation.data.publication_id ?? "—"}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t(locale, "home.strategyVersion")}</dt>
                    <dd className="mono">{recommendation.data.strategy_version ?? "—"}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t(locale, "home.snapshotHash")}</dt>
                    <dd className="mono" title={recommendation.data.target_snapshot_sha256 ?? undefined}>
                      {shortHash(recommendation.data.target_snapshot_sha256)}
                    </dd>
                  </div>
                </dl>

                <div className="kpi-grid">
                  <KpiCard
                    label={t(locale, "home.cashResidue")}
                    value={formatPpm(recommendation.data.cash_weight_ppm)}
                    hint={t(locale, "home.cashResidueHint")}
                  />
                  <KpiCard
                    label={t(locale, "home.targets")}
                    value={formatNumber(recommendation.data.targets.length)}
                  />
                  <KpiCard
                    label={t(locale, "home.availableDates")}
                    value={formatNumber(availableDates.length)}
                    hint={selectedAsOf ? formatDate(selectedAsOf) : undefined}
                  />
                </div>

                {sortedTargets.length === 0 ? (
                  <EmptyState>{t(locale, "home.noTargets")}</EmptyState>
                ) : (
                  <div className="table-wrap">
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>{t(locale, "home.colSymbol")}</th>
                          <th className="num">{t(locale, "home.colWeight")}</th>
                          <th className="num">{t(locale, "home.colClose")}</th>
                          <th>{t(locale, "home.colReasons")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {sortedTargets.map((target) => (
                          <tr key={target.instrument_id}>
                            <td>
                              <div className="symbol-cell">
                                <span className="mono symbol-code">{target.instrument_id}</span>
                                {target.display_name && (
                                  <span className="muted small">{target.display_name}</span>
                                )}
                              </div>
                            </td>
                            <td className="num strong">{formatPpm(target.weight_ppm)}</td>
                            <td className="num">
                              {target.close_krw != null
                                ? formatKrw(target.close_krw, locale)
                                : "—"}
                            </td>
                            <td>
                              <TargetReasons target={target} locale={locale} />
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}

                {recommendation.data.portfolio_reasons.length > 0 && (
                  <div className="subsection">
                    <h3>{t(locale, "home.portfolioReasons")}</h3>
                    <ul className="reason-list">
                      {recommendation.data.portfolio_reasons.map((reason, index) => (
                        <li key={`${reason.code}-${index}`} className="reason-chip">
                          <span className="reason-code mono">{reason.code}</span>
                          <span>{reasonText(locale, reason)}</span>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>
            )}
          </Panel>
        </div>
      )}

      {tab === "simulations" && (
        <div className="stack-lg">
          <Panel
            title={t(locale, "home.simulationForm")}
            subtitle={t(locale, "home.simulationHint")}
          >
            <form className="form-grid" onSubmit={handleSimulationSubmit}>
              <label className="field">
                <span>{t(locale, "strategy.label")}</span>
                <select
                  className="select"
                  value={strategy}
                  onChange={(event) => {
                    const next = event.target.value;
                    if (next) {
                      handleStrategyChange(next);
                    }
                  }}
                >
                  <StrategySelectOptions
                    options={strategyOptions}
                    locale={locale}
                  />
                </select>
              </label>
              <label className="field">
                <span>{t(locale, "home.profileLabel")}</span>
                <select
                  className="select"
                  value={profileId}
                  onChange={(event) => {
                    const next = PROFILES.find((item) => item === event.target.value);
                    if (next) {
                      setProfileId(next);
                    }
                  }}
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
                  disabled={simLoading}
                />
              </label>
              <label className="field">
                <span>{t(locale, "home.monthlyInflow")}</span>
                <input
                  className="input"
                  type="number"
                  min={0}
                  step={1}
                  value={monthlyInflow}
                  onChange={(event) => setMonthlyInflow(event.target.value)}
                  disabled={simLoading}
                />
              </label>
              <label className="field">
                <span>{t(locale, "home.startDate")}</span>
                <input
                  className="input"
                  type="date"
                  value={startDate}
                  onChange={(event) => setStartDate(event.target.value)}
                  disabled={simLoading}
                />
              </label>
              <label className="field">
                <span>{t(locale, "home.endDate")}</span>
                <input
                  className="input"
                  type="date"
                  value={endDate}
                  onChange={(event) => setEndDate(event.target.value)}
                  disabled={simLoading}
                />
                <small className="field-hint">{t(locale, "home.dateRangeHint")}</small>
              </label>
              <div className="form-actions">
                <button type="submit" className="btn btn-primary" disabled={simLoading}>
                  {simLoading
                    ? t(locale, "home.runningSimulation")
                    : t(locale, "home.runSimulation")}
                </button>
              </div>
            </form>
          </Panel>

          {simLoading && <LoadingBlock label={t(locale, "home.loadingSimulation")} />}
          {simError !== null && !simLoading && (
            <ErrorNotice
              message={describeError(locale, simError)}
              onRetry={() => void executeSimulation()}
              retryLabel={t(locale, "common.retry")}
            />
          )}

          {!simLoading && simError === null && !simulation && (
            <EmptyState>{t(locale, "home.runSimulationPrompt")}</EmptyState>
          )}

          {!simLoading && simulation && (
            <div className="stack-lg">
              {dragWarning && (
                <div className="warning-banner" role="status">
                  <Warning size={20} weight="bold" aria-hidden="true" />
                  <div>
                    <strong>{t(locale, "home.lotDragWarning")}</strong>
                    <p>{t(locale, "home.lotDragWarningHint")}</p>
                  </div>
                </div>
              )}

              <div className="kpi-grid">
                <KpiCard
                  label={t(locale, "home.kpi.cagr")}
                  value={formatPercent(simulation.metrics.cagr)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.sharpe")}
                  value={formatNumber(simulation.metrics.sharpe, 2)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.mdd")}
                  value={formatPercent(simulation.metrics.max_drawdown)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.totalCosts")}
                  value={formatKrw(simulation.metrics.total_costs, locale)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.taxPaid")}
                  value={formatKrw(simulation.metrics.total_tax_paid, locale)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.lotDrag")}
                  value={formatPercent(simulation.metrics.mean_lot_quantization_l1_drag)}
                  tone={dragWarning ? "warning" : undefined}
                  hint={
                    dragWarning ? (
                      <Badge tone="warning">{t(locale, "home.lotDragWarning")}</Badge>
                    ) : undefined
                  }
                />
                <KpiCard
                  label={t(locale, "home.kpi.endingNav")}
                  value={formatKrw(simulation.metrics.ending_nav, locale)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.contributions")}
                  value={formatKrw(simulation.metrics.total_contributions, locale)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.volatility")}
                  value={formatPercent(simulation.metrics.annualized_volatility)}
                />
                <KpiCard
                  label={t(locale, "home.kpi.haltedSells")}
                  value={formatNumber(simulation.metrics.halted_sell_rebalance_count)}
                />
              </div>

              <Panel title={t(locale, "home.equityCurve")}>
                <EquityCurveChart
                  data={equityData}
                  emptyLabel={t(locale, "home.equityCurveEmpty")}
                  ariaLabel={t(locale, "home.equityCurve")}
                />
              </Panel>

              <Panel title={t(locale, "home.rebalances")}>
                {rebalances.length === 0 ? (
                  <EmptyState>{t(locale, "home.rebalancesEmpty")}</EmptyState>
                ) : (
                  <div className="table-wrap">
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>{t(locale, "home.rebalDate")}</th>
                          <th className="num">{t(locale, "home.rebalNav")}</th>
                          <th className="num">{t(locale, "home.rebalCosts")}</th>
                          <th className="num">{t(locale, "home.rebalTax")}</th>
                          <th className="num">{t(locale, "home.rebalDrag")}</th>
                          <th>{t(locale, "home.rebalHalted")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {rebalances.slice(0, 60).map((rebalance, index) => (
                          <tr key={`${rebalance.execution_date ?? rebalance.signal_date ?? "row"}-${index}`}>
                            <td className="mono">
                              {formatDate(rebalance.execution_date ?? rebalance.signal_date)}
                            </td>
                            <td className="num">
                              {rebalance.pretrade_nav != null
                                ? formatKrw(rebalance.pretrade_nav, locale)
                                : "—"}
                            </td>
                            <td className="num">
                              {rebalance.total_costs != null
                                ? formatKrw(rebalance.total_costs, locale)
                                : "—"}
                            </td>
                            <td className="num">
                              {rebalance.total_tax_paid != null
                                ? formatKrw(rebalance.total_tax_paid, locale)
                                : "—"}
                            </td>
                            <td className="num">
                              {rebalance.lot_quantization_l1_drag != null
                                ? formatPercent(rebalance.lot_quantization_l1_drag)
                                : "—"}
                            </td>
                            <td>
                              {rebalance.buy_phase_halted || rebalance.sell_phase_incomplete ? (
                                <Badge tone="warning">{t(locale, "common.yes")}</Badge>
                              ) : (
                                <Badge tone="neutral">{t(locale, "common.no")}</Badge>
                              )}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </Panel>
            </div>
          )}
        </div>
      )}

      {tab === "compare" && (
        <StrategyComparePanel
          strategies={strategies.data ?? []}
          strategiesError={strategies.error}
          onRetryStrategies={strategies.reload}
        />
      )}
    </div>
  );
}
