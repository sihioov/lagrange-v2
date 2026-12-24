//! Non-identifying Discord/Slack webhook notifications for the VTS executor.

#![allow(dead_code)]

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use lagrange_core::domain::{FixedPoint, Secret};
use serde::Serialize;
use serde_json::{Value, json};

use crate::vts_db::{VtsOrderIntentRow, VtsOrderLegRow};

const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebhookEventKind {
    IntentClaimed,
    Completed,
    NoTrade,
    Halted,
    UnknownLocked,
    KillSwitchActive,
    AutoProposeBlocked,
    WorkerError,
}

impl WebhookEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IntentClaimed => "INTENT_CLAIMED",
            Self::Completed => "COMPLETED",
            Self::NoTrade => "NO_TRADE",
            Self::Halted => "HALTED",
            Self::UnknownLocked => "UNKNOWN_LOCKED",
            Self::KillSwitchActive => "KILL_SWITCH_ACTIVE",
            Self::AutoProposeBlocked => "AUTO_PROPOSE_BLOCKED",
            Self::WorkerError => "WORKER_ERROR",
        }
    }
}

impl fmt::Display for WebhookEventKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Strictly non-identifying notification payload fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebhookPayload {
    pub account_kind: &'static str,
    pub event_code: &'static str,
    pub strategy_id: Option<String>,
    pub execution_date: Option<NaiveDate>,
    pub sell_legs: usize,
    pub buy_legs: usize,
    pub filled_legs: usize,
    pub unfilled_legs: usize,
    pub total_filled_krw: i64,
    pub error_code: Option<String>,
}

impl WebhookPayload {
    pub fn from_intent(
        kind: WebhookEventKind,
        intent: &VtsOrderIntentRow,
        legs: &[VtsOrderLegRow],
        error_code: Option<&str>,
    ) -> Self {
        let sell_legs = legs.iter().filter(|leg| leg.side == "SELL").count();
        let buy_legs = legs.iter().filter(|leg| leg.side == "BUY").count();
        let filled_legs = legs.iter().filter(|leg| leg.state == "FILLED").count();
        let unfilled_legs = legs.len().saturating_sub(filled_legs);
        let total_filled_krw = legs
            .iter()
            .filter(|leg| leg.state == "FILLED")
            .fold(0i64, |total, leg| {
                total.saturating_add(filled_notional_krw(leg))
            });
        Self {
            account_kind: "VTS",
            event_code: kind.as_str(),
            strategy_id: Some(intent.strategy_id.clone()),
            execution_date: Some(intent.execution_date),
            sell_legs,
            buy_legs,
            filled_legs,
            unfilled_legs,
            total_filled_krw,
            error_code: error_code
                .map(str::to_owned)
                .or_else(|| intent.error_code.clone()),
        }
    }

    pub fn auto_propose_blocked(
        strategy_id: String,
        execution_date: Option<NaiveDate>,
        outcome: String,
    ) -> Self {
        Self {
            account_kind: "VTS",
            event_code: WebhookEventKind::AutoProposeBlocked.as_str(),
            strategy_id: Some(strategy_id),
            execution_date,
            sell_legs: 0,
            buy_legs: 0,
            filled_legs: 0,
            unfilled_legs: 0,
            total_filled_krw: 0,
            error_code: Some(outcome),
        }
    }

    pub fn worker_error(strategy_id: Option<String>, error_code: &'static str) -> Self {
        Self {
            account_kind: "VTS",
            event_code: WebhookEventKind::WorkerError.as_str(),
            strategy_id,
            execution_date: None,
            sell_legs: 0,
            buy_legs: 0,
            filled_legs: 0,
            unfilled_legs: 0,
            total_filled_krw: 0,
            error_code: Some(error_code.to_owned()),
        }
    }

    pub fn summary_text(&self) -> String {
        let mut text = format!("[{}] {}", self.account_kind, self.event_code);
        if let Some(strategy_id) = &self.strategy_id {
            text.push_str(&format!(" strategy={strategy_id}"));
        }
        if let Some(date) = self.execution_date {
            text.push_str(&format!(" date={date}"));
        }
        text.push_str(&format!(
            " legs=sell:{} buy:{} filled:{} unfilled:{} total_filled_krw={}",
            self.sell_legs,
            self.buy_legs,
            self.filled_legs,
            self.unfilled_legs,
            self.total_filled_krw
        ));
        if let Some(error_code) = &self.error_code {
            text.push_str(&format!(" error={error_code}"));
        }
        text
    }

    pub fn to_json_value(&self) -> Value {
        let mut value: Value = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(object) = value.as_object_mut() {
            let summary = self.summary_text();
            object.insert("content".to_owned(), json!(summary));
            object.insert("text".to_owned(), json!(summary));
        }
        value
    }

    pub fn to_body_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&self.to_json_value()).unwrap_or_else(|_| b"{}".to_vec())
    }
}

fn filled_notional_krw(leg: &VtsOrderLegRow) -> i64 {
    let quantity = i128::from(leg.filled_qty.max(0));
    let price = leg
        .avg_fill_price_krw
        .as_deref()
        .and_then(|text| FixedPoint::parse(text).ok())
        .map(FixedPoint::floor_i128)
        .unwrap_or(i128::from(leg.limit_price_krw.max(0)));
    let notional = quantity.saturating_mul(price);
    i64::try_from(notional.max(0)).unwrap_or(i64::MAX)
}

#[async_trait]
pub trait WebhookTransport: Send + Sync {
    async fn send(&self, url: &Secret<String>, body: &[u8]) -> Result<(), &'static str>;
}

/// No-op transport used when VTS webhook notifications are not configured.
pub struct NoopWebhookTransport;

#[async_trait]
impl WebhookTransport for NoopWebhookTransport {
    async fn send(&self, _url: &Secret<String>, _body: &[u8]) -> Result<(), &'static str> {
        Ok(())
    }
}

/// Production webhook transport: 5 second timeout, no redirects, no proxy.
pub struct ReqwestWebhookTransport {
    client: reqwest::Client,
}

impl ReqwestWebhookTransport {
    pub fn new() -> Result<Self, &'static str> {
        let client = reqwest::Client::builder()
            .timeout(WEBHOOK_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| "WEBHOOK_CLIENT_BUILD")?;
        Ok(Self { client })
    }
}

#[async_trait]
impl WebhookTransport for ReqwestWebhookTransport {
    async fn send(&self, url: &Secret<String>, body: &[u8]) -> Result<(), &'static str> {
        let response = self
            .client
            .post(url.expose().as_str())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|_| "WEBHOOK_REQUEST_FAILED")?;
        if !response.status().is_success() {
            return Err("WEBHOOK_HTTP_STATUS");
        }
        Ok(())
    }
}

pub struct WebhookNotifier<W: WebhookTransport> {
    url: Option<Secret<String>>,
    transport: W,
}

impl<W: WebhookTransport> WebhookNotifier<W> {
    pub fn new(url: Option<Secret<String>>, transport: W) -> Self {
        Self { url, transport }
    }

    pub fn disabled(transport: W) -> Self {
        Self {
            url: None,
            transport,
        }
    }

    pub fn enabled(url: Secret<String>, transport: W) -> Self {
        Self {
            url: Some(url),
            transport,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.url.is_some()
    }

    pub async fn notify(&self, payload: &WebhookPayload) -> Result<(), &'static str> {
        let Some(url) = &self.url else {
            return Ok(());
        };
        let body = payload.to_body_bytes();
        self.transport.send(url, &body).await
    }
}

impl<W: WebhookTransport> fmt::Debug for WebhookNotifier<W> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebhookNotifier")
            .field("url", &self.url)
            .field("transport", &"<transport>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use chrono::Utc;
    use serde_json::Value;
    use uuid::Uuid;

    #[derive(Clone, Default)]
    struct RecordingTransport {
        sent: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    #[async_trait]
    impl WebhookTransport for RecordingTransport {
        async fn send(&self, _url: &Secret<String>, body: &[u8]) -> Result<(), &'static str> {
            self.sent.lock().expect("lock").push(body.to_vec());
            Ok(())
        }
    }

    struct FailingTransport;

    #[async_trait]
    impl WebhookTransport for FailingTransport {
        async fn send(&self, _url: &Secret<String>, _body: &[u8]) -> Result<(), &'static str> {
            Err("WEBHOOK_TRANSPORT_FAILED")
        }
    }

    fn intent_row() -> VtsOrderIntentRow {
        VtsOrderIntentRow {
            intent_id: Uuid::new_v4(),
            publication_id: Uuid::new_v4(),
            strategy_id: "relative_momentum".to_owned(),
            signal_source: "RULE_ENGINE".to_owned(),
            approval_mode: "SCHEDULED_AUTO".to_owned(),
            allowed_universe_sha256: None,
            as_of: NaiveDate::from_ymd_opt(2026, 12, 22).expect("date"),
            execution_date: NaiveDate::from_ymd_opt(2026, 12, 23).expect("date"),
            target_snapshot_sha256: format!("sha256:{}", "a".repeat(64)),
            targets_json: json!([]),
            price_mode: "prior_close".to_owned(),
            limit_buffer_bps: 0,
            status: "COMPLETED".to_owned(),
            cancel_requested: false,
            approved_at: Utc::now(),
            claimed_at: None,
            completed_at: None,
            error_code: None,
        }
    }

    fn filled_leg(side: &str, symbol: &str, filled_qty: i64) -> VtsOrderLegRow {
        VtsOrderLegRow {
            leg_id: Uuid::new_v4(),
            intent_id: Uuid::new_v4(),
            sequence_no: 0,
            side: side.to_owned(),
            symbol: symbol.to_owned(),
            planned_qty: filled_qty,
            limit_price_krw: 10_000,
            filled_qty,
            avg_fill_price_krw: Some("10000.0000".to_owned()),
            cancelled_qty: 0,
            remaining_qty: 0,
            rejected_qty: 0,
            state: "FILLED".to_owned(),
            reconciliation_state: "reconciled".to_owned(),
            broker_order_date: Some(NaiveDate::from_ymd_opt(2026, 12, 23).expect("date")),
            broker_branch_no: Some("00950".to_owned()),
            broker_order_no: Some("0000123456".to_owned()),
            broker_order_time: Some("090000".to_owned()),
            error_code: None,
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn debug_redacts_webhook_url() {
        let notifier = WebhookNotifier::enabled(
            Secret::new("https://discord.example/api/webhooks/secret-url-token".to_owned()),
            NoopWebhookTransport,
        );
        let debug = format!("{notifier:?}");
        assert!(!debug.contains("discord.example"));
        assert!(!debug.contains("secret-url-token"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn payload_is_non_identifying_and_contains_discord_and_slack_fields() {
        let intent = intent_row();
        let legs = vec![
            filled_leg("SELL", "114260", 500),
            filled_leg("BUY", "069500", 1_000),
        ];
        let payload =
            WebhookPayload::from_intent(WebhookEventKind::Completed, &intent, &legs, None);
        let body = String::from_utf8(payload.to_body_bytes()).expect("utf8");
        let value: Value = serde_json::from_str(&body).expect("json");
        assert!(value.get("content").and_then(Value::as_str).is_some());
        assert!(value.get("text").and_then(Value::as_str).is_some());
        assert_eq!(value["account_kind"], "VTS");
        assert_eq!(value["event_code"], "COMPLETED");
        assert_eq!(value["sell_legs"], 1);
        assert_eq!(value["buy_legs"], 1);
        assert_eq!(value["filled_legs"], 2);
        assert_eq!(value["unfilled_legs"], 0);
        assert_eq!(value["total_filled_krw"], 15_000_000);

        for forbidden in [
            "0000123456",
            "00950",
            "50123456",
            "CANO",
            "ACNT_PRDT_CD",
            "app_key",
            "app_secret",
            "access_token",
            "broker_order_no",
        ] {
            assert!(
                !body.contains(forbidden),
                "payload leaked forbidden token {forbidden}"
            );
        }
    }

    #[test]
    fn auto_propose_blocked_payload_uses_event_code_and_outcome() {
        let payload = WebhookPayload::auto_propose_blocked(
            "relative_momentum".to_owned(),
            Some(NaiveDate::from_ymd_opt(2026, 12, 23).expect("date")),
            "BLOCKED_KILL_SWITCH".to_owned(),
        );
        let value = payload.to_json_value();
        assert_eq!(value["event_code"], "AUTO_PROPOSE_BLOCKED");
        assert_eq!(value["error_code"], "BLOCKED_KILL_SWITCH");
        assert_eq!(value["strategy_id"], "relative_momentum");
        assert_eq!(value["execution_date"], "2026-12-23");
    }

    #[tokio::test]
    async fn disabled_notifier_is_noop_and_failure_returns_static_code() {
        let disabled = WebhookNotifier::disabled(RecordingTransport::default());
        let payload = WebhookPayload::auto_propose_blocked(
            "relative_momentum".to_owned(),
            None,
            "BLOCKED_STALE_SNAPSHOT".to_owned(),
        );
        assert!(!disabled.is_enabled());
        disabled.notify(&payload).await.expect("disabled no-op");

        let failing = WebhookNotifier::enabled(
            Secret::new("https://hooks.example/secret".to_owned()),
            FailingTransport,
        );
        let error = failing
            .notify(&payload)
            .await
            .expect_err("transport failure");
        assert_eq!(error, "WEBHOOK_TRANSPORT_FAILED");
    }

    #[tokio::test]
    async fn enabled_notifier_posts_json_body_once() {
        let transport = RecordingTransport::default();
        let notifier = WebhookNotifier::enabled(
            Secret::new("https://hooks.example/secret".to_owned()),
            transport.clone(),
        );
        let payload = WebhookPayload::auto_propose_blocked(
            "relative_momentum".to_owned(),
            None,
            "BLOCKED_KILL_SWITCH".to_owned(),
        );
        notifier.notify(&payload).await.expect("sent");
        let sent = transport.sent.lock().expect("lock");
        assert_eq!(sent.len(), 1);
        let body: Value = serde_json::from_slice(&sent[0]).expect("json");
        assert_eq!(body["event_code"], "AUTO_PROPOSE_BLOCKED");
    }
}
