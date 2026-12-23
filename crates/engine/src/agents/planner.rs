use sketch_domain::{
    DomainError, ExecutionPlan, FormalSpec, JobRequirements, TokenUsage, WorkerProfile,
};
use sketch_ports::{complete_structured_with_model, LlmClient, LlmMessage, LlmRequest, ModelKind};
use tokio_util::sync::CancellationToken;

const SYSTEM_PROMPT: &str = include_str!("../../../../prompts/planner.md");

/// Produces and strictly validates an acyclic `ExecutionPlan` DAG.
pub struct PlannerAgent {
    max_schema_repairs: usize,
}

impl Default for PlannerAgent {
    fn default() -> Self {
        Self::new(2)
    }
}

impl PlannerAgent {
    #[must_use]
    pub const fn new(max_schema_repairs: usize) -> Self {
        Self { max_schema_repairs }
    }

    /// Generates an `ExecutionPlan` and rejects cycles or invalid dependencies before execution.
    #[allow(clippy::too_many_arguments)]
    pub async fn run(
        &self,
        llm: &dyn LlmClient,
        spec: &FormalSpec,
        requirements: &JobRequirements,
        instructions: Option<&str>,
        worker_profiles: &[WorkerProfile],
        feedback: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(ExecutionPlan, TokenUsage), DomainError> {
        let (plan, usage, _model) = self
            .run_with_model(
                llm,
                spec,
                requirements,
                instructions,
                worker_profiles,
                feedback,
                cancel,
            )
            .await?;
        Ok((plan, usage))
    }

    /// Same as `run`, also returning the model name reported by the LLM response.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_with_model(
        &self,
        llm: &dyn LlmClient,
        spec: &FormalSpec,
        requirements: &JobRequirements,
        instructions: Option<&str>,
        worker_profiles: &[WorkerProfile],
        feedback: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(ExecutionPlan, TokenUsage, String), DomainError> {
        let spec_json = serde_json::to_string_pretty(spec).map_err(|err| {
            DomainError::ValidationError {
                message: format!("failed to serialize FormalSpec: {err}"),
            }
        })?;
        let req_json = serde_json::to_string_pretty(requirements).map_err(|err| {
            DomainError::ValidationError {
                message: format!("failed to serialize JobRequirements: {err}"),
            }
        })?;
        let env_json = serde_json::to_string_pretty(&requirements.environment)
            .unwrap_or_else(|_| "{}".to_owned());

        let mut prompt = format!(
            "Create a valid acyclic ExecutionPlan DAG JSON for the specification and requirements below.\n\n\
             FormalSpec:\n{spec_json}\n\nJobRequirements:\n{req_json}\n\nTargetEnvironment:\n{env_json}"
        );
        if let Some(instr) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
            prompt.push_str(&format!(
                "\n\nUSER_INSTRUCTIONS / TARGET_STACK (MUST FOLLOW STRICTLY):\n{instr}\n\
                 Plan tasks strictly for the requested language, framework, and database."
            ));
        }
        if !worker_profiles.is_empty() {
            prompt.push_str(
                "\n\nAVAILABLE_WORKER_ROLES (set `assigned_role` on every TaskNode to one of these `role_key` values):",
            );
            for profile in worker_profiles {
                prompt.push_str(&format!(
                    "\n- role_key=\"{}\" | name=\"{}\" | description=\"{}\" | allowed_tools={:?}",
                    profile.role_key, profile.name, profile.description, profile.allowed_tools
                ));
            }
        }
        if let Some(fb) = feedback {
            prompt.push_str(&format!("\n\nPrevious verification feedback to address:\n{fb}"));
        }

        let request = LlmRequest::new(
            ModelKind::Text,
            vec![LlmMessage::system(SYSTEM_PROMPT), LlmMessage::user(prompt)],
        );

        let (plan, usage, model) = complete_structured_with_model::<ExecutionPlan>(
            llm,
            request,
            "ExecutionPlan",
            self.max_schema_repairs,
            cancel,
        )
        .await?;

        // Strictly reject empty plans, duplicate IDs, unknown deps, and cycles.
        plan.validate()?;

        Ok((plan, usage, model))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use serde_json::json;
    use sketch_ports::{LlmResponse, ToolChatRequest, ToolChatResponse};

    use super::*;

    struct CaptureLlm {
        captured_prompt: Mutex<Option<String>>,
    }

    #[async_trait]
    impl LlmClient for CaptureLlm {
        async fn complete(
            &self,
            request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<LlmResponse, DomainError> {
            if let Ok(mut guard) = self.captured_prompt.lock() {
                *guard = request.messages.last().map(|m| m.text.clone());
            }
            Ok(LlmResponse {
                content: json!({
                    "summary": "plan",
                    "tasks": [{
                        "id": "t1",
                        "title": "Init",
                        "description": "Init app",
                        "dependencies": [],
                        "expected_outputs": [],
                        "assigned_role": "backend_dev"
                    }]
                })
                .to_string(),
                usage: TokenUsage::new(10, 5),
                model: "test".to_owned(),
            })
        }

        async fn chat_with_tools(
            &self,
            _request: ToolChatRequest,
            _cancel: CancellationToken,
        ) -> Result<ToolChatResponse, DomainError> {
            Err(DomainError::LlmError {
                message: "unexpected tool chat".to_owned(),
                retryable: false,
            })
        }
    }

    #[tokio::test]
    async fn injects_instructions_and_roles_into_planner_prompt(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let llm = CaptureLlm {
            captured_prompt: Mutex::new(None),
        };
        let spec = FormalSpec {
            summary: "api".to_owned(),
            components: vec![],
            relationships: vec![],
            constraints: vec![],
        };
        let reqs = JobRequirements {
            functional_requirements: vec![],
            non_functional_requirements: vec![],
            acceptance_criteria: vec![],
            verification_commands: vec![],
            environment: sketch_domain::EnvironmentSpec::default(),
        };
        let profiles = WorkerProfile::default_seeds();
        let agent = PlannerAgent::new(0);
        let (plan, _) = agent
            .run(
                &llm,
                &spec,
                &reqs,
                Some("Node/Express + SQLite"),
                &profiles,
                None,
                CancellationToken::new(),
            )
            .await?;

        let seen = llm
            .captured_prompt
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default();
        assert!(seen.contains("USER_INSTRUCTIONS / TARGET_STACK"));
        assert!(seen.contains("Node/Express + SQLite"));
        assert!(seen.contains("AVAILABLE_WORKER_ROLES"));
        assert!(seen.contains("backend_dev"));
        assert!(seen.contains("frontend_dev"));
        assert_eq!(plan.tasks[0].assigned_role.as_deref(), Some("backend_dev"));
        Ok(())
    }
}
