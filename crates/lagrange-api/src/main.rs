mod auth;
mod routes;
mod strategy_service;

use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use lagrange_store::db::PgAppRepo;
use lagrange_store::parquet::ReadOnlyDataRoot;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use routes::{AppState, build_router};

#[derive(Parser)]
#[command(name = "lagrange-api", version, about = "Lagrange v2 HTTP API")]
struct Cli {
    /// Probe http://127.0.0.1:<port>/healthz and exit 0 on HTTP 200.
    #[arg(long)]
    healthcheck: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create a 0600 owner auth file and print one-time TOTP enrollment details.
    InitOwnerAuth {
        #[arg(long)]
        output: PathBuf,
    },
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}

fn parse_env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

fn port_from_addr(addr: &str) -> Option<u16> {
    addr.rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
}

async fn run_healthcheck(addr: &str) -> bool {
    let Some(port) = port_from_addr(addr) else {
        return false;
    };
    let target = format!("127.0.0.1:{port}");
    let Ok(stream) = tokio::net::TcpStream::connect(&target).await else {
        return false;
    };
    let request = format!("GET /healthz HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n");
    let bytes = request.as_bytes();
    let mut written = 0usize;
    while written < bytes.len() {
        if stream.writable().await.is_err() {
            return false;
        }
        match stream.try_write(&bytes[written..]) {
            Ok(count) if count > 0 => written += count,
            Ok(_) => return false,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return false,
        }
    }

    let mut buffer = [0u8; 512];
    let mut total = 0usize;
    loop {
        if stream.readable().await.is_err() {
            return false;
        }
        match stream.try_read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(count) => {
                total += count;
                if total >= 12 || total == buffer.len() {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return false,
        }
    }
    let response = &buffer[..total];
    response.starts_with(b"HTTP/1.1 200") || response.starts_with(b"HTTP/1.0 200")
}

fn read_password() -> Result<String, String> {
    if let Ok(value) = std::env::var("OWNER_INIT_PASSWORD")
        && !value.is_empty()
    {
        return Ok(value);
    }
    eprintln!("Enter owner password (read from stdin):");
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|_| "failed to read owner password from stdin".to_owned())?;
    let trimmed = line.trim_end_matches(['\r', '\n']).to_owned();
    if trimmed.is_empty() {
        return Err("owner password must not be empty".to_owned());
    }
    Ok(trimmed)
}

fn run_init_owner_auth(output: &Path) -> Result<(), String> {
    let password = read_password()?;
    let init = auth::init_owner_auth_file(output, &password).map_err(|error| error.to_string())?;
    println!("TOTP secret (base32): {}", init.totp_secret_base32);
    println!("{}", init.otpauth_uri);
    Ok(())
}

fn read_secret_file(path: &str, label: &str) -> Result<String, String> {
    let contents = std::fs::read_to_string(path).map_err(|_| format!("failed to read {label}"))?;
    let trimmed = contents.trim().to_owned();
    if trimmed.is_empty() {
        return Err(format!("{label} is empty"));
    }
    Ok(trimmed)
}

async fn serve() -> Result<(), String> {
    let app_addr = env_or("APP_ADDR", "0.0.0.0:8080");
    let db_host = env_or("DB_HOST", "localhost");
    let db_port = env_or("DB_PORT", "5432")
        .parse::<u16>()
        .map_err(|_| "DB_PORT must be a valid port".to_owned())?;
    let db_name = env_or("DB_NAME", "lagrange_v2");
    let db_user = env_or("DB_USER", "app");
    let db_password_file =
        std::env::var("DB_PASSWORD_FILE").map_err(|_| "DB_PASSWORD_FILE is required".to_owned())?;
    let db_password = read_secret_file(&db_password_file, "DB_PASSWORD_FILE")?;

    let owner_auth_file =
        std::env::var("OWNER_AUTH_FILE").map_err(|_| "OWNER_AUTH_FILE is required".to_owned())?;
    let owner_auth = auth::load_owner_auth_config(Path::new(&owner_auth_file))
        .map_err(|error| error.to_string())?;

    let data_root = env_or("DATA_ROOT", "/var/lib/lagrange/data");
    let data = ReadOnlyDataRoot::open(&data_root)
        .map_err(|_| "failed to open read-only DATA_ROOT".to_owned())?;
    let vts_enabled = parse_env_bool("VTS_ENABLED", false);
    let cookie_secure = parse_env_bool("COOKIE_SECURE", true);

    let options = PgConnectOptions::new_without_pgpass()
        .host(&db_host)
        .port(db_port)
        .database(&db_name)
        .username(&db_user)
        .password(&db_password);
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .map_err(|_| "failed to connect to PostgreSQL".to_owned())?;

    let state = AppState {
        store: Arc::new(PgAppRepo::new(pool)),
        data,
        auth: Arc::new(owner_auth),
        vts_enabled,
        cookie_secure,
    };
    let listener = tokio::net::TcpListener::bind(&app_addr)
        .await
        .map_err(|_| format!("failed to bind {app_addr}"))?;
    axum::serve(listener, build_router(state))
        .await
        .map_err(|_| "HTTP server failed".to_owned())
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let result = if cli.healthcheck {
        let addr = env_or("APP_ADDR", "0.0.0.0:8080");
        if run_healthcheck(&addr).await {
            Ok(())
        } else {
            Err("healthcheck failed".to_owned())
        }
    } else {
        match cli.command {
            Some(Command::InitOwnerAuth { output }) => run_init_owner_auth(&output),
            None => serve().await,
        }
    };
    if let Err(message) = result {
        eprintln!("lagrange-api: {message}");
        std::process::exit(1);
    }
}
