//! `lagrange-collector`: one-shot idempotent EOD catch-up collector.

pub mod auto_propose;
pub mod backfill;
pub mod catchup;
pub mod external_signal;
pub mod kis_read;
pub mod raw_import;

use std::env;
use std::path::PathBuf;

use chrono::{NaiveDate, Utc};
use clap::{Parser, Subcommand, ValueEnum};
use lagrange_core::domain::{InstrumentId, Secret, TradingDate};
use lagrange_store::db::{DbError, PgAppRepo};
use lagrange_store::parquet::{ReadOnlyDataRoot, StoreError, WritableDataRoot};
use lagrange_store::raw::ManifestAuditReport;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use thiserror::Error;

use crate::auto_propose::{AutoProposeTarget, run_auto_propose};
use crate::backfill::{BackfillRequest, run_backfill_etf};
use crate::catchup::{
    CatchUpRequest, CatchUpScope, compute_etf11_publications_from_root, run_catchup,
    run_correct_generation,
};
use crate::external_signal::publish_signal_from_path;
use crate::kis_read::{KisReadClient, ReqwestTransport};
use crate::raw_import::import_etf11_raw_history;

#[derive(Debug, Parser)]
#[command(name = "lagrange-collector", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(name = "catch-up")]
    CatchUp {
        #[arg(long, value_enum, default_value_t = ScopeArg::All)]
        scope: ScopeArg,
        #[arg(long)]
        as_of: Option<TradingDate>,
    },
    #[command(name = "correct-generation")]
    CorrectGeneration {
        #[arg(long)]
        symbol: String,
        #[arg(long)]
        as_of: Option<TradingDate>,
    },
    #[command(name = "backfill-etf")]
    BackfillEtf {
        #[arg(long)]
        symbol: String,
        #[arg(long)]
        from: TradingDate,
        #[arg(long)]
        to: Option<TradingDate>,
    },
    #[command(name = "verify-manifest")]
    VerifyManifest {
        #[arg(long)]
        root: PathBuf,
        #[arg(long, default_value = "kis")]
        provider: String,
        #[arg(long, default_value = "kr")]
        market: String,
    },
    #[command(name = "import-raw-history")]
    ImportRawHistory {
        #[arg(long)]
        batch_dir: PathBuf,
        #[arg(long)]
        publish_as_of: Option<TradingDate>,
    },
    #[command(name = "publish-signal")]
    PublishSignal {
        #[arg(long)]
        file: PathBuf,
    },
    #[command(name = "auto-propose")]
    AutoPropose {
        #[arg(long, value_enum)]
        target: AutoProposeTargetArg,
        #[arg(long)]
        date: Option<NaiveDate>,
        #[arg(long)]
        kill_file: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AutoProposeTargetArg {
    #[value(name = "vts")]
    Vts,
}

impl From<AutoProposeTargetArg> for AutoProposeTarget {
    fn from(value: AutoProposeTargetArg) -> Self {
        match value {
            AutoProposeTargetArg::Vts => Self::Vts,
        }
    }
}

impl AutoProposeTargetArg {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Vts => "VTS",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ScopeArg {
    #[value(name = "all")]
    All,
    #[value(name = "etf11")]
    Etf11,
    #[value(name = "stock-v2")]
    StockV2,
}

impl From<ScopeArg> for CatchUpScope {
    fn from(value: ScopeArg) -> Self {
        match value {
            ScopeArg::All => Self::All,
            ScopeArg::Etf11 => Self::Etf11,
            ScopeArg::StockV2 => Self::StockV2,
        }
    }
}

#[derive(Debug, Error)]
enum CliError {
    #[error("invalid symbol argument")]
    InvalidSymbol,
    #[error("missing required environment variable {0}")]
    MissingEnv(&'static str),
    #[error("secret file for {0} is not readable")]
    SecretUnreadable(&'static str),
    #[error("secret file for {0} is invalid")]
    InvalidSecret(&'static str),
    #[error("http transport initialization failed")]
    Transport,
    #[error("database connection failed")]
    DatabaseConnect,
    #[error("database operation failed")]
    Database,
    #[error("stock symbol is not registered")]
    StockNotRegistered,
    #[error(transparent)]
    Catchup(#[from] catchup::CatchupError),
    #[error(transparent)]
    ExternalSignal(#[from] external_signal::ExternalSignalError),
    #[error(transparent)]
    AutoPropose(#[from] auto_propose::AutoProposeError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Db(#[from] DbError),
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if let Err(error) = run(cli).await {
        eprintln!("lagrange-collector: {error}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<(), CliError> {
    match cli.command {
        Command::CatchUp { scope, as_of } => {
            let app_key = read_secret_from_env("KIS_READ_APP_KEY_FILE")?;
            let app_secret = read_secret_from_env("KIS_READ_APP_SECRET_FILE")?;
            let transport = ReqwestTransport::new().map_err(|_| CliError::Transport)?;
            let client = KisReadClient::new(transport, app_key, app_secret);
            let repo = connect_repo().await?;
            let root = WritableDataRoot::open(data_root())?;
            let summary = run_catchup(
                &root,
                &repo,
                &client,
                CatchUpRequest::new(scope.into(), as_of),
            )
            .await?;
            println!(
                "catch-up scope={} as_of={} etf11_publications={} skipped_unbackfilled={} stock_v2_snapshot_published={} isolated={} kis_get_count={}",
                summary.scope,
                summary
                    .as_of
                    .map(|date| date.to_string())
                    .unwrap_or_else(|| "-".to_owned()),
                summary.etf11_publications,
                summary.skipped_unbackfilled_strategies.join(","),
                summary.stock_v2_snapshot_published,
                summary.isolated_symbols.join(","),
                summary.kis_get_count
            );
            Ok(())
        }
        Command::CorrectGeneration { symbol, as_of } => {
            let instrument =
                InstrumentId::from_krx_symbol(&symbol).map_err(|_| CliError::InvalidSymbol)?;
            let repo = connect_repo().await?;
            let root = WritableDataRoot::open(data_root())?;
            let universe = repo
                .list_stock_universe()
                .await
                .map_err(|_| CliError::Database)?;
            let current = universe
                .into_iter()
                .find(|row| row.instrument_id == instrument.canonical())
                .ok_or(CliError::StockNotRegistered)?;
            let generation = u64::try_from(current.generation).map_err(|_| CliError::Database)?;
            let mut rows =
                catchup::read_stock_v2_curated_rows(&root.as_read_only(), &instrument, generation)?;
            if let Some(cutoff) = as_of {
                rows.retain(|row| row.trading_date <= cutoff);
            }
            if rows.is_empty() {
                return Err(CliError::Catchup(catchup::CatchupError::MissingData(
                    "correct_generation_bars",
                )));
            }
            let updated = run_correct_generation(&root, &repo, &instrument, &rows).await?;
            println!(
                "correct-generation symbol={} generation={} state={} isolated={}",
                updated.instrument_id,
                updated.generation,
                updated.state,
                updated.isolated_from_signals
            );
            Ok(())
        }
        Command::BackfillEtf { symbol, from, to } => {
            let app_key = read_secret_from_env("KIS_READ_APP_KEY_FILE")?;
            let app_secret = read_secret_from_env("KIS_READ_APP_SECRET_FILE")?;
            let transport = ReqwestTransport::new().map_err(|_| CliError::Transport)?;
            let client = KisReadClient::new(transport, app_key, app_secret);
            let repo = connect_repo().await?;
            let root = WritableDataRoot::open(data_root())?;
            let summary = match run_backfill_etf(
                &root,
                &repo,
                &client,
                BackfillRequest::new(symbol, from, to),
                Utc::now(),
            )
            .await
            {
                Ok(summary) => summary,
                Err(error) => {
                    let (status, halt_code, error_code) = catchup::error_run_fields(&error);
                    let code = error_code
                        .or(halt_code)
                        .unwrap_or_else(|| "UNKNOWN".to_owned());
                    eprintln!("backfill-etf status={status} code={code}");
                    return Err(CliError::Catchup(error));
                }
            };
            println!(
                "backfill-etf symbol={} from={} to={} years_fetched={} years_skipped={} rows_written={} kis_get_count={}",
                summary.symbol,
                summary.from,
                summary.to,
                summary.years_fetched,
                summary.years_skipped,
                summary.rows_written,
                summary.kis_get_count
            );
            Ok(())
        }
        Command::VerifyManifest {
            root,
            provider,
            market,
        } => {
            let reader = ReadOnlyDataRoot::open(root)?;
            let report = reader.verify_raw_manifest(&provider, &market)?;
            print_manifest_report(&report);
            Ok(())
        }
        Command::ImportRawHistory {
            batch_dir,
            publish_as_of,
        } => {
            let root = WritableDataRoot::open(data_root())?;
            let repo = match publish_as_of {
                Some(_) => Some(connect_repo().await?),
                None => None,
            };
            let summary = import_etf11_raw_history(&root, &batch_dir)?;
            let etf11_publications = match (publish_as_of, repo) {
                (Some(as_of), Some(repo)) => {
                    let publications =
                        compute_etf11_publications_from_root(&root.as_read_only(), as_of)?;
                    let published = repo.publish_etf11_batch(&publications).await?;
                    published.len()
                }
                _ => 0,
            };
            println!(
                "import-raw-history batch_id={} symbols={} files_verified={} bars_imported={} bars_added={} partitions_written={} etf11_publications={}",
                summary.batch_id,
                summary.symbols,
                summary.files_verified,
                summary.bars_imported,
                summary.bars_added,
                summary.partitions_written,
                etf11_publications
            );
            Ok(())
        }
        Command::PublishSignal { file } => {
            let repo = connect_repo().await?;
            let published = publish_signal_from_path(&repo, &file).await?;
            let strategy_id = published
                .first()
                .map(|publication| publication.strategy_id.as_str())
                .unwrap_or("-");
            println!(
                "publish-signal strategy_id={} published={}",
                strategy_id,
                published.len()
            );
            Ok(())
        }
        Command::AutoPropose {
            target,
            date,
            kill_file,
        } => {
            let repo = connect_repo().await?;
            let now = Utc::now();
            let today = date.unwrap_or_else(|| auto_propose::kst_today(now));
            let kill_file = kill_file.unwrap_or_else(auto_propose::default_kill_file);
            let report = run_auto_propose(&repo, target.into(), today, &kill_file, now).await?;
            let intent_id = report
                .intent_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "-".to_owned());
            println!(
                "auto-propose target={} date={} outcome={} intent_id={}",
                target.as_str(),
                report.date,
                report.outcome,
                intent_id
            );
            Ok(())
        }
    }
}

fn print_manifest_report(report: &ManifestAuditReport) {
    println!(
        "verify-manifest provider={} market={} entries={} files={} bytes={} manifest_sha256={}",
        report.provider,
        report.market,
        report.entries_verified,
        report.files_verified,
        report.total_bytes,
        report.manifest_sha256
    );
}

fn data_root() -> PathBuf {
    PathBuf::from(env::var("DATA_ROOT").unwrap_or_else(|_| "/var/lib/lagrange/data".to_owned()))
}

fn read_secret_from_env(variable: &'static str) -> Result<Secret<String>, CliError> {
    let path = env::var(variable).map_err(|_| CliError::MissingEnv(variable))?;
    let bytes = std::fs::read(&path).map_err(|_| CliError::SecretUnreadable(variable))?;
    let text = String::from_utf8(bytes).map_err(|_| CliError::SecretUnreadable(variable))?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(CliError::InvalidSecret(variable));
    }
    Ok(Secret::new(trimmed.to_owned()))
}

async fn connect_repo() -> Result<PgAppRepo, CliError> {
    let password = read_secret_from_env("DB_PASSWORD_FILE")?;
    let host = env::var("DB_HOST").unwrap_or_else(|_| "postgres".to_owned());
    let port = env::var("DB_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(5432);
    let database = env::var("DB_NAME").unwrap_or_else(|_| "lagrange_v2".to_owned());
    let username = env::var("DB_USER").unwrap_or_else(|_| "app".to_owned());
    let options = PgConnectOptions::new()
        .host(&host)
        .port(port)
        .database(&database)
        .username(&username)
        .password(password.expose());
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .map_err(|_| CliError::DatabaseConnect)?;
    Ok(PgAppRepo::new(pool))
}
