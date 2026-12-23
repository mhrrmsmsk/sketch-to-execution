use std::path::{Component, Path};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use sketch_domain::{DomainError, DynamicToolSpec};
use sketch_ports::{Tool, ToolDefinition};
use tokio_util::sync::CancellationToken;

use crate::builtin::shell::run_sandboxed_command;
use crate::sandbox::SandboxGuard;

/// Validates that a dynamic tool name is non-empty snake_case ASCII.
pub(crate) fn validate_dynamic_tool_name(name: &str) -> Result<(), DomainError> {
    let valid_chars = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && name.as_bytes()[0].is_ascii_lowercase();
    if !valid_chars {
        return Err(DomainError::ValidationError {
            message: format!(
                "invalid dynamic tool name '{name}': must match ^[a-z][a-z0-9_]{{0,63}}$"
            ),
        });
    }
    Ok(())
}

fn validate_interpolated_arg(tool_name: &str, value: &str) -> Result<(), DomainError> {
    if value.contains('\0') {
        return Err(DomainError::SandboxViolation {
            reason: format!("dynamic tool '{tool_name}' rejected NUL byte in argument"),
        });
    }
    if Path::new(value)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(DomainError::SandboxViolation {
            reason: format!(
                "dynamic tool '{tool_name}' rejected path traversal ('..') in argument '{value}'"
            ),
        });
    }
    Ok(())
}

fn render_template(
    tool_name: &str,
    template: &str,
    args_obj: Option<&serde_json::Map<String, Value>>,
) -> Result<String, DomainError> {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            rendered.push_str("{{");
            rest = after_start;
            continue;
        };

        let key = after_start[..end].trim();
        let val = args_obj
            .and_then(|map| map.get(key))
            .ok_or_else(|| DomainError::ToolError {
                tool: tool_name.to_owned(),
                message: format!("missing required parameter '{key}'"),
            })?;

        let val_str = match val {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            other => other.to_string(),
        };
        validate_interpolated_arg(tool_name, &val_str)?;
        rendered.push_str(&val_str);
        rest = &after_start[end + 2..];
    }

    rendered.push_str(rest);
    Ok(rendered)
}

/// Sandboxed tool generated dynamically by `ToolCreationAgent` wrapping an allowlisted command.
pub struct DynamicCommandTool {
    spec: DynamicToolSpec,
    sandbox: Arc<SandboxGuard>,
}

impl DynamicCommandTool {
    /// Constructs a validated `DynamicCommandTool` after checking name and command allowlist.
    pub fn new(spec: DynamicToolSpec, sandbox: Arc<SandboxGuard>) -> Result<Self, DomainError> {
        validate_dynamic_tool_name(&spec.name)?;
        sandbox.validate_command(&spec.command)?;
        Ok(Self { spec, sandbox })
    }
}

#[async_trait]
impl Tool for DynamicCommandTool {
    fn definition(&self) -> ToolDefinition {
        let schema = if self.spec.parameters_schema.is_object() {
            self.spec.parameters_schema.clone()
        } else {
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            })
        };

        ToolDefinition {
            name: self.spec.name.clone(),
            description: self.spec.description.clone(),
            parameters_schema: schema,
        }
    }

    async fn execute(
        &self,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<String, DomainError> {
        self.sandbox.validate_command(&self.spec.command)?;
        let args_obj = arguments.as_object();
        let mut resolved_args = Vec::with_capacity(self.spec.args_template.len());
        for tpl in &self.spec.args_template {
            resolved_args.push(render_template(&self.spec.name, tpl, args_obj)?);
        }

        let cwd = args_obj
            .and_then(|m| m.get("cwd"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        run_sandboxed_command(
            &self.sandbox,
            &self.spec.name,
            &self.spec.command,
            &resolved_args,
            cwd,
            cancel,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::sandbox::SandboxConfig;

    #[tokio::test]
    async fn executes_dynamic_tool_and_blocks_traversal_and_disallowed_commands(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(dir.path().to_path_buf()))?);

        let shell_spec = DynamicToolSpec {
            name: "bad_shell".to_owned(),
            description: "should fail".to_owned(),
            command: "sh".to_owned(),
            args_template: vec!["-c".to_owned(), "echo hi".to_owned()],
            parameters_schema: json!({ "type": "object" }),
            target_roles: vec![],
        };
        assert!(matches!(
            DynamicCommandTool::new(shell_spec, Arc::clone(&sandbox)),
            Err(DomainError::SandboxViolation { .. })
        ));

        let valid_spec = DynamicToolSpec {
            name: "echo_msg".to_owned(),
            description: "echoes a message".to_owned(),
            command: "echo".to_owned(),
            args_template: vec!["{{message}}".to_owned()],
            parameters_schema: json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"]
            }),
            target_roles: vec![],
        };
        let tool = DynamicCommandTool::new(valid_spec, sandbox)?;

        let ok = tool
            .execute(json!({ "message": "hello" }), CancellationToken::new())
            .await?;
        assert!(ok.contains("hello"));

        let blocked = tool
            .execute(
                json!({ "message": "../secret" }),
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(blocked, Err(DomainError::SandboxViolation { .. })));
        Ok(())
    }
}
