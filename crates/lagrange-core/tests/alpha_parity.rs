use std::collections::{BTreeMap, BTreeSet};

use chrono::Datelike;
use lagrange_core::domain::{DailyBar, InstrumentId, KR_ETF_CORE_INSTRUMENTS, Price, TradingDate};
use lagrange_core::etf11::{Etf11Panel, Etf11StrategyId, compute_etf11_target};
use lagrange_core::ledger::{AccountProfile, PlannedTarget, simulate_etf11};
use sha2::{Digest, Sha256};

const SESSIONS_TXT: &str = include_str!("fixtures/xkrx_sessions.txt");

fn build_aq04a_synthetic_panel() -> (
    Vec<TradingDate>,
    Etf11Panel,
    BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>>,
) {
    let sessions: Vec<TradingDate> = SESSIONS_TXT
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| TradingDate::parse(line).expect("valid xkrx session"))
        .collect();
    assert_eq!(sessions.len(), 2452);

    let mut by_symbol: BTreeMap<InstrumentId, Vec<DailyBar>> = BTreeMap::new();
    let mut by_date: BTreeMap<TradingDate, BTreeMap<InstrumentId, DailyBar>> = BTreeMap::new();

    for (symbol_index, canonical) in KR_ETF_CORE_INSTRUMENTS.iter().enumerate() {
        let instrument = InstrumentId::parse(canonical).expect("valid etf11 id");
        let mut previous: i64 = (100 + symbol_index as i64 * 17) * 10_000;
        let mut series = Vec::with_capacity(sessions.len());

        for (index, &session) in sessions.iter().enumerate() {
            let mut hasher = Sha256::new();
            hasher.update(format!("aq04a-v1:{index}:{symbol_index}").as_bytes());
            let digest = hasher.finalize();

            let d0 = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) as i64;
            let d1 = u32::from_be_bytes([digest[4], digest[5], digest[6], digest[7]]) as i64;
            let d2 = u32::from_be_bytes([digest[8], digest[9], digest[10], digest[11]]) as u64;

            let daily_tenths_bps = 30 + (d0 % 1201) - 600;
            let opening_tenths_bps = (d1 % 201) - 100;

            let opening = ((previous * (100_000 + opening_tenths_bps) + 50_000) / 100_000).max(1);
            let close = ((previous * (100_000 + daily_tenths_bps) + 50_000) / 100_000).max(1);
            let volume = 100_000 + (d2 % 10_000_000);
            previous = close;

            let open_p = Price::from_scale4_bits(i128::from(opening)).expect("open price");
            let close_p = Price::from_scale4_bits(i128::from(close)).expect("close price");
            // Synthetic panel omits raw_high/raw_low so lagrange-alpha sets high=low=open;
            // to satisfy DailyBar OHLC envelope we match synthetic open/close bounds for panel
            // and verify ledger behavior separately where needed.
            let high_p = if open_p >= close_p { open_p } else { close_p };
            let low_p = if open_p <= close_p { open_p } else { close_p };

            let bar = DailyBar {
                instrument_id: instrument.clone(),
                trading_date: session,
                open: open_p,
                high: high_p,
                low: low_p,
                close: close_p,
                adj_close: close_p,
                volume,
                trading_value: None,
            };
            by_date
                .entry(session)
                .or_default()
                .insert(instrument.clone(), bar.clone());
            series.push(bar);
        }
        by_symbol.insert(instrument, series);
    }

    let panel = Etf11Panel::new(by_symbol).expect("valid synthetic etf11 panel");
    (sessions, panel, by_date)
}

#[test]
fn etf11_targets_match_lagrange_alpha_python_exact_ppm() {
    let (_sessions, panel, _by_date) = build_aq04a_synthetic_panel();

    let expected: &[(Etf11StrategyId, &str, [u32; 11], u32)] = &[
        (Etf11StrategyId::EqualWeight, "2017-01-31", [90900; 11], 100),
        (
            Etf11StrategyId::BuyAndHold,
            "2026-08-28",
            [1_000_000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            0,
        ),
        (
            Etf11StrategyId::InverseVolatility,
            "2017-01-31",
            [
                98200, 85300, 81400, 94900, 97600, 89600, 98500, 81900, 86600, 102500, 83500,
            ],
            0,
        ),
        (
            Etf11StrategyId::InverseVolatility,
            "2018-12-28",
            [
                84000, 83800, 96600, 95500, 86800, 92800, 92500, 95300, 92000, 97100, 83500,
            ],
            100,
        ),
        (
            Etf11StrategyId::InverseVolatility,
            "2020-03-31",
            [
                89400, 94400, 83600, 90800, 89600, 94400, 91000, 89200, 94700, 95300, 87600,
            ],
            0,
        ),
        (
            Etf11StrategyId::InverseVolatility,
            "2022-06-30",
            [
                81700, 99200, 91900, 88200, 87400, 95400, 93500, 82400, 93700, 95800, 90800,
            ],
            0,
        ),
        (
            Etf11StrategyId::InverseVolatility,
            "2026-08-28",
            [
                94400, 85000, 98700, 94800, 91700, 92000, 86400, 87900, 87500, 88500, 93100,
            ],
            0,
        ),
        (
            Etf11StrategyId::TrendFollowing,
            "2017-01-31",
            [0; 11],
            1_000_000,
        ),
        (
            Etf11StrategyId::TrendFollowing,
            "2018-12-28",
            [0; 11],
            1_000_000,
        ),
        (
            Etf11StrategyId::TrendFollowing,
            "2020-03-31",
            [1_000_000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            0,
        ),
        (
            Etf11StrategyId::TrendFollowing,
            "2022-06-30",
            [0; 11],
            1_000_000,
        ),
        (
            Etf11StrategyId::TrendFollowing,
            "2026-08-28",
            [1_000_000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            0,
        ),
        (
            Etf11StrategyId::RelativeMomentum,
            "2017-01-31",
            [0; 11],
            1_000_000,
        ),
        (
            Etf11StrategyId::RelativeMomentum,
            "2018-12-28",
            [0, 0, 333300, 0, 0, 333300, 0, 0, 0, 333300, 0],
            100,
        ),
        (
            Etf11StrategyId::RelativeMomentum,
            "2020-03-31",
            [0, 0, 0, 0, 333300, 0, 333300, 333300, 0, 0, 0],
            100,
        ),
        (
            Etf11StrategyId::RelativeMomentum,
            "2022-06-30",
            [0, 333300, 0, 0, 0, 0, 333300, 0, 333300, 0, 0],
            100,
        ),
        (
            Etf11StrategyId::RelativeMomentum,
            "2026-08-28",
            [333300, 0, 0, 0, 0, 0, 333300, 0, 0, 333300, 0],
            100,
        ),
        (
            Etf11StrategyId::DualMomentum,
            "2017-01-31",
            [0; 11],
            1_000_000,
        ),
        (
            Etf11StrategyId::DualMomentum,
            "2018-12-28",
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 1_000_000, 0],
            0,
        ),
        (
            Etf11StrategyId::DualMomentum,
            "2020-03-31",
            [0, 0, 0, 0, 0, 0, 1_000_000, 0, 0, 0, 0],
            0,
        ),
        (
            Etf11StrategyId::DualMomentum,
            "2022-06-30",
            [0, 0, 0, 0, 0, 0, 1_000_000, 0, 0, 0, 0],
            0,
        ),
        (
            Etf11StrategyId::DualMomentum,
            "2026-08-28",
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 1_000_000, 0],
            0,
        ),
    ];

    for &(strategy, date_str, expected_weights, expected_cash) in expected {
        let as_of = TradingDate::parse(date_str).unwrap();
        let snapshot = compute_etf11_target(strategy, &panel, as_of).expect("target snapshot");
        let actual_weights: Vec<u32> = snapshot
            .items
            .iter()
            .map(|item| item.target_weight_ppm.get())
            .collect();
        assert_eq!(
            actual_weights, expected_weights,
            "weight mismatch for {strategy:?} on {date_str}"
        );
        assert_eq!(
            snapshot.cash_weight_ppm.get(),
            expected_cash,
            "cash mismatch for {strategy:?} on {date_str}"
        );
    }
}

fn build_exploration_decisions(
    sessions: &[TradingDate],
    panel: &Etf11Panel,
    strategy: Etf11StrategyId,
) -> (Vec<TradingDate>, BTreeMap<TradingDate, PlannedTarget>) {
    let start = TradingDate::parse("2018-01-02").unwrap();
    let end = TradingDate::parse("2021-12-30").unwrap();
    let start_idx = sessions.iter().position(|&d| d >= start).unwrap();
    let eval_dates: Vec<TradingDate> = sessions
        .iter()
        .copied()
        .filter(|&d| d >= start && d <= end)
        .collect();
    assert_eq!(eval_dates.len(), 986);

    let mut pairs: Vec<(TradingDate, TradingDate)> = vec![(sessions[start_idx - 1], eval_dates[0])];
    match strategy {
        Etf11StrategyId::BuyAndHold => {}
        Etf11StrategyId::TrendFollowing => {
            for w in eval_dates.windows(2) {
                pairs.push((w[0], w[1]));
            }
        }
        _ => {
            for w in eval_dates.windows(2) {
                if w[0].as_naive().month() != w[1].as_naive().month()
                    || w[0].as_naive().year() != w[1].as_naive().year()
                {
                    pairs.push((w[0], w[1]));
                }
            }
        }
    }

    let mut decisions = BTreeMap::new();
    let mut prev_key: Option<(Vec<u32>, u32)> = None;
    for (signal_date, exec_date) in pairs {
        let snap = compute_etf11_target(strategy, panel, signal_date).expect("target");
        let key: (Vec<u32>, u32) = (
            snap.items
                .iter()
                .map(|i| i.target_weight_ppm.get())
                .collect(),
            snap.cash_weight_ppm.get(),
        );
        let emit = strategy != Etf11StrategyId::TrendFollowing || prev_key.as_ref() != Some(&key);
        if emit {
            let weights_ppm: BTreeMap<InstrumentId, u32> = snap
                .items
                .iter()
                .map(|i| (i.instrument_id.clone(), i.target_weight_ppm.get()))
                .collect();
            decisions.insert(
                exec_date,
                PlannedTarget {
                    signal_date,
                    weights_ppm,
                    cash_ppm: snap.cash_weight_ppm.get(),
                },
            );
        }
        prev_key = Some(key);
    }
    (eval_dates, decisions)
}

#[test]
fn exploration_simulations_match_lagrange_alpha_python_exact() {
    let (sessions, panel, by_date) = build_aq04a_synthetic_panel();
    let no_inflows: BTreeSet<TradingDate> = BTreeSet::new();

    struct Case {
        strategy: Etf11StrategyId,
        profile: AccountProfile,
        ending_nav: f64,
        ending_cash: f64,
        total_costs: f64,
        total_tax_paid: f64,
        buy_notional: f64,
        sell_notional: f64,
        decision_count: usize,
        cagr: f64,
        sharpe: f64,
        max_drawdown: f64,
    }

    let cases = vec![
        Case {
            strategy: Etf11StrategyId::InverseVolatility,
            profile: AccountProfile::isa_15bp_buf200(),
            ending_nav: 13821580.08333975,
            ending_cash: 1179.21863975,
            total_costs: 47080.15826025,
            total_tax_paid: 0.0,
            buy_notional: 20669256.3983,
            sell_notional: 10717515.7752,
            decision_count: 48,
            cagr: 0.08623418784963244,
            sharpe: 5.132745069485026,
            max_drawdown: 0.008394125099343785,
        },
        Case {
            strategy: Etf11StrategyId::InverseVolatility,
            profile: AccountProfile::kr_individual_buf200(),
            ending_nav: 13662011.530367523,
            ending_cash: 135.2025675233465,
            total_costs: 46814.26701615,
            total_tax_paid: 141610.33651632664,
            buy_notional: 20510475.769,
            sell_notional: 10699035.5751,
            decision_count: 48,
            cagr: 0.08301525807293153,
            sharpe: 4.936585574008584,
            max_drawdown: 0.008605430780701862,
        },
        Case {
            strategy: Etf11StrategyId::InverseVolatility,
            profile: AccountProfile::illustrative_10bp(),
            ending_nav: 13840874.1788252,
            ending_cash: 1005.3170252,
            total_costs: 31404.1605748,
            total_tax_paid: 0.0,
            buy_notional: 20685875.5486,
            sell_notional: 10718285.0262,
            decision_count: 48,
            cagr: 0.08662152423408442,
            sharpe: 5.163608058073063,
            max_drawdown: 0.008379785634528347,
        },
        Case {
            strategy: Etf11StrategyId::RelativeMomentum,
            profile: AccountProfile::kr_individual_buf200(),
            ending_nav: 13119147.287690714,
            ending_cash: 955.300290713313,
            total_costs: 281459.48339295,
            total_tax_paid: 444069.0554163367,
            buy_notional: 98456585.8781,
            sell_notional: 89183069.7172,
            decision_count: 48,
            cagr: 0.07185019291490646,
            sharpe: 2.138631541861605,
            max_drawdown: 0.02471212554982105,
        },
        Case {
            strategy: Etf11StrategyId::DualMomentum,
            profile: AccountProfile::kr_individual_buf200(),
            ending_nav: 12644121.334843315,
            ending_cash: 2.247643316,
            total_costs: 599233.64980575,
            total_tax_paid: 416919.743250934,
            buy_notional: 204236472.1149,
            sell_notional: 195252627.7556,
            decision_count: 48,
            cagr: 0.06179458973576102,
            sharpe: 1.0916062111967868,
            max_drawdown: 0.07756026739280475,
        },
        Case {
            strategy: Etf11StrategyId::EqualWeight,
            profile: AccountProfile::kr_individual_buf200(),
            ending_nav: 13824012.497964624,
            ending_cash: 287.396964624316,
            total_costs: 24714.15629595,
            total_tax_paid: 55268.18823942568,
            buy_notional: 13197917.2279,
            sell_notional: 3278186.9694,
            decision_count: 48,
            cagr: 0.08628304167310086,
            sharpe: 5.1537323840132485,
            max_drawdown: 0.008156430725470232,
        },
        Case {
            strategy: Etf11StrategyId::TrendFollowing,
            profile: AccountProfile::isa_15bp_buf200(),
            ending_nav: 10888199.63373395,
            ending_cash: 10888199.63373395,
            total_costs: 116560.87096605,
            total_tax_paid: 0.0,
            buy_notional: 38351243.403,
            sell_notional: 39356003.9077,
            decision_count: 9,
            cagr: 0.021986509861849246,
            sharpe: 0.5329406227926121,
            max_drawdown: 0.07457086009301028,
        },
        Case {
            strategy: Etf11StrategyId::BuyAndHold,
            profile: AccountProfile::illustrative_10bp(),
            ending_nav: 11618915.4194644,
            ending_cash: 59.1134644,
            total_costs: 9989.9509356,
            total_tax_paid: 0.0,
            buy_notional: 9989950.9356,
            sell_notional: 0.0,
            decision_count: 1,
            cagr: 0.039094144045855206,
            sharpe: 0.7361851799140651,
            max_drawdown: 0.07531720020563126,
        },
    ];

    for case in cases {
        let (eval_dates, decisions) = build_exploration_decisions(&sessions, &panel, case.strategy);
        let res = simulate_etf11(
            &by_date,
            &decisions,
            &eval_dates,
            &no_inflows,
            &case.profile,
        )
        .expect("simulation");
        let m = &res.metrics;
        let label = format!("{:?}/{}", case.strategy, case.profile.id);
        assert_eq!(m.decision_count, case.decision_count, "{label} decisions");
        assert_eq!(m.daily_session_count, 986, "{label} sessions");
        assert!(
            (m.ending_nav.to_f64() - case.ending_nav).abs() < 1e-3,
            "{label} ending_nav: rust={} python={}",
            m.ending_nav,
            case.ending_nav
        );
        assert!(
            (m.ending_cash.to_f64() - case.ending_cash).abs() < 1e-3,
            "{label} ending_cash: rust={} python={}",
            m.ending_cash,
            case.ending_cash
        );
        assert!(
            (m.total_costs.to_f64() - case.total_costs).abs() < 1e-3,
            "{label} total_costs: rust={} python={}",
            m.total_costs,
            case.total_costs
        );
        assert!(
            (m.total_tax_paid.to_f64() - case.total_tax_paid).abs() < 1e-3,
            "{label} total_tax_paid: rust={} python={}",
            m.total_tax_paid,
            case.total_tax_paid
        );
        assert!(
            (m.buy_notional.to_f64() - case.buy_notional).abs() < 1e-3,
            "{label} buy_notional: rust={} python={}",
            m.buy_notional,
            case.buy_notional
        );
        assert!(
            (m.sell_notional.to_f64() - case.sell_notional).abs() < 1e-3,
            "{label} sell_notional: rust={} python={}",
            m.sell_notional,
            case.sell_notional
        );
        assert!(
            (m.cagr - case.cagr).abs() < 1e-9,
            "{label} cagr: rust={} python={}",
            m.cagr,
            case.cagr
        );
        assert!(
            (m.sharpe - case.sharpe).abs() < 1e-9,
            "{label} sharpe: rust={} python={}",
            m.sharpe,
            case.sharpe
        );
        assert!(
            (m.max_drawdown - case.max_drawdown).abs() < 1e-9,
            "{label} max_drawdown: rust={} python={}",
            m.max_drawdown,
            case.max_drawdown
        );
        assert!(
            m.accounting_conservation_error.abs().to_f64() < 1e-6,
            "{label} conservation error: {}",
            m.accounting_conservation_error
        );
    }
}
