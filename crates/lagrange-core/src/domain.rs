use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Datelike, Duration, NaiveDate, SecondsFormat, Utc};
use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const MAX_SCALE: u8 = 28;
pub const PRICE_SCALE: u8 = 4;
pub const MONEY_SCALE: u8 = 4;
pub const WEIGHT_SCALE: u8 = 6;
pub const WEIGHT_SCALE_PPM: u32 = 1_000_000;
pub const WEIGHT_STEP_PPM: u32 = 100;

pub const MINIMUM_OBSERVED_SESSIONS: u32 = 121;
pub const DEFAULT_TARGET_OBSERVED_SESSIONS: u32 = 261;
pub const MAX_ACTIVE_STOCK_V2_INSTRUMENTS: u32 = 100;

pub const KR_ETF_CORE_SYMBOLS: [&str; 11] = [
    "069500", "102110", "114260", "132030", "133690", "143850", "148070", "153130", "192090",
    "195930", "229200",
];

pub const KR_ETF_CORE_INSTRUMENTS: [&str; 11] = [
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
];

pub const KR_TAX_EXEMPT_DOMESTIC_EQUITY_ETFS: [&str; 3] =
    ["069500.KRX", "102110.KRX", "229200.KRX"];

pub const KR_TAXABLE_NON_EQUITY_ETFS: [&str; 8] = [
    "114260.KRX",
    "132030.KRX",
    "133690.KRX",
    "143850.KRX",
    "148070.KRX",
    "153130.KRX",
    "192090.KRX",
    "195930.KRX",
];

pub const KR_REALIZED_GAIN_TAX_NUM: i128 = 154;
pub const KR_REALIZED_GAIN_TAX_DEN: i128 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    #[error("decimal scale {scale} exceeds max {max}")]
    ScaleExceedsMax { scale: u8, max: u8 },
    #[error("invalid decimal string")]
    InvalidDecimal,
    #[error("arithmetic overflow in {operation}")]
    Overflow { operation: &'static str },
    #[error("division by zero")]
    DivisionByZero,
    #[error("price must be strictly positive")]
    NonPositivePrice,
    #[error("weight ppm {value} exceeds {WEIGHT_SCALE_PPM}")]
    WeightOutOfRange { value: u32 },
    #[error("invalid trading date")]
    InvalidDate,
    #[error("invalid utc timestamp")]
    InvalidTimestamp,
    #[error("invalid instrument id")]
    InvalidInstrumentId,
    #[error("invalid content hash")]
    InvalidContentHash,
    #[error("invalid failure code")]
    InvalidFailureCode,
    #[error("invalid ohlc envelope")]
    InvalidOhlcEnvelope,
    #[error("invalid account identifier")]
    InvalidAccountIdentifier,
    #[error("illegal stock membership transition: {from} -> {to}")]
    IllegalMembershipTransition {
        from: StockMembershipState,
        to: StockMembershipState,
    },
    #[error("duplicate or invalid active-ready universe")]
    InvalidUniverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Currency {
    Krw,
}

impl Currency {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Krw => "KRW",
        }
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Venue {
    Krx,
}

impl Venue {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Krx => "KRX",
        }
    }
}

impl fmt::Display for Venue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Venue {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "KRX" => Ok(Self::Krx),
            _ => Err(DomainError::InvalidInstrumentId),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TradingDate(NaiveDate);

impl TradingDate {
    pub fn from_ymd(year: i32, month: u32, day: u32) -> Result<Self, DomainError> {
        NaiveDate::from_ymd_opt(year, month, day)
            .map(Self)
            .ok_or(DomainError::InvalidDate)
    }

    pub fn from_naive(date: NaiveDate) -> Self {
        Self(date)
    }

    pub fn parse(s: &str) -> Result<Self, DomainError> {
        NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
            .map(Self)
            .map_err(|_| DomainError::InvalidDate)
    }

    pub fn as_naive(self) -> NaiveDate {
        self.0
    }

    pub fn checked_add_days(self, days: i64) -> Result<Self, DomainError> {
        self.0
            .checked_add_signed(Duration::days(days))
            .map(Self)
            .ok_or(DomainError::InvalidDate)
    }

    pub fn days_since_unix_epoch(self) -> i32 {
        let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).expect("unix epoch valid");
        (self.0 - epoch).num_days() as i32
    }

    pub fn from_days_since_unix_epoch(days: i32) -> Result<Self, DomainError> {
        let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).expect("unix epoch valid");
        epoch
            .checked_add_signed(Duration::days(i64::from(days)))
            .map(Self)
            .ok_or(DomainError::InvalidDate)
    }

    pub fn month_end_back(self, months: u32) -> Result<Self, DomainError> {
        let month_index = i64::from(self.0.year())
            .checked_mul(12)
            .and_then(|v| v.checked_add(i64::from(self.0.month() - 1)))
            .and_then(|v| v.checked_sub(i64::from(months)))
            .ok_or(DomainError::InvalidDate)?;
        let year =
            i32::try_from(month_index.div_euclid(12)).map_err(|_| DomainError::InvalidDate)?;
        let month = (month_index.rem_euclid(12) + 1) as u32;
        let (next_year, next_month) = if month == 12 {
            (year.checked_add(1).ok_or(DomainError::InvalidDate)?, 1)
        } else {
            (year, month + 1)
        };
        let first_of_next =
            NaiveDate::from_ymd_opt(next_year, next_month, 1).ok_or(DomainError::InvalidDate)?;
        first_of_next
            .pred_opt()
            .map(Self)
            .ok_or(DomainError::InvalidDate)
    }
}

impl fmt::Display for TradingDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%d"))
    }
}

impl FromStr for TradingDate {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for TradingDate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for TradingDate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(DeError::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcTimestamp(DateTime<Utc>);

impl UtcTimestamp {
    pub fn now() -> Self {
        Self(Utc::now())
    }

    pub fn from_datetime(dt: DateTime<Utc>) -> Self {
        Self(dt)
    }

    pub fn parse_rfc3339(s: &str) -> Result<Self, DomainError> {
        DateTime::parse_from_rfc3339(s)
            .map(|dt| Self(dt.with_timezone(&Utc)))
            .map_err(|_| DomainError::InvalidTimestamp)
    }

    pub fn as_datetime(self) -> DateTime<Utc> {
        self.0
    }

    pub fn to_rfc3339(self) -> String {
        self.0.to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

impl fmt::Display for UtcTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339())
    }
}

impl Serialize for UtcTimestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339())
    }
}

impl<'de> Deserialize<'de> for UtcTimestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse_rfc3339(&s).map_err(DeError::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InstrumentId {
    symbol: String,
    venue: Venue,
}

impl InstrumentId {
    pub fn from_krx_symbol(symbol: &str) -> Result<Self, DomainError> {
        let bytes = symbol.as_bytes();
        if bytes.len() == 6 && bytes.iter().all(u8::is_ascii_digit) {
            Ok(Self {
                symbol: symbol.to_owned(),
                venue: Venue::Krx,
            })
        } else {
            Err(DomainError::InvalidInstrumentId)
        }
    }

    pub fn parse(s: &str) -> Result<Self, DomainError> {
        let (symbol, venue_str) = s.rsplit_once('.').ok_or(DomainError::InvalidInstrumentId)?;
        let venue = Venue::from_str(venue_str)?;
        match venue {
            Venue::Krx => Self::from_krx_symbol(symbol),
        }
    }

    pub fn parse_flexible_krx(s: &str) -> Result<Self, DomainError> {
        if s.contains('.') {
            Self::parse(s)
        } else {
            Self::from_krx_symbol(s)
        }
    }

    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    pub fn venue(&self) -> Venue {
        self.venue
    }

    pub fn canonical(&self) -> String {
        format!("{}.{}", self.symbol, self.venue)
    }

    pub fn is_etf11(&self) -> bool {
        KR_ETF_CORE_SYMBOLS.contains(&self.symbol.as_str())
    }

    pub fn is_kr_taxable_non_equity_etf(&self) -> bool {
        KR_TAXABLE_NON_EQUITY_ETFS.contains(&self.canonical().as_str())
    }
}

impl fmt::Display for InstrumentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.symbol, self.venue)
    }
}

impl FromStr for InstrumentId {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for InstrumentId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical())
    }
}

impl<'de> Deserialize<'de> for InstrumentId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(DeError::custom)
    }
}

fn pow10(n: u8) -> i128 {
    debug_assert!(n <= MAX_SCALE);
    10i128.pow(u32::from(n))
}

fn pow10_checked(n: u8) -> Option<i128> {
    10i128.checked_pow(u32::from(n))
}

fn round_div_half_even(num: i128, den: i128) -> Result<i128, DomainError> {
    if den == 0 {
        return Err(DomainError::DivisionByZero);
    }
    let q = num
        .checked_div(den)
        .ok_or(DomainError::Overflow { operation: "div" })?;
    let r = num
        .checked_rem(den)
        .ok_or(DomainError::Overflow { operation: "div" })?;
    let abs_r = r.unsigned_abs();
    let den_abs = den.unsigned_abs();
    let twice = abs_r.saturating_mul(2);
    let sign = if (num < 0) != (den < 0) {
        -1i128
    } else {
        1i128
    };
    let round_up = twice > den_abs || (twice == den_abs && q % 2 != 0);
    if round_up {
        q.checked_add(sign)
            .ok_or(DomainError::Overflow { operation: "div" })
    } else {
        Ok(q)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FixedPoint {
    bits: i128,
    scale: u8,
}

impl FixedPoint {
    pub const ZERO: Self = Self { bits: 0, scale: 0 };
    pub const ONE: Self = Self { bits: 1, scale: 0 };

    pub fn from_i128(bits: i128, scale: u8) -> Result<Self, DomainError> {
        if scale > MAX_SCALE {
            return Err(DomainError::ScaleExceedsMax {
                scale,
                max: MAX_SCALE,
            });
        }
        Ok(Self { bits, scale })
    }

    pub fn from_int(value: i64) -> Self {
        Self {
            bits: i128::from(value),
            scale: 0,
        }
    }

    pub fn parse(s: &str) -> Result<Self, DomainError> {
        let s = s.trim();
        if s.is_empty() {
            return Err(DomainError::InvalidDecimal);
        }
        let (negative, digits) = match s.as_bytes()[0] {
            b'+' => (false, &s[1..]),
            b'-' => (true, &s[1..]),
            _ => (false, s),
        };
        let mut parts = digits.split('.');
        let int_part = parts.next().unwrap_or("");
        let frac_part = parts.next().unwrap_or("");
        if parts.next().is_some() || (int_part.is_empty() && frac_part.is_empty()) {
            return Err(DomainError::InvalidDecimal);
        }
        let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if !all_digits(int_part) || !all_digits(frac_part) {
            return Err(DomainError::InvalidDecimal);
        }
        let scale = u8::try_from(frac_part.len()).map_err(|_| DomainError::ScaleExceedsMax {
            scale: 255,
            max: MAX_SCALE,
        })?;
        if scale > MAX_SCALE {
            return Err(DomainError::ScaleExceedsMax {
                scale,
                max: MAX_SCALE,
            });
        }
        let mut bits: i128 = 0;
        for ch in int_part.bytes().chain(frac_part.bytes()) {
            let digit = i128::from(ch - b'0');
            bits = bits
                .checked_mul(10)
                .and_then(|b| b.checked_add(digit))
                .ok_or(DomainError::Overflow {
                    operation: "decimal_parse",
                })?;
        }
        if negative {
            bits = -bits;
        }
        Ok(Self { bits, scale })
    }

    pub const fn bits(self) -> i128 {
        self.bits
    }

    pub const fn scale(self) -> u8 {
        self.scale
    }

    pub const fn is_zero(self) -> bool {
        self.bits == 0
    }

    pub const fn is_positive(self) -> bool {
        self.bits > 0
    }

    pub const fn is_negative(self) -> bool {
        self.bits < 0
    }

    pub fn is_integer(self) -> bool {
        self.bits % pow10(self.scale) == 0
    }

    pub fn with_scale(self, new_scale: u8) -> Result<Self, DomainError> {
        if new_scale > MAX_SCALE {
            return Err(DomainError::ScaleExceedsMax {
                scale: new_scale,
                max: MAX_SCALE,
            });
        }
        if new_scale == self.scale {
            return Ok(self);
        }
        if new_scale > self.scale {
            let factor = pow10(new_scale - self.scale);
            let bits = self.bits.checked_mul(factor).ok_or(DomainError::Overflow {
                operation: "scale_up",
            })?;
            return Ok(Self {
                bits,
                scale: new_scale,
            });
        }
        let factor = pow10(self.scale - new_scale);
        Ok(Self {
            bits: round_div_half_even(self.bits, factor)?,
            scale: new_scale,
        })
    }

    pub fn floor_i128(self) -> i128 {
        let factor = pow10(self.scale);
        self.bits.div_euclid(factor)
    }

    pub fn ceil_i128(self) -> i128 {
        let factor = pow10(self.scale);
        let q = self.bits.div_euclid(factor);
        let r = self.bits.rem_euclid(factor);
        if r == 0 { q } else { q + 1 }
    }

    pub fn checked_add(self, other: Self) -> Result<Self, DomainError> {
        let scale = self.scale.max(other.scale);
        let a = self
            .bits_at(scale)
            .ok_or(DomainError::Overflow { operation: "add" })?;
        let b = other
            .bits_at(scale)
            .ok_or(DomainError::Overflow { operation: "add" })?;
        let bits = a
            .checked_add(b)
            .ok_or(DomainError::Overflow { operation: "add" })?;
        Ok(Self { bits, scale })
    }

    pub fn checked_sub(self, other: Self) -> Result<Self, DomainError> {
        let scale = self.scale.max(other.scale);
        let a = self
            .bits_at(scale)
            .ok_or(DomainError::Overflow { operation: "sub" })?;
        let b = other
            .bits_at(scale)
            .ok_or(DomainError::Overflow { operation: "sub" })?;
        let bits = a
            .checked_sub(b)
            .ok_or(DomainError::Overflow { operation: "sub" })?;
        Ok(Self { bits, scale })
    }

    pub fn checked_mul(self, other: Self) -> Result<Self, DomainError> {
        let scale = self
            .scale
            .checked_add(other.scale)
            .filter(|s| *s <= MAX_SCALE)
            .ok_or(DomainError::ScaleExceedsMax {
                scale: self.scale.saturating_add(other.scale),
                max: MAX_SCALE,
            })?;
        let bits = self
            .bits
            .checked_mul(other.bits)
            .ok_or(DomainError::Overflow { operation: "mul" })?;
        Ok(Self { bits, scale })
    }

    pub fn checked_div(self, other: Self, result_scale: u8) -> Result<Self, DomainError> {
        if result_scale > MAX_SCALE {
            return Err(DomainError::ScaleExceedsMax {
                scale: result_scale,
                max: MAX_SCALE,
            });
        }
        if other.bits == 0 {
            return Err(DomainError::DivisionByZero);
        }
        let k = i64::from(result_scale) + i64::from(other.scale) - i64::from(self.scale);
        let (num, den) = if k >= 0 {
            let up = u8::try_from(k).map_err(|_| DomainError::Overflow { operation: "div" })?;
            let factor = pow10_checked(up).ok_or(DomainError::Overflow { operation: "div" })?;
            let num = self
                .bits
                .checked_mul(factor)
                .ok_or(DomainError::Overflow { operation: "div" })?;
            (num, other.bits)
        } else {
            let down = u8::try_from(-k).map_err(|_| DomainError::Overflow { operation: "div" })?;
            let factor = pow10_checked(down).ok_or(DomainError::Overflow { operation: "div" })?;
            let den = other
                .bits
                .checked_mul(factor)
                .ok_or(DomainError::Overflow { operation: "div" })?;
            (self.bits, den)
        };
        Ok(Self {
            bits: round_div_half_even(num, den)?,
            scale: result_scale,
        })
    }

    pub fn abs(self) -> Self {
        Self {
            bits: self.bits.checked_abs().unwrap_or(i128::MAX),
            scale: self.scale,
        }
    }

    pub fn to_f64(self) -> f64 {
        self.bits as f64 / 10f64.powi(i32::from(self.scale))
    }

    fn bits_at(self, target_scale: u8) -> Option<i128> {
        debug_assert!(target_scale >= self.scale);
        self.bits.checked_mul(pow10(target_scale - self.scale))
    }

    fn normalized_parts(self) -> (i128, u8) {
        let mut bits = self.bits;
        let mut scale = self.scale;
        while scale > 0 && bits % 10 == 0 {
            bits /= 10;
            scale -= 1;
        }
        (bits, scale)
    }
}

impl PartialEq for FixedPoint {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for FixedPoint {}

impl PartialOrd for FixedPoint {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FixedPoint {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let target = self.scale.max(other.scale);
        match (self.bits_at(target), other.bits_at(target)) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => self
                .to_f64()
                .partial_cmp(&other.to_f64())
                .unwrap_or(std::cmp::Ordering::Equal),
        }
    }
}

impl std::hash::Hash for FixedPoint {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let (bits, scale) = self.normalized_parts();
        bits.hash(state);
        scale.hash(state);
    }
}

impl fmt::Display for FixedPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scale = usize::from(self.scale);
        if scale == 0 {
            return write!(f, "{}", self.bits);
        }
        let negative = self.bits < 0;
        let abs = self.bits.unsigned_abs();
        let factor = 10u128.pow(u32::from(self.scale));
        let int_part = abs / factor;
        let frac_part = abs % factor;
        if negative {
            f.write_str("-")?;
        }
        write!(f, "{int_part}.{frac_part:0width$}", width = scale)
    }
}

impl FromStr for FixedPoint {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for FixedPoint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for FixedPoint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(DeError::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Price(FixedPoint);

impl Price {
    pub fn from_fixed(value: FixedPoint) -> Result<Self, DomainError> {
        if !value.is_positive() {
            return Err(DomainError::NonPositivePrice);
        }
        let scaled = value.with_scale(PRICE_SCALE)?;
        if !scaled.is_positive() {
            return Err(DomainError::NonPositivePrice);
        }
        Ok(Self(scaled))
    }

    pub fn parse(s: &str) -> Result<Self, DomainError> {
        Self::from_fixed(FixedPoint::parse(s)?)
    }

    pub fn from_krw_int(krw: i64) -> Result<Self, DomainError> {
        if krw <= 0 {
            return Err(DomainError::NonPositivePrice);
        }
        Self::from_fixed(FixedPoint::from_int(krw))
    }

    pub fn from_scale4_bits(bits: i128) -> Result<Self, DomainError> {
        Self::from_fixed(FixedPoint::from_i128(bits, PRICE_SCALE)?)
    }

    pub const fn amount(self) -> FixedPoint {
        self.0
    }

    pub const fn scale4_bits(self) -> i128 {
        self.0.bits()
    }

    pub fn to_f64(self) -> f64 {
        self.0.to_f64()
    }
}

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Serialize for Price {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for Price {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(DeError::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct WeightPpm(u32);

impl WeightPpm {
    pub const ZERO: Self = Self(0);
    pub const ONE: Self = Self(WEIGHT_SCALE_PPM);

    pub fn new(ppm: u32) -> Result<Self, DomainError> {
        if ppm > WEIGHT_SCALE_PPM {
            Err(DomainError::WeightOutOfRange { value: ppm })
        } else {
            Ok(Self(ppm))
        }
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub fn as_decimal_string(self) -> String {
        let whole = self.0 / WEIGHT_SCALE_PPM;
        let frac = self.0 % WEIGHT_SCALE_PPM;
        format!("{whole}.{frac:06}")
    }
}

impl<'de> Deserialize<'de> for WeightPpm {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = u32::deserialize(deserializer)?;
        Self::new(raw).map_err(DeError::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentHash(String);

impl ContentHash {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        Self(format!("sha256:{hex}"))
    }

    pub fn parse(s: &str) -> Result<Self, DomainError> {
        let rest = s
            .strip_prefix("sha256:")
            .ok_or(DomainError::InvalidContentHash)?;
        if rest.len() == 64 && rest.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(format!("sha256:{}", rest.to_ascii_lowercase())))
        } else {
            Err(DomainError::InvalidContentHash)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ContentHash {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for ContentHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(DeError::custom)
    }
}

/// Wrapper for secrets. Redacts Debug and Display and intentionally omits Serialize.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl<T> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountFingerprint(ContentHash);

impl AccountFingerprint {
    pub fn from_salted_account(
        salt: &[u8],
        cano: &Secret<String>,
        acnt_prdt_cd: &Secret<String>,
    ) -> Result<Self, DomainError> {
        let c = cano.expose();
        let p = acnt_prdt_cd.expose();
        if salt.is_empty()
            || c.len() != 8
            || !c.bytes().all(|b| b.is_ascii_digit())
            || p.len() != 2
            || !p.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(DomainError::InvalidAccountIdentifier);
        }
        let mut buf = Vec::with_capacity(salt.len() + 32);
        buf.extend_from_slice(b"lagrange-v2-vts-account-v1\0");
        buf.extend_from_slice(salt);
        buf.push(0);
        buf.extend_from_slice(c.as_bytes());
        buf.push(b'-');
        buf.extend_from_slice(p.as_bytes());
        Ok(Self(ContentHash::from_bytes(&buf)))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum OrderSide {
    Sell,
    Buy,
}

impl OrderSide {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sell => "SELL",
            Self::Buy => "BUY",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyBar {
    pub instrument_id: InstrumentId,
    pub trading_date: TradingDate,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub adj_close: Price,
    pub volume: u64,
    pub trading_value: Option<u64>,
}

impl DailyBar {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.low > self.open
            || self.open > self.high
            || self.low > self.close
            || self.close > self.high
        {
            return Err(DomainError::InvalidOhlcEnvelope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StockMembershipState {
    Requested,
    Validating,
    Backfilling,
    Materializing,
    Ready,
    InsufficientHistory,
    Failed,
    Disabled,
}

impl StockMembershipState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "REQUESTED",
            Self::Validating => "VALIDATING",
            Self::Backfilling => "BACKFILLING",
            Self::Materializing => "MATERIALIZING",
            Self::Ready => "READY",
            Self::InsufficientHistory => "INSUFFICIENT_HISTORY",
            Self::Failed => "FAILED",
            Self::Disabled => "DISABLED",
        }
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Requested, Self::Validating | Self::Disabled)
                | (
                    Self::Validating,
                    Self::Backfilling | Self::Failed | Self::Disabled
                )
                | (
                    Self::Backfilling,
                    Self::Materializing | Self::InsufficientHistory | Self::Failed | Self::Disabled
                )
                | (
                    Self::Materializing,
                    Self::Ready | Self::InsufficientHistory | Self::Failed | Self::Disabled
                )
                | (Self::Ready, Self::Disabled)
                | (Self::InsufficientHistory, Self::Requested | Self::Disabled)
                | (Self::Failed, Self::Requested | Self::Disabled)
        )
    }

    pub fn transition_to(self, next: Self) -> Result<Self, DomainError> {
        if self.can_transition_to(next) {
            Ok(next)
        } else {
            Err(DomainError::IllegalMembershipTransition {
                from: self,
                to: next,
            })
        }
    }
}

impl fmt::Display for StockMembershipState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FailureCode(String);

impl FailureCode {
    pub fn parse(value: &str) -> Result<Self, DomainError> {
        let b = value.as_bytes();
        let valid = !b.is_empty()
            && b.len() <= 64
            && b[0].is_ascii_uppercase()
            && b[1..]
                .iter()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_');
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(DomainError::InvalidFailureCode)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FailureCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for FailureCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for FailureCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(DeError::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UniverseHash(ContentHash);

impl UniverseHash {
    pub fn from_active_ready<'a>(
        instruments: impl IntoIterator<Item = &'a InstrumentId>,
    ) -> Result<Self, DomainError> {
        let mut sorted = BTreeSet::new();
        let mut count = 0usize;
        for id in instruments {
            count += 1;
            sorted.insert(id.canonical());
        }
        if sorted.len() != count {
            return Err(DomainError::InvalidUniverse);
        }
        let joined = sorted.into_iter().collect::<Vec<_>>().join("\n");
        Ok(Self(ContentHash::from_bytes(joined.as_bytes())))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_never_leaks_in_debug_or_display() {
        let s = Secret::new("top-secret-app-key-12345".to_owned());
        assert_eq!(format!("{s:?}"), "<redacted>");
        assert_eq!(format!("{s}"), "<redacted>");
    }

    #[test]
    fn account_fingerprint_hashes_valid_cano_without_storing_raw() {
        let cano = Secret::new("50123456".to_owned());
        let prdt = Secret::new("01".to_owned());
        let fp = AccountFingerprint::from_salted_account(b"salt-v1", &cano, &prdt).unwrap();
        assert!(fp.as_str().starts_with("sha256:"));
        assert!(!fp.as_str().contains("50123456"));
        assert!(
            AccountFingerprint::from_salted_account(b"salt-v1", &Secret::new("123".into()), &prdt)
                .is_err()
        );
    }

    #[test]
    fn fixed_point_rounding_and_arithmetic() {
        let a = FixedPoint::parse("100.125").unwrap();
        assert_eq!(a.with_scale(2).unwrap().to_string(), "100.12");
        let b = FixedPoint::parse("100.135").unwrap();
        assert_eq!(b.with_scale(2).unwrap().to_string(), "100.14");
        assert_eq!(FixedPoint::parse("10.01").unwrap().ceil_i128(), 11);
        assert_eq!(FixedPoint::parse("10.99").unwrap().floor_i128(), 10);
    }

    #[test]
    fn month_end_back_matches_python_calendar_math() {
        let d = TradingDate::parse("2026-03-15").unwrap();
        assert_eq!(
            d.month_end_back(1).unwrap(),
            TradingDate::parse("2026-02-28").unwrap()
        );
        assert_eq!(
            d.month_end_back(12).unwrap(),
            TradingDate::parse("2025-03-31").unwrap()
        );
        let leap = TradingDate::parse("2024-03-10").unwrap();
        assert_eq!(
            leap.month_end_back(1).unwrap(),
            TradingDate::parse("2024-02-29").unwrap()
        );
        assert_eq!(d.month_end_back(u32::MAX), Err(DomainError::InvalidDate));
        assert_eq!(
            FixedPoint::from_i128(i128::MIN, 0)
                .unwrap()
                .checked_div(FixedPoint::from_i128(-1, 0).unwrap(), 0),
            Err(DomainError::Overflow { operation: "div" })
        );
    }

    #[test]
    fn stock_membership_fsm_rejects_illegal_edges() {
        assert!(
            StockMembershipState::Requested.can_transition_to(StockMembershipState::Validating)
        );
        assert!(
            StockMembershipState::Materializing
                .transition_to(StockMembershipState::Ready)
                .is_ok()
        );
        assert!(
            StockMembershipState::Requested
                .transition_to(StockMembershipState::Ready)
                .is_err()
        );
        assert!(
            StockMembershipState::Disabled
                .transition_to(StockMembershipState::Requested)
                .is_err()
        );
    }
}
