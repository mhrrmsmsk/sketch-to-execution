use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{RunId, TaskId};

/// Specification for a dynamic sandboxed command tool created by `ToolCreationAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DynamicToolSpec {
    pub name: String,
    pub description: String,
    pub command: String,
    #[serde(default)]
    pub args_template: Vec<String>,
    #[serde(default)]
    pub parameters_schema: Value,
    #[serde(default)]
    pub target_roles: Vec<String>,
}

/// Request routed from a worker or verifier agent to `ToolManagementAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRequest {
    pub run_id: RunId,
    pub task_id: Option<TaskId>,
    pub tool_name: String,
    pub arguments: Value,
}

/// Reply returned by `ToolManagementAgent` over a `oneshot` channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_name: String,
    pub success: bool,
    pub output: String,
    pub error: Option<String>,
    pub duration_ms: u64,
}

/// Immutable audit record written for every tool invocation attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAuditEntry {
    pub id: String,
    pub run_id: RunId,
    pub task_id: Option<TaskId>,
    pub tool_name: String,
    pub arguments_json: String,
    pub success: bool,
    pub output_preview: String,
    pub error: Option<String>,
    pub duration_ms: u64,
    pub timestamp: DateTime<Utc>,
}
