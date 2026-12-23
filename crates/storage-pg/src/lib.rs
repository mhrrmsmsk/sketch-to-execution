use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sketch_domain::{
    AgentMessage, AgentUsageBreakdown, ArtifactRecord, DailyUsagePoint, DomainError,
    ModelUsageBreakdown, RunId, RunStage, RunState, RunSummary, RunUsageBreakdown, TaskId,
    TaskState, TaskStatus, TokenUsage, ToolAuditEntry, UsageAnalytics, UsageRecord, WorkerProfile,
};
use sketch_ports::{StateStore, WorkflowEvent};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};
use tracing::debug;
use uuid::Uuid;

/// PostgreSQL persistence adapter powered by `sqlx` with embedded migrations.
#[derive(Clone)]
pub struct PgStateStore {
    pool: PgPool,
}

impl PgStateStore {
    /// Connects to PostgreSQL using `database_url` and executes embedded migrations.
    pub async fn connect(database_url: &str) -> Result<Self, DomainError> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect(database_url)
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("failed to connect to PostgreSQL: {err}"),
            })?;

        let store = Self { pool };
        store.run_migrations().await?;
        store.seed_default_worker_profiles().await?;
        Ok(store)
    }

    /// Runs embedded SQL migrations under `migrations/`.
    pub async fn run_migrations(&self) -> Result<(), DomainError> {
        sqlx::migrate!("./migrations")
            .run(&self.pool)
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("failed to run PostgreSQL migrations: {err}"),
            })?;
        Ok(())
    }

    /// Verifies live PostgreSQL connectivity.
    pub async fn health_check(&self) -> Result<(), DomainError> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("PostgreSQL health check failed: {err}"),
            })?;
        Ok(())
    }

    /// Appends a `WorkflowEvent` record to the `run_events` log for SSE replay.
    pub async fn record_run_event(
        &self,
        run_id: RunId,
        event: &WorkflowEvent,
    ) -> Result<(), DomainError> {
        let payload = serde_json::to_value(event).map_err(|err| DomainError::StorageError {
            message: format!("failed to serialize WorkflowEvent: {err}"),
        })?;
        let event_type = payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();

        sqlx::query(
            r#"
            INSERT INTO run_events (run_id, event_type, payload)
            VALUES ($1, $2, $3)
            "#,
        )
        .bind(run_id.as_uuid())
        .bind(&event_type)
        .bind(payload)
        .execute(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to insert run_event", err))?;

        Ok(())
    }

    /// Loads persisted workflow events for a run in chronological order.
    pub async fn load_run_events(&self, run_id: RunId) -> Result<Vec<WorkflowEvent>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT payload
            FROM run_events
            WHERE run_id = $1
            ORDER BY id ASC
            "#,
        )
        .bind(run_id.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to load run_events", err))?;

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let payload: Value = row
                .try_get("payload")
                .map_err(|err| map_sqlx_err("failed to read run_events.payload", err))?;
            let event: WorkflowEvent =
                serde_json::from_value(payload).map_err(|err| DomainError::StorageError {
                    message: format!("failed to deserialize WorkflowEvent: {err}"),
                })?;
            events.push(event);
        }

        Ok(events)
    }

    /// Seeds default worker role profiles when the `worker_profiles` table is empty.
    pub async fn seed_default_worker_profiles(&self) -> Result<(), DomainError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM worker_profiles")
            .fetch_one(&self.pool)
            .await
            .map_err(|err| map_sqlx_err("failed to count worker_profiles", err))?;

        if count > 0 {
            return Ok(());
        }

        for profile in WorkerProfile::default_seeds() {
            let tools_json = serde_json::to_value(&profile.allowed_tools).unwrap_or(Value::Array(vec![]));
            sqlx::query(
                r#"
                INSERT INTO worker_profiles (
                    id, name, role_key, description, system_prompt,
                    model_override, allowed_tools, max_steps, created_at, updated_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                ON CONFLICT (name) DO NOTHING
                "#,
            )
            .bind(profile.id)
            .bind(&profile.name)
            .bind(&profile.role_key)
            .bind(&profile.description)
            .bind(&profile.system_prompt)
            .bind(&profile.model_override)
            .bind(tools_json)
            .bind(i32::try_from(profile.max_steps).unwrap_or(25))
            .bind(profile.created_at)
            .bind(profile.updated_at)
            .execute(&self.pool)
            .await
            .map_err(|err| map_sqlx_err("failed to seed default worker profile", err))?;
        }

        debug!("seeded default worker_profiles");
        Ok(())
    }

    /// Lists all configured worker profiles ordered by creation time.
    pub async fn list_worker_profiles(&self) -> Result<Vec<WorkerProfile>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, name, role_key, description, system_prompt,
                   model_override, allowed_tools, max_steps, created_at, updated_at
            FROM worker_profiles
            ORDER BY created_at ASC, name ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to list worker_profiles", err))?;

        rows.into_iter().map(row_to_worker_profile).collect()
    }

    /// Fetches worker profiles matching the provided UUIDs.
    pub async fn get_worker_profiles_by_ids(
        &self,
        ids: &[Uuid],
    ) -> Result<Vec<WorkerProfile>, DomainError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let rows = sqlx::query(
            r#"
            SELECT id, name, role_key, description, system_prompt,
                   model_override, allowed_tools, max_steps, created_at, updated_at
            FROM worker_profiles
            WHERE id = ANY($1)
            ORDER BY created_at ASC, name ASC
            "#,
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to load worker_profiles by ids", err))?;

        rows.into_iter().map(row_to_worker_profile).collect()
    }

    /// Inserts a new worker profile.
    pub async fn create_worker_profile(
        &self,
        profile: &WorkerProfile,
    ) -> Result<WorkerProfile, DomainError> {
        let tools_json = serde_json::to_value(&profile.allowed_tools).unwrap_or(Value::Array(vec![]));
        let row = sqlx::query(
            r#"
            INSERT INTO worker_profiles (
                id, name, role_key, description, system_prompt,
                model_override, allowed_tools, max_steps, created_at, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            RETURNING id, name, role_key, description, system_prompt,
                      model_override, allowed_tools, max_steps, created_at, updated_at
            "#,
        )
        .bind(profile.id)
        .bind(&profile.name)
        .bind(&profile.role_key)
        .bind(&profile.description)
        .bind(&profile.system_prompt)
        .bind(&profile.model_override)
        .bind(tools_json)
        .bind(i32::try_from(profile.max_steps).unwrap_or(25))
        .bind(profile.created_at)
        .bind(profile.updated_at)
        .fetch_one(&self.pool)
        .await
        .map_err(|err| map_worker_sqlx_err("failed to create worker profile", err))?;

        row_to_worker_profile(row)
    }

    /// Updates an existing worker profile by ID, returning `None` if absent.
    pub async fn update_worker_profile(
        &self,
        profile: &WorkerProfile,
    ) -> Result<Option<WorkerProfile>, DomainError> {
        let tools_json = serde_json::to_value(&profile.allowed_tools).unwrap_or(Value::Array(vec![]));
        let row = sqlx::query(
            r#"
            UPDATE worker_profiles
            SET name = $2,
                role_key = $3,
                description = $4,
                system_prompt = $5,
                model_override = $6,
                allowed_tools = $7,
                max_steps = $8,
                updated_at = $9
            WHERE id = $1
            RETURNING id, name, role_key, description, system_prompt,
                      model_override, allowed_tools, max_steps, created_at, updated_at
            "#,
        )
        .bind(profile.id)
        .bind(&profile.name)
        .bind(&profile.role_key)
        .bind(&profile.description)
        .bind(&profile.system_prompt)
        .bind(&profile.model_override)
        .bind(tools_json)
        .bind(i32::try_from(profile.max_steps).unwrap_or(25))
        .bind(profile.updated_at)
        .fetch_optional(&self.pool)
        .await
        .map_err(|err| map_worker_sqlx_err("failed to update worker profile", err))?;

        row.map(row_to_worker_profile).transpose()
    }

    /// Deletes a worker profile by ID, returning `true` if a row was removed.
    pub async fn delete_worker_profile(&self, id: Uuid) -> Result<bool, DomainError> {
        let result = sqlx::query("DELETE FROM worker_profiles WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|err| map_sqlx_err("failed to delete worker profile", err))?;

        Ok(result.rows_affected() > 0)
    }

    /// Returns a reference to the underlying `PgPool`.
    #[must_use]
    pub const fn pool(&self) -> &PgPool {
        &self.pool
    }
}

fn map_sqlx_err(context: &str, err: sqlx::Error) -> DomainError {
    DomainError::StorageError {
        message: format!("{context}: {err}"),
    }
}

fn map_worker_sqlx_err(context: &str, err: sqlx::Error) -> DomainError {
    if let sqlx::Error::Database(ref db_err) = err {
        if db_err.code().as_deref() == Some("23505") {
            return DomainError::ValidationError {
                message: "a worker profile with that name already exists".to_owned(),
            };
        }
    }
    map_sqlx_err(context, err)
}

fn row_to_worker_profile(row: sqlx::postgres::PgRow) -> Result<WorkerProfile, DomainError> {
    let id: Uuid = row
        .try_get("id")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.id", err))?;
    let name: String = row
        .try_get("name")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.name", err))?;
    let role_key: String = row
        .try_get("role_key")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.role_key", err))?;
    let description: String = row
        .try_get("description")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.description", err))?;
    let system_prompt: String = row
        .try_get("system_prompt")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.system_prompt", err))?;
    let model_override: Option<String> = row
        .try_get("model_override")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.model_override", err))?;
    let allowed_tools_val: Value = row
        .try_get("allowed_tools")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.allowed_tools", err))?;
    let allowed_tools: Vec<String> = serde_json::from_value(allowed_tools_val).unwrap_or_default();
    let max_steps_i32: i32 = row
        .try_get("max_steps")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.max_steps", err))?;
    let created_at: DateTime<Utc> = row
        .try_get("created_at")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.created_at", err))?;
    let updated_at: DateTime<Utc> = row
        .try_get("updated_at")
        .map_err(|err| map_sqlx_err("failed to read worker_profiles.updated_at", err))?;

    Ok(WorkerProfile {
        id,
        name,
        role_key,
        description,
        system_prompt,
        model_override,
        allowed_tools,
        max_steps: usize::try_from(max_steps_i32.max(1)).unwrap_or(25),
        is_dynamic: false,
        created_at,
        updated_at,
    })
}

#[async_trait]
impl StateStore for PgStateStore {
    async fn save_run(&self, state: &RunState) -> Result<(), DomainError> {
        let state_json = serde_json::to_value(state).map_err(|err| DomainError::StorageError {
            message: format!("failed to serialize RunState: {err}"),
        })?;
        let run_uuid = state.run_id.as_uuid();
        let stage_str = state.stage.to_string();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|err| map_sqlx_err("failed to begin save_run tx", err))?;

        sqlx::query(
            r#"
            INSERT INTO runs (
                run_id, stage, workspace_dir, instructions, prompt_tokens,
                completion_tokens, total_tokens, total_cost_usd, retry_count, state_json,
                created_at, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
            ON CONFLICT (run_id) DO UPDATE SET
                stage = EXCLUDED.stage,
                workspace_dir = EXCLUDED.workspace_dir,
                instructions = EXCLUDED.instructions,
                prompt_tokens = EXCLUDED.prompt_tokens,
                completion_tokens = EXCLUDED.completion_tokens,
                total_tokens = EXCLUDED.total_tokens,
                total_cost_usd = EXCLUDED.total_cost_usd,
                retry_count = EXCLUDED.retry_count,
                state_json = EXCLUDED.state_json,
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(run_uuid)
        .bind(&stage_str)
        .bind(&state.workspace_dir)
        .bind(&state.instructions)
        .bind(i64::try_from(state.token_usage.prompt_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(state.token_usage.completion_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(state.token_usage.total_tokens).unwrap_or(i64::MAX))
        .bind(state.total_cost_usd)
        .bind(i32::try_from(state.retry_count).unwrap_or(i32::MAX))
        .bind(state_json)
        .bind(state.created_at)
        .bind(state.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|err| map_sqlx_err("failed to upsert run row", err))?;

        for task in state.tasks.values() {
            sqlx::query(
                r#"
                INSERT INTO tasks (run_id, task_id, status, attempt, output, error, updated_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7)
                ON CONFLICT (run_id, task_id) DO UPDATE SET
                    status = EXCLUDED.status,
                    attempt = EXCLUDED.attempt,
                    output = EXCLUDED.output,
                    error = EXCLUDED.error,
                    updated_at = EXCLUDED.updated_at
                "#,
            )
            .bind(run_uuid)
            .bind(task.task_id.as_str())
            .bind(task.status.to_string())
            .bind(i32::try_from(task.attempt).unwrap_or(i32::MAX))
            .bind(&task.output)
            .bind(&task.error)
            .bind(task.updated_at)
            .execute(&mut *tx)
            .await
            .map_err(|err| map_sqlx_err("failed to upsert task row", err))?;
        }

        tx.commit()
            .await
            .map_err(|err| map_sqlx_err("failed to commit save_run tx", err))?;

        debug!(run_id = %run_uuid, stage = %stage_str, "saved PostgreSQL run checkpoint");
        Ok(())
    }

    async fn load_run(&self, run_id: RunId) -> Result<Option<RunState>, DomainError> {
        let run_uuid = run_id.as_uuid();
        let row = sqlx::query("SELECT state_json FROM runs WHERE run_id = $1")
            .bind(run_uuid)
            .fetch_optional(&self.pool)
            .await
            .map_err(|err| map_sqlx_err("failed to load run row", err))?;

        let Some(row) = row else {
            return Ok(None);
        };

        let state_json: Value = row
            .try_get("state_json")
            .map_err(|err| map_sqlx_err("failed to read state_json column", err))?;
        let mut state: RunState =
            serde_json::from_value(state_json).map_err(|err| DomainError::StorageError {
                message: format!("failed to deserialize RunState: {err}"),
            })?;

        let task_rows = sqlx::query(
            "SELECT task_id, status, attempt, output, error, updated_at FROM tasks WHERE run_id = $1",
        )
        .bind(run_uuid)
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to load task checkpoints", err))?;

        for task_row in task_rows {
            let task_id_str: String = task_row
                .try_get("task_id")
                .map_err(|err| map_sqlx_err("failed to read task_id", err))?;
            let status_str: String = task_row
                .try_get("status")
                .map_err(|err| map_sqlx_err("failed to read status", err))?;
            let attempt_i32: i32 = task_row
                .try_get("attempt")
                .map_err(|err| map_sqlx_err("failed to read attempt", err))?;
            let output: Option<String> = task_row
                .try_get("output")
                .map_err(|err| map_sqlx_err("failed to read output", err))?;
            let error: Option<String> = task_row
                .try_get("error")
                .map_err(|err| map_sqlx_err("failed to read error", err))?;
            let updated_at: DateTime<Utc> = task_row
                .try_get("updated_at")
                .map_err(|err| map_sqlx_err("failed to read task updated_at", err))?;

            let task_id = TaskId::new(task_id_str);
            state.tasks.insert(
                task_id.clone(),
                TaskState {
                    task_id,
                    status: TaskStatus::from_str(&status_str)?,
                    attempt: u32::try_from(attempt_i32.max(0)).unwrap_or(0),
                    output,
                    error,
                    updated_at,
                },
            );
        }

        Ok(Some(state))
    }

    async fn list_runs(&self) -> Result<Vec<RunSummary>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT run_id, stage, workspace_dir, instructions, prompt_tokens,
                   completion_tokens, total_tokens, total_cost_usd, retry_count, created_at, updated_at
            FROM runs
            ORDER BY created_at DESC
            LIMIT 100
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to list runs", err))?;

        let mut summaries = Vec::with_capacity(rows.len());
        for row in rows {
            let run_uuid: Uuid = row
                .try_get("run_id")
                .map_err(|err| map_sqlx_err("failed to read run_id", err))?;
            let stage_str: String = row
                .try_get("stage")
                .map_err(|err| map_sqlx_err("failed to read stage", err))?;
            let workspace_dir: String = row
                .try_get("workspace_dir")
                .map_err(|err| map_sqlx_err("failed to read workspace_dir", err))?;
            let instructions: Option<String> = row
                .try_get("instructions")
                .map_err(|err| map_sqlx_err("failed to read instructions", err))?;
            let prompt_tokens: i64 = row
                .try_get("prompt_tokens")
                .map_err(|err| map_sqlx_err("failed to read prompt_tokens", err))?;
            let completion_tokens: i64 = row
                .try_get("completion_tokens")
                .map_err(|err| map_sqlx_err("failed to read completion_tokens", err))?;
            let total_tokens: i64 = row
                .try_get("total_tokens")
                .map_err(|err| map_sqlx_err("failed to read total_tokens", err))?;
            let total_cost_usd: f64 = row
                .try_get("total_cost_usd")
                .unwrap_or(0.0);
            let retry_count: i32 = row
                .try_get("retry_count")
                .map_err(|err| map_sqlx_err("failed to read retry_count", err))?;
            let created_at: DateTime<Utc> = row
                .try_get("created_at")
                .map_err(|err| map_sqlx_err("failed to read created_at", err))?;
            let updated_at: DateTime<Utc> = row
                .try_get("updated_at")
                .map_err(|err| map_sqlx_err("failed to read updated_at", err))?;

            summaries.push(RunSummary {
                run_id: RunId::from_uuid(run_uuid),
                stage: RunStage::from_str(&stage_str)?,
                workspace_dir,
                instructions,
                token_usage: TokenUsage {
                    prompt_tokens: u64::try_from(prompt_tokens.max(0)).unwrap_or(0),
                    completion_tokens: u64::try_from(completion_tokens.max(0)).unwrap_or(0),
                    total_tokens: u64::try_from(total_tokens.max(0)).unwrap_or(0),
                },
                total_cost_usd,
                retry_count: u32::try_from(retry_count.max(0)).unwrap_or(0),
                created_at,
                updated_at,
            });
        }

        Ok(summaries)
    }

    async fn save_task_state(&self, run_id: RunId, task: &TaskState) -> Result<(), DomainError> {
        let run_uuid = run_id.as_uuid();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|err| map_sqlx_err("failed to begin save_task_state tx", err))?;

        sqlx::query(
            r#"
            INSERT INTO tasks (run_id, task_id, status, attempt, output, error, updated_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (run_id, task_id) DO UPDATE SET
                status = EXCLUDED.status,
                attempt = EXCLUDED.attempt,
                output = EXCLUDED.output,
                error = EXCLUDED.error,
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(run_uuid)
        .bind(task.task_id.as_str())
        .bind(task.status.to_string())
        .bind(i32::try_from(task.attempt).unwrap_or(i32::MAX))
        .bind(&task.output)
        .bind(&task.error)
        .bind(task.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|err| map_sqlx_err("failed to upsert task checkpoint", err))?;

        sqlx::query("UPDATE runs SET updated_at = $1 WHERE run_id = $2")
            .bind(task.updated_at)
            .bind(run_uuid)
            .execute(&mut *tx)
            .await
            .map_err(|err| map_sqlx_err("failed to update run timestamp", err))?;

        tx.commit()
            .await
            .map_err(|err| map_sqlx_err("failed to commit save_task_state tx", err))?;

        Ok(())
    }

    async fn save_artifact(&self, artifact: &ArtifactRecord) -> Result<(), DomainError> {
        let content_value: Value = serde_json::from_str(&artifact.content_json)
            .unwrap_or_else(|_| Value::String(artifact.content_json.clone()));

        sqlx::query(
            r#"
            INSERT INTO artifacts (id, run_id, kind, name, content_json, created_at)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (id) DO UPDATE SET
                kind = EXCLUDED.kind,
                name = EXCLUDED.name,
                content_json = EXCLUDED.content_json
            "#,
        )
        .bind(&artifact.id)
        .bind(artifact.run_id.as_uuid())
        .bind(&artifact.kind)
        .bind(&artifact.name)
        .bind(content_value)
        .bind(artifact.created_at)
        .execute(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to save artifact", err))?;

        Ok(())
    }

    async fn load_artifacts(&self, run_id: RunId) -> Result<Vec<ArtifactRecord>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, kind, name, content_json, created_at
            FROM artifacts
            WHERE run_id = $1
            ORDER BY created_at ASC
            "#,
        )
        .bind(run_id.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to load artifacts", err))?;

        let mut artifacts = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row
                .try_get("id")
                .map_err(|err| map_sqlx_err("failed to read artifact id", err))?;
            let run_uuid: Uuid = row
                .try_get("run_id")
                .map_err(|err| map_sqlx_err("failed to read artifact run_id", err))?;
            let kind: String = row
                .try_get("kind")
                .map_err(|err| map_sqlx_err("failed to read artifact kind", err))?;
            let name: String = row
                .try_get("name")
                .map_err(|err| map_sqlx_err("failed to read artifact name", err))?;
            let content_value: Value = row
                .try_get("content_json")
                .map_err(|err| map_sqlx_err("failed to read artifact content_json", err))?;
            let created_at: DateTime<Utc> = row
                .try_get("created_at")
                .map_err(|err| map_sqlx_err("failed to read artifact created_at", err))?;

            let content_json = serde_json::to_string(&content_value).unwrap_or_default();
            artifacts.push(ArtifactRecord {
                id,
                run_id: RunId::from_uuid(run_uuid),
                kind,
                name,
                content_json,
                created_at,
            });
        }

        Ok(artifacts)
    }

    async fn record_tool_audit(&self, entry: &ToolAuditEntry) -> Result<(), DomainError> {
        let args_value: Value = serde_json::from_str(&entry.arguments_json)
            .unwrap_or_else(|_| Value::String(entry.arguments_json.clone()));

        sqlx::query(
            r#"
            INSERT INTO tool_audits (
                id, run_id, task_id, tool_name, arguments_json,
                success, output_preview, error, duration_ms, timestamp
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            "#,
        )
        .bind(&entry.id)
        .bind(entry.run_id.as_uuid())
        .bind(entry.task_id.as_ref().map(TaskId::as_str))
        .bind(&entry.tool_name)
        .bind(args_value)
        .bind(entry.success)
        .bind(&entry.output_preview)
        .bind(&entry.error)
        .bind(i64::try_from(entry.duration_ms).unwrap_or(i64::MAX))
        .bind(entry.timestamp)
        .execute(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to insert tool audit entry", err))?;

        Ok(())
    }

    async fn load_tool_audits(&self, run_id: RunId) -> Result<Vec<ToolAuditEntry>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, task_id, tool_name, arguments_json,
                   success, output_preview, error, duration_ms, timestamp
            FROM tool_audits
            WHERE run_id = $1
            ORDER BY timestamp ASC
            "#,
        )
        .bind(run_id.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to load tool audits", err))?;

        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row
                .try_get("id")
                .map_err(|err| map_sqlx_err("failed to read audit id", err))?;
            let run_uuid: Uuid = row
                .try_get("run_id")
                .map_err(|err| map_sqlx_err("failed to read audit run_id", err))?;
            let task_id_opt: Option<String> = row
                .try_get("task_id")
                .map_err(|err| map_sqlx_err("failed to read audit task_id", err))?;
            let tool_name: String = row
                .try_get("tool_name")
                .map_err(|err| map_sqlx_err("failed to read audit tool_name", err))?;
            let args_value: Value = row
                .try_get("arguments_json")
                .map_err(|err| map_sqlx_err("failed to read audit arguments_json", err))?;
            let success: bool = row
                .try_get("success")
                .map_err(|err| map_sqlx_err("failed to read audit success", err))?;
            let output_preview: String = row
                .try_get("output_preview")
                .map_err(|err| map_sqlx_err("failed to read audit output_preview", err))?;
            let error: Option<String> = row
                .try_get("error")
                .map_err(|err| map_sqlx_err("failed to read audit error", err))?;
            let duration_i64: i64 = row
                .try_get("duration_ms")
                .map_err(|err| map_sqlx_err("failed to read audit duration_ms", err))?;
            let timestamp: DateTime<Utc> = row
                .try_get("timestamp")
                .map_err(|err| map_sqlx_err("failed to read audit timestamp", err))?;

            entries.push(ToolAuditEntry {
                id,
                run_id: RunId::from_uuid(run_uuid),
                task_id: task_id_opt.map(TaskId::new),
                tool_name,
                arguments_json: serde_json::to_string(&args_value).unwrap_or_default(),
                success,
                output_preview,
                error,
                duration_ms: u64::try_from(duration_i64.max(0)).unwrap_or(0),
                timestamp,
            });
        }

        Ok(entries)
    }

    async fn record_agent_message(&self, message: &AgentMessage) -> Result<(), DomainError> {
        sqlx::query(
            r#"
            INSERT INTO agent_messages (
                id, run_id, from_agent, to_agent, topic, summary, payload_preview, timestamp
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        .bind(&message.id)
        .bind(message.run_id.as_uuid())
        .bind(&message.from_agent)
        .bind(&message.to_agent)
        .bind(&message.topic)
        .bind(&message.summary)
        .bind(&message.payload_preview)
        .bind(message.timestamp)
        .execute(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to insert agent_message", err))?;

        Ok(())
    }

    async fn load_agent_messages(&self, run_id: RunId) -> Result<Vec<AgentMessage>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, from_agent, to_agent, topic, summary, payload_preview, timestamp
            FROM agent_messages
            WHERE run_id = $1
            ORDER BY timestamp ASC
            "#,
        )
        .bind(run_id.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to load agent_messages", err))?;

        let mut messages = Vec::with_capacity(rows.len());
        for row in rows {
            messages.push(AgentMessage {
                id: row
                    .try_get("id")
                    .map_err(|err| map_sqlx_err("failed to read agent_messages.id", err))?,
                run_id: RunId::from_uuid(
                    row.try_get("run_id")
                        .map_err(|err| map_sqlx_err("failed to read agent_messages.run_id", err))?,
                ),
                from_agent: row
                    .try_get("from_agent")
                    .map_err(|err| map_sqlx_err("failed to read agent_messages.from_agent", err))?,
                to_agent: row
                    .try_get("to_agent")
                    .map_err(|err| map_sqlx_err("failed to read agent_messages.to_agent", err))?,
                topic: row
                    .try_get("topic")
                    .map_err(|err| map_sqlx_err("failed to read agent_messages.topic", err))?,
                summary: row
                    .try_get("summary")
                    .map_err(|err| map_sqlx_err("failed to read agent_messages.summary", err))?,
                payload_preview: row.try_get("payload_preview").map_err(|err| {
                    map_sqlx_err("failed to read agent_messages.payload_preview", err)
                })?,
                timestamp: row
                    .try_get("timestamp")
                    .map_err(|err| map_sqlx_err("failed to read agent_messages.timestamp", err))?,
            });
        }
        Ok(messages)
    }

    async fn record_usage(&self, record: &UsageRecord) -> Result<(), DomainError> {
        sqlx::query(
            r#"
            INSERT INTO usage_records (
                id, run_id, agent_name, model, prompt_tokens,
                completion_tokens, total_tokens, cost_usd, created_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        .bind(&record.id)
        .bind(record.run_id.as_uuid())
        .bind(&record.agent_name)
        .bind(&record.model)
        .bind(i64::try_from(record.prompt_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(record.completion_tokens).unwrap_or(i64::MAX))
        .bind(i64::try_from(record.total_tokens).unwrap_or(i64::MAX))
        .bind(record.cost_usd)
        .bind(record.created_at)
        .execute(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to insert usage_record", err))?;

        Ok(())
    }

    async fn load_usage_records(&self, run_id: RunId) -> Result<Vec<UsageRecord>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, agent_name, model, prompt_tokens,
                   completion_tokens, total_tokens, cost_usd, created_at
            FROM usage_records
            WHERE run_id = $1
            ORDER BY created_at ASC
            "#,
        )
        .bind(run_id.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to load usage_records", err))?;

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let prompt_i64: i64 = row
                .try_get("prompt_tokens")
                .map_err(|err| map_sqlx_err("failed to read usage prompt_tokens", err))?;
            let completion_i64: i64 = row
                .try_get("completion_tokens")
                .map_err(|err| map_sqlx_err("failed to read usage completion_tokens", err))?;
            let total_i64: i64 = row
                .try_get("total_tokens")
                .map_err(|err| map_sqlx_err("failed to read usage total_tokens", err))?;
            records.push(UsageRecord {
                id: row
                    .try_get("id")
                    .map_err(|err| map_sqlx_err("failed to read usage id", err))?,
                run_id: RunId::from_uuid(
                    row.try_get("run_id")
                        .map_err(|err| map_sqlx_err("failed to read usage run_id", err))?,
                ),
                agent_name: row
                    .try_get("agent_name")
                    .map_err(|err| map_sqlx_err("failed to read usage agent_name", err))?,
                model: row
                    .try_get("model")
                    .map_err(|err| map_sqlx_err("failed to read usage model", err))?,
                prompt_tokens: u64::try_from(prompt_i64.max(0)).unwrap_or(0),
                completion_tokens: u64::try_from(completion_i64.max(0)).unwrap_or(0),
                total_tokens: u64::try_from(total_i64.max(0)).unwrap_or(0),
                cost_usd: row
                    .try_get("cost_usd")
                    .map_err(|err| map_sqlx_err("failed to read usage cost_usd", err))?,
                created_at: row
                    .try_get("created_at")
                    .map_err(|err| map_sqlx_err("failed to read usage created_at", err))?,
            });
        }
        Ok(records)
    }

    async fn load_usage_analytics(&self) -> Result<UsageAnalytics, DomainError> {
        let totals_row = sqlx::query(
            r#"
            SELECT
                COALESCE(SUM(prompt_tokens), 0)::BIGINT AS prompt_tokens,
                COALESCE(SUM(completion_tokens), 0)::BIGINT AS completion_tokens,
                COALESCE(SUM(total_tokens), 0)::BIGINT AS total_tokens,
                COALESCE(SUM(cost_usd), 0)::DOUBLE PRECISION AS cost_usd,
                COUNT(*)::BIGINT AS call_count
            FROM usage_records
            "#,
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to aggregate usage totals", err))?;

        let total_runs: i64 = sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM runs")
            .fetch_one(&self.pool)
            .await
            .map_err(|err| map_sqlx_err("failed to count runs for analytics", err))?;

        let day_rows = sqlx::query(
            r#"
            SELECT
                TO_CHAR(DATE(created_at), 'YYYY-MM-DD') AS day,
                COALESCE(SUM(prompt_tokens), 0)::BIGINT AS prompt_tokens,
                COALESCE(SUM(completion_tokens), 0)::BIGINT AS completion_tokens,
                COALESCE(SUM(total_tokens), 0)::BIGINT AS total_tokens,
                COALESCE(SUM(cost_usd), 0)::DOUBLE PRECISION AS cost_usd,
                COUNT(*)::BIGINT AS call_count
            FROM usage_records
            GROUP BY DATE(created_at)
            ORDER BY DATE(created_at) ASC
            LIMIT 30
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to aggregate usage by day", err))?;

        let mut by_day = Vec::with_capacity(day_rows.len());
        for row in day_rows {
            by_day.push(DailyUsagePoint {
                date: row.try_get("day").unwrap_or_default(),
                prompt_tokens: u64::try_from(row.try_get::<i64, _>("prompt_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                completion_tokens: u64::try_from(row.try_get::<i64, _>("completion_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                total_tokens: u64::try_from(row.try_get::<i64, _>("total_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                cost_usd: row.try_get::<f64, _>("cost_usd").unwrap_or(0.0),
                call_count: u64::try_from(row.try_get::<i64, _>("call_count").unwrap_or(0).max(0)).unwrap_or(0),
            });
        }

        let agent_rows = sqlx::query(
            r#"
            SELECT
                agent_name,
                COALESCE(SUM(prompt_tokens), 0)::BIGINT AS prompt_tokens,
                COALESCE(SUM(completion_tokens), 0)::BIGINT AS completion_tokens,
                COALESCE(SUM(total_tokens), 0)::BIGINT AS total_tokens,
                COALESCE(SUM(cost_usd), 0)::DOUBLE PRECISION AS cost_usd,
                COUNT(*)::BIGINT AS call_count
            FROM usage_records
            GROUP BY agent_name
            ORDER BY total_tokens DESC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to aggregate usage by agent", err))?;

        let mut by_agent = Vec::with_capacity(agent_rows.len());
        for row in agent_rows {
            by_agent.push(AgentUsageBreakdown {
                agent_name: row.try_get("agent_name").unwrap_or_default(),
                prompt_tokens: u64::try_from(row.try_get::<i64, _>("prompt_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                completion_tokens: u64::try_from(row.try_get::<i64, _>("completion_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                total_tokens: u64::try_from(row.try_get::<i64, _>("total_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                cost_usd: row.try_get::<f64, _>("cost_usd").unwrap_or(0.0),
                call_count: u64::try_from(row.try_get::<i64, _>("call_count").unwrap_or(0).max(0)).unwrap_or(0),
            });
        }

        let model_rows = sqlx::query(
            r#"
            SELECT
                model,
                COALESCE(SUM(prompt_tokens), 0)::BIGINT AS prompt_tokens,
                COALESCE(SUM(completion_tokens), 0)::BIGINT AS completion_tokens,
                COALESCE(SUM(total_tokens), 0)::BIGINT AS total_tokens,
                COALESCE(SUM(cost_usd), 0)::DOUBLE PRECISION AS cost_usd,
                COUNT(*)::BIGINT AS call_count
            FROM usage_records
            GROUP BY model
            ORDER BY cost_usd DESC, total_tokens DESC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to aggregate usage by model", err))?;

        let mut by_model = Vec::with_capacity(model_rows.len());
        for row in model_rows {
            by_model.push(ModelUsageBreakdown {
                model: row.try_get("model").unwrap_or_default(),
                prompt_tokens: u64::try_from(row.try_get::<i64, _>("prompt_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                completion_tokens: u64::try_from(row.try_get::<i64, _>("completion_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                total_tokens: u64::try_from(row.try_get::<i64, _>("total_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                cost_usd: row.try_get::<f64, _>("cost_usd").unwrap_or(0.0),
                call_count: u64::try_from(row.try_get::<i64, _>("call_count").unwrap_or(0).max(0)).unwrap_or(0),
            });
        }

        let run_rows = sqlx::query(
            r#"
            SELECT
                run_id, stage, instructions, prompt_tokens,
                completion_tokens, total_tokens, total_cost_usd, created_at
            FROM runs
            ORDER BY created_at DESC
            LIMIT 50
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| map_sqlx_err("failed to list per-run usage", err))?;

        let mut by_run = Vec::with_capacity(run_rows.len());
        for row in run_rows {
            let run_uuid: Uuid = row
                .try_get("run_id")
                .map_err(|err| map_sqlx_err("failed to read run_id", err))?;
            by_run.push(RunUsageBreakdown {
                run_id: RunId::from_uuid(run_uuid),
                stage: row.try_get("stage").unwrap_or_default(),
                instructions: row.try_get("instructions").ok().flatten(),
                prompt_tokens: u64::try_from(row.try_get::<i64, _>("prompt_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                completion_tokens: u64::try_from(row.try_get::<i64, _>("completion_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                total_tokens: u64::try_from(row.try_get::<i64, _>("total_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                cost_usd: row.try_get::<f64, _>("total_cost_usd").unwrap_or(0.0),
                created_at: row.try_get("created_at").unwrap_or_else(|_| Utc::now()),
            });
        }

        Ok(UsageAnalytics {
            total_prompt_tokens: u64::try_from(totals_row.try_get::<i64, _>("prompt_tokens").unwrap_or(0).max(0)).unwrap_or(0),
            total_completion_tokens: u64::try_from(totals_row.try_get::<i64, _>("completion_tokens").unwrap_or(0).max(0)).unwrap_or(0),
            total_tokens: u64::try_from(totals_row.try_get::<i64, _>("total_tokens").unwrap_or(0).max(0)).unwrap_or(0),
            total_cost_usd: totals_row.try_get::<f64, _>("cost_usd").unwrap_or(0.0),
            total_runs: u64::try_from(total_runs.max(0)).unwrap_or(0),
            total_calls: u64::try_from(totals_row.try_get::<i64, _>("call_count").unwrap_or(0).max(0)).unwrap_or(0),
            by_day,
            by_agent,
            by_model,
            by_run,
        })
    }
}
