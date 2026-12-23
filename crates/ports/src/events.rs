use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sketch_domain::{AgentMessage, RunId, RunStage, TaskId, TokenUsage, UsageRecord};

/// Structured progress event emitted by the workflow engine and tool manager.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkflowEvent {
    RunStarted {
        run_id: RunId,
        workspace_dir: String,
    },
    RunResumed {
        run_id: RunId,
        stage: RunStage,
    },
    StageChanged {
        run_id: RunId,
        from: RunStage,
        to: RunStage,
    },
    TaskStarted {
        run_id: RunId,
        task_id: TaskId,
        attempt: u32,
    },
    TaskCompleted {
        run_id: RunId,
        task_id: TaskId,
        attempt: u32,
    },
    TaskFailed {
        run_id: RunId,
        task_id: TaskId,
        error: String,
    },
    ToolInvoked {
        run_id: RunId,
        task_id: Option<TaskId>,
        tool_name: String,
        success: bool,
        duration_ms: u64,
        error: Option<String>,
    },
    VerificationFinished {
        run_id: RunId,
        passed: bool,
        retry_count: u32,
        feedback: String,
    },
    BudgetUpdated {
        run_id: RunId,
        usage: TokenUsage,
        max_tokens: u64,
    },
    AgentMessageSent {
        message: AgentMessage,
    },
    AgentSpawned {
        run_id: RunId,
        name: String,
        role_key: String,
        description: String,
        is_dynamic: bool,
    },
    ToolCreated {
        run_id: RunId,
        tool_name: String,
        description: String,
        command: String,
        target_roles: Vec<String>,
    },
    UsageRecorded {
        record: UsageRecord,
    },
    RunFinished {
        run_id: RunId,
        stage: RunStage,
        message: Option<String>,
    },
}

/// Hexagonal output port for streaming progress events to CLI, Tauri, or HTTP SSE.
#[async_trait]
pub trait EventSink: Send + Sync {
    async fn emit(&self, event: WorkflowEvent);
}

/// Default no-op sink for headless runs and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopEventSink;

#[async_trait]
impl EventSink for NoopEventSink {
    async fn emit(&self, _event: WorkflowEvent) {}
}
