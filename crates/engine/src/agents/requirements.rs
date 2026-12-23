use sketch_domain::{DomainError, FormalSpec, JobRequirements, TokenUsage};
use sketch_ports::{complete_structured_with_model, LlmClient, LlmMessage, LlmRequest, ModelKind};
use tokio_util::sync::CancellationToken;

const SYSTEM_PROMPT: &str = include_str!("../../../../prompts/requirements.md");

/// Transforms a `FormalSpec` into concrete `JobRequirements`.
pub struct RequirementsAgent {
    max_schema_repairs: usize,
}

impl Default for RequirementsAgent {
    fn default() -> Self {
        Self::new(2)
    }
}

impl RequirementsAgent {
    #[must_use]
    pub const fn new(max_schema_repairs: usize) -> Self {
        Self { max_schema_repairs }
    }

    /// Derives functional requirements, acceptance criteria, and verification commands.
    pub async fn run(
        &self,
        llm: &dyn LlmClient,
        spec: &FormalSpec,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(JobRequirements, TokenUsage), DomainError> {
        let (reqs, usage, _model) = self
            .run_with_model(llm, spec, instructions, cancel)
            .await?;
        Ok((reqs, usage))
    }

    /// Same as `run`, also returning the model name reported by the LLM response.
    pub async fn run_with_model(
        &self,
        llm: &dyn LlmClient,
        spec: &FormalSpec,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(JobRequirements, TokenUsage, String), DomainError> {
        let spec_json = serde_json::to_string_pretty(spec).map_err(|err| {
            DomainError::ValidationError {
                message: format!("failed to serialize FormalSpec: {err}"),
            }
        })?;

        let mut prompt = format!(
            "Derive JobRequirements JSON (including the `environment` object) from this FormalSpec:\n{spec_json}"
        );
        if let Some(instr) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
            prompt.push_str(&format!(
                "\n\nUSER_INSTRUCTIONS / TARGET_STACK (MUST FOLLOW STRICTLY):\n{instr}\n\
                 Target the requested language, framework, database, environment, and matching verification commands."
            ));
        }

        let request = LlmRequest::new(
            ModelKind::Text,
            vec![LlmMessage::system(SYSTEM_PROMPT), LlmMessage::user(prompt)],
        );

        complete_structured_with_model::<JobRequirements>(
            llm,
            request,
            "JobRequirements",
            self.max_schema_repairs,
            cancel,
        )
        .await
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
                    "functional_requirements": [],
                    "non_functional_requirements": [],
                    "acceptance_criteria": [],
                    "verification_commands": []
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
    async fn injects_instructions_into_requirements_prompt(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let llm = CaptureLlm {
            captured_prompt: Mutex::new(None),
        };
        let spec = FormalSpec {
            summary: "todo app".to_owned(),
            components: vec![],
            relationships: vec![],
            constraints: vec![],
        };
        let agent = RequirementsAgent::new(0);
        let _ = agent
            .run(
                &llm,
                &spec,
                Some("Python/FastAPI + PostgreSQL"),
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
        assert!(seen.contains("Python/FastAPI + PostgreSQL"));
        Ok(())
    }
}
