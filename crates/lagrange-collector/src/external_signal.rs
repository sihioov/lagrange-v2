//! `EXTERNAL_SIGNAL` publication CLI boundary (`publish-signal --file`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::str::FromStr;

use async_trait::async_trait;
use lagrange_core::domain::InstrumentId;
use lagrange_core::etf11::{Etf11TargetSnapshot, Reason};
use lagrange_core::execution::{ExecutionError, reject_forbidden_credential_keys};
use lagrange_core::registry::{
    RebalanceCadence, RegistryError, ReturnBasis, StrategyDefinition, StrategyEngineKind,
    StrategyFamily, StrategyStatus, ValidatedExternalSignal, validate_external_signal_json,
};
use lagrange_store::db::{
    DbError, Etf11PublicationRow, NewEtf11Publication, PgAppRepo, StrategyRegistryRow,
};
use serde_json::{Value, json};
use thiserror::Error;

/// Hard fail-closed ceiling for one `publish-signal` JSON file.
pub const MAX_SIGNAL_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ExternalSignalError {
    #[error("signal file exceeds the 2 MiB limit")]
    FileTooLarge,
    #[error("signal file is not readable")]
    FileUnreadable,
    #[error("malformed JSON signal")]
    MalformedJson,
    #[error("invalid external signal: {0}")]
    InvalidSignal(&'static str),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Execution(#[from] ExecutionError),
    #[error(transparent)]
    Db(#[from] DbError),
}

#[async_trait]
pub trait ExternalSignalStore: Send + Sync {
    async fn get_strategy_registry(
        &self,
        strategy_id: &str,
    ) -> Result<Option<StrategyRegistryRow>, DbError>;

    async fn publish_etf11_batch(
        &self,
        publications: &[NewEtf11Publication],
    ) -> Result<Vec<Etf11PublicationRow>, DbError>;
}

#[async_trait]
impl ExternalSignalStore for PgAppRepo {
    async fn get_strategy_registry(
        &self,
        strategy_id: &str,
    ) -> Result<Option<StrategyRegistryRow>, DbError> {
        PgAppRepo::get_strategy_registry(self, strategy_id).await
    }

    async fn publish_etf11_batch(
        &self,
        publications: &[NewEtf11Publication],
    ) -> Result<Vec<Etf11PublicationRow>, DbError> {
        PgAppRepo::publish_etf11_batch(self, publications).await
    }
}

pub fn parse_allowed_universe_json(value: &Value) -> Result<Vec<InstrumentId>, RegistryError> {
    let items = value.as_array().ok_or_else(|| {
        RegistryError::InvalidValue("allowed_universe_json must be an array".to_owned())
    })?;
    let mut universe = BTreeSet::new();
    for item in items {
        let text = item.as_str().ok_or_else(|| {
            RegistryError::InvalidValue("allowed_universe_json entries must be strings".to_owned())
        })?;
        universe.insert(InstrumentId::parse(text)?);
    }
    Ok(universe.into_iter().collect())
}

pub fn strategy_definition_from_registry_row(
    row: &StrategyRegistryRow,
) -> Result<StrategyDefinition, RegistryError> {
    let engine_kind = StrategyEngineKind::from_str(&row.engine_kind)?;
    let strategy_family = StrategyFamily::from_str(&row.strategy_family)?;
    let status = StrategyStatus::from_str(&row.status)?;
    let rebalance_cadence = RebalanceCadence::from_str(&row.rebalance_cadence)?;
    let return_basis = ReturnBasis::from_str(&row.return_basis)?;
    let max_active_positions = u16::try_from(row.max_active_positions).map_err(|_| {
        RegistryError::InvalidValue("max_active_positions is out of range".to_owned())
    })?;
    let max_single_weight_ppm = u32::try_from(row.max_single_weight_ppm).map_err(|_| {
        RegistryError::InvalidValue("max_single_weight_ppm is out of range".to_owned())
    })?;
    let allowed_universe = parse_allowed_universe_json(&row.allowed_universe_json)?;
    Ok(StrategyDefinition {
        strategy_id: row.strategy_id.clone(),
        engine_kind,
        strategy_family,
        strategy_version: row.strategy_version.clone(),
        display_name_ko: row.display_name_ko.clone(),
        display_name_en: row.display_name_en.clone(),
        status,
        rebalance_cadence,
        allowed_universe,
        max_active_positions,
        max_single_weight_ppm,
        min_recommended_nav_krw: row.min_recommended_nav_krw,
        return_basis,
    })
}

pub async fn publish_signal_from_path<S: ExternalSignalStore>(
    store: &S,
    path: &Path,
) -> Result<Vec<Etf11PublicationRow>, ExternalSignalError> {
    let metadata = fs::metadata(path).map_err(|_| ExternalSignalError::FileUnreadable)?;
    if metadata.len() > MAX_SIGNAL_FILE_BYTES {
        return Err(ExternalSignalError::FileTooLarge);
    }
    let raw = fs::read(path).map_err(|_| ExternalSignalError::FileUnreadable)?;
    publish_signal_json(store, &raw).await
}

pub async fn publish_signal_json<S: ExternalSignalStore>(
    store: &S,
    raw: &[u8],
) -> Result<Vec<Etf11PublicationRow>, ExternalSignalError> {
    if raw.len() as u64 > MAX_SIGNAL_FILE_BYTES {
        return Err(ExternalSignalError::FileTooLarge);
    }
    let document: Value =
        serde_json::from_slice(raw).map_err(|_| ExternalSignalError::MalformedJson)?;
    reject_forbidden_credential_keys(&document)?;
    let strategy_id = document
        .as_object()
        .and_then(|object| object.get("strategy_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(ExternalSignalError::InvalidSignal(
            "strategy_id must be a non-empty string",
        ))?
        .to_owned();

    let row = store
        .get_strategy_registry(&strategy_id)
        .await?
        .ok_or_else(|| RegistryError::UnknownStrategy(strategy_id.clone()))?;
    let definition = strategy_definition_from_registry_row(&row)?;
    let validated = validate_external_signal_json(&document, &definition)?;
    let publication = publication_from_validated(&validated, &definition)?;
    let published = store.publish_etf11_batch(&[publication]).await?;
    Ok(published)
}

fn publication_from_validated(
    validated: &ValidatedExternalSignal,
    definition: &StrategyDefinition,
) -> Result<NewEtf11Publication, ExternalSignalError> {
    let cash_weight_ppm = i32::try_from(validated.cash_ppm)
        .map_err(|_| ExternalSignalError::InvalidSignal("cash_ppm is out of range"))?;
    let data_manifest_sha256 = validated.target_snapshot_sha256.as_str().to_owned();
    Ok(NewEtf11Publication {
        as_of: validated.as_of.as_naive(),
        strategy_id: validated.strategy_id.clone(),
        strategy_version: validated.strategy_version.clone(),
        cash_weight_ppm,
        targets_json: snapshot_targets_json(&validated.snapshot),
        portfolio_reasons_json: reasons_json(&validated.snapshot.portfolio_reasons),
        data_manifest_sha256,
        target_snapshot_sha256: validated.target_snapshot_sha256.as_str().to_owned(),
        signal_source: validated.signal_source.as_str().to_owned(),
        allowed_universe_sha256: Some(definition.allowed_universe_sha256().as_str().to_owned()),
    })
}

fn reasons_json(reasons: &[Reason]) -> Value {
    Value::Array(
        reasons
            .iter()
            .map(|reason| {
                json!({
                    "code": reason.code(),
                    "params": reason.params(),
                    "text_ko": reason.text_ko(),
                    "text_en": reason.text_en(),
                })
            })
            .collect(),
    )
}

fn snapshot_targets_json(snapshot: &Etf11TargetSnapshot) -> Value {
    Value::Array(
        snapshot
            .items
            .iter()
            .map(|item| {
                json!({
                    "instrument_id": item.instrument_id.canonical(),
                    "rank": item.rank,
                    "score": &item.score_text,
                    "target_weight_ppm": item.target_weight_ppm.get(),
                    "close_krw": item.close_krw,
                    "reasons": reasons_json(&item.reasons),
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use chrono::{DateTime, Utc};
    use uuid::Uuid;

    #[derive(Clone, Default)]
    struct MockStore {
        rows: Arc<Mutex<HashMap<String, StrategyRegistryRow>>>,
        published: Arc<Mutex<Vec<NewEtf11Publication>>>,
    }

    impl MockStore {
        fn with_row(row: StrategyRegistryRow) -> Self {
            let store = Self::default();
            store
                .rows
                .lock()
                .expect("lock")
                .insert(row.strategy_id.clone(), row);
            store
        }

        fn published(&self) -> Vec<NewEtf11Publication> {
            self.published.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl ExternalSignalStore for MockStore {
        async fn get_strategy_registry(
            &self,
            strategy_id: &str,
        ) -> Result<Option<StrategyRegistryRow>, DbError> {
            Ok(self.rows.lock().expect("lock").get(strategy_id).cloned())
        }

        async fn publish_etf11_batch(
            &self,
            publications: &[NewEtf11Publication],
        ) -> Result<Vec<Etf11PublicationRow>, DbError> {
            self.published
                .lock()
                .expect("lock")
                .extend(publications.iter().cloned());
            let now: DateTime<Utc> = Utc::now();
            Ok(publications
                .iter()
                .map(|publication| Etf11PublicationRow {
                    publication_id: Uuid::new_v4(),
                    as_of: publication.as_of,
                    strategy_id: publication.strategy_id.clone(),
                    strategy_version: publication.strategy_version.clone(),
                    cash_weight_ppm: publication.cash_weight_ppm,
                    targets_json: publication.targets_json.clone(),
                    portfolio_reasons_json: publication.portfolio_reasons_json.clone(),
                    data_manifest_sha256: publication.data_manifest_sha256.clone(),
                    target_snapshot_sha256: publication.target_snapshot_sha256.clone(),
                    signal_source: publication.signal_source.clone(),
                    allowed_universe_sha256: publication.allowed_universe_sha256.clone(),
                    is_current: true,
                    published_at: now,
                })
                .collect())
        }
    }

    fn registry_row(engine_kind: &str, status: &str) -> StrategyRegistryRow {
        let universe = json!(["069500.KRX", "360750.KRX"]);
        StrategyRegistryRow {
            strategy_id: "global_demo".to_owned(),
            engine_kind: engine_kind.to_owned(),
            strategy_family: "GLOBAL_DAA_ETF".to_owned(),
            strategy_version: "2.0.0".to_owned(),
            display_name_ko: "글로벌 데모".to_owned(),
            display_name_en: "Global Demo".to_owned(),
            status: status.to_owned(),
            rebalance_cadence: "MONTHLY_LAST_BDAY".to_owned(),
            allowed_universe_json: universe,
            allowed_universe_sha256: format!("sha256:{}", "a".repeat(64)),
            max_active_positions: 2,
            max_single_weight_ppm: 495_000,
            min_recommended_nav_krw: 1_000_000,
            return_basis: "PRICE_RETURN_ONLY".to_owned(),
            params_json: json!({}),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn happy_signal() -> Value {
        json!({
            "strategy_id": "global_demo",
            "strategy_version": "2.0.0",
            "as_of": "2026-12-23",
            "cash_ppm": 100_000,
            "targets": [
                {
                    "instrument_id": "360750.KRX",
                    "target_weight_ppm": 600_000,
                    "close_krw": 10_005,
                    "rank": 1,
                    "score": "0.75",
                    "reasons": [{
                        "code": "SELECTED_TOP_N",
                        "params": {"top_n": "2", "rank": "1"},
                        "text_ko": "상위 2개 이내 선정",
                        "text_en": "Ranked within top 2"
                    }]
                },
                {
                    "instrument_id": "069500.KRX",
                    "weight_ppm": 300_000,
                    "close_krw": 1_005
                }
            ]
        })
    }

    #[tokio::test]
    async fn valid_external_signal_publishes_with_external_source_and_universe_hash() {
        let row = registry_row("EXTERNAL_SIGNAL", "SHADOW");
        let expected_hash = {
            let def = strategy_definition_from_registry_row(&row).expect("definition");
            def.allowed_universe_sha256().as_str().to_owned()
        };
        let store = MockStore::with_row(row);
        let body = serde_json::to_vec(&happy_signal()).expect("json");
        let published = publish_signal_json(&store, &body).await.expect("publish");
        assert_eq!(published.len(), 1);
        let stored = store.published();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].strategy_id, "global_demo");
        assert_eq!(stored[0].signal_source, "EXTERNAL_SIGNAL");
        assert_eq!(
            stored[0].allowed_universe_sha256.as_deref(),
            Some(expected_hash.as_str())
        );
        assert_eq!(stored[0].cash_weight_ppm, 100_000);
        assert_eq!(stored[0].targets_json.as_array().expect("targets").len(), 2);
        assert!(stored[0].data_manifest_sha256.starts_with("sha256:"));
        assert!(stored[0].target_snapshot_sha256.starts_with("sha256:"));
    }

    #[tokio::test]
    async fn credential_keys_are_rejected_before_publication() {
        let store = MockStore::with_row(registry_row("EXTERNAL_SIGNAL", "SHADOW"));
        let mut signal = happy_signal();
        signal["app_key"] = json!("secret-value");
        let error = publish_signal_json(&store, &serde_json::to_vec(&signal).unwrap())
            .await
            .expect_err("credential key");
        assert!(matches!(
            error,
            ExternalSignalError::Execution(ExecutionError::ForbiddenCredentialKey(_))
        ));
        assert!(store.published().is_empty());

        let mut nested = happy_signal();
        nested["targets"][0]["kis_app_secret"] = json!("secret-value");
        let error = publish_signal_json(&store, &serde_json::to_vec(&nested).unwrap())
            .await
            .expect_err("nested credential key");
        assert!(matches!(
            error,
            ExternalSignalError::Execution(ExecutionError::ForbiddenCredentialKey(_))
        ));
        assert!(store.published().is_empty());
    }

    #[tokio::test]
    async fn rust_builtin_strategy_is_rejected() {
        let store = MockStore::with_row(registry_row("RUST_BUILTIN", "VTS_ELIGIBLE"));
        let error = publish_signal_json(&store, &serde_json::to_vec(&happy_signal()).unwrap())
            .await
            .expect_err("builtin rejected");
        assert!(matches!(
            error,
            ExternalSignalError::Registry(RegistryError::NotExternalSignal)
        ));
        assert!(store.published().is_empty());
    }

    #[tokio::test]
    async fn research_and_deprecated_statuses_are_rejected() {
        for status in ["RESEARCH", "DEPRECATED"] {
            let store = MockStore::with_row(registry_row("EXTERNAL_SIGNAL", status));
            let error = publish_signal_json(&store, &serde_json::to_vec(&happy_signal()).unwrap())
                .await
                .expect_err("ineligible status");
            assert!(matches!(
                error,
                ExternalSignalError::Registry(RegistryError::NotCollectible)
            ));
            assert!(store.published().is_empty());
        }
    }

    #[tokio::test]
    async fn out_of_universe_symbol_is_rejected() {
        let store = MockStore::with_row(registry_row("EXTERNAL_SIGNAL", "VTS_ELIGIBLE"));
        let mut signal = happy_signal();
        signal["targets"][0]["instrument_id"] = json!("102110.KRX");
        let error = publish_signal_json(&store, &serde_json::to_vec(&signal).unwrap())
            .await
            .expect_err("out of universe");
        assert!(matches!(
            error,
            ExternalSignalError::Registry(RegistryError::InvalidExternalSignal(_))
        ));
        assert!(store.published().is_empty());
    }

    #[tokio::test]
    async fn invalid_krx_tick_is_rejected() {
        let store = MockStore::with_row(registry_row("EXTERNAL_SIGNAL", "VTS_ELIGIBLE"));
        let mut signal = happy_signal();
        signal["targets"][0]["close_krw"] = json!(2_003);
        let error = publish_signal_json(&store, &serde_json::to_vec(&signal).unwrap())
            .await
            .expect_err("invalid tick");
        assert!(matches!(
            error,
            ExternalSignalError::Registry(RegistryError::InvalidExternalSignal(_))
        ));
        assert!(store.published().is_empty());
    }

    #[tokio::test]
    async fn bad_weight_sum_is_rejected() {
        let store = MockStore::with_row(registry_row("EXTERNAL_SIGNAL", "VTS_ELIGIBLE"));
        let mut signal = happy_signal();
        signal["cash_ppm"] = json!(200_000);
        let error = publish_signal_json(&store, &serde_json::to_vec(&signal).unwrap())
            .await
            .expect_err("bad weight sum");
        assert!(matches!(
            error,
            ExternalSignalError::Registry(RegistryError::InvalidExternalSignal(_))
        ));
        assert!(store.published().is_empty());
    }

    #[tokio::test]
    async fn oversized_file_is_rejected() {
        let store = MockStore::with_row(registry_row("EXTERNAL_SIGNAL", "SHADOW"));
        let oversized = vec![b' '; MAX_SIGNAL_FILE_BYTES as usize + 1];
        let error = publish_signal_json(&store, &oversized)
            .await
            .expect_err("too large");
        assert!(matches!(error, ExternalSignalError::FileTooLarge));
    }
}
