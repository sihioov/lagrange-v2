import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  ApiContractError,
  ApiError,
  clearCsrfToken,
  compareStrategies,
  createVtsIntent,
  fetchOpsStatus,
  fetchRecommendation,
  fetchStrategies,
  fetchStockBars,
  fetchStocks,
  fetchVtsState,
  getCsrfToken,
  login,
  patchVtsControl,
  previewVts,
  runSimulation,
  setCsrfToken,
} from "./client";

const fetchMock = vi.fn<
  (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>
>();

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function lastCall(): { url: string; init: RequestInit | undefined } {
  const call = fetchMock.mock.calls[fetchMock.mock.calls.length - 1];
  if (!call) {
    throw new Error("fetch was not called");
  }
  return { url: String(call[0]), init: call[1] };
}

beforeEach(() => {
  clearCsrfToken();
  fetchMock.mockReset();
  vi.stubGlobal("fetch", fetchMock);
});

afterEach(() => {
  vi.unstubAllGlobals();
  clearCsrfToken();
});

describe("auth and CSRF", () => {
  it("logs in with credentials include and keeps the CSRF token in memory", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        expires_at: "2026-12-24T00:00:00Z",
        csrf_token: "csrf-login-token",
      }),
    );

    const response = await login("owner-password", "123456");

    expect(response.csrf_token).toBe("csrf-login-token");
    expect(getCsrfToken()).toBe("csrf-login-token");
    const { url, init } = lastCall();
    expect(url).toBe("/api/v1/auth/login");
    expect(init?.method).toBe("POST");
    expect(init?.credentials).toBe("include");
    expect(new Headers(init?.headers).has("X-CSRF-Token")).toBe(false);
    expect(JSON.parse(String(init?.body))).toEqual({
      password: "owner-password",
      totp_code: "123456",
    });
  });

  it("attaches X-CSRF-Token and credentials include on mutating requests", async () => {
    setCsrfToken("csrf-abc-123");
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        metrics: {
          cagr: "0.12",
          sharpe: 1.1,
          max_drawdown: "0.08",
          ending_nav: "12000000.0",
          total_costs: "15000",
          total_tax_paid: "25000",
          mean_lot_quantization_l1_drag: "0.012",
        },
        daily_nav: [],
        rebalances: [],
      }),
    );

    await runSimulation({
      strategy_id: "buy_and_hold",
      profile_id: "isa_15bp_buf200",
      initial_capital_krw: 10_000_000,
      monthly_inflow_krw: 0,
    });

    const { url, init } = lastCall();
    expect(url).toBe("/api/v1/etf11/simulations");
    expect(init?.method).toBe("POST");
    expect(init?.credentials).toBe("include");
    expect(new Headers(init?.headers).get("X-CSRF-Token")).toBe("csrf-abc-123");
    expect(JSON.parse(String(init?.body))).toMatchObject({
      strategy_id: "buy_and_hold",
      profile_id: "isa_15bp_buf200",
    });
  });

  it("attaches X-CSRF-Token on PATCH control changes", async () => {
    setCsrfToken("csrf-patch-token");
    fetchMock.mockResolvedValueOnce(jsonResponse({ ok: true }));

    await patchVtsControl({ kill_switch: true });

    const { url, init } = lastCall();
    expect(url).toBe("/api/v1/vts/control");
    expect(init?.method).toBe("PATCH");
    expect(init?.credentials).toBe("include");
    expect(new Headers(init?.headers).get("X-CSRF-Token")).toBe("csrf-patch-token");
  });

  it("does not attach CSRF to GET requests but still sends credentials", async () => {
    setCsrfToken("csrf-read-token");
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        as_of: "2026-12-22",
        targets_json: [],
        cash_weight_ppm: 1_000_000,
        portfolio_reasons: [],
        available_dates: ["2026-12-22"],
      }),
    );

    await fetchRecommendation("trend_following", "2026-12-22");

    const { url, init } = lastCall();
    expect(url).toBe(
      "/api/v1/etf11/recommendations?strategy=trend_following&as_of=2026-12-22",
    );
    expect(init?.method).toBe("GET");
    expect(init?.credentials).toBe("include");
    expect(new Headers(init?.headers).has("X-CSRF-Token")).toBe(false);
  });

  it("maps API error responses to ApiError with the machine code", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({ code: "ACCOUNT_LOCKED", message: "locked" }, 423),
    );

    await expect(login("wrong", "000000")).rejects.toMatchObject({
      name: "ApiError",
      code: "ACCOUNT_LOCKED",
      status: 423,
    });
  });

  it("rejects malformed TOTP codes before sending a request", async () => {
    await expect(
      createVtsIntent({
        publication_id: "pub-1",
        execution_date: "2026-12-23",
        totp_code: "12",
      }),
    ).rejects.toBeInstanceOf(Error);
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("zod response contracts", () => {
  it("parses and normalizes ETF11 recommendation payloads", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        publication_id: "pub-1",
        as_of: "2026-12-22",
        strategy_id: "trend_following",
        strategy_version: "1.0.0",
        targets: [
          {
            instrument_id: "069500.KRX",
            rank: 1,
            score: "0.1234",
            target_weight_ppm: 1_000_000,
            close_krw: "38500",
            reasons: [
              {
                code: "TREND_POSITIVE",
                params: { fast: 50, slow: 200 },
                text_ko: "상승 추세",
                text_en: "uptrend",
              },
            ],
          },
        ],
        cash_weight_ppm: 0,
        portfolio_reasons: [{ code: "TREND_POSITIVE", params: { fast: "50", slow: "200" } }],
        target_snapshot_sha256: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        available_dates: ["2026-12-22", "2026-12-19"],
      }),
    );

    const recommendation = await fetchRecommendation("trend_following");

    expect(recommendation.publication_id).toBe("pub-1");
    expect(recommendation.targets).toHaveLength(1);
    expect(recommendation.targets[0]?.weight_ppm).toBe(1_000_000);
    expect(recommendation.targets[0]?.close_krw).toBe(38500);
    expect(recommendation.targets[0]?.reasons[0]?.params).toEqual({
      fast: "50",
      slow: "200",
    });
    expect(recommendation.portfolio_reasons[0]?.code).toBe("TREND_POSITIVE");
    expect(recommendation.available_dates).toEqual(["2026-12-22", "2026-12-19"]);
  });

  it("rejects recommendation payloads that violate the contract", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        as_of: "2026-12-22",
        targets_json: [{ instrument_id: "069500.KRX", weight_ppm: "not-a-number" }],
        cash_weight_ppm: 0,
        portfolio_reasons: [],
        available_dates: [],
      }),
    );

    await expect(fetchRecommendation("buy_and_hold")).rejects.toBeInstanceOf(
      ApiContractError,
    );
  });

  it("parses simulation responses with string FixedPoint values", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        metrics: {
          cagr: "0.123",
          annualized_volatility: "0.15",
          sharpe: 1.25,
          max_drawdown: "0.08",
          ending_nav: "12345678.9",
          total_costs: "1000.5",
          total_tax_paid: "2000",
          mean_lot_quantization_l1_drag: "0.0123",
        },
        daily_nav: [
          {
            session_date: "2026-01-02",
            nav: "10000000.0",
            daily_return: 0,
            rebalance: false,
          },
        ],
        rebalances: [
          {
            execution_date: "2026-01-02",
            pretrade_nav: "10000000.0",
            total_costs: "1000.5",
            total_tax_paid: "0",
            lot_quantization_l1_drag: "0.0123",
            buy_phase_halted: false,
            sell_phase_incomplete: false,
          },
        ],
      }),
    );

    const simulation = await runSimulation({
      strategy_id: "equal_weight",
      profile_id: "kr_individual_buf200",
    });

    expect(simulation.metrics.cagr).toBeCloseTo(0.123);
    expect(simulation.metrics.total_tax_paid).toBe(2000);
    expect(simulation.metrics.mean_lot_quantization_l1_drag).toBeCloseTo(0.0123);
    expect(simulation.daily_nav[0]).toMatchObject({
      date: "2026-01-02",
      nav: 10_000_000,
    });
    expect(simulation.rebalances[0]?.execution_date).toBe("2026-01-02");
  });

  it("parses stock bars and rejects bars missing OHLC fields", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        instrument_id: "005930.KRX",
        bars: [
          {
            trading_date: "2026-01-02",
            open: "100",
            high: "110",
            low: "99",
            close: "105",
            volume: 1000,
          },
        ],
      }),
    );

    const bars = await fetchStockBars("005930.KRX");
    expect(bars.bars[0]).toMatchObject({
      date: "2026-01-02",
      open: 100,
      high: 110,
      low: 99,
      close: 105,
      volume: 1000,
    });

    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        instrument_id: "005930.KRX",
        bars: [{ trading_date: "2026-01-02", open: "100", high: "110", low: "99" }],
      }),
    );
    await expect(fetchStockBars("005930.KRX")).rejects.toBeInstanceOf(
      ApiContractError,
    );
  });

  it("parses VTS state and strips broker order identifiers", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        control: {
          kill_switch: true,
          price_mode: "prior_close",
          limit_buffer_bps: 0,
          min_dispersed_nav_krw: 5_000_000,
          max_concentrated_positions: 3,
        },
        latest_snapshot: {
          observed_at: "2026-12-23T06:00:00Z",
          read_state: "current",
          net_asset_krw: 6_000_000,
          deposit_krw: 1_000_000,
          holdings_json: [
            {
              symbol: "069500",
              name: "KODEX 200",
              quantity: 10,
              orderable_quantity: 10,
              reference_price_krw: 38_000,
            },
          ],
        },
        intents: [
          {
            intent_id: "intent-1",
            status: "APPROVED",
            legs: [
              {
                leg_id: "leg-1",
                intent_id: "intent-1",
                sequence_no: 1,
                side: "SELL",
                symbol: "069500",
                planned_qty: 5,
                limit_price_krw: 38_000,
                state: "PENDING",
                broker_order_no: "1234567890",
                broker_branch_no: "12345",
                broker_order_date: "2026-12-23",
                broker_order_time: "090000",
              },
            ],
          },
        ],
        vts_enabled: true,
      }),
    );

    const state = await fetchVtsState();

    expect(state.control?.kill_switch).toBe(true);
    expect(state.account?.nass_amt).toBe(6_000_000);
    expect(state.intents[0]?.legs[0]?.symbol).toBe("069500");
    const serialized = JSON.stringify(state);
    expect(serialized).not.toContain("1234567890");
    expect(serialized).not.toContain("broker_order_no");
    expect(serialized).not.toContain("broker_branch_no");
  });

  it("parses the registered strategy list from /api/v1/strategies", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        strategies: [
          {
            strategy_id: "relative_momentum",
            engine_kind: "RUST_BUILTIN",
            strategy_family: "ETF11_BASELINE",
            strategy_version: "1.0.0",
            display_name_ko: "상대 모멘텀",
            display_name_en: "Relative Momentum",
            status: "VTS_ELIGIBLE",
            rebalance_cadence: "MONTHLY_LAST_BDAY",
            allowed_universe: ["069500.KRX", "102110.KRX"],
            allowed_universe_sha256: `sha256:${"a".repeat(64)}`,
            max_active_positions: 3,
            max_single_weight_ppm: 333_300,
            min_recommended_nav_krw: 1_000_000,
            return_basis: "PRICE_RETURN_ONLY",
          },
        ],
      }),
    );

    const strategies = await fetchStrategies();
    const { url, init } = lastCall();
    expect(url).toBe("/api/v1/strategies");
    expect(init?.method).toBe("GET");
    expect(strategies).toHaveLength(1);
    expect(strategies[0]).toMatchObject({
      strategy_id: "relative_momentum",
      status: "VTS_ELIGIBLE",
      rebalance_cadence: "MONTHLY_LAST_BDAY",
      max_single_weight_ppm: 333_300,
    });
    expect(strategies[0]?.allowed_universe).toEqual(["069500.KRX", "102110.KRX"]);
  });

  it("parses extended VTS control binding and auto-propose fields", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        control: {
          kill_switch: false,
          active_strategy_id: "relative_momentum",
          allowed_symbols_json: ["069500.KRX", "102110.KRX"],
          execution_mode: "SCHEDULED_AUTO",
          last_auto_propose_date: "2026-12-23",
          last_auto_propose_outcome: "BLOCKED_KILL_SWITCH",
          last_auto_propose_at: "2026-12-23T08:40:00Z",
          last_auto_propose_notified_at: null,
        },
        intents: [
          {
            intent_id: "intent-1",
            strategy_id: "relative_momentum",
            signal_source: "RULE_ENGINE",
            approval_mode: "MANUAL_OTP",
            status: "APPROVED",
          },
        ],
      }),
    );

    const state = await fetchVtsState();
    expect(state.control?.active_strategy_id).toBe("relative_momentum");
    expect(state.control?.allowed_symbols_json).toEqual(["069500.KRX", "102110.KRX"]);
    expect(state.control?.execution_mode).toBe("SCHEDULED_AUTO");
    expect(state.control?.last_auto_propose_date).toBe("2026-12-23");
    expect(state.control?.last_auto_propose_outcome).toBe("BLOCKED_KILL_SWITCH");
    expect(state.control?.last_auto_propose_at).toBe("2026-12-23T08:40:00Z");
    expect(state.control?.last_auto_propose_notified_at).toBeNull();
    expect(state.intents[0]?.approval_mode).toBe("MANUAL_OTP");
    expect(state.intents[0]?.signal_source).toBe("RULE_ENGINE");

    fetchMock.mockResolvedValueOnce(jsonResponse({ control: { kill_switch: false } }));
    const defaults = await fetchVtsState();
    expect(defaults.control?.allowed_symbols_json).toEqual([]);
    expect(defaults.control?.execution_mode).toBe("MANUAL_OTP");
  });

  it("parses the Stock V2 list payload with latest_snapshot and rows_json", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        universe: [
          {
            instrument_id: "005930.KRX",
            display_name: "Samsung Electronics",
            state: "READY",
            generation: 2,
            last_observed_date: "2026-12-22",
            observed_sessions: 261,
            isolated_from_signals: true,
            failure_code: "INCREMENTAL_OVERLAP_CHANGED",
            retryable: true,
            raw_manifest_sha256: null,
            parquet_sha256: null,
          },
        ],
        latest_snapshot: {
          snapshot_id: "snap-1",
          as_of: "2026-12-22",
          universe_sha256: "sha256:bbbb",
          content_sha256: "sha256:cccc",
          rows_json: [
            {
              instrument_id: "005930.KRX",
              generation: 2,
              return_20: 0.03,
              return_60: 0.1,
              return_120: 0.2,
              volatility_120: 0.3,
              max_drawdown_120: -0.1,
              score: 0.85,
              rank: 1,
              condition: "Bullish",
            },
          ],
          exclusions_json: [
            { instrument_id: "000660.KRX", reason: "STALE" },
          ],
          published_at: "2026-12-23T00:00:00Z",
        },
        max_active: 100,
        warning: { fid_org_adj_prc: 1 },
      }),
    );

    const stocks = await fetchStocks();
    expect(stocks.universe).toHaveLength(1);
    expect(stocks.universe[0]?.generation).toBe(2);
    expect(stocks.universe[0]?.isolated_from_signals).toBe(true);
    expect(stocks.active_limit).toBe(100);
    expect(stocks.snapshot?.as_of).toBe("2026-12-22");
    expect(stocks.snapshot?.rows[0]).toMatchObject({
      instrument_id: "005930.KRX",
      rank: 1,
      condition: "Bullish",
    });
    expect(stocks.exclusions[0]).toEqual({
      instrument_id: "000660.KRX",
      reason: "STALE",
    });
  });

  it("parses VTS preview states and null NAV on blocked previews", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        publication_id: "pub-1",
        strategy_id: "buy_and_hold",
        as_of: "2026-12-22",
        execution_date: "2026-12-23",
        kill_switch: true,
        price_mode: "prior_close",
        limit_buffer_bps: 0,
        allowed: false,
        block_reason: "kill_switch_active",
        account_nav_krw: null,
        state: null,
        legs: [],
        zero_broker_calls: true,
      }),
    );

    const preview = await previewVts({
      publication_id: "pub-1",
      execution_date: "2026-12-23",
    });
    expect(preview.allowed).toBe(false);
    expect(preview.block_reason).toBe("kill_switch_active");
    expect(preview.account_nav_krw).toBeNull();
    expect(preview.state).toBe("BLOCKED");
    expect(preview.legs).toHaveLength(0);

    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        allowed: true,
        block_reason: null,
        account_nav_krw: 6_000_000,
        state: "PLANNED",
        legs: [
          {
            instrument_id: "069500.KRX",
            symbol: "069500",
            side: "BUY",
            planned_quantity: 10,
            limit_price_krw: 38_000,
            notional_krw: 380_000,
          },
          {
            instrument_id: "114260.KRX",
            symbol: "114260",
            side: "SELL",
            planned_quantity: 5,
            limit_price_krw: 55_000,
            notional_krw: 275_000,
          },
        ],
      }),
    );

    const planned = await previewVts({
      publication_id: "pub-1",
      execution_date: "2026-12-23",
    });
    expect(planned.allowed).toBe(true);
    expect(planned.state).toBe("PLANNED");
    expect(planned.account_nav_krw).toBe(6_000_000);
    expect(planned.legs.map((leg) => leg.side)).toEqual(["SELL", "BUY"]);
  });

  it("parses ops status freshness fields from the API contract", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        calendar_latest_date: "2026-12-22",
        etf11_latest_as_of: "2026-12-22",
        stock_v2_latest_as_of: "2026-12-22",
        latest_stock_signal_snapshot: null,
        collector_runs: [
          {
            run_id: "run-1",
            scope: "ALL",
            from_date: "2026-12-22",
            to_date: "2026-12-22",
            status: "HALTED_KSD",
            kis_get_count: 42,
            ksd_halt_code: "KSD_PAGE_LIMIT",
            error_code: null,
            started_at: "2026-12-22T16:45:00Z",
            finished_at: "2026-12-22T16:50:00Z",
          },
        ],
        backup_runs: [
          {
            backup_id: "backup-1",
            backup_date_kst: "2026-12-22",
            status: "SUCCEEDED",
            pg_dump_sha256: null,
            pg_restore_verified: true,
            files_sha256_verified: true,
            total_backup_bytes: 1_000_000_000,
            free_disk_bytes: 40_000_000_000,
            pruned_sets: 1,
            error_code: null,
            started_at: "2026-12-22T17:15:00Z",
            finished_at: "2026-12-22T17:20:00Z",
          },
        ],
        audit_events: [
          {
            event_id: 1,
            category: "AUTH",
            action: "LOGIN_OK",
            outcome: "OK",
            detail_code: null,
            created_at: "2026-12-22T08:00:00Z",
          },
        ],
      }),
    );

    const ops = await fetchOpsStatus();
    expect(ops.latest_trading_date).toBe("2026-12-22");
    expect(ops.etf11_latest_date).toBe("2026-12-22");
    expect(ops.stock_v2_latest_date).toBe("2026-12-22");
    expect(ops.backup_status).toBe("SUCCEEDED");
    expect(ops.collector_runs[0]?.ksd_halt_code).toBe("KSD_PAGE_LIMIT");
    expect(ops.audit_events[0]?.action).toBe("LOGIN_OK");
  });

  it("posts Pack A strategy comparison with CSRF and keeps null metrics distinct", async () => {
    setCsrfToken("csrf-compare-token");
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        common_start_date: "2018-09-12",
        common_end_date: "2026-12-24",
        benchmark_instrument: "153130.KRX",
        profile_id: "isa_15bp_buf200",
        initial_capital_krw: 10_000_000,
        skipped_strategies: [
          { strategy_id: "baa_g4_top2_kr", reason: "MISSING_CURATED_BARS" },
        ],
        rows: [
          {
            strategy_id: "vaa_g4_top2_kr",
            strategy_family: "GLOBAL_DAA_ETF",
            status: "SHADOW",
            max_active_positions: 2,
            max_single_weight_ppm: 495_000,
            full_period: {
              cagr: 0.12,
              sharpe: 1.1,
              excess_sharpe: null,
              max_drawdown: 0.08,
              calmar: null,
              turnover: 0.5,
              total_costs: 12_000,
              total_tax_paid: 23_000,
              mean_lot_quantization_l1_drag: 0.02,
              max_lot_quantization_l1_drag: 0.04,
              halted_sell_rebalance_count: 0,
              unfilled_buy_order_count: 0,
              accounting_conservation_error: 0.0000001,
            },
            seed_1m: {
              mean_lot_quantization_l1_drag: 0.03,
              max_lot_quantization_l1_drag: 0.07,
              lot_drag_warning: true,
              cap_500k_compatible: false,
              cap_750k_compatible: true,
            },
            walk_forward: {
              total_folds: 2,
              positive_excess_sharpe_folds: 1,
              median_fold_cagr: null,
              worst_fold_mdd: 0.11,
              folds: [
                {
                  fold_index: 0,
                  test_start_date: "2022-10-03",
                  test_end_date: "2023-09-27",
                  cagr: 0.05,
                  excess_sharpe: null,
                  max_drawdown: 0.11,
                  turnover: 0.4,
                  total_tax_paid: 5_000,
                  mean_lot_quantization_l1_drag: 0.02,
                },
              ],
            },
          },
          {
            strategy_id: "vol_target_global_kr",
            strategy_family: "GLOBAL_DAA_ETF",
            status: "VTS_ELIGIBLE",
            max_active_positions: 3,
            max_single_weight_ppm: 450_000,
            full_period: {
              cagr: 0.1,
              sharpe: 0.9,
              excess_sharpe: 0.5,
              max_drawdown: 0.09,
              calmar: 1.2,
              turnover: 0.6,
              total_costs: 11_000,
              total_tax_paid: 21_000,
              mean_lot_quantization_l1_drag: 0.01,
              max_lot_quantization_l1_drag: 0.03,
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
          },
        ],
      }),
    );

    const response = await compareStrategies({
      strategy_ids: ["vaa_g4_top2_kr", "vol_target_global_kr"],
      profile_id: "isa_15bp_buf200",
      initial_capital_krw: 10_000_000,
      include_walk_forward: true,
    });

    const { url, init } = lastCall();
    expect(url).toBe("/api/v1/strategies/compare");
    expect(init?.method).toBe("POST");
    expect(init?.credentials).toBe("include");
    expect(new Headers(init?.headers).get("X-CSRF-Token")).toBe(
      "csrf-compare-token",
    );
    expect(JSON.parse(String(init?.body))).toMatchObject({
      strategy_ids: ["vaa_g4_top2_kr", "vol_target_global_kr"],
      profile_id: "isa_15bp_buf200",
      initial_capital_krw: 10_000_000,
      include_walk_forward: true,
    });
    expect(response.skipped_strategies).toEqual([
      { strategy_id: "baa_g4_top2_kr", reason: "MISSING_CURATED_BARS" },
    ]);
    expect(response.rows).toHaveLength(2);
    expect(response.rows[0]?.full_period.excess_sharpe).toBeNull();
    expect(response.rows[0]?.full_period.calmar).toBeNull();
    expect(response.rows[0]?.walk_forward?.median_fold_cagr).toBeNull();
    expect(response.rows[0]?.walk_forward?.folds[0]?.excess_sharpe).toBeNull();
    expect(response.rows[0]?.seed_1m.lot_drag_warning).toBe(true);
    expect(response.rows[0]?.full_period.max_drawdown).toBe(0.08);
    expect(response.rows[0]?.walk_forward?.worst_fold_mdd).toBe(0.11);
    expect(response.rows[0]?.walk_forward?.folds[0]?.max_drawdown).toBe(0.11);
    expect(response.rows[1]?.full_period.max_drawdown).toBe(0.09);
    expect(response.rows[1]?.walk_forward).toBeNull();
    expect(response.rows[1]?.status).toBe("VTS_ELIGIBLE");
  });

  it("accepts Pack A registered strategy ids for recommendations and simulations", async () => {
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        as_of: "2026-12-24",
        targets_json: [],
        cash_weight_ppm: 1_000_000,
        portfolio_reasons: [],
        available_dates: [],
      }),
    );
    await fetchRecommendation("vaa_g4_top2_kr");
    expect(lastCall().url).toBe(
      "/api/v1/etf11/recommendations?strategy=vaa_g4_top2_kr",
    );

    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        metrics: {
          cagr: 0.1,
          sharpe: 0.9,
          max_drawdown: 0.05,
          ending_nav: 11_000_000,
          total_costs: 1_000,
          total_tax_paid: 2_000,
          mean_lot_quantization_l1_drag: 0.01,
        },
        daily_nav: [],
        rebalances: [],
      }),
    );
    await runSimulation({
      strategy_id: "vol_target_global_kr",
      profile_id: "kr_individual_buf200",
      initial_capital_krw: 1_000_000,
      monthly_inflow_krw: 0,
    });
    const { url, init } = lastCall();
    expect(url).toBe("/api/v1/etf11/simulations");
    expect(JSON.parse(String(init?.body))).toMatchObject({
      strategy_id: "vol_target_global_kr",
      profile_id: "kr_individual_buf200",
    });
  });
});
