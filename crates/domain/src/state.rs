use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::ids::{RunId, TaskId};
use crate::plan::ExecutionPlan;
use crate::spec::{FormalSpec, JobRequirements};
use crate::tool::DynamicToolSpec;
use crate::verification::VerificationReport;
use crate::worker::WorkerProfile;

/// Strict workflow lifecycle stage for a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStage {
    Ingested,
    Formalizing,
    Formalized,
    DerivingRequirements,
    RequirementsDerived,
    Planning,
    Planned,
    Executing,
    Verifying,
    Replanning,
    Completed,
    Failed,
    Cancelled,
}

impl RunStage {
    /// Returns whether transitioning from `self` to `next` is permitted.
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        if matches!(next, Self::Failed | Self::Cancelled) {
            return !matches!(self, Self::Completed);
        }

        matches!(
            (self, next),
            // Main forward pipeline
            (Self::Ingested, Self::Formalizing)
                | (Self::Formalizing, Self::Formalized)
                | (Self::Formalized, Self::DerivingRequirements)
                | (Self::DerivingRequirements, Self::RequirementsDerived)
                | (Self::RequirementsDerived, Self::Planning)
                | (Self::Planning, Self::Planned)
                | (Self::Planned, Self::Executing)
                | (Self::Executing, Self::Verifying)
                | (Self::Verifying, Self::Completed)
                // Retry & replan loop
                | (Self::Verifying, Self::Executing)
                | (Self::Verifying, Self::Replanning)
                | (Self::Replanning, Self::Planned)
                | (Self::Replanning, Self::Executing)
                // Resume re-entry from Cancelled/Failed
                | (
                    Self::Cancelled | Self::Failed,
                    Self::Formalizing
                        | Self::DerivingRequirements
                        | Self::Planning
                        | Self::Executing
                        | Self::Verifying
                )
                // Idempotent self-restart on crash recovery
                | (Self::Formalizing, Self::Formalizing)
                | (Self::DerivingRequirements, Self::DerivingRequirements)
                | (Self::Planning, Self::Planning)
                | (Self::Executing, Self::Executing)
                | (Self::Verifying, Self::Verifying)
        )
    }

    /// Returns true if the stage is terminal.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for RunStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Ingested => "ingested",
            Self::Formalizing => "formalizing",
            Self::Formalized => "formalized",
            Self::DerivingRequirements => "deriving_requirements",
            Self::RequirementsDerived => "requirements_derived",
            Self::Planning => "planning",
            Self::Planned => "planned",
            Self::Executing => "executing",
            Self::Verifying => "verifying",
            Self::Replanning => "replanning",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        };
        write!(f, "{s}")
    }
}

impl FromStr for RunStage {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ingested" => Ok(Self::Ingested),
            "formalizing" => Ok(Self::Formalizing),
            "formalized" => Ok(Self::Formalized),
            "deriving_requirements" => Ok(Self::DerivingRequirements),
            "requirements_derived" => Ok(Self::RequirementsDerived),
            "planning" => Ok(Self::Planning),
            "planned" => Ok(Self::Planned),
            "executing" => Ok(Self::Executing),
            "verifying" => Ok(Self::Verifying),
            "replanning" => Ok(Self::Replanning),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(DomainError::ValidationError {
                message: format!("unknown RunStage '{other}'"),
            }),
        }
    }
}

/// Execution status of an individual task inside a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Skipped,
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        };
        write!(f, "{s}")
    }
}

impl FromStr for TaskStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "skipped" => Ok(Self::Skipped),
            other => Err(DomainError::ValidationError {
                message: format!("unknown TaskStatus '{other}'"),
            }),
        }
    }
}

/// Cumulative token accounting for LLM/VLM calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

impl TokenUsage {
    /// Constructs a new `TokenUsage`, computing `total_tokens` as saturating sum.
    #[must_use]
    pub const fn new(prompt_tokens: u64, completion_tokens: u64) -> Self {
        Self {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
        }
    }

    /// Accumulates another `TokenUsage` into `self` with saturating arithmetic.
    pub fn add(&mut self, other: &Self) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self.completion_tokens.saturating_add(other.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
    }
}

/// Guardrails controlling concurrency, retries, image limits, and token budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BudgetConfig {
    pub max_total_tokens: u64,
    pub max_retries: u32,
    pub max_concurrency: usize,
    pub max_worker_steps: usize,
    pub max_image_bytes: usize,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_total_tokens: 200_000,
            max_retries: 3,
            max_concurrency: 4,
            max_worker_steps: 25,
            max_image_bytes: 10 * 1024 * 1024,
        }
    }
}

/// Persisted checkpoint state for a single task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskState {
    pub task_id: TaskId,
    pub status: TaskStatus,
    pub attempt: u32,
    pub output: Option<String>,
    pub error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl TaskState {
    /// Creates a new `Pending` task checkpoint.
    #[must_use]
    pub fn pending(task_id: TaskId) -> Self {
        Self {
            task_id,
            status: TaskStatus::Pending,
            attempt: 0,
            output: None,
            error: None,
            updated_at: Utc::now(),
        }
    }
}

/// Full resumable workflow state persisted at every stage and task transition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: RunId,
    pub stage: RunStage,
    pub image_path: String,
    pub image_media_type: String,
    pub image_base64: String,
    pub workspace_dir: String,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub worker_profiles: Vec<WorkerProfile>,
    #[serde(default)]
    pub dynamic_tools: Vec<DynamicToolSpec>,
    #[serde(default)]
    pub orchestrator_initialized: bool,
    pub budget: BudgetConfig,
    pub token_usage: TokenUsage,
    #[serde(default)]
    pub total_cost_usd: f64,
    pub retry_count: u32,
    pub formal_spec: Option<FormalSpec>,
    pub requirements: Option<JobRequirements>,
    pub plan: Option<ExecutionPlan>,
    pub tasks: BTreeMap<TaskId, TaskState>,
    pub last_verification: Option<VerificationReport>,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl RunState {
    /// Creates a newly ingested `RunState`.
    #[must_use]
    pub fn new(
        run_id: RunId,
        image_path: String,
        image_media_type: String,
        image_base64: String,
        workspace_dir: String,
        budget: BudgetConfig,
    ) -> Self {
        let now = Utc::now();
        Self {
            run_id,
            stage: RunStage::Ingested,
            image_path,
            image_media_type,
            image_base64,
            workspace_dir,
            instructions: None,
            worker_profiles: Vec::new(),
            dynamic_tools: Vec::new(),
            orchestrator_initialized: false,
            budget,
            token_usage: TokenUsage::default(),
            total_cost_usd: 0.0,
            retry_count: 0,
            formal_spec: None,
            requirements: None,
            plan: None,
            tasks: BTreeMap::new(),
            last_verification: None,
            error_message: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// Attaches optional user instructions / target stack constraints to the run.
    #[must_use]
    pub fn with_instructions(mut self, instructions: Option<String>) -> Self {
        self.instructions = instructions
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self
    }

    /// Attaches the worker role profiles participating in this run.
    #[must_use]
    pub fn with_worker_profiles(mut self, profiles: Vec<WorkerProfile>) -> Self {
        self.worker_profiles = profiles;
        self
    }

    /// Validates and performs a state transition, updating `updated_at`.
    pub fn transition_to(&mut self, next: RunStage) -> Result<(), DomainError> {
        if !self.stage.can_transition_to(next) {
            return Err(DomainError::InvalidStateTransition {
                from: self.stage.to_string(),
                to: next.to_string(),
            });
        }
        self.stage = next;
        self.updated_at = Utc::now();
        Ok(())
    }

    /// Initializes `Pending` entries for any plan tasks not yet tracked in `self.tasks`.
    pub fn sync_tasks_with_plan(&mut self, plan: &ExecutionPlan) {
        for task in &plan.tasks {
            self.tasks
                .entry(task.id.clone())
                .or_insert_with(|| TaskState::pending(task.id.clone()));
        }
        self.updated_at = Utc::now();
    }
}

/// Lightweight metadata view returned by `StateStore::list_runs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: RunId,
    pub stage: RunStage,
    pub workspace_dir: String,
    #[serde(default)]
    pub instructions: Option<String>,
    pub token_usage: TokenUsage,
    #[serde(default)]
    pub total_cost_usd: f64,
    pub retry_count: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Persisted artifact record produced during a workflow stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub id: String,
    pub run_id: RunId,
    pub kind: String,
    pub name: String,
    pub content_json: String,
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_valid_state_transitions() {
        let mut state = RunState::new(
            RunId::new(),
            "sketch.png".to_owned(),
            "image/png".to_owned(),
            "AAAA".to_owned(),
            "/tmp/out".to_owned(),
            BudgetConfig::default(),
        );

        assert!(state.transition_to(RunStage::Formalizing).is_ok());
        assert!(state.transition_to(RunStage::Executing).is_err());
        assert!(state.transition_to(RunStage::Formalized).is_ok());
        assert!(state.transition_to(RunStage::DerivingRequirements).is_ok());
        assert!(state.transition_to(RunStage::RequirementsDerived).is_ok());
        assert!(state.transition_to(RunStage::Planning).is_ok());
        assert!(state.transition_to(RunStage::Planned).is_ok());
        assert!(state.transition_to(RunStage::Executing).is_ok());
        assert!(state.transition_to(RunStage::Verifying).is_ok());
        assert!(state.transition_to(RunStage::Completed).is_ok());
        assert!(state.transition_to(RunStage::Cancelled).is_err());
    }
}
