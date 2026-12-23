mod sink;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use sketch_domain::{BudgetConfig, DomainError, RunId};
use sketch_engine::WorkflowEngine;
use sketch_llm::{LlmConfig, MockLlmClient, OpenAiClient, ResilientLlmClient, RetryPolicy};
use sketch_ports::{LlmClient, StateStore};
use sketch_storage::SqliteStateStore;
use sketch_tools::{SandboxConfig, SandboxGuard, ToolManagementAgent, ToolRegistry};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::sink::TerminalEventSink;

const DEFAULT_DB_NAME: &str = "sketch-agent.db";

#[derive(Debug, Parser)]
#[command(
    name = "sketch-agent",
    about = "Production-grade Rust Sketch-to-Execution multi-agent system"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start a new Sketch-to-Execution workflow run from a sketch image.
    Run {
        /// Path to the input PNG or JPEG sketch image.
        #[arg(long)]
        image: PathBuf,

        /// Sandboxed output workspace directory for generated files and checks.
        #[arg(long)]
        output_dir: PathBuf,

        /// Optional path to the SQLite checkpoint database.
        #[arg(long)]
        db: Option<PathBuf>,

        /// Maximum number of concurrent worker tasks.
        #[arg(long, default_value_t = 4)]
        max_concurrency: usize,

        /// Maximum verification retry loops.
        #[arg(long, default_value_t = 3)]
        max_retries: u32,

        /// Maximum total LLM tokens allowed for the run.
        #[arg(long, default_value_t = 200_000)]
        max_tokens: u64,

        /// Optional target tech stack or implementation instructions enforced on Requirements and Planner.
        #[arg(long, alias = "stack")]
        instructions: Option<String>,

        /// Run offline with deterministic MockLlmClient instead of HTTP API.
        #[arg(long, default_value_t = false)]
        mock: bool,
    },

    /// Resume a previously interrupted, cancelled, or failed run from SQLite checkpoint.
    Resume {
        /// UUID v7 RunId to resume.
        #[arg(long)]
        run_id: String,

        /// Optional workspace directory override (used to locate default DB path).
        #[arg(long, default_value = ".")]
        output_dir: PathBuf,

        /// Optional path to the SQLite checkpoint database.
        #[arg(long)]
        db: Option<PathBuf>,

        /// Run offline with deterministic MockLlmClient instead of HTTP API.
        #[arg(long, default_value_t = false)]
        mock: bool,
    },

    /// Inspect persisted status, task checkpoints, and audit summary for a run.
    Status {
        /// UUID v7 RunId to inspect.
        #[arg(long)]
        run_id: String,

        /// Optional workspace directory (used to locate default DB path).
        #[arg(long, default_value = ".")]
        output_dir: PathBuf,

        /// Optional path to the SQLite checkpoint database.
        #[arg(long)]
        db: Option<PathBuf>,
    },
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

fn resolve_db_path(explicit: Option<&Path>, output_dir: &Path) -> PathBuf {
    explicit.map_or_else(|| output_dir.join(DEFAULT_DB_NAME), Path::to_path_buf)
}

fn build_llm_client(mock: bool) -> Result<(Arc<dyn LlmClient>, usize), DomainError> {
    if mock {
        info!("using deterministic MockLlmClient");
        let client: Arc<dyn LlmClient> = Arc::new(MockLlmClient::new());
        let resilient = ResilientLlmClient::new(client, RetryPolicy::default());
        return Ok((Arc::new(resilient), 2));
    }

    let config = LlmConfig::from_env()?;
    let max_repairs = config.max_schema_repairs;
    let policy = config.retry_policy();
    let openai: Arc<dyn LlmClient> = Arc::new(OpenAiClient::new(config)?);
    let resilient = ResilientLlmClient::new(openai, policy);
    Ok((Arc::new(resilient), max_repairs))
}

fn spawn_signal_handler(cancel: CancellationToken) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    warn!("received SIGINT; triggering graceful shutdown");
                    cancel.cancel();
                }
                () = async {
                    if let Some(ref mut stream) = sigterm {
                        stream.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    warn!("received SIGTERM; triggering graceful shutdown");
                    cancel.cancel();
                }
            }
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                warn!("received SIGINT; triggering graceful shutdown");
                cancel.cancel();
            }
        }
    });
}

async fn run_cli() -> Result<(), DomainError> {
    let _ = dotenvy::dotenv();
    init_tracing();

    let cli = Cli::parse();
    let cancel = CancellationToken::new();
    spawn_signal_handler(cancel.clone());

    match cli.command {
        Commands::Run {
            image,
            output_dir,
            db,
            max_concurrency,
            max_retries,
            max_tokens,
            instructions,
            mock,
        } => {
            let db_path = resolve_db_path(db.as_deref(), &output_dir);
            let store = Arc::new(SqliteStateStore::connect(&db_path).await?);
            let sink = Arc::new(TerminalEventSink);

            let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(output_dir.clone()))?);
            let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
            let tool_shutdown = cancel.child_token();
            let (tool_handle, tool_task) = ToolManagementAgent::spawn(
                registry,
                store.clone(),
                sink.clone(),
                64,
                max_concurrency.max(1),
                tool_shutdown.clone(),
            );

            let (llm, max_repairs) = build_llm_client(mock)?;
            let engine = WorkflowEngine::new(
                llm,
                Arc::new(tool_handle),
                store,
                sink,
            )
            .with_max_schema_repairs(max_repairs);

            let budget = BudgetConfig {
                max_total_tokens: max_tokens,
                max_retries,
                max_concurrency: max_concurrency.max(1),
                ..BudgetConfig::default()
            };

            let result = engine
                .start_run_with_instructions(
                    &image,
                    &output_dir,
                    budget,
                    instructions,
                    cancel.clone(),
                )
                .await;

            tool_shutdown.cancel();
            let _ = tool_task.await;

            let state = result?;
            println!(
                "Run completed: id={} stage={} tokens={} retries={} db={}",
                state.run_id,
                state.stage,
                state.token_usage.total_tokens,
                state.retry_count,
                db_path.display()
            );
            Ok(())
        }
        Commands::Resume {
            run_id,
            output_dir,
            db,
            mock,
        } => {
            let parsed_id = RunId::from_str(&run_id)?;
            let db_path = resolve_db_path(db.as_deref(), &output_dir);
            let store = Arc::new(SqliteStateStore::connect(&db_path).await?);
            let existing = store
                .load_run(parsed_id)
                .await?
                .ok_or_else(|| DomainError::NotFound {
                    entity: "run".to_owned(),
                    id: run_id.clone(),
                })?;

            let workspace = PathBuf::from(&existing.workspace_dir);
            let sink = Arc::new(TerminalEventSink);
            let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace))?);
            let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
            let tool_shutdown = cancel.child_token();
            let (tool_handle, tool_task) = ToolManagementAgent::spawn(
                registry,
                store.clone(),
                sink.clone(),
                64,
                existing.budget.max_concurrency.max(1),
                tool_shutdown.clone(),
            );

            let (llm, max_repairs) = build_llm_client(mock)?;
            let engine = WorkflowEngine::new(
                llm,
                Arc::new(tool_handle),
                store,
                sink,
            )
            .with_max_schema_repairs(max_repairs);

            let result = engine.resume_run(parsed_id, cancel.clone()).await;

            tool_shutdown.cancel();
            let _ = tool_task.await;

            let state = result?;
            println!(
                "Run resumed & finished: id={} stage={} tokens={} retries={}",
                state.run_id,
                state.stage,
                state.token_usage.total_tokens,
                state.retry_count
            );
            Ok(())
        }
        Commands::Status {
            run_id,
            output_dir,
            db,
        } => {
            let parsed_id = RunId::from_str(&run_id)?;
            let db_path = resolve_db_path(db.as_deref(), &output_dir);
            let store = SqliteStateStore::connect(&db_path).await?;
            let state = store
                .load_run(parsed_id)
                .await?
                .ok_or_else(|| DomainError::NotFound {
                    entity: "run".to_owned(),
                    id: run_id,
                })?;
            let audits = store.load_tool_audits(parsed_id).await?;
            let artifacts = store.load_artifacts(parsed_id).await?;

            let summary = serde_json::json!({
                "run_id": state.run_id,
                "stage": state.stage,
                "workspace_dir": state.workspace_dir,
                "instructions": state.instructions,
                "token_usage": state.token_usage,
                "retry_count": state.retry_count,
                "error_message": state.error_message,
                "tasks": state.tasks,
                "artifacts_count": artifacts.len(),
                "tool_audit_count": audits.len(),
                "created_at": state.created_at,
                "updated_at": state.updated_at,
            });

            let rendered = serde_json::to_string_pretty(&summary).map_err(|err| {
                DomainError::ValidationError {
                    message: format!("failed to format status output: {err}"),
                }
            })?;
            println!("{rendered}");
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run_cli().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(DomainError::Cancelled) => {
            eprintln!("Workflow cancelled cleanly; checkpoint saved for --resume.");
            ExitCode::from(130)
        }
        Err(err) => {
            error!(error = %err, "sketch-agent failed");
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}
