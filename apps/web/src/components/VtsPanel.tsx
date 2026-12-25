import { useEffect, useMemo, useState, type FormEvent } from "react";
import {
  ArrowClockwise,
  CheckCircle,
  LockKey,
  LockOpen,
  ShieldCheck,
} from "@phosphor-icons/react";

import {
  cancelVtsIntent,
  createVtsIntent,
  fetchRecommendation,
  fetchStrategies,
  fetchVtsState,
  patchVtsControl,
  previewVts,
} from "../api/client";
import {
  vtsExecutionModeSchema,
  vtsPriceModeSchema,
  type VtsControlPatch,
  type VtsExecutionMode,
  type VtsOrderIntent,
  type VtsPreview,
  type VtsPriceMode,
} from "../api/schemas";
import {
  describeError,
  formatDate,
  formatDateTime,
  formatKrw,
  formatNumber,
} from "../format";
import { useAsync } from "../hooks/useAsync";
import { t } from "../i18n";
import { useAuth, useLocale } from "../state";
import { StepUpModal } from "./StepUpModal";
import {
  Badge,
  EmptyState,
  ErrorNotice,
  LoadingBlock,
  Panel,
  type BadgeTone,
} from "./ui";

type ModalKind = "approve" | "disable-kill" | "control" | null;

function todayIso(): string {
  const now = new Date();
  const offset = now.getTimezoneOffset();
  return new Date(now.getTime() - offset * 60_000).toISOString().slice(0, 10);
}

function statusTone(status: string): BadgeTone {
  switch (status) {
    case "COMPLETED":
    case "NO_TRADE":
      return "success";
    case "APPROVED":
      return "accent";
    case "CLAIMED":
    case "SELLING":
    case "BUYING":
      return "info";
    case "HALTED":
    case "UNKNOWN_LOCKED":
    case "CANCELLED":
      return "danger";
    default:
      return "neutral";
  }
}

function readStateTone(state: string): BadgeTone {
  if (state === "current") {
    return "success";
  }
  if (state === "stale") {
    return "warning";
  }
  return "danger";
}

function autoProposeTone(outcome: string | null | undefined): BadgeTone {
  if (!outcome) {
    return "neutral";
  }
  if (outcome.startsWith("BLOCKED")) {
    return "danger";
  }
  if (outcome === "PROPOSED") {
    return "success";
  }
  if (outcome.startsWith("SKIPPED")) {
    return "neutral";
  }
  return "neutral";
}

export function VtsPanel() {
  const { locale } = useLocale();
  const { session } = useAuth();
  const vts = useAsync(() => fetchVtsState(), []);
  const strategies = useAsync(() => fetchStrategies(), []);
  const activeStrategyForPrefill =
    vts.data?.control?.active_strategy_id ?? "relative_momentum";
  const prefill = useAsync(
    () => fetchRecommendation(activeStrategyForPrefill),
    [activeStrategyForPrefill],
  );

  const [publicationId, setPublicationId] = useState("");
  const [publicationIdTouched, setPublicationIdTouched] = useState(false);
  const [executionDate, setExecutionDate] = useState(todayIso);
  const [preview, setPreview] = useState<VtsPreview | null>(null);
  const [previewError, setPreviewError] = useState<unknown>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [actionError, setActionError] = useState<unknown>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [modalKind, setModalKind] = useState<ModalKind>(null);
  const [pendingPatch, setPendingPatch] = useState<VtsControlPatch | null>(null);
  const [busyControl, setBusyControl] = useState(false);
  const [cancelBusyId, setCancelBusyId] = useState<string | null>(null);

  const [activeStrategyId, setActiveStrategyId] = useState("relative_momentum");
  const [executionMode, setExecutionMode] = useState<VtsExecutionMode>("MANUAL_OTP");
  const [priceMode, setPriceMode] = useState<VtsPriceMode>("prior_close");
  const [limitBufferBps, setLimitBufferBps] = useState("0");
  const [minDispersedNav, setMinDispersedNav] = useState("5000000");
  const [maxConcentratedPositions, setMaxConcentratedPositions] = useState("3");
  const [maxAccountNav, setMaxAccountNav] = useState("");
  const [maxSingleOrder, setMaxSingleOrder] = useState("");
  const [maxDailyTurnoverBps, setMaxDailyTurnoverBps] = useState("");
  const [maxDailyOrders, setMaxDailyOrders] = useState("");
  const [maxReferenceGapBps, setMaxReferenceGapBps] = useState("");

  useEffect(() => {
    setPublicationIdTouched(false);
    setPreview(null);
  }, [activeStrategyForPrefill]);

  useEffect(() => {
    const id = prefill.data?.publication_id;
    if (id && !publicationIdTouched) {
      setPublicationId(id);
    }
  }, [prefill.data, publicationIdTouched]);

  const control = vts.data?.control ?? null;

  useEffect(() => {
    if (!control) {
      return;
    }
    setActiveStrategyId(control.active_strategy_id ?? "relative_momentum");
    setExecutionMode(control.execution_mode ?? "MANUAL_OTP");
    setPriceMode(control.price_mode);
    setLimitBufferBps(String(control.limit_buffer_bps));
    setMinDispersedNav(String(control.min_dispersed_nav_krw));
    setMaxConcentratedPositions(String(control.max_concentrated_positions));
    setMaxAccountNav(control.max_account_nav_krw != null ? String(control.max_account_nav_krw) : "");
    setMaxSingleOrder(control.max_single_order_krw != null ? String(control.max_single_order_krw) : "");
    setMaxDailyTurnoverBps(
      control.max_daily_turnover_bps != null ? String(control.max_daily_turnover_bps) : "",
    );
    setMaxDailyOrders(
      control.max_daily_orders != null ? String(control.max_daily_orders) : "",
    );
    setMaxReferenceGapBps(
      control.max_reference_gap_bps != null ? String(control.max_reference_gap_bps) : "",
    );
  }, [control]);

  const allowedSymbols = control?.allowed_symbols_json ?? [];
  const boundStrategyDefinition = useMemo(
    () =>
      (strategies.data ?? []).find(
        (strategy) => strategy.strategy_id === (control?.active_strategy_id ?? activeStrategyId),
      ) ?? null,
    [strategies.data, control?.active_strategy_id, activeStrategyId],
  );
  const canShrinkWhitelist = useMemo(() => {
    if (!boundStrategyDefinition || boundStrategyDefinition.allowed_universe.length === 0) {
      return false;
    }
    const universeSet = new Set(boundStrategyDefinition.allowed_universe);
    return allowedSymbols.some((symbol) => !universeSet.has(symbol));
  }, [boundStrategyDefinition, allowedSymbols]);
  const lastAutoProposeOutcome = control?.last_auto_propose_outcome ?? null;
  const hasAutoProposeStatus =
    control?.last_auto_propose_date != null ||
    lastAutoProposeOutcome != null ||
    control?.last_auto_propose_at != null;

  const strategyOptions = useMemo(() => {
    const list = strategies.data ?? [];
    const bindable = list.filter(
      (strategy) =>
        strategy.status === "VTS_ELIGIBLE" || strategy.status === "LIVE_ELIGIBLE",
    );
    if (
      activeStrategyId &&
      !bindable.some((strategy) => strategy.strategy_id === activeStrategyId)
    ) {
      const current = list.find(
        (strategy) => strategy.strategy_id === activeStrategyId,
      );
      if (current) {
        return [current, ...bindable];
      }
    }
    return bindable;
  }, [strategies.data, activeStrategyId]);

  const runPreview = async (event?: FormEvent<HTMLFormElement>) => {
    event?.preventDefault();
    if (publicationId.trim().length === 0) {
      setPreviewError(new Error(t(locale, "vts.invalidPublication")));
      return;
    }
    if (!/^\d{4}-\d{2}-\d{2}$/.test(executionDate)) {
      setPreviewError(new Error(t(locale, "vts.invalidDate")));
      return;
    }
    setPreviewLoading(true);
    setPreviewError(null);
    setActionError(null);
    setNotice(null);
    try {
      const result = await previewVts({
        publication_id: publicationId.trim(),
        execution_date: executionDate,
      });
      setPreview(result);
    } catch (caught) {
      setPreviewError(caught);
      setPreview(null);
    } finally {
      setPreviewLoading(false);
    }
  };

  const armKillSwitch = async () => {
    setBusyControl(true);
    setActionError(null);
    setNotice(null);
    try {
      await patchVtsControl({ kill_switch: true });
      setNotice(t(locale, "vts.killSwitchEnabledToast"));
      vts.reload();
    } catch (caught) {
      setActionError(caught);
    } finally {
      setBusyControl(false);
    }
  };

  const buildControlPatch = (): VtsControlPatch => {
    const parseRequired = (value: string, min: number, max?: number): number => {
      const parsed = Number(value);
      if (
        value.trim() === "" ||
        !Number.isInteger(parsed) ||
        parsed < min ||
        (max !== undefined && parsed > max)
      ) {
        throw new Error(t(locale, "vts.invalidControl"));
      }
      return parsed;
    };
    const parseOptional = (value: string, max?: number): number | null => {
      if (value.trim() === "") {
        return null;
      }
      const parsed = Number(value);
      if (
        !Number.isInteger(parsed) ||
        parsed <= 0 ||
        (max !== undefined && parsed > max)
      ) {
        throw new Error(t(locale, "vts.invalidControl"));
      }
      return parsed;
    };
    const patch: VtsControlPatch = {
      price_mode: priceMode,
      limit_buffer_bps: parseRequired(limitBufferBps, 0, 500),
      min_dispersed_nav_krw: parseRequired(minDispersedNav, 1),
      max_concentrated_positions: parseRequired(maxConcentratedPositions, 1, 11),
      max_account_nav_krw: parseOptional(maxAccountNav),
      max_single_order_krw: parseOptional(maxSingleOrder),
      max_daily_turnover_bps: parseOptional(maxDailyTurnoverBps, 100_000),
      max_daily_orders: parseOptional(maxDailyOrders),
      max_reference_gap_bps: parseOptional(maxReferenceGapBps, 10_000),
      execution_mode: executionMode,
    };
    if (control?.active_strategy_id !== activeStrategyId) {
      patch.active_strategy_id = activeStrategyId;
    }
    return patch;
  };

  const requestControlSave = () => {
    setActionError(null);
    try {
      const patch = buildControlPatch();
      setPendingPatch(patch);
      setModalKind("control");
    } catch (caught) {
      setActionError(caught);
    }
  };

  const requestShrinkWhitelist = () => {
    if (!boundStrategyDefinition || boundStrategyDefinition.allowed_universe.length === 0) {
      return;
    }
    setActionError(null);
    setPendingPatch({
      allowed_symbols: [...boundStrategyDefinition.allowed_universe],
    });
    setModalKind("control");
  };

  const handleStepUpConfirm = async (code: string) => {
    if (modalKind === "approve") {
      const result = await createVtsIntent({
        publication_id: publicationId.trim(),
        execution_date: executionDate,
        totp_code: code,
      });
      setModalKind(null);
      setNotice(
        result.intent_id
          ? `${t(locale, "vts.intentId")}: ${result.intent_id} · ${result.status ?? ""}`
          : t(locale, "common.ok"),
      );
      vts.reload();
      return;
    }
    if (modalKind === "disable-kill") {
      await patchVtsControl({ kill_switch: false, totp_code: code });
      setModalKind(null);
      setNotice(t(locale, "common.saved"));
      vts.reload();
      return;
    }
    if (modalKind === "control" && pendingPatch) {
      const bindingUpdated =
        pendingPatch.active_strategy_id !== undefined ||
        pendingPatch.allowed_symbols !== undefined ||
        pendingPatch.execution_mode !== undefined;
      await patchVtsControl({ ...pendingPatch, totp_code: code });
      setModalKind(null);
      setPendingPatch(null);
      setNotice(t(locale, bindingUpdated ? "vts.bindingSaved" : "common.saved"));
      vts.reload();
    }
  };

  const handleCancelIntent = async (intent: VtsOrderIntent) => {
    setCancelBusyId(intent.intent_id);
    setActionError(null);
    setNotice(null);
    try {
      await cancelVtsIntent(intent.intent_id);
      setNotice(t(locale, "vts.cancelRequested"));
      vts.reload();
    } catch (caught) {
      setActionError(caught);
    } finally {
      setCancelBusyId(null);
    }
  };

  const account = vts.data?.account ?? null;
  const intents = vts.data?.intents ?? [];
  const vtsDisabled =
    session?.vts_enabled === false || vts.data?.vts_enabled === false;

  const guardNav =
    preview?.account_nav_krw ??
    preview?.guard.account_nav_krw ??
    account?.nass_amt ??
    0;
  const minNav = preview?.guard.min_dispersed_nav_krw ?? control?.min_dispersed_nav_krw ?? 5_000_000;
  const maxPositions =
    preview?.guard.max_concentrated_positions ?? control?.max_concentrated_positions ?? 3;
  const activeTargets = preview?.guard.active_target_count ?? null;
  const guardBlocked = preview?.guard.blocked ?? false;
  const canApprove =
    !vtsDisabled &&
    preview !== null &&
    preview.allowed &&
    !guardBlocked &&
    preview.block_reason === null &&
    control?.kill_switch !== true;

  const previewLegs = preview?.legs ?? [];

  const modalTitle =
    modalKind === "approve"
      ? t(locale, "stepup.approveIntent")
      : modalKind === "disable-kill"
        ? t(locale, "stepup.disableKill")
        : t(locale, "stepup.saveControl");

  const sortedIntents = useMemo(
    () => [...intents].sort((a, b) => (b.approved_at ?? "").localeCompare(a.approved_at ?? "")),
    [intents],
  );

  return (
    <div className="stack-lg">
      {vtsDisabled && (
        <div className="info-banner" role="status">
          {t(locale, "vts.disabledNotice")}
        </div>
      )}

      {vts.loading && <LoadingBlock label={t(locale, "common.loading")} />}
      {vts.error !== null && !vts.loading && (
        <ErrorNotice
          message={describeError(locale, vts.error)}
          onRetry={vts.reload}
          retryLabel={t(locale, "common.retry")}
        />
      )}
      {actionError !== null && (
        <ErrorNotice message={describeError(locale, actionError)} />
      )}
      {notice && (
        <div className="success-notice" role="status">
          <CheckCircle size={17} weight="fill" aria-hidden="true" />
          <span>{notice}</span>
        </div>
      )}

      {!vts.loading && !vts.error && (
        <>
          <Panel
            title={t(locale, "vts.killSwitch")}
            subtitle={t(locale, "vts.controlHint")}
            actions={
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={vts.reload}
                disabled={vts.loading}
              >
                <ArrowClockwise size={14} aria-hidden="true" />
                {t(locale, "common.refresh")}
              </button>
            }
          >
            <div className="kill-switch-row">
              <div className="kill-switch-status">
                {control?.kill_switch ? (
                  <span className="kill-badge is-armed">
                    <LockKey size={20} weight="bold" aria-hidden="true" />
                    <span>
                      <strong>{t(locale, "vts.killSwitchOn")}</strong>
                      <small>{t(locale, "vts.killSwitchOnHint")}</small>
                    </span>
                  </span>
                ) : (
                  <span className="kill-badge is-released">
                    <LockOpen size={20} weight="bold" aria-hidden="true" />
                    <span>
                      <strong>{t(locale, "vts.killSwitchOff")}</strong>
                      <small>{t(locale, "vts.killSwitchOffHint")}</small>
                    </span>
                  </span>
                )}
              </div>
              <div className="kill-switch-actions">
                {control?.kill_switch ? (
                  <button
                    type="button"
                    className="btn btn-danger"
                    onClick={() => {
                      setActionError(null);
                      setModalKind("disable-kill");
                    }}
                  >
                    <LockOpen size={16} aria-hidden="true" />
                    {t(locale, "vts.disableKillSwitch")}
                  </button>
                ) : (
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => void armKillSwitch()}
                    disabled={busyControl}
                  >
                    <LockKey size={16} aria-hidden="true" />
                    {t(locale, "vts.enableKillSwitch")}
                  </button>
                )}
              </div>
            </div>

            <div className="subsection">
              <h3>{t(locale, "vts.binding")}</h3>
              <p className="small muted">{t(locale, "vts.bindingHint")}</p>
              {strategies.error !== null && (
                <div className="inline-error" role="alert">
                  {describeError(locale, strategies.error)}
                </div>
              )}
              <div className="form-grid">
                <label className="field">
                  <span>{t(locale, "vts.activeStrategy")}</span>
                  <select
                    className="select"
                    value={activeStrategyId}
                    disabled={strategies.loading}
                    onChange={(event) => setActiveStrategyId(event.target.value)}
                  >
                    {strategyOptions.map((strategy) => {
                      const displayName =
                        locale === "ko"
                          ? strategy.display_name_ko
                          : strategy.display_name_en;
                      return (
                        <option key={strategy.strategy_id} value={strategy.strategy_id}>
                          {`${displayName} (${strategy.strategy_id}) · ${strategy.engine_kind} · ${strategy.rebalance_cadence}`}
                        </option>
                      );
                    })}
                  </select>
                </label>
                <label className="field">
                  <span>{t(locale, "vts.executionMode")}</span>
                  <select
                    className="select"
                    value={executionMode}
                    onChange={(event) => {
                      const parsed = vtsExecutionModeSchema.safeParse(event.target.value);
                      if (parsed.success) {
                        setExecutionMode(parsed.data);
                      }
                    }}
                  >
                    <option value="MANUAL_OTP">
                      {t(locale, "vts.executionMode.MANUAL_OTP")}
                    </option>
                    <option value="SCHEDULED_AUTO">
                      {t(locale, "vts.executionMode.SCHEDULED_AUTO")}
                    </option>
                  </select>
                </label>
              </div>
              <div className="badge-row">
                <span className="small muted">{t(locale, "vts.allowedSymbols")}</span>
                <Badge tone="info">
                  {t(locale, "vts.allowedSymbolsCount", { count: allowedSymbols.length })}
                </Badge>
                {allowedSymbols.map((symbol) => (
                  <Badge key={symbol} tone="neutral">
                    {symbol}
                  </Badge>
                ))}
                {canShrinkWhitelist && (
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={requestShrinkWhitelist}
                  >
                    {t(locale, "vts.shrinkWhitelist")}
                  </button>
                )}
              </div>
              <p className="small muted">{t(locale, "vts.allowedSymbolsHint")}</p>
              <h3>{t(locale, "vts.autoProposeStatus")}</h3>
              {hasAutoProposeStatus ? (
                <dl className="meta-grid">
                  <div className="kv-item">
                    <dt>{t(locale, "vts.autoProposeDate")}</dt>
                    <dd>{formatDate(control?.last_auto_propose_date)}</dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t(locale, "vts.autoProposeOutcome")}</dt>
                    <dd>
                      {lastAutoProposeOutcome ? (
                        <Badge tone={autoProposeTone(lastAutoProposeOutcome)}>
                          {lastAutoProposeOutcome}
                        </Badge>
                      ) : (
                        "—"
                      )}
                    </dd>
                  </div>
                  <div className="kv-item">
                    <dt>{t(locale, "vts.autoProposeAt")}</dt>
                    <dd>{formatDateTime(control?.last_auto_propose_at, locale)}</dd>
                  </div>
                </dl>
              ) : (
                <p className="small muted">{t(locale, "vts.autoProposeNone")}</p>
              )}
            </div>

            <div className="subsection">
              <h3>{t(locale, "vts.control")}</h3>
              <div className="form-grid">
                <label className="field">
                  <span>{t(locale, "vts.priceMode")}</span>
                  <select
                    className="select"
                    value={priceMode}
                    onChange={(event) => {
                      const parsed = vtsPriceModeSchema.safeParse(event.target.value);
                      if (parsed.success) {
                        setPriceMode(parsed.data);
                      }
                    }}
                  >
                    <option value="prior_close">{t(locale, "vts.priceMode.prior_close")}</option>
                    <option value="buffer_limit">{t(locale, "vts.priceMode.buffer_limit")}</option>
                  </select>
                </label>
                <label className="field">
                  <span>{t(locale, "vts.limitBufferBps")}</span>
                  <input
                    className="input"
                    type="number"
                    min={0}
                    max={500}
                    value={limitBufferBps}
                    onChange={(event) => setLimitBufferBps(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span>{t(locale, "vts.minDispersedNav")}</span>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    value={minDispersedNav}
                    onChange={(event) => setMinDispersedNav(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span>{t(locale, "vts.maxConcentratedPositions")}</span>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    max={11}
                    value={maxConcentratedPositions}
                    onChange={(event) => setMaxConcentratedPositions(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span>{t(locale, "vts.maxAccountNav")}</span>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    placeholder={t(locale, "common.optional")}
                    value={maxAccountNav}
                    onChange={(event) => setMaxAccountNav(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span>{t(locale, "vts.maxSingleOrder")}</span>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    placeholder={t(locale, "common.optional")}
                    value={maxSingleOrder}
                    onChange={(event) => setMaxSingleOrder(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span>{t(locale, "vts.maxDailyTurnoverBps")}</span>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    placeholder={t(locale, "common.optional")}
                    value={maxDailyTurnoverBps}
                    onChange={(event) => setMaxDailyTurnoverBps(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span>{t(locale, "vts.maxDailyOrders")}</span>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    placeholder={t(locale, "common.optional")}
                    value={maxDailyOrders}
                    onChange={(event) => setMaxDailyOrders(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span>{t(locale, "vts.maxReferenceGapBps")}</span>
                  <input
                    className="input"
                    type="number"
                    min={1}
                    placeholder={t(locale, "common.optional")}
                    value={maxReferenceGapBps}
                    onChange={(event) => setMaxReferenceGapBps(event.target.value)}
                  />
                </label>
              </div>
              <div className="form-actions">
                <button type="button" className="btn btn-primary" onClick={requestControlSave}>
                  <ShieldCheck size={16} aria-hidden="true" />
                  {t(locale, "vts.saveControl")}
                </button>
              </div>
            </div>
          </Panel>

          <div className="grid-2">
            <Panel title={t(locale, "vts.balance")}>
              {!account ? (
                <EmptyState>{t(locale, "vts.holdingsEmpty")}</EmptyState>
              ) : (
                <div className="stack">
                  <div className="kpi-grid">
                    <div className="kpi-card">
                      <div className="kpi-label">{t(locale, "vts.nassAmt")}</div>
                      <div className="kpi-value">{formatKrw(account.nass_amt, locale)}</div>
                    </div>
                    <div className="kpi-card">
                      <div className="kpi-label">{t(locale, "vts.deposit")}</div>
                      <div className="kpi-value">{formatKrw(account.deposit_krw, locale)}</div>
                    </div>
                  </div>
                  <dl className="meta-grid">
                    <div className="kv-item">
                      <dt>{t(locale, "vts.observedAt")}</dt>
                      <dd>{formatDateTime(account.observed_at, locale)}</dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t(locale, "vts.readState")}</dt>
                      <dd>
                        <Badge tone={readStateTone(account.read_state)}>
                          {t(locale, `vts.readState.${account.read_state}`)}
                        </Badge>
                      </dd>
                    </div>
                  </dl>
                  <div>
                    <h3>{t(locale, "vts.holdings")}</h3>
                    {account.holdings.length === 0 ? (
                      <EmptyState>{t(locale, "vts.holdingsEmpty")}</EmptyState>
                    ) : (
                      <div className="table-wrap">
                        <table className="data-table">
                          <thead>
                            <tr>
                              <th>{t(locale, "vts.colSymbol")}</th>
                              <th>{t(locale, "vts.colName")}</th>
                              <th className="num">{t(locale, "vts.colQty")}</th>
                              <th className="num">{t(locale, "vts.colOrderable")}</th>
                              <th className="num">{t(locale, "vts.colRefPrice")}</th>
                            </tr>
                          </thead>
                          <tbody>
                            {account.holdings.map((holding) => (
                              <tr key={holding.symbol}>
                                <td className="mono">{holding.symbol}</td>
                                <td>{holding.name || "—"}</td>
                                <td className="num">{formatNumber(holding.quantity)}</td>
                                <td className="num">{formatNumber(holding.orderable_quantity)}</td>
                                <td className="num">
                                  {holding.reference_price_krw != null
                                    ? formatKrw(holding.reference_price_krw, locale)
                                    : "—"}
                                </td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    )}
                  </div>
                </div>
              )}
            </Panel>

            <Panel title={t(locale, "vts.preview")} subtitle={t(locale, "vts.previewHint")}>
              <form className="stack" onSubmit={(event) => void runPreview(event)}>
                <div className="form-grid">
                  <label className="field">
                    <span>{t(locale, "vts.publicationId")}</span>
                    <input
                      className="input mono"
                      value={publicationId}
                      onChange={(event) => {
                        setPublicationId(event.target.value);
                        setPublicationIdTouched(true);
                        setPreview(null);
                      }}
                      placeholder="publication uuid"
                      disabled={previewLoading}
                    />
                  </label>
                  <label className="field">
                    <span>{t(locale, "vts.executionDate")}</span>
                    <input
                      className="input"
                      type="date"
                      value={executionDate}
                      onChange={(event) => {
                        setExecutionDate(event.target.value);
                        setPreview(null);
                      }}
                      disabled={previewLoading}
                    />
                  </label>
                </div>
                <div className="form-actions">
                  <button type="submit" className="btn btn-primary" disabled={previewLoading}>
                    {previewLoading ? t(locale, "vts.previewing") : t(locale, "vts.runPreview")}
                  </button>
                </div>
              </form>

              {previewError !== null && (
                <div className="inline-error" role="alert">
                  {describeError(locale, previewError)}
                </div>
              )}

              {preview && (
                <div className="stack">
                  <dl className="meta-grid">
                    <div className="kv-item">
                      <dt>{t(locale, "vts.previewState")}</dt>
                      <dd>
                        <Badge
                          tone={
                            preview.state === "PLANNED"
                              ? "accent"
                              : preview.state === "BLOCKED"
                                ? "danger"
                                : "neutral"
                          }
                        >
                          {preview.state}
                        </Badge>
                      </dd>
                    </div>
                    <div className="kv-item">
                      <dt>{t(locale, "vts.guardNav")}</dt>
                      <dd>{formatKrw(preview.account_nav_krw, locale)}</dd>
                    </div>
                    {preview.block_reason && (
                      <div className="kv-item">
                        <dt>{t(locale, "vts.blockReason")}</dt>
                        <dd>
                          <Badge tone="danger">{preview.block_reason}</Badge>
                        </dd>
                      </div>
                    )}
                  </dl>

                  <div className="guard-grid">
                    <div className={guardBlocked ? "guard-card is-blocked" : "guard-card is-passed"}>
                      <div className="guard-title">
                        <span>{t(locale, "vts.guard500")}</span>
                        <Badge tone={guardBlocked ? "danger" : "success"}>
                          {guardBlocked
                            ? t(locale, "vts.guardBlocked")
                            : t(locale, "vts.guardPassed")}
                        </Badge>
                      </div>
                      <p className="small muted">{t(locale, "vts.guard500Desc")}</p>
                      <div className="guard-values">
                        <span>
                          {t(locale, "vts.guardNav")}: <strong>{formatKrw(guardNav, locale)}</strong>
                        </span>
                        <span>
                          {t(locale, "vts.minDispersedNav")}: <strong>{formatKrw(minNav, locale)}</strong>
                        </span>
                      </div>
                    </div>
                    <div className={guardBlocked ? "guard-card is-blocked" : "guard-card is-passed"}>
                      <div className="guard-title">
                        <span>{t(locale, "vts.guard3")}</span>
                        <Badge tone={guardBlocked ? "danger" : "success"}>
                          {guardBlocked
                            ? t(locale, "vts.guardBlocked")
                            : t(locale, "vts.guardPassed")}
                        </Badge>
                      </div>
                      <p className="small muted">{t(locale, "vts.guard3Desc")}</p>
                      <div className="guard-values">
                        <span>
                          {t(locale, "vts.guardTargets")}:{" "}
                          <strong>{activeTargets != null ? formatNumber(activeTargets) : "—"}</strong>
                        </span>
                        <span>
                          {t(locale, "vts.maxConcentratedPositions")}:{" "}
                          <strong>{formatNumber(maxPositions)}</strong>
                        </span>
                      </div>
                    </div>
                  </div>

                  <div>
                    <h3>{t(locale, "vts.previewLegs")}</h3>
                    {previewLegs.length === 0 ? (
                      <EmptyState>{t(locale, "vts.legsEmpty")}</EmptyState>
                    ) : (
                      <div className="table-wrap">
                        <table className="data-table">
                          <thead>
                            <tr>
                              <th className="num">{t(locale, "vts.colSeq")}</th>
                              <th>{t(locale, "vts.colSide")}</th>
                              <th>{t(locale, "vts.colSymbol")}</th>
                              <th className="num">{t(locale, "vts.colPlannedQty")}</th>
                              <th className="num">{t(locale, "vts.colLimitPrice")}</th>
                              <th className="num">{t(locale, "vts.colNotional")}</th>
                            </tr>
                          </thead>
                          <tbody>
                            {previewLegs.map((leg, index) => (
                              <tr key={`${leg.side}-${leg.symbol}-${index}`}>
                                <td className="num">{leg.sequence_no ?? index + 1}</td>
                                <td>
                                  <Badge tone={leg.side === "SELL" ? "warning" : "accent"}>
                                    {t(locale, leg.side === "SELL" ? "side.SELL" : "side.BUY")}
                                  </Badge>
                                </td>
                                <td className="mono">{leg.symbol}</td>
                                <td className="num">{formatNumber(leg.planned_quantity)}</td>
                                <td className="num">{formatKrw(leg.limit_price_krw, locale)}</td>
                                <td className="num">{formatKrw(leg.notional_krw, locale)}</td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    )}
                  </div>

                  <div className="approve-row">
                    <button
                      type="button"
                      className="btn btn-primary"
                      disabled={!canApprove}
                      onClick={() => {
                        setActionError(null);
                        setModalKind("approve");
                      }}
                    >
                      <ShieldCheck size={16} aria-hidden="true" />
                      {t(locale, "vts.approveIntent")}
                    </button>
                    <span className="fine-print">{t(locale, "vts.approveHint")}</span>
                    {control?.kill_switch && (
                      <span className="inline-warning">{t(locale, "vts.approveBlockedKill")}</span>
                    )}
                    {!control?.kill_switch && guardBlocked && (
                      <span className="inline-warning">{t(locale, "vts.approveBlockedGuard")}</span>
                    )}
                  </div>
                </div>
              )}
            </Panel>
          </div>

          <Panel
            title={t(locale, "vts.intents")}
            subtitle={t(locale, "vts.brokerRedactionNote")}
          >
            {sortedIntents.length === 0 ? (
              <EmptyState>{t(locale, "vts.intentsEmpty")}</EmptyState>
            ) : (
              <div className="stack-lg">
                {sortedIntents.map((intent) => (
                  <div key={intent.intent_id} className="intent-card">
                    <div className="intent-header">
                      <div className="intent-meta">
                        <div>
                          <span className="muted small">{t(locale, "vts.intentId")}</span>
                          <div className="mono">{intent.intent_id}</div>
                        </div>
                        <div>
                          <span className="muted small">{t(locale, "vts.intentStrategy")}</span>
                          <div>{intent.strategy_id ?? "—"}</div>
                        </div>
                        <div>
                          <span className="muted small">{t(locale, "vts.executionDate")}</span>
                          <div className="mono">{formatDate(intent.execution_date)}</div>
                        </div>
                        <div>
                          <span className="muted small">{t(locale, "vts.intentStatus")}</span>
                          <div className="badge-row">
                            <Badge tone={statusTone(intent.status)}>{intent.status}</Badge>
                            {intent.cancel_requested && (
                              <Badge tone="warning">{t(locale, "vts.cancelRequested")}</Badge>
                            )}
                            {intent.approval_mode && (
                              <Badge tone="info" title={t(locale, "vts.intentApprovalMode")}>
                                {intent.approval_mode}
                              </Badge>
                            )}
                            {intent.signal_source && (
                              <Badge
                                tone="neutral"
                                title={t(locale, "vts.intentSignalSource")}
                              >
                                {intent.signal_source}
                              </Badge>
                            )}
                          </div>
                        </div>
                      </div>
                      {intent.status === "APPROVED" && !intent.cancel_requested && (
                        <button
                          type="button"
                          className="btn btn-secondary btn-sm"
                          onClick={() => void handleCancelIntent(intent)}
                          disabled={cancelBusyId === intent.intent_id}
                        >
                          {cancelBusyId === intent.intent_id
                            ? t(locale, "vts.cancelling")
                            : t(locale, "vts.cancelIntent")}
                        </button>
                      )}
                    </div>

                    <h4>{t(locale, "vts.legs")}</h4>
                    {intent.legs.length === 0 ? (
                      <EmptyState>{t(locale, "vts.legsEmpty")}</EmptyState>
                    ) : (
                      <div className="table-wrap">
                        <table className="data-table">
                          <thead>
                            <tr>
                              <th className="num">{t(locale, "vts.colSeq")}</th>
                              <th>{t(locale, "vts.colSide")}</th>
                              <th>{t(locale, "vts.colSymbol")}</th>
                              <th className="num">{t(locale, "vts.colPlannedQty")}</th>
                              <th className="num">{t(locale, "vts.colLimitPrice")}</th>
                              <th className="num">{t(locale, "vts.colFilled")}</th>
                              <th className="num">{t(locale, "vts.colCancelled")}</th>
                              <th className="num">{t(locale, "vts.colRemaining")}</th>
                              <th className="num">{t(locale, "vts.colRejected")}</th>
                              <th className="num">{t(locale, "vts.colAvgFill")}</th>
                              <th>{t(locale, "vts.colState")}</th>
                              <th>{t(locale, "vts.colRecon")}</th>
                              <th>{t(locale, "vts.colError")}</th>
                            </tr>
                          </thead>
                          <tbody>
                            {[...intent.legs]
                              .sort((a, b) => a.sequence_no - b.sequence_no)
                              .map((leg) => (
                                <tr key={leg.leg_id}>
                                  <td className="num">{leg.sequence_no}</td>
                                  <td>
                                    <Badge tone={leg.side === "SELL" ? "warning" : "accent"}>
                                      {t(locale, leg.side === "SELL" ? "side.SELL" : "side.BUY")}
                                    </Badge>
                                  </td>
                                  <td className="mono">{leg.symbol}</td>
                                  <td className="num">{formatNumber(leg.planned_qty)}</td>
                                  <td className="num">{formatKrw(leg.limit_price_krw, locale)}</td>
                                  <td className="num">{formatNumber(leg.filled_qty)}</td>
                                  <td className="num">{formatNumber(leg.cancelled_qty)}</td>
                                  <td className="num">{formatNumber(leg.remaining_qty)}</td>
                                  <td className="num">{formatNumber(leg.rejected_qty)}</td>
                                  <td className="num">
                                    {leg.avg_fill_price_krw != null
                                      ? formatKrw(leg.avg_fill_price_krw, locale)
                                      : "—"}
                                  </td>
                                  <td>{leg.state}</td>
                                  <td>{leg.reconciliation_state}</td>
                                  <td className="mono">{leg.error_code ?? "—"}</td>
                                </tr>
                              ))}
                          </tbody>
                        </table>
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}
          </Panel>
        </>
      )}

      <StepUpModal
        open={modalKind !== null}
        title={modalTitle}
        description={t(locale, "stepup.description")}
        confirmLabel={t(locale, "stepup.confirm")}
        note={t(locale, "stepup.note")}
        onCancel={() => {
          setModalKind(null);
          setPendingPatch(null);
        }}
        onConfirm={handleStepUpConfirm}
      />
    </div>
  );
}
