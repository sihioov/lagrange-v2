import { useMemo, useState, type FormEvent } from "react";
import { ArrowClockwise, Warning, X } from "@phosphor-icons/react";

import {
  fetchStocks,
  fetchStockBars,
  registerStock,
  stockAction,
} from "../api/client";
import type {
  StockBarsResponse,
  StockCondition,
  StockState,
  StockUniverseEntry,
} from "../api/schemas";
import { CandlestickChart } from "../components/CandlestickChart";
import {
  Badge,
  EmptyState,
  ErrorNotice,
  KeyValue,
  LoadingBlock,
  Panel,
  type BadgeTone,
} from "../components/ui";
import {
  describeError,
  formatDate,
  formatKrw,
  formatNumber,
  formatPercent,
} from "../format";
import { useAsync } from "../hooks/useAsync";
import { conditionLabel, stockStateLabel, t } from "../i18n";
import { Link, useQueryParam, useRouter } from "../router";
import { useLocale } from "../state";

function stateTone(state: StockState): BadgeTone {
  switch (state) {
    case "READY":
      return "success";
    case "FAILED":
      return "danger";
    case "INSUFFICIENT_HISTORY":
      return "warning";
    case "DISABLED":
      return "neutral";
    default:
      return "info";
  }
}

function conditionTone(condition: StockCondition): BadgeTone {
  if (condition === "Bullish") {
    return "success";
  }
  if (condition === "Bearish") {
    return "danger";
  }
  return "neutral";
}

function numericIndicator(
  latest: Record<string, unknown>,
  key: string,
): number | null {
  const value = latest[key];
  if (typeof value === "number" && Number.isFinite(value)) {
    return value;
  }
  if (typeof value === "string" && value.trim().length > 0) {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) {
      return parsed;
    }
  }
  return null;
}

export function StocksPage() {
  const { locale } = useLocale();
  const { navigate } = useRouter();
  const symbolParam = useQueryParam("symbol");
  const selectedSymbol =
    symbolParam && /^\d{6}$/.test(symbolParam) ? symbolParam : null;

  const stocks = useAsync(() => fetchStocks(), []);

  const universe = stocks.data?.universe ?? [];
  const snapshot = stocks.data?.snapshot ?? null;
  const exclusions = stocks.data?.exclusions ?? [];

  const universeById = useMemo(() => {
    const map = new Map<string, StockUniverseEntry>();
    for (const entry of universe) {
      map.set(entry.instrument_id, entry);
    }
    return map;
  }, [universe]);

  const selectedEntry = selectedSymbol
    ? (universeById.get(`${selectedSymbol}.KRX`) ?? null)
    : null;
  const selectedInstrumentId = selectedEntry?.instrument_id ?? (selectedSymbol ? `${selectedSymbol}.KRX` : "");
  const selectedRow =
    snapshot?.rows.find((row) => row.instrument_id === selectedInstrumentId) ?? null;

  const bars = useAsync<StockBarsResponse | null>(() => {
    if (!selectedSymbol) {
      return Promise.resolve(null);
    }
    return fetchStockBars(selectedInstrumentId, 261);
  }, [selectedSymbol, selectedInstrumentId]);

  const [code, setCode] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [registerError, setRegisterError] = useState<unknown>(null);
  const [registerLoading, setRegisterLoading] = useState(false);
  const [actionError, setActionError] = useState<unknown>(null);
  const [actionBusy, setActionBusy] = useState<string | null>(null);

  const rows = useMemo(
    () => [...(snapshot?.rows ?? [])].sort((a, b) => a.rank - b.rank),
    [snapshot],
  );

  const activeCount = universe.filter((entry) => entry.state !== "DISABLED").length;
  const activeLimit = stocks.data?.active_limit ?? 100;

  const selectSymbol = (symbol: string) => {
    navigate(`/stocks?symbol=${symbol}`);
  };

  const handleRegister = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setRegisterError(null);
    if (!/^\d{6}$/.test(code)) {
      setRegisterError(new Error(t(locale, "stocks.invalidCode")));
      return;
    }
    if (displayName.trim().length === 0) {
      setRegisterError(new Error(t(locale, "stocks.invalidName")));
      return;
    }
    setRegisterLoading(true);
    try {
      await registerStock({
        instrument_id: `${code}.KRX`,
        display_name: displayName.trim(),
      });
      setCode("");
      setDisplayName("");
      stocks.reload();
    } catch (caught) {
      setRegisterError(caught);
    } finally {
      setRegisterLoading(false);
    }
  };

  const handleAction = async (
    instrumentId: string,
    action: "retry" | "disable",
  ) => {
    setActionError(null);
    setActionBusy(instrumentId);
    try {
      await stockAction(instrumentId, action);
      stocks.reload();
    } catch (caught) {
      setActionError(caught);
    } finally {
      setActionBusy(null);
    }
  };

  return (
    <div className="page stack-lg">
      <header className="page-header">
        <div>
          <h1>{t(locale, "stocks.title")}</h1>
          <p className="muted">{t(locale, "stocks.subtitle")}</p>
        </div>
      </header>

      <div className="warning-banner warning-banner-persistent" role="note">
        <Warning size={22} weight="bold" aria-hidden="true" />
        <div>
          <strong>{t(locale, "stocks.warningTitle")}</strong>
          <p>{t(locale, "stocks.warningBody")}</p>
          <code className="code-chip">{t(locale, "stocks.warningCapability")}</code>
        </div>
      </div>

      <Panel title={t(locale, "stocks.registerTitle")} subtitle={t(locale, "stocks.limitHint")}>
        <form className="register-form" onSubmit={handleRegister} noValidate>
          <label className="field">
            <span>{t(locale, "stocks.code")}</span>
            <input
              className="input mono"
              inputMode="numeric"
              pattern="\d{6}"
              maxLength={6}
              placeholder={t(locale, "stocks.codePlaceholder")}
              value={code}
              onChange={(event) =>
                setCode(event.target.value.replace(/\D/g, "").slice(0, 6))
              }
              disabled={registerLoading}
            />
          </label>
          <label className="field">
            <span>{t(locale, "stocks.name")}</span>
            <input
              className="input"
              placeholder={t(locale, "stocks.namePlaceholder")}
              value={displayName}
              onChange={(event) => setDisplayName(event.target.value)}
              disabled={registerLoading}
            />
          </label>
          <div className="register-actions">
            <button type="submit" className="btn btn-primary" disabled={registerLoading}>
              {registerLoading
                ? t(locale, "stocks.registering")
                : t(locale, "stocks.registerSubmit")}
            </button>
            <div className="active-count">
              <span className="muted small">{t(locale, "stocks.activeCount")}</span>
              <strong>
                {formatNumber(activeCount)} / {formatNumber(activeLimit)}
              </strong>
            </div>
          </div>
        </form>
        {registerError !== null && (
          <div className="inline-error" role="alert">
            {describeError(locale, registerError)}
          </div>
        )}
      </Panel>

      {actionError !== null && (
        <ErrorNotice message={describeError(locale, actionError)} />
      )}

      {stocks.loading && <LoadingBlock label={t(locale, "common.loading")} />}
      {stocks.error !== null && !stocks.loading && (
        <ErrorNotice
          message={describeError(locale, stocks.error)}
          onRetry={stocks.reload}
          retryLabel={t(locale, "common.retry")}
        />
      )}

      {!stocks.loading && !stocks.error && stocks.data && (
        <>
          <Panel
            title={t(locale, "stocks.universeTitle")}
            actions={
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={stocks.reload}
                disabled={stocks.loading}
              >
                <ArrowClockwise size={14} aria-hidden="true" />
                {t(locale, "common.refresh")}
              </button>
            }
          >
            {universe.length === 0 ? (
              <EmptyState>{t(locale, "stocks.universeEmpty")}</EmptyState>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t(locale, "stocks.colSymbol")}</th>
                      <th>{t(locale, "stocks.colName")}</th>
                      <th>{t(locale, "stocks.colState")}</th>
                      <th className="num">{t(locale, "stocks.colGeneration")}</th>
                      <th>{t(locale, "stocks.colLastObserved")}</th>
                      <th className="num">{t(locale, "stocks.colSessions")}</th>
                      <th>{t(locale, "stocks.colIsolation")}</th>
                      <th>{t(locale, "stocks.colActions")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {universe.map((entry) => {
                      const symbol = entry.instrument_id.split(".")[0] ?? "";
                      const busy = actionBusy === entry.instrument_id;
                      const canRetry =
                        entry.retryable &&
                        entry.state !== "READY" &&
                        entry.state !== "DISABLED";
                      return (
                        <tr key={entry.instrument_id}>
                          <td>
                            <button
                              type="button"
                              className="link-btn mono"
                              onClick={() => selectSymbol(symbol)}
                            >
                              {entry.instrument_id}
                            </button>
                          </td>
                          <td>{entry.display_name}</td>
                          <td>
                            <Badge tone={stateTone(entry.state)}>
                              {stockStateLabel(locale, entry.state)}
                            </Badge>
                          </td>
                          <td className="num">{formatNumber(entry.generation)}</td>
                          <td className="mono">{formatDate(entry.last_observed_date)}</td>
                          <td className="num">{formatNumber(entry.observed_sessions)}</td>
                          <td>
                            {entry.isolated_from_signals ? (
                              <Badge tone="danger" title={t(locale, "stocks.isolatedTitle")}>
                                {t(locale, "stocks.isolated")}
                              </Badge>
                            ) : (
                              <span className="muted">—</span>
                            )}
                            {entry.failure_code && (
                              <div className="mono small muted">{entry.failure_code}</div>
                            )}
                          </td>
                          <td>
                            <div className="row-actions">
                              {canRetry && (
                                <button
                                  type="button"
                                  className="btn btn-secondary btn-sm"
                                  onClick={() => void handleAction(entry.instrument_id, "retry")}
                                  disabled={busy}
                                >
                                  {busy ? t(locale, "stocks.working") : t(locale, "stocks.retry")}
                                </button>
                              )}
                              {entry.state !== "DISABLED" && (
                                <button
                                  type="button"
                                  className="btn btn-ghost btn-sm"
                                  onClick={() => void handleAction(entry.instrument_id, "disable")}
                                  disabled={busy}
                                >
                                  {busy ? t(locale, "stocks.working") : t(locale, "stocks.disable")}
                                </button>
                              )}
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </Panel>

          <div className="stocks-layout">
            <Panel
              title={t(locale, "stocks.rankingTitle")}
              subtitle={
                snapshot
                  ? `${t(locale, "stocks.rankingAsOf")}: ${formatDate(snapshot.as_of)}`
                  : t(locale, "stocks.selectHint")
              }
            >
              {rows.length === 0 ? (
                <EmptyState>{t(locale, "stocks.rankingEmpty")}</EmptyState>
              ) : (
                <>
                  <p className="fine-print">{t(locale, "stocks.selectHint")}</p>
                  <div className="table-wrap">
                    <table className="data-table data-table-clickable">
                      <thead>
                        <tr>
                          <th className="num">{t(locale, "stocks.colRank")}</th>
                          <th>{t(locale, "stocks.colSymbol")}</th>
                          <th>{t(locale, "stocks.colCondition")}</th>
                          <th className="num">{t(locale, "stocks.colReturn20")}</th>
                          <th className="num">{t(locale, "stocks.colReturn60")}</th>
                          <th className="num">{t(locale, "stocks.colReturn120")}</th>
                          <th className="num">{t(locale, "stocks.colVol120")}</th>
                          <th className="num">{t(locale, "stocks.colMdd120")}</th>
                          <th className="num">{t(locale, "stocks.colScore")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {rows.map((row) => {
                          const symbol = row.instrument_id.split(".")[0] ?? "";
                          const isSelected = symbol === selectedSymbol;
                          const entry = universeById.get(row.instrument_id);
                          return (
                            <tr
                              key={row.instrument_id}
                              className={isSelected ? "is-selected" : undefined}
                              onClick={() => selectSymbol(symbol)}
                            >
                              <td className="num">{row.rank}</td>
                              <td>
                                <div className="symbol-cell">
                                  <Link
                                    to={`/stocks?symbol=${symbol}`}
                                    className="mono link-text"
                                    onClick={(event) => event.stopPropagation()}
                                  >
                                    {row.instrument_id}
                                  </Link>
                                  {entry?.display_name && (
                                    <span className="muted small">{entry.display_name}</span>
                                  )}
                                </div>
                              </td>
                              <td>
                                <Badge tone={conditionTone(row.condition)}>
                                  {conditionLabel(locale, row.condition)}
                                </Badge>
                              </td>
                              <td className="num">{formatPercent(row.return_20)}</td>
                              <td className="num">{formatPercent(row.return_60)}</td>
                              <td className="num">{formatPercent(row.return_120)}</td>
                              <td className="num">{formatPercent(row.volatility_120)}</td>
                              <td className="num">{formatPercent(row.max_drawdown_120)}</td>
                              <td className="num strong">{formatNumber(row.score, 3)}</td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                </>
              )}

              {exclusions.length > 0 && (
                <div className="subsection">
                  <h3>{t(locale, "stocks.exclusions")}</h3>
                  <ul className="reason-list">
                    {exclusions.map((exclusion, index) => (
                      <li key={`${exclusion.instrument_id}-${index}`} className="reason-chip">
                        <span className="reason-code mono">{exclusion.instrument_id}</span>
                        <span>{exclusion.reason}</span>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </Panel>

            <Panel
              title={t(locale, "stocks.detailTitle")}
              actions={
                selectedSymbol ? (
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    onClick={() => navigate("/stocks")}
                    aria-label={t(locale, "stocks.close")}
                  >
                    <X size={15} aria-hidden="true" />
                    {t(locale, "stocks.close")}
                  </button>
                ) : undefined
              }
              className="stocks-detail"
            >
              {!selectedSymbol ? (
                <EmptyState>{t(locale, "stocks.detailEmpty")}</EmptyState>
              ) : (
                <div className="stack">
                  <dl className="meta-grid">
                    <KeyValue label={t(locale, "stocks.colSymbol")} mono>
                      {selectedInstrumentId}
                    </KeyValue>
                    <KeyValue label={t(locale, "stocks.colName")}>
                      {selectedEntry?.display_name ?? "—"}
                    </KeyValue>
                    <KeyValue label={t(locale, "stocks.colState")}>
                      {selectedEntry ? (
                        <Badge tone={stateTone(selectedEntry.state)}>
                          {stockStateLabel(locale, selectedEntry.state)}
                        </Badge>
                      ) : (
                        "—"
                      )}
                    </KeyValue>
                    <KeyValue label={t(locale, "stocks.colGeneration")} mono>
                      {selectedEntry ? formatNumber(selectedEntry.generation) : "—"}
                    </KeyValue>
                    <KeyValue label={t(locale, "stocks.colLastObserved")} mono>
                      {formatDate(selectedEntry?.last_observed_date)}
                    </KeyValue>
                    <KeyValue label={t(locale, "stocks.colIsolation")}>
                      {selectedEntry?.isolated_from_signals ? (
                        <Badge tone="danger" title={t(locale, "stocks.isolatedTitle")}>
                          {t(locale, "stocks.isolated")}
                        </Badge>
                      ) : (
                        "—"
                      )}
                    </KeyValue>
                  </dl>

                  {selectedRow && (
                    <div className="kpi-grid">
                      <div className="kpi-card">
                        <div className="kpi-label">{t(locale, "stocks.colCondition")}</div>
                        <div className="kpi-value">
                          <Badge tone={conditionTone(selectedRow.condition)}>
                            {conditionLabel(locale, selectedRow.condition)}
                          </Badge>
                        </div>
                      </div>
                      <div className="kpi-card">
                        <div className="kpi-label">{t(locale, "stocks.colScore")}</div>
                        <div className="kpi-value">{formatNumber(selectedRow.score, 3)}</div>
                      </div>
                      <div className="kpi-card">
                        <div className="kpi-label">{t(locale, "stocks.colRank")}</div>
                        <div className="kpi-value">{formatNumber(selectedRow.rank)}</div>
                      </div>
                    </div>
                  )}

                  <div>
                    <h3>{t(locale, "stocks.chartHint")}</h3>
                    {bars.loading && <LoadingBlock label={t(locale, "stocks.detailLoading")} />}
                    {bars.error !== null && !bars.loading && (
                      <ErrorNotice
                        message={describeError(locale, bars.error)}
                        onRetry={bars.reload}
                        retryLabel={t(locale, "common.retry")}
                      />
                    )}
                    {!bars.loading && !bars.error && bars.data && (
                      <>
                        {bars.data.bars.length === 0 ? (
                          <EmptyState>{t(locale, "stocks.barsEmpty")}</EmptyState>
                        ) : (
                          <CandlestickChart
                            bars={bars.data.bars}
                            emptyLabel={t(locale, "stocks.barsEmpty")}
                            ariaLabel={`${selectedInstrumentId} ${t(locale, "stocks.chartHint")}`}
                          />
                        )}
                        {bars.data.as_of && (
                          <p className="fine-print">
                            {t(locale, "stocks.rankingAsOf")}: {formatDate(bars.data.as_of)}
                          </p>
                        )}
                        {(() => {
                          const latest = bars.data.latest;
                          const ret20 = numericIndicator(latest, "return_20");
                          const ret60 = numericIndicator(latest, "return_60");
                          const ret120 = numericIndicator(latest, "return_120");
                          const vol120 =
                            numericIndicator(latest, "volatility_120") ??
                            numericIndicator(latest, "vol_120");
                          const mdd120 = numericIndicator(latest, "max_drawdown_120");
                          const score = numericIndicator(latest, "score");
                          const lastBar =
                            bars.data.bars[bars.data.bars.length - 1] ?? null;
                          const close =
                            numericIndicator(latest, "close") ?? lastBar?.close ?? null;
                          if (
                            [ret20, ret60, ret120, vol120, mdd120, score, close].every(
                              (value) => value === null,
                            )
                          ) {
                            return null;
                          }
                          return (
                            <div className="subsection">
                              <h3>{t(locale, "stocks.latestIndicators")}</h3>
                              <dl className="meta-grid">
                                {close !== null && (
                                  <KeyValue label={t(locale, "home.colClose")} mono>
                                    {formatKrw(close, locale)}
                                  </KeyValue>
                                )}
                                {ret20 !== null && (
                                  <KeyValue label={t(locale, "stocks.colReturn20")} mono>
                                    {formatPercent(ret20)}
                                  </KeyValue>
                                )}
                                {ret60 !== null && (
                                  <KeyValue label={t(locale, "stocks.colReturn60")} mono>
                                    {formatPercent(ret60)}
                                  </KeyValue>
                                )}
                                {ret120 !== null && (
                                  <KeyValue label={t(locale, "stocks.colReturn120")} mono>
                                    {formatPercent(ret120)}
                                  </KeyValue>
                                )}
                                {vol120 !== null && (
                                  <KeyValue label={t(locale, "stocks.colVol120")} mono>
                                    {formatPercent(vol120)}
                                  </KeyValue>
                                )}
                                {mdd120 !== null && (
                                  <KeyValue label={t(locale, "stocks.colMdd120")} mono>
                                    {formatPercent(mdd120)}
                                  </KeyValue>
                                )}
                                {score !== null && (
                                  <KeyValue label={t(locale, "stocks.colScore")} mono>
                                    {formatNumber(score, 3)}
                                  </KeyValue>
                                )}
                              </dl>
                            </div>
                          );
                        })()}
                      </>
                    )}
                  </div>
                </div>
              )}
            </Panel>
          </div>
        </>
      )}
    </div>
  );
}
