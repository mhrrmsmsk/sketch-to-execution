use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sketch_domain::{
    CheckResult, CriterionAssessment, DomainError, RunState, TaskId, TokenUsage, ToolRequest,
    VerificationReport,
};
use sketch_ports::{
    complete_structured_with_model, LlmClient, LlmMessage, LlmRequest, ModelKind, ToolExecutor,
};
use tokio_util::sync::CancellationToken;
use tracing::instrument;

const SYSTEM_PROMPT: &str = include_str!("../../../../prompts/verifier.md");

/// Structured LLM-as-a-Judge semantic verdict.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SemanticVerdict {
    pub passed: bool,
    pub feedback: String,
    #[serde(default)]
    pub failed_task_ids: Vec<TaskId>,
    #[serde(default)]
    pub criteria_assessments: Vec<CriterionAssessment>,
}

/// Runs deterministic sandbox command checks plus semantic LLM-as-a-Judge verification.
pub struct VerificationAgent {
    max_schema_repairs: usize,
}

impl Default for VerificationAgent {
    fn default() -> Self {
        Self::new(2)
    }
}

impl VerificationAgent {
    #[must_use]
    pub const fn new(max_schema_repairs: usize) -> Self {
        Self { max_schema_repairs }
    }

    /// Evaluates run outputs against `FormalSpec` and `JobRequirements`.
    #[instrument(skip(self, state, llm, tool_executor, cancel), fields(run_id = %state.run_id, stage = "verifying"))]
    pub async fn verify(
        &self,
        state: &RunState,
        llm: &dyn LlmClient,
        tool_executor: &dyn ToolExecutor,
        cancel: CancellationToken,
    ) -> Result<(VerificationReport, TokenUsage), DomainError> {
        let (report, usage, _model) = self
            .verify_with_model(state, llm, tool_executor, cancel)
            .await?;
        Ok((report, usage))
    }

    /// Same as `verify`, also returning the model name reported by the LLM response.
    #[instrument(skip(self, state, llm, tool_executor, cancel), fields(run_id = %state.run_id, stage = "verifying"))]
    pub async fn verify_with_model(
        &self,
        state: &RunState,
        llm: &dyn LlmClient,
        tool_executor: &dyn ToolExecutor,
        cancel: CancellationToken,
    ) -> Result<(VerificationReport, TokenUsage, String), DomainError> {
        let spec = state
            .formal_spec
            .as_ref()
            .ok_or_else(|| DomainError::ValidationError {
                message: "missing FormalSpec during verification".to_owned(),
            })?;
        let requirements =
            state
                .requirements
                .as_ref()
                .ok_or_else(|| DomainError::ValidationError {
                    message: "missing JobRequirements during verification".to_owned(),
                })?;

        let mut deterministic_checks = Vec::new();
        for raw_cmd in &requirements.verification_commands {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }

            let parts: Vec<&str> = raw_cmd.split_whitespace().collect();
            let Some((program, args)) = parts.split_first() else {
                continue;
            };

            let req = ToolRequest {
                run_id: state.run_id,
                task_id: None,
                tool_name: "run_command".to_owned(),
                arguments: json!({
                    "program": *program,
                    "args": args,
                }),
            };

            match tool_executor.execute(req, cancel.clone()).await {
                Ok(res) => {
                    let parsed: Option<serde_json::Value> = serde_json::from_str(&res.output)
                        .ok()
                        .or_else(|| res.error.as_deref().and_then(|e| serde_json::from_str(e).ok()));
                    let exit_code = parsed
                        .as_ref()
                        .and_then(|v| v.get("exit_code"))
                        .and_then(serde_json::Value::as_i64)
                        .and_then(|c| i32::try_from(c).ok());
                    let stdout = parsed
                        .as_ref()
                        .and_then(|v| v.get("stdout"))
                        .and_then(serde_json::Value::as_str)
                        .map_or_else(|| res.output.clone(), str::to_owned);
                    let stderr = parsed
                        .as_ref()
                        .and_then(|v| v.get("stderr"))
                        .and_then(serde_json::Value::as_str)
                        .map_or_else(|| res.error.clone().unwrap_or_default(), str::to_owned);

                    deterministic_checks.push(CheckResult {
                        command: raw_cmd.clone(),
                        passed: res.success,
                        stdout,
                        stderr,
                        exit_code,
                    });
                }
                Err(DomainError::Cancelled) => return Err(DomainError::Cancelled),
                Err(err) => {
                    deterministic_checks.push(CheckResult {
                        command: raw_cmd.clone(),
                        passed: false,
                        stdout: String::new(),
                        stderr: err.to_string(),
                        exit_code: None,
                    });
                }
            }
        }

        let spec_json = serde_json::to_string_pretty(spec).unwrap_or_else(|_| "{}".to_owned());
        let req_json =
            serde_json::to_string_pretty(requirements).unwrap_or_else(|_| "{}".to_owned());
        let checks_json =
            serde_json::to_string_pretty(&deterministic_checks).unwrap_or_else(|_| "[]".to_owned());
        let tasks_json = serde_json::to_string_pretty(&state.tasks).unwrap_or_else(|_| "{}".to_owned());

        let request = LlmRequest::new(
            ModelKind::Text,
            vec![
                LlmMessage::system(SYSTEM_PROMPT),
                LlmMessage::user(format!(
                    "Evaluate whether the run satisfies all criteria and return SemanticVerdict JSON.\n\n\
                     FormalSpec:\n{spec_json}\n\n\
                     JobRequirements:\n{req_json}\n\n\
                     TaskStates:\n{tasks_json}\n\n\
                     DeterministicChecks:\n{checks_json}"
                )),
            ],
        );

        let (verdict, usage, model) = complete_structured_with_model::<SemanticVerdict>(
            llm,
            request,
            "SemanticVerdict",
            self.max_schema_repairs,
            cancel,
        )
        .await?;

        let all_checks_passed = deterministic_checks.iter().all(|c| c.passed);
        let passed = all_checks_passed && verdict.passed;

        let feedback = if !all_checks_passed && verdict.passed {
            "One or more deterministic verification commands failed".to_owned()
        } else {
            verdict.feedback
        };

        let report = VerificationReport {
            passed,
            feedback,
            failed_task_ids: verdict.failed_task_ids,
            deterministic_checks,
            criteria_assessments: verdict.criteria_assessments,
        };

        Ok((report, usage, model))
    }
}
