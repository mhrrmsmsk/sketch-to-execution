use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sketch_domain::{DomainError, DynamicToolSpec, ToolRequest, ToolResult};
use tokio_util::sync::CancellationToken;

/// Self-describing metadata for a registered tool (compatible with future MCP tools).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters_schema: Value,
}

/// Port implemented by individual sandboxed tools (built-in or MCP adapters).
#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;

    async fn execute(
        &self,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<String, DomainError>;
}

/// Port used by worker and verifier agents to invoke tools through the central manager.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    fn available_tools(&self) -> Vec<ToolDefinition>;

    async fn execute(
        &self,
        request: ToolRequest,
        cancel: CancellationToken,
    ) -> Result<ToolResult, DomainError>;

    /// Registers a validated dynamic sandboxed tool into the active registry.
    fn register_dynamic_tool(&self, _spec: DynamicToolSpec) -> Result<(), DomainError> {
        Ok(())
    }
}
