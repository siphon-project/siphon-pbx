//! siphon-pbx.
//!
//! ```text
//! siphon-pbx [--config <file>]     run the server (API and UI)
//! siphon-pbx init-secrets <dir>    create the secrets a compose stack needs, if they are missing
//! siphon-pbx --version
//! ```
//!
//! On start it waits for Postgres, applies migrations (waiting, rather than breaking an older
//! release still running next to it during a rolling upgrade), registers itself in the instance
//! registry and serves. Until setup has been done it prints a one-time setup link. When siphon-sip's
//! control plane is configured it also takes the calls siphon-sip hands over.

mod capture;
mod secrets;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use siphon_pbx_api::{AppState, Metrics, SetupGate};
use siphon_pbx_control::actor::Services;
use siphon_pbx_control::clock::SystemClock;
use siphon_pbx_control::history::DatabaseHistory;
use siphon_pbx_control::resolve::DatabaseResolver;
use siphon_pbx_control::supervisor::{self, Settings};
use siphon_pbx_core::config::Config;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::live_calls::LiveCalls;
use siphon_pbx_core::migrate::{MIGRATIONS, MigrationError, latest_version, migrate};
use siphon_pbx_core::{instances, password, setup};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

const RELEASE: &str = env!("CARGO_PKG_VERSION");
/// How long to keep trying to reach Postgres at start: a minute.
const DATABASE_ATTEMPTS: u32 = 30;
/// How often to retry a migration that an older running release is in the way of.
const MIGRATION_RETRY: Duration = Duration::from_secs(10);

const USAGE: &str = "\
usage:
  siphon-pbx [--config <file>]     run the server
  siphon-pbx init-secrets <dir>    create the compose stack's secrets in <dir> if they are missing
  siphon-pbx --version

The configuration file is optional (YAML); SIPHON_PBX_CONFIG names one too. Environment variables
override it: SIPHON_PBX_LISTEN, SIPHON_PBX_PUBLIC_URL, SIPHON_PBX_DATABASE_URL,
SIPHON_PBX_DATABASE_PASSWORD_FILE, and for live calls SIPHON_PBX_CONTROL_URL,
SIPHON_PBX_CONTROL_APP and SIPHON_PBX_CONTROL_TOKEN_FILE. Logging follows RUST_LOG (default: info).";

enum Command {
    Serve { config: Option<PathBuf> },
    InitSecrets { directory: PathBuf },
    Version,
    Help,
}

fn parse(arguments: &[String]) -> Result<Command, String> {
    match arguments {
        [] => Ok(Command::Serve { config: None }),
        [flag, path] if flag == "--config" => Ok(Command::Serve {
            config: Some(PathBuf::from(path)),
        }),
        [command, directory] if command == "init-secrets" => Ok(Command::InitSecrets {
            directory: PathBuf::from(directory),
        }),
        [flag] if flag == "--version" || flag == "-V" => Ok(Command::Version),
        [flag] if flag == "--help" || flag == "-h" => Ok(Command::Help),
        _ => Err(format!("unrecognised arguments: {}", arguments.join(" "))),
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&arguments) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Version => {
            println!("siphon-pbx {RELEASE}");
            ExitCode::SUCCESS
        }
        Command::Help => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Command::InitSecrets { directory } => match secrets::init(&directory) {
            Ok(created) => {
                for name in created {
                    println!("created {}", directory.join(name).display());
                }
                ExitCode::SUCCESS
            }
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        },
        Command::Serve { config } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
                )
                .init();
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::error!(%error, "cannot start the async runtime");
                    return ExitCode::FAILURE;
                }
            };
            match runtime.block_on(serve(config)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    tracing::error!("{message}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

async fn serve(config_file: Option<PathBuf>) -> Result<(), String> {
    let config_file =
        config_file.or_else(|| std::env::var_os("SIPHON_PBX_CONFIG").map(PathBuf::from));
    let config = Config::load(config_file.as_deref(), |name| std::env::var(name).ok())
        .map_err(|error| error.to_string())?;
    tracing::info!(release = RELEASE, listen = %config.listen, "siphon-pbx starting");
    // Read the control plane token before anything starts, so a missing or empty token file stops
    // the process with a clear error instead of surfacing at the first call.
    let control = match &config.control {
        Some(control) => Some(Settings {
            url: control.url.clone(),
            app: control.app.clone(),
            token: control.token().map_err(|error| error.to_string())?,
        }),
        None => None,
    };

    let database = Database::new(&config.database).map_err(|error| error.to_string())?;
    database
        .wait_until_reachable(DATABASE_ATTEMPTS)
        .await
        .map_err(|error| format!("cannot reach the database: {error}"))?;
    migrate_when_safe(&database).await?;

    let registration = instances::register(&database, RELEASE, latest_version())
        .await
        .map_err(|error| format!("cannot register this instance: {error}"))?;
    let heartbeat = tokio::spawn(beat(database.clone(), registration.clone()));

    let setup_gate = if setup::is_complete(&database)
        .await
        .map_err(|error| error.to_string())?
    {
        SetupGate::closed()
    } else {
        let code = password::random_hex(8).map_err(|error| error.to_string())?;
        tracing::warn!(
            "setup has not been done yet. Open {}/setup?code={code} to set up this PBX; the code works once",
            config.base_url()
        );
        SetupGate::open(code)
    };
    if !siphon_pbx_api::ui_is_built() {
        tracing::warn!(
            "this binary was built without the web UI (web/dist was missing); the API works, the UI paths explain how to build it"
        );
    }

    let live_calls = Arc::new(LiveCalls::default());
    let (stop_live_calls, live_calls_stopping) = watch::channel(false);
    let supervising = match control {
        Some(settings) => {
            tracing::info!(url = %settings.url, app = %settings.app, "taking calls from siphon-sip's control plane");
            let services = Services {
                resolver: Arc::new(DatabaseResolver::new(database.clone())),
                history: Arc::new(DatabaseHistory::new(database.clone())),
                clock: Arc::new(SystemClock),
            };
            Some(tokio::spawn(supervisor::supervise(
                settings,
                services,
                Arc::clone(&live_calls),
                live_calls_stopping,
            )))
        }
        None => {
            tracing::info!("no control plane is configured, so this process takes no live calls");
            None
        }
    };

    let state = AppState {
        database: database.clone(),
        setup: Arc::new(setup_gate),
        secure_cookies: config.secure_cookies(),
        release: RELEASE,
        metrics: Arc::new(Metrics::default()),
        live_calls,
    };
    let metrics = match config.metrics_listen {
        Some(address) => Some(serve_metrics(address, state.clone()).await?),
        None => None,
    };
    let collecting = match config.hep_listen {
        Some(address) => {
            capture::collect(
                database.clone(),
                address,
                config.hep_key.clone(),
                config.capture_retention_days,
                Arc::clone(&state.metrics),
            )
            .await?
        }
        None => Vec::new(),
    };
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .map_err(|error| format!("cannot listen on {}: {error}", config.listen))?;
    tracing::info!("listening on {}", config.listen);
    let served = axum::serve(listener, siphon_pbx_api::router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| format!("the HTTP server failed: {error}"));

    // Calls first: they get a moment to finish while the database is still there to record them.
    let _ = stop_live_calls.send(true);
    if let Some(supervising) = supervising
        && let Err(error) = supervising.await
    {
        tracing::error!(%error, "the live call supervisor ended abnormally");
    }
    for task in collecting {
        task.abort();
    }
    if let Some(metrics) = metrics {
        metrics.abort();
    }
    heartbeat.abort();
    if let Err(error) = instances::deregister(&database, &registration).await {
        tracing::warn!(%error, "could not remove this instance from the registry");
    }
    tracing::info!("siphon-pbx stopped");
    served
}

/// Serve Prometheus metrics and the health check on their own address.
async fn serve_metrics(
    address: std::net::SocketAddr,
    state: AppState,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen for metrics on {address}: {error}"))?;
    tracing::info!("metrics on {address}/metrics");
    Ok(tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, siphon_pbx_api::metrics_router(state)).await {
            tracing::error!(%error, "the metrics server failed");
        }
    }))
}

/// Apply migrations. When an older release still running next to this one would break under a
/// migration, wait for it to finish rather than breaking it.
async fn migrate_when_safe(database: &Database) -> Result<(), String> {
    loop {
        let mut connection = database
            .get()
            .await
            .map_err(|error| format!("cannot reach the database: {error}"))?;
        match migrate(&mut connection, MIGRATIONS).await {
            Ok(report) => {
                tracing::info!(
                    schema = report.schema_version,
                    applied = ?report.applied,
                    "database schema is current"
                );
                return Ok(());
            }
            Err(error @ MigrationError::OlderInstancesRunning { .. }) => {
                tracing::warn!("{error}; checking again in {} s", MIGRATION_RETRY.as_secs());
                drop(connection);
                tokio::time::sleep(MIGRATION_RETRY).await;
            }
            Err(error) => return Err(format!("cannot migrate the database: {error}")),
        }
    }
}

async fn beat(database: Database, registration: instances::Registration) {
    loop {
        tokio::time::sleep(instances::HEARTBEAT_EVERY).await;
        if let Err(error) =
            instances::heartbeat(&database, &registration, RELEASE, latest_version()).await
        {
            tracing::warn!(%error, "could not refresh this instance's registration");
        }
    }
}

async fn shutdown_signal() {
    let interrupt = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn arguments_select_the_command() {
        assert!(matches!(parse(&[]), Ok(Command::Serve { config: None })));
        assert!(matches!(
            parse(&arguments(&["--config", "/etc/siphon-pbx.yaml"])),
            Ok(Command::Serve { config: Some(_) })
        ));
        assert!(matches!(
            parse(&arguments(&["init-secrets", "/secrets"])),
            Ok(Command::InitSecrets { .. })
        ));
        assert!(matches!(
            parse(&arguments(&["--version"])),
            Ok(Command::Version)
        ));
        assert!(parse(&arguments(&["--config"])).is_err());
        assert!(parse(&arguments(&["serve", "now"])).is_err());
    }
}
