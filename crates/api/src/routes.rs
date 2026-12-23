use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::stream::{self, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sketch_broker::InMemoryBroker;
use sketch_domain::{
    validate_image_bytes, BudgetConfig, DomainError, ImageFormat, RunId, WorkerProfile,
};
use sketch_engine::WorkflowEngine;
use sketch_llm::{LlmConfig, MockLlmClient, OpenAiClient, ResilientLlmClient, RetryPolicy};
use sketch_ports::{LlmClient, MessageBroker, StateStore};
use sketch_tools::{SandboxConfig, SandboxGuard, ToolManagementAgent, ToolRegistry};
use tokio::sync::RwLock;
use tokio_stream::wrappers::BroadcastStream;
use tokio_util::sync::CancellationToken;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::events::{ApiStateBackend, BroadcastEventSink, EventHub};

const MAX_UPLOAD_BYTES: usize = 16 * 1024 * 1024;
const SKIP_DIRS: [&str; 5] = ["target", "node_modules", ".git", "__pycache__", ".sketch-agent"];

/// Shared application state injected into Axum handlers.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn ApiStateBackend>,
    pub broker: Arc<dyn MessageBroker>,
    pub workspaces_dir: PathBuf,
    pub host_workspaces_dir: Option<String>,
    pub allow_absolute_paths: bool,
    pub event_hub: Arc<EventHub>,
    pub active_runs: Arc<RwLock<HashMap<RunId, CancellationToken>>>,
    pub shutdown: CancellationToken,
    pub use_mock_llm: bool,
}

impl AppState {
    #[must_use]
    pub fn new(
        store: Arc<dyn ApiStateBackend>,
        workspaces_dir: PathBuf,
        shutdown: CancellationToken,
        use_mock_llm: bool,
    ) -> Self {
        Self {
            store,
            broker: Arc::new(InMemoryBroker::new()),
            workspaces_dir,
            host_workspaces_dir: None,
            allow_absolute_paths: false,
            event_hub: Arc::new(EventHub::new()),
            active_runs: Arc::new(RwLock::new(HashMap::new())),
            shutdown,
            use_mock_llm,
        }
    }

    /// Replaces the default in-memory broker with a custom `MessageBroker` (e.g. RabbitMQ).
    #[must_use]
    pub fn with_broker(mut self, broker: Arc<dyn MessageBroker>) -> Self {
        self.broker = broker;
        self
    }

    /// Sets the host-side directory label shown in the workspace picker UI.
    #[must_use]
    pub fn with_host_workspaces_dir(mut self, host_dir: Option<String>) -> Self {
        self.host_workspaces_dir = host_dir;
        self
    }

    /// Enables or disables selecting arbitrary absolute paths outside `workspaces_dir`.
    #[must_use]
    pub const fn with_allow_absolute_paths(mut self, allow: bool) -> Self {
        self.allow_absolute_paths = allow;
        self
    }
}

/// Constructs the Axum router with all REST and SSE routes, CORS, and body limits.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/usage", get(get_usage_analytics_handler))
        .route("/api/workspaces", get(browse_workspaces_handler))
        .route("/api/workspaces/mkdir", post(create_workspace_dir_handler))
        .route("/api/runs", post(create_run_handler).get(list_runs_handler))
        .route("/api/runs/:id", get(get_run_handler))
        .route("/api/runs/:id/events", get(run_events_handler))
        .route("/api/runs/:id/messages", get(run_messages_handler))
        .route("/api/runs/:id/usage", get(run_usage_handler))
        .route("/api/runs/:id/resume", post(resume_run_handler))
        .route("/api/runs/:id/files", get(list_files_handler))
        .route("/api/runs/:id/files/*path", get(read_file_handler))
        .route(
            "/api/workers",
            get(list_workers_handler).post(create_worker_handler),
        )
        .route(
            "/api/workers/:id",
            put(update_worker_handler).delete(delete_worker_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }

    fn forbidden(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: msg.into(),
        }
    }

    fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }

    fn conflict(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: msg.into(),
        }
    }

    fn internal(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: msg.into(),
        }
    }

    fn service_unavailable(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: msg.into(),
        }
    }
}

impl From<DomainError> for ApiError {
    fn from(err: DomainError) -> Self {
        match err {
            DomainError::InvalidImage { .. }
            | DomainError::ImageTooLarge { .. }
            | DomainError::ValidationError { .. } => Self::bad_request(err.to_string()),
            DomainError::SandboxViolation { .. } => Self::forbidden(err.to_string()),
            DomainError::NotFound { .. } => Self::not_found(err.to_string()),
            other => Self::internal(other.to_string()),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

fn parse_run_id(raw: &str) -> Result<RunId, ApiError> {
    RunId::from_str(raw).map_err(|_| ApiError::bad_request(format!("invalid run_id '{raw}'")))
}

fn build_llm_client(use_mock: bool) -> Result<(Arc<dyn LlmClient>, usize), DomainError> {
    if use_mock {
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

async fn health_handler(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    state
        .store
        .health_check()
        .await
        .map_err(|err| ApiError::service_unavailable(err.to_string()))?;
    let broker_healthy = state.broker.health_check().await.is_ok();
    Ok((
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "broker": state.broker.backend_name(),
            "broker_healthy": broker_healthy
        })),
    ))
}

async fn get_usage_analytics_handler(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ApiError> {
    let analytics = state.store.load_usage_analytics().await?;
    Ok(Json(analytics))
}

async fn run_messages_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let run_id = parse_run_id(&id)?;
    let _exists = state
        .store
        .load_run(run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("run '{run_id}' not found")))?;
    let messages = state.store.load_agent_messages(run_id).await?;
    Ok(Json(messages))
}

async fn run_usage_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let run_id = parse_run_id(&id)?;
    let _exists = state
        .store
        .load_run(run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("run '{run_id}' not found")))?;
    let records = state.store.load_usage_records(run_id).await?;
    Ok(Json(records))
}

fn resolve_workspace_path(
    root: &Path,
    raw: &str,
    allow_absolute: bool,
) -> Result<(PathBuf, String), ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ApiError::forbidden("invalid workspace directory path"));
    }

    let candidate = Path::new(trimmed);
    if candidate.is_absolute() {
        if candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(ApiError::forbidden(
                "workspace path must not contain '..' segments",
            ));
        }

        if let Ok(canonical_root) = root.canonicalize() {
            if candidate.starts_with(&canonical_root) || candidate.starts_with(root) {
                let rel = candidate
                    .strip_prefix(&canonical_root)
                    .or_else(|_| candidate.strip_prefix(root))
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                return Ok((candidate.to_path_buf(), rel));
            }
        }

        if allow_absolute {
            return Ok((candidate.to_path_buf(), trimmed.to_owned()));
        }

        return Err(ApiError::forbidden(
            "absolute paths outside the configured workspace root are disabled; pick a folder inside the root or set ALLOW_ABSOLUTE_WORKSPACE_PATHS=true",
        ));
    }

    let mut clean_rel = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => clean_rel.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(ApiError::forbidden(
                    "workspace path traversal ('..') is forbidden",
                ));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ApiError::forbidden("invalid workspace path component"));
            }
        }
    }

    let full = root.join(&clean_rel);
    let display = clean_rel.to_string_lossy().replace('\\', "/");
    Ok((full, display))
}

#[derive(Debug, Deserialize)]
struct BrowseQuery {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Serialize)]
struct WorkspaceDirEntry {
    name: String,
    path: String,
    file_count: usize,
}

#[derive(Debug, Deserialize)]
struct MkdirRequest {
    path: String,
}

async fn count_immediate_entries(dir: &Path) -> usize {
    let Ok(mut reader) = tokio::fs::read_dir(dir).await else {
        return 0;
    };
    let mut count = 0usize;
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || SKIP_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        count += 1;
    }
    count
}

async fn browse_workspaces_handler(
    State(state): State<AppState>,
    Query(query): Query<BrowseQuery>,
) -> Result<impl IntoResponse, ApiError> {
    tokio::fs::create_dir_all(&state.workspaces_dir)
        .await
        .map_err(|err| ApiError::internal(format!("failed to ensure workspace root: {err}")))?;

    let (target, current_path) = match query.path.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        Some(raw) => resolve_workspace_path(&state.workspaces_dir, raw, state.allow_absolute_paths)?,
        None => (state.workspaces_dir.clone(), String::new()),
    };

    if !target.exists() {
        return Err(ApiError::not_found(format!(
            "directory '{}' does not exist",
            target.display()
        )));
    }
    if !state.allow_absolute_paths {
        let canonical_root = state
            .workspaces_dir
            .canonicalize()
            .map_err(|err| ApiError::internal(format!("failed to canonicalize root: {err}")))?;
        let canonical_target = target
            .canonicalize()
            .map_err(|err| ApiError::internal(format!("failed to canonicalize path: {err}")))?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(ApiError::forbidden("path escapes workspace root"));
        }
    }

    let mut entries = Vec::new();
    let mut reader = tokio::fs::read_dir(&target)
        .await
        .map_err(|err| ApiError::internal(format!("failed to read directory: {err}")))?;
    while let Some(entry) = reader
        .next_entry()
        .await
        .map_err(|err| ApiError::internal(format!("failed to iterate directory: {err}")))?
    {
        let Ok(file_type) = entry.file_type().await else {
            continue;
        };
        if !file_type.is_dir() || file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let rel = if current_path.is_empty() {
            name.clone()
        } else {
            format!("{current_path}/{name}")
        };
        let file_count = count_immediate_entries(&entry.path()).await;
        entries.push(WorkspaceDirEntry {
            name,
            path: rel,
            file_count,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(Json(json!({
        "root": state.workspaces_dir.to_string_lossy(),
        "host_root": state.host_workspaces_dir,
        "current_path": current_path,
        "full_path": target.to_string_lossy(),
        "allow_absolute": state.allow_absolute_paths,
        "entries": entries
    })))
}

async fn create_workspace_dir_handler(
    State(state): State<AppState>,
    Json(payload): Json<MkdirRequest>,
) -> Result<impl IntoResponse, ApiError> {
    tokio::fs::create_dir_all(&state.workspaces_dir)
        .await
        .map_err(|err| ApiError::internal(format!("failed to ensure workspace root: {err}")))?;

    let (target, display_path) =
        resolve_workspace_path(&state.workspaces_dir, &payload.path, state.allow_absolute_paths)?;
    tokio::fs::create_dir_all(&target)
        .await
        .map_err(|err| ApiError::internal(format!("failed to create directory: {err}")))?;

    if !state.allow_absolute_paths {
        let canonical_root = state
            .workspaces_dir
            .canonicalize()
            .map_err(|err| ApiError::internal(format!("failed to canonicalize root: {err}")))?;
        let canonical_target = target
            .canonicalize()
            .map_err(|err| ApiError::internal(format!("failed to canonicalize path: {err}")))?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(ApiError::forbidden("path escapes workspace root"));
        }
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "path": display_path,
            "full_path": target.to_string_lossy()
        })),
    ))
}

async fn create_run_handler(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    let mut image_bytes: Option<Vec<u8>> = None;
    let mut instructions: Option<String> = None;
    let mut requested_workspace_dir: Option<String> = None;
    let mut worker_ids: Vec<Uuid> = Vec::new();
    let mut max_concurrency: usize = 4;
    let mut max_retries: u32 = 3;
    let mut token_budget: u64 = 200_000;
    let mut use_mock = state.use_mock_llm;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|err| ApiError::bad_request(format!("invalid multipart payload: {err}")))?
    {
        let Some(name) = field.name().map(str::to_owned) else {
            continue;
        };

        match name.as_str() {
            "image" => {
                let bytes = field.bytes().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read image upload: {err}"))
                })?;
                image_bytes = Some(bytes.to_vec());
            }
            "instructions" | "stack" => {
                let text = field.text().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read instructions field: {err}"))
                })?;
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    instructions = Some(trimmed.to_owned());
                }
            }
            "workspace_dir" | "output_dir" | "project_dir" => {
                let text = field.text().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read workspace_dir field: {err}"))
                })?;
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    requested_workspace_dir = Some(trimmed.to_owned());
                }
            }
            "worker_ids" => {
                let text = field.text().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read worker_ids field: {err}"))
                })?;
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    worker_ids = serde_json::from_str::<Vec<Uuid>>(trimmed).map_err(|err| {
                        ApiError::bad_request(format!("invalid worker_ids JSON array: {err}"))
                    })?;
                }
            }
            "max_concurrency" => {
                let text = field.text().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read max_concurrency: {err}"))
                })?;
                if let Ok(parsed) = text.trim().parse::<usize>() {
                    max_concurrency = parsed.clamp(1, 32);
                }
            }
            "max_retries" => {
                let text = field.text().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read max_retries: {err}"))
                })?;
                if let Ok(parsed) = text.trim().parse::<u32>() {
                    max_retries = parsed.min(20);
                }
            }
            "token_budget" | "max_tokens" => {
                let text = field.text().await.map_err(|err| {
                    ApiError::bad_request(format!("failed to read token_budget: {err}"))
                })?;
                if let Ok(parsed) = text.trim().parse::<u64>() {
                    if parsed > 0 {
                        token_budget = parsed;
                    }
                }
            }
            "mock" => {
                let text = field.text().await.unwrap_or_default();
                let lowered = text.trim().to_ascii_lowercase();
                if matches!(lowered.as_str(), "true" | "1" | "yes") {
                    use_mock = true;
                }
            }
            _ => {}
        }
    }

    let bytes = image_bytes.ok_or_else(|| ApiError::bad_request("missing required 'image' file"))?;
    let budget = BudgetConfig {
        max_total_tokens: token_budget,
        max_retries,
        max_concurrency,
        ..BudgetConfig::default()
    };
    let format = validate_image_bytes(&bytes, budget.max_image_bytes)?;
    let ext = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
    };

    let run_id = RunId::new();
    tokio::fs::create_dir_all(&state.workspaces_dir)
        .await
        .map_err(|err| ApiError::internal(format!("failed to ensure workspace root: {err}")))?;

    let workspace_dir = match requested_workspace_dir.as_deref() {
        Some(raw) => {
            let (resolved, _) =
                resolve_workspace_path(&state.workspaces_dir, raw, state.allow_absolute_paths)?;
            resolved
        }
        None => state.workspaces_dir.join(run_id.to_string()),
    };
    tokio::fs::create_dir_all(&workspace_dir)
        .await
        .map_err(|err| {
            ApiError::internal(format!(
                "failed to create run workspace '{}': {err}",
                workspace_dir.display()
            ))
        })?;

    if !state.allow_absolute_paths {
        let canonical_root = state
            .workspaces_dir
            .canonicalize()
            .map_err(|err| ApiError::internal(format!("failed to canonicalize root: {err}")))?;
        let canonical_target = workspace_dir
            .canonicalize()
            .map_err(|err| ApiError::internal(format!("failed to canonicalize path: {err}")))?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(ApiError::forbidden("workspace path escapes workspace root"));
        }
    }

    let meta_dir = workspace_dir.join(".sketch-agent");
    tokio::fs::create_dir_all(&meta_dir)
        .await
        .map_err(|err| ApiError::internal(format!("failed to create metadata directory: {err}")))?;
    let image_path = meta_dir.join(format!("sketch.{ext}"));
    tokio::fs::write(&image_path, &bytes)
        .await
        .map_err(|err| ApiError::internal(format!("failed to save sketch image: {err}")))?;

    let (llm, max_repairs) = build_llm_client(use_mock)?;
    let sink = Arc::new(BroadcastEventSink::new(
        run_id,
        Arc::clone(&state.event_hub),
        Arc::clone(&state.store),
    ));
    let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let run_cancel = state.shutdown.child_token();
    let tool_shutdown = run_cancel.child_token();
    let store_dyn: Arc<dyn StateStore> = Arc::clone(&state.store).as_state_store();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        Arc::clone(&store_dyn),
        sink.clone(),
        64,
        max_concurrency,
        tool_shutdown.clone(),
    );

    let engine = WorkflowEngine::new(llm, Arc::new(tool_handle), store_dyn, sink)
        .with_broker(Arc::clone(&state.broker))
        .with_max_schema_repairs(max_repairs);

    let worker_profiles = if worker_ids.is_empty() {
        Vec::new()
    } else {
        state
            .store
            .get_worker_profiles_by_ids(&worker_ids)
            .await?
    };

    let ingested = engine
        .ingest_run_with_profiles(
            run_id,
            &image_path,
            &workspace_dir,
            budget,
            instructions,
            worker_profiles,
        )
        .await?;

    state
        .active_runs
        .write()
        .await
        .insert(run_id, run_cancel.clone());

    let active_runs = Arc::clone(&state.active_runs);
    tokio::spawn(async move {
        let outcome = engine.run_ingested(ingested, run_cancel).await;
        tool_shutdown.cancel();
        let _ = tool_task.await;
        active_runs.write().await.remove(&run_id);

        match outcome {
            Ok(final_state) => {
                info!(run_id = %run_id, stage = %final_state.stage, "background run finished");
            }
            Err(DomainError::Cancelled) => {
                warn!(run_id = %run_id, "background run cancelled cleanly");
            }
            Err(err) => {
                error!(run_id = %run_id, error = %err, "background run failed");
            }
        }
    });

    Ok((StatusCode::CREATED, Json(json!({ "run_id": run_id }))))
}

async fn list_runs_handler(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let runs = state.store.list_runs().await?;
    Ok(Json(runs))
}

async fn get_run_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let run_id = parse_run_id(&id)?;
    let run = state
        .store
        .load_run(run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("run '{run_id}' not found")))?;
    Ok(Json(run))
}

async fn run_events_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let run_id = parse_run_id(&id)?;
    let _exists = state
        .store
        .load_run(run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("run '{run_id}' not found")))?;

    // Subscribe BEFORE loading history to avoid missing events emitted between calls.
    let rx = state.event_hub.subscribe(run_id).await;
    let history = state.store.load_run_events(run_id).await.unwrap_or_default();

    let history_stream = stream::iter(history).filter_map(|event| async move {
        let json = serde_json::to_string(&event).ok()?;
        Some(Ok(Event::default().data(json)))
    });

    let live_stream = BroadcastStream::new(rx).filter_map(|item| async move {
        match item {
            Ok(event) => {
                let json = serde_json::to_string(&event).ok()?;
                Some(Ok(Event::default().data(json)))
            }
            Err(_) => None,
        }
    });

    let combined = history_stream.chain(live_stream);
    Ok(Sse::new(combined).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn resume_run_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let run_id = parse_run_id(&id)?;
    let existing = state
        .store
        .load_run(run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("run '{run_id}' not found")))?;

    if state.active_runs.read().await.contains_key(&run_id) {
        return Err(ApiError::conflict(format!(
            "run '{run_id}' is already executing"
        )));
    }

    let workspace_dir = PathBuf::from(&existing.workspace_dir);
    let (llm, max_repairs) = build_llm_client(state.use_mock_llm)?;
    let sink = Arc::new(BroadcastEventSink::new(
        run_id,
        Arc::clone(&state.event_hub),
        Arc::clone(&state.store),
    ));
    let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir))?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let run_cancel = state.shutdown.child_token();
    let tool_shutdown = run_cancel.child_token();
    let store_dyn: Arc<dyn StateStore> = Arc::clone(&state.store).as_state_store();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        Arc::clone(&store_dyn),
        sink.clone(),
        64,
        existing.budget.max_concurrency.max(1),
        tool_shutdown.clone(),
    );

    let engine = WorkflowEngine::new(llm, Arc::new(tool_handle), store_dyn, sink)
        .with_broker(Arc::clone(&state.broker))
        .with_max_schema_repairs(max_repairs);

    state
        .active_runs
        .write()
        .await
        .insert(run_id, run_cancel.clone());

    let active_runs = Arc::clone(&state.active_runs);
    tokio::spawn(async move {
        let outcome = engine.resume_run(run_id, run_cancel).await;
        tool_shutdown.cancel();
        let _ = tool_task.await;
        active_runs.write().await.remove(&run_id);

        match outcome {
            Ok(final_state) => {
                info!(run_id = %run_id, stage = %final_state.stage, "resumed run finished");
            }
            Err(DomainError::Cancelled) => {
                warn!(run_id = %run_id, "resumed run cancelled cleanly");
            }
            Err(err) => {
                error!(run_id = %run_id, error = %err, "resumed run failed");
            }
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "run_id": run_id, "status": "resuming" })),
    ))
}

#[derive(Debug, Serialize)]
struct WorkspaceFileEntry {
    path: String,
    size: u64,
}

async fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<WorkspaceFileEntry>,
) -> Result<(), DomainError> {
    let mut reader = tokio::fs::read_dir(dir)
        .await
        .map_err(|err| DomainError::ToolError {
            tool: "api_files".to_owned(),
            message: format!("failed to read directory '{}': {err}", dir.display()),
        })?;

    while let Some(entry) = reader
        .next_entry()
        .await
        .map_err(|err| DomainError::ToolError {
            tool: "api_files".to_owned(),
            message: format!("failed to iterate directory '{}': {err}", dir.display()),
        })?
    {
        let file_type = entry
            .file_type()
            .await
            .map_err(|err| DomainError::ToolError {
                tool: "api_files".to_owned(),
                message: format!("failed to stat entry: {err}"),
            })?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        if file_type.is_dir() {
            if SKIP_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            Box::pin(collect_files(root, &path, out)).await?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|err| DomainError::SandboxViolation {
                    reason: format!("failed to compute relative path: {err}"),
                })?
                .to_string_lossy()
                .replace('\\', "/");
            let meta = entry.metadata().await.ok();
            out.push(WorkspaceFileEntry {
                path: rel,
                size: meta.map_or(0, |m| m.len()),
            });
        }
    }

    Ok(())
}

async fn list_files_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let run_id = parse_run_id(&id)?;
    let run = state
        .store
        .load_run(run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("run '{run_id}' not found")))?;

    let workspace_dir = PathBuf::from(&run.workspace_dir);
    if !workspace_dir.exists() {
        return Ok(Json(json!({ "files": [] })));
    }

    let sandbox = SandboxGuard::new(SandboxConfig::new(workspace_dir))?;
    let mut files = Vec::new();
    collect_files(sandbox.workspace_root(), sandbox.workspace_root(), &mut files).await?;
    files.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(Json(json!({ "files": files })))
}

async fn read_file_handler(
    State(state): State<AppState>,
    AxumPath((id, rel_path)): AxumPath<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let run_id = parse_run_id(&id)?;
    let run = state
        .store
        .load_run(run_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("run '{run_id}' not found")))?;

    let workspace_dir = PathBuf::from(&run.workspace_dir);
    let sandbox = SandboxGuard::new(SandboxConfig::new(workspace_dir))?;
    let resolved = sandbox.resolve_existing_path(&rel_path)?;

    let bytes = tokio::fs::read(&resolved).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ApiError::not_found(format!("file '{rel_path}' not found"))
        } else {
            ApiError::internal(format!("failed to read '{rel_path}': {err}"))
        }
    })?;

    let size = bytes.len();
    let content = String::from_utf8_lossy(&bytes).into_owned();
    Ok(Json(json!({
        "path": rel_path,
        "content": content,
        "size": size
    })))
}

#[derive(Debug, Deserialize)]
struct WorkerProfileRequest {
    name: String,
    role_key: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    system_prompt: String,
    #[serde(default)]
    model_override: Option<String>,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default = "default_max_steps")]
    max_steps: usize,
}

const fn default_max_steps() -> usize {
    25
}

fn validate_worker_payload(req: WorkerProfileRequest) -> Result<WorkerProfileRequest, ApiError> {
    let name = req.name.trim().to_owned();
    let role_key = req.role_key.trim().to_owned();
    if name.is_empty() {
        return Err(ApiError::bad_request("worker 'name' must not be empty"));
    }
    if role_key.is_empty() {
        return Err(ApiError::bad_request("worker 'role_key' must not be empty"));
    }
    let model_override = req
        .model_override
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let allowed_tools: Vec<String> = req
        .allowed_tools
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();

    Ok(WorkerProfileRequest {
        name,
        role_key,
        description: req.description.trim().to_owned(),
        system_prompt: req.system_prompt.trim().to_owned(),
        model_override,
        allowed_tools,
        max_steps: req.max_steps.clamp(1, 200),
    })
}

async fn list_workers_handler(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let workers = state.store.list_worker_profiles().await?;
    Ok(Json(workers))
}

async fn create_worker_handler(
    State(state): State<AppState>,
    Json(payload): Json<WorkerProfileRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let valid = validate_worker_payload(payload)?;
    let now = Utc::now();
    let profile = WorkerProfile {
        id: Uuid::now_v7(),
        name: valid.name,
        role_key: valid.role_key,
        description: valid.description,
        system_prompt: valid.system_prompt,
        model_override: valid.model_override,
        allowed_tools: valid.allowed_tools,
        max_steps: valid.max_steps,
        is_dynamic: false,
        created_at: now,
        updated_at: now,
    };
    let created = state.store.create_worker_profile(&profile).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_worker_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(payload): Json<WorkerProfileRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let worker_id = Uuid::from_str(&id)
        .map_err(|_| ApiError::bad_request(format!("invalid worker id '{id}'")))?;
    let valid = validate_worker_payload(payload)?;
    let now = Utc::now();
    let profile = WorkerProfile {
        id: worker_id,
        name: valid.name,
        role_key: valid.role_key,
        description: valid.description,
        system_prompt: valid.system_prompt,
        model_override: valid.model_override,
        allowed_tools: valid.allowed_tools,
        max_steps: valid.max_steps,
        is_dynamic: false,
        created_at: now,
        updated_at: now,
    };
    let updated = state
        .store
        .update_worker_profile(&profile)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("worker profile '{worker_id}' not found")))?;
    Ok((StatusCode::OK, Json(updated)))
}

async fn delete_worker_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let worker_id = Uuid::from_str(&id)
        .map_err(|_| ApiError::bad_request(format!("invalid worker id '{id}'")))?;
    let deleted = state.store.delete_worker_profile(worker_id).await?;
    if !deleted {
        return Err(ApiError::not_found(format!(
            "worker profile '{worker_id}' not found"
        )));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use sketch_domain::{ArtifactRecord, RunState, RunSummary, TaskState, ToolAuditEntry};
    use sketch_ports::WorkflowEvent;
    use sketch_storage::InMemoryStateStore;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use super::*;

    const MINIMAL_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[derive(Clone, Default)]
    struct TestBackend {
        inner: InMemoryStateStore,
        events: Arc<RwLock<HashMap<RunId, Vec<WorkflowEvent>>>>,
        workers: Arc<RwLock<Vec<WorkerProfile>>>,
    }

    #[async_trait]
    impl StateStore for TestBackend {
        async fn save_run(&self, state: &RunState) -> Result<(), DomainError> {
            self.inner.save_run(state).await
        }

        async fn load_run(&self, run_id: RunId) -> Result<Option<RunState>, DomainError> {
            self.inner.load_run(run_id).await
        }

        async fn list_runs(&self) -> Result<Vec<RunSummary>, DomainError> {
            self.inner.list_runs().await
        }

        async fn save_task_state(&self, run_id: RunId, task: &TaskState) -> Result<(), DomainError> {
            self.inner.save_task_state(run_id, task).await
        }

        async fn save_artifact(&self, artifact: &ArtifactRecord) -> Result<(), DomainError> {
            self.inner.save_artifact(artifact).await
        }

        async fn load_artifacts(&self, run_id: RunId) -> Result<Vec<ArtifactRecord>, DomainError> {
            self.inner.load_artifacts(run_id).await
        }

        async fn record_tool_audit(&self, entry: &ToolAuditEntry) -> Result<(), DomainError> {
            self.inner.record_tool_audit(entry).await
        }

        async fn load_tool_audits(&self, run_id: RunId) -> Result<Vec<ToolAuditEntry>, DomainError> {
            self.inner.load_tool_audits(run_id).await
        }

        async fn record_agent_message(
            &self,
            message: &sketch_domain::AgentMessage,
        ) -> Result<(), DomainError> {
            self.inner.record_agent_message(message).await
        }

        async fn load_agent_messages(
            &self,
            run_id: RunId,
        ) -> Result<Vec<sketch_domain::AgentMessage>, DomainError> {
            self.inner.load_agent_messages(run_id).await
        }

        async fn record_usage(
            &self,
            record: &sketch_domain::UsageRecord,
        ) -> Result<(), DomainError> {
            self.inner.record_usage(record).await
        }

        async fn load_usage_records(
            &self,
            run_id: RunId,
        ) -> Result<Vec<sketch_domain::UsageRecord>, DomainError> {
            self.inner.load_usage_records(run_id).await
        }

        async fn load_usage_analytics(&self) -> Result<sketch_domain::UsageAnalytics, DomainError> {
            self.inner.load_usage_analytics().await
        }
    }

    #[async_trait]
    impl ApiStateBackend for TestBackend {
        fn as_state_store(self: Arc<Self>) -> Arc<dyn StateStore> {
            self
        }

        async fn health_check(&self) -> Result<(), DomainError> {
            Ok(())
        }

        async fn record_run_event(
            &self,
            run_id: RunId,
            event: &WorkflowEvent,
        ) -> Result<(), DomainError> {
            self.events
                .write()
                .await
                .entry(run_id)
                .or_default()
                .push(event.clone());
            Ok(())
        }

        async fn load_run_events(&self, run_id: RunId) -> Result<Vec<WorkflowEvent>, DomainError> {
            Ok(self
                .events
                .read()
                .await
                .get(&run_id)
                .cloned()
                .unwrap_or_default())
        }

        async fn list_worker_profiles(&self) -> Result<Vec<WorkerProfile>, DomainError> {
            Ok(self.workers.read().await.clone())
        }

        async fn get_worker_profiles_by_ids(
            &self,
            ids: &[Uuid],
        ) -> Result<Vec<WorkerProfile>, DomainError> {
            let guard = self.workers.read().await;
            Ok(guard
                .iter()
                .filter(|w| ids.contains(&w.id))
                .cloned()
                .collect())
        }

        async fn create_worker_profile(
            &self,
            profile: &WorkerProfile,
        ) -> Result<WorkerProfile, DomainError> {
            let mut guard = self.workers.write().await;
            if guard.iter().any(|w| w.name == profile.name) {
                return Err(DomainError::ValidationError {
                    message: "a worker profile with that name already exists".to_owned(),
                });
            }
            guard.push(profile.clone());
            Ok(profile.clone())
        }

        async fn update_worker_profile(
            &self,
            profile: &WorkerProfile,
        ) -> Result<Option<WorkerProfile>, DomainError> {
            let mut guard = self.workers.write().await;
            let Some(existing) = guard.iter_mut().find(|w| w.id == profile.id) else {
                return Ok(None);
            };
            existing.name = profile.name.clone();
            existing.role_key = profile.role_key.clone();
            existing.description = profile.description.clone();
            existing.system_prompt = profile.system_prompt.clone();
            existing.model_override = profile.model_override.clone();
            existing.allowed_tools = profile.allowed_tools.clone();
            existing.max_steps = profile.max_steps;
            existing.is_dynamic = profile.is_dynamic;
            existing.updated_at = profile.updated_at;
            Ok(Some(existing.clone()))
        }

        async fn delete_worker_profile(&self, id: Uuid) -> Result<bool, DomainError> {
            let mut guard = self.workers.write().await;
            let before = guard.len();
            guard.retain(|w| w.id != id);
            Ok(guard.len() < before)
        }
    }

    fn build_multipart_body(boundary: &str, instructions: &str) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\n\
                 Content-Disposition: form-data; name=\"instructions\"\r\n\r\n\
                 {instructions}\r\n\
                 --{boundary}\r\n\
                 Content-Disposition: form-data; name=\"image\"; filename=\"sketch.png\"\r\n\
                 Content-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(MINIMAL_PNG);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        body
    }

    #[tokio::test]
    async fn api_health_runs_files_and_sandbox_traversal() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let backend = Arc::new(TestBackend::default());
        let state = AppState::new(
            backend,
            tmp.path().to_path_buf(),
            CancellationToken::new(),
            true,
        );
        let app = build_router(state.clone());

        // 1. Health check
        let health_resp = app
            .clone()
            .oneshot(Request::builder().uri("/health").body(Body::empty())?)
            .await?;
        assert_eq!(health_resp.status(), StatusCode::OK);

        // 2. Create run via multipart upload
        let boundary = "----SketchBoundary";
        let payload = build_multipart_body(boundary, "Python FastAPI + PostgreSQL");
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/runs")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(payload))?,
            )
            .await?;
        assert_eq!(create_resp.status(), StatusCode::CREATED);
        let created_bytes = to_bytes(create_resp.into_body(), 1024 * 1024).await?;
        let created_json: serde_json::Value = serde_json::from_slice(&created_bytes)?;
        let run_id_str = created_json["run_id"]
            .as_str()
            .ok_or("missing run_id")?
            .to_owned();

        // Wait briefly for mock background run to finish
        tokio::time::sleep(Duration::from_millis(250)).await;

        // 3. List runs
        let list_resp = app
            .clone()
            .oneshot(Request::builder().uri("/api/runs").body(Body::empty())?)
            .await?;
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_bytes = to_bytes(list_resp.into_body(), 1024 * 1024).await?;
        let list_json: serde_json::Value = serde_json::from_slice(&list_bytes)?;
        let runs_arr = list_json.as_array().ok_or("expected array")?;
        assert_eq!(runs_arr.len(), 1);
        assert_eq!(
            runs_arr[0]["instructions"].as_str(),
            Some("Python FastAPI + PostgreSQL")
        );

        // 4. Get full RunState
        let get_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/runs/{run_id_str}"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(get_resp.status(), StatusCode::OK);

        // 5. List generated files and read one
        let files_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/runs/{run_id_str}/files"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(files_resp.status(), StatusCode::OK);
        let files_bytes = to_bytes(files_resp.into_body(), 1024 * 1024).await?;
        let files_json: serde_json::Value = serde_json::from_slice(&files_bytes)?;
        let files_arr = files_json["files"].as_array().ok_or("expected files array")?;
        assert!(!files_arr.is_empty());

        let read_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/runs/{run_id_str}/files/task-1.txt"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(read_resp.status(), StatusCode::OK);

        // 6. Reject path traversal with 403 Forbidden
        let traversal_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/runs/{run_id_str}/files/../../etc/passwd"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(traversal_resp.status(), StatusCode::FORBIDDEN);

        // 7. SSE events endpoint returns text/event-stream
        let events_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/runs/{run_id_str}/events"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(events_resp.status(), StatusCode::OK);
        let ct = events_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(ct.contains("text/event-stream"));

        // 8. Check broker messages & usage analytics endpoints
        let msgs_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/runs/{run_id_str}/messages"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(msgs_resp.status(), StatusCode::OK);
        let msgs_bytes = to_bytes(msgs_resp.into_body(), 1024 * 1024).await?;
        let msgs_json: serde_json::Value = serde_json::from_slice(&msgs_bytes)?;
        assert!(
            !msgs_json.as_array().ok_or("expected messages array")?.is_empty(),
            "expected persisted broker messages"
        );

        let usage_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/usage")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(usage_resp.status(), StatusCode::OK);
        let usage_bytes = to_bytes(usage_resp.into_body(), 1024 * 1024).await?;
        let usage_json: serde_json::Value = serde_json::from_slice(&usage_bytes)?;
        assert!(usage_json["total_tokens"].as_u64().unwrap_or(0) > 0);
        assert!(usage_json["total_calls"].as_u64().unwrap_or(0) > 0);

        // 9. Resume endpoint accepts completed/failed run
        let resume_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/runs/{run_id_str}/resume"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(resume_resp.status(), StatusCode::ACCEPTED);

        state.shutdown.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn worker_crud_and_run_worker_ids_integration() -> Result<(), Box<dyn std::error::Error>>
    {
        let tmp = TempDir::new()?;
        let backend = Arc::new(TestBackend::default());
        let state = AppState::new(
            backend,
            tmp.path().to_path_buf(),
            CancellationToken::new(),
            true,
        );
        let app = build_router(state.clone());

        // Create worker profile
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/workers")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "name": "QA Engineer",
                            "role_key": "qa_engineer",
                            "description": "Writes verification tests",
                            "system_prompt": "Focus on edge cases.",
                            "model_override": null,
                            "allowed_tools": ["read_file", "run_command"],
                            "max_steps": 15
                        })
                        .to_string(),
                    ))?,
            )
            .await?;
        assert_eq!(create_resp.status(), StatusCode::CREATED);
        let created_bytes = to_bytes(create_resp.into_body(), 1024 * 1024).await?;
        let created: serde_json::Value = serde_json::from_slice(&created_bytes)?;
        let worker_id = created["id"].as_str().ok_or("missing worker id")?.to_owned();

        // List worker profiles
        let list_resp = app
            .clone()
            .oneshot(Request::builder().uri("/api/workers").body(Body::empty())?)
            .await?;
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_bytes = to_bytes(list_resp.into_body(), 1024 * 1024).await?;
        let listed: serde_json::Value = serde_json::from_slice(&list_bytes)?;
        assert_eq!(listed.as_array().map(Vec::len), Some(1));

        // Update worker profile
        let update_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/workers/{worker_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "name": "Senior QA Engineer",
                            "role_key": "qa_engineer",
                            "description": "Owns test suites",
                            "system_prompt": "Focus on integration tests.",
                            "model_override": "gpt-4o",
                            "allowed_tools": ["read_file", "write_file", "run_command"],
                            "max_steps": 20
                        })
                        .to_string(),
                    ))?,
            )
            .await?;
        assert_eq!(update_resp.status(), StatusCode::OK);
        let updated_bytes = to_bytes(update_resp.into_body(), 1024 * 1024).await?;
        let updated: serde_json::Value = serde_json::from_slice(&updated_bytes)?;
        assert_eq!(updated["name"].as_str(), Some("Senior QA Engineer"));
        assert_eq!(updated["max_steps"].as_u64(), Some(20));

        // Start a run passing worker_ids in multipart
        let boundary = "----WorkerBoundary";
        let worker_ids_json = json!([worker_id]).to_string();
        let mut mp = Vec::new();
        mp.extend_from_slice(
            format!(
                "--{boundary}\r\n\
                 Content-Disposition: form-data; name=\"worker_ids\"\r\n\r\n\
                 {worker_ids_json}\r\n\
                 --{boundary}\r\n\
                 Content-Disposition: form-data; name=\"image\"; filename=\"sketch.png\"\r\n\
                 Content-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        mp.extend_from_slice(MINIMAL_PNG);
        mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let run_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/runs")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(mp))?,
            )
            .await?;
        assert_eq!(run_resp.status(), StatusCode::CREATED);
        let run_bytes = to_bytes(run_resp.into_body(), 1024 * 1024).await?;
        let run_json: serde_json::Value = serde_json::from_slice(&run_bytes)?;
        let run_id_str = run_json["run_id"].as_str().ok_or("missing run_id")?;

        let get_run_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/runs/{run_id_str}"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(get_run_resp.status(), StatusCode::OK);
        let get_run_bytes = to_bytes(get_run_resp.into_body(), 1024 * 1024).await?;
        let run_state: serde_json::Value = serde_json::from_slice(&get_run_bytes)?;
        assert_eq!(
            run_state["worker_profiles"][0]["role_key"].as_str(),
            Some("qa_engineer")
        );

        // Delete worker profile
        let del_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/workers/{worker_id}"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);

        state.shutdown.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn workspace_picker_and_custom_run_directory() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = TempDir::new()?;
        let backend = Arc::new(TestBackend::default());
        let state = AppState::new(
            backend,
            tmp.path().to_path_buf(),
            CancellationToken::new(),
            true,
        );
        let app = build_router(state.clone());

        // Create directory via API
        let mkdir_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/workspaces/mkdir")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "path": "custom-app" }).to_string()))?,
            )
            .await?;
        assert_eq!(mkdir_resp.status(), StatusCode::CREATED);

        // Browse workspace root
        let browse_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/workspaces")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(browse_resp.status(), StatusCode::OK);
        let browse_bytes = to_bytes(browse_resp.into_body(), 1024 * 1024).await?;
        let browse_json: serde_json::Value = serde_json::from_slice(&browse_bytes)?;
        assert_eq!(browse_json["entries"][0]["name"].as_str(), Some("custom-app"));

        // Reject traversal on mkdir, browse, and run creation
        let bad_mkdir = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/workspaces/mkdir")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "path": "../escape" }).to_string()))?,
            )
            .await?;
        assert_eq!(bad_mkdir.status(), StatusCode::FORBIDDEN);

        let bad_browse = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/workspaces?path=../escape")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(bad_browse.status(), StatusCode::FORBIDDEN);

        // Start a run targeting "custom-app"
        let boundary = "----CustomDirBoundary";
        let mut mp = Vec::new();
        mp.extend_from_slice(
            format!(
                "--{boundary}\r\n\
                 Content-Disposition: form-data; name=\"workspace_dir\"\r\n\r\n\
                 custom-app\r\n\
                 --{boundary}\r\n\
                 Content-Disposition: form-data; name=\"image\"; filename=\"sketch.png\"\r\n\
                 Content-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        mp.extend_from_slice(MINIMAL_PNG);
        mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let run_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/runs")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(mp))?,
            )
            .await?;
        assert_eq!(run_resp.status(), StatusCode::CREATED);

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(tmp.path().join("custom-app").join("task-1.txt").exists());
        assert!(tmp.path().join("custom-app").join(".sketch-agent").join("sketch.png").exists());

        state.shutdown.cancel();
        Ok(())
    }
}
