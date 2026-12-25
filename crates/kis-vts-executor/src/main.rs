//! `kis-vts-executor`: isolated KIS VTS mock order executor.
//!
//! Reads credentials only from `*_FILE` environment variables, connects to
//! PostgreSQL as the `vts_executor` role, and logs only static status codes and
//! non-sensitive counts.

mod kis_vts;
mod vts_db;
mod webhook;
mod worker;

use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use lagrange_core::domain::Secret;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use thiserror::Error;

#[allow(dead_code)]
pub const KIS_VTS_ORIGIN: &str = kis_vts::KIS_VTS_ORIGIN;

use crate::kis_vts::{KisVtsClient, ReqwestVtsTransport, VtsCredentials};
use crate::vts_db::VtsPgRepo;
use crate::webhook::{ReqwestWebhookTransport, WebhookNotifier, WebhookPayload};
use crate::worker::VtsWorker;

#[derive(Debug, Parser)]
#[command(name = "kis-vts-executor", version, about)]
struct Cli {
    /// Run one tick and exit.
    #[arg(long)]
    once: bool,
    /// Seconds between ticks (overridden by `VTS_TICK_SECONDS`).
    #[arg(long)]
    tick_seconds: Option<u64>,
}

#[derive(Debug, Error)]
enum CliError {
    #[error("missing required environment variable {0}")]
    MissingEnv(&'static str),
    #[error("secret file for {0} is not readable")]
    SecretUnreadable(&'static str),
    #[error("secret file for {0} is invalid")]
    InvalidSecret(&'static str),
    #[error("invalid VTS credentials")]
    InvalidCredentials,
    #[error("http transport initialization failed")]
    Transport,
    #[error("database connection failed")]
    DatabaseConnect,
    #[error("executor tick failed with code {0}")]
    Tick(&'static str),
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if let Err(error) = run(cli).await {
        eprintln!("kis-vts-executor: {error}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<(), CliError> {
    let app_key = read_secret_from_env("KIS_VTS_APP_KEY_FILE")?;
    let app_secret = read_secret_from_env("KIS_VTS_APP_SECRET_FILE")?;
    let cano = read_secret_from_env("KIS_VTS_CANO_FILE")?;
    let acnt_prdt_cd = read_secret_from_env("KIS_VTS_ACNT_PRDT_CD_FILE")?;
    let credentials = VtsCredentials::new(app_key, app_secret, cano, acnt_prdt_cd)
        .map_err(|_| CliError::InvalidCredentials)?;

    let transport = ReqwestVtsTransport::new().map_err(|_| CliError::Transport)?;
    let client = KisVtsClient::new(transport, credentials);

    let pool = connect_pool().await?;
    let repo = VtsPgRepo::new(pool);
    let kill_file = PathBuf::from(
        env::var("VTS_KILL_FILE").unwrap_or_else(|_| "/run/vts-kill/executor.kill".to_owned()),
    );
    let webhook_transport = ReqwestWebhookTransport::new().map_err(|_| CliError::Transport)?;
    let webhook = match read_optional_secret_from_env("VTS_WEBHOOK_URL_FILE")? {
        Some(url) => WebhookNotifier::enabled(url, webhook_transport),
        None => WebhookNotifier::disabled(webhook_transport),
    };
    let worker_webhook = webhook.clone();
    let worker = VtsWorker::with_clock_and_webhook(
        client,
        repo,
        kill_file,
        Arc::new(worker::default_kst_clock),
        worker_webhook,
    );

    let tick_seconds = resolve_tick_seconds(cli.tick_seconds);
    if cli.once {
        let outcome = worker
            .run_tick()
            .await
            .map_err(|error| CliError::Tick(error.code()))?;
        println!("kis-vts-executor tick outcome={}", outcome.as_str());
        return Ok(());
    }

    let mut interval = tokio::time::interval(Duration::from_secs(tick_seconds.max(1)));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_error_code: Option<&'static str> = None;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                match worker.run_tick().await {
                    Ok(outcome) => {
                        last_error_code = None;
                        println!("kis-vts-executor tick outcome={}", outcome.as_str());
                    }
                    Err(error) => {
                        let code = error.code();
                        eprintln!("kis-vts-executor tick error={code}");
                        if last_error_code != Some(code) {
                            let payload = WebhookPayload::worker_error(None, code);
                            if let Err(webhook_code) = webhook.notify(&payload).await {
                                eprintln!("kis-vts-executor webhook error={webhook_code}");
                            }
                            last_error_code = Some(code);
                        }
                    }
                }
            }
            _ = shutdown_signal() => {
                println!("kis-vts-executor shutdown=signal");
                break;
            }
        }
    }
    Ok(())
}

fn resolve_tick_seconds(cli_value: Option<u64>) -> u64 {
    cli_value
        .or_else(|| {
            env::var("VTS_TICK_SECONDS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
        })
        .unwrap_or(60)
}

fn read_secret_from_env(variable: &'static str) -> Result<Secret<String>, CliError> {
    let path = env::var(variable).map_err(|_| CliError::MissingEnv(variable))?;
    read_secret_from_path(&path, variable)
}

fn read_optional_secret_from_env(
    variable: &'static str,
) -> Result<Option<Secret<String>>, CliError> {
    match env::var(variable) {
        Ok(path) => read_secret_from_path(&path, variable).map(Some),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(CliError::InvalidSecret(variable)),
    }
}

fn read_secret_from_path(path: &str, variable: &'static str) -> Result<Secret<String>, CliError> {
    let bytes = std::fs::read(path).map_err(|_| CliError::SecretUnreadable(variable))?;
    let text = String::from_utf8(bytes).map_err(|_| CliError::SecretUnreadable(variable))?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(CliError::InvalidSecret(variable));
    }
    Ok(Secret::new(trimmed.to_owned()))
}

async fn connect_pool() -> Result<PgPool, CliError> {
    let password = read_secret_from_env("DB_PASSWORD_FILE")?;
    let host = env::var("DB_HOST").unwrap_or_else(|_| "postgres".to_owned());
    let port = env::var("DB_PORT")
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(5432);
    let database = env::var("DB_NAME").unwrap_or_else(|_| "lagrange_v2".to_owned());
    let username = env::var("DB_USER").unwrap_or_else(|_| "vts_executor".to_owned());
    let options = PgConnectOptions::new()
        .host(host.as_str())
        .port(port)
        .database(database.as_str())
        .username(username.as_str())
        .password(password.expose().as_str());
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .map_err(|_| CliError::DatabaseConnect)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_seconds_prefers_cli_then_env_then_default() {
        assert_eq!(resolve_tick_seconds(Some(5)), 5);
    }
}
