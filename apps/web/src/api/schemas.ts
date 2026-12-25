import { z } from "zod";

/**
 * Runtime response contracts for `/api/v1/*`.
 *
 * Every response returned by the Rust API is parsed through one of these
 * schemas before UI code can touch it.  Amounts may arrive as decimal strings
 * (FixedPoint serializes as a normalized string) or JSON numbers; both are
 * coerced to a finite JS number.  Unknown fields are stripped, which also
 * guarantees broker order identifiers can never leak into UI state.
 */

const numericString = z
  .string()
  .regex(/^-?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/)
  .transform((value) => Number(value));

export const decimal = z.union([z.number().finite(), numericString]);

const integerString = z
  .string()
  .regex(/^-?\d+$/)
  .transform((value) => Number(value));

export const integerValue = z.union([z.number().int(), integerString]);

export const isoDate = z.string().regex(/^\d{4}-\d{2}-\d{2}$/, "Expected YYYY-MM-DD");

const timestamp = z.string().min(1);

const nullableMetric = decimal
  .nullable()
  .transform((value) => value ?? 0);

const optionalMetric = decimal
  .nullable()
  .optional()
  .transform((value) => value ?? 0);

export const registeredStrategyIdSchema = z
  .string()
  .regex(/^[a-z][a-z0-9_]{1,63}$/, "Expected a registered strategy id");
export const strategyIdSchema = registeredStrategyIdSchema;
export type StrategyId = z.infer<typeof strategyIdSchema>;

export const strategyEngineKindSchema = z.enum(["RUST_BUILTIN", "EXTERNAL_SIGNAL"]);
export type StrategyEngineKind = z.infer<typeof strategyEngineKindSchema>;

export const strategyFamilySchema = z.enum([
  "ETF11_BASELINE",
  "GLOBAL_DAA_ETF",
  "FUNDAMENTAL_FACTOR",
  "AI_SIGNAL",
]);
export type StrategyFamily = z.infer<typeof strategyFamilySchema>;
export const STRATEGY_FAMILY_ORDER: readonly StrategyFamily[] =
  strategyFamilySchema.options;

export const strategyStatusSchema = z.enum([
  "RESEARCH",
  "SHADOW",
  "VTS_ELIGIBLE",
  "LIVE_ELIGIBLE",
  "DEPRECATED",
]);
export type StrategyStatus = z.infer<typeof strategyStatusSchema>;

export const rebalanceCadenceSchema = z.enum([
  "MONTHLY_LAST_BDAY",
  "WEEKLY_LAST_BDAY",
  "DAILY_SIGNAL_CHANGE",
  "MANUAL_ONLY",
]);
export type RebalanceCadence = z.infer<typeof rebalanceCadenceSchema>;

export const returnBasisSchema = z.enum([
  "PRICE_RETURN_ONLY",
  "TR_ETF",
  "UNADJUSTED_SCREENING_ONLY",
]);
export type ReturnBasis = z.infer<typeof returnBasisSchema>;

export const strategyDefinitionSchema = z.object({
  strategy_id: z.string().min(1),
  engine_kind: strategyEngineKindSchema,
  strategy_family: strategyFamilySchema,
  strategy_version: z.string(),
  display_name_ko: z.string(),
  display_name_en: z.string(),
  status: strategyStatusSchema,
  rebalance_cadence: rebalanceCadenceSchema,
  allowed_universe: z.array(z.string()).optional().default([]),
  allowed_universe_sha256: z.string(),
  max_active_positions: integerValue,
  max_single_weight_ppm: integerValue,
  min_recommended_nav_krw: integerValue,
  return_basis: returnBasisSchema,
});
export type StrategyDefinition = z.infer<typeof strategyDefinitionSchema>;

export const strategiesResponseSchema = z.object({
  strategies: z.array(strategyDefinitionSchema),
});
export type StrategiesResponse = z.infer<typeof strategiesResponseSchema>;

export const profileIdSchema = z.enum([
  "isa_15bp_buf200",
  "kr_individual_buf200",
  "illustrative_10bp",
  "zero_cost",
]);
export type ProfileId = z.infer<typeof profileIdSchema>;

export const apiErrorSchema = z.object({
  code: z.string().min(1),
  message: z.string(),
});
export type ApiErrorBody = z.infer<typeof apiErrorSchema>;

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

export const loginResponseSchema = z.object({
  expires_at: timestamp,
  csrf_token: z.string().min(1),
});
export type LoginResponse = z.infer<typeof loginResponseSchema>;

export const sessionResponseSchema = z.object({
  authenticated: z.literal(true),
  expires_at: timestamp,
  csrf_token: z.string().min(1),
  vts_enabled: z.boolean(),
});
export type SessionInfo = z.infer<typeof sessionResponseSchema>;

export const logoutResponseSchema = z.unknown();

// ---------------------------------------------------------------------------
// ETF11 recommendations
// ---------------------------------------------------------------------------

export const reasonSchema = z.object({
  code: z.string().min(1),
  params: z
    .record(z.string(), z.union([z.string(), z.number()]).transform(String))
    .optional()
    .default({}),
  text_ko: z.string().optional(),
  text_en: z.string().optional(),
});
export type Reason = z.infer<typeof reasonSchema>;

const reasonList = z.array(reasonSchema).optional().default([]);

export const etf11TargetSchema = z
  .object({
    instrument_id: z.string().min(1),
    symbol: z.string().optional(),
    display_name: z.string().optional(),
    weight_ppm: integerValue.optional(),
    target_weight_ppm: integerValue.optional(),
    rank: integerValue.optional(),
    score: z.union([z.string(), z.number()]).optional(),
    close_krw: integerValue.nullable().optional(),
    reasons: reasonList,
    reason_codes: z.array(z.string()).optional().default([]),
  })
  .refine(
    (item) => item.weight_ppm !== undefined || item.target_weight_ppm !== undefined,
    { message: "target requires weight_ppm or target_weight_ppm" },
  )
  .transform((item) => ({
    instrument_id: item.instrument_id,
    symbol: item.symbol,
    display_name: item.display_name,
    weight_ppm: (item.weight_ppm ?? item.target_weight_ppm) as number,
    rank: item.rank ?? null,
    score: item.score ?? null,
    close_krw: item.close_krw ?? null,
    reasons: item.reasons,
    reason_codes: item.reason_codes,
  }));
export type Etf11Target = z.infer<typeof etf11TargetSchema>;

export const etf11RecommendationResponseSchema = z
  .object({
    publication_id: z.string().optional(),
    as_of: isoDate,
    strategy_id: z.string().optional(),
    strategy_version: z.string().optional(),
    targets_json: z.array(etf11TargetSchema).optional(),
    targets: z.array(etf11TargetSchema).optional(),
    cash_weight_ppm: integerValue.optional().default(0),
    portfolio_reasons: reasonList,
    portfolio_reasons_json: z.array(reasonSchema).optional(),
    target_snapshot_sha256: z.string().optional(),
    data_manifest_sha256: z.string().optional(),
    available_dates: z.array(isoDate).optional().default([]),
  })
  .transform((raw) => ({
    publication_id: raw.publication_id ?? null,
    as_of: raw.as_of,
    strategy_id: raw.strategy_id ?? null,
    strategy_version: raw.strategy_version ?? null,
    targets: raw.targets_json ?? raw.targets ?? [],
    cash_weight_ppm: raw.cash_weight_ppm,
    portfolio_reasons:
      raw.portfolio_reasons.length > 0
        ? raw.portfolio_reasons
        : (raw.portfolio_reasons_json ?? []),
    target_snapshot_sha256: raw.target_snapshot_sha256 ?? null,
    data_manifest_sha256: raw.data_manifest_sha256 ?? null,
    available_dates: raw.available_dates,
  }));
export type Etf11Recommendation = z.infer<typeof etf11RecommendationResponseSchema>;

// ---------------------------------------------------------------------------
// ETF11 simulations
// ---------------------------------------------------------------------------

export const simulationRequestSchema = z.object({
  strategy_id: strategyIdSchema,
  profile_id: profileIdSchema,
  initial_capital_krw: z.number().int().positive().optional(),
  monthly_inflow_krw: z.number().int().nonnegative().optional(),
  start_date: isoDate.optional(),
  end_date: isoDate.optional(),
});
export type SimulationRequest = z.infer<typeof simulationRequestSchema>;

export const simulationMetricsSchema = z.object({
  cagr: nullableMetric,
  annualized_volatility: optionalMetric,
  sharpe: nullableMetric,
  max_drawdown: nullableMetric,
  ending_nav: nullableMetric,
  ending_cash: optionalMetric,
  buy_notional: optionalMetric,
  sell_notional: optionalMetric,
  turnover: optionalMetric,
  total_costs: nullableMetric,
  total_tax_paid: nullableMetric,
  market_pnl: optionalMetric,
  total_contributions: optionalMetric,
  halted_sell_rebalance_count: integerValue.optional().default(0),
  unfilled_buy_order_count: integerValue.optional().default(0),
  mean_lot_quantization_l1_drag: nullableMetric,
  max_lot_quantization_l1_drag: optionalMetric,
  decision_count: integerValue.optional().default(0),
  daily_session_count: integerValue.optional().default(0),
  accounting_conservation_error: optionalMetric,
});
export type SimulationMetrics = z.infer<typeof simulationMetricsSchema>;

const dailyNavRawSchema = z
  .object({
    session_date: isoDate.optional(),
    date: isoDate.optional(),
    nav: decimal,
    cash: decimal.optional(),
    daily_return: decimal.optional(),
    cash_inflow: decimal.optional(),
    rebalance: z.boolean().optional().default(false),
  })
  .refine((row) => row.session_date !== undefined || row.date !== undefined, {
    message: "daily_nav row requires session_date or date",
  });

export const dailyNavSchema = dailyNavRawSchema.transform((row) => ({
  date: (row.session_date ?? row.date) as string,
  nav: row.nav,
  cash: row.cash ?? null,
  daily_return: row.daily_return ?? null,
  cash_inflow: row.cash_inflow ?? null,
  rebalance: row.rebalance,
}));
export type DailyNavPoint = z.infer<typeof dailyNavSchema>;

const simulationFillSchema = z.object({
  instrument_id: z.string(),
  side: z.string(),
  quantity: integerValue.optional(),
  fill_price: decimal.optional(),
  cost: decimal.optional(),
  tax: decimal.optional(),
});

export const simulationRebalanceSchema = z.object({
  signal_date: isoDate.nullable().optional(),
  execution_date: isoDate.nullable().optional(),
  pretrade_nav: decimal.optional(),
  cash_after: decimal.optional(),
  target_cash_ppm: integerValue.optional(),
  buy_notional: decimal.optional(),
  sell_notional: decimal.optional(),
  total_costs: decimal.optional(),
  total_tax_paid: decimal.optional(),
  sell_phase_incomplete: z.boolean().optional().default(false),
  buy_phase_halted: z.boolean().optional().default(false),
  lot_quantization_l1_drag: decimal.optional(),
  fills: z.array(simulationFillSchema).optional().default([]),
});
export type SimulationRebalance = z.infer<typeof simulationRebalanceSchema>;

export const simulationResponseSchema = z.object({
  metrics: simulationMetricsSchema,
  daily_nav: z.array(dailyNavSchema).optional().default([]),
  rebalances: z.array(simulationRebalanceSchema).optional().default([]),
});
export type SimulationResponse = z.infer<typeof simulationResponseSchema>;

// ---------------------------------------------------------------------------
// Strategy comparison (walk-forward + 1M seed sensitivity)
// ---------------------------------------------------------------------------

export const MAX_COMPARE_STRATEGIES = 12;

export const skipReasonSchema = z.enum([
  "UNKNOWN_STRATEGY",
  "NOT_RUST_BUILTIN",
  "MISSING_CURATED_BARS",
  "INVALID_DEFINITION",
]);
export type SkipReason = z.infer<typeof skipReasonSchema>;

export const strategyCompareRequestSchema = z.object({
  strategy_ids: z
    .array(registeredStrategyIdSchema)
    .max(MAX_COMPARE_STRATEGIES)
    .optional(),
  profile_id: profileIdSchema,
  initial_capital_krw: z.number().int().positive().optional(),
  start_date: isoDate.optional(),
  end_date: isoDate.optional(),
  include_walk_forward: z.boolean().optional(),
});
export type StrategyCompareRequest = z.infer<typeof strategyCompareRequestSchema>;

export const skippedStrategySchema = z.object({
  strategy_id: registeredStrategyIdSchema,
  reason: skipReasonSchema,
});
export type SkippedStrategy = z.infer<typeof skippedStrategySchema>;

export const strategyFullPeriodMetricsSchema = z.object({
  cagr: decimal,
  sharpe: decimal,
  excess_sharpe: decimal.nullable(),
  max_drawdown: decimal,
  calmar: decimal.nullable(),
  turnover: decimal,
  total_costs: decimal,
  total_tax_paid: decimal,
  mean_lot_quantization_l1_drag: decimal,
  max_lot_quantization_l1_drag: decimal,
  halted_sell_rebalance_count: integerValue,
  unfilled_buy_order_count: integerValue,
  accounting_conservation_error: decimal,
});
export type StrategyFullPeriodMetrics = z.infer<
  typeof strategyFullPeriodMetricsSchema
>;

export const seedOneMillionSensitivitySchema = z.object({
  mean_lot_quantization_l1_drag: decimal,
  max_lot_quantization_l1_drag: decimal,
  lot_drag_warning: z.boolean(),
  cap_500k_compatible: z.boolean(),
  cap_750k_compatible: z.boolean(),
});
export type SeedOneMillionSensitivity = z.infer<
  typeof seedOneMillionSensitivitySchema
>;

export const walkForwardFoldSchema = z.object({
  fold_index: integerValue,
  test_start_date: isoDate,
  test_end_date: isoDate,
  cagr: decimal,
  excess_sharpe: decimal.nullable(),
  max_drawdown: decimal,
  turnover: decimal,
  total_tax_paid: decimal,
  mean_lot_quantization_l1_drag: decimal,
});
export type WalkForwardFold = z.infer<typeof walkForwardFoldSchema>;

export const walkForwardSummarySchema = z.object({
  total_folds: integerValue,
  positive_excess_sharpe_folds: integerValue,
  median_fold_cagr: decimal.nullable(),
  worst_fold_mdd: decimal.nullable(),
  folds: z.array(walkForwardFoldSchema),
});
export type WalkForwardSummary = z.infer<typeof walkForwardSummarySchema>;

export const strategyComparisonRowSchema = z.object({
  strategy_id: registeredStrategyIdSchema,
  strategy_family: strategyFamilySchema,
  status: strategyStatusSchema,
  max_active_positions: integerValue,
  max_single_weight_ppm: integerValue,
  full_period: strategyFullPeriodMetricsSchema,
  seed_1m: seedOneMillionSensitivitySchema,
  walk_forward: walkForwardSummarySchema.nullable(),
});
export type StrategyComparisonRow = z.infer<
  typeof strategyComparisonRowSchema
>;

export const strategyCompareResponseSchema = z.object({
  common_start_date: isoDate,
  common_end_date: isoDate,
  benchmark_instrument: z.string().min(1),
  profile_id: profileIdSchema,
  initial_capital_krw: integerValue,
  skipped_strategies: z.array(skippedStrategySchema).default([]),
  rows: z.array(strategyComparisonRowSchema),
});
export type StrategyCompareResponse = z.infer<
  typeof strategyCompareResponseSchema
>;

// ---------------------------------------------------------------------------
// Stock V2
// ---------------------------------------------------------------------------

export const stockStateSchema = z.enum([
  "REQUESTED",
  "VALIDATING",
  "BACKFILLING",
  "MATERIALIZING",
  "READY",
  "INSUFFICIENT_HISTORY",
  "FAILED",
  "DISABLED",
]);
export type StockState = z.infer<typeof stockStateSchema>;

export const stockUniverseEntrySchema = z.object({
  instrument_id: z.string().regex(/^\d{6}\.KRX$/),
  display_name: z.string(),
  state: stockStateSchema,
  generation: integerValue,
  last_observed_date: isoDate.nullable().optional(),
  observed_sessions: integerValue.optional().default(0),
  isolated_from_signals: z.boolean().optional().default(false),
  failure_code: z.string().nullable().optional(),
  retryable: z.boolean().optional().default(true),
  raw_manifest_sha256: z.string().nullable().optional(),
  parquet_sha256: z.string().nullable().optional(),
  created_at: z.string().optional(),
  updated_at: z.string().optional(),
});
export type StockUniverseEntry = z.infer<typeof stockUniverseEntrySchema>;

export const stockConditionSchema = z.enum(["Bullish", "Neutral", "Bearish"]);
export type StockCondition = z.infer<typeof stockConditionSchema>;

export const stockSignalRowSchema = z.object({
  instrument_id: z.string(),
  generation: integerValue.optional(),
  return_20: nullableMetric,
  return_60: nullableMetric,
  return_120: nullableMetric,
  volatility_20: decimal.optional(),
  volatility_60: decimal.optional(),
  volatility_120: nullableMetric,
  max_drawdown_120: nullableMetric,
  sma_20: decimal.optional(),
  sma_60: decimal.optional(),
  trend_20_60: decimal.optional(),
  average_volume_20: decimal.optional(),
  volume_ratio_20_60: decimal.optional(),
  average_trading_value_20: decimal.optional(),
  score: nullableMetric,
  rank: integerValue,
  condition: stockConditionSchema,
});
export type StockSignalRow = z.infer<typeof stockSignalRowSchema>;

export const stockExclusionSchema = z.object({
  instrument_id: z.string(),
  reason: z.string(),
});
export type StockExclusion = z.infer<typeof stockExclusionSchema>;

const stockSnapshotRawSchema = z.object({
  snapshot_id: z.string().optional(),
  as_of: isoDate,
  universe_sha256: z.string().optional(),
  content_sha256: z.string().optional(),
  published_at: z.string().optional(),
  rows: z.array(stockSignalRowSchema).optional(),
  rows_json: z.array(stockSignalRowSchema).optional(),
  exclusions: z.array(stockExclusionSchema).optional(),
  exclusions_json: z.array(stockExclusionSchema).optional(),
});

export const stockSnapshotSchema = stockSnapshotRawSchema.transform((raw) => ({
  snapshot_id: raw.snapshot_id ?? null,
  as_of: raw.as_of,
  content_sha256: raw.content_sha256 ?? null,
  published_at: raw.published_at ?? null,
  rows: raw.rows ?? raw.rows_json ?? [],
  exclusions: raw.exclusions ?? raw.exclusions_json ?? [],
}));
export type StockSnapshot = z.infer<typeof stockSnapshotSchema>;

export const stocksResponseSchema = z
  .object({
    universe: z.array(stockUniverseEntrySchema).optional(),
    stocks: z.array(stockUniverseEntrySchema).optional(),
    stock_universe: z.array(stockUniverseEntrySchema).optional(),
    latest_snapshot: stockSnapshotRawSchema.nullable().optional(),
    snapshot: stockSnapshotRawSchema.nullable().optional(),
    signal_snapshot: stockSnapshotRawSchema.nullable().optional(),
    exclusions: z.array(stockExclusionSchema).optional().default([]),
    price_semantics: z.string().optional(),
    warnings: z.array(z.string()).optional().default([]),
    active_limit: integerValue.optional(),
    max_active: integerValue.optional(),
  })
  .transform((raw) => {
    const snapshotRaw =
      raw.latest_snapshot ?? raw.snapshot ?? raw.signal_snapshot ?? null;
    const snapshot = snapshotRaw
      ? stockSnapshotSchema.parse(snapshotRaw)
      : null;
    const universe = raw.universe ?? raw.stocks ?? raw.stock_universe ?? [];
    return {
      universe,
      snapshot,
      exclusions:
        snapshot && snapshot.exclusions.length > 0
          ? snapshot.exclusions
          : raw.exclusions,
      price_semantics: raw.price_semantics ?? null,
      warnings: raw.warnings,
      active_limit: raw.max_active ?? raw.active_limit ?? 100,
    };
  });
export type StocksResponse = z.infer<typeof stocksResponseSchema>;

export const stockRegisterRequestSchema = z.object({
  instrument_id: z.string().regex(/^\d{6}\.KRX$/),
  display_name: z.string().trim().min(1),
});
export type StockRegisterRequest = z.infer<typeof stockRegisterRequestSchema>;

export const stockActionRequestSchema = z.object({
  action: z.enum(["retry", "disable"]),
});
export type StockActionRequest = z.infer<typeof stockActionRequestSchema>;

export const stockMutationResponseSchema = z.object({
  ok: z.boolean().optional(),
  instrument_id: z.string().optional(),
  state: stockStateSchema.optional(),
});
export type StockMutationResponse = z.infer<typeof stockMutationResponseSchema>;

const stockBarRawSchema = z
  .object({
    trading_date: isoDate.optional(),
    date: isoDate.optional(),
    open: decimal,
    high: decimal,
    low: decimal,
    close: decimal,
    volume: integerValue,
    trading_value: decimal.nullable().optional(),
  })
  .refine((bar) => bar.trading_date !== undefined || bar.date !== undefined, {
    message: "bar requires trading_date or date",
  });

export const stockBarSchema = stockBarRawSchema.transform((bar) => ({
  date: (bar.trading_date ?? bar.date) as string,
  open: bar.open,
  high: bar.high,
  low: bar.low,
  close: bar.close,
  volume: bar.volume,
  trading_value: bar.trading_value ?? null,
}));
export type StockBar = z.infer<typeof stockBarSchema>;

export const stockBarsResponseSchema = z
  .object({
    instrument_id: z.string().optional(),
    generation: integerValue.optional(),
    as_of: isoDate.nullable().optional(),
    bars: z.array(stockBarSchema).optional().default([]),
    latest: z.record(z.string(), z.unknown()).optional(),
    latest_indicators: z.record(z.string(), z.unknown()).optional(),
    indicators: z.record(z.string(), z.unknown()).optional(),
    row: z.record(z.string(), z.unknown()).optional(),
  })
  .transform((raw) => ({
    instrument_id: raw.instrument_id ?? null,
    generation: raw.generation ?? null,
    as_of: raw.as_of ?? null,
    bars: [...raw.bars].sort((a, b) => a.date.localeCompare(b.date)),
    latest:
      raw.latest ?? raw.latest_indicators ?? raw.row ?? raw.indicators ?? {},
  }));
export type StockBarsResponse = z.infer<typeof stockBarsResponseSchema>;

// ---------------------------------------------------------------------------
// VTS control, account, intents, legs
// ---------------------------------------------------------------------------

export const vtsPriceModeSchema = z.enum(["prior_close", "buffer_limit"]);
export type VtsPriceMode = z.infer<typeof vtsPriceModeSchema>;

export const vtsExecutionModeSchema = z.enum(["MANUAL_OTP", "SCHEDULED_AUTO"]);
export type VtsExecutionMode = z.infer<typeof vtsExecutionModeSchema>;

export const vtsControlSchema = z.object({
  kill_switch: z.boolean(),
  account_fingerprint: z.string().nullable().optional(),
  price_mode: vtsPriceModeSchema.optional().default("prior_close"),
  limit_buffer_bps: integerValue.optional().default(0),
  min_dispersed_nav_krw: integerValue.optional().default(5_000_000),
  max_concentrated_positions: integerValue.optional().default(3),
  max_account_nav_krw: integerValue.nullable().optional(),
  max_single_order_krw: integerValue.nullable().optional(),
  max_daily_turnover_bps: integerValue.nullable().optional(),
  max_daily_orders: integerValue.nullable().optional(),
  max_reference_gap_bps: integerValue.nullable().optional(),
  active_strategy_id: z.string().optional(),
  allowed_symbols_json: z.array(z.string()).optional().default([]),
  execution_mode: vtsExecutionModeSchema.optional().default("MANUAL_OTP"),
  last_auto_propose_date: isoDate.nullable().optional(),
  last_auto_propose_outcome: z.string().nullable().optional(),
  last_auto_propose_at: timestamp.nullable().optional(),
  last_auto_propose_notified_at: timestamp.nullable().optional(),
  updated_at: z.string().optional(),
});
export type VtsControl = z.infer<typeof vtsControlSchema>;

export const vtsControlPatchSchema = z.object({
  kill_switch: z.boolean().optional(),
  price_mode: vtsPriceModeSchema.optional(),
  limit_buffer_bps: z.number().int().min(0).max(500).optional(),
  min_dispersed_nav_krw: z.number().int().positive().optional(),
  max_concentrated_positions: z.number().int().min(1).max(11).optional(),
  max_account_nav_krw: z.number().int().positive().nullable().optional(),
  max_single_order_krw: z.number().int().positive().nullable().optional(),
  max_daily_turnover_bps: z.number().int().min(1).max(100_000).nullable().optional(),
  max_daily_orders: z.number().int().positive().nullable().optional(),
  max_reference_gap_bps: z.number().int().min(1).max(10_000).nullable().optional(),
  active_strategy_id: z.string().min(1).optional(),
  allowed_symbols: z.array(z.string()).optional(),
  execution_mode: vtsExecutionModeSchema.optional(),
  totp_code: z.string().regex(/^\d{6}$/).optional(),
});
export type VtsControlPatch = z.infer<typeof vtsControlPatchSchema>;

const vtsHoldingRawSchema = z.object({
  symbol: z.string(),
  name: z.string().optional().default(""),
  quantity: integerValue,
  orderable_quantity: integerValue.optional(),
  reference_price_krw: integerValue.nullable().optional(),
});

export const vtsHoldingSchema = vtsHoldingRawSchema.transform((holding) => ({
  symbol: holding.symbol,
  name: holding.name,
  quantity: holding.quantity,
  orderable_quantity: holding.orderable_quantity ?? holding.quantity,
  reference_price_krw: holding.reference_price_krw ?? null,
}));
export type VtsHolding = z.infer<typeof vtsHoldingSchema>;

const vtsAccountSnapshotRawSchema = z
  .object({
    snapshot_id: z.string().optional(),
    observed_at: z.string().optional().default(""),
    read_state: z.enum(["current", "stale", "unavailable"]).optional().default("unavailable"),
    net_asset_krw: integerValue.nullable().optional(),
    nass_amt: integerValue.nullable().optional(),
    deposit_krw: integerValue.nullable().optional(),
    holdings: z.array(vtsHoldingRawSchema).optional().default([]),
    holdings_json: z.array(vtsHoldingRawSchema).optional(),
    error_code: z.string().nullable().optional(),
  })
  .refine(
    (raw) => raw.net_asset_krw != null || raw.nass_amt != null,
    { message: "account snapshot requires net_asset_krw or nass_amt" },
  );

export const vtsAccountSnapshotSchema = vtsAccountSnapshotRawSchema.transform((raw) => ({
  snapshot_id: raw.snapshot_id ?? null,
  observed_at: raw.observed_at,
  read_state: raw.read_state,
  nass_amt: raw.nass_amt ?? raw.net_asset_krw ?? 0,
  deposit_krw: raw.deposit_krw ?? 0,
  holdings: (raw.holdings.length > 0 ? raw.holdings : (raw.holdings_json ?? [])).map(
    (holding) => ({
      symbol: holding.symbol,
      name: holding.name,
      quantity: holding.quantity,
      orderable_quantity: holding.orderable_quantity ?? holding.quantity,
      reference_price_krw: holding.reference_price_krw ?? null,
    }),
  ),
  error_code: raw.error_code ?? null,
}));
export type VtsAccountSnapshot = z.infer<typeof vtsAccountSnapshotSchema>;

export const vtsOrderLegSchema = z.object({
  leg_id: z.string(),
  intent_id: z.string(),
  sequence_no: integerValue,
  side: z.enum(["SELL", "BUY"]),
  symbol: z.string(),
  planned_qty: integerValue,
  limit_price_krw: integerValue,
  filled_qty: integerValue.optional().default(0),
  avg_fill_price_krw: decimal.nullable().optional(),
  cancelled_qty: integerValue.optional().default(0),
  remaining_qty: integerValue.optional().default(0),
  rejected_qty: integerValue.optional().default(0),
  state: z.string(),
  reconciliation_state: z.string().optional().default("not_required"),
  error_code: z.string().nullable().optional(),
  updated_at: z.string().optional(),
});
export type VtsOrderLeg = z.infer<typeof vtsOrderLegSchema>;

export const vtsOrderIntentSchema = z.object({
  intent_id: z.string(),
  publication_id: z.string().optional(),
  strategy_id: z.string().optional(),
  signal_source: z.string().optional(),
  approval_mode: z.string().optional(),
  as_of: isoDate.nullable().optional(),
  execution_date: isoDate.nullable().optional(),
  target_snapshot_sha256: z.string().optional(),
  price_mode: z.string().optional(),
  limit_buffer_bps: integerValue.optional(),
  status: z.string(),
  cancel_requested: z.boolean().optional().default(false),
  approved_at: z.string().optional(),
  claimed_at: z.string().nullable().optional(),
  completed_at: z.string().nullable().optional(),
  error_code: z.string().nullable().optional(),
  legs: z.array(vtsOrderLegSchema).optional().default([]),
});
export type VtsOrderIntent = z.infer<typeof vtsOrderIntentSchema>;

const vtsStateRawSchema = z.object({
  control: vtsControlSchema.optional(),
  vts_control: vtsControlSchema.optional(),
  latest_snapshot: vtsAccountSnapshotRawSchema.nullable().optional(),
  account: vtsAccountSnapshotRawSchema.nullable().optional(),
  snapshot: vtsAccountSnapshotRawSchema.nullable().optional(),
  vts_account_snapshot: vtsAccountSnapshotRawSchema.nullable().optional(),
  account_snapshots: z.array(vtsAccountSnapshotRawSchema).optional(),
  intents: z.array(vtsOrderIntentSchema).optional(),
  order_intents: z.array(vtsOrderIntentSchema).optional(),
  vts_order_intents: z.array(vtsOrderIntentSchema).optional(),
  legs: z.array(vtsOrderLegSchema).optional(),
  order_legs: z.array(vtsOrderLegSchema).optional(),
  vts_order_legs: z.array(vtsOrderLegSchema).optional(),
  vts_enabled: z.boolean().optional(),
});

export const vtsStateResponseSchema = vtsStateRawSchema.transform((raw) => {
  const control = raw.control ?? raw.vts_control ?? null;
  const accountRaw =
    raw.account ??
    raw.latest_snapshot ??
    raw.snapshot ??
    raw.vts_account_snapshot ??
    raw.account_snapshots?.[0] ??
    null;
  const account = accountRaw ? vtsAccountSnapshotSchema.parse(accountRaw) : null;
  const topLegs = raw.legs ?? raw.order_legs ?? raw.vts_order_legs ?? [];
  const intentsRaw = raw.intents ?? raw.order_intents ?? raw.vts_order_intents ?? [];
  const intents = intentsRaw.map((intent) => ({
    ...intent,
    legs:
      intent.legs.length > 0
        ? intent.legs
        : topLegs.filter((leg) => leg.intent_id === intent.intent_id),
  }));
  return {
    control,
    account,
    intents,
    vts_enabled: raw.vts_enabled ?? null,
  };
});
export type VtsState = z.infer<typeof vtsStateResponseSchema>;

export const vtsPreviewRequestSchema = z.object({
  publication_id: z.string().min(1),
  execution_date: isoDate,
});
export type VtsPreviewRequest = z.infer<typeof vtsPreviewRequestSchema>;

export const vtsPreviewLegSchema = z.object({
  instrument_id: z.string().optional(),
  symbol: z.string(),
  side: z.enum(["SELL", "BUY"]),
  planned_quantity: integerValue,
  limit_price_krw: integerValue,
  notional_krw: integerValue,
  sequence_no: integerValue.optional(),
});
export type VtsPreviewLeg = z.infer<typeof vtsPreviewLegSchema>;

const vtsGuardRawSchema = z.object({
  lot_quantization_guard_blocked: z.boolean().optional(),
  blocked: z.boolean().optional(),
  passed: z.boolean().optional(),
  min_dispersed_nav_krw: integerValue.optional(),
  max_concentrated_positions: integerValue.optional(),
  active_target_count: integerValue.optional(),
  account_nav_krw: integerValue.optional(),
});

const vtsPreviewRawSchema = z.object({
  plan: z
    .object({
      account_nav_krw: integerValue.nullable().optional(),
      state: z.string().nullable().optional(),
      legs: z.array(vtsPreviewLegSchema).optional().default([]),
    })
    .optional(),
  account_nav_krw: integerValue.nullable().optional(),
  state: z.string().nullable().optional(),
  legs: z.array(vtsPreviewLegSchema).optional(),
  allowed: z.boolean().optional(),
  block_reason: z.string().nullable().optional(),
  guard: vtsGuardRawSchema.optional(),
  guards: z
    .array(
      z.object({
        code: z.string(),
        passed: z.boolean().optional(),
        blocked: z.boolean().optional(),
        message: z.string().optional(),
      }),
    )
    .optional(),
  balance: vtsAccountSnapshotRawSchema.nullable().optional(),
});

export const vtsPreviewResponseSchema = vtsPreviewRawSchema.transform((raw) => {
  const legs = [...(raw.plan?.legs ?? raw.legs ?? [])].sort((a, b) => {
    if (a.side === b.side) {
      if (a.sequence_no !== undefined && b.sequence_no !== undefined) {
        return a.sequence_no - b.sequence_no;
      }
      return 0;
    }
    return a.side === "SELL" ? -1 : 1;
  });
  const guard = raw.guard;
  const guardFailed =
    raw.guards?.some((item) => item.passed === false || item.blocked === true) ??
    false;
  const guardBlocked =
    raw.block_reason === "lot_quantization_guard_blocked" ||
    guard?.lot_quantization_guard_blocked === true ||
    guard?.blocked === true ||
    guard?.passed === false ||
    guardFailed;
  const allowed =
    raw.allowed ?? (raw.block_reason == null && !guardBlocked);
  const rawState = raw.plan?.state ?? raw.state ?? null;
  const state =
    rawState === "PLANNED" || rawState === "Planned"
      ? "PLANNED"
      : rawState === "NO_TRADE" || rawState === "NoTrade"
        ? "NO_TRADE"
        : rawState ?? (allowed ? "NO_TRADE" : "BLOCKED");
  return {
    allowed,
    account_nav_krw:
      raw.plan?.account_nav_krw ?? raw.account_nav_krw ?? null,
    state,
    legs,
    block_reason: raw.block_reason ?? null,
    guard: {
      blocked: guardBlocked,
      lot_quantization_guard_blocked:
        guard?.lot_quantization_guard_blocked ?? false,
      min_dispersed_nav_krw: guard?.min_dispersed_nav_krw ?? null,
      max_concentrated_positions: guard?.max_concentrated_positions ?? null,
      active_target_count: guard?.active_target_count ?? null,
      account_nav_krw: guard?.account_nav_krw ?? null,
    },
    balance: raw.balance ? vtsAccountSnapshotSchema.parse(raw.balance) : null,
  };
});
export type VtsPreview = z.infer<typeof vtsPreviewResponseSchema>;

export const vtsIntentRequestSchema = z.object({
  publication_id: z.string().min(1),
  execution_date: isoDate,
  totp_code: z.string().regex(/^\d{6}$/),
});
export type VtsIntentRequest = z.infer<typeof vtsIntentRequestSchema>;

export const vtsIntentResponseSchema = z.preprocess(
  (value) => {
    if (
      value !== null &&
      typeof value === "object" &&
      "intent" in value &&
      value.intent !== null &&
      typeof value.intent === "object"
    ) {
      return (value as { intent: unknown }).intent;
    }
    return value;
  },
  z.object({
    intent_id: z.string().optional(),
    status: z.string().optional(),
    cancel_requested: z.boolean().optional(),
    legs: z.array(vtsOrderLegSchema).optional().default([]),
  }),
);
export type VtsIntentResponse = z.infer<typeof vtsIntentResponseSchema>;

export const vtsCancelResponseSchema = z.object({
  ok: z.boolean().optional(),
  intent_id: z.string().optional(),
  cancel_requested: z.boolean().optional(),
});

export const vtsControlResponseSchema = z.preprocess(
  (value) => {
    if (
      value !== null &&
      typeof value === "object" &&
      "control" in value &&
      value.control !== null &&
      typeof value.control === "object"
    ) {
      return (value as { control: unknown }).control;
    }
    if (
      value !== null &&
      typeof value === "object" &&
      "vts_control" in value &&
      value.vts_control !== null &&
      typeof value.vts_control === "object"
    ) {
      return (value as { vts_control: unknown }).vts_control;
    }
    return value;
  },
  vtsControlSchema.partial(),
);

// ---------------------------------------------------------------------------
// Manual live_journal
// ---------------------------------------------------------------------------

export const journalPlanRequestSchema = z.object({
  publication_id: z.string().min(1),
  account_type: z.enum(["isa", "kr_individual"]),
  cash_krw: z.number().int().nonnegative(),
  holdings: z.record(z.string(), z.number().int().nonnegative()),
  avg_cost_krw: z.record(z.string(), z.number().nonnegative()).optional(),
  cost_bps: z.number().int().min(0).max(10_000),
  limit_buffer_bps: z.number().int().min(0).max(9_999),
});
export type JournalPlanRequest = z.infer<typeof journalPlanRequestSchema>;

export const plannedOrderSchema = z.object({
  instrument_id: z.string(),
  symbol: z.string().optional(),
  side: z.enum(["SELL", "BUY"]),
  quantity: integerValue,
  requested_quantity: integerValue.optional(),
  reference_close_krw: integerValue.optional(),
  limit_price_krw: decimal,
  estimated_notional_krw: decimal.optional(),
  estimated_fee_krw: decimal.optional(),
  estimated_tax_krw: decimal.optional(),
  estimated_net_cash_krw: decimal.optional(),
});
export type PlannedOrder = z.infer<typeof plannedOrderSchema>;

export const orderSheetSchema = z.object({
  schema: z.string().optional(),
  tax_mode: z.string().optional(),
  buy_gate_rule: z.string().optional().default("halt_all_buys_until_all_sells_fill"),
  signal: z.record(z.string(), z.string()).optional(),
  assumptions: z.record(z.string(), z.string()).optional(),
  pretrade_nav_krw: decimal.optional(),
  initial_cash_krw: decimal.optional(),
  available_buy_cash_krw: decimal.optional(),
  remaining_cash_krw: decimal.optional(),
  estimated_sell_notional_krw: decimal.optional(),
  estimated_sell_fee_krw: decimal.optional(),
  estimated_sell_tax_krw: decimal.optional(),
  estimated_sell_net_proceeds_krw: decimal.optional(),
  estimated_buy_notional_krw: decimal.optional(),
  estimated_buy_fee_krw: decimal.optional(),
  estimated_total_fee_krw: decimal.optional(),
  estimated_total_tax_krw: decimal.optional(),
  planned_buy_notional_plus_fee_krw: decimal.optional(),
  planned_buy_within_available_cash: z.boolean().optional(),
  target_cash_ppm: integerValue.optional(),
  orders: z.array(plannedOrderSchema).optional().default([]),
  lot_quantization_l1_drag: decimal.optional(),
  lot_drag_warning: z.boolean().optional(),
  warnings: z.array(z.string()).optional().default([]),
});
export type OrderSheet = z.infer<typeof orderSheetSchema>;

export const manualFillInputSchema = z.object({
  instrument_id: z.string(),
  side: z.enum(["BUY", "SELL"]),
  filled_quantity: z.number().int().nonnegative(),
  avg_fill_price_krw: z.number().nonnegative(),
  actual_fee_krw: z.number().nonnegative(),
  actual_tax_krw: z.number().nonnegative(),
  session_open_krw: z.number().nonnegative().optional(),
});
export type ManualFillInput = z.infer<typeof manualFillInputSchema>;

export const journalReconcileRequestSchema = z.object({
  fills: z.array(manualFillInputSchema),
  session_opens: z.record(z.string(), z.number().nonnegative()).optional(),
});
export type JournalReconcileRequest = z.infer<typeof journalReconcileRequestSchema>;

export const reconciliationRowSchema = z.object({
  instrument_id: z.string(),
  side: z.enum(["BUY", "SELL"]),
  filled_quantity: integerValue,
  planned_quantity: integerValue,
  avg_fill_price_krw: decimal,
  actual_fee_krw: decimal.optional(),
  actual_tax_krw: decimal.optional(),
  slippage_vs_close_krw: decimal.optional(),
  slippage_vs_close_bps: decimal.nullable().optional(),
  session_open_krw: decimal.nullable().optional(),
  slippage_vs_open_krw: decimal.nullable().optional(),
  slippage_vs_open_bps: decimal.nullable().optional(),
});
export type ReconciliationRow = z.infer<typeof reconciliationRowSchema>;

const reconciliationRawSchema = z.object({
  schema: z.string().optional(),
  account_type: z.string().optional(),
  sell_phase_incomplete: z.boolean().optional().default(false),
  unfilled_sell_count: integerValue.optional().default(0),
  unfilled_buy_count: integerValue.optional().default(0),
  unfilled_order_count: integerValue.optional().default(0),
  buy_while_sell_incomplete_violation: z.boolean().optional().default(false),
  assumed_isa_15bp_cost_krw: decimal.optional(),
  actual_fee_krw: decimal.optional(),
  fee_vs_isa_15bp_diff_krw: decimal.optional(),
  fee_vs_isa_15bp_diff_bps: decimal.optional(),
  expected_tax_krw: decimal.optional(),
  actual_tax_krw: decimal.optional(),
  tax_diff_krw: decimal.optional(),
  realized_slippage_vs_close_krw: decimal.optional(),
  realized_slippage_vs_close_bps: decimal.optional(),
  realized_slippage_vs_open_krw: decimal.nullable().optional(),
  realized_slippage_vs_open_bps: decimal.nullable().optional(),
  total_actual_drag_krw: decimal.optional(),
  total_vs_isa_15bp_diff_krw: decimal.optional(),
  pretrade_nav_krw: decimal.optional(),
  ending_cash_krw: decimal.optional(),
  ending_nav_krw: decimal.optional(),
  market_pnl_krw: decimal.optional(),
  accounting_conservation_error_krw: decimal.optional(),
  post_fill_holdings: z.record(z.string(), integerValue).optional(),
  rows: z.array(reconciliationRowSchema).optional(),
  fill_reconciliations: z.array(reconciliationRowSchema).optional(),
});

export const reconciliationSchema = reconciliationRawSchema.transform((raw) => ({
  ...raw,
  rows:
    raw.rows && raw.rows.length > 0
      ? raw.rows
      : (raw.fill_reconciliations ?? []),
}));
export type Reconciliation = z.infer<typeof reconciliationSchema>;

const journalEntryRawSchema = z.object({
  journal_id: z.string(),
  publication_id: z.string().nullable().optional(),
  account_type: z.enum(["isa", "kr_individual"]).optional(),
  execution_date: isoDate.optional(),
  status: z.enum(["PLANNED", "RECONCILED"]).optional(),
  order_sheet: orderSheetSchema.optional(),
  order_sheet_json: orderSheetSchema.optional(),
  reconciliation: reconciliationSchema.nullable().optional(),
  reconciliation_json: reconciliationSchema.nullable().optional(),
  created_at: z.string().optional(),
  reconciled_at: z.string().nullable().optional(),
});

export const journalEntrySchema = z
  .preprocess(
    (value) => {
      if (
        value !== null &&
        typeof value === "object" &&
        "entry" in value &&
        value.entry !== null &&
        typeof value.entry === "object"
      ) {
        const outer = value as Record<string, unknown>;
        const inner = outer.entry as Record<string, unknown>;
        return {
          ...inner,
          order_sheet: outer.order_sheet ?? inner.order_sheet,
          reconciliation: outer.reconciliation ?? inner.reconciliation,
        };
      }
      return value;
    },
    journalEntryRawSchema,
  )
  .transform((raw) => ({
    journal_id: raw.journal_id,
    publication_id: raw.publication_id ?? null,
    account_type: raw.account_type ?? "isa",
    execution_date: raw.execution_date ?? "",
    status: raw.status ?? "PLANNED",
    order_sheet: raw.order_sheet ?? raw.order_sheet_json ?? null,
    reconciliation: raw.reconciliation ?? raw.reconciliation_json ?? null,
    created_at: raw.created_at ?? null,
    reconciled_at: raw.reconciled_at ?? null,
  }));
export type JournalEntry = z.infer<typeof journalEntrySchema>;

export const journalPlanResponseSchema = journalEntrySchema;

export const journalListResponseSchema = z
  .union([
    z.array(journalEntrySchema),
    z.object({
      entries: z.array(journalEntrySchema).optional(),
      journal_entries: z.array(journalEntrySchema).optional(),
      items: z.array(journalEntrySchema).optional(),
    }),
  ])
  .transform((raw) => {
    if (Array.isArray(raw)) {
      return raw;
    }
    return raw.entries ?? raw.journal_entries ?? raw.items ?? [];
  });
export type JournalListResponse = z.infer<typeof journalListResponseSchema>;

export const journalReconcileResponseSchema = z.preprocess(
  (value) => {
    if (value !== null && typeof value === "object") {
      const obj = value as Record<string, unknown>;
      if (obj.reconciliation != null) {
        return obj.reconciliation;
      }
      if (obj.reconciliation_json != null) {
        return obj.reconciliation_json;
      }
      if (obj.entry !== null && typeof obj.entry === "object") {
        const entry = obj.entry as Record<string, unknown>;
        return entry.reconciliation ?? entry.reconciliation_json ?? entry;
      }
    }
    return value;
  },
  reconciliationSchema,
);

// ---------------------------------------------------------------------------
// Ops status
// ---------------------------------------------------------------------------

export const collectorRunSchema = z.object({
  run_id: z.string(),
  scope: z.enum(["ETF11", "STOCK_V2", "ALL", "CORRECT_GENERATION"]),
  from_date: isoDate.nullable().optional(),
  to_date: isoDate.nullable().optional(),
  status: z.enum(["RUNNING", "SUCCEEDED", "HALTED_KSD", "FAILED"]),
  kis_get_count: integerValue.optional().default(0),
  ksd_halt_code: z.string().nullable().optional(),
  error_code: z.string().nullable().optional(),
  started_at: z.string().optional().default(""),
  finished_at: z.string().nullable().optional(),
});
export type CollectorRun = z.infer<typeof collectorRunSchema>;

export const backupRunSchema = z.object({
  backup_id: z.string(),
  backup_date_kst: isoDate,
  status: z.enum(["SUCCEEDED", "FAILED"]),
  pg_dump_sha256: z.string().nullable().optional(),
  pg_restore_verified: z.boolean().optional().default(false),
  files_sha256_verified: z.boolean().optional().default(false),
  total_backup_bytes: integerValue,
  free_disk_bytes: integerValue,
  pruned_sets: integerValue.optional().default(0),
  error_code: z.string().nullable().optional(),
  started_at: z.string().optional().default(""),
  finished_at: z.string().optional().default(""),
});
export type BackupRun = z.infer<typeof backupRunSchema>;

export const auditEventSchema = z.object({
  event_id: z.union([z.number().int(), z.string()]),
  category: z.enum(["AUTH", "OPS", "VTS", "JOURNAL"]),
  action: z.string(),
  outcome: z.enum(["OK", "DENIED", "FAILED"]),
  detail_code: z.string().nullable().optional(),
  created_at: z.string(),
});
export type AuditEvent = z.infer<typeof auditEventSchema>;

const freshnessBlockSchema = z.object({
  etf11_latest_date: isoDate.nullable().optional(),
  etf11_as_of: isoDate.nullable().optional(),
  stock_v2_latest_date: isoDate.nullable().optional(),
  stock_v2_as_of: isoDate.nullable().optional(),
  stock_v2_latest_t1_date: isoDate.nullable().optional(),
  backup_status: z.string().nullable().optional(),
  latest_backup_status: z.string().nullable().optional(),
  vts_kill_switch: z.boolean().nullable().optional(),
  kill_switch: z.boolean().nullable().optional(),
  vts_enabled: z.boolean().nullable().optional(),
});

const opsStatusRawSchema = z.object({
  collector_runs: z.array(collectorRunSchema).optional().default([]),
  backup_runs: z.array(backupRunSchema).optional().default([]),
  trading_calendar: z
    .object({
      latest_date: isoDate.nullable().optional(),
      latest_trading_date: isoDate.nullable().optional(),
    })
    .optional(),
  calendar_latest_date: isoDate.nullable().optional(),
  latest_trading_date: isoDate.nullable().optional(),
  etf11_latest_as_of: isoDate.nullable().optional(),
  etf11_latest_date: isoDate.nullable().optional(),
  etf11_as_of: isoDate.nullable().optional(),
  stock_v2_latest_as_of: isoDate.nullable().optional(),
  stock_v2_latest_date: isoDate.nullable().optional(),
  stock_v2_as_of: isoDate.nullable().optional(),
  stock_v2_latest_t1_date: isoDate.nullable().optional(),
  backup_status: z.string().nullable().optional(),
  vts_kill_switch: z.boolean().nullable().optional(),
  vts_enabled: z.boolean().nullable().optional(),
  freshness: freshnessBlockSchema.optional(),
  etf11: z
    .object({
      latest_date: isoDate.nullable().optional(),
      as_of: isoDate.nullable().optional(),
    })
    .optional(),
  stock_v2: z
    .object({
      latest_date: isoDate.nullable().optional(),
      as_of: isoDate.nullable().optional(),
      latest_t1_date: isoDate.nullable().optional(),
    })
    .optional(),
  backup: z
    .object({
      status: z.string().nullable().optional(),
      latest_status: z.string().nullable().optional(),
    })
    .optional(),
  vts: z
    .object({
      kill_switch: z.boolean().nullable().optional(),
      enabled: z.boolean().optional(),
    })
    .optional(),
  audit_events: z.array(auditEventSchema).optional().default([]),
  health: z
    .object({
      status: z.string().optional(),
      db_ok: z.boolean().optional(),
      ok: z.boolean().optional(),
    })
    .optional(),
});

export const opsStatusResponseSchema = opsStatusRawSchema.transform((raw) => {
  const latestBackup = raw.backup_runs[0] ?? null;
  const freshness = raw.freshness;
  return {
    collector_runs: raw.collector_runs,
    backup_runs: raw.backup_runs,
    audit_events: raw.audit_events,
    latest_trading_date:
      raw.latest_trading_date ??
      raw.calendar_latest_date ??
      raw.trading_calendar?.latest_date ??
      raw.trading_calendar?.latest_trading_date ??
      null,
    etf11_latest_date:
      raw.etf11_latest_as_of ??
      raw.etf11_latest_date ??
      raw.etf11_as_of ??
      freshness?.etf11_latest_date ??
      freshness?.etf11_as_of ??
      raw.etf11?.latest_date ??
      raw.etf11?.as_of ??
      null,
    stock_v2_latest_date:
      raw.stock_v2_latest_as_of ??
      raw.stock_v2_latest_date ??
      raw.stock_v2_as_of ??
      raw.stock_v2_latest_t1_date ??
      freshness?.stock_v2_latest_date ??
      freshness?.stock_v2_as_of ??
      freshness?.stock_v2_latest_t1_date ??
      raw.stock_v2?.latest_t1_date ??
      raw.stock_v2?.latest_date ??
      raw.stock_v2?.as_of ??
      null,
    backup_status:
      raw.backup_status ??
      freshness?.backup_status ??
      freshness?.latest_backup_status ??
      raw.backup?.status ??
      raw.backup?.latest_status ??
      latestBackup?.status ??
      null,
    vts_kill_switch:
      raw.vts_kill_switch ??
      freshness?.vts_kill_switch ??
      freshness?.kill_switch ??
      raw.vts?.kill_switch ??
      null,
    vts_enabled:
      raw.vts_enabled ??
      freshness?.vts_enabled ??
      raw.vts?.enabled ??
      null,
    health: raw.health ?? null,
  };
});
export type OpsStatus = z.infer<typeof opsStatusResponseSchema>;
