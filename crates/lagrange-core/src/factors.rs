//! Deterministic, price-only factor math over chronologically sorted daily bars.
//!
//! This module is pure Rust: it performs no I/O and has no dataframe
//! dependency.  Every bar-series input validates strictly increasing trading
//! dates before reading any trailing window.

use crate::domain::{DailyBar, TradingDate};

fn strictly_increasing_dates(bars: &[DailyBar]) -> bool {
    bars.windows(2)
        .all(|pair| pair[0].trading_date < pair[1].trading_date)
}

fn bar_on(bars: &[DailyBar], date: TradingDate) -> Option<&DailyBar> {
    let index = bars
        .binary_search_by(|bar| bar.trading_date.cmp(&date))
        .ok()?;
    bars.get(index)
}

fn bar_at_or_before(bars: &[DailyBar], date: TradingDate) -> Option<&DailyBar> {
    let end = bars.partition_point(|bar| bar.trading_date <= date);
    end.checked_sub(1).and_then(|index| bars.get(index))
}

/// Simple moving average of the trailing `window` closes.
pub fn sma(closes: &[f64], window: usize) -> Option<f64> {
    if window == 0 || closes.len() < window {
        return None;
    }
    let tail = &closes[closes.len() - window..];
    if tail.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let result = tail.iter().sum::<f64>() / window as f64;
    result.is_finite().then_some(result)
}

/// Sample standard deviation (`ddof = 1`) of the trailing `window` daily log
/// returns `ln(P_t / P_{t-1})`, annualized by `sqrt(252)`.
///
/// Matches `Lagrange` `RealizedVolFactor` and `lagrange-alpha` `vol_N`.
/// Requires at least `window + 1` closes and `window >= 2`.
pub fn realized_vol_annualized(closes: &[f64], window: usize) -> Option<f64> {
    if window < 2 || closes.len() < window + 1 {
        return None;
    }
    let tail = &closes[closes.len() - window - 1..];
    let mut returns = Vec::with_capacity(window);
    for pair in tail.windows(2) {
        let previous = pair[0];
        let current = pair[1];
        if !previous.is_finite() || !current.is_finite() || previous <= 0.0 || current <= 0.0 {
            return None;
        }
        let log_return = (current / previous).ln();
        if !log_return.is_finite() {
            return None;
        }
        returns.push(log_return);
    }
    let mean = returns.iter().sum::<f64>() / window as f64;
    let variance = returns
        .iter()
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>()
        / (window - 1) as f64;
    if !variance.is_finite() || variance < 0.0 {
        return None;
    }
    let result = variance.sqrt() * 252.0_f64.sqrt();
    result.is_finite().then_some(result)
}

/// Close-to-close return over `lookback` trading sessions.
pub fn return_sessions(closes: &[f64], lookback: usize) -> Option<f64> {
    if closes.is_empty() || lookback >= closes.len() {
        return None;
    }
    let last = closes[closes.len() - 1];
    let base = closes[closes.len() - 1 - lookback];
    if !last.is_finite() || !base.is_finite() || last <= 0.0 || base <= 0.0 {
        return None;
    }
    let result = last / base - 1.0;
    result.is_finite().then_some(result)
}

/// Calendar-month return: price on `as_of` over the latest trading date on or
/// before `as_of.month_end_back(months)`, minus one, using adjusted closes.
pub fn return_months(bars: &[DailyBar], as_of: TradingDate, months: u32) -> Option<f64> {
    if !strictly_increasing_dates(bars) {
        return None;
    }
    let current = bar_on(bars, as_of)?;
    let target = as_of.month_end_back(months).ok()?;
    let reference = bar_at_or_before(bars, target)?;
    let current_price = current.adj_close.to_f64();
    let reference_price = reference.adj_close.to_f64();
    if !current_price.is_finite()
        || !reference_price.is_finite()
        || current_price <= 0.0
        || reference_price <= 0.0
    {
        return None;
    }
    let result = current_price / reference_price - 1.0;
    result.is_finite().then_some(result)
}

/// 12-minus-1 calendar-month momentum using adjusted closes:
/// price on the latest date on or before `as_of.month_end_back(1)` divided by
/// price on the latest date on or before `as_of.month_end_back(12)`, minus one.
pub fn momentum_12_1(bars: &[DailyBar], as_of: TradingDate) -> Option<f64> {
    if !strictly_increasing_dates(bars) {
        return None;
    }
    let one_month = as_of.month_end_back(1).ok()?;
    let twelve_months = as_of.month_end_back(12).ok()?;
    let near_price = bar_at_or_before(bars, one_month)?.adj_close.to_f64();
    let far_price = bar_at_or_before(bars, twelve_months)?.adj_close.to_f64();
    if !near_price.is_finite() || !far_price.is_finite() || near_price <= 0.0 || far_price <= 0.0 {
        return None;
    }
    let result = near_price / far_price - 1.0;
    result.is_finite().then_some(result)
}

/// 13612W absolute momentum using calendar-month adjusted returns:
/// `12 * r1 + 4 * r3 + 2 * r6 + 1 * r12`.
///
/// Returns `None` when the bar dates are not strictly increasing or any of the
/// four monthly return terms is missing or non-finite.
pub fn momentum_13612w(bars: &[DailyBar], as_of: TradingDate) -> Option<f64> {
    if !strictly_increasing_dates(bars) {
        return None;
    }
    let r1 = return_months(bars, as_of, 1)?;
    let r3 = return_months(bars, as_of, 3)?;
    let r6 = return_months(bars, as_of, 6)?;
    let r12 = return_months(bars, as_of, 12)?;
    if !r1.is_finite() || !r3.is_finite() || !r6.is_finite() || !r12.is_finite() {
        return None;
    }
    let result = 12.0 * r1 + 4.0 * r3 + 2.0 * r6 + r12;
    result.is_finite().then_some(result)
}

/// Keller BAA 13-point monthly moving-average ratio.
///
/// `p_0` is `adj_close` on `as_of`; `p_k` (`k = 1..=12`) is the latest
/// `adj_close` on or before `as_of.month_end_back(k)`. Returns
/// `p_0 / average(p_0..=p_12) - 1.0`.
///
/// Returns `None` when the bar dates are not strictly increasing, a reference
/// bar is missing, or any price is missing, non-finite, or non-positive.
pub fn sma_12_momentum(bars: &[DailyBar], as_of: TradingDate) -> Option<f64> {
    if !strictly_increasing_dates(bars) {
        return None;
    }
    let current = bar_on(bars, as_of)?;
    let p0 = current.adj_close.to_f64();
    if !p0.is_finite() || p0 <= 0.0 {
        return None;
    }
    let mut sum = p0;
    for months in 1..=12 {
        let target = as_of.month_end_back(months).ok()?;
        let reference = bar_at_or_before(bars, target)?;
        let price = reference.adj_close.to_f64();
        if !price.is_finite() || price <= 0.0 {
            return None;
        }
        sum += price;
    }
    let average = sum / 13.0;
    if !average.is_finite() || average <= 0.0 {
        return None;
    }
    let result = p0 / average - 1.0;
    result.is_finite().then_some(result)
}

/// Minimum `(close / running_peak - 1.0)` over the trailing `window` closes.
/// The result is always `<= 0.0` when defined.
pub fn max_drawdown(closes: &[f64], window: usize) -> Option<f64> {
    if window == 0 || closes.len() < window {
        return None;
    }
    let tail = &closes[closes.len() - window..];
    if tail.iter().any(|value| !value.is_finite() || *value <= 0.0) {
        return None;
    }
    let mut running_peak = tail[0];
    let mut worst = 0.0_f64;
    for &close in tail {
        if close > running_peak {
            running_peak = close;
        }
        let drawdown = close / running_peak - 1.0;
        if drawdown < worst {
            worst = drawdown;
        }
    }
    worst.is_finite().then_some(worst)
}

/// Average trailing volume over `window` sessions.
pub fn avg_volume(bars: &[DailyBar], window: usize) -> Option<f64> {
    if window == 0 || bars.len() < window || !strictly_increasing_dates(bars) {
        return None;
    }
    let tail = &bars[bars.len() - window..];
    let sum = tail.iter().map(|bar| bar.volume as f64).sum::<f64>();
    let result = sum / window as f64;
    result.is_finite().then_some(result)
}

/// Ratio of the short-window average volume to the long-window average volume.
pub fn volume_ratio(bars: &[DailyBar], short_window: usize, long_window: usize) -> Option<f64> {
    if short_window == 0 || long_window == 0 {
        return None;
    }
    let short = avg_volume(bars, short_window)?;
    let long = avg_volume(bars, long_window)?;
    if !long.is_finite() || long <= 0.0 {
        return None;
    }
    let result = short / long;
    result.is_finite().then_some(result)
}

/// Average trailing trading value over `window` sessions.
///
/// A bar without an explicit trading value falls back to
/// `round(close * volume)` in KRW.
pub fn avg_trading_value(bars: &[DailyBar], window: usize) -> Option<f64> {
    if window == 0 || bars.len() < window || !strictly_increasing_dates(bars) {
        return None;
    }
    let tail = &bars[bars.len() - window..];
    let mut sum = 0.0_f64;
    for bar in tail {
        let value = match bar.trading_value {
            Some(value) => value as f64,
            None => {
                let fallback = (bar.close.to_f64() * bar.volume as f64).round() as u64;
                fallback as f64
            }
        };
        if !value.is_finite() {
            return None;
        }
        sum += value;
    }
    let result = sum / window as f64;
    result.is_finite().then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{InstrumentId, Price};

    fn price(value: f64) -> Price {
        Price::from_scale4_bits((value * 10_000.0).round() as i128).expect("positive test price")
    }

    fn bar(
        date: &str,
        close: f64,
        adj_close: f64,
        volume: u64,
        trading_value: Option<u64>,
    ) -> DailyBar {
        DailyBar {
            instrument_id: InstrumentId::parse("069500.KRX").expect("instrument"),
            trading_date: TradingDate::parse(date).expect("date"),
            open: price(close),
            high: price(close),
            low: price(close),
            close: price(close),
            adj_close: price(adj_close),
            volume,
            trading_value,
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-12,
            "actual {actual} expected {expected}"
        );
    }

    #[test]
    fn sma_uses_the_trailing_window_and_requires_full_history() {
        assert_close(sma(&[1.0, 2.0, 3.0, 4.0], 2).unwrap(), 3.5);
        assert_close(sma(&[1.0, 2.0, 3.0], 3).unwrap(), 2.0);
        assert!(sma(&[1.0, 2.0], 3).is_none());
        assert!(sma(&[1.0, 2.0], 0).is_none());
        assert!(sma(&[1.0, f64::NAN, 3.0], 2).is_none());
    }

    #[test]
    fn realized_vol_matches_sample_stdev_of_log_returns_annualized() {
        let closes = [100.0, 110.0, 100.0, 105.0];
        let returns = [
            (110.0_f64 / 100.0).ln(),
            (100.0_f64 / 110.0).ln(),
            (105.0_f64 / 100.0).ln(),
        ];
        let mean = returns.iter().sum::<f64>() / 3.0;
        let variance = returns
            .iter()
            .map(|value| (value - mean) * (value - mean))
            .sum::<f64>()
            / 2.0;
        let expected = variance.sqrt() * 252.0_f64.sqrt();
        assert_close(realized_vol_annualized(&closes, 3).unwrap(), expected);
        assert_close(realized_vol_annualized(&closes, 2).unwrap(), {
            let pair = [(100.0_f64 / 110.0).ln(), (105.0_f64 / 100.0).ln()];
            let mean = pair.iter().sum::<f64>() / 2.0;
            let variance = pair
                .iter()
                .map(|value| (value - mean) * (value - mean))
                .sum::<f64>()
                / 1.0;
            variance.sqrt() * 252.0_f64.sqrt()
        });
        assert!(realized_vol_annualized(&closes, 1).is_none());
        assert!(realized_vol_annualized(&[100.0, 101.0, 102.0], 3).is_none());
        assert!(realized_vol_annualized(&[100.0, 0.0, 102.0], 2).is_none());
    }

    #[test]
    fn trading_session_returns_use_exact_lookback_offset() {
        assert_close(return_sessions(&[100.0, 110.0, 121.0], 2).unwrap(), 0.21);
        assert_close(return_sessions(&[100.0, 110.0, 121.0], 1).unwrap(), 0.1);
        assert_close(return_sessions(&[100.0, 110.0, 121.0], 0).unwrap(), 0.0);
        assert!(return_sessions(&[100.0, 110.0], 2).is_none());
        assert!(return_sessions(&[], 0).is_none());
    }

    #[test]
    fn calendar_month_returns_use_latest_reference_at_or_before_month_end_and_adj_close() {
        let bars = vec![
            bar("2023-01-15", 50.0, 100.0, 10, None),
            bar("2023-02-28", 60.0, 110.0, 10, None),
            bar("2023-03-15", 70.0, 121.0, 10, None),
        ];
        let as_of = TradingDate::parse("2023-03-15").unwrap();
        assert_close(return_months(&bars, as_of, 2).unwrap(), 0.21);
        assert_close(return_months(&bars, as_of, 1).unwrap(), 0.1);
        assert!(return_months(&bars, TradingDate::parse("2023-03-16").unwrap(), 1).is_none());
        let unsorted = vec![bars[1].clone(), bars[0].clone(), bars[2].clone()];
        assert!(return_months(&unsorted, as_of, 1).is_none());
    }

    #[test]
    fn momentum_12_1_uses_one_month_and_twelve_month_reference_prices() {
        let bars = vec![
            bar("2022-03-15", 1.0, 100.0, 10, None),
            bar("2022-04-01", 1.0, 105.0, 10, None),
            bar("2023-02-20", 1.0, 110.0, 10, None),
            bar("2023-03-15", 1.0, 200.0, 10, None),
        ];
        let as_of = TradingDate::parse("2023-03-15").unwrap();
        assert_close(momentum_12_1(&bars, as_of).unwrap(), 0.1);
        let too_short = vec![
            bar("2023-02-20", 1.0, 110.0, 10, None),
            bar("2023-03-15", 1.0, 200.0, 10, None),
        ];
        assert!(momentum_12_1(&too_short, as_of).is_none());
        let duplicate = vec![
            bar("2022-03-15", 1.0, 100.0, 10, None),
            bar("2022-03-15", 1.0, 100.0, 10, None),
        ];
        assert!(momentum_12_1(&duplicate, as_of).is_none());
    }

    #[test]
    fn max_drawdown_is_the_minimum_peak_relative_return_in_the_window() {
        assert_close(
            max_drawdown(&[100.0, 120.0, 90.0, 110.0], 4).unwrap(),
            90.0 / 120.0 - 1.0,
        );
        assert_close(max_drawdown(&[90.0, 110.0], 2).unwrap(), 0.0);
        assert_close(
            max_drawdown(&[100.0, 120.0, 90.0, 110.0], 3).unwrap(),
            90.0 / 120.0 - 1.0,
        );
        assert!(max_drawdown(&[100.0, 120.0], 3).is_none());
        assert!(max_drawdown(&[100.0, 120.0], 0).is_none());
        assert!(max_drawdown(&[100.0, -1.0], 2).is_none());
    }

    #[test]
    fn volume_helpers_average_the_trailing_window_and_validate_order() {
        let bars = vec![
            bar("2023-01-02", 100.0, 100.0, 100, None),
            bar("2023-01-03", 100.0, 100.0, 200, None),
            bar("2023-01-04", 100.0, 100.0, 300, None),
        ];
        assert_close(avg_volume(&bars, 2).unwrap(), 250.0);
        assert_close(volume_ratio(&bars, 2, 3).unwrap(), 1.25);
        assert!(avg_volume(&bars, 4).is_none());
        let unsorted = vec![bars[1].clone(), bars[0].clone(), bars[2].clone()];
        assert!(avg_volume(&unsorted, 2).is_none());
        assert!(volume_ratio(&unsorted, 2, 3).is_none());
        let zero_bars = vec![
            bar("2023-01-02", 100.0, 100.0, 0, None),
            bar("2023-01-03", 100.0, 100.0, 0, None),
        ];
        assert!(volume_ratio(&zero_bars, 1, 2).is_none());
    }

    #[test]
    fn momentum_13612w_combines_monthly_returns_with_exact_weights() {
        let bars = vec![
            bar("2022-03-15", 1.0, 100.0, 10, None),
            bar("2022-09-15", 1.0, 110.0, 10, None),
            bar("2022-12-15", 1.0, 121.0, 10, None),
            bar("2023-02-20", 1.0, 105.0, 10, None),
            bar("2023-03-15", 1.0, 200.0, 10, None),
        ];
        let as_of = TradingDate::parse("2023-03-15").unwrap();
        let r1 = 200.0 / 105.0 - 1.0;
        let r3 = 200.0 / 121.0 - 1.0;
        let r6 = 200.0 / 110.0 - 1.0;
        let r12 = 200.0 / 100.0 - 1.0;
        let expected = 12.0 * r1 + 4.0 * r3 + 2.0 * r6 + r12;
        assert_close(momentum_13612w(&bars, as_of).unwrap(), expected);

        let unsorted = vec![bars[3].clone(), bars[0].clone()];
        assert!(momentum_13612w(&unsorted, as_of).is_none());
        let missing_long = vec![bars[3].clone(), bars[4].clone()];
        assert!(momentum_13612w(&missing_long, as_of).is_none());
        assert!(momentum_13612w(&bars, TradingDate::parse("2023-03-16").unwrap()).is_none());
    }

    #[test]
    fn sma_12_momentum_uses_thirteen_monthly_points_and_guards_bad_inputs() {
        let mut bars = Vec::new();
        let mut year = 2022;
        let mut month = 3;
        for index in 0..13 {
            let date = format!("{year:04}-{month:02}-15");
            bars.push(bar(&date, 1.0, 100.0 + index as f64, 10, None));
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
        let as_of = TradingDate::parse("2023-03-15").unwrap();
        let average = (100.0 + 112.0) / 2.0;
        let expected = 112.0 / average - 1.0;
        assert_close(sma_12_momentum(&bars, as_of).unwrap(), expected);

        let unsorted = vec![bars[1].clone(), bars[0].clone(), bars[2].clone()];
        assert!(sma_12_momentum(&unsorted, as_of).is_none());
        let truncated = &bars[1..];
        assert!(sma_12_momentum(truncated, as_of).is_none());
        assert!(sma_12_momentum(&bars, TradingDate::parse("2023-03-16").unwrap()).is_none());
    }

    #[test]
    fn average_trading_value_prefers_reported_value_and_falls_back_to_close_times_volume() {
        let bars = vec![
            bar("2023-01-02", 100.0, 999.0, 10, Some(1_000)),
            bar("2023-01-03", 100.25, 1.0, 3, None),
        ];
        // Reported value 1_000 plus fallback round(100.25 * 3) = 301.
        assert_close(avg_trading_value(&bars, 2).unwrap(), 650.5);
        assert_close(avg_trading_value(&bars, 1).unwrap(), 301.0);
        assert!(avg_trading_value(&bars, 3).is_none());
        let unsorted = vec![bars[1].clone(), bars[0].clone()];
        assert!(avg_trading_value(&unsorted, 2).is_none());
    }
}
