use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use sketch_api::{build_router, AppState};
use sketch_broker::{InMemoryBroker, RabbitMqBroker};
use sketch_ports::MessageBroker;
use sketch_storage_pg::PgStateStore;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

async fn shutdown_signal(cancel: CancellationToken) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                warn!("received SIGINT; initiating graceful shutdown");
            }
            () = async {
                if let Some(ref mut stream) = sigterm {
                    stream.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                warn!("received SIGTERM; initiating graceful shutdown");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        warn!("received SIGINT; initiating graceful shutdown");
    }
    cancel.cancel();
}

async fn run_server() -> Result<(), Box<dyn std::error::Error>> {
    let _ = dotenvy::dotenv();
    init_tracing();

    let database_url = env::var("DATABASE_URL")
        .map_err(|_| "missing required environment variable DATABASE_URL")?;
    let workspaces_dir =
        PathBuf::from(env::var("WORKSPACES_DIR").unwrap_or_else(|_| "./workspaces".to_owned()));
    let host_workspaces_dir = env::var("HOST_WORKSPACES_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let allow_absolute_paths = env::var("ALLOW_ABSOLUTE_WORKSPACE_PATHS")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or(false);
    let bind_addr: SocketAddr = env::var("API_BIND_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".to_owned())
        .parse()?;
    let use_mock_llm = env::var("USE_MOCK_LLM")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or(false);

    tokio::fs::create_dir_all(&workspaces_dir).await?;
    let pg_store = PgStateStore::connect(&database_url).await?;
    info!("connected to PostgreSQL and applied migrations");

    let broker: Arc<dyn MessageBroker> = match env::var("RABBITMQ_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        Some(amqp_url) => match RabbitMqBroker::connect(&amqp_url).await {
            Ok(rb) => Arc::new(rb),
            Err(err) => {
                warn!(error = %err, "RabbitMQ unavailable; falling back to in-memory broker");
                Arc::new(InMemoryBroker::new())
            }
        },
        None => {
            info!("RABBITMQ_URL not set; using in-memory message broker");
            Arc::new(InMemoryBroker::new())
        }
    };

    let shutdown = CancellationToken::new();
    let app_state = AppState::new(
        Arc::new(pg_store),
        workspaces_dir.clone(),
        shutdown.clone(),
        use_mock_llm,
    )
    .with_broker(broker)
    .with_host_workspaces_dir(host_workspaces_dir)
    .with_allow_absolute_paths(allow_absolute_paths);
    let app = build_router(app_state);

    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    info!(
        addr = %bind_addr,
        workspaces_dir = %workspaces_dir.display(),
        use_mock_llm,
        "sketch-api listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(shutdown))
        .await?;

    info!("sketch-api stopped cleanly");
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run_server().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!(error = %err, "sketch-api failed");
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}
