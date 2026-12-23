use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sketch_domain::{
    DomainError, DynamicToolSpec, ExecutionPlan, FormalSpec, JobRequirements, TokenUsage,
    WorkerProfile,
};
use sketch_ports::{
    complete_structured_with_model, LlmClient, LlmMessage, LlmRequest, ModelKind, ToolExecutor,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

const SYSTEM_PROMPT: &str = include_str!("../../../../prompts/tool_creator.md");

/// Structured proposal returned by `ToolCreationAgent`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct DynamicToolSet {
    #[serde(default)]
    pub tools: Vec<DynamicToolSpec>,
}

/// Designs and registers safe, project-specific sandboxed tools for worker agents.
pub struct ToolCreationAgent {
    max_schema_repairs: usize,
}

impl Default for ToolCreationAgent {
    fn default() -> Self {
        Self::new(2)
    }
}

impl ToolCreationAgent {
    #[must_use]
    pub const fn new(max_schema_repairs: usize) -> Self {
        Self { max_schema_repairs }
    }

    /// Generates and registers validated dynamic tools, returning only the tools accepted by the sandbox.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_and_register(
        &self,
        llm: &dyn LlmClient,
        tool_executor: &dyn ToolExecutor,
        spec: &FormalSpec,
        requirements: &JobRequirements,
        plan: &ExecutionPlan,
        worker_profiles: &[WorkerProfile],
        cancel: CancellationToken,
    ) -> Result<(Vec<DynamicToolSpec>, TokenUsage, String), DomainError> {
        let spec_json = serde_json::to_string_pretty(spec).unwrap_or_else(|_| "{}".to_owned());
        let env_json =
            serde_json::to_string_pretty(&requirements.environment).unwrap_or_else(|_| "{}".to_owned());
        let plan_json = serde_json::to_string_pretty(plan).unwrap_or_else(|_| "{}".to_owned());
        let roles: Vec<&str> = worker_profiles.iter().map(|w| w.role_key.as_str()).collect();

        let prompt = format!(
            "Propose 1 to 3 helpful, strictly sandboxed dynamic tools for this project.\n\n\
             FormalSpec:\n{spec_json}\n\n\
             Environment:\n{env_json}\n\n\
             ExecutionPlan:\n{plan_json}\n\n\
             ActiveRoles: {roles:?}"
        );

        let request = LlmRequest::new(
            ModelKind::Text,
            vec![LlmMessage::system(SYSTEM_PROMPT), LlmMessage::user(prompt)],
        );

        let (tool_set, usage, model) = complete_structured_with_model::<DynamicToolSet>(
            llm,
            request,
            "DynamicToolSet",
            self.max_schema_repairs,
            cancel,
        )
        .await?;

        let mut registered = Vec::new();
        for spec in tool_set.tools.into_iter().take(5) {
            match tool_executor.register_dynamic_tool(spec.clone()) {
                Ok(()) => {
                    debug!(tool_name = %spec.name, command = %spec.command, "registered dynamic tool");
                    registered.push(spec);
                }
                Err(err) => {
                    warn!(tool_name = %spec.name, error = %err, "rejected unsafe dynamic tool proposal");
                }
            }
        }

        Ok((registered, usage, model))
    }
}
