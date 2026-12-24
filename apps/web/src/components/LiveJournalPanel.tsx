import { useEffect, useMemo, useState, type FormEvent } from "react";
import { ArrowClockwise, CheckCircle, Warning } from "@phosphor-icons/react";

import {
  fetchJournal,
  fetchRecommendation,
  fetchStrategies,
  planJournal,
  reconcileJournal,
} from "../api/client";
import type {
  JournalEntry,
  ManualFillInput,
  PlannedOrder,
  Reconciliation,
} from "../api/schemas";
import {
  describeError,
  formatDate,
  formatDateTime,
  formatKrw,
  formatNumber,
  formatPercent,
  formatPpm,
  LOT_DRAG_WARNING_THRESHOLD,
} from "../format";
import { useAsync } from "../hooks/useAsync";
import {
  FALLBACK_STRATEGY_OPTIONS,
  type Locale,
  type StrategyOptionLike,
  groupStrategiesByFamily,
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
} from "./ui";

const UNIVERSE = [
  "069500.KRX",
  "102110.KRX",
  "114260.KRX",
  "132030.KRX",
  "133690.KRX",
  "143850.KRX",
  "148070.KRX",
  "153130.KRX",
  "192090.KRX",
  "195930.KRX",
  "229200.KRX",
] as const;

const SYMBOL_DISPLAY_NAMES: Record<string, string> = {
  "069500.KRX": "KODEX 200",
  "102110.KRX": "TIGER 200",
  "114260.KRX": "KODEX 국고채3년",
  "132030.KRX": "KODEX 골드선물(H)",
  "133690.KRX": "TIGER 미국나스닥100",
  "143850.KRX": "TIGER 미국S&P500선물(H)",
  "148070.KRX": "KOSEF 국고채10년",
  "153130.KRX": "KODEX 단기채권",
  "192090.KRX": "TIGER 차이나CSI300",
  "195930.KRX": "TIGER 유로스탁스50(합성 H)",
  "195980.KRX": "PLUS 신흥국MSCI(합성 H)",
  "229200.KRX": "KODEX 코스닥150",
  "261240.KRX": "KODEX 미국달러선물",
  "304660.KRX": "KODEX 미국30년국채울트라선물(H)",
  "305080.KRX": "TIGER 미국채10년선물",
};

interface HoldingInput {
  quantity: string;
  avgCost: string;
}

interface FillFormRow {
  filledQuantity: string;
  avgFillPrice: string;
  actualFee: string;
  actualTax: string;
  sessionOpen: string;
}

function emptyHoldings(): Record<string, HoldingInput> {
  const result: Record<string, HoldingInput> = {};
  for (const symbol of UNIVERSE) {
    result[symbol] = { quantity: "", avgCost: "" };
  }
  return result;
}

function orderKey(order: Pick<PlannedOrder, "instrument_id" | "side">): string {
  return `${order.instrument_id}:${order.side}`;
}

function initialFills(orders: readonly PlannedOrder[]): Record<string, FillFormRow> {
  const result: Record<string, FillFormRow> = {};
  for (const order of orders) {
    result[orderKey(order)] = {
      filledQuantity: String(order.quantity),
      avgFillPrice: String(order.limit_price_krw),
      actualFee: String(order.estimated_fee_krw ?? 0),
      actualTax: String(order.estimated_tax_krw ?? 0),
      sessionOpen: "",
    };
  }
  return result;
}

function sortOrders(orders: readonly PlannedOrder[]): PlannedOrder[] {
  return [...orders].sort((a, b) => {
    if (a.side !== b.side) {
      return a.side === "SELL" ? -1 : 1;
    }
    return a.instrument_id.localeCompare(b.instrument_id);
  });
}

function JournalStrategyOptions({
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

export function LiveJournalPanel() {
  const { locale } = useLocale();
  const history = useAsync(() => fetchJournal(), []);
  const strategies = useAsync(() => fetchStrategies(), []);
  const strategyOptions =
    strategies.data && strategies.data.length > 0
      ? strategies.data
      : FALLBACK_STRATEGY_OPTIONS;

  const [strategy, setStrategy] = useState("buy_and_hold");
  const selectedStrategyDefinition =
    strategies.data?.find((item) => item.strategy_id === strategy) ?? null;
  const recommendation = useAsync(() => fetchRecommendation(strategy), [strategy]);

  const [publicationId, setPublicationId] = useState("");
  const [accountType, setAccountType] = useState<"isa" | "kr_individual">("isa");
  const [cashKrw, setCashKrw] = useState("10000000");
  const [costBps, setCostBps] = useState("15");
  const [limitBufferBps, setLimitBufferBps] = useState("200");
  const [holdings, setHoldings] = useState<Record<string, HoldingInput>>(emptyHoldings);

  const [planError, setPlanError] = useState<unknown>(null);
  const [planLoading, setPlanLoading] = useState(false);
  const [entry, setEntry] = useState<JournalEntry | null>(null);
  const [fills, setFills] = useState<Record<string, FillFormRow>>({});
  const [reconciliation, setReconciliation] = useState<Reconciliation | null>(null);
  const [reconcileError, setReconcileError] = useState<unknown>(null);
  const [reconcileLoading, setReconcileLoading] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    if (recommendation.loading || recommendation.error !== null) {
      return;
    }
    const data = recommendation.data;
    if (!data || data.strategy_id !== strategy) {
      return;
    }
    setPublicationId(data.publication_id ?? "");
  }, [recommendation.data, recommendation.error, recommendation.loading, strategy]);

  const holdingSymbols = useMemo(() => {
    const seen = new Set<string>();
    const symbols: string[] = [];
    const add = (symbol: string) => {
      if (!seen.has(symbol)) {
        seen.add(symbol);
        symbols.push(symbol);
      }
    };
    if (selectedStrategyDefinition) {
      for (const symbol of selectedStrategyDefinition.allowed_universe) {
        add(symbol);
      }
    } else {
      for (const symbol of UNIVERSE) {
        add(symbol);
      }
    }
    const targetNames = new Map<string, string>();
    for (const target of recommendation.data?.targets ?? []) {
      add(target.instrument_id);
      if (target.display_name) {
        targetNames.set(target.instrument_id, target.display_name);
      }
    }
    for (const [symbol, row] of Object.entries(holdings)) {
      if (row.quantity.trim() !== "" && Number(row.quantity) !== 0) {
        add(symbol);
      }
    }
    return symbols.map((symbol) => ({
      symbol,
      displayName:
        targetNames.get(symbol) ?? SYMBOL_DISPLAY_NAMES[symbol] ?? null,
    }));
  }, [holdings, recommendation.data, selectedStrategyDefinition]);

  const handleStrategyChange = (next: string) => {
    if (next === strategy) {
      return;
    }
    setStrategy(next);
    setPublicationId("");
    setEntry(null);
    setReconciliation(null);
    setFills({});
    setPlanError(null);
    setReconcileError(null);
    setNotice(null);
  };

  const applyEntry = (next: JournalEntry) => {
    setEntry(next);
    setReconciliation(next.reconciliation ?? null);
    setFills(initialFills(next.order_sheet?.orders ?? []));
    setReconcileError(null);
  };

  const handleHoldingChange = (
    symbol: string,
    field: keyof HoldingInput,
    value: string,
  ) => {
    setHoldings((current) => ({
      ...current,
      [symbol]: {
        ...(current[symbol] ?? { quantity: "", avgCost: "" }),
        [field]: value,
      },
    }));
  };

  const handleFillChange = (
    key: string,
    field: keyof FillFormRow,
    value: string,
  ) => {
    setFills((current) => ({
      ...current,
      [key]: {
        ...(current[key] ?? {
          filledQuantity: "",
          avgFillPrice: "",
          actualFee: "",
          actualTax: "",
          sessionOpen: "",
        }),
        [field]: value,
      },
    }));
  };

  const handlePlanSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setPlanError(null);
    setNotice(null);
    try {
      if (publicationId.trim().length === 0) {
        throw new Error(t(locale, "vts.invalidPublication"));
      }
      const cash = Number(cashKrw);
      const cost = Number(costBps);
      const buffer = Number(limitBufferBps);
      if (!Number.isInteger(cash) || cash < 0) {
        throw new Error(t(locale, "journal.invalidCash"));
      }
      if (!Number.isInteger(cost) || cost < 0 || cost > 10_000) {
        throw new Error(t(locale, "journal.invalidCost"));
      }
      if (!Number.isInteger(buffer) || buffer < 0 || buffer > 9_999) {
        throw new Error(t(locale, "journal.invalidBuffer"));
      }
      const holdingMap: Record<string, number> = {};
      const avgCostMap: Record<string, number> = {};
      for (const symbol of holdingSymbols.map((item) => item.symbol)) {
        const row = holdings[symbol] ?? { quantity: "", avgCost: "" };
        const quantity = row.quantity.trim() === "" ? 0 : Number(row.quantity);
        if (!Number.isInteger(quantity) || quantity < 0) {
          throw new Error(t(locale, "journal.invalidHolding"));
        }
        if (quantity > 0) {
          holdingMap[symbol] = quantity;
          if (row.avgCost.trim().length > 0) {
            const avgCost = Number(row.avgCost);
            if (!Number.isFinite(avgCost) || avgCost < 0) {
              throw new Error(t(locale, "journal.invalidHolding"));
            }
            avgCostMap[symbol] = avgCost;
          }
        }
      }
      setPlanLoading(true);
      const result = await planJournal({
        publication_id: publicationId.trim(),
        account_type: accountType,
        cash_krw: cash,
        holdings: holdingMap,
        avg_cost_krw: Object.keys(avgCostMap).length > 0 ? avgCostMap : undefined,
        cost_bps: cost,
        limit_buffer_bps: buffer,
      });
      applyEntry(result);
      history.reload();
    } catch (caught) {
      setPlanError(caught);
    } finally {
      setPlanLoading(false);
    }
  };

  const handleReconcileSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!entry) {
      setReconcileError(new Error(t(locale, "journal.needPlanFirst")));
      return;
    }
    setReconcileError(null);
    setNotice(null);
    try {
      const orders = entry.order_sheet?.orders ?? [];
      const fillInputs: ManualFillInput[] = [];
      const sessionOpens: Record<string, number> = {};
      for (const order of orders) {
        const row = fills[orderKey(order)];
        if (!row) {
          continue;
        }
        const qty = row.filledQuantity.trim() === "" ? 0 : Number(row.filledQuantity);
        const price = row.avgFillPrice.trim() === "" ? 0 : Number(row.avgFillPrice);
        const fee = row.actualFee.trim() === "" ? 0 : Number(row.actualFee);
        const tax = row.actualTax.trim() === "" ? 0 : Number(row.actualTax);
        const open = row.sessionOpen.trim() === "" ? null : Number(row.sessionOpen);
        if (
          !Number.isInteger(qty) ||
          qty < 0 ||
          !Number.isFinite(price) ||
          price < 0 ||
          !Number.isFinite(fee) ||
          fee < 0 ||
          !Number.isFinite(tax) ||
          tax < 0 ||
          (open !== null && (!Number.isInteger(open) || open < 0)) ||
          (qty > 0 && price <= 0)
        ) {
          throw new Error(t(locale, "journal.invalidFill"));
        }
        if (open !== null && open > 0) {
          sessionOpens[order.instrument_id] = open;
        }
        if (qty > 0) {
          fillInputs.push({
            instrument_id: order.instrument_id,
            side: order.side,
            filled_quantity: qty,
            avg_fill_price_krw: price,
            actual_fee_krw: fee,
            actual_tax_krw: tax,
            session_open_krw: open !== null && open > 0 ? open : undefined,
          });
        }
      }
      setReconcileLoading(true);
      const result = await reconcileJournal(entry.journal_id, {
        fills: fillInputs,
        session_opens: Object.keys(sessionOpens).length > 0 ? sessionOpens : undefined,
      });
      setReconciliation(result);
      setNotice(t(locale, "common.saved"));
      history.reload();
    } catch (caught) {
      setReconcileError(caught);
    } finally {
      setReconcileLoading(false);
    }
  };

  const sheet = entry?.order_sheet ?? null;
  const orders = useMemo(() => sortOrders(sheet?.orders ?? []), [sheet]);
  const lotDrag = sheet?.lot_quantization_l1_drag ?? 0;
  const lotDragWarning =
    sheet?.lot_drag_warning === true || lotDrag > LOT_DRAG_WARNING_THRESHOLD;

  const historyEntries = history.data ?? [];
  const conservationError = reconciliation?.accounting_conservation_error_krw ?? 0;
  const conservationWarning = Math.abs(conservationError) > 0.000_001;

  return (
    <div className="stack-lg">
      {strategies.error !== null && !strategies.loading && (
        <ErrorNotice
          message={describeError(locale, strategies.error)}
          onRetry={strategies.reload}
          retryLabel={t(locale, "common.retry")}
        />
      )}
      <Panel title={t(locale, "journal.planTitle")} subtitle={t(locale, "journal.planHint")}>
        <form className="stack" onSubmit={(event) => void handlePlanSubmit(event)}>
          <div className="form-grid">
            <label className="field">
              <span>{t(locale, "journal.strategy")}</span>
              <select
                className="select"
                value={strategy}
                onChange={(event) => {
                  const next = event.target.value;
                  if (next) {
                    handleStrategyChange(next);
                  }
                }}
                disabled={planLoading}
              >
                <JournalStrategyOptions
                  options={strategyOptions}
                  locale={locale}
                />
              </select>
            </label>
            <label className="field">
              <span>{t(locale, "journal.publicationId")}</span>
              <input
                className="input mono"
                value={publicationId}
                onChange={(event) => setPublicationId(event.target.value)}
                placeholder="publication uuid"
                disabled={planLoading}
              />
            </label>
            <label className="field">
              <span>{t(locale, "journal.accountType")}</span>
              <select
                className="select"
                value={accountType}
                onChange={(event) =>
                  setAccountType(event.target.value === "kr_individual" ? "kr_individual" : "isa")
                }
                disabled={planLoading}
              >
                <option value="isa">{t(locale, "journal.account.isa")}</option>
                <option value="kr_individual">{t(locale, "journal.account.kr_individual")}</option>
              </select>
            </label>
            <label className="field">
              <span>{t(locale, "journal.cashKrw")}</span>
              <input
                className="input"
                type="number"
                min={0}
                step={1}
                value={cashKrw}
                onChange={(event) => setCashKrw(event.target.value)}
                disabled={planLoading}
              />
            </label>
            <label className="field">
              <span>{t(locale, "journal.costBps")}</span>
              <input
                className="input"
                type="number"
                min={0}
                max={10_000}
                step={1}
                value={costBps}
                onChange={(event) => setCostBps(event.target.value)}
                disabled={planLoading}
              />
            </label>
            <label className="field">
              <span>{t(locale, "journal.limitBufferBps")}</span>
              <input
                className="input"
                type="number"
                min={0}
                max={9_999}
                step={1}
                value={limitBufferBps}
                onChange={(event) => setLimitBufferBps(event.target.value)}
                disabled={planLoading}
              />
            </label>
          </div>

          <div>
            <h3>{t(locale, "journal.holdings")}</h3>
            <p className="fine-print">{t(locale, "journal.holdingsHint")}</p>
            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>{t(locale, "journal.colSymbol")}</th>
                    <th>{t(locale, "journal.colQuantity")}</th>
                    <th>{t(locale, "journal.colAvgCost")}</th>
                  </tr>
                </thead>
                <tbody>
                  {holdingSymbols.map(({ symbol, displayName }) => (
                    <tr key={symbol}>
                      <td>
                        <div className="symbol-cell">
                          <span className="mono">{symbol}</span>
                          {displayName && (
                            <span className="muted small">{displayName}</span>
                          )}
                        </div>
                      </td>
                      <td>
                        <input
                          className="input input-sm"
                          type="number"
                          min={0}
                          step={1}
                          aria-label={`${symbol} ${t(locale, "journal.colQuantity")}`}
                          value={holdings[symbol]?.quantity ?? ""}
                          onChange={(event) =>
                            handleHoldingChange(symbol, "quantity", event.target.value)
                          }
                          disabled={planLoading}
                        />
                      </td>
                      <td>
                        <input
                          className="input input-sm"
                          type="number"
                          min={0}
                          step="any"
                          aria-label={`${symbol} ${t(locale, "journal.colAvgCost")}`}
                          placeholder={t(locale, "journal.optional")}
                          value={holdings[symbol]?.avgCost ?? ""}
                          onChange={(event) =>
                            handleHoldingChange(symbol, "avgCost", event.target.value)
                          }
                          disabled={planLoading}
                        />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>

          {planError !== null && (
            <div className="inline-error" role="alert">
              {describeError(locale, planError)}
            </div>
          )}
          {notice && (
            <div className="success-notice" role="status">
              <CheckCircle size={17} weight="fill" aria-hidden="true" />
              <span>{notice}</span>
            </div>
          )}

          <div className="form-actions">
            <button type="submit" className="btn btn-primary" disabled={planLoading}>
              {planLoading ? t(locale, "journal.planning") : t(locale, "journal.planSubmit")}
            </button>
          </div>
        </form>
      </Panel>

      {entry && sheet && (
        <Panel
          title={t(locale, "journal.planResult")}
          actions={
            <Badge tone={entry.status === "RECONCILED" ? "success" : "accent"}>
              {t(locale, `journal.status.${entry.status}`)}
            </Badge>
          }
        >
          <div className="stack-lg">
            <dl className="meta-grid">
              <KeyValue label={t(locale, "journal.journalId")} mono>
                {entry.journal_id}
              </KeyValue>
              <KeyValue label={t(locale, "journal.executionDate")} mono>
                {formatDate(entry.execution_date)}
              </KeyValue>
              <KeyValue label={t(locale, "journal.accountType")}>
                {t(locale, `journal.account.${entry.account_type}`)}
              </KeyValue>
            </dl>

            <div className="callout info">
              <strong>{t(locale, "journal.buyGateRule")}</strong>
              <p className="small">{t(locale, "journal.buyGateRuleDesc")}</p>
              {sheet.buy_gate_rule && (
                <code className="code-chip">{sheet.buy_gate_rule}</code>
              )}
            </div>

            {lotDragWarning && (
              <div className="warning-banner" role="status">
                <Warning size={20} weight="bold" aria-hidden="true" />
                <div>
                  <strong>{t(locale, "journal.lotDragWarning")}</strong>
                  <p>
                    {t(locale, "journal.lotDrag")}: {formatPercent(lotDrag)}
                  </p>
                </div>
              </div>
            )}

            {sheet.warnings.length > 0 && (
              <div className="callout warning">
                <strong>{t(locale, "journal.warnings")}</strong>
                <ul className="plain-list">
                  {sheet.warnings.map((warning, index) => (
                    <li key={`${warning}-${index}`}>{warning}</li>
                  ))}
                </ul>
              </div>
            )}

            <div>
              <h3>{t(locale, "journal.sheetSummary")}</h3>
              <div className="kpi-grid">
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.pretradeNav")}</div>
                  <div className="kpi-value">
                    {formatKrw(sheet.pretrade_nav_krw, locale)}
                  </div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.availableBuyCash")}</div>
                  <div className="kpi-value">
                    {formatKrw(sheet.available_buy_cash_krw, locale)}
                  </div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.remainingCash")}</div>
                  <div className="kpi-value">
                    {formatKrw(sheet.remaining_cash_krw, locale)}
                  </div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.sellNotional")}</div>
                  <div className="kpi-value">
                    {formatKrw(sheet.estimated_sell_notional_krw, locale)}
                  </div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.buyNotional")}</div>
                  <div className="kpi-value">
                    {formatKrw(sheet.estimated_buy_notional_krw, locale)}
                  </div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.estFees")}</div>
                  <div className="kpi-value">
                    {formatKrw(sheet.estimated_total_fee_krw, locale)}
                  </div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.estTax")}</div>
                  <div className="kpi-value">
                    {formatKrw(sheet.estimated_total_tax_krw, locale)}
                  </div>
                </div>
                <div className="kpi-card">
                  <div className="kpi-label">{t(locale, "journal.lotDrag")}</div>
                  <div className="kpi-value">{formatPercent(lotDrag)}</div>
                  {lotDragWarning && (
                    <div className="kpi-hint">
                      <Badge tone="warning">{t(locale, "journal.lotDragWarning")}</Badge>
                    </div>
                  )}
                </div>
                {sheet.target_cash_ppm != null && (
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "home.cashResidue")}</div>
                    <div className="kpi-value">{formatPpm(sheet.target_cash_ppm)}</div>
                  </div>
                )}
              </div>
            </div>

            <div>
              <h3>{t(locale, "journal.orders")}</h3>
              {orders.length === 0 ? (
                <EmptyState>{t(locale, "journal.ordersEmpty")}</EmptyState>
              ) : (
                <div className="table-wrap">
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>{t(locale, "journal.colSide")}</th>
                        <th>{t(locale, "journal.colSymbol")}</th>
                        <th className="num">{t(locale, "journal.colQty")}</th>
                        <th className="num">{t(locale, "journal.colRefClose")}</th>
                        <th className="num">{t(locale, "journal.colLimitPrice")}</th>
                        <th className="num">{t(locale, "journal.colNotional")}</th>
                        <th className="num">{t(locale, "journal.colFee")}</th>
                        <th className="num">{t(locale, "journal.colTax")}</th>
                        <th className="num">{t(locale, "journal.colNetCash")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {orders.map((order) => (
                        <tr key={orderKey(order)}>
                          <td>
                            <Badge tone={order.side === "SELL" ? "warning" : "accent"}>
                              {t(locale, order.side === "SELL" ? "side.SELL" : "side.BUY")}
                            </Badge>
                          </td>
                          <td className="mono">{order.instrument_id}</td>
                          <td className="num">{formatNumber(order.quantity)}</td>
                          <td className="num">
                            {order.reference_close_krw != null
                              ? formatKrw(order.reference_close_krw, locale)
                              : "—"}
                          </td>
                          <td className="num">{formatKrw(order.limit_price_krw, locale)}</td>
                          <td className="num">
                            {order.estimated_notional_krw != null
                              ? formatKrw(order.estimated_notional_krw, locale)
                              : "—"}
                          </td>
                          <td className="num">
                            {order.estimated_fee_krw != null
                              ? formatKrw(order.estimated_fee_krw, locale)
                              : "—"}
                          </td>
                          <td className="num">
                            {order.estimated_tax_krw != null
                              ? formatKrw(order.estimated_tax_krw, locale)
                              : "—"}
                          </td>
                          <td className="num">
                            {order.estimated_net_cash_krw != null
                              ? formatKrw(order.estimated_net_cash_krw, locale)
                              : "—"}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>

            {orders.length > 0 && (
              <div className="subsection">
                <h3>{t(locale, "journal.reconcileTitle")}</h3>
                <p className="fine-print">{t(locale, "journal.reconcileHint")}</p>
                <form className="stack" onSubmit={(event) => void handleReconcileSubmit(event)}>
                  <div className="table-wrap">
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>{t(locale, "journal.colSide")}</th>
                          <th>{t(locale, "journal.colSymbol")}</th>
                          <th>{t(locale, "journal.colFilledQty")}</th>
                          <th>{t(locale, "journal.colFillPrice")}</th>
                          <th>{t(locale, "journal.colActualFee")}</th>
                          <th>{t(locale, "journal.colActualTax")}</th>
                          <th>{t(locale, "journal.colSessionOpen")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {orders.map((order) => {
                          const key = orderKey(order);
                          const row = fills[key] ?? {
                            filledQuantity: "",
                            avgFillPrice: "",
                            actualFee: "",
                            actualTax: "",
                            sessionOpen: "",
                          };
                          return (
                            <tr key={key}>
                              <td>
                                <Badge tone={order.side === "SELL" ? "warning" : "accent"}>
                                  {t(locale, order.side === "SELL" ? "side.SELL" : "side.BUY")}
                                </Badge>
                              </td>
                              <td className="mono">{order.instrument_id}</td>
                              <td>
                                <input
                                  className="input input-sm"
                                  type="number"
                                  min={0}
                                  step={1}
                                  aria-label={`${order.instrument_id} ${t(locale, "journal.colFilledQty")}`}
                                  value={row.filledQuantity}
                                  onChange={(event) =>
                                    handleFillChange(key, "filledQuantity", event.target.value)
                                  }
                                  disabled={reconcileLoading}
                                />
                              </td>
                              <td>
                                <input
                                  className="input input-sm"
                                  type="number"
                                  min={0}
                                  step="any"
                                  aria-label={`${order.instrument_id} ${t(locale, "journal.colFillPrice")}`}
                                  value={row.avgFillPrice}
                                  onChange={(event) =>
                                    handleFillChange(key, "avgFillPrice", event.target.value)
                                  }
                                  disabled={reconcileLoading}
                                />
                              </td>
                              <td>
                                <input
                                  className="input input-sm"
                                  type="number"
                                  min={0}
                                  step="any"
                                  aria-label={`${order.instrument_id} ${t(locale, "journal.colActualFee")}`}
                                  value={row.actualFee}
                                  onChange={(event) =>
                                    handleFillChange(key, "actualFee", event.target.value)
                                  }
                                  disabled={reconcileLoading}
                                />
                              </td>
                              <td>
                                <input
                                  className="input input-sm"
                                  type="number"
                                  min={0}
                                  step="any"
                                  aria-label={`${order.instrument_id} ${t(locale, "journal.colActualTax")}`}
                                  value={row.actualTax}
                                  onChange={(event) =>
                                    handleFillChange(key, "actualTax", event.target.value)
                                  }
                                  disabled={reconcileLoading}
                                />
                              </td>
                              <td>
                                <input
                                  className="input input-sm"
                                  type="number"
                                  min={0}
                                  step="any"
                                  aria-label={`${order.instrument_id} ${t(locale, "journal.colSessionOpen")}`}
                                  placeholder={t(locale, "journal.optional")}
                                  value={row.sessionOpen}
                                  onChange={(event) =>
                                    handleFillChange(key, "sessionOpen", event.target.value)
                                  }
                                  disabled={reconcileLoading}
                                />
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                  {reconcileError !== null && (
                    <div className="inline-error" role="alert">
                      {describeError(locale, reconcileError)}
                    </div>
                  )}
                  <div className="form-actions">
                    <button type="submit" className="btn btn-primary" disabled={reconcileLoading}>
                      {reconcileLoading
                        ? t(locale, "journal.reconciling")
                        : t(locale, "journal.reconcileSubmit")}
                    </button>
                  </div>
                </form>
              </div>
            )}

            {reconciliation && (
              <div className="subsection">
                <h3>{t(locale, "journal.reconcileSummary")}</h3>
                <div className="kpi-grid">
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "journal.slippageVsClose")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.realized_slippage_vs_close_krw, locale)}
                    </div>
                    <div className="kpi-hint">
                      {reconciliation.realized_slippage_vs_close_bps != null
                        ? `${reconciliation.realized_slippage_vs_close_bps.toFixed(2)}bp`
                        : "—"}
                    </div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "journal.slippageVsOpen")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.realized_slippage_vs_open_krw, locale)}
                    </div>
                    <div className="kpi-hint">
                      {reconciliation.realized_slippage_vs_open_bps != null
                        ? `${reconciliation.realized_slippage_vs_open_bps.toFixed(2)}bp`
                        : "—"}
                    </div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "journal.feeVsIsa")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.assumed_isa_15bp_cost_krw, locale)}
                    </div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "journal.feeDiff")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.fee_vs_isa_15bp_diff_krw, locale)}
                    </div>
                    <div className="kpi-hint">
                      {reconciliation.fee_vs_isa_15bp_diff_bps != null
                        ? `${reconciliation.fee_vs_isa_15bp_diff_bps.toFixed(2)}bp`
                        : "—"}
                    </div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "journal.taxDiff")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.tax_diff_krw, locale)}
                    </div>
                    <div className="kpi-hint">
                      {t(locale, "journal.estTax")}: {formatKrw(reconciliation.expected_tax_krw, locale)} ·{" "}
                      {t(locale, "journal.colActualTax")}: {formatKrw(reconciliation.actual_tax_krw, locale)}
                    </div>
                  </div>
                  <div
                    className={
                      conservationWarning ? "kpi-card kpi-warning" : "kpi-card"
                    }
                  >
                    <div className="kpi-label">{t(locale, "journal.conservationError")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.accounting_conservation_error_krw, locale)}
                    </div>
                    {conservationWarning && (
                      <div className="kpi-hint">
                        <Badge tone="warning">{t(locale, "home.lotDragWarning")}</Badge>
                      </div>
                    )}
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "journal.endingNav")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.ending_nav_krw, locale)}
                    </div>
                  </div>
                  <div className="kpi-card">
                    <div className="kpi-label">{t(locale, "journal.totalDrag")}</div>
                    <div className="kpi-value">
                      {formatKrw(reconciliation.total_vs_isa_15bp_diff_krw, locale)}
                    </div>
                  </div>
                </div>

                <div className="badge-row status-row">
                  <Badge tone={reconciliation.sell_phase_incomplete ? "warning" : "success"}>
                    {t(locale, "journal.sellPhaseIncomplete")}:{" "}
                    {reconciliation.sell_phase_incomplete
                      ? t(locale, "common.yes")
                      : t(locale, "common.no")}
                  </Badge>
                  <Badge
                    tone={
                      reconciliation.buy_while_sell_incomplete_violation ? "danger" : "success"
                    }
                  >
                    {t(locale, "journal.buyWhileSellViolation")}:{" "}
                    {reconciliation.buy_while_sell_incomplete_violation
                      ? t(locale, "common.yes")
                      : t(locale, "common.no")}
                  </Badge>
                  <Badge tone="neutral">
                    {t(locale, "journal.unfilledCount")}:{" "}
                    {formatNumber(reconciliation.unfilled_order_count)}
                  </Badge>
                </div>

                {reconciliation.rows.length === 0 ? (
                  <EmptyState>{t(locale, "journal.reconcileRowsEmpty")}</EmptyState>
                ) : (
                  <div className="table-wrap">
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>{t(locale, "journal.colSide")}</th>
                          <th>{t(locale, "journal.colSymbol")}</th>
                          <th className="num">{t(locale, "journal.colFilledQty")}</th>
                          <th className="num">{t(locale, "journal.colFillPrice")}</th>
                          <th className="num">{t(locale, "journal.slippageVsClose")}</th>
                          <th className="num">{t(locale, "journal.slippageVsOpen")}</th>
                          <th className="num">{t(locale, "journal.colActualFee")}</th>
                          <th className="num">{t(locale, "journal.colActualTax")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {reconciliation.rows.map((row, index) => (
                          <tr key={`${row.instrument_id}-${row.side}-${index}`}>
                            <td>
                              <Badge tone={row.side === "SELL" ? "warning" : "accent"}>
                                {t(locale, row.side === "SELL" ? "side.SELL" : "side.BUY")}
                              </Badge>
                            </td>
                            <td className="mono">{row.instrument_id}</td>
                            <td className="num">
                              {formatNumber(row.filled_quantity)} / {formatNumber(row.planned_quantity)}
                            </td>
                            <td className="num">{formatKrw(row.avg_fill_price_krw, locale)}</td>
                            <td className="num">
                              {formatKrw(row.slippage_vs_close_krw, locale)}
                              {row.slippage_vs_close_bps != null && (
                                <div className="muted small">
                                  {row.slippage_vs_close_bps.toFixed(2)}bp
                                </div>
                              )}
                            </td>
                            <td className="num">
                              {row.slippage_vs_open_krw != null
                                ? formatKrw(row.slippage_vs_open_krw, locale)
                                : "—"}
                              {row.slippage_vs_open_bps != null && (
                                <div className="muted small">
                                  {row.slippage_vs_open_bps.toFixed(2)}bp
                                </div>
                              )}
                            </td>
                            <td className="num">
                              {row.actual_fee_krw != null
                                ? formatKrw(row.actual_fee_krw, locale)
                                : "—"}
                            </td>
                            <td className="num">
                              {row.actual_tax_krw != null
                                ? formatKrw(row.actual_tax_krw, locale)
                                : "—"}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            )}
          </div>
        </Panel>
      )}

      <Panel
        title={t(locale, "journal.history")}
        actions={
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={history.reload}
            disabled={history.loading}
          >
            <ArrowClockwise size={14} aria-hidden="true" />
            {t(locale, "common.refresh")}
          </button>
        }
      >
        {history.loading && <LoadingBlock label={t(locale, "common.loading")} />}
        {history.error !== null && !history.loading && (
          <ErrorNotice
            message={describeError(locale, history.error)}
            onRetry={history.reload}
            retryLabel={t(locale, "common.retry")}
          />
        )}
        {!history.loading && !history.error && historyEntries.length === 0 && (
          <EmptyState>{t(locale, "journal.historyEmpty")}</EmptyState>
        )}
        {!history.loading && !history.error && historyEntries.length > 0 && (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>{t(locale, "journal.executionDate")}</th>
                  <th>{t(locale, "journal.accountType")}</th>
                  <th>{t(locale, "journal.status")}</th>
                  <th>{t(locale, "journal.journalId")}</th>
                  <th>{t(locale, "common.date")}</th>
                  <th>{t(locale, "common.actions")}</th>
                </tr>
              </thead>
              <tbody>
                {historyEntries.map((item) => (
                  <tr key={item.journal_id}>
                    <td className="mono">{formatDate(item.execution_date)}</td>
                    <td>{t(locale, `journal.account.${item.account_type}`)}</td>
                    <td>
                      <Badge tone={item.status === "RECONCILED" ? "success" : "accent"}>
                        {t(locale, `journal.status.${item.status}`)}
                      </Badge>
                    </td>
                    <td className="mono">{item.journal_id}</td>
                    <td>{formatDateTime(item.created_at, locale)}</td>
                    <td>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        onClick={() => applyEntry(item)}
                      >
                        {t(locale, "journal.loadEntry")}
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Panel>
    </div>
  );
}
