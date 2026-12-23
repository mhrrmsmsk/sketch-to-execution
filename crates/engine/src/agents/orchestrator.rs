use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sketch_domain::{
    DomainError, ExecutionPlan, RunId, RunState, TaskId, TaskNode, TaskState, TaskStatus,
    TokenUsage, WorkerProfile,
};
use sketch_ports::{
    complete_structured_with_model, EventSink, LlmClient, LlmMessage, LlmRequest, MessageBroker,
    ModelKind, StateStore, ToolExecutor, WorkflowEvent,
};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, instrument, warn, Instrument};
use uuid::Uuid;

use crate::agents::worker::WorkerAgent;
use crate::budget::BudgetTracker;
use crate::workflow::{publish_agent_message, record_agent_usage};

const TEAM_SYSTEM_PROMPT: &str = include_str!("../../../../prompts/orchestrator_team.md");
const ALLOWED_BUILTIN_TOOLS: [&str; 4] = ["read_file", "write_file", "list_dir", "run_command"];

/// Dynamic worker role proposal emitted by `OrchestratorAgent` ("Main Brain").
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DynamicAgentSpec {
    pub name: String,
    pub role_key: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub max_steps: Option<usize>,
}

/// Maps a planned `task_id` to the `role_key` assigned by `OrchestratorAgent`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskRoleAssignment {
    pub task_id: String,
    pub role_key: String,
}

/// Output of `OrchestratorAgent::design_team`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct TeamDesign {
    #[serde(default)]
    pub new_agents: Vec<DynamicAgentSpec>,
    #[serde(default)]
    pub task_assignments: Vec<TaskRoleAssignment>,
}

/// Resolves DAG topological waves, dynamically designs specialized worker teams,
/// dispatches stateless `WorkerAgent` tasks concurrently under a `Semaphore`,
/// and publishes inter-agent messages over the configured `MessageBroker`.
pub struct OrchestratorAgent {
    llm: Arc<dyn LlmClient>,
    tool_executor: Arc<dyn ToolExecutor>,
    store: Arc<dyn StateStore>,
    sink: Arc<dyn EventSink>,
    broker: Arc<dyn MessageBroker>,
    max_concurrency: usize,
    max_worker_steps: usize,
    max_schema_repairs: usize,
}

impl OrchestratorAgent {
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        llm: Arc<dyn LlmClient>,
        tool_executor: Arc<dyn ToolExecutor>,
        store: Arc<dyn StateStore>,
        sink: Arc<dyn EventSink>,
        broker: Arc<dyn MessageBroker>,
        max_concurrency: usize,
        max_worker_steps: usize,
        max_schema_repairs: usize,
    ) -> Self {
        Self {
            llm,
            tool_executor,
            store,
            sink,
            broker,
            max_concurrency: max_concurrency.max(1),
            max_worker_steps: max_worker_steps.max(1),
            max_schema_repairs,
        }
    }

    /// Asks the Orchestrator ("Main Brain") to dynamically create specialized agents
    /// for the project and assign every task to an existing or newly spawned `role_key`.
    pub async fn design_team(
        &self,
        state: &mut RunState,
        cancel: CancellationToken,
    ) -> Result<(Vec<WorkerProfile>, TokenUsage, String), DomainError> {
        let Some(plan) = state.plan.clone() else {
            return Ok((Vec::new(), TokenUsage::default(), String::new()));
        };

        let spec_json = state
            .formal_spec
            .as_ref()
            .and_then(|s| serde_json::to_string_pretty(s).ok())
            .unwrap_or_else(|| "{}".to_owned());
        let req_json = state
            .requirements
            .as_ref()
            .and_then(|r| serde_json::to_string_pretty(r).ok())
            .unwrap_or_else(|| "{}".to_owned());
        let plan_json = serde_json::to_string_pretty(&plan).unwrap_or_else(|_| "{}".to_owned());
        let existing_roles: Vec<String> = state
            .worker_profiles
            .iter()
            .map(|p| format!("{} ({})", p.role_key, p.name))
            .collect();

        let prompt = format!(
            "Design the optimal worker team for this project.\n\n\
             FormalSpec:\n{spec_json}\n\n\
             JobRequirements:\n{req_json}\n\n\
             ExecutionPlan:\n{plan_json}\n\n\
             ExistingRoles: {existing_roles:?}"
        );

        let request = LlmRequest::new(
            ModelKind::Text,
            vec![
                LlmMessage::system(TEAM_SYSTEM_PROMPT),
                LlmMessage::user(prompt),
            ],
        );

        let (design, usage, model) = complete_structured_with_model::<TeamDesign>(
            self.llm.as_ref(),
            request,
            "TeamDesign",
            self.max_schema_repairs,
            cancel,
        )
        .await?;

        let now = Utc::now();
        let mut spawned = Vec::new();
        for spec in design.new_agents.into_iter().take(4) {
            let role_key = spec.role_key.trim().to_ascii_lowercase();
            let name = spec.name.trim().to_owned();
            if role_key.is_empty() || name.is_empty() {
                continue;
            }
            if state.worker_profiles.iter().any(|p| p.role_key == role_key) {
                continue;
            }

            let filtered_tools: Vec<String> = spec
                .allowed_tools
                .into_iter()
                .filter(|t| ALLOWED_BUILTIN_TOOLS.contains(&t.as_str()))
                .collect();
            let allowed_tools = if filtered_tools.is_empty() {
                ALLOWED_BUILTIN_TOOLS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect()
            } else {
                filtered_tools
            };

            let profile = WorkerProfile {
                id: Uuid::now_v7(),
                name,
                role_key,
                description: spec.description.trim().to_owned(),
                system_prompt: spec.system_prompt.trim().to_owned(),
                model_override: None,
                allowed_tools,
                max_steps: spec.max_steps.unwrap_or(self.max_worker_steps).clamp(1, 50),
                is_dynamic: true,
                created_at: now,
                updated_at: now,
            };
            state.worker_profiles.push(profile.clone());
            spawned.push(profile);
        }

        let valid_roles: HashSet<String> = state
            .worker_profiles
            .iter()
            .map(|p| p.role_key.clone())
            .collect();

        if let Some(plan_mut) = state.plan.as_mut() {
            for assignment in design.task_assignments {
                let role_key = assignment.role_key.trim().to_ascii_lowercase();
                if !valid_roles.contains(&role_key) {
                    continue;
                }
                if let Some(task) = plan_mut
                    .tasks
                    .iter_mut()
                    .find(|t| t.id.as_str() == assignment.task_id.trim())
                {
                    task.assigned_role = Some(role_key);
                }
            }
        }
        state.updated_at = now;

        Ok((spawned, usage, model))
    }

    /// Resets only the specified failed tasks and their transitive dependents back to `Pending`.
    pub fn reset_tasks_for_retry(state: &mut RunState, failed_task_ids: &[TaskId]) {
        let Some(plan) = state.plan.as_ref() else {
            return;
        };

        let roots: Vec<TaskId> = if failed_task_ids.is_empty() {
            plan.tasks.iter().map(|t| t.id.clone()).collect()
        } else {
            failed_task_ids.to_vec()
        };

        let affected: HashSet<TaskId> = plan.dependents_closure(&roots);
        let now = Utc::now();
        for task_id in affected {
            let entry = state
                .tasks
                .entry(task_id.clone())
                .or_insert_with(|| TaskState::pending(task_id));
            entry.status = TaskStatus::Pending;
            entry.error = None;
            entry.updated_at = now;
        }
        state.updated_at = now;
    }

    /// Executes all non-completed tasks in the plan respecting dependencies and concurrency cap.
    #[instrument(skip(self, state, budget, feedback, cancel), fields(run_id = %state.run_id, stage = %state.stage))]
    pub async fn execute_plan(
        &self,
        state: &mut RunState,
        budget: &BudgetTracker,
        feedback: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(), DomainError> {
        let plan: ExecutionPlan = state.plan.clone().ok_or(DomainError::EmptyPlan)?;
        plan.validate()?;
        state.sync_tasks_with_plan(&plan);

        // On resume after crash/cancellation/failure, any task stuck in `Running` or `Failed`
        // must be re-queued as `Pending` so it is retried cleanly.
        let now = Utc::now();
        for task_state in state.tasks.values_mut() {
            if matches!(task_state.status, TaskStatus::Running | TaskStatus::Failed) {
                task_state.status = TaskStatus::Pending;
                task_state.error = None;
                task_state.updated_at = now;
            }
        }
        self.store.save_run(state).await?;

        let run_id: RunId = state.run_id;
        let semaphore = Arc::new(Semaphore::new(self.max_concurrency));
        let mut join_set = JoinSet::new();
        let mut first_error: Option<DomainError> = None;

        loop {
            if cancel.is_cancelled() && first_error.is_none() {
                first_error = Some(DomainError::Cancelled);
            }

            if first_error.is_none() {
                let statuses: HashMap<TaskId, TaskStatus> = state
                    .tasks
                    .iter()
                    .map(|(k, v)| (k.clone(), v.status))
                    .collect();

                let ready_nodes: Vec<TaskNode> = plan
                    .ready_tasks(&statuses)
                    .into_iter()
                    .cloned()
                    .collect();

                for task in ready_nodes {
                    let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                        break;
                    };

                    if let Err(budget_err) = budget.check_budget() {
                        drop(permit);
                        first_error = Some(budget_err);
                        break;
                    }

                    let task_id = task.id.clone();
                    let worker_agent_name = format!(
                        "worker:{}",
                        task.assigned_role.as_deref().unwrap_or("default")
                    );
                    let entry = state
                        .tasks
                        .entry(task_id.clone())
                        .or_insert_with(|| TaskState::pending(task_id.clone()));
                    entry.status = TaskStatus::Running;
                    entry.attempt = entry.attempt.saturating_add(1);
                    entry.error = None;
                    entry.updated_at = Utc::now();
                    let attempt = entry.attempt;
                    let checkpoint = entry.clone();

                    self.store.save_task_state(run_id, &checkpoint).await?;
                    self.sink
                        .emit(WorkflowEvent::TaskStarted {
                            run_id,
                            task_id: task_id.clone(),
                            attempt,
                        })
                        .await;
                    publish_agent_message(
                        self.broker.as_ref(),
                        self.store.as_ref(),
                        self.sink.as_ref(),
                        run_id,
                        "orchestrator",
                        &worker_agent_name,
                        "task.dispatched",
                        format!("Dispatching {task_id} ({}) [attempt {attempt}]", task.title),
                        Some(task.description.clone()),
                    )
                    .await;

                    let matched_profile = task.assigned_role.as_deref().and_then(|role_key| {
                        state
                            .worker_profiles
                            .iter()
                            .find(|p| p.role_key == role_key)
                            .cloned()
                    });
                    let env_spec = state.requirements.as_ref().map(|r| r.environment.clone());
                    let worker = WorkerAgent::from_profile(
                        matched_profile.as_ref(),
                        self.max_worker_steps,
                        self.max_schema_repairs,
                    )
                    .with_dynamic_tools(state.dynamic_tools.clone())
                    .with_environment(env_spec);
                    let llm = Arc::clone(&self.llm);
                    let tool_executor = Arc::clone(&self.tool_executor);
                    let task_cancel = cancel.clone();
                    let feedback_owned = feedback.map(str::to_owned);
                    let span = tracing::info_span!(
                        "worker_task",
                        run_id = %run_id,
                        stage = "executing",
                        task_id = %task_id,
                        attempt
                    );

                    join_set.spawn(
                        async move {
                            let _permit = permit;
                            let res = worker
                                .execute_task(
                                    run_id,
                                    &task,
                                    feedback_owned.as_deref(),
                                    llm.as_ref(),
                                    tool_executor.as_ref(),
                                    task_cancel,
                                )
                                .await;
                            (task_id, worker_agent_name, res)
                        }
                        .instrument(span),
                    );
                }
            }

            if join_set.is_empty() {
                break;
            }

            let joined = tokio::select! {
                () = cancel.cancelled(), if first_error.is_none() => {
                    debug!(run_id = %run_id, "orchestrator received cancellation; draining active workers");
                    first_error = Some(DomainError::Cancelled);
                    continue;
                }
                next = join_set.join_next() => next,
            };

            let Some(join_result) = joined else {
                break;
            };

            let (task_id, worker_agent_name, worker_result) = match join_result {
                Ok(triple) => triple,
                Err(join_err) => {
                    warn!(error = %join_err, "worker JoinSet task panicked or aborted");
                    if first_error.is_none() {
                        first_error = Some(DomainError::ToolError {
                            tool: "orchestrator".to_owned(),
                            message: format!("worker join error: {join_err}"),
                        });
                    }
                    continue;
                }
            };

            let now = Utc::now();
            match worker_result {
                Ok(outcome) => {
                    let budget_res = budget.record_usage(&outcome.usage);
                    let (total_usage, _) = budget.snapshot();
                    state.token_usage = total_usage;

                    let cost = record_agent_usage(
                        self.store.as_ref(),
                        self.sink.as_ref(),
                        run_id,
                        &worker_agent_name,
                        &outcome.model,
                        &outcome.usage,
                    )
                    .await;
                    state.total_cost_usd += cost;

                    let entry = state
                        .tasks
                        .entry(task_id.clone())
                        .or_insert_with(|| TaskState::pending(task_id.clone()));
                    entry.status = TaskStatus::Completed;
                    entry.output = Some(outcome.output.clone());
                    entry.error = None;
                    entry.updated_at = now;
                    let attempt = entry.attempt;
                    let checkpoint = entry.clone();

                    self.store.save_task_state(run_id, &checkpoint).await?;
                    self.store.save_run(state).await?;

                    self.sink
                        .emit(WorkflowEvent::BudgetUpdated {
                            run_id,
                            usage: total_usage,
                            max_tokens: budget.max_total_tokens(),
                        })
                        .await;
                    self.sink
                        .emit(WorkflowEvent::TaskCompleted {
                            run_id,
                            task_id: task_id.clone(),
                            attempt,
                        })
                        .await;
                    publish_agent_message(
                        self.broker.as_ref(),
                        self.store.as_ref(),
                        self.sink.as_ref(),
                        run_id,
                        &worker_agent_name,
                        "orchestrator",
                        "task.completed",
                        format!("Completed {task_id} (attempt {attempt})"),
                        Some(outcome.output),
                    )
                    .await;
                    info!(run_id = %run_id, task_id = %task_id, attempt, "task completed and checkpointed");

                    if let Err(err) = budget_res {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
                Err(DomainError::Cancelled) => {
                    let entry = state
                        .tasks
                        .entry(task_id.clone())
                        .or_insert_with(|| TaskState::pending(task_id.clone()));
                    entry.status = TaskStatus::Pending;
                    entry.updated_at = now;
                    let checkpoint = entry.clone();
                    self.store.save_task_state(run_id, &checkpoint).await?;
                    if first_error.is_none() {
                        first_error = Some(DomainError::Cancelled);
                    }
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    let entry = state
                        .tasks
                        .entry(task_id.clone())
                        .or_insert_with(|| TaskState::pending(task_id.clone()));
                    entry.status = TaskStatus::Failed;
                    entry.error = Some(err_msg.clone());
                    entry.updated_at = now;
                    let checkpoint = entry.clone();
                    self.store.save_task_state(run_id, &checkpoint).await?;

                    self.sink
                        .emit(WorkflowEvent::TaskFailed {
                            run_id,
                            task_id: task_id.clone(),
                            error: err_msg.clone(),
                        })
                        .await;
                    publish_agent_message(
                        self.broker.as_ref(),
                        self.store.as_ref(),
                        self.sink.as_ref(),
                        run_id,
                        &worker_agent_name,
                        "orchestrator",
                        "task.failed",
                        format!("Failed {task_id}"),
                        Some(err_msg),
                    )
                    .await;

                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
        }

        if let Some(err) = first_error {
            return Err(err);
        }

        // Verify all tasks reached Completed.
        let incomplete: Vec<String> = plan
            .tasks
            .iter()
            .filter(|t| {
                state
                    .tasks
                    .get(&t.id)
                    .is_none_or(|ts| ts.status != TaskStatus::Completed)
            })
            .map(|t| t.id.to_string())
            .collect();

        if !incomplete.is_empty() {
            return Err(DomainError::ValidationError {
                message: format!("DAG execution stopped with incomplete tasks: {incomplete:?}"),
            });
        }

        Ok(())
    }
}
