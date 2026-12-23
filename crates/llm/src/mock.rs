use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use sketch_domain::{
    AcceptanceCriterion, ComponentSpec, CriterionAssessment, DomainError, EnvironmentSpec,
    ExecutionPlan, FormalSpec, FunctionalRequirement, JobRequirements, RelationshipSpec, TaskId,
    TaskNode, TokenUsage,
};
use sketch_ports::{
    LlmClient, LlmMessage, LlmMessageRole, LlmRequest, LlmResponse, ToolCall, ToolChatRequest,
    ToolChatResponse,
};
use tokio_util::sync::CancellationToken;

/// Deterministic offline LLM/VLM adapter for tests and `--mock` CLI runs.
#[derive(Debug, Clone)]
pub struct MockLlmClient {
    state: Arc<MockState>,
}

#[derive(Debug)]
struct MockState {
    custom_plan: Mutex<Option<ExecutionPlan>>,
    verification_commands: Mutex<Vec<String>>,
    fail_verifications: Mutex<Vec<Vec<TaskId>>>,
    tokens_per_call: Mutex<TokenUsage>,
    transient_errors_remaining: AtomicUsize,
    malformed_responses_remaining: AtomicUsize,
    worker_delay: Mutex<Option<Duration>>,
    schema_calls: Mutex<HashMap<String, usize>>,
    worker_task_calls: Mutex<HashMap<String, usize>>,
    active_workers: AtomicUsize,
    peak_workers: AtomicUsize,
}

impl Default for MockLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MockLlmClient {
    /// Creates a new deterministic mock client producing a 4-task diamond DAG.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(MockState {
                custom_plan: Mutex::new(None),
                verification_commands: Mutex::new(vec!["ls".to_owned()]),
                fail_verifications: Mutex::new(Vec::new()),
                tokens_per_call: Mutex::new(TokenUsage::new(100, 50)),
                transient_errors_remaining: AtomicUsize::new(0),
                malformed_responses_remaining: AtomicUsize::new(0),
                worker_delay: Mutex::new(None),
                schema_calls: Mutex::new(HashMap::new()),
                worker_task_calls: Mutex::new(HashMap::new()),
                active_workers: AtomicUsize::new(0),
                peak_workers: AtomicUsize::new(0),
            }),
        }
    }

    /// Overrides the `ExecutionPlan` returned by `PlannerAgent`.
    #[must_use]
    pub fn with_custom_plan(self, plan: ExecutionPlan) -> Self {
        if let Ok(mut guard) = self.state.custom_plan.lock() {
            *guard = Some(plan);
        }
        self
    }

    /// Configures deterministic verification commands returned by `RequirementsAgent`.
    #[must_use]
    pub fn with_verification_commands(self, commands: Vec<String>) -> Self {
        if let Ok(mut guard) = self.state.verification_commands.lock() {
            *guard = commands;
        }
        self
    }

    /// Forces the first `count` semantic verifications to fail with `failed_task_ids`.
    #[must_use]
    pub fn with_fail_first_verifications(self, count: usize, failed_task_ids: Vec<TaskId>) -> Self {
        if let Ok(mut guard) = self.state.fail_verifications.lock() {
            for _ in 0..count {
                guard.push(failed_task_ids.clone());
            }
        }
        self
    }

    /// Sets the token usage reported for every completion call.
    #[must_use]
    pub fn with_tokens_per_call(self, prompt_tokens: u64, completion_tokens: u64) -> Self {
        if let Ok(mut guard) = self.state.tokens_per_call.lock() {
            *guard = TokenUsage::new(prompt_tokens, completion_tokens);
        }
        self
    }

    /// Injects transient retryable LLM errors for the first `count` calls.
    #[must_use]
    pub fn with_transient_errors(self, count: usize) -> Self {
        self.state
            .transient_errors_remaining
            .store(count, Ordering::SeqCst);
        self
    }

    /// Injects malformed JSON responses for the first `count` calls.
    #[must_use]
    pub fn with_malformed_json_responses(self, count: usize) -> Self {
        self.state
            .malformed_responses_remaining
            .store(count, Ordering::SeqCst);
        self
    }

    /// Adds an artificial delay inside the first step of each worker task to exercise concurrency.
    #[must_use]
    pub fn with_worker_delay(self, delay: Duration) -> Self {
        if let Ok(mut guard) = self.state.worker_delay.lock() {
            *guard = Some(delay);
        }
        self
    }

    /// Returns how many times a given JSON schema name was requested.
    #[must_use]
    pub fn call_count(&self, schema_name: &str) -> usize {
        self.state
            .schema_calls
            .lock()
            .ok()
            .and_then(|map| map.get(schema_name).copied())
            .unwrap_or(0)
    }

    /// Returns how many times a specific worker task began step 1.
    #[must_use]
    pub fn task_execution_count(&self, task_id: &str) -> usize {
        self.state
            .worker_task_calls
            .lock()
            .ok()
            .and_then(|map| map.get(task_id).copied())
            .unwrap_or(0)
    }

    /// Returns the peak number of simultaneously active mock worker calls.
    #[must_use]
    pub fn peak_concurrent_workers(&self) -> usize {
        self.state.peak_workers.load(Ordering::SeqCst)
    }

    fn record_schema_call(&self, name: &str) {
        if let Ok(mut map) = self.state.schema_calls.lock() {
            *map.entry(name.to_owned()).or_insert(0) += 1;
        }
    }

    fn record_task_execution(&self, task_id: &str) {
        if let Ok(mut map) = self.state.worker_task_calls.lock() {
            *map.entry(task_id.to_owned()).or_insert(0) += 1;
        }
    }

    fn current_tokens(&self) -> TokenUsage {
        self.state
            .tokens_per_call
            .lock()
            .map(|g| *g)
            .unwrap_or_else(|_| TokenUsage::new(100, 50))
    }

    fn default_plan() -> ExecutionPlan {
        ExecutionPlan {
            summary: "Default 4-task diamond execution DAG derived from sketch".to_owned(),
            tasks: vec![
                TaskNode {
                    id: TaskId::new("task-1"),
                    title: "Scaffold core module".to_owned(),
                    description: "Create initial architecture artifact".to_owned(),
                    dependencies: vec![],
                    expected_outputs: vec!["task-1.txt".to_owned()],
                    assigned_role: None,
                },
                TaskNode {
                    id: TaskId::new("task-2a"),
                    title: "Implement service layer".to_owned(),
                    description: "Produce service component artifact".to_owned(),
                    dependencies: vec![TaskId::new("task-1")],
                    expected_outputs: vec!["task-2a.txt".to_owned()],
                    assigned_role: None,
                },
                TaskNode {
                    id: TaskId::new("task-2b"),
                    title: "Implement storage layer".to_owned(),
                    description: "Produce storage component artifact".to_owned(),
                    dependencies: vec![TaskId::new("task-1")],
                    expected_outputs: vec!["task-2b.txt".to_owned()],
                    assigned_role: None,
                },
                TaskNode {
                    id: TaskId::new("task-3"),
                    title: "Assemble integration summary".to_owned(),
                    description: "Combine outputs into final summary artifact".to_owned(),
                    dependencies: vec![TaskId::new("task-2a"), TaskId::new("task-2b")],
                    expected_outputs: vec!["task-3.txt".to_owned()],
                    assigned_role: None,
                },
            ],
        }
    }

    fn extract_marker(messages: &[LlmMessage], prefix: &str) -> Option<String> {
        for msg in messages {
            for line in msg.text.lines() {
                if let Some(rest) = line.strip_prefix(prefix) {
                    return Some(rest.trim().to_owned());
                }
            }
        }
        None
    }

    fn has_tool_result_message(messages: &[LlmMessage]) -> bool {
        messages
            .iter()
            .any(|msg| msg.role == LlmMessageRole::Tool || msg.text.starts_with("TOOL_RESULT:"))
    }
}

struct ActiveWorkerGuard<'a> {
    active: &'a AtomicUsize,
}

impl Drop for ActiveWorkerGuard<'_> {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

fn decrement_if_nonzero(counter: &AtomicUsize) -> bool {
    let mut current = counter.load(Ordering::SeqCst);
    loop {
        let Some(next) = current.checked_sub(1) else {
            return false;
        };
        match counter.compare_exchange_weak(current, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

#[async_trait]
impl LlmClient for MockLlmClient {
    async fn complete(
        &self,
        request: LlmRequest,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, DomainError> {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        if decrement_if_nonzero(&self.state.transient_errors_remaining) {
            return Err(DomainError::LlmError {
                message: "simulated transient HTTP 503 error".to_owned(),
                retryable: true,
            });
        }

        let usage = self.current_tokens();

        if decrement_if_nonzero(&self.state.malformed_responses_remaining) {
            return Ok(LlmResponse {
                content: "{malformed-json".to_owned(),
                usage,
                model: "mock-llm".to_owned(),
            });
        }

        let schema_name = request
            .json_schema_name
            .as_deref()
            .unwrap_or("Unknown")
            .to_owned();
        self.record_schema_call(&schema_name);

        let content = match schema_name.as_str() {
            "FormalSpec" => {
                let spec = FormalSpec {
                    summary: "Hand-drawn service architecture with API, Service, and Store"
                        .to_owned(),
                    components: vec![
                        ComponentSpec {
                            name: "ApiGateway".to_owned(),
                            component_type: "boundary".to_owned(),
                            description: "Accepts external requests and validates input".to_owned(),
                            responsibilities: vec!["routing".to_owned(), "validation".to_owned()],
                        },
                        ComponentSpec {
                            name: "CoreService".to_owned(),
                            component_type: "service".to_owned(),
                            description: "Executes core domain logic".to_owned(),
                            responsibilities: vec!["orchestration".to_owned()],
                        },
                    ],
                    relationships: vec![RelationshipSpec {
                        from: "ApiGateway".to_owned(),
                        to: "CoreService".to_owned(),
                        kind: "calls".to_owned(),
                        description: "Dispatches validated commands".to_owned(),
                    }],
                    constraints: vec!["Sandboxed execution only".to_owned()],
                };
                serde_json::to_string(&spec)
            }
            "JobRequirements" => {
                let commands = self
                    .state
                    .verification_commands
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| vec!["ls".to_owned()]);
                let reqs = JobRequirements {
                    functional_requirements: vec![FunctionalRequirement {
                        id: "FR-1".to_owned(),
                        title: "Generate component artifacts".to_owned(),
                        description: "Produce one artifact file per planned task".to_owned(),
                        priority: "must".to_owned(),
                    }],
                    non_functional_requirements: vec![
                        "All writes must stay inside workspace sandbox".to_owned(),
                    ],
                    acceptance_criteria: vec![AcceptanceCriterion {
                        id: "AC-1".to_owned(),
                        description: "All planned task outputs exist in the workspace".to_owned(),
                        verification_method: "deterministic command + semantic review".to_owned(),
                    }],
                    verification_commands: commands,
                    environment: EnvironmentSpec {
                        languages: vec!["Rust".to_owned()],
                        frameworks: vec!["Axum".to_owned()],
                        services: vec!["PostgreSQL".to_owned(), "RabbitMQ".to_owned()],
                        system_requirements: vec!["cargo".to_owned()],
                        environment_variables: vec!["DATABASE_URL".to_owned(), "RABBITMQ_URL".to_owned()],
                    },
                };
                serde_json::to_string(&reqs)
            }
            "TeamDesign" => serde_json::to_string(&json!({
                "new_agents": [
                    {
                        "name": "QA Specialist",
                        "role_key": "qa_specialist",
                        "description": "Validates generated artifacts and regression checks",
                        "system_prompt": "Focus on thorough verification and clean output artifacts.",
                        "allowed_tools": ["read_file", "write_file", "list_dir", "run_command"],
                        "max_steps": 15
                    }
                ],
                "task_assignments": [
                    { "task_id": "task-3", "role_key": "qa_specialist" }
                ]
            })),
            "DynamicToolSet" => serde_json::to_string(&json!({
                "tools": [
                    {
                        "name": "inspect_workspace",
                        "description": "Lists workspace contents with detailed metadata",
                        "command": "ls",
                        "args_template": ["-la"],
                        "parameters_schema": { "type": "object", "properties": {}, "additionalProperties": false },
                        "target_roles": []
                    }
                ]
            })),
            "ExecutionPlan" => {
                let plan = self
                    .state
                    .custom_plan
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .unwrap_or_else(Self::default_plan);
                serde_json::to_string(&plan)
            }
            "SemanticVerdict" => {
                let maybe_failure = self.state.fail_verifications.lock().ok().and_then(|mut q| {
                    if q.is_empty() {
                        None
                    } else {
                        Some(q.remove(0))
                    }
                });

                if let Some(failed_ids) = maybe_failure {
                    serde_json::to_string(&json!({
                        "passed": false,
                        "feedback": format!("Simulated verification failure for tasks: {:?}", failed_ids),
                        "failed_task_ids": failed_ids,
                        "criteria_assessments": [
                            CriterionAssessment {
                                criterion_id: "AC-1".to_owned(),
                                passed: false,
                                rationale: "Artifact needs regeneration on retry".to_owned(),
                            }
                        ]
                    }))
                } else {
                    serde_json::to_string(&json!({
                        "passed": true,
                        "feedback": "All acceptance criteria satisfied".to_owned(),
                        "failed_task_ids": [],
                        "criteria_assessments": [
                            CriterionAssessment {
                                criterion_id: "AC-1".to_owned(),
                                passed: true,
                                rationale: "All expected task artifacts are present".to_owned(),
                            }
                        ]
                    }))
                }
            }
            _ => serde_json::to_string(&json!({ "ok": true })),
        }
        .map_err(|err| DomainError::LlmError {
            message: format!("mock serialization error: {err}"),
            retryable: false,
        })?;

        Ok(LlmResponse {
            content,
            usage,
            model: "mock-llm".to_owned(),
        })
    }

    async fn chat_with_tools(
        &self,
        request: ToolChatRequest,
        cancel: CancellationToken,
    ) -> Result<ToolChatResponse, DomainError> {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        if decrement_if_nonzero(&self.state.transient_errors_remaining) {
            return Err(DomainError::LlmError {
                message: "simulated transient HTTP 503 error".to_owned(),
                retryable: true,
            });
        }

        let usage = self.current_tokens();
        let task_id =
            Self::extract_marker(&request.messages, "TASK_ID:").unwrap_or_else(|| "task".to_owned());

        if Self::has_tool_result_message(&request.messages) {
            return Ok(ToolChatResponse {
                content: Some(format!(
                    "Completed task '{task_id}' and verified output artifact"
                )),
                tool_calls: Vec::new(),
                usage,
                model: "mock-llm".to_owned(),
            });
        }

        self.record_task_execution(&task_id);

        let current = self.state.active_workers.fetch_add(1, Ordering::SeqCst) + 1;
        self.state.peak_workers.fetch_max(current, Ordering::SeqCst);
        let _guard = ActiveWorkerGuard {
            active: &self.state.active_workers,
        };

        let delay = self.state.worker_delay.lock().ok().and_then(|g| *g);
        if let Some(d) = delay {
            tokio::select! {
                () = cancel.cancelled() => return Err(DomainError::Cancelled),
                () = tokio::time::sleep(d) => {}
            }
        }

        let output_path = format!("{task_id}.txt");
        Ok(ToolChatResponse {
            content: None,
            tool_calls: vec![ToolCall {
                id: format!("call_{task_id}_1"),
                name: "write_file".to_owned(),
                arguments: json!({
                    "path": output_path,
                    "content": format!("Generated artifact for {task_id}\n")
                }),
            }],
            usage,
            model: "mock-llm".to_owned(),
        })
    }
}
