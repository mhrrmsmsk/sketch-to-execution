use std::path::Path;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sketch_domain::{
    AgentMessage, AgentUsageBreakdown, ArtifactRecord, DailyUsagePoint, DomainError,
    ModelUsageBreakdown, RunId, RunStage, RunState, RunSummary, RunUsageBreakdown, TaskId,
    TaskState, TaskStatus, TokenUsage, ToolAuditEntry, UsageAnalytics, UsageRecord,
};
use sketch_ports::StateStore;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use tracing::debug;

/// Embedded SQLite persistence adapter powered by `sqlx`.
#[derive(Clone)]
pub struct SqliteStateStore {
    pool: SqlitePool,
}

impl SqliteStateStore {
    /// Connects to an on-disk SQLite database, creating parent directories and running migrations.
    pub async fn connect(db_path: &Path) -> Result<Self, DomainError> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(|err| {
                    DomainError::StorageError {
                        message: format!(
                            "failed to create database directory '{}': {err}",
                            parent.display()
                        ),
                    }
                })?;
            }
        }

        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("failed to connect to sqlite '{}': {err}", db_path.display()),
            })?;

        let store = Self { pool };
        store.run_migrations().await?;
        Ok(store)
    }

    /// Connects to an isolated in-memory SQLite database (single connection to preserve state).
    pub async fn connect_in_memory() -> Result<Self, DomainError> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|err| DomainError::StorageError {
                message: format!("invalid in-memory sqlite URI: {err}"),
            })?
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("failed to open in-memory sqlite: {err}"),
            })?;

        let store = Self { pool };
        store.run_migrations().await?;
        Ok(store)
    }

    async fn run_migrations(&self) -> Result<(), DomainError> {
        sqlx::migrate!("./migrations")
            .run(&self.pool)
            .await
            .map_err(|err| DomainError::StorageError {
                message: format!("failed to run sqlite migrations: {err}"),
            })?;
        Ok(())
    }
}

fn parse_dt(raw: &str) -> Result<DateTime<Utc>, DomainError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|err| DomainError::StorageError {
            message: format!("invalid RFC3339 timestamp '{raw}': {err}"),
        })
}

fn map_sqlx_err(context: &str, err: sqlx::Error) -> DomainError {
    DomainError::StorageError {
        message: format!("{context}: {err}"),
    }
}

#[async_trait]
impl StateStore for SqliteStateStore {
    async fn save_run(&self, state: &RunState) -> Result<(), DomainError> {
        let state_json = serde_json::to_string(state).map_err(|err| DomainError::StorageError {
            message: format!("failed to serialize RunState: {err}"),
        })?;
        let run_id_str = state.run_id.to_string();
        let stage_str = state.stage.to_string();
        let created_at = state.created_at.to_rfc3339();
        let updated_at = state.updated_at.to_rfc3339();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| map_sqlx_err("failed to begin save_run tx", e))?;

        sqlx::query(
            r#"
            INSERT INTO runs (
                run_id, stage, workspace_dir, prompt_tokens, completion_tokens,
                total_tokens, retry_count, state_json, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(run_id) DO UPDATE SET
                stage = excluded.stage,
                workspace_dir = excluded.workspace_dir,
                prompt_tokens = excluded.prompt_tokens,
                completion_tokens = excluded.completion_tokens,
                total_tokens = excluded.total_tokens,
                retry_count = excluded.retry_count,
                state_json = excluded.state_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&run_id_str)
        .bind(&stage_str)
        .bind(&state.workspace_dir)
        .bind(state.token_usage.prompt_tokens as i64)
        .bind(state.token_usage.completion_tokens as i64)
        .bind(state.token_usage.total_tokens as i64)
        .bind(i64::from(state.retry_count))
        .bind(&state_json)
        .bind(&created_at)
        .bind(&updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sqlx_err("failed to upsert run row", e))?;

        for task in state.tasks.values() {
            sqlx::query(
                r#"
                INSERT INTO tasks (run_id, task_id, status, attempt, output, error, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(run_id, task_id) DO UPDATE SET
                    status = excluded.status,
                    attempt = excluded.attempt,
                    output = excluded.output,
                    error = excluded.error,
                    updated_at = excluded.updated_at
                "#,
            )
            .bind(&run_id_str)
            .bind(task.task_id.as_str())
            .bind(task.status.to_string())
            .bind(i64::from(task.attempt))
            .bind(&task.output)
            .bind(&task.error)
            .bind(task.updated_at.to_rfc3339())
            .execute(&mut *tx)
            .await
            .map_err(|e| map_sqlx_err("failed to upsert task row", e))?;
        }

        tx.commit()
            .await
            .map_err(|e| map_sqlx_err("failed to commit save_run tx", e))?;

        debug!(run_id = %run_id_str, stage = %stage_str, "saved run checkpoint");
        Ok(())
    }

    async fn load_run(&self, run_id: RunId) -> Result<Option<RunState>, DomainError> {
        let run_id_str = run_id.to_string();
        let row = sqlx::query("SELECT state_json FROM runs WHERE run_id = ?1")
            .bind(&run_id_str)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| map_sqlx_err("failed to load run row", e))?;

        let Some(row) = row else {
            return Ok(None);
        };

        let state_json: String = row
            .try_get("state_json")
            .map_err(|e| map_sqlx_err("failed to read state_json column", e))?;
        let mut state: RunState =
            serde_json::from_str(&state_json).map_err(|err| DomainError::StorageError {
                message: format!("failed to deserialize RunState: {err}"),
            })?;

        // Overlay authoritative per-task checkpoint rows on top of state_json.
        let task_rows = sqlx::query(
            "SELECT task_id, status, attempt, output, error, updated_at FROM tasks WHERE run_id = ?1",
        )
        .bind(&run_id_str)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to load task checkpoints", e))?;

        for task_row in task_rows {
            let task_id_str: String = task_row
                .try_get("task_id")
                .map_err(|e| map_sqlx_err("failed to read task_id", e))?;
            let status_str: String = task_row
                .try_get("status")
                .map_err(|e| map_sqlx_err("failed to read status", e))?;
            let attempt_i64: i64 = task_row
                .try_get("attempt")
                .map_err(|e| map_sqlx_err("failed to read attempt", e))?;
            let output: Option<String> = task_row
                .try_get("output")
                .map_err(|e| map_sqlx_err("failed to read output", e))?;
            let error: Option<String> = task_row
                .try_get("error")
                .map_err(|e| map_sqlx_err("failed to read error", e))?;
            let updated_at_raw: String = task_row
                .try_get("updated_at")
                .map_err(|e| map_sqlx_err("failed to read task updated_at", e))?;

            let task_id = TaskId::new(task_id_str);
            let task_state = TaskState {
                task_id: task_id.clone(),
                status: TaskStatus::from_str(&status_str)?,
                attempt: u32::try_from(attempt_i64.max(0)).unwrap_or(u32::MAX),
                output,
                error,
                updated_at: parse_dt(&updated_at_raw)?,
            };
            state.tasks.insert(task_id, task_state);
        }

        Ok(Some(state))
    }

    async fn list_runs(&self) -> Result<Vec<RunSummary>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT run_id, stage, workspace_dir, prompt_tokens, completion_tokens,
                   total_tokens, retry_count, state_json, created_at, updated_at
            FROM runs
            ORDER BY created_at DESC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to list runs", e))?;

        let mut summaries = Vec::with_capacity(rows.len());
        for row in rows {
            let run_id_str: String = row
                .try_get("run_id")
                .map_err(|e| map_sqlx_err("failed to read run_id", e))?;
            let stage_str: String = row
                .try_get("stage")
                .map_err(|e| map_sqlx_err("failed to read stage", e))?;
            let workspace_dir: String = row
                .try_get("workspace_dir")
                .map_err(|e| map_sqlx_err("failed to read workspace_dir", e))?;
            let prompt_tokens: i64 = row
                .try_get("prompt_tokens")
                .map_err(|e| map_sqlx_err("failed to read prompt_tokens", e))?;
            let completion_tokens: i64 = row
                .try_get("completion_tokens")
                .map_err(|e| map_sqlx_err("failed to read completion_tokens", e))?;
            let total_tokens: i64 = row
                .try_get("total_tokens")
                .map_err(|e| map_sqlx_err("failed to read total_tokens", e))?;
            let retry_count: i64 = row
                .try_get("retry_count")
                .map_err(|e| map_sqlx_err("failed to read retry_count", e))?;
            let state_json: String = row
                .try_get("state_json")
                .map_err(|e| map_sqlx_err("failed to read state_json", e))?;
            let instructions = serde_json::from_str::<serde_json::Value>(&state_json)
                .ok()
                .and_then(|v| {
                    v.get("instructions")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                });
            let total_cost_usd = serde_json::from_str::<serde_json::Value>(&state_json)
                .ok()
                .and_then(|v| v.get("total_cost_usd").and_then(serde_json::Value::as_f64))
                .unwrap_or(0.0);
            let created_raw: String = row
                .try_get("created_at")
                .map_err(|e| map_sqlx_err("failed to read created_at", e))?;
            let updated_raw: String = row
                .try_get("updated_at")
                .map_err(|e| map_sqlx_err("failed to read updated_at", e))?;

            summaries.push(RunSummary {
                run_id: RunId::from_str(&run_id_str)?,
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
                created_at: parse_dt(&created_raw)?,
                updated_at: parse_dt(&updated_raw)?,
            });
        }

        Ok(summaries)
    }

    async fn save_task_state(&self, run_id: RunId, task: &TaskState) -> Result<(), DomainError> {
        let run_id_str = run_id.to_string();
        let updated_at = task.updated_at.to_rfc3339();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| map_sqlx_err("failed to begin save_task_state tx", e))?;

        sqlx::query(
            r#"
            INSERT INTO tasks (run_id, task_id, status, attempt, output, error, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(run_id, task_id) DO UPDATE SET
                status = excluded.status,
                attempt = excluded.attempt,
                output = excluded.output,
                error = excluded.error,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&run_id_str)
        .bind(task.task_id.as_str())
        .bind(task.status.to_string())
        .bind(i64::from(task.attempt))
        .bind(&task.output)
        .bind(&task.error)
        .bind(&updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_sqlx_err("failed to upsert task checkpoint", e))?;

        sqlx::query("UPDATE runs SET updated_at = ?1 WHERE run_id = ?2")
            .bind(&updated_at)
            .bind(&run_id_str)
            .execute(&mut *tx)
            .await
            .map_err(|e| map_sqlx_err("failed to update run timestamp", e))?;

        tx.commit()
            .await
            .map_err(|e| map_sqlx_err("failed to commit save_task_state tx", e))?;

        Ok(())
    }

    async fn save_artifact(&self, artifact: &ArtifactRecord) -> Result<(), DomainError> {
        sqlx::query(
            r#"
            INSERT INTO artifacts (id, run_id, kind, name, content_json, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                name = excluded.name,
                content_json = excluded.content_json
            "#,
        )
        .bind(&artifact.id)
        .bind(artifact.run_id.to_string())
        .bind(&artifact.kind)
        .bind(&artifact.name)
        .bind(&artifact.content_json)
        .bind(artifact.created_at.to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to save artifact", e))?;

        Ok(())
    }

    async fn load_artifacts(&self, run_id: RunId) -> Result<Vec<ArtifactRecord>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, kind, name, content_json, created_at
            FROM artifacts
            WHERE run_id = ?1
            ORDER BY created_at ASC
            "#,
        )
        .bind(run_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to load artifacts", e))?;

        let mut artifacts = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row
                .try_get("id")
                .map_err(|e| map_sqlx_err("failed to read artifact id", e))?;
            let run_id_str: String = row
                .try_get("run_id")
                .map_err(|e| map_sqlx_err("failed to read artifact run_id", e))?;
            let kind: String = row
                .try_get("kind")
                .map_err(|e| map_sqlx_err("failed to read artifact kind", e))?;
            let name: String = row
                .try_get("name")
                .map_err(|e| map_sqlx_err("failed to read artifact name", e))?;
            let content_json: String = row
                .try_get("content_json")
                .map_err(|e| map_sqlx_err("failed to read artifact content_json", e))?;
            let created_raw: String = row
                .try_get("created_at")
                .map_err(|e| map_sqlx_err("failed to read artifact created_at", e))?;

            artifacts.push(ArtifactRecord {
                id,
                run_id: RunId::from_str(&run_id_str)?,
                kind,
                name,
                content_json,
                created_at: parse_dt(&created_raw)?,
            });
        }

        Ok(artifacts)
    }

    async fn record_tool_audit(&self, entry: &ToolAuditEntry) -> Result<(), DomainError> {
        sqlx::query(
            r#"
            INSERT INTO tool_audit_logs (
                id, run_id, task_id, tool_name, arguments_json,
                success, output_preview, error, duration_ms, timestamp
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
        )
        .bind(&entry.id)
        .bind(entry.run_id.to_string())
        .bind(entry.task_id.as_ref().map(TaskId::as_str))
        .bind(&entry.tool_name)
        .bind(&entry.arguments_json)
        .bind(if entry.success { 1i64 } else { 0i64 })
        .bind(&entry.output_preview)
        .bind(&entry.error)
        .bind(entry.duration_ms as i64)
        .bind(entry.timestamp.to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to insert tool audit entry", e))?;

        Ok(())
    }

    async fn load_tool_audits(&self, run_id: RunId) -> Result<Vec<ToolAuditEntry>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, task_id, tool_name, arguments_json,
                   success, output_preview, error, duration_ms, timestamp
            FROM tool_audit_logs
            WHERE run_id = ?1
            ORDER BY timestamp ASC
            "#,
        )
        .bind(run_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to load tool audit logs", e))?;

        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row
                .try_get("id")
                .map_err(|e| map_sqlx_err("failed to read audit id", e))?;
            let run_id_str: String = row
                .try_get("run_id")
                .map_err(|e| map_sqlx_err("failed to read audit run_id", e))?;
            let task_id_opt: Option<String> = row
                .try_get("task_id")
                .map_err(|e| map_sqlx_err("failed to read audit task_id", e))?;
            let tool_name: String = row
                .try_get("tool_name")
                .map_err(|e| map_sqlx_err("failed to read audit tool_name", e))?;
            let arguments_json: String = row
                .try_get("arguments_json")
                .map_err(|e| map_sqlx_err("failed to read audit arguments_json", e))?;
            let success_int: i64 = row
                .try_get("success")
                .map_err(|e| map_sqlx_err("failed to read audit success", e))?;
            let output_preview: String = row
                .try_get("output_preview")
                .map_err(|e| map_sqlx_err("failed to read audit output_preview", e))?;
            let error: Option<String> = row
                .try_get("error")
                .map_err(|e| map_sqlx_err("failed to read audit error", e))?;
            let duration_i64: i64 = row
                .try_get("duration_ms")
                .map_err(|e| map_sqlx_err("failed to read audit duration_ms", e))?;
            let timestamp_raw: String = row
                .try_get("timestamp")
                .map_err(|e| map_sqlx_err("failed to read audit timestamp", e))?;

            entries.push(ToolAuditEntry {
                id,
                run_id: RunId::from_str(&run_id_str)?,
                task_id: task_id_opt.map(TaskId::new),
                tool_name,
                arguments_json,
                success: success_int != 0,
                output_preview,
                error,
                duration_ms: u64::try_from(duration_i64.max(0)).unwrap_or(0),
                timestamp: parse_dt(&timestamp_raw)?,
            });
        }

        Ok(entries)
    }

    async fn record_agent_message(&self, message: &AgentMessage) -> Result<(), DomainError> {
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO agent_messages (
                id, run_id, from_agent, to_agent, topic, summary, payload_preview, timestamp
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            "#,
        )
        .bind(&message.id)
        .bind(message.run_id.to_string())
        .bind(&message.from_agent)
        .bind(&message.to_agent)
        .bind(&message.topic)
        .bind(&message.summary)
        .bind(&message.payload_preview)
        .bind(message.timestamp.to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to insert agent_message", e))?;
        Ok(())
    }

    async fn load_agent_messages(&self, run_id: RunId) -> Result<Vec<AgentMessage>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, from_agent, to_agent, topic, summary, payload_preview, timestamp
            FROM agent_messages
            WHERE run_id = ?1
            ORDER BY timestamp ASC
            "#,
        )
        .bind(run_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to load agent_messages", e))?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let run_id_str: String = row
                .try_get("run_id")
                .map_err(|e| map_sqlx_err("failed to read run_id", e))?;
            let ts_raw: String = row
                .try_get("timestamp")
                .map_err(|e| map_sqlx_err("failed to read timestamp", e))?;
            out.push(AgentMessage {
                id: row
                    .try_get("id")
                    .map_err(|e| map_sqlx_err("failed to read id", e))?,
                run_id: RunId::from_str(&run_id_str)?,
                from_agent: row
                    .try_get("from_agent")
                    .map_err(|e| map_sqlx_err("failed to read from_agent", e))?,
                to_agent: row
                    .try_get("to_agent")
                    .map_err(|e| map_sqlx_err("failed to read to_agent", e))?,
                topic: row
                    .try_get("topic")
                    .map_err(|e| map_sqlx_err("failed to read topic", e))?,
                summary: row
                    .try_get("summary")
                    .map_err(|e| map_sqlx_err("failed to read summary", e))?,
                payload_preview: row
                    .try_get("payload_preview")
                    .map_err(|e| map_sqlx_err("failed to read payload_preview", e))?,
                timestamp: parse_dt(&ts_raw)?,
            });
        }
        Ok(out)
    }

    async fn record_usage(&self, record: &UsageRecord) -> Result<(), DomainError> {
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO usage_records (
                id, run_id, agent_name, model, prompt_tokens,
                completion_tokens, total_tokens, cost_usd, created_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            "#,
        )
        .bind(&record.id)
        .bind(record.run_id.to_string())
        .bind(&record.agent_name)
        .bind(&record.model)
        .bind(record.prompt_tokens as i64)
        .bind(record.completion_tokens as i64)
        .bind(record.total_tokens as i64)
        .bind(record.cost_usd)
        .bind(record.created_at.to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to insert usage_record", e))?;
        Ok(())
    }

    async fn load_usage_records(&self, run_id: RunId) -> Result<Vec<UsageRecord>, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, agent_name, model, prompt_tokens,
                   completion_tokens, total_tokens, cost_usd, created_at
            FROM usage_records
            WHERE run_id = ?1
            ORDER BY created_at ASC
            "#,
        )
        .bind(run_id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to load usage_records", e))?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let run_id_str: String = row
                .try_get("run_id")
                .map_err(|e| map_sqlx_err("failed to read run_id", e))?;
            let created_raw: String = row
                .try_get("created_at")
                .map_err(|e| map_sqlx_err("failed to read created_at", e))?;
            out.push(UsageRecord {
                id: row
                    .try_get("id")
                    .map_err(|e| map_sqlx_err("failed to read id", e))?,
                run_id: RunId::from_str(&run_id_str)?,
                agent_name: row
                    .try_get("agent_name")
                    .map_err(|e| map_sqlx_err("failed to read agent_name", e))?,
                model: row
                    .try_get("model")
                    .map_err(|e| map_sqlx_err("failed to read model", e))?,
                prompt_tokens: u64::try_from(row.try_get::<i64, _>("prompt_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                completion_tokens: u64::try_from(row.try_get::<i64, _>("completion_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                total_tokens: u64::try_from(row.try_get::<i64, _>("total_tokens").unwrap_or(0).max(0)).unwrap_or(0),
                cost_usd: row.try_get::<f64, _>("cost_usd").unwrap_or(0.0),
                created_at: parse_dt(&created_raw)?,
            });
        }
        Ok(out)
    }

    async fn load_usage_analytics(&self) -> Result<UsageAnalytics, DomainError> {
        let rows = sqlx::query(
            r#"
            SELECT agent_name, model, prompt_tokens, completion_tokens, total_tokens, cost_usd, created_at
            FROM usage_records
            ORDER BY created_at ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| map_sqlx_err("failed to load usage_records for analytics", e))?;

        let mut analytics = UsageAnalytics::default();
        let mut by_day: std::collections::BTreeMap<String, DailyUsagePoint> =
            std::collections::BTreeMap::new();
        let mut by_agent: std::collections::BTreeMap<String, AgentUsageBreakdown> =
            std::collections::BTreeMap::new();
        let mut by_model: std::collections::BTreeMap<String, ModelUsageBreakdown> =
            std::collections::BTreeMap::new();

        for row in rows {
            let agent_name: String = row.try_get("agent_name").unwrap_or_default();
            let model: String = row.try_get("model").unwrap_or_default();
            let prompt = u64::try_from(row.try_get::<i64, _>("prompt_tokens").unwrap_or(0).max(0)).unwrap_or(0);
            let completion = u64::try_from(row.try_get::<i64, _>("completion_tokens").unwrap_or(0).max(0)).unwrap_or(0);
            let total = u64::try_from(row.try_get::<i64, _>("total_tokens").unwrap_or(0).max(0)).unwrap_or(0);
            let cost = row.try_get::<f64, _>("cost_usd").unwrap_or(0.0);
            let created_raw: String = row.try_get("created_at").unwrap_or_default();
            let day = created_raw.chars().take(10).collect::<String>();

            analytics.total_prompt_tokens = analytics.total_prompt_tokens.saturating_add(prompt);
            analytics.total_completion_tokens =
                analytics.total_completion_tokens.saturating_add(completion);
            analytics.total_tokens = analytics.total_tokens.saturating_add(total);
            analytics.total_cost_usd += cost;
            analytics.total_calls = analytics.total_calls.saturating_add(1);

            let d = by_day.entry(day.clone()).or_insert_with(|| DailyUsagePoint {
                date: day,
                ..DailyUsagePoint::default()
            });
            d.prompt_tokens = d.prompt_tokens.saturating_add(prompt);
            d.completion_tokens = d.completion_tokens.saturating_add(completion);
            d.total_tokens = d.total_tokens.saturating_add(total);
            d.cost_usd += cost;
            d.call_count = d.call_count.saturating_add(1);

            let a = by_agent
                .entry(agent_name.clone())
                .or_insert_with(|| AgentUsageBreakdown {
                    agent_name,
                    ..AgentUsageBreakdown::default()
                });
            a.prompt_tokens = a.prompt_tokens.saturating_add(prompt);
            a.completion_tokens = a.completion_tokens.saturating_add(completion);
            a.total_tokens = a.total_tokens.saturating_add(total);
            a.cost_usd += cost;
            a.call_count = a.call_count.saturating_add(1);

            let m = by_model
                .entry(model.clone())
                .or_insert_with(|| ModelUsageBreakdown {
                    model,
                    ..ModelUsageBreakdown::default()
                });
            m.prompt_tokens = m.prompt_tokens.saturating_add(prompt);
            m.completion_tokens = m.completion_tokens.saturating_add(completion);
            m.total_tokens = m.total_tokens.saturating_add(total);
            m.cost_usd += cost;
            m.call_count = m.call_count.saturating_add(1);
        }

        let runs = self.list_runs().await?;
        analytics.total_runs = runs.len() as u64;
        analytics.by_day = by_day.into_values().collect();
        let mut agent_vec: Vec<_> = by_agent.into_values().collect();
        agent_vec.sort_by_key(|a| std::cmp::Reverse(a.total_tokens));
        analytics.by_agent = agent_vec;
        let mut model_vec: Vec<_> = by_model.into_values().collect();
        model_vec.sort_by_key(|m| std::cmp::Reverse(m.total_tokens));
        analytics.by_model = model_vec;
        analytics.by_run = runs
            .into_iter()
            .map(|r| RunUsageBreakdown {
                run_id: r.run_id,
                stage: r.stage.to_string(),
                instructions: r.instructions,
                prompt_tokens: r.token_usage.prompt_tokens,
                completion_tokens: r.token_usage.completion_tokens,
                total_tokens: r.token_usage.total_tokens,
                cost_usd: r.total_cost_usd,
                created_at: r.created_at,
            })
            .collect();

        Ok(analytics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sketch_domain::BudgetConfig;

    #[tokio::test]
    async fn sqlite_roundtrip_task_overlay_artifacts_and_audits() -> Result<(), DomainError> {
        let store = SqliteStateStore::connect_in_memory().await?;
        let run_id = RunId::new();
        let state = RunState::new(
            run_id,
            "sketch.png".to_owned(),
            "image/png".to_owned(),
            "iVBORw0KGgo=".to_owned(),
            "/tmp/workspace".to_owned(),
            BudgetConfig::default(),
        );

        store.save_run(&state).await?;

        let mut task = TaskState::pending(TaskId::new("task-1"));
        task.status = TaskStatus::Completed;
        task.attempt = 2;
        task.output = Some("done".to_owned());
        store.save_task_state(run_id, &task).await?;

        let loaded = store.load_run(run_id).await?;
        let Some(loaded_state) = loaded else {
            return Err(DomainError::NotFound {
                entity: "run".to_owned(),
                id: run_id.to_string(),
            });
        };
        assert_eq!(
            loaded_state
                .tasks
                .get(&TaskId::new("task-1"))
                .map(|t| t.status),
            Some(TaskStatus::Completed)
        );
        assert_eq!(store.list_runs().await?.len(), 1);

        let artifact = ArtifactRecord {
            id: "art-1".to_owned(),
            run_id,
            kind: "formal_spec".to_owned(),
            name: "spec.json".to_owned(),
            content_json: "{}".to_owned(),
            created_at: Utc::now(),
        };
        store.save_artifact(&artifact).await?;
        assert_eq!(store.load_artifacts(run_id).await?.len(), 1);

        let audit = ToolAuditEntry {
            id: "aud-1".to_owned(),
            run_id,
            task_id: Some(TaskId::new("task-1")),
            tool_name: "write_file".to_owned(),
            arguments_json: r#"{"path":"a.txt"}"#.to_owned(),
            success: true,
            output_preview: "wrote 10 bytes".to_owned(),
            error: None,
            duration_ms: 4,
            timestamp: Utc::now(),
        };
        store.record_tool_audit(&audit).await?;
        assert_eq!(store.load_tool_audits(run_id).await?.len(), 1);
        Ok(())
    }
}
