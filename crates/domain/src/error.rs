use thiserror::Error;

/// Core error type shared across the hexagonal workspace.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error("invalid sketch image: {reason}")]
    InvalidImage { reason: String },

    #[error("sketch image too large: {size_bytes} bytes exceeds limit of {max_bytes} bytes")]
    ImageTooLarge {
        size_bytes: usize,
        max_bytes: usize,
    },

    #[error("execution plan contains no tasks")]
    EmptyPlan,

    #[error("duplicate task id in execution plan: {task_id}")]
    DuplicateTaskId { task_id: String },

    #[error("task '{task_id}' depends on unknown task '{dependency_id}'")]
    UnknownDependency {
        task_id: String,
        dependency_id: String,
    },

    #[error("cycle detected in execution plan involving tasks: {cycle_nodes:?}")]
    CycleDetected { cycle_nodes: Vec<String> },

    #[error("invalid run state transition from '{from}' to '{to}'")]
    InvalidStateTransition { from: String, to: String },

    #[error("token budget exceeded: used {used_tokens} tokens, limit is {max_tokens}")]
    BudgetExceeded { used_tokens: u64, max_tokens: u64 },

    #[error("maximum retries exceeded: {retries} of {max_retries}")]
    MaxRetriesExceeded { retries: u32, max_retries: u32 },

    #[error("sandbox violation: {reason}")]
    SandboxViolation { reason: String },

    #[error("tool '{tool}' failed: {message}")]
    ToolError { tool: String, message: String },

    #[error("llm error (retryable={retryable}): {message}")]
    LlmError { message: String, retryable: bool },

    #[error("storage error: {message}")]
    StorageError { message: String },

    #[error("validation error: {message}")]
    ValidationError { message: String },

    #[error("{entity} not found: {id}")]
    NotFound { entity: String, id: String },

    #[error("workflow cancelled")]
    Cancelled,
}
