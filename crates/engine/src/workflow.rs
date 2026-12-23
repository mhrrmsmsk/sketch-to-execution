use std::path::Path;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::Utc;
use sketch_domain::{
    calculate_cost_usd, estimate_cost_usd, validate_image_bytes, AgentMessage, ArtifactRecord,
    BudgetConfig, DomainError, RunId, RunStage, RunState, TaskStatus, TokenUsage, UsageRecord,
    WorkerProfile,
};
use sketch_ports::{
    EventSink, LlmClient, MessageBroker, NoopMessageBroker, StateStore, ToolExecutor, WorkflowEvent,
};
use tokio_util::sync::CancellationToken;
use tracing::{info, instrument, warn};
use uuid::Uuid;

use crate::agents::{
    FormalizerAgent, OrchestratorAgent, PlannerAgent, RequirementsAgent, ToolCreationAgent,
    VerificationAgent,
};
use crate::budget::BudgetTracker;

fn compute_cost_usd(model: &str, usage: &TokenUsage) -> f64 {
    let in_override = std::env::var("LLM_INPUT_COST_PER_1M")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok());
    let out_override = std::env::var("LLM_OUTPUT_COST_PER_1M")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok());

    match (in_override, out_override) {
        (Some(in_rate), Some(out_rate)) => {
            calculate_cost_usd(usage.prompt_tokens, usage.completion_tokens, in_rate, out_rate)
        }
        _ => estimate_cost_usd(model, usage.prompt_tokens, usage.completion_tokens),
    }
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn publish_agent_message(
    broker: &dyn MessageBroker,
    store: &dyn StateStore,
    sink: &dyn EventSink,
    run_id: RunId,
    from_agent: &str,
    to_agent: &str,
    topic: &str,
    summary: String,
    payload_preview: Option<String>,
) {
    let message = AgentMessage {
        id: Uuid::now_v7().to_string(),
        run_id,
        from_agent: from_agent.to_owned(),
        to_agent: to_agent.to_owned(),
        topic: topic.to_owned(),
        summary,
        payload_preview: payload_preview.map(|p| truncate_preview(&p, 240)),
        timestamp: Utc::now(),
    };

    if let Err(err) = broker.publish(message.clone()).await {
        warn!(run_id = %run_id, topic = %message.topic, error = %err, "failed to publish broker message");
    }
    if let Err(err) = store.record_agent_message(&message).await {
        warn!(run_id = %run_id, error = %err, "failed to persist agent message");
    }
    sink.emit(WorkflowEvent::AgentMessageSent { message }).await;
}

pub(crate) async fn record_agent_usage(
    store: &dyn StateStore,
    sink: &dyn EventSink,
    run_id: RunId,
    agent_name: &str,
    model: &str,
    usage: &TokenUsage,
) -> f64 {
    if usage.total_tokens == 0 {
        return 0.0;
    }
    let effective_model = if model.trim().is_empty() {
        "unknown"
    } else {
        model.trim()
    };
    let cost_usd = compute_cost_usd(effective_model, usage);
    let record = UsageRecord {
        id: Uuid::now_v7().to_string(),
        run_id,
        agent_name: agent_name.to_owned(),
        model: effective_model.to_owned(),
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
        cost_usd,
        created_at: Utc::now(),
    };

    if let Err(err) = store.record_usage(&record).await {
        warn!(run_id = %run_id, agent = agent_name, error = %err, "failed to persist usage record");
    }
    sink.emit(WorkflowEvent::UsageRecorded { record }).await;
    cost_usd
}

/// Top-level resilient, resumable multi-agent workflow engine.
pub struct WorkflowEngine {
    llm: Arc<dyn LlmClient>,
    tool_executor: Arc<dyn ToolExecutor>,
    store: Arc<dyn StateStore>,
    sink: Arc<dyn EventSink>,
    broker: Arc<dyn MessageBroker>,
    max_schema_repairs: usize,
}

impl WorkflowEngine {
    /// Constructs a new `WorkflowEngine` wired exclusively to hexagonal port trait objects.
    #[must_use]
    pub fn new(
        llm: Arc<dyn LlmClient>,
        tool_executor: Arc<dyn ToolExecutor>,
        store: Arc<dyn StateStore>,
        sink: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            llm,
            tool_executor,
            store,
            sink,
            broker: Arc::new(NoopMessageBroker),
            max_schema_repairs: 2,
        }
    }

    /// Attaches a `MessageBroker` (e.g., RabbitMQ or `InMemoryBroker`) for inter-agent messaging.
    #[must_use]
    pub fn with_broker(mut self, broker: Arc<dyn MessageBroker>) -> Self {
        self.broker = broker;
        self
    }

    /// Configures maximum schema-repair attempts for structured agent calls.
    #[must_use]
    pub const fn with_max_schema_repairs(mut self, max_schema_repairs: usize) -> Self {
        self.max_schema_repairs = max_schema_repairs;
        self
    }

    /// Stage 1 (Ingestion) followed by driving the full resumable state machine.
    #[instrument(skip(self, image_path, workspace_dir, budget, cancel))]
    pub async fn start_run(
        &self,
        image_path: &Path,
        workspace_dir: &Path,
        budget: BudgetConfig,
        cancel: CancellationToken,
    ) -> Result<RunState, DomainError> {
        self.start_run_with_instructions(image_path, workspace_dir, budget, None, cancel)
            .await
    }

    /// Stage 1 (Ingestion) with optional user instructions / target stack constraints.
    #[instrument(skip(self, image_path, workspace_dir, budget, instructions, cancel))]
    pub async fn start_run_with_instructions(
        &self,
        image_path: &Path,
        workspace_dir: &Path,
        budget: BudgetConfig,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<RunState, DomainError> {
        let state = self
            .ingest_run(
                RunId::new(),
                image_path,
                workspace_dir,
                budget,
                instructions,
            )
            .await?;
        self.run_ingested(state, cancel).await
    }

    /// Performs Stage 1 (Ingestion) with a caller-supplied `RunId` and persists the initial checkpoint.
    #[instrument(skip(self, image_path, workspace_dir, budget, instructions), fields(run_id = %run_id))]
    pub async fn ingest_run(
        &self,
        run_id: RunId,
        image_path: &Path,
        workspace_dir: &Path,
        budget: BudgetConfig,
        instructions: Option<String>,
    ) -> Result<RunState, DomainError> {
        self.ingest_run_with_profiles(
            run_id,
            image_path,
            workspace_dir,
            budget,
            instructions,
            Vec::new(),
        )
        .await
    }

    /// Performs Stage 1 (Ingestion) with selected `WorkerProfile` roles attached to the run.
    #[instrument(
        skip(self, image_path, workspace_dir, budget, instructions, worker_profiles),
        fields(run_id = %run_id)
    )]
    pub async fn ingest_run_with_profiles(
        &self,
        run_id: RunId,
        image_path: &Path,
        workspace_dir: &Path,
        budget: BudgetConfig,
        instructions: Option<String>,
        worker_profiles: Vec<WorkerProfile>,
    ) -> Result<RunState, DomainError> {
        let image_bytes = tokio::fs::read(image_path)
            .await
            .map_err(|err| DomainError::InvalidImage {
                reason: format!(
                    "failed to read sketch image '{}': {err}",
                    image_path.display()
                ),
            })?;

        let format = validate_image_bytes(&image_bytes, budget.max_image_bytes)?;
        let encoded = BASE64_STANDARD.encode(&image_bytes);

        let state = RunState::new(
            run_id,
            image_path.to_string_lossy().into_owned(),
            format.mime_type().to_owned(),
            encoded,
            workspace_dir.to_string_lossy().into_owned(),
            budget,
        )
        .with_instructions(instructions)
        .with_worker_profiles(worker_profiles);

        self.store.save_run(&state).await?;
        self.sink
            .emit(WorkflowEvent::RunStarted {
                run_id,
                workspace_dir: state.workspace_dir.clone(),
            })
            .await;

        info!(run_id = %run_id, media_type = %format.mime_type(), "ingested sketch image");
        Ok(state)
    }

    /// Drives the resumable state machine starting from an already-ingested `RunState`.
    #[instrument(skip(self, state, cancel), fields(run_id = %state.run_id))]
    pub async fn run_ingested(
        &self,
        mut state: RunState,
        cancel: CancellationToken,
    ) -> Result<RunState, DomainError> {
        self.drive_state_machine(&mut state, cancel).await
    }

    /// Resumes an interrupted, cancelled, or failed run directly from its latest checkpoint.
    #[instrument(skip(self, cancel), fields(run_id = %run_id))]
    pub async fn resume_run(
        &self,
        run_id: RunId,
        cancel: CancellationToken,
    ) -> Result<RunState, DomainError> {
        let mut state = self
            .store
            .load_run(run_id)
            .await?
            .ok_or_else(|| DomainError::NotFound {
                entity: "run".to_owned(),
                id: run_id.to_string(),
            })?;

        if state.stage == RunStage::Completed {
            info!(run_id = %run_id, "run already completed; returning persisted state");
            return Ok(state);
        }

        let resume_stage = infer_resume_stage(&state);
        if resume_stage == RunStage::Executing {
            let now = Utc::now();
            for task in state.tasks.values_mut() {
                if matches!(task.status, TaskStatus::Failed | TaskStatus::Running) {
                    task.status = TaskStatus::Pending;
                    task.error = None;
                    task.updated_at = now;
                }
            }
        }
        state.error_message = None;
        self.transition(&mut state, resume_stage).await?;
        self.sink
            .emit(WorkflowEvent::RunResumed {
                run_id,
                stage: resume_stage,
            })
            .await;

        info!(run_id = %run_id, stage = %resume_stage, "resumed run from checkpoint");
        self.drive_state_machine(&mut state, cancel).await
    }

    async fn drive_state_machine(
        &self,
        state: &mut RunState,
        cancel: CancellationToken,
    ) -> Result<RunState, DomainError> {
        let budget = BudgetTracker::new(
            state.budget.clone(),
            state.token_usage,
            state.retry_count,
        );

        let result = self.run_stages(state, &budget, cancel).await;

        // Always sync final token usage and retry count back into persisted state.
        let (usage, retries) = budget.snapshot();
        state.token_usage = usage;
        state.retry_count = retries;

        match result {
            Ok(()) => {
                self.sink
                    .emit(WorkflowEvent::RunFinished {
                        run_id: state.run_id,
                        stage: state.stage,
                        message: None,
                    })
                    .await;
                Ok(state.clone())
            }
            Err(DomainError::Cancelled) => {
                let _ = state.transition_to(RunStage::Cancelled);
                state.error_message = Some("run cancelled by signal or caller".to_owned());
                state.updated_at = Utc::now();
                if let Err(save_err) = self.store.save_run(state).await {
                    warn!(error = %save_err, "failed to persist cancelled checkpoint");
                }
                self.sink
                    .emit(WorkflowEvent::RunFinished {
                        run_id: state.run_id,
                        stage: RunStage::Cancelled,
                        message: state.error_message.clone(),
                    })
                    .await;
                Err(DomainError::Cancelled)
            }
            Err(err) => {
                let _ = state.transition_to(RunStage::Failed);
                state.error_message = Some(err.to_string());
                state.updated_at = Utc::now();
                if let Err(save_err) = self.store.save_run(state).await {
                    warn!(error = %save_err, "failed to persist failed checkpoint");
                }
                self.sink
                    .emit(WorkflowEvent::RunFinished {
                        run_id: state.run_id,
                        stage: RunStage::Failed,
                        message: state.error_message.clone(),
                    })
                    .await;
                Err(err)
            }
        }
    }

    async fn run_stages(
        &self,
        state: &mut RunState,
        budget: &BudgetTracker,
        cancel: CancellationToken,
    ) -> Result<(), DomainError> {
        // Stage 2a: FormalizerAgent (VLM)
        if state.formal_spec.is_none() {
            check_cancel(&cancel)?;
            self.transition(state, RunStage::Formalizing).await?;

            let agent = FormalizerAgent::new(self.max_schema_repairs);
            let (spec, usage, model) = agent
                .run_with_model(
                    self.llm.as_ref(),
                    &state.image_media_type,
                    &state.image_base64,
                    cancel.clone(),
                )
                .await?;
            self.account_agent_tokens(state, budget, "formalizer", &model, &usage)
                .await?;
            self.persist_artifact(state.run_id, "formal_spec", "formal_spec.json", &spec)
                .await?;
            publish_agent_message(
                self.broker.as_ref(),
                self.store.as_ref(),
                self.sink.as_ref(),
                state.run_id,
                "formalizer",
                "business_analyst",
                "spec.formalized",
                format!(
                    "Extracted {} component(s) and {} relationship(s)",
                    spec.components.len(),
                    spec.relationships.len()
                ),
                Some(spec.summary.clone()),
            )
            .await;
            state.formal_spec = Some(spec);
            self.transition(state, RunStage::Formalized).await?;
        }

        // Stage 2b: Business Analyst (RequirementsAgent)
        if state.requirements.is_none() {
            check_cancel(&cancel)?;
            self.transition(state, RunStage::DerivingRequirements).await?;

            let spec = state
                .formal_spec
                .as_ref()
                .ok_or_else(|| DomainError::ValidationError {
                    message: "missing FormalSpec before requirements stage".to_owned(),
                })?;

            let agent = RequirementsAgent::new(self.max_schema_repairs);
            let (requirements, usage, model) = agent
                .run_with_model(
                    self.llm.as_ref(),
                    spec,
                    state.instructions.as_deref(),
                    cancel.clone(),
                )
                .await?;
            self.account_agent_tokens(state, budget, "business_analyst", &model, &usage)
                .await?;
            self.persist_artifact(state.run_id, "requirements", "requirements.json", &requirements)
                .await?;
            publish_agent_message(
                self.broker.as_ref(),
                self.store.as_ref(),
                self.sink.as_ref(),
                state.run_id,
                "business_analyst",
                "planner",
                "requirements.derived",
                format!(
                    "Derived {} functional reqs and {} acceptance criteria",
                    requirements.functional_requirements.len(),
                    requirements.acceptance_criteria.len()
                ),
                serde_json::to_string(&requirements.environment).ok(),
            )
            .await;
            state.requirements = Some(requirements);
            self.transition(state, RunStage::RequirementsDerived).await?;
        }

        // Stage 2c: PlannerAgent (rejects cycles before execution)
        if state.plan.is_none() {
            check_cancel(&cancel)?;
            self.transition(state, RunStage::Planning).await?;

            let spec = state
                .formal_spec
                .as_ref()
                .ok_or_else(|| DomainError::ValidationError {
                    message: "missing FormalSpec before planning stage".to_owned(),
                })?;
            let requirements =
                state
                    .requirements
                    .as_ref()
                    .ok_or_else(|| DomainError::ValidationError {
                        message: "missing JobRequirements before planning stage".to_owned(),
                    })?;

            let agent = PlannerAgent::new(self.max_schema_repairs);
            let (plan, usage, model) = agent
                .run_with_model(
                    self.llm.as_ref(),
                    spec,
                    requirements,
                    state.instructions.as_deref(),
                    &state.worker_profiles,
                    None,
                    cancel.clone(),
                )
                .await?;
            self.account_agent_tokens(state, budget, "planner", &model, &usage)
                .await?;
            self.persist_artifact(state.run_id, "execution_plan", "plan.json", &plan)
                .await?;
            publish_agent_message(
                self.broker.as_ref(),
                self.store.as_ref(),
                self.sink.as_ref(),
                state.run_id,
                "planner",
                "orchestrator",
                "plan.created",
                format!("Created acyclic DAG with {} tasks", plan.tasks.len()),
                Some(plan.summary.clone()),
            )
            .await;
            state.sync_tasks_with_plan(&plan);
            state.plan = Some(plan);
            self.transition(state, RunStage::Planned).await?;
        }

        // Re-register any previously created dynamic tools on resume.
        for tool_spec in &state.dynamic_tools {
            if let Err(err) = self.tool_executor.register_dynamic_tool(tool_spec.clone()) {
                warn!(tool = %tool_spec.name, error = %err, "failed to re-register dynamic tool on resume");
            }
        }

        let max_worker_steps =
            crate::agents::worker::max_worker_steps_from_env().unwrap_or(state.budget.max_worker_steps);
        let orchestrator = OrchestratorAgent::new(
            Arc::clone(&self.llm),
            Arc::clone(&self.tool_executor),
            Arc::clone(&self.store),
            Arc::clone(&self.sink),
            Arc::clone(&self.broker),
            state.budget.max_concurrency,
            max_worker_steps,
            self.max_schema_repairs,
        );
        let verifier = VerificationAgent::new(self.max_schema_repairs);

        // Orchestrator initialization (dynamic worker spawning + ToolCreationAgent) runs once per fresh run.
        let is_fresh_execution = !state.orchestrator_initialized
            && state.tasks.values().all(|t| t.attempt == 0);
        if is_fresh_execution {
            check_cancel(&cancel)?;
            let (spawned_agents, team_usage, team_model) =
                orchestrator.design_team(state, cancel.clone()).await?;
            self.account_agent_tokens(state, budget, "orchestrator", &team_model, &team_usage)
                .await?;
            for agent in &spawned_agents {
                self.sink
                    .emit(WorkflowEvent::AgentSpawned {
                        run_id: state.run_id,
                        name: agent.name.clone(),
                        role_key: agent.role_key.clone(),
                        description: agent.description.clone(),
                        is_dynamic: agent.is_dynamic,
                    })
                    .await;
                publish_agent_message(
                    self.broker.as_ref(),
                    self.store.as_ref(),
                    self.sink.as_ref(),
                    state.run_id,
                    "orchestrator",
                    &format!("worker:{}", agent.role_key),
                    "agent.spawned",
                    format!("Spawned dynamic agent '{}' ({})", agent.name, agent.role_key),
                    Some(agent.description.clone()),
                )
                .await;
            }

            if let (Some(spec), Some(requirements), Some(plan)) = (
                state.formal_spec.as_ref(),
                state.requirements.as_ref(),
                state.plan.as_ref(),
            ) {
                check_cancel(&cancel)?;
                publish_agent_message(
                    self.broker.as_ref(),
                    self.store.as_ref(),
                    self.sink.as_ref(),
                    state.run_id,
                    "orchestrator",
                    "tool_creator",
                    "tools.request",
                    "Requesting project-specific sandboxed tools".to_owned(),
                    None,
                )
                .await;
                let tool_creator = ToolCreationAgent::new(self.max_schema_repairs);
                let (created_tools, tc_usage, tc_model) = tool_creator
                    .run_and_register(
                        self.llm.as_ref(),
                        self.tool_executor.as_ref(),
                        spec,
                        requirements,
                        plan,
                        &state.worker_profiles,
                        cancel.clone(),
                    )
                    .await?;
                self.account_agent_tokens(state, budget, "tool_creator", &tc_model, &tc_usage)
                    .await?;
                for tool in &created_tools {
                    self.sink
                        .emit(WorkflowEvent::ToolCreated {
                            run_id: state.run_id,
                            tool_name: tool.name.clone(),
                            description: tool.description.clone(),
                            command: tool.command.clone(),
                            target_roles: tool.target_roles.clone(),
                        })
                        .await;
                    publish_agent_message(
                        self.broker.as_ref(),
                        self.store.as_ref(),
                        self.sink.as_ref(),
                        state.run_id,
                        "tool_creator",
                        "tool_manager",
                        "tools.registered",
                        format!("Registered dynamic tool '{}' ({})", tool.name, tool.command),
                        Some(tool.description.clone()),
                    )
                    .await;
                }
                publish_agent_message(
                    self.broker.as_ref(),
                    self.store.as_ref(),
                    self.sink.as_ref(),
                    state.run_id,
                    "tool_creator",
                    "orchestrator",
                    "tools.ready",
                    format!("Registered {} dynamic tool(s)", created_tools.len()),
                    None,
                )
                .await;
                state.dynamic_tools = created_tools;
            }

            state.orchestrator_initialized = true;
            self.store.save_run(state).await?;
        }

        // Stage 3 & 4: Execute DAG + Verify in a bounded feedback loop
        loop {
            check_cancel(&cancel)?;

            let all_tasks_done = state.plan.as_ref().is_some_and(|plan| {
                plan.tasks.iter().all(|t| {
                    state
                        .tasks
                        .get(&t.id)
                        .is_some_and(|ts| ts.status == TaskStatus::Completed)
                })
            });

            if !all_tasks_done || state.stage != RunStage::Verifying {
                self.transition(state, RunStage::Executing).await?;
                let feedback = state
                    .last_verification
                    .as_ref()
                    .filter(|v| !v.passed)
                    .map(|v| v.feedback.clone());
                orchestrator
                    .execute_plan(state, budget, feedback.as_deref(), cancel.clone())
                    .await?;
            }

            check_cancel(&cancel)?;
            self.transition(state, RunStage::Verifying).await?;
            publish_agent_message(
                self.broker.as_ref(),
                self.store.as_ref(),
                self.sink.as_ref(),
                state.run_id,
                "orchestrator",
                "verifier",
                "verification.request",
                format!("Requesting verification (retry {})", state.retry_count),
                None,
            )
            .await;

            let (report, verify_usage, verify_model) = verifier
                .verify_with_model(
                    state,
                    self.llm.as_ref(),
                    self.tool_executor.as_ref(),
                    cancel.clone(),
                )
                .await?;
            self.account_agent_tokens(state, budget, "verifier", &verify_model, &verify_usage)
                .await?;
            self.persist_artifact(
                state.run_id,
                "verification_report",
                &format!("verification_attempt_{}.json", state.retry_count),
                &report,
            )
            .await?;

            let passed = report.passed;
            let feedback_text = report.feedback.clone();
            let failed_task_ids = report.failed_task_ids.clone();
            state.last_verification = Some(report);
            self.store.save_run(state).await?;

            publish_agent_message(
                self.broker.as_ref(),
                self.store.as_ref(),
                self.sink.as_ref(),
                state.run_id,
                "verifier",
                "orchestrator",
                "verification.report",
                format!(
                    "Verification {} (retry {})",
                    if passed { "PASSED" } else { "FAILED" },
                    state.retry_count
                ),
                Some(feedback_text.clone()),
            )
            .await;
            self.sink
                .emit(WorkflowEvent::VerificationFinished {
                    run_id: state.run_id,
                    passed,
                    retry_count: state.retry_count,
                    feedback: feedback_text,
                })
                .await;

            if passed {
                self.transition(state, RunStage::Completed).await?;
                return Ok(());
            }

            let next_retry = budget.increment_retry()?;
            state.retry_count = next_retry;
            warn!(
                run_id = %state.run_id,
                retry = next_retry,
                max_retries = budget.max_retries(),
                failed_tasks = ?failed_task_ids,
                "verification failed; scheduling targeted retry"
            );

            OrchestratorAgent::reset_tasks_for_retry(state, &failed_task_ids);
            self.store.save_run(state).await?;
        }
    }

    async fn transition(&self, state: &mut RunState, next: RunStage) -> Result<(), DomainError> {
        let from = state.stage;
        state.transition_to(next)?;
        self.store.save_run(state).await?;
        self.sink
            .emit(WorkflowEvent::StageChanged {
                run_id: state.run_id,
                from,
                to: next,
            })
            .await;
        Ok(())
    }

    async fn account_agent_tokens(
        &self,
        state: &mut RunState,
        budget: &BudgetTracker,
        agent_name: &str,
        model: &str,
        delta: &TokenUsage,
    ) -> Result<(), DomainError> {
        let result = budget.record_usage(delta);
        let (total_usage, _) = budget.snapshot();
        state.token_usage = total_usage;
        let cost = record_agent_usage(
            self.store.as_ref(),
            self.sink.as_ref(),
            state.run_id,
            agent_name,
            model,
            delta,
        )
        .await;
        state.total_cost_usd += cost;
        self.store.save_run(state).await?;
        self.sink
            .emit(WorkflowEvent::BudgetUpdated {
                run_id: state.run_id,
                usage: total_usage,
                max_tokens: budget.max_total_tokens(),
            })
            .await;
        result.map(|_| ())
    }

    async fn persist_artifact<T: serde::Serialize>(
        &self,
        run_id: RunId,
        kind: &str,
        name: &str,
        value: &T,
    ) -> Result<(), DomainError> {
        let content_json =
            serde_json::to_string_pretty(value).map_err(|err| DomainError::StorageError {
                message: format!("failed to serialize artifact '{name}': {err}"),
            })?;
        let record = ArtifactRecord {
            id: Uuid::now_v7().to_string(),
            run_id,
            kind: kind.to_owned(),
            name: name.to_owned(),
            content_json,
            created_at: Utc::now(),
        };
        self.store.save_artifact(&record).await
    }
}

fn infer_resume_stage(state: &RunState) -> RunStage {
    if state.formal_spec.is_none() {
        return RunStage::Formalizing;
    }
    if state.requirements.is_none() {
        return RunStage::DerivingRequirements;
    }
    if state.plan.is_none() {
        return RunStage::Planning;
    }
    let all_completed = state.plan.as_ref().is_some_and(|plan| {
        plan.tasks.iter().all(|t| {
            state
                .tasks
                .get(&t.id)
                .is_some_and(|ts| ts.status == TaskStatus::Completed)
        })
    });
    if all_completed {
        RunStage::Verifying
    } else {
        RunStage::Executing
    }
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), DomainError> {
    if cancel.is_cancelled() {
        Err(DomainError::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use serde_json::json;
    use sketch_domain::{
        ExecutionPlan, FormalSpec, JobRequirements, RunSummary, TaskId, TaskNode, TaskState,
        ToolAuditEntry, ToolRequest, ToolResult,
    };
    use sketch_ports::{LlmRequest, LlmResponse, NoopEventSink, ToolDefinition};

    use super::*;

    #[derive(Default)]
    struct LocalStore {
        runs: Mutex<HashMap<RunId, RunState>>,
        artifacts: Mutex<HashMap<RunId, Vec<ArtifactRecord>>>,
    }

    #[async_trait]
    impl StateStore for LocalStore {
        async fn save_run(&self, state: &RunState) -> Result<(), DomainError> {
            let mut guard = self.runs.lock().map_err(|_| DomainError::StorageError {
                message: "mutex poisoned".to_owned(),
            })?;
            guard.insert(state.run_id, state.clone());
            Ok(())
        }

        async fn load_run(&self, run_id: RunId) -> Result<Option<RunState>, DomainError> {
            let guard = self.runs.lock().map_err(|_| DomainError::StorageError {
                message: "mutex poisoned".to_owned(),
            })?;
            Ok(guard.get(&run_id).cloned())
        }

        async fn list_runs(&self) -> Result<Vec<RunSummary>, DomainError> {
            Ok(vec![])
        }

        async fn save_task_state(
            &self,
            run_id: RunId,
            task: &TaskState,
        ) -> Result<(), DomainError> {
            let mut guard = self.runs.lock().map_err(|_| DomainError::StorageError {
                message: "mutex poisoned".to_owned(),
            })?;
            if let Some(run) = guard.get_mut(&run_id) {
                run.tasks.insert(task.task_id.clone(), task.clone());
                run.updated_at = task.updated_at;
            }
            Ok(())
        }

        async fn save_artifact(&self, artifact: &ArtifactRecord) -> Result<(), DomainError> {
            let mut guard = self
                .artifacts
                .lock()
                .map_err(|_| DomainError::StorageError {
                    message: "mutex poisoned".to_owned(),
                })?;
            guard
                .entry(artifact.run_id)
                .or_default()
                .push(artifact.clone());
            Ok(())
        }

        async fn load_artifacts(&self, run_id: RunId) -> Result<Vec<ArtifactRecord>, DomainError> {
            let guard = self
                .artifacts
                .lock()
                .map_err(|_| DomainError::StorageError {
                    message: "mutex poisoned".to_owned(),
                })?;
            Ok(guard.get(&run_id).cloned().unwrap_or_default())
        }

        async fn record_tool_audit(&self, _entry: &ToolAuditEntry) -> Result<(), DomainError> {
            Ok(())
        }

        async fn load_tool_audits(&self, _run_id: RunId) -> Result<Vec<ToolAuditEntry>, DomainError> {
            Ok(vec![])
        }
    }

    struct CompletingLlm;

    #[async_trait]
    impl LlmClient for CompletingLlm {
        async fn complete(
            &self,
            request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<LlmResponse, DomainError> {
            let content = match request.json_schema_name.as_deref() {
                Some("SemanticVerdict") => json!({
                    "passed": true,
                    "feedback": "all tasks succeeded",
                    "failed_task_ids": [],
                    "criteria_assessments": []
                })
                .to_string(),
                other => {
                    return Err(DomainError::LlmError {
                        message: format!("unexpected schema call on resume: {other:?}"),
                        retryable: false,
                    });
                }
            };
            Ok(LlmResponse {
                content,
                usage: TokenUsage::new(10, 5),
                model: "test".to_owned(),
            })
        }

        async fn chat_with_tools(
            &self,
            _request: sketch_ports::ToolChatRequest,
            _cancel: CancellationToken,
        ) -> Result<sketch_ports::ToolChatResponse, DomainError> {
            Ok(sketch_ports::ToolChatResponse {
                content: Some("task completed on resume".to_owned()),
                tool_calls: Vec::new(),
                usage: TokenUsage::new(10, 5),
                model: "test".to_owned(),
            })
        }
    }

    struct NoopTools;

    #[async_trait]
    impl ToolExecutor for NoopTools {
        fn available_tools(&self) -> Vec<ToolDefinition> {
            vec![]
        }

        async fn execute(
            &self,
            request: ToolRequest,
            _cancel: CancellationToken,
        ) -> Result<ToolResult, DomainError> {
            Ok(ToolResult {
                tool_name: request.tool_name,
                success: true,
                output: String::new(),
                error: None,
                duration_ms: 0,
            })
        }
    }

    fn node(id: &str, deps: &[&str]) -> TaskNode {
        TaskNode {
            id: TaskId::new(id),
            title: format!("Task {id}"),
            description: format!("Run {id}"),
            dependencies: deps.iter().map(|d| TaskId::new(*d)).collect(),
            expected_outputs: vec![],
            assigned_role: None,
        }
    }

    #[tokio::test]
    async fn resume_resets_failed_and_running_tasks_to_pending(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let store = Arc::new(LocalStore::default());
        let run_id = RunId::new();
        let now = Utc::now();

        let mut state = RunState::new(
            run_id,
            "sketch.png".to_owned(),
            "image/png".to_owned(),
            "AAAA".to_owned(),
            "/tmp/ws".to_owned(),
            BudgetConfig::default(),
        );
        state.stage = RunStage::Failed;
        state.error_message = Some("previous failure".to_owned());
        state.formal_spec = Some(FormalSpec {
            summary: "spec".to_owned(),
            components: vec![],
            relationships: vec![],
            constraints: vec![],
        });
        state.requirements = Some(JobRequirements {
            functional_requirements: vec![],
            non_functional_requirements: vec![],
            acceptance_criteria: vec![],
            verification_commands: vec![],
            environment: sketch_domain::EnvironmentSpec::default(),
        });
        state.plan = Some(ExecutionPlan {
            summary: "diamond".to_owned(),
            tasks: vec![
                node("t1", &[]),
                node("t2a", &["t1"]),
                node("t2b", &["t1"]),
                node("t3", &["t2a", "t2b"]),
            ],
        });
        state.tasks.insert(
            TaskId::new("t1"),
            TaskState {
                task_id: TaskId::new("t1"),
                status: TaskStatus::Completed,
                attempt: 1,
                output: Some("done".to_owned()),
                error: None,
                updated_at: now,
            },
        );
        state.tasks.insert(
            TaskId::new("t2a"),
            TaskState {
                task_id: TaskId::new("t2a"),
                status: TaskStatus::Failed,
                attempt: 1,
                output: None,
                error: Some("tool failed earlier".to_owned()),
                updated_at: now,
            },
        );
        state.tasks.insert(
            TaskId::new("t2b"),
            TaskState {
                task_id: TaskId::new("t2b"),
                status: TaskStatus::Running,
                attempt: 1,
                output: None,
                error: None,
                updated_at: now,
            },
        );
        state.tasks.insert(TaskId::new("t3"), TaskState::pending(TaskId::new("t3")));
        store.save_run(&state).await?;

        let engine = WorkflowEngine::new(
            Arc::new(CompletingLlm),
            Arc::new(NoopTools),
            store.clone(),
            Arc::new(NoopEventSink),
        );

        let resumed = engine.resume_run(run_id, CancellationToken::new()).await?;
        assert_eq!(resumed.stage, RunStage::Completed);

        for (id, expected_attempt) in [("t1", 1), ("t2a", 2), ("t2b", 2), ("t3", 1)] {
            let task = resumed.tasks.get(&TaskId::new(id));
            assert_eq!(task.map(|t| t.status), Some(TaskStatus::Completed), "task {id}");
            assert_eq!(task.and_then(|t| t.error.as_deref()), None, "task {id} error cleared");
            assert_eq!(task.map(|t| t.attempt), Some(expected_attempt), "task {id} attempt");
        }

        let persisted = store.load_run(run_id).await?;
        let Some(persisted_state) = persisted else {
            return Err("expected persisted run".into());
        };
        assert_eq!(persisted_state.stage, RunStage::Completed);
        assert!(persisted_state
            .tasks
            .values()
            .all(|t| t.status == TaskStatus::Completed));
        Ok(())
    }
}
