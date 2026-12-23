use async_trait::async_trait;
use sketch_domain::{
    AgentMessage, ArtifactRecord, DomainError, RunId, RunState, RunSummary, TaskState,
    ToolAuditEntry, UsageAnalytics, UsageRecord,
};

/// Hexagonal port for durable run checkpointing, artifacts, and audit logs.
#[async_trait]
pub trait StateStore: Send + Sync {
    /// Persists the full run snapshot and synchronizes task rows.
    async fn save_run(&self, state: &RunState) -> Result<(), DomainError>;

    /// Loads a run snapshot with authoritative per-task checkpoint overlays.
    async fn load_run(&self, run_id: RunId) -> Result<Option<RunState>, DomainError>;

    /// Lists lightweight metadata summaries for stored runs, newest first.
    async fn list_runs(&self) -> Result<Vec<RunSummary>, DomainError>;

    /// Checkpoints a single task state without rewriting all artifacts.
    async fn save_task_state(&self, run_id: RunId, task: &TaskState) -> Result<(), DomainError>;

    /// Persists a stage artifact associated with a run.
    async fn save_artifact(&self, artifact: &ArtifactRecord) -> Result<(), DomainError>;

    /// Loads all artifacts recorded for a run in chronological order.
    async fn load_artifacts(&self, run_id: RunId) -> Result<Vec<ArtifactRecord>, DomainError>;

    /// Appends a tool audit record to the immutable audit trail.
    async fn record_tool_audit(&self, entry: &ToolAuditEntry) -> Result<(), DomainError>;

    /// Loads all tool audit records for a run in chronological order.
    async fn load_tool_audits(&self, run_id: RunId) -> Result<Vec<ToolAuditEntry>, DomainError>;

    /// Persists an inter-agent broker message for diagram replay and auditing.
    async fn record_agent_message(&self, _message: &AgentMessage) -> Result<(), DomainError> {
        Ok(())
    }

    /// Loads persisted inter-agent messages for a run in chronological order.
    async fn load_agent_messages(&self, _run_id: RunId) -> Result<Vec<AgentMessage>, DomainError> {
        Ok(Vec::new())
    }

    /// Persists a per-call token usage and cost record.
    async fn record_usage(&self, _record: &UsageRecord) -> Result<(), DomainError> {
        Ok(())
    }

    /// Loads token usage and cost records for a specific run.
    async fn load_usage_records(&self, _run_id: RunId) -> Result<Vec<UsageRecord>, DomainError> {
        Ok(Vec::new())
    }

    /// Computes aggregated token usage and cost analytics across all runs.
    async fn load_usage_analytics(&self) -> Result<UsageAnalytics, DomainError> {
        Ok(UsageAnalytics::default())
    }
}
