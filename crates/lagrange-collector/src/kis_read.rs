//! Sealed read-only KIS Open API client (`9 GETs + POST /oauth2/tokenP`).
//!
//! Only the closed [`ReadChannel`] allowlist and the fixed token endpoint are
//! reachable. The production origin is a compile-time constant, redirects and
//! proxies are disabled, credentials and tokens are held in `Secret<String>`,
//! and no error value ever carries a raw broker body or free-form message.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use lagrange_core::domain::{InstrumentId, Secret, TradingDate};
use serde_json::Value;
use thiserror::Error;

pub const KIS_READ_ORIGIN: &str = "https://openapi.koreainvestment.com:9443";
pub const TOKEN_PATH: &str = "/oauth2/tokenP";
pub const KIS_READ_MAX_RPS: u32 = 1;
pub const KSD_MAX_PAGES: usize = 10;
pub const KSD_MAX_ROWS_PER_PAGE: usize = 100;
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(300);
const DEFAULT_TOKEN_TTL_SECS: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
}

/// The only nine read-only GET endpoints reachable from this client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadChannel {
    DailyItemChartPrice,
    InquirePrice,
    CheckHoliday,
    PaidInCapitalIncrease,
    BonusIssue,
    Dividend,
    MergerSplit,
    ReverseSplit,
    CapitalDecrease,
}

impl ReadChannel {
    pub const ALL: [Self; 9] = [
        Self::DailyItemChartPrice,
        Self::InquirePrice,
        Self::CheckHoliday,
        Self::PaidInCapitalIncrease,
        Self::BonusIssue,
        Self::Dividend,
        Self::MergerSplit,
        Self::ReverseSplit,
        Self::CapitalDecrease,
    ];

    pub const fn method(self) -> HttpMethod {
        HttpMethod::Get
    }

    pub const fn path(self) -> &'static str {
        match self {
            Self::DailyItemChartPrice => {
                "/uapi/domestic-stock/v1/quotations/inquire-daily-itemchartprice"
            }
            Self::InquirePrice => "/uapi/domestic-stock/v1/quotations/inquire-price",
            Self::CheckHoliday => "/uapi/domestic-stock/v1/quotations/chk-holiday",
            Self::PaidInCapitalIncrease => "/uapi/domestic-stock/v1/ksdinfo/paidin-capin",
            Self::BonusIssue => "/uapi/domestic-stock/v1/ksdinfo/bonus-issue",
            Self::Dividend => "/uapi/domestic-stock/v1/ksdinfo/dividend",
            Self::MergerSplit => "/uapi/domestic-stock/v1/ksdinfo/merger-split",
            Self::ReverseSplit => "/uapi/domestic-stock/v1/ksdinfo/rev-split",
            Self::CapitalDecrease => "/uapi/domestic-stock/v1/ksdinfo/cap-dcrs",
        }
    }

    pub const fn tr_id(self) -> &'static str {
        match self {
            Self::DailyItemChartPrice => "FHKST03010100",
            Self::InquirePrice => "FHKST01010100",
            Self::CheckHoliday => "CTCA0903R",
            Self::PaidInCapitalIncrease => "HHKDB669100C0",
            Self::BonusIssue => "HHKDB669101C0",
            Self::Dividend => "HHKDB669102C0",
            Self::MergerSplit => "HHKDB669104C0",
            Self::ReverseSplit => "HHKDB669105C0",
            Self::CapitalDecrease => "HHKDB669106C0",
        }
    }

    pub fn from_path(path: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|channel| channel.path() == path)
    }
}

/// The seven logical KSD action classes queried for the ETF11 universe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KsdActionClass {
    PaidInSubscription,
    PaidInRecord,
    BonusIssue,
    Dividend,
    MergerSplit,
    ReverseSplit,
    CapitalDecrease,
}

impl KsdActionClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PaidInSubscription => "paidin-subscription",
            Self::PaidInRecord => "paidin-record",
            Self::BonusIssue => "bonus-issue",
            Self::Dividend => "dividend",
            Self::MergerSplit => "merger-split",
            Self::ReverseSplit => "reverse-split",
            Self::CapitalDecrease => "capital-decrease",
        }
    }

    pub const fn halt_code(self) -> &'static str {
        match self {
            Self::PaidInSubscription => "PAIDIN_SUBSCRIPTION",
            Self::PaidInRecord => "PAIDIN_RECORD",
            Self::BonusIssue => "BONUS_ISSUE",
            Self::Dividend => "DIVIDEND",
            Self::MergerSplit => "MERGER_SPLIT",
            Self::ReverseSplit => "REVERSE_SPLIT",
            Self::CapitalDecrease => "CAPITAL_DECREASE",
        }
    }
}

impl fmt::Display for KsdActionClass {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KsdActionSpec {
    pub class: KsdActionClass,
    pub kind: &'static str,
    pub channel: ReadChannel,
    pub path: &'static str,
    pub tr_id: &'static str,
    pub fixed_params: &'static [(&'static str, &'static str)],
    pub extra: &'static [(&'static str, &'static str)],
}

impl KsdActionSpec {
    pub const fn kind(self) -> &'static str {
        self.class.as_str()
    }

    pub const fn path(self) -> &'static str {
        self.channel.path()
    }

    pub const fn tr_id(self) -> &'static str {
        self.channel.tr_id()
    }

    pub const fn extra(self) -> &'static [(&'static str, &'static str)] {
        self.extra
    }
}

pub const KIS_ACTION_SPECS: [KsdActionSpec; 7] = [
    KsdActionSpec {
        class: KsdActionClass::PaidInSubscription,
        kind: "paidin-subscription",
        channel: ReadChannel::PaidInCapitalIncrease,
        path: "/uapi/domestic-stock/v1/ksdinfo/paidin-capin",
        tr_id: "HHKDB669100C0",
        fixed_params: &[("GB1", "1")],
        extra: &[("GB1", "1")],
    },
    KsdActionSpec {
        class: KsdActionClass::PaidInRecord,
        kind: "paidin-record",
        channel: ReadChannel::PaidInCapitalIncrease,
        path: "/uapi/domestic-stock/v1/ksdinfo/paidin-capin",
        tr_id: "HHKDB669100C0",
        fixed_params: &[("GB1", "2")],
        extra: &[("GB1", "2")],
    },
    KsdActionSpec {
        class: KsdActionClass::BonusIssue,
        kind: "bonus-issue",
        channel: ReadChannel::BonusIssue,
        path: "/uapi/domestic-stock/v1/ksdinfo/bonus-issue",
        tr_id: "HHKDB669101C0",
        fixed_params: &[],
        extra: &[],
    },
    KsdActionSpec {
        class: KsdActionClass::Dividend,
        kind: "dividend",
        channel: ReadChannel::Dividend,
        path: "/uapi/domestic-stock/v1/ksdinfo/dividend",
        tr_id: "HHKDB669102C0",
        fixed_params: &[("GB1", "0"), ("HIGH_GB", "")],
        extra: &[("GB1", "0"), ("HIGH_GB", "")],
    },
    KsdActionSpec {
        class: KsdActionClass::MergerSplit,
        kind: "merger-split",
        channel: ReadChannel::MergerSplit,
        path: "/uapi/domestic-stock/v1/ksdinfo/merger-split",
        tr_id: "HHKDB669104C0",
        fixed_params: &[],
        extra: &[],
    },
    KsdActionSpec {
        class: KsdActionClass::ReverseSplit,
        kind: "reverse-split",
        channel: ReadChannel::ReverseSplit,
        path: "/uapi/domestic-stock/v1/ksdinfo/rev-split",
        tr_id: "HHKDB669105C0",
        fixed_params: &[("MARKET_GB", "0")],
        extra: &[("MARKET_GB", "0")],
    },
    KsdActionSpec {
        class: KsdActionClass::CapitalDecrease,
        kind: "capital-decrease",
        channel: ReadChannel::CapitalDecrease,
        path: "/uapi/domestic-stock/v1/ksdinfo/cap-dcrs",
        tr_id: "HHKDB669106C0",
        fixed_params: &[],
        extra: &[],
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    #[error("http client construction failed")]
    ClientBuild,
    #[error("forbidden request rejected by sealed allowlist")]
    ForbiddenRequest,
    #[error("invalid request url")]
    InvalidUrl,
    #[error("http request failed")]
    RequestFailed,
    #[error("http response body read failed")]
    BodyReadFailed,
}

/// Outbound request carrying every sensitive value inside `Secret`.
#[derive(Clone, PartialEq, Eq)]
pub struct SafeHttpRequest {
    pub method: HttpMethod,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, Secret<String>)>,
    pub body: Secret<Vec<u8>>,
}

impl SafeHttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.expose().as_str())
    }
}

impl fmt::Debug for SafeHttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names = self
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        formatter
            .debug_struct("SafeHttpRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("query", &self.query)
            .field("header_names", &header_names)
            .field("body_len", &self.body.expose().len())
            .finish()
    }
}

/// Inbound response. `Debug` never prints raw body bytes or header values.
#[derive(Clone, PartialEq, Eq)]
pub struct SafeHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl SafeHttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for SafeHttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names = self
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        formatter
            .debug_struct("SafeHttpResponse")
            .field("status", &self.status)
            .field("header_names", &header_names)
            .field("body_len", &self.body.len())
            .finish()
    }
}

#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(&self, request: SafeHttpRequest) -> Result<SafeHttpResponse, TransportError>;
}

/// Production transport with a fixed origin, no redirects, and no proxy.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| TransportError::ClientBuild)?;
        Ok(Self { client })
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(&self, request: SafeHttpRequest) -> Result<SafeHttpResponse, TransportError> {
        validate_allowed_request(&request)?;
        let mut url =
            reqwest::Url::parse(KIS_READ_ORIGIN).map_err(|_| TransportError::InvalidUrl)?;
        url.set_path(&request.path);
        url.set_query(None);
        if !request.query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in &request.query {
                pairs.append_pair(key, value);
            }
        }
        let method = match request.method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
        };
        let mut builder = self.client.request(method, url);
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.expose().as_str());
        }
        if !request.body.expose().is_empty() {
            builder = builder.body(request.body.expose().clone());
        }
        let response = builder
            .send()
            .await
            .map_err(|_| TransportError::RequestFailed)?;
        let status = response.status().as_u16();
        let mut headers = Vec::new();
        for (name, value) in response.headers() {
            if let Ok(text) = value.to_str() {
                headers.push((name.as_str().to_owned(), text.to_owned()));
            }
        }
        let body = response
            .bytes()
            .await
            .map_err(|_| TransportError::BodyReadFailed)?
            .to_vec();
        Ok(SafeHttpResponse {
            status,
            headers,
            body,
        })
    }
}

fn validate_allowed_request(request: &SafeHttpRequest) -> Result<(), TransportError> {
    match request.method {
        HttpMethod::Post => {
            if request.path == TOKEN_PATH && request.query.is_empty() {
                Ok(())
            } else {
                Err(TransportError::ForbiddenRequest)
            }
        }
        HttpMethod::Get => {
            let Some(channel) = ReadChannel::from_path(&request.path) else {
                return Err(TransportError::ForbiddenRequest);
            };
            if request.header("tr_id") != Some(channel.tr_id()) {
                return Err(TransportError::ForbiddenRequest);
            }
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KisReadError {
    #[error("holiday calendar quota exceeded for this run")]
    HolidayQuotaExceeded,
    #[error("KSD result is truncated or exceeds the bounded page limit")]
    KsdResultTruncated,
    #[error("unexpected HTTP continuation marker")]
    UnexpectedContinuation,
    #[error("invalid parameter: {0}")]
    InvalidParameter(&'static str),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("unexpected HTTP status {0}")]
    HttpStatus(u16),
    #[error("broker rejected request")]
    BrokerRejected,
    #[error("malformed broker response")]
    MalformedResponse,
    #[error("missing response field: {0}")]
    MissingField(&'static str),
    #[error("token request rejected")]
    TokenRejected,
    #[error("token response malformed or empty")]
    TokenMalformed,
}

/// Redaction-safe raw GET reply.
#[derive(Clone, PartialEq, Eq)]
pub struct RawKismarketReply {
    pub body: Vec<u8>,
    pub tr_cont: Option<String>,
}

impl fmt::Debug for RawKismarketReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RawKismarketReply")
            .field("body_len", &self.body.len())
            .field("tr_cont", &self.tr_cont)
            .finish()
    }
}

/// One KSD page retained in memory for audit and Raw evidence commit.
#[derive(Clone, PartialEq, Eq)]
pub struct KsdPage {
    pub class: KsdActionClass,
    pub symbol: String,
    pub body: Vec<u8>,
}

impl KsdPage {
    pub fn new(class: KsdActionClass, symbol: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            class,
            symbol: symbol.into(),
            body,
        }
    }
}

impl fmt::Debug for KsdPage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KsdPage")
            .field("class", &self.class)
            .field("symbol", &self.symbol)
            .field("body_len", &self.body.len())
            .finish()
    }
}

pub type RawKsdPage = KsdPage;

#[derive(Clone)]
struct CachedToken {
    access_token: Secret<String>,
    expires_at: tokio::time::Instant,
}

/// Read-only KIS client with single-flight token cache and global pacing.
pub struct KisReadClient<T: HttpTransport> {
    transport: T,
    app_key: Secret<String>,
    app_secret: Secret<String>,
    token_cache: tokio::sync::Mutex<Option<CachedToken>>,
    last_request: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    min_interval: Duration,
    holiday_called: AtomicBool,
    get_count: AtomicU32,
}

impl<T: HttpTransport> KisReadClient<T> {
    pub fn new(transport: T, app_key: Secret<String>, app_secret: Secret<String>) -> Self {
        Self::with_min_interval(transport, app_key, app_secret, Duration::from_secs(1))
    }

    pub fn with_min_interval(
        transport: T,
        app_key: Secret<String>,
        app_secret: Secret<String>,
        min_interval: Duration,
    ) -> Self {
        Self {
            transport,
            app_key,
            app_secret,
            token_cache: tokio::sync::Mutex::new(None),
            last_request: tokio::sync::Mutex::new(None),
            min_interval,
            holiday_called: AtomicBool::new(false),
            get_count: AtomicU32::new(0),
        }
    }

    pub fn with_pacing(
        transport: T,
        app_key: Secret<String>,
        app_secret: Secret<String>,
        min_interval: Duration,
    ) -> Self {
        Self::with_min_interval(transport, app_key, app_secret, min_interval)
    }

    pub fn kis_get_count(&self) -> u32 {
        self.get_count.load(Ordering::Relaxed)
    }

    async fn pace(&self) {
        let mut last = self.last_request.lock().await;
        if let Some(previous) = *last {
            let next = previous + self.min_interval;
            let now = tokio::time::Instant::now();
            if next > now {
                tokio::time::sleep_until(next).await;
            }
        }
        *last = Some(tokio::time::Instant::now());
    }

    async fn access_token(&self) -> Result<Secret<String>, KisReadError> {
        let mut guard = self.token_cache.lock().await;
        let now = tokio::time::Instant::now();
        if let Some(cached) = guard.as_ref()
            && cached
                .expires_at
                .checked_duration_since(now)
                .is_some_and(|remaining| remaining > TOKEN_REFRESH_MARGIN)
        {
            return Ok(cached.access_token.clone());
        }

        self.pace().await;
        let payload = serde_json::json!({
            "grant_type": "client_credentials",
            "appkey": self.app_key.expose(),
            "appsecret": self.app_secret.expose(),
        });
        let body = serde_json::to_vec(&payload).map_err(|_| KisReadError::TokenMalformed)?;
        let request = SafeHttpRequest {
            method: HttpMethod::Post,
            path: TOKEN_PATH.to_owned(),
            query: Vec::new(),
            headers: vec![(
                "content-type".to_owned(),
                Secret::new("application/json".to_owned()),
            )],
            body: Secret::new(body),
        };
        let response = self.transport.send(request).await?;
        if !(200..300).contains(&response.status) {
            return Err(KisReadError::TokenRejected);
        }
        let document: Value =
            serde_json::from_slice(&response.body).map_err(|_| KisReadError::TokenMalformed)?;
        let access_token = document
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or(KisReadError::TokenMalformed)?;
        let ttl_secs = document
            .get("expires_in")
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse::<u64>().ok()))
            })
            .unwrap_or(DEFAULT_TOKEN_TTL_SECS);
        let issued = CachedToken {
            access_token: Secret::new(access_token.to_owned()),
            expires_at: tokio::time::Instant::now() + Duration::from_secs(ttl_secs),
        };
        let token = issued.access_token.clone();
        *guard = Some(issued);
        Ok(token)
    }

    pub async fn get_channel(
        &self,
        channel: ReadChannel,
        query: &[(&str, &str)],
        tr_cont: Option<&str>,
    ) -> Result<RawKismarketReply, KisReadError> {
        let owned = query
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<Vec<_>>();
        self.get_channel_owned(channel, &owned, tr_cont).await
    }

    async fn get_channel_owned(
        &self,
        channel: ReadChannel,
        query: &[(String, String)],
        tr_cont: Option<&str>,
    ) -> Result<RawKismarketReply, KisReadError> {
        let token = self.access_token().await?;
        self.pace().await;
        self.get_count.fetch_add(1, Ordering::Relaxed);

        let headers = vec![
            (
                "authorization".to_owned(),
                Secret::new(format!("Bearer {}", token.expose())),
            ),
            ("appkey".to_owned(), self.app_key.clone()),
            ("appsecret".to_owned(), self.app_secret.clone()),
            ("tr_id".to_owned(), Secret::new(channel.tr_id().to_owned())),
            (
                "tr_cont".to_owned(),
                Secret::new(tr_cont.unwrap_or("").to_owned()),
            ),
            ("custtype".to_owned(), Secret::new("P".to_owned())),
        ];
        let request = SafeHttpRequest {
            method: HttpMethod::Get,
            path: channel.path().to_owned(),
            query: query.to_vec(),
            headers,
            body: Secret::new(Vec::new()),
        };
        let response = self.transport.send(request).await?;
        if !(200..300).contains(&response.status) {
            return Err(KisReadError::HttpStatus(response.status));
        }
        validate_kis_body(&response.body)?;
        let tr_cont = response.header("tr_cont").map(str::to_owned).or_else(|| {
            serde_json::from_slice::<Value>(&response.body)
                .ok()
                .and_then(|document| {
                    document
                        .get("tr_cont")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
        });
        let body = response.body;
        Ok(RawKismarketReply { body, tr_cont })
    }

    pub async fn fetch_daily_bars(
        &self,
        symbol: &InstrumentId,
        from: TradingDate,
        to: TradingDate,
        org_adj_prc: &str,
    ) -> Result<Vec<RawKismarketReply>, KisReadError> {
        if from > to {
            return Err(KisReadError::InvalidParameter("date_range"));
        }
        if org_adj_prc != "0" && org_adj_prc != "1" {
            return Err(KisReadError::InvalidParameter("FID_ORG_ADJ_PRC"));
        }
        let mut replies = Vec::new();
        let mut current_end = to;
        loop {
            let earliest = current_end
                .checked_add_days(-99)
                .map_err(|_| KisReadError::InvalidParameter("date_range"))?;
            let window_start = if earliest < from { from } else { earliest };
            let start_text = compact_date(window_start);
            let end_text = compact_date(current_end);
            let query = [
                ("FID_COND_MRKT_DIV_CODE", "J"),
                ("FID_INPUT_ISCD", symbol.symbol()),
                ("FID_INPUT_DATE_1", start_text.as_str()),
                ("FID_INPUT_DATE_2", end_text.as_str()),
                ("FID_PERIOD_DIV_CODE", "D"),
                ("FID_ORG_ADJ_PRC", org_adj_prc),
            ];
            let reply = self
                .get_channel(ReadChannel::DailyItemChartPrice, &query, None)
                .await?;
            if reply.tr_cont.as_deref().is_some_and(is_continuation_marker) {
                return Err(KisReadError::UnexpectedContinuation);
            }
            replies.push(reply);
            if window_start <= from {
                break;
            }
            current_end = window_start
                .checked_add_days(-1)
                .map_err(|_| KisReadError::InvalidParameter("date_range"))?;
        }
        Ok(replies)
    }

    pub async fn fetch_reference_price(
        &self,
        symbol: &InstrumentId,
    ) -> Result<RawKismarketReply, KisReadError> {
        let query = [
            ("FID_COND_MRKT_DIV_CODE", "J"),
            ("FID_INPUT_ISCD", symbol.symbol()),
        ];
        let reply = self
            .get_channel(ReadChannel::InquirePrice, &query, None)
            .await?;
        if reply.tr_cont.as_deref().is_some_and(is_continuation_marker) {
            return Err(KisReadError::UnexpectedContinuation);
        }
        Ok(reply)
    }

    pub async fn fetch_calendar_once(
        &self,
        base_date: TradingDate,
    ) -> Result<RawKismarketReply, KisReadError> {
        if self
            .holiday_called
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(KisReadError::HolidayQuotaExceeded);
        }
        let base_date_str = compact_date(base_date);
        let query = [
            ("BASS_DT", base_date_str.as_str()),
            ("CTX_AREA_FK", ""),
            ("CTX_AREA_NK", ""),
        ];
        // KIS `chk-holiday` (`CTCA0903R`) returns ~24 days per page and sets
        // `tr_cont` to `M`/`F` when future months exist. KIS policy limits
        // callers to one call per run, so this endpoint uses single-page
        // semantics and never follows or rejects `tr_cont`.
        self.get_channel(ReadChannel::CheckHoliday, &query, None)
            .await
    }

    pub async fn fetch_etf11_ksd_actions(
        &self,
        symbol: &InstrumentId,
        from: TradingDate,
        to: TradingDate,
    ) -> Result<Vec<KsdPage>, KisReadError> {
        if from > to {
            return Err(KisReadError::InvalidParameter("date_range"));
        }
        let from_text = compact_date(from);
        let to_text = compact_date(to);
        let mut pages = Vec::new();
        for spec in KIS_ACTION_SPECS {
            let mut query = vec![
                ("CTS".to_owned(), String::new()),
                ("F_DT".to_owned(), from_text.clone()),
                ("T_DT".to_owned(), to_text.clone()),
                ("SHT_CD".to_owned(), symbol.symbol().to_owned()),
            ];
            for (key, value) in spec.extra() {
                query.push(((*key).to_owned(), (*value).to_owned()));
            }
            let mut request_cont = String::new();
            for page in 1..=KSD_MAX_PAGES {
                let continuation = if request_cont.is_empty() {
                    None
                } else {
                    Some(request_cont.as_str())
                };
                let reply = self
                    .get_channel_owned(spec.channel, &query, continuation)
                    .await?;
                let marker = reply.tr_cont.as_deref().filter(|value| !value.is_empty());
                let row_count = ksd_output_row_count(&reply.body)?;
                let follows = marker == Some("M");
                let truncated = marker == Some("F") || row_count >= KSD_MAX_ROWS_PER_PAGE;
                let body = reply.body;
                if follows {
                    pages.push(KsdPage::new(spec.class, symbol.symbol().to_owned(), body));
                    if page == KSD_MAX_PAGES {
                        return Err(KisReadError::KsdResultTruncated);
                    }
                    request_cont = "N".to_owned();
                    continue;
                }
                if truncated {
                    return Err(KisReadError::KsdResultTruncated);
                }
                pages.push(KsdPage::new(spec.class, symbol.symbol().to_owned(), body));
                break;
            }
        }
        Ok(pages)
    }
}

fn is_continuation_marker(marker: &str) -> bool {
    matches!(marker.trim(), "M" | "F")
}

fn compact_date(date: TradingDate) -> String {
    date.to_string().replace('-', "")
}

fn validate_kis_body(body: &[u8]) -> Result<(), KisReadError> {
    let document: Value =
        serde_json::from_slice(body).map_err(|_| KisReadError::MalformedResponse)?;
    let object = document
        .as_object()
        .ok_or(KisReadError::MalformedResponse)?;
    match object.get("rt_cd").and_then(Value::as_str) {
        Some("0") => Ok(()),
        Some(_) => Err(KisReadError::BrokerRejected),
        None => Err(KisReadError::MalformedResponse),
    }
}

fn ksd_output_row_count(body: &[u8]) -> Result<usize, KisReadError> {
    let document: Value =
        serde_json::from_slice(body).map_err(|_| KisReadError::MalformedResponse)?;
    let object = document
        .as_object()
        .ok_or(KisReadError::MalformedResponse)?;
    match object.get("output1") {
        Some(Value::Array(rows)) => Ok(rows.len()),
        Some(Value::Object(_)) | Some(Value::Null) => Ok(0),
        Some(_) => Err(KisReadError::MalformedResponse),
        None => Err(KisReadError::MissingField("output1")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone)]
    #[allow(dead_code)]
    struct RecordedRequest {
        method: HttpMethod,
        path: String,
        query: Vec<(String, String)>,
        tr_id: Option<String>,
        tr_cont: Option<String>,
        authorization: Option<String>,
    }

    type FakeHandler =
        dyn Fn(&SafeHttpRequest, usize) -> Result<SafeHttpResponse, TransportError> + Send + Sync;

    struct FakeTransport {
        state: Mutex<Vec<RecordedRequest>>,
        handler: Arc<FakeHandler>,
    }

    impl FakeTransport {
        fn new(
            handler: impl Fn(&SafeHttpRequest, usize) -> Result<SafeHttpResponse, TransportError>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                state: Mutex::new(Vec::new()),
                handler: Arc::new(handler),
            }
        }

        fn recorded(&self) -> Vec<RecordedRequest> {
            self.state.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl HttpTransport for FakeTransport {
        async fn send(&self, request: SafeHttpRequest) -> Result<SafeHttpResponse, TransportError> {
            let index = {
                let mut state = self.state.lock().expect("lock");
                let index = state.len();
                state.push(RecordedRequest {
                    method: request.method,
                    path: request.path.clone(),
                    query: request.query.clone(),
                    tr_id: request.header("tr_id").map(str::to_owned),
                    tr_cont: request.header("tr_cont").map(str::to_owned),
                    authorization: request.header("authorization").map(str::to_owned),
                });
                index
            };
            (self.handler)(&request, index)
        }
    }

    fn ok_json(body: &str, tr_cont: Option<&str>) -> SafeHttpResponse {
        SafeHttpResponse {
            status: 200,
            headers: tr_cont
                .map(|value| vec![("tr_cont".to_owned(), value.to_owned())])
                .unwrap_or_default(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn token_response() -> SafeHttpResponse {
        SafeHttpResponse {
            status: 200,
            headers: Vec::new(),
            body: br#"{"access_token":"fixture-token-secret","expires_in":3600}"#.to_vec(),
        }
    }

    fn daily_body() -> String {
        r#"{"rt_cd":"0","output1":{},"output2":[]}"#.to_owned()
    }

    fn ksd_body(rows: usize, tr_cont: Option<&str>) -> SafeHttpResponse {
        let output = vec![serde_json::json!({"stk_shrn_iscd": "069500"}); rows];
        let body = serde_json::json!({"rt_cd": "0", "output1": output}).to_string();
        ok_json(&body, tr_cont)
    }

    fn client<T: HttpTransport>(transport: T) -> KisReadClient<T> {
        KisReadClient::with_min_interval(
            transport,
            Secret::new("fixture-app-key-secret".to_owned()),
            Secret::new("fixture-app-secret-secret".to_owned()),
            Duration::ZERO,
        )
    }

    #[test]
    fn read_channels_are_exact_nine_path_and_tr_allowlist() {
        let expected = [
            (
                ReadChannel::DailyItemChartPrice,
                "/uapi/domestic-stock/v1/quotations/inquire-daily-itemchartprice",
                "FHKST03010100",
            ),
            (
                ReadChannel::InquirePrice,
                "/uapi/domestic-stock/v1/quotations/inquire-price",
                "FHKST01010100",
            ),
            (
                ReadChannel::CheckHoliday,
                "/uapi/domestic-stock/v1/quotations/chk-holiday",
                "CTCA0903R",
            ),
            (
                ReadChannel::PaidInCapitalIncrease,
                "/uapi/domestic-stock/v1/ksdinfo/paidin-capin",
                "HHKDB669100C0",
            ),
            (
                ReadChannel::BonusIssue,
                "/uapi/domestic-stock/v1/ksdinfo/bonus-issue",
                "HHKDB669101C0",
            ),
            (
                ReadChannel::Dividend,
                "/uapi/domestic-stock/v1/ksdinfo/dividend",
                "HHKDB669102C0",
            ),
            (
                ReadChannel::MergerSplit,
                "/uapi/domestic-stock/v1/ksdinfo/merger-split",
                "HHKDB669104C0",
            ),
            (
                ReadChannel::ReverseSplit,
                "/uapi/domestic-stock/v1/ksdinfo/rev-split",
                "HHKDB669105C0",
            ),
            (
                ReadChannel::CapitalDecrease,
                "/uapi/domestic-stock/v1/ksdinfo/cap-dcrs",
                "HHKDB669106C0",
            ),
        ];
        assert_eq!(ReadChannel::ALL.len(), 9);
        assert_eq!(KIS_READ_MAX_RPS, 1);
        assert_eq!(KSD_MAX_PAGES, 10);
        assert_eq!(KSD_MAX_ROWS_PER_PAGE, 100);
        for (channel, path, tr_id) in expected {
            assert_eq!(channel.method(), HttpMethod::Get);
            assert_eq!(channel.path(), path);
            assert_eq!(channel.tr_id(), tr_id);
            assert_eq!(ReadChannel::from_path(path), Some(channel));
            assert!(path.starts_with("/uapi/domestic-stock/v1/"));
        }
        let mut paths = ReadChannel::ALL
            .iter()
            .map(|channel| channel.path())
            .collect::<Vec<_>>();
        paths.sort_unstable();
        paths.dedup();
        assert_eq!(paths.len(), 9);
        assert_eq!(KIS_READ_ORIGIN, "https://openapi.koreainvestment.com:9443");
    }

    #[test]
    fn ksd_specs_cover_seven_classes_with_fixed_params() {
        assert_eq!(KIS_ACTION_SPECS.len(), 7);
        for spec in KIS_ACTION_SPECS {
            assert_eq!(spec.kind(), spec.kind);
            assert_eq!(spec.path(), spec.channel.path());
            assert_eq!(spec.tr_id(), spec.channel.tr_id());
            assert_eq!(spec.extra(), spec.fixed_params);
        }
        let classes = KIS_ACTION_SPECS
            .iter()
            .map(|spec| spec.class)
            .collect::<Vec<_>>();
        assert_eq!(
            classes,
            vec![
                KsdActionClass::PaidInSubscription,
                KsdActionClass::PaidInRecord,
                KsdActionClass::BonusIssue,
                KsdActionClass::Dividend,
                KsdActionClass::MergerSplit,
                KsdActionClass::ReverseSplit,
                KsdActionClass::CapitalDecrease,
            ]
        );
        assert_eq!(
            KIS_ACTION_SPECS[0].fixed_params.to_vec(),
            vec![("GB1", "1")]
        );
        assert_eq!(
            KIS_ACTION_SPECS[1].fixed_params.to_vec(),
            vec![("GB1", "2")]
        );
        assert!(KIS_ACTION_SPECS[2].fixed_params.is_empty());
        assert_eq!(
            KIS_ACTION_SPECS[3].fixed_params.to_vec(),
            vec![("GB1", "0"), ("HIGH_GB", "")]
        );
        assert!(KIS_ACTION_SPECS[4].fixed_params.is_empty());
        assert_eq!(
            KIS_ACTION_SPECS[5].fixed_params.to_vec(),
            vec![("MARKET_GB", "0")]
        );
        assert!(KIS_ACTION_SPECS[6].fixed_params.is_empty());
        assert_eq!(
            KIS_ACTION_SPECS[0].channel,
            ReadChannel::PaidInCapitalIncrease
        );
        assert_eq!(
            KIS_ACTION_SPECS[1].channel,
            ReadChannel::PaidInCapitalIncrease
        );
        assert_eq!(KIS_ACTION_SPECS[3].channel, ReadChannel::Dividend);
        assert_eq!(KIS_ACTION_SPECS[5].channel, ReadChannel::ReverseSplit);
    }

    #[test]
    fn forbidden_requests_are_rejected_by_sealed_allowlist() {
        let bad_get = SafeHttpRequest {
            method: HttpMethod::Get,
            path: "/uapi/domestic-stock/v1/quotations/unknown".to_owned(),
            query: Vec::new(),
            headers: vec![("tr_id".to_owned(), Secret::new("FHKST01010100".to_owned()))],
            body: Secret::new(Vec::new()),
        };
        assert_eq!(
            validate_allowed_request(&bad_get),
            Err(TransportError::ForbiddenRequest)
        );

        let wrong_tr = SafeHttpRequest {
            method: HttpMethod::Get,
            path: ReadChannel::InquirePrice.path().to_owned(),
            query: Vec::new(),
            headers: vec![("tr_id".to_owned(), Secret::new("WRONG".to_owned()))],
            body: Secret::new(Vec::new()),
        };
        assert_eq!(
            validate_allowed_request(&wrong_tr),
            Err(TransportError::ForbiddenRequest)
        );

        let bad_post = SafeHttpRequest {
            method: HttpMethod::Post,
            path: "/uapi/domestic-stock/v1/quotations/inquire-price".to_owned(),
            query: Vec::new(),
            headers: Vec::new(),
            body: Secret::new(b"{}".to_vec()),
        };
        assert_eq!(
            validate_allowed_request(&bad_post),
            Err(TransportError::ForbiddenRequest)
        );

        let token_post = SafeHttpRequest {
            method: HttpMethod::Post,
            path: TOKEN_PATH.to_owned(),
            query: Vec::new(),
            headers: Vec::new(),
            body: Secret::new(b"{}".to_vec()),
        };
        assert_eq!(validate_allowed_request(&token_post), Ok(()));
    }

    #[tokio::test]
    async fn token_is_issued_once_and_reused_across_calls() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            assert_eq!(
                request.header("authorization"),
                Some("Bearer fixture-token-secret")
            );
            assert!(request.header("appkey").is_some());
            assert!(request.header("appsecret").is_some());
            Ok(ok_json(&daily_body(), None))
        });
        let client = client(transport);
        let symbol = InstrumentId::parse("069500.KRX").expect("symbol");
        client
            .fetch_reference_price(&symbol)
            .await
            .expect("reference");
        client
            .fetch_reference_price(&symbol)
            .await
            .expect("reference again");
        client
            .fetch_daily_bars(
                &symbol,
                TradingDate::parse("2026-12-22").unwrap(),
                TradingDate::parse("2026-12-22").unwrap(),
                "1",
            )
            .await
            .expect("daily");
        let requests = client.transport.recorded();
        let token_requests = requests
            .iter()
            .filter(|request| request.path == TOKEN_PATH)
            .count();
        assert_eq!(token_requests, 1);
        assert_eq!(requests.len(), 4);
        assert_eq!(client.kis_get_count(), 3);
        assert_eq!(
            requests
                .iter()
                .find(|request| request.path == ReadChannel::InquirePrice.path())
                .and_then(|request| request.tr_id.as_deref()),
            Some("FHKST01010100")
        );
    }

    #[tokio::test]
    async fn holiday_calendar_is_called_at_most_once_per_run() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            assert_eq!(request.path, ReadChannel::CheckHoliday.path());
            Ok(ok_json(
                r#"{"rt_cd":"0","output":[{"bass_dt":"20261223","opnd_yn":"Y"}]}"#,
                None,
            ))
        });
        let client = client(transport);
        let date = TradingDate::parse("2026-12-23").unwrap();
        let reply = client.fetch_calendar_once(date).await.expect("first");
        assert!(reply.tr_cont.is_none());
        let second = client.fetch_calendar_once(date).await.expect_err("quota");
        assert!(matches!(second, KisReadError::HolidayQuotaExceeded));
        let requests = client.transport.recorded();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.path == ReadChannel::CheckHoliday.path())
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn holiday_calendar_accepts_single_page_continuation_header() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(ok_json(
                r#"{"rt_cd":"0","output":[{"bass_dt":"20261223","opnd_yn":"Y"}]}"#,
                Some("M"),
            ))
        });
        let client = client(transport);
        let date = TradingDate::parse("2026-12-23").unwrap();
        let reply = client
            .fetch_calendar_once(date)
            .await
            .expect("single-page holiday accepts tr_cont=M");
        assert_eq!(reply.tr_cont.as_deref(), Some("M"));
        let second = client.fetch_calendar_once(date).await.expect_err("quota");
        assert!(matches!(second, KisReadError::HolidayQuotaExceeded));
    }

    #[tokio::test]
    async fn daily_bars_and_reference_accept_terminal_d_e_and_reject_m_f() {
        let transport = FakeTransport::new(|request, call| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            let marker = match call {
                1 => Some("D"),
                2 => Some("E"),
                _ => Some("M"),
            };
            Ok(ok_json(&daily_body(), marker))
        });
        let client = client(transport);
        let symbol = InstrumentId::parse("069500.KRX").expect("symbol");
        let day = TradingDate::parse("2026-12-22").unwrap();
        client
            .fetch_reference_price(&symbol)
            .await
            .expect("tr_cont=D is terminal");
        client
            .fetch_daily_bars(&symbol, day, day, "1")
            .await
            .expect("tr_cont=E is terminal");
        let err = client
            .fetch_daily_bars(&symbol, day, day, "1")
            .await
            .expect_err("tr_cont=M fails closed");
        assert!(matches!(err, KisReadError::UnexpectedContinuation));
    }

    #[tokio::test]
    async fn ksd_fails_closed_on_f_marker() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(ksd_body(0, Some("F")))
        });
        let client = client(transport);
        let symbol = InstrumentId::parse("069500.KRX").unwrap();
        let error = client
            .fetch_etf11_ksd_actions(
                &symbol,
                TradingDate::parse("2026-12-22").unwrap(),
                TradingDate::parse("2026-12-23").unwrap(),
            )
            .await
            .expect_err("must fail closed");
        assert!(matches!(error, KisReadError::KsdResultTruncated));
    }

    #[tokio::test]
    async fn ksd_fails_closed_on_full_page_of_one_hundred_rows() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(ksd_body(100, None))
        });
        let kis = client(transport);
        let symbol = InstrumentId::parse("069500.KRX").unwrap();
        let error = kis
            .fetch_etf11_ksd_actions(
                &symbol,
                TradingDate::parse("2026-12-22").unwrap(),
                TradingDate::parse("2026-12-23").unwrap(),
            )
            .await
            .expect_err("must fail closed");
        assert!(matches!(error, KisReadError::KsdResultTruncated));

        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(ksd_body(99, Some("E")))
        });
        let kis = client(transport);
        let pages = kis
            .fetch_etf11_ksd_actions(
                &symbol,
                TradingDate::parse("2026-12-22").unwrap(),
                TradingDate::parse("2026-12-23").unwrap(),
            )
            .await
            .expect("99 rows is not truncated");
        assert_eq!(pages.len(), 7);
    }

    #[tokio::test]
    async fn ksd_fails_closed_after_ten_continuation_pages() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(ksd_body(1, Some("M")))
        });
        let client = client(transport);
        let symbol = InstrumentId::parse("069500.KRX").unwrap();
        let error = client
            .fetch_etf11_ksd_actions(
                &symbol,
                TradingDate::parse("2026-12-22").unwrap(),
                TradingDate::parse("2026-12-23").unwrap(),
            )
            .await
            .expect_err("must fail closed on continuation beyond page ten");
        assert!(matches!(error, KisReadError::KsdResultTruncated));
        let requests = client.transport.recorded();
        let ksd_requests = requests
            .iter()
            .filter(|request| request.path != TOKEN_PATH)
            .collect::<Vec<_>>();
        assert_eq!(ksd_requests.len(), 10);
        assert_eq!(ksd_requests[0].tr_cont.as_deref(), Some(""));
        assert_eq!(ksd_requests[1].tr_cont.as_deref(), Some("N"));
        assert_eq!(ksd_requests[9].tr_cont.as_deref(), Some("N"));
    }

    #[tokio::test]
    async fn ksd_queries_all_seven_specs_with_sht_cd_and_follows_m_then_stops() {
        let paidin_count = Arc::new(Mutex::new(0usize));
        let count = Arc::clone(&paidin_count);
        let transport = FakeTransport::new(move |request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            let path = request.path.as_str();
            let is_subscription = path == ReadChannel::PaidInCapitalIncrease.path()
                && request
                    .query
                    .iter()
                    .any(|(key, value)| key == "GB1" && value == "1");
            if is_subscription {
                let mut guard = count.lock().expect("lock");
                *guard += 1;
                if *guard == 1 {
                    return Ok(ksd_body(1, Some("M")));
                }
            }
            Ok(ksd_body(0, Some("E")))
        });
        let client = client(transport);
        let symbol = InstrumentId::parse("069500.KRX").unwrap();
        let pages = client
            .fetch_etf11_ksd_actions(
                &symbol,
                TradingDate::parse("2026-12-22").unwrap(),
                TradingDate::parse("2026-12-23").unwrap(),
            )
            .await
            .expect("pages");
        assert_eq!(pages.len(), 8);
        assert_eq!(pages[0].class, KsdActionClass::PaidInSubscription);
        assert_eq!(pages[1].class, KsdActionClass::PaidInSubscription);
        assert_eq!(pages[2].class, KsdActionClass::PaidInRecord);
        assert!(pages.iter().all(|page| page.symbol == "069500"));

        let requests = client.transport.recorded();
        let ksd_requests = requests
            .iter()
            .filter(|request| request.path != TOKEN_PATH)
            .collect::<Vec<_>>();
        assert_eq!(ksd_requests.len(), 8);
        assert!(ksd_requests.iter().all(|request| {
            request
                .query
                .iter()
                .any(|(key, value)| key == "SHT_CD" && value == "069500")
        }));
        let second = ksd_requests
            .iter()
            .find(|request| {
                request.path == ReadChannel::PaidInCapitalIncrease.path()
                    && request.tr_cont.as_deref() == Some("N")
            })
            .expect("continuation request");
        assert!(
            second
                .query
                .iter()
                .any(|(key, value)| key == "GB1" && value == "1")
        );
        assert_eq!(second.tr_id.as_deref(), Some("HHKDB669100C0"));

        let dividend_request = ksd_requests
            .iter()
            .find(|request| request.path == ReadChannel::Dividend.path())
            .expect("dividend request");
        assert!(
            dividend_request
                .query
                .iter()
                .any(|(key, value)| key == "GB1" && value == "0")
        );
        assert!(
            dividend_request
                .query
                .iter()
                .any(|(key, value)| key == "HIGH_GB" && value.is_empty())
        );
        let reverse_request = ksd_requests
            .iter()
            .find(|request| request.path == ReadChannel::ReverseSplit.path())
            .expect("reverse request");
        assert!(
            reverse_request
                .query
                .iter()
                .any(|(key, value)| key == "MARKET_GB" && value == "0")
        );
    }

    #[tokio::test]
    async fn daily_bars_chunk_into_max_one_hundred_calendar_day_windows() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            assert_eq!(request.path, ReadChannel::DailyItemChartPrice.path());
            Ok(ok_json(&daily_body(), None))
        });
        let client = client(transport);
        let symbol = InstrumentId::parse("005930.KRX").unwrap();
        let replies = client
            .fetch_daily_bars(
                &symbol,
                TradingDate::parse("2026-01-01").unwrap(),
                TradingDate::parse("2026-04-11").unwrap(),
                "1",
            )
            .await
            .expect("daily bars");
        assert_eq!(replies.len(), 2);
        let requests = client.transport.recorded();
        let daily = requests
            .iter()
            .filter(|request| request.path == ReadChannel::DailyItemChartPrice.path())
            .collect::<Vec<_>>();
        assert_eq!(daily.len(), 2);
        for request in &daily {
            assert!(
                request
                    .query
                    .iter()
                    .any(|(key, value)| key == "FID_ORG_ADJ_PRC" && value == "1")
            );
            assert!(
                request
                    .query
                    .iter()
                    .any(|(key, value)| key == "FID_INPUT_ISCD" && value == "005930")
            );
            assert!(
                request
                    .query
                    .iter()
                    .any(|(key, value)| key == "FID_PERIOD_DIV_CODE" && value == "D")
            );
            assert_eq!(request.tr_id.as_deref(), Some("FHKST03010100"));
        }
        assert!(
            daily[0]
                .query
                .iter()
                .any(|(key, value)| key == "FID_INPUT_DATE_1" && value == "20260102")
        );
        assert!(
            daily[0]
                .query
                .iter()
                .any(|(key, value)| key == "FID_INPUT_DATE_2" && value == "20260411")
        );
        assert!(
            daily[1]
                .query
                .iter()
                .any(|(key, value)| key == "FID_INPUT_DATE_1" && value == "20260101")
        );
        assert!(
            daily[1]
                .query
                .iter()
                .any(|(key, value)| key == "FID_INPUT_DATE_2" && value == "20260101")
        );

        let error = client
            .fetch_daily_bars(
                &symbol,
                TradingDate::parse("2026-01-01").unwrap(),
                TradingDate::parse("2026-01-02").unwrap(),
                "2",
            )
            .await
            .expect_err("invalid adjustment flag");
        assert!(matches!(error, KisReadError::InvalidParameter(_)));
    }

    #[tokio::test]
    async fn secrets_tokens_and_bodies_never_appear_in_debug_or_errors() {
        let debug_seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&debug_seen);
        let transport = FakeTransport::new(move |request, _| {
            seen.lock().expect("lock").push(format!("{request:?}"));
            if request.path == TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(ok_json(
                r#"{"rt_cd":"0","output":{"msg1":"broker-free-text-secret"}}"#,
                None,
            ))
        });
        let client = client(transport);
        let symbol = InstrumentId::parse("069500.KRX").unwrap();
        client
            .fetch_reference_price(&symbol)
            .await
            .expect("reference");

        let rendered_requests = debug_seen.lock().expect("lock").join("\n");
        assert!(!rendered_requests.contains("fixture-app-key-secret"));
        assert!(!rendered_requests.contains("fixture-app-secret-secret"));
        assert!(!rendered_requests.contains("fixture-token-secret"));

        let secret = Secret::new("never-print-me".to_owned());
        assert_eq!(format!("{secret:?}"), "<redacted>");
        assert_eq!(format!("{secret}"), "<redacted>");

        let error = KisReadError::HttpStatus(500);
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains("broker-free-text-secret"));
        assert!(!rendered.contains("fixture-token-secret"));
        let transport_error = TransportError::RequestFailed;
        assert_eq!(format!("{transport_error}"), "http request failed");

        let reply = RawKismarketReply {
            body: b"raw-broker-body-secret".to_vec(),
            tr_cont: None,
        };
        let rendered_reply = format!("{reply:?}");
        assert!(!rendered_reply.contains("raw-broker-body-secret"));
        let page = KsdPage::new(
            KsdActionClass::Dividend,
            "069500",
            b"raw-ksd-body-secret".to_vec(),
        );
        let rendered_page = format!("{page:?}");
        assert!(!rendered_page.contains("raw-ksd-body-secret"));
    }
}
