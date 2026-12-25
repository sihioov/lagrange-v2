//! Sealed KIS VTS mock order client.
//!
//! The VTS host and every reachable path/TR ID are compile-time constants.
//! Redirects and proxies are disabled, response bodies are bounded, and no
//! credential, account identifier, or raw broker body is ever rendered in
//! `Debug` output or error values.

#![allow(dead_code)]

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use lagrange_core::domain::{AccountFingerprint, OrderSide, Secret};
use serde_json::{Map, Value};
use thiserror::Error;

/// Hardcoded VTS mock-trading host. Never configurable.
pub const KIS_VTS_ORIGIN: &str = "https://openapivts.koreainvestment.com:29443";
pub const KIS_VTS_TOKEN_PATH: &str = "/oauth2/tokenP";
pub const MAX_RESPONSE_BYTES: usize = 1_000_000;
pub const BUYABLE_FEE_HEADROOM_BPS: u64 = 15;

const MAX_PAGES: usize = 10;
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(300);
const DEFAULT_TOKEN_TTL_SECS: u64 = 86_400;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const VTS_ACCOUNT_FINGERPRINT_SALT: &[u8] = b"lagrange-v2-vts-account-fingerprint-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VtsHttpMethod {
    Get,
    Post,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VtsChannel {
    InquireBalance,
    InquireBuyable,
    InquireDailyOrders,
    OrderCashBuy,
    OrderCashSell,
}

impl VtsChannel {
    pub const ALL: [Self; 5] = [
        Self::InquireBalance,
        Self::InquireBuyable,
        Self::InquireDailyOrders,
        Self::OrderCashBuy,
        Self::OrderCashSell,
    ];

    pub const fn method(self) -> VtsHttpMethod {
        match self {
            Self::InquireBalance | Self::InquireBuyable | Self::InquireDailyOrders => {
                VtsHttpMethod::Get
            }
            Self::OrderCashBuy | Self::OrderCashSell => VtsHttpMethod::Post,
        }
    }

    pub const fn path(self) -> &'static str {
        match self {
            Self::InquireBalance => "/uapi/domestic-stock/v1/trading/inquire-balance",
            Self::InquireBuyable => "/uapi/domestic-stock/v1/trading/inquire-psbl-order",
            Self::InquireDailyOrders => "/uapi/domestic-stock/v1/trading/inquire-daily-ccld",
            Self::OrderCashBuy | Self::OrderCashSell => {
                "/uapi/domestic-stock/v1/trading/order-cash"
            }
        }
    }

    pub const fn tr_id(self) -> &'static str {
        match self {
            Self::InquireBalance => "VTTC8434R",
            Self::InquireBuyable => "VTTC8908R",
            Self::InquireDailyOrders => "VTTC0081R",
            Self::OrderCashBuy => "VTTC0012U",
            Self::OrderCashSell => "VTTC0011U",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct VtsCredentials {
    app_key: Secret<String>,
    app_secret: Secret<String>,
    cano: Secret<String>,
    acnt_prdt_cd: Secret<String>,
    fingerprint: AccountFingerprint,
}

impl fmt::Debug for VtsCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VtsCredentials")
            .field("app_key", &"<redacted>")
            .field("app_secret", &"<redacted>")
            .field("cano", &"<redacted>")
            .field("acnt_prdt_cd", &"<redacted>")
            .field("fingerprint", &self.fingerprint.as_str())
            .finish()
    }
}

impl VtsCredentials {
    pub fn new(
        app_key: Secret<String>,
        app_secret: Secret<String>,
        cano: Secret<String>,
        acnt_prdt_cd: Secret<String>,
    ) -> Result<Self, VtsClientError> {
        if !is_ascii_digits(cano.expose(), 8) || !is_ascii_digits(acnt_prdt_cd.expose(), 2) {
            return Err(VtsClientError::InvalidCredentials);
        }
        if app_key.expose().trim().is_empty() || app_secret.expose().trim().is_empty() {
            return Err(VtsClientError::InvalidCredentials);
        }
        let fingerprint = AccountFingerprint::from_salted_account(
            VTS_ACCOUNT_FINGERPRINT_SALT,
            &cano,
            &acnt_prdt_cd,
        )
        .map_err(|_| VtsClientError::InvalidCredentials)?;
        Ok(Self {
            app_key,
            app_secret,
            cano,
            acnt_prdt_cd,
            fingerprint,
        })
    }

    pub fn fingerprint(&self) -> &AccountFingerprint {
        &self.fingerprint
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum VtsTransportError {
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
    #[error("http response exceeded size limit")]
    ResponseTooLarge,
    #[error("redirect response rejected")]
    RedirectRejected,
}

/// Outbound VTS request. `Debug` never renders header values or body bytes.
#[derive(Clone)]
pub struct VtsHttpRequest {
    pub method: VtsHttpMethod,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, Secret<String>)>,
    pub body: Secret<Vec<u8>>,
}

impl VtsHttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.expose().as_str())
    }
}

impl fmt::Debug for VtsHttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names = self
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        let query = self
            .query
            .iter()
            .map(|(key, value)| {
                let redacted = key.eq_ignore_ascii_case("CANO")
                    || key.eq_ignore_ascii_case("ACNT_PRDT_CD")
                    || key.to_ascii_lowercase().contains("key")
                    || key.to_ascii_lowercase().contains("secret")
                    || key.to_ascii_lowercase().contains("token");
                (
                    key.as_str(),
                    if redacted {
                        "<redacted>"
                    } else {
                        value.as_str()
                    },
                )
            })
            .collect::<Vec<_>>();
        formatter
            .debug_struct("VtsHttpRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("query", &query)
            .field("header_names", &header_names)
            .field("body_len", &self.body.expose().len())
            .finish()
    }
}

/// Inbound VTS response. `Debug` never renders header values or body bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct VtsHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl VtsHttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for VtsHttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names = self
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        formatter
            .debug_struct("VtsHttpResponse")
            .field("status", &self.status)
            .field("header_names", &header_names)
            .field("body_len", &self.body.len())
            .finish()
    }
}

#[async_trait]
pub trait VtsHttpTransport: Send + Sync {
    async fn send(&self, request: VtsHttpRequest) -> Result<VtsHttpResponse, VtsTransportError>;
}

/// Production transport pinned to `KIS_VTS_ORIGIN`, no redirects, no proxy,
/// 15 second timeout, and a 1 MiB response ceiling.
pub struct ReqwestVtsTransport {
    client: reqwest::Client,
}

impl ReqwestVtsTransport {
    pub fn new() -> Result<Self, VtsTransportError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| VtsTransportError::ClientBuild)?;
        Ok(Self { client })
    }
}

#[async_trait]
impl VtsHttpTransport for ReqwestVtsTransport {
    async fn send(&self, request: VtsHttpRequest) -> Result<VtsHttpResponse, VtsTransportError> {
        validate_allowed_request(&request)?;
        let mut url =
            reqwest::Url::parse(KIS_VTS_ORIGIN).map_err(|_| VtsTransportError::InvalidUrl)?;
        url.set_path(&request.path);
        url.set_query(None);
        if !request.query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in &request.query {
                pairs.append_pair(key, value);
            }
        }
        let method = match request.method {
            VtsHttpMethod::Get => reqwest::Method::GET,
            VtsHttpMethod::Post => reqwest::Method::POST,
        };
        let mut builder = self.client.request(method, url);
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.expose().as_str());
        }
        if !request.body.expose().is_empty() {
            builder = builder.body(request.body.expose().clone());
        }
        let mut response = builder
            .send()
            .await
            .map_err(|_| VtsTransportError::RequestFailed)?;
        let status = response.status().as_u16();
        let mut headers = Vec::new();
        for (name, value) in response.headers() {
            if let Ok(text) = value.to_str() {
                headers.push((name.as_str().to_owned(), text.to_owned()));
            }
        }
        guard_response_headers(status, &headers)?;
        let content_length = response.content_length();
        if content_length.is_some_and(|len| len > MAX_RESPONSE_BYTES as u64) {
            return Err(VtsTransportError::ResponseTooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| VtsTransportError::BodyReadFailed)?
        {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(VtsTransportError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(VtsHttpResponse {
            status,
            headers,
            body,
        })
    }
}

fn guard_response_headers(
    status: u16,
    headers: &[(String, String)],
) -> Result<(), VtsTransportError> {
    if (300..400).contains(&status)
        || headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("location"))
    {
        return Err(VtsTransportError::RedirectRejected);
    }
    Ok(())
}

fn validate_allowed_request(request: &VtsHttpRequest) -> Result<(), VtsTransportError> {
    if request.path == KIS_VTS_TOKEN_PATH {
        if request.method == VtsHttpMethod::Post
            && request.query.is_empty()
            && request.header("tr_id").is_none()
        {
            return Ok(());
        }
        return Err(VtsTransportError::ForbiddenRequest);
    }
    let allowed = VtsChannel::ALL.into_iter().any(|channel| {
        request.method == channel.method()
            && request.path == channel.path()
            && request.header("tr_id") == Some(channel.tr_id())
    });
    if allowed {
        Ok(())
    } else {
        Err(VtsTransportError::ForbiddenRequest)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VtsClientError {
    #[error("invalid VTS credentials")]
    InvalidCredentials,
    #[error("invalid ETF11 symbol")]
    InvalidSymbol,
    #[error("invalid KRX limit price")]
    InvalidLimitPrice,
    #[error("invalid order quantity")]
    InvalidQuantity,
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),
    #[error(transparent)]
    Transport(#[from] VtsTransportError),
    #[error("unexpected HTTP status {0}")]
    HttpStatus(u16),
    #[error("token request rejected")]
    TokenRejected,
    #[error("token response malformed or empty")]
    TokenMalformed,
    #[error("broker rejected request")]
    BrokerRejected,
    #[error("malformed broker response")]
    MalformedResponse,
    #[error("missing response field: {0}")]
    MissingField(&'static str),
    #[error("unexpected HTTP continuation marker")]
    UnexpectedContinuation,
    #[error("bounded page limit exceeded")]
    PageLimitExceeded,
    #[error("order submission outcome is ambiguous")]
    AmbiguousSubmission,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsBalanceHolding {
    pub symbol: String,
    pub name: String,
    pub quantity: u64,
    pub orderable_quantity: u64,
    pub reference_price_krw: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtsBalanceSnapshot {
    pub nass_amt: i64,
    pub deposit_krw: i64,
    pub holdings: Vec<VtsBalanceHolding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BrokerOrderIdentity {
    pub order_date: NaiveDate,
    pub branch_no: String,
    pub order_no: String,
    pub order_time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerOrderAck {
    pub order_date: NaiveDate,
    pub branch_no: String,
    pub order_no: String,
    pub order_time: String,
}

impl BrokerOrderAck {
    pub fn identity(&self) -> BrokerOrderIdentity {
        BrokerOrderIdentity {
            order_date: self.order_date,
            branch_no: self.branch_no.clone(),
            order_no: self.order_no.clone(),
            order_time: self.order_time.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerOrderRecord {
    pub order_date: NaiveDate,
    pub branch_no: String,
    pub order_no: String,
    pub order_time: String,
    pub symbol: String,
    pub side: OrderSide,
    pub order_quantity: u64,
    pub order_price_krw: i64,
    pub filled_quantity: u64,
    pub avg_fill_price_krw: Option<String>,
    pub remaining_quantity: u64,
    pub cancelled_quantity: u64,
    pub rejected_quantity: u64,
}

impl BrokerOrderRecord {
    pub fn identity(&self) -> BrokerOrderIdentity {
        BrokerOrderIdentity {
            order_date: self.order_date,
            branch_no: self.branch_no.clone(),
            order_no: self.order_no.clone(),
            order_time: self.order_time.clone(),
        }
    }
}

#[derive(Clone)]
struct CachedToken {
    access_token: Secret<String>,
    expires_at: tokio::time::Instant,
}

pub struct KisVtsClient<T: VtsHttpTransport> {
    transport: T,
    credentials: VtsCredentials,
    token_cache: tokio::sync::Mutex<Option<CachedToken>>,
    last_request: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    min_interval: Duration,
}

impl<T: VtsHttpTransport> KisVtsClient<T> {
    pub fn new(transport: T, credentials: VtsCredentials) -> Self {
        Self::with_min_interval(transport, credentials, Duration::from_millis(1_000))
    }

    pub fn with_min_interval(
        transport: T,
        credentials: VtsCredentials,
        min_interval: Duration,
    ) -> Self {
        Self {
            transport,
            credentials,
            token_cache: tokio::sync::Mutex::new(None),
            last_request: tokio::sync::Mutex::new(None),
            min_interval,
        }
    }

    pub fn account_fingerprint(&self) -> &AccountFingerprint {
        self.credentials.fingerprint()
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

    async fn access_token(&self) -> Result<Secret<String>, VtsClientError> {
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
            "appkey": self.credentials.app_key.expose(),
            "appsecret": self.credentials.app_secret.expose(),
        });
        let body = serde_json::to_vec(&payload).map_err(|_| VtsClientError::TokenMalformed)?;
        let request = VtsHttpRequest {
            method: VtsHttpMethod::Post,
            path: KIS_VTS_TOKEN_PATH.to_owned(),
            query: Vec::new(),
            headers: vec![(
                "content-type".to_owned(),
                Secret::new("application/json".to_owned()),
            )],
            body: Secret::new(body),
        };
        let response = self.transport.send(request).await?;
        if !(200..300).contains(&response.status) {
            return Err(VtsClientError::TokenRejected);
        }
        let document: Value =
            serde_json::from_slice(&response.body).map_err(|_| VtsClientError::TokenMalformed)?;
        let access_token = document
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or(VtsClientError::TokenMalformed)?;
        let ttl_secs = document
            .get("expires_in")
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse::<u64>().ok()))
            })
            .unwrap_or(DEFAULT_TOKEN_TTL_SECS)
            .min(86_400);
        let expires_at = tokio::time::Instant::now()
            .checked_add(Duration::from_secs(ttl_secs))
            .ok_or(VtsClientError::TokenMalformed)?;
        let issued = CachedToken {
            access_token: Secret::new(access_token.to_owned()),
            expires_at,
        };
        let token = issued.access_token.clone();
        *guard = Some(issued);
        Ok(token)
    }

    fn build_request(
        &self,
        channel: VtsChannel,
        query: Vec<(String, String)>,
        token: &Secret<String>,
        body: Option<Vec<u8>>,
        tr_cont: &str,
    ) -> VtsHttpRequest {
        let mut headers = vec![
            (
                "authorization".to_owned(),
                Secret::new(format!("Bearer {}", token.expose())),
            ),
            ("appkey".to_owned(), self.credentials.app_key.clone()),
            ("appsecret".to_owned(), self.credentials.app_secret.clone()),
            ("tr_id".to_owned(), Secret::new(channel.tr_id().to_owned())),
            ("tr_cont".to_owned(), Secret::new(tr_cont.to_owned())),
            ("custtype".to_owned(), Secret::new("P".to_owned())),
        ];
        if let Some(bytes) = body {
            headers.push((
                "content-type".to_owned(),
                Secret::new("application/json".to_owned()),
            ));
            VtsHttpRequest {
                method: channel.method(),
                path: channel.path().to_owned(),
                query,
                headers,
                body: Secret::new(bytes),
            }
        } else {
            VtsHttpRequest {
                method: channel.method(),
                path: channel.path().to_owned(),
                query,
                headers,
                body: Secret::new(Vec::new()),
            }
        }
    }

    async fn send_query(
        &self,
        channel: VtsChannel,
        query: Vec<(String, String)>,
        tr_cont: &str,
    ) -> Result<VtsHttpResponse, VtsClientError> {
        let token = self.access_token().await?;
        self.pace().await;
        let request = self.build_request(channel, query, &token, None, tr_cont);
        let response = self.transport.send(request).await?;
        if !(200..300).contains(&response.status) {
            return Err(VtsClientError::HttpStatus(response.status));
        }
        Ok(response)
    }

    pub async fn inquire_balance(&self) -> Result<VtsBalanceSnapshot, VtsClientError> {
        let mut fk = String::new();
        let mut nk = String::new();
        let mut holdings = Vec::new();
        let mut nass_amt: Option<i64> = None;
        let mut deposit_krw: Option<i64> = None;

        for page in 0..MAX_PAGES {
            let tr_cont_header = if page == 0 { "" } else { "N" };
            let query = vec![
                ("CANO".to_owned(), self.credentials.cano.expose().clone()),
                (
                    "ACNT_PRDT_CD".to_owned(),
                    self.credentials.acnt_prdt_cd.expose().clone(),
                ),
                ("AFHR_FLPR_YN".to_owned(), "N".to_owned()),
                ("OFL_YN".to_owned(), String::new()),
                ("INQR_DVSN".to_owned(), "02".to_owned()),
                ("UNPR_DVSN".to_owned(), "01".to_owned()),
                ("FUND_STTL_ICLD_YN".to_owned(), "N".to_owned()),
                ("FNCG_AMT_AUTO_RDPT_YN".to_owned(), "N".to_owned()),
                ("PRCS_DVSN".to_owned(), "00".to_owned()),
                ("CTX_AREA_FK100".to_owned(), fk.clone()),
                ("CTX_AREA_NK100".to_owned(), nk.clone()),
            ];
            let response = self
                .send_query(VtsChannel::InquireBalance, query, tr_cont_header)
                .await?;
            let document = parse_document(&response)?;
            let object = document
                .as_object()
                .ok_or(VtsClientError::MalformedResponse)?;
            let tr_cont = extract_tr_cont(&response, object)?;

            if page == 0 {
                let output2 =
                    object_field(object, "output2").ok_or(VtsClientError::MalformedResponse)?;
                let summary = match output2 {
                    Value::Array(items) => {
                        items.first().ok_or(VtsClientError::MalformedResponse)?
                    }
                    Value::Object(_) => output2,
                    _ => return Err(VtsClientError::MalformedResponse),
                };
                let summary = summary
                    .as_object()
                    .ok_or(VtsClientError::MalformedResponse)?;
                nass_amt = Some(parse_i64_field(summary, "nass_amt")?);
                deposit_krw = Some(parse_i64_field(summary, "dnca_tot_amt")?);
            }

            let output1 =
                object_field(object, "output1").ok_or(VtsClientError::MalformedResponse)?;
            let rows = output1
                .as_array()
                .ok_or(VtsClientError::MalformedResponse)?;
            for row in rows {
                let row = row.as_object().ok_or(VtsClientError::MalformedResponse)?;
                let symbol = parse_symbol_field(row, "pdno")?;
                let name = object_field(row, "prdt_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let quantity = parse_u64_field(row, "hldg_qty")?;
                let orderable_quantity = parse_u64_field(row, "ord_psbl_qty")?;
                let reference_price_krw = match object_field(row, "prpr") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(text)) if text.trim().is_empty() => None,
                    Some(value) => parse_decimal_i64(value).filter(|price| *price > 0),
                };
                holdings.push(VtsBalanceHolding {
                    symbol,
                    name,
                    quantity,
                    orderable_quantity,
                    reference_price_krw,
                });
            }

            // Only "D"/"E" terminate and "M" continues; VTS balance/history
            // emits "F", which fails closed here (matching
            // `lagrange-vts/vts/kis.py`) instead of silently truncating pages.
            match tr_cont.as_str() {
                "D" | "E" => break,
                "M" => {
                    if page + 1 >= MAX_PAGES {
                        return Err(VtsClientError::PageLimitExceeded);
                    }
                    let next_fk = object_string_field(object, "ctx_area_fk100").unwrap_or_default();
                    let next_nk = object_string_field(object, "ctx_area_nk100").unwrap_or_default();
                    if next_fk.is_empty() || next_nk.is_empty() {
                        return Err(VtsClientError::UnexpectedContinuation);
                    }
                    fk = next_fk;
                    nk = next_nk;
                }
                _ => return Err(VtsClientError::UnexpectedContinuation),
            }
        }

        Ok(VtsBalanceSnapshot {
            nass_amt: nass_amt.ok_or(VtsClientError::MalformedResponse)?,
            deposit_krw: deposit_krw.ok_or(VtsClientError::MalformedResponse)?,
            holdings,
        })
    }

    pub async fn inquire_buyable_quantity(
        &self,
        symbol: &str,
        limit_price_krw: i64,
    ) -> Result<u64, VtsClientError> {
        validate_krx_symbol(symbol)?;
        validate_krx_limit_price(limit_price_krw)?;
        let query = vec![
            ("CANO".to_owned(), self.credentials.cano.expose().clone()),
            (
                "ACNT_PRDT_CD".to_owned(),
                self.credentials.acnt_prdt_cd.expose().clone(),
            ),
            ("PDNO".to_owned(), symbol.to_owned()),
            ("ORD_UNPR".to_owned(), String::new()),
            ("ORD_DVSN".to_owned(), "01".to_owned()),
            ("CMA_EVLU_AMT_ICLD_YN".to_owned(), "N".to_owned()),
            ("OVRS_ICLD_YN".to_owned(), "N".to_owned()),
        ];
        let response = self
            .send_query(VtsChannel::InquireBuyable, query, "")
            .await?;
        let document = parse_document(&response)?;
        let object = document
            .as_object()
            .ok_or(VtsClientError::MalformedResponse)?;
        let output = object_field(object, "output").ok_or(VtsClientError::MalformedResponse)?;
        let output = output
            .as_object()
            .ok_or(VtsClientError::MalformedResponse)?;
        let _nrcvb_buy_qty = parse_u64_field(output, "nrcvb_buy_qty")?;
        let buy_amount = parse_u64_field(output, "nrcvb_buy_amt")?;
        limit_buyable_quantity(buy_amount, limit_price_krw)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn inquire_daily_orders(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        branch_filter: Option<&str>,
        order_no_filter: Option<&str>,
    ) -> Result<Vec<BrokerOrderRecord>, VtsClientError> {
        if start_date > end_date {
            return Err(VtsClientError::InvalidArgument("date_range"));
        }
        let mut fk = String::new();
        let mut nk = String::new();
        let mut records = Vec::new();

        for page in 0..MAX_PAGES {
            let tr_cont_header = if page == 0 { "" } else { "N" };
            let query = vec![
                ("CANO".to_owned(), self.credentials.cano.expose().clone()),
                (
                    "ACNT_PRDT_CD".to_owned(),
                    self.credentials.acnt_prdt_cd.expose().clone(),
                ),
                ("INQR_STRT_DT".to_owned(), compact_date(start_date)),
                ("INQR_END_DT".to_owned(), compact_date(end_date)),
                ("SLL_BUY_DVSN_CD".to_owned(), "00".to_owned()),
                ("PDNO".to_owned(), String::new()),
                (
                    "ORD_GNO_BRNO".to_owned(),
                    branch_filter.unwrap_or("").to_owned(),
                ),
                ("ODNO".to_owned(), order_no_filter.unwrap_or("").to_owned()),
                ("CCLD_DVSN".to_owned(), "00".to_owned()),
                ("INQR_DVSN".to_owned(), "00".to_owned()),
                ("INQR_DVSN_1".to_owned(), String::new()),
                ("INQR_DVSN_3".to_owned(), "00".to_owned()),
                ("EXCG_ID_DVSN_CD".to_owned(), "KRX".to_owned()),
                ("CTX_AREA_FK100".to_owned(), fk.clone()),
                ("CTX_AREA_NK100".to_owned(), nk.clone()),
            ];
            let response = self
                .send_query(VtsChannel::InquireDailyOrders, query, tr_cont_header)
                .await?;
            let document = parse_document(&response)?;
            let object = document
                .as_object()
                .ok_or(VtsClientError::MalformedResponse)?;
            let tr_cont = extract_tr_cont(&response, object)?;
            let output1 =
                object_field(object, "output1").ok_or(VtsClientError::MalformedResponse)?;
            let rows = output1
                .as_array()
                .ok_or(VtsClientError::MalformedResponse)?;
            for row in rows {
                let row = row.as_object().ok_or(VtsClientError::MalformedResponse)?;
                records.push(parse_broker_order_row(row)?);
            }
            // Only "D"/"E" terminate and "M" continues; VTS balance/history
            // emits "F", which fails closed here (matching
            // `lagrange-vts/vts/kis.py`) instead of silently truncating pages.
            match tr_cont.as_str() {
                "D" | "E" => break,
                "M" => {
                    if page + 1 >= MAX_PAGES {
                        return Err(VtsClientError::PageLimitExceeded);
                    }
                    let next_fk = object_string_field(object, "ctx_area_fk100").unwrap_or_default();
                    let next_nk = object_string_field(object, "ctx_area_nk100").unwrap_or_default();
                    if next_fk.is_empty() || next_nk.is_empty() {
                        return Err(VtsClientError::UnexpectedContinuation);
                    }
                    fk = next_fk;
                    nk = next_nk;
                }
                _ => return Err(VtsClientError::UnexpectedContinuation),
            }
        }
        Ok(records)
    }

    pub async fn submit_order(
        &self,
        side: OrderSide,
        symbol: &str,
        quantity: u64,
        limit_price_krw: i64,
        trade_date: NaiveDate,
    ) -> Result<BrokerOrderAck, VtsClientError> {
        validate_krx_symbol(symbol)?;
        if quantity == 0 {
            return Err(VtsClientError::InvalidQuantity);
        }
        validate_krx_limit_price(limit_price_krw)?;

        let channel = match side {
            OrderSide::Buy => VtsChannel::OrderCashBuy,
            OrderSide::Sell => VtsChannel::OrderCashSell,
        };
        let mut payload = Map::new();
        payload.insert(
            "CANO".to_owned(),
            Value::String(self.credentials.cano.expose().clone()),
        );
        payload.insert(
            "ACNT_PRDT_CD".to_owned(),
            Value::String(self.credentials.acnt_prdt_cd.expose().clone()),
        );
        payload.insert("PDNO".to_owned(), Value::String(symbol.to_owned()));
        payload.insert("ORD_DVSN".to_owned(), Value::String("00".to_owned()));
        payload.insert("ORD_QTY".to_owned(), Value::String(quantity.to_string()));
        payload.insert(
            "ORD_UNPR".to_owned(),
            Value::String(limit_price_krw.to_string()),
        );
        payload.insert(
            "EXCG_ID_DVSN_CD".to_owned(),
            Value::String("KRX".to_owned()),
        );
        if side == OrderSide::Sell {
            payload.insert("SLL_TYPE".to_owned(), Value::String("01".to_owned()));
        }
        let body = serde_json::to_vec(&Value::Object(payload))
            .map_err(|_| VtsClientError::AmbiguousSubmission)?;

        let token = self.access_token().await?;
        self.pace().await;
        let request = self.build_request(channel, Vec::new(), &token, Some(body), "");
        let response = self
            .transport
            .send(request)
            .await
            .map_err(|_| VtsClientError::AmbiguousSubmission)?;
        let is_success = (200..300).contains(&response.status);
        let is_client_error = (400..500).contains(&response.status);
        if !is_success && !is_client_error {
            return Err(VtsClientError::AmbiguousSubmission);
        }
        let document: Value = serde_json::from_slice(&response.body)
            .map_err(|_| VtsClientError::AmbiguousSubmission)?;
        let object = document
            .as_object()
            .ok_or(VtsClientError::AmbiguousSubmission)?;
        let rt_cd = object.get("rt_cd").and_then(Value::as_str);
        if let Some(rt_cd) = rt_cd
            && rt_cd != "0"
        {
            return Err(VtsClientError::BrokerRejected);
        }
        if !is_success || rt_cd.is_none() {
            return Err(VtsClientError::AmbiguousSubmission);
        }
        let output = object_field(object, "output").ok_or(VtsClientError::AmbiguousSubmission)?;
        let output = output
            .as_object()
            .ok_or(VtsClientError::AmbiguousSubmission)?;
        let branch_no = parse_digit_field_exact(output, "KRX_FWDG_ORD_ORGNO", 5)
            .ok_or(VtsClientError::AmbiguousSubmission)?;
        let order_no = parse_digit_field_exact(output, "ODNO", 10)
            .ok_or(VtsClientError::AmbiguousSubmission)?;
        let order_time = parse_digit_field_exact(output, "ORD_TMD", 6)
            .ok_or(VtsClientError::AmbiguousSubmission)?;
        Ok(BrokerOrderAck {
            order_date: trade_date,
            branch_no,
            order_no,
            order_time,
        })
    }
}

fn validate_krx_symbol(symbol: &str) -> Result<(), VtsClientError> {
    if symbol.len() == 6 && symbol.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(VtsClientError::InvalidSymbol)
    }
}

fn validate_krx_limit_price(price: i64) -> Result<(), VtsClientError> {
    if (1..=1_000_000_000).contains(&price) && (price < 2_000 || price % 5 == 0) {
        Ok(())
    } else {
        Err(VtsClientError::InvalidLimitPrice)
    }
}

pub fn limit_buyable_quantity(
    buy_amount_krw: u64,
    limit_price_krw: i64,
) -> Result<u64, VtsClientError> {
    if limit_price_krw <= 0 {
        return Err(VtsClientError::InvalidLimitPrice);
    }
    let price = u128::try_from(limit_price_krw).map_err(|_| VtsClientError::InvalidLimitPrice)?;
    let numerator = price
        .checked_mul(10_000 + u128::from(BUYABLE_FEE_HEADROOM_BPS))
        .ok_or(VtsClientError::InvalidLimitPrice)?;
    let unit_cost = numerator.div_ceil(10_000);
    if unit_cost == 0 {
        return Err(VtsClientError::InvalidLimitPrice);
    }
    let quantity = u128::from(buy_amount_krw) / unit_cost;
    u64::try_from(quantity).map_err(|_| VtsClientError::InvalidQuantity)
}

fn compact_date(date: NaiveDate) -> String {
    date.format("%Y%m%d").to_string()
}

fn parse_document(response: &VtsHttpResponse) -> Result<Value, VtsClientError> {
    let document: Value =
        serde_json::from_slice(&response.body).map_err(|_| VtsClientError::MalformedResponse)?;
    let object = document
        .as_object()
        .ok_or(VtsClientError::MalformedResponse)?;
    let rt_cd = object
        .get("rt_cd")
        .and_then(Value::as_str)
        .ok_or(VtsClientError::MalformedResponse)?;
    if rt_cd != "0" {
        return Err(VtsClientError::BrokerRejected);
    }
    Ok(document)
}

fn extract_tr_cont(
    response: &VtsHttpResponse,
    object: &Map<String, Value>,
) -> Result<String, VtsClientError> {
    if let Some(value) = response.header("tr_cont") {
        return Ok(value.trim().to_owned());
    }
    if let Some(value) = object_field(object, "tr_cont").and_then(Value::as_str) {
        return Ok(value.trim().to_owned());
    }
    Ok(String::new())
}

fn object_field<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    object.get(name).or_else(|| {
        object
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

fn object_string_field(object: &Map<String, Value>, name: &str) -> Option<String> {
    object_field(object, name).and_then(|value| match value {
        Value::String(text) => Some(text.trim().to_owned()),
        Value::Null => None,
        other => Some(other.to_string()),
    })
}

fn parse_int_text(text: &str) -> Option<i64> {
    let trimmed = text.trim().replace(',', "");
    if trimmed.is_empty() {
        return None;
    }
    if let Some((whole, frac)) = trimmed.split_once('.') {
        if frac.is_empty() || !frac.bytes().all(|byte| byte == b'0') {
            return None;
        }
        return whole.parse::<i64>().ok();
    }
    trimmed.parse::<i64>().ok()
}

fn parse_i64_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => parse_int_text(text),
        _ => None,
    }
}

fn parse_u64_value(value: &Value) -> Option<u64> {
    let parsed = parse_i64_value(value)?;
    u64::try_from(parsed).ok()
}

fn parse_i64_field(object: &Map<String, Value>, name: &'static str) -> Result<i64, VtsClientError> {
    let value = object_field(object, name).ok_or(VtsClientError::MissingField(name))?;
    parse_i64_value(value).ok_or(VtsClientError::MalformedResponse)
}

fn parse_u64_field(object: &Map<String, Value>, name: &'static str) -> Result<u64, VtsClientError> {
    let value = object_field(object, name).ok_or(VtsClientError::MissingField(name))?;
    parse_u64_value(value).ok_or(VtsClientError::MalformedResponse)
}

fn parse_decimal_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => parse_int_text(text),
        _ => None,
    }
}

fn field_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn parse_digit_field_exact(
    object: &Map<String, Value>,
    name: &str,
    digits: usize,
) -> Option<String> {
    let value = field_string(object_field(object, name)?)?;
    if is_ascii_digits(&value, digits) {
        Some(value)
    } else {
        None
    }
}

fn parse_symbol_field(object: &Map<String, Value>, name: &str) -> Result<String, VtsClientError> {
    let symbol = field_string(object_field(object, name).ok_or(VtsClientError::MalformedResponse)?)
        .ok_or(VtsClientError::MalformedResponse)?;
    if is_ascii_digits(&symbol, 6) {
        Ok(symbol)
    } else {
        Err(VtsClientError::MalformedResponse)
    }
}

fn parse_broker_order_row(row: &Map<String, Value>) -> Result<BrokerOrderRecord, VtsClientError> {
    let order_date_text =
        field_string(object_field(row, "ord_dt").ok_or(VtsClientError::MalformedResponse)?)
            .ok_or(VtsClientError::MalformedResponse)?;
    let order_date = NaiveDate::parse_from_str(&order_date_text, "%Y%m%d")
        .map_err(|_| VtsClientError::MalformedResponse)?;
    let branch_no =
        parse_digit_field_exact(row, "ord_gno_brno", 5).ok_or(VtsClientError::MalformedResponse)?;
    let order_no =
        parse_digit_field_exact(row, "odno", 10).ok_or(VtsClientError::MalformedResponse)?;
    let order_time =
        parse_digit_field_exact(row, "ord_tmd", 6).ok_or(VtsClientError::MalformedResponse)?;
    let symbol = parse_symbol_field(row, "pdno")?;
    let side_code = field_string(
        object_field(row, "sll_buy_dvsn_cd").ok_or(VtsClientError::MalformedResponse)?,
    )
    .ok_or(VtsClientError::MalformedResponse)?;
    let side = match side_code.as_str() {
        "01" => OrderSide::Sell,
        "02" => OrderSide::Buy,
        _ => return Err(VtsClientError::MalformedResponse),
    };
    let order_quantity = parse_u64_field(row, "ord_qty")?;
    let order_price_value =
        object_field(row, "ord_unpr").ok_or(VtsClientError::MalformedResponse)?;
    let order_price_krw =
        parse_decimal_i64(order_price_value).ok_or(VtsClientError::MalformedResponse)?;
    if order_price_krw <= 0 {
        return Err(VtsClientError::MalformedResponse);
    }
    let filled_quantity = parse_u64_field(row, "tot_ccld_qty")?;
    let avg_fill_price_krw = match object_field(row, "avg_prvs") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else if !is_decimal_text(trimmed) {
                return Err(VtsClientError::MalformedResponse);
            } else if parse_int_text(trimmed) == Some(0) {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Some(Value::Number(number)) => {
            let text = number.to_string();
            let trimmed = text.trim();
            if !is_decimal_text(trimmed) {
                return Err(VtsClientError::MalformedResponse);
            } else if parse_int_text(trimmed) == Some(0) {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Some(_) => return Err(VtsClientError::MalformedResponse),
    };
    let remaining_quantity = parse_u64_field(row, "rmn_qty")?;
    let cancelled_quantity = parse_u64_field(row, "cncl_cfrm_qty")?;
    let rejected_quantity = parse_u64_field(row, "rjct_qty")?;
    Ok(BrokerOrderRecord {
        order_date,
        branch_no,
        order_no,
        order_time,
        symbol,
        side,
        order_quantity,
        order_price_krw,
        filled_quantity,
        avg_fill_price_krw,
        remaining_quantity,
        cancelled_quantity,
        rejected_quantity,
    })
}

fn is_decimal_text(text: &str) -> bool {
    let mut seen_dot = false;
    let mut seen_digit = false;
    let mut integer_digits = 0usize;
    let mut fractional_digits = 0usize;
    for byte in text.bytes() {
        if byte.is_ascii_digit() {
            seen_digit = true;
            if seen_dot {
                fractional_digits += 1;
                if fractional_digits > 4 {
                    return false;
                }
            } else {
                integer_digits += 1;
                if integer_digits > 14 {
                    return false;
                }
            }
        } else if byte == b'.' && !seen_dot {
            seen_dot = true;
        } else {
            return false;
        }
    }
    seen_digit
}

fn is_ascii_digits(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len && value.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone)]
    #[allow(dead_code)]
    struct RecordedRequest {
        method: VtsHttpMethod,
        path: String,
        query: Vec<(String, String)>,
        tr_id: Option<String>,
        tr_cont: Option<String>,
        authorization: Option<String>,
        body: Vec<u8>,
        debug: String,
    }

    impl RecordedRequest {
        fn query_value(&self, key: &str) -> Option<&str> {
            self.query
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        }
    }

    type FakeHandler =
        dyn Fn(&RecordedRequest, usize) -> Result<VtsHttpResponse, VtsTransportError> + Send + Sync;

    struct FakeTransport {
        requests: Mutex<Vec<RecordedRequest>>,
        calls: AtomicUsize,
        handler: Arc<FakeHandler>,
    }

    impl FakeTransport {
        fn new(
            handler: impl Fn(&RecordedRequest, usize) -> Result<VtsHttpResponse, VtsTransportError>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                requests: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                handler: Arc::new(handler),
            }
        }

        fn recorded(&self) -> Vec<RecordedRequest> {
            self.requests.lock().expect("lock").clone()
        }
    }

    fn record_request(request: &VtsHttpRequest) -> RecordedRequest {
        RecordedRequest {
            method: request.method,
            path: request.path.clone(),
            query: request.query.clone(),
            tr_id: request.header("tr_id").map(str::to_owned),
            tr_cont: request.header("tr_cont").map(str::to_owned),
            authorization: request.header("authorization").map(str::to_owned),
            body: request.body.expose().clone(),
            debug: format!("{request:?}"),
        }
    }

    #[async_trait]
    impl VtsHttpTransport for FakeTransport {
        async fn send(
            &self,
            request: VtsHttpRequest,
        ) -> Result<VtsHttpResponse, VtsTransportError> {
            let recorded = record_request(&request);
            let index = self.calls.fetch_add(1, Ordering::Relaxed);
            self.requests.lock().expect("lock").push(recorded.clone());
            (self.handler)(&recorded, index)
        }
    }

    fn json_response(body: Value, tr_cont: Option<&str>) -> VtsHttpResponse {
        VtsHttpResponse {
            status: 200,
            headers: tr_cont
                .map(|value| vec![("tr_cont".to_owned(), value.to_owned())])
                .unwrap_or_default(),
            body: body.to_string().into_bytes(),
        }
    }

    fn token_response() -> VtsHttpResponse {
        json_response(
            serde_json::json!({"access_token":"fixture-token-secret","expires_in":86400}),
            None,
        )
    }

    fn credentials() -> VtsCredentials {
        VtsCredentials::new(
            Secret::new("fixture-app-key-secret".to_owned()),
            Secret::new("fixture-app-secret-secret".to_owned()),
            Secret::new("50123456".to_owned()),
            Secret::new("01".to_owned()),
        )
        .expect("valid credentials")
    }

    fn client<T: VtsHttpTransport>(transport: T) -> KisVtsClient<T> {
        KisVtsClient::with_min_interval(transport, credentials(), Duration::ZERO)
    }

    #[test]
    fn hardcoded_origin_and_sealed_vttc_channels_only() {
        assert_eq!(
            KIS_VTS_ORIGIN,
            "https://openapivts.koreainvestment.com:29443"
        );
        assert_eq!(KIS_VTS_TOKEN_PATH, "/oauth2/tokenP");
        assert_eq!(VtsChannel::ALL.len(), 5);
        for channel in VtsChannel::ALL {
            assert!(channel.tr_id().starts_with("VTTC"));
            assert_eq!(channel.tr_id().len(), 9);
        }
        assert_eq!(VtsChannel::InquireBalance.tr_id(), "VTTC8434R");
        assert_eq!(VtsChannel::InquireBuyable.tr_id(), "VTTC8908R");
        assert_eq!(VtsChannel::InquireDailyOrders.tr_id(), "VTTC0081R");
        assert_eq!(VtsChannel::OrderCashBuy.tr_id(), "VTTC0012U");
        assert_eq!(VtsChannel::OrderCashSell.tr_id(), "VTTC0011U");
        assert_eq!(VtsChannel::InquireBalance.method(), VtsHttpMethod::Get);
        assert_eq!(VtsChannel::OrderCashBuy.method(), VtsHttpMethod::Post);
        assert_eq!(
            VtsChannel::OrderCashSell.path(),
            "/uapi/domestic-stock/v1/trading/order-cash"
        );
    }

    #[test]
    fn credentials_debug_redacts_all_identifiers() {
        let creds = credentials();
        let rendered = format!("{creds:?}");
        assert!(!rendered.contains("fixture-app-key-secret"));
        assert!(!rendered.contains("fixture-app-secret-secret"));
        assert!(!rendered.contains("50123456"));
        assert!(!rendered.contains("\"01\""));
        assert!(rendered.contains("<redacted>"));
        assert!(creds.fingerprint().as_str().starts_with("sha256:"));

        assert!(
            VtsCredentials::new(
                Secret::new("k".to_owned()),
                Secret::new("s".to_owned()),
                Secret::new("123".to_owned()),
                Secret::new("01".to_owned()),
            )
            .is_err()
        );
        assert!(
            VtsCredentials::new(
                Secret::new("k".to_owned()),
                Secret::new("s".to_owned()),
                Secret::new("50123456".to_owned()),
                Secret::new("1".to_owned()),
            )
            .is_err()
        );
    }

    #[test]
    fn allowed_request_validation_rejects_redirect_unknown_tr_and_unknown_paths() {
        let token_request = VtsHttpRequest {
            method: VtsHttpMethod::Post,
            path: KIS_VTS_TOKEN_PATH.to_owned(),
            query: Vec::new(),
            headers: Vec::new(),
            body: Secret::new(Vec::new()),
        };
        assert!(validate_allowed_request(&token_request).is_ok());

        let unknown_tr = VtsHttpRequest {
            method: VtsHttpMethod::Post,
            path: VtsChannel::OrderCashBuy.path().to_owned(),
            query: Vec::new(),
            headers: vec![("tr_id".to_owned(), Secret::new("VTTC9999U".to_owned()))],
            body: Secret::new(Vec::new()),
        };
        assert_eq!(
            validate_allowed_request(&unknown_tr),
            Err(VtsTransportError::ForbiddenRequest)
        );

        let unknown_path = VtsHttpRequest {
            method: VtsHttpMethod::Get,
            path: "/uapi/other".to_owned(),
            query: Vec::new(),
            headers: vec![("tr_id".to_owned(), Secret::new("VTTC8434R".to_owned()))],
            body: Secret::new(Vec::new()),
        };
        assert_eq!(
            validate_allowed_request(&unknown_path),
            Err(VtsTransportError::ForbiddenRequest)
        );

        assert_eq!(
            guard_response_headers(302, &[]),
            Err(VtsTransportError::RedirectRejected)
        );
        assert_eq!(
            guard_response_headers(200, &[("Location".to_owned(), "/elsewhere".to_owned())]),
            Err(VtsTransportError::RedirectRejected)
        );
        assert!(guard_response_headers(200, &[]).is_ok());
    }

    #[tokio::test]
    async fn token_is_single_flight_cached_and_requests_are_not_redirected() {
        let token_calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&token_calls);
        let transport = FakeTransport::new(move |request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                counter.fetch_add(1, Ordering::Relaxed);
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output1": [],
                    "output2": [{"nass_amt": "10000000", "dnca_tot_amt": "5000000"}]
                }),
                Some("D"),
            ))
        });
        let client = client(transport);
        let first = client.inquire_balance().await.expect("balance");
        let second = client.inquire_balance().await.expect("balance");
        assert_eq!(first.nass_amt, 10_000_000);
        assert_eq!(first.deposit_krw, 5_000_000);
        assert_eq!(second.nass_amt, 10_000_000);
        assert_eq!(token_calls.load(Ordering::Relaxed), 1);

        let requests = client.transport.recorded();
        let token_requests = requests
            .iter()
            .filter(|request| request.path == KIS_VTS_TOKEN_PATH)
            .collect::<Vec<_>>();
        assert_eq!(token_requests.len(), 1);
        assert_eq!(token_requests[0].method, VtsHttpMethod::Post);
        let balance_requests = requests
            .iter()
            .filter(|request| request.path == VtsChannel::InquireBalance.path())
            .collect::<Vec<_>>();
        assert_eq!(balance_requests.len(), 2);
        assert_eq!(
            balance_requests[0].authorization.as_deref(),
            Some("Bearer fixture-token-secret")
        );
        assert_eq!(balance_requests[0].tr_id.as_deref(), Some("VTTC8434R"));
        assert_eq!(balance_requests[0].query_value("INQR_DVSN"), Some("02"));
        assert_eq!(balance_requests[0].query_value("PRCS_DVSN"), Some("00"));
    }

    #[tokio::test]
    async fn balance_paginates_on_m_and_fails_closed_on_invalid_tr_cont() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            if request.query_value("CTX_AREA_FK100") == Some("fk1") {
                return Ok(json_response(
                    serde_json::json!({
                        "rt_cd": "0",
                        "output1": [{
                            "pdno": "069500",
                            "prdt_name": "KODEX 200",
                            "hldg_qty": "10",
                            "ord_psbl_qty": "8",
                            "prpr": "35000"
                        }],
                        "output2": [{"nass_amt": "9000000", "dnca_tot_amt": "1000000"}]
                    }),
                    Some("D"),
                ));
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "ctx_area_fk100": "fk1",
                    "ctx_area_nk100": "nk1",
                    "output1": [{
                        "pdno": "102110",
                        "prdt_name": "TIGER 200",
                        "hldg_qty": "5",
                        "ord_psbl_qty": "5",
                        "prpr": ""
                    }],
                    "output2": [{"nass_amt": "10000000", "dnca_tot_amt": "2000000"}]
                }),
                Some("M"),
            ))
        });
        let client = client(transport);
        let snapshot = client.inquire_balance().await.expect("paginated balance");
        assert_eq!(snapshot.holdings.len(), 2);
        assert_eq!(snapshot.holdings[0].symbol, "102110");
        assert_eq!(snapshot.holdings[0].reference_price_krw, None);
        assert_eq!(snapshot.holdings[1].symbol, "069500");
        assert_eq!(snapshot.holdings[1].quantity, 10);
        assert_eq!(snapshot.holdings[1].orderable_quantity, 8);
        assert_eq!(snapshot.holdings[1].reference_price_krw, Some(35_000));

        let invalid = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output1": [],
                    "output2": [{"nass_amt": "1000000", "dnca_tot_amt": "0"}]
                }),
                Some("X"),
            ))
        });
        let invalid_client = client_with(invalid);
        let error = invalid_client
            .inquire_balance()
            .await
            .expect_err("invalid tr_cont fails closed");
        assert!(matches!(error, VtsClientError::UnexpectedContinuation));
    }

    fn client_with<T: VtsHttpTransport>(transport: T) -> KisVtsClient<T> {
        KisVtsClient::with_min_interval(transport, credentials(), Duration::ZERO)
    }

    #[tokio::test]
    async fn balance_page_overflow_fails_closed() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "ctx_area_fk100": "fk",
                    "ctx_area_nk100": "nk",
                    "output1": [],
                    "output2": [{"nass_amt": "1000000", "dnca_tot_amt": "0"}]
                }),
                Some("M"),
            ))
        });
        let client = client_with(transport);
        let error = client
            .inquire_balance()
            .await
            .expect_err("page overflow fails closed");
        assert!(matches!(error, VtsClientError::PageLimitExceeded));
        let requests = client.transport.recorded();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.path == VtsChannel::InquireBalance.path())
                .count(),
            10
        );
    }

    #[tokio::test]
    async fn buyable_quantity_sizes_limit_order_from_cash_with_fee_headroom() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            assert_eq!(request.path, VtsChannel::InquireBuyable.path());
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output": {
                        "nrcvb_buy_qty": "32",
                        "nrcvb_buy_amt": "3440000"
                    }
                }),
                None,
            ))
        });
        let client = client_with(transport);
        let quantity = client
            .inquire_buyable_quantity("069500", 82_110)
            .await
            .expect("buyable quantity");
        assert_eq!(quantity, 41);
        assert!(quantity >= 40);

        let requests = client.transport.recorded();
        let buyable = requests
            .iter()
            .find(|request| request.path == VtsChannel::InquireBuyable.path())
            .expect("buyable request");
        assert_eq!(buyable.tr_id.as_deref(), Some("VTTC8908R"));
        assert_eq!(buyable.query_value("PDNO"), Some("069500"));
        assert_eq!(buyable.query_value("ORD_UNPR"), Some(""));
        assert_eq!(buyable.query_value("ORD_DVSN"), Some("01"));
        assert_eq!(buyable.query_value("CMA_EVLU_AMT_ICLD_YN"), Some("N"));
        assert_eq!(buyable.query_value("OVRS_ICLD_YN"), Some("N"));
    }

    #[tokio::test]
    async fn buyable_quantity_applies_fee_headroom_at_exact_cash() {
        for (buy_amount, expected) in [(500_000_u64, 49_u64), (500_750, 50)] {
            let transport = FakeTransport::new(move |request, _| {
                if request.path == KIS_VTS_TOKEN_PATH {
                    return Ok(token_response());
                }
                Ok(json_response(
                    serde_json::json!({
                        "rt_cd": "0",
                        "output": {
                            "nrcvb_buy_qty": "999",
                            "nrcvb_buy_amt": buy_amount.to_string()
                        }
                    }),
                    None,
                ))
            });
            let client = client_with(transport);
            let quantity = client
                .inquire_buyable_quantity("069500", 10_000)
                .await
                .expect("buyable quantity");
            assert_eq!(quantity, expected);
        }
    }

    #[tokio::test]
    async fn buyable_quantity_rejects_missing_or_malformed_nrcvb_buy_qty() {
        let missing = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output": {
                        "nrcvb_buy_amt": "500000"
                    }
                }),
                None,
            ))
        });
        let error = client_with(missing)
            .inquire_buyable_quantity("069500", 10_000)
            .await
            .expect_err("missing nrcvb_buy_qty fails closed");
        assert_eq!(error, VtsClientError::MissingField("nrcvb_buy_qty"));

        let malformed = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output": {
                        "nrcvb_buy_qty": "not-a-number",
                        "nrcvb_buy_amt": "500000"
                    }
                }),
                None,
            ))
        });
        let error = client_with(malformed)
            .inquire_buyable_quantity("069500", 10_000)
            .await
            .expect_err("malformed nrcvb_buy_qty fails closed");
        assert_eq!(error, VtsClientError::MalformedResponse);
    }

    #[tokio::test]
    async fn daily_orders_parses_rows_and_fails_closed_on_invalid_tr_cont() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output1": [{
                        "ord_dt": "20261223",
                        "ord_gno_brno": "00950",
                        "odno": "0000012345",
                        "ord_tmd": "090102",
                        "pdno": "114260",
                        "sll_buy_dvsn_cd": "01",
                        "ord_qty": "500",
                        "ord_unpr": "10000",
                        "tot_ccld_qty": "500",
                        "avg_prvs": "9995.5000",
                        "rmn_qty": "0",
                        "cncl_cfrm_qty": "0",
                        "rjct_qty": "0"
                    }]
                }),
                Some("D"),
            ))
        });
        let client = client_with(transport);
        let date = NaiveDate::from_ymd_opt(2026, 12, 23).expect("date");
        let records = client
            .inquire_daily_orders(date, date, Some("00950"), Some("0000012345"))
            .await
            .expect("orders");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].side, OrderSide::Sell);
        assert_eq!(records[0].symbol, "114260");
        assert_eq!(records[0].filled_quantity, 500);
        assert_eq!(records[0].avg_fill_price_krw.as_deref(), Some("9995.5000"));
        assert_eq!(records[0].order_date, date);
        assert_eq!(records[0].identity().branch_no, "00950");

        let requests = client.transport.recorded();
        let query_request = requests
            .iter()
            .find(|request| request.path == VtsChannel::InquireDailyOrders.path())
            .expect("daily orders request");
        assert_eq!(query_request.tr_id.as_deref(), Some("VTTC0081R"));
        assert_eq!(query_request.query_value("INQR_STRT_DT"), Some("20261223"));
        assert_eq!(query_request.query_value("ODNO"), Some("0000012345"));
        assert_eq!(query_request.query_value("EXCG_ID_DVSN_CD"), Some("KRX"));
    }

    #[tokio::test]
    async fn missing_rt_cd_fails_closed_in_parse_document() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "output1": [],
                    "output2": [{"nass_amt": "1000000", "dnca_tot_amt": "0"}]
                }),
                Some("D"),
            ))
        });
        let client = client_with(transport);
        let error = client
            .inquire_balance()
            .await
            .expect_err("missing rt_cd fails closed");
        assert_eq!(error, VtsClientError::MalformedResponse);

        let non_string = VtsHttpResponse {
            status: 200,
            headers: vec![("tr_cont".to_owned(), "D".to_owned())],
            body: serde_json::json!({
                "rt_cd": 0,
                "output1": [],
                "output2": [{"nass_amt": "1000000", "dnca_tot_amt": "0"}]
            })
            .to_string()
            .into_bytes(),
        };
        assert_eq!(
            parse_document(&non_string),
            Err(VtsClientError::MalformedResponse)
        );
    }

    #[tokio::test]
    async fn avg_prvs_rejects_negative_and_numeric_overflow_values() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 23).expect("date");
        let invalid_values = [
            serde_json::json!("-1.0000"),
            serde_json::json!("-0.0001"),
            serde_json::json!("123456789012345"),
            serde_json::json!("12345.12345"),
            serde_json::json!(-100),
            serde_json::json!(123456789012345_i64),
        ];
        for invalid in invalid_values {
            let body = serde_json::json!({
                "rt_cd": "0",
                "output1": [{
                    "ord_dt": "20261223",
                    "ord_gno_brno": "00950",
                    "odno": "0000012345",
                    "ord_tmd": "090102",
                    "pdno": "114260",
                    "sll_buy_dvsn_cd": "01",
                    "ord_qty": "500",
                    "ord_unpr": "10000",
                    "tot_ccld_qty": "500",
                    "avg_prvs": invalid,
                    "rmn_qty": "0",
                    "cncl_cfrm_qty": "0",
                    "rjct_qty": "0"
                }]
            });
            let transport = FakeTransport::new(move |request, _| {
                if request.path == KIS_VTS_TOKEN_PATH {
                    return Ok(token_response());
                }
                Ok(json_response(body.clone(), Some("D")))
            });
            let client = client_with(transport);
            let error = client
                .inquire_daily_orders(date, date, None, None)
                .await
                .expect_err("invalid avg_prvs rejected");
            assert_eq!(error, VtsClientError::MalformedResponse);
        }
    }

    #[tokio::test]
    async fn token_expires_in_overflow_is_clamped_without_panicking() {
        let token_calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&token_calls);
        let huge_ttl = u64::MAX;
        let transport = FakeTransport::new(move |request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                counter.fetch_add(1, Ordering::Relaxed);
                return Ok(json_response(
                    serde_json::json!({
                        "access_token": "fixture-token-secret",
                        "expires_in": huge_ttl
                    }),
                    None,
                ));
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output1": [],
                    "output2": [{"nass_amt": "1000000", "dnca_tot_amt": "0"}]
                }),
                Some("D"),
            ))
        });
        let client = client_with(transport);
        let first = client.inquire_balance().await.expect("balance");
        let second = client.inquire_balance().await.expect("balance");
        assert_eq!(first.nass_amt, 1_000_000);
        assert_eq!(second.nass_amt, 1_000_000);
        assert_eq!(token_calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn submit_order_success_and_ambiguous_failures() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output": {
                        "KRX_FWDG_ORD_ORGNO": "00950",
                        "ODNO": "0000012345",
                        "ORD_TMD": "090102"
                    }
                }),
                None,
            ))
        });
        let client = client_with(transport);
        let date = NaiveDate::from_ymd_opt(2026, 12, 23).expect("date");
        let ack = client
            .submit_order(OrderSide::Sell, "114260", 500, 10_000, date)
            .await
            .expect("ack");
        assert_eq!(ack.branch_no, "00950");
        assert_eq!(ack.order_no, "0000012345");
        assert_eq!(ack.order_time, "090102");
        assert_eq!(ack.order_date, date);
        let requests = client.transport.recorded();
        let order_request = requests
            .iter()
            .find(|request| request.path == VtsChannel::OrderCashSell.path())
            .expect("order request");
        assert_eq!(order_request.tr_id.as_deref(), Some("VTTC0011U"));
        let body: Value = serde_json::from_slice(&order_request.body).expect("json body");
        assert_eq!(body.get("SLL_TYPE").and_then(Value::as_str), Some("01"));
        assert_eq!(body.get("ORD_DVSN").and_then(Value::as_str), Some("00"));
        assert_eq!(
            body.get("EXCG_ID_DVSN_CD").and_then(Value::as_str),
            Some("KRX")
        );
        assert_eq!(body.get("ORD_QTY").and_then(Value::as_str), Some("500"));
        assert_eq!(body.get("ORD_UNPR").and_then(Value::as_str), Some("10000"));

        let transport_error = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Err(VtsTransportError::RequestFailed)
        });
        let err = client_with(transport_error)
            .submit_order(OrderSide::Buy, "069500", 1, 10_000, date)
            .await
            .expect_err("ambiguous");
        assert!(matches!(err, VtsClientError::AmbiguousSubmission));

        let status_error = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(VtsHttpResponse {
                status: 500,
                headers: Vec::new(),
                body: Vec::new(),
            })
        });
        let err = client_with(status_error)
            .submit_order(OrderSide::Buy, "069500", 1, 10_000, date)
            .await
            .expect_err("ambiguous");
        assert!(matches!(err, VtsClientError::AmbiguousSubmission));

        let broker_rejected_200 = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({"rt_cd": "1", "msg1": "insufficient"}),
                None,
            ))
        });
        let err = client_with(broker_rejected_200)
            .submit_order(OrderSide::Buy, "069500", 1, 10_000, date)
            .await
            .expect_err("broker rejected");
        assert_eq!(err, VtsClientError::BrokerRejected);

        let broker_rejected_400 = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(VtsHttpResponse {
                status: 400,
                headers: Vec::new(),
                body: serde_json::json!({"rt_cd": "1"}).to_string().into_bytes(),
            })
        });
        let err = client_with(broker_rejected_400)
            .submit_order(OrderSide::Buy, "069500", 1, 10_000, date)
            .await
            .expect_err("broker rejected");
        assert_eq!(err, VtsClientError::BrokerRejected);

        let missing_rt_cd = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({"output": {
                    "KRX_FWDG_ORD_ORGNO": "00950",
                    "ODNO": "0000012345",
                    "ORD_TMD": "090102"
                }}),
                None,
            ))
        });
        let err = client_with(missing_rt_cd)
            .submit_order(OrderSide::Buy, "069500", 1, 10_000, date)
            .await
            .expect_err("missing rt_cd is ambiguous");
        assert!(matches!(err, VtsClientError::AmbiguousSubmission));

        let invalid_json = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(VtsHttpResponse {
                status: 200,
                headers: Vec::new(),
                body: b"not-json".to_vec(),
            })
        });
        let err = client_with(invalid_json)
            .submit_order(OrderSide::Buy, "069500", 1, 10_000, date)
            .await
            .expect_err("invalid json is ambiguous");
        assert!(matches!(err, VtsClientError::AmbiguousSubmission));

        let malformed = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({"rt_cd": "0", "output": {"ODNO": "123"}}),
                None,
            ))
        });
        let err = client_with(malformed)
            .submit_order(OrderSide::Buy, "069500", 1, 10_000, date)
            .await
            .expect_err("ambiguous");
        assert!(matches!(err, VtsClientError::AmbiguousSubmission));

        let validation = FakeTransport::new(|_, _| panic!("no request expected"));
        let validation_client = client_with(validation);
        assert!(matches!(
            validation_client
                .submit_order(OrderSide::Buy, "00593", 1, 10_000, date)
                .await,
            Err(VtsClientError::InvalidSymbol)
        ));
        assert!(matches!(
            validation_client
                .submit_order(OrderSide::Buy, "069500", 0, 10_000, date)
                .await,
            Err(VtsClientError::InvalidQuantity)
        ));
        assert!(matches!(
            validation_client
                .submit_order(OrderSide::Buy, "069500", 1, 2_003, date)
                .await,
            Err(VtsClientError::InvalidLimitPrice)
        ));
        assert!(validation_client.transport.recorded().is_empty());
    }

    #[tokio::test]
    async fn errors_and_debug_never_expose_secrets_or_broker_prose() {
        let transport = FakeTransport::new(|request, _| {
            if request.path == KIS_VTS_TOKEN_PATH {
                return Ok(token_response());
            }
            Ok(json_response(
                serde_json::json!({
                    "rt_cd": "0",
                    "output1": [{"orig": "raw-broker-prose", "msg1": "broker-free-text-secret"}],
                    "output2": [{"nass_amt": "1000000", "dnca_tot_amt": "0"}]
                }),
                Some("D"),
            ))
        });
        let client = client_with(transport);
        let error = client
            .inquire_balance()
            .await
            .expect_err("malformed holding row");
        let rendered_error = format!("{error} {error:?}");
        assert!(!rendered_error.contains("raw-broker-prose"));
        assert!(!rendered_error.contains("broker-free-text-secret"));
        assert!(!rendered_error.contains("fixture-token-secret"));
        assert!(!rendered_error.contains("50123456"));

        let requests = client.transport.recorded();
        let rendered_request = requests
            .iter()
            .map(|request| request.debug.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered_request.contains("fixture-app-key-secret"));
        assert!(!rendered_request.contains("fixture-app-secret-secret"));
        assert!(!rendered_request.contains("fixture-token-secret"));
        assert!(!rendered_request.contains("50123456"));
    }
}
