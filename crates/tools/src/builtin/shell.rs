use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use sketch_domain::DomainError;
use sketch_ports::{Tool, ToolDefinition};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::sandbox::SandboxGuard;

/// Built-in sandboxed `run_command` tool executing allowlisted binaries directly (no shell).
pub struct RunCommandTool {
    sandbox: Arc<SandboxGuard>,
}

impl RunCommandTool {
    #[must_use]
    pub fn new(sandbox: Arc<SandboxGuard>) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
struct RunCommandArgs {
    #[serde(alias = "command")]
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
}

async fn read_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    let mut collected = Vec::new();
    let mut buf = [0u8; 4096];
    let limit = max_bytes.saturating_add(1);

    loop {
        let read = reader.read(&mut buf).await?;
        if read == 0 {
            break;
        }
        let remaining = limit.saturating_sub(collected.len());
        if remaining > 0 {
            let take = read.min(remaining);
            collected.extend_from_slice(&buf[..take]);
        }
        // Keep draining until EOF so the child never stalls on a full pipe.
    }

    Ok(collected)
}

/// Executes an allowlisted command directly inside the sandboxed workspace (no shell),
/// enforcing timeout and capped stdout/stderr limits.
pub(crate) async fn run_sandboxed_command(
    sandbox: &SandboxGuard,
    tool_label: &str,
    program: &str,
    args: &[String],
    cwd: Option<&str>,
    cancel: CancellationToken,
) -> Result<String, DomainError> {
    if cancel.is_cancelled() {
        return Err(DomainError::Cancelled);
    }

    sandbox.validate_command(program)?;

    let working_dir = match cwd {
        Some(rel) => sandbox.resolve_existing_path(rel)?,
        None => sandbox.workspace_root().to_path_buf(),
    };

    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| DomainError::ToolError {
        tool: tool_label.to_owned(),
        message: format!("failed to spawn '{program}': {err}"),
    })?;

    let max_bytes = sandbox.max_output_bytes();
    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| tokio::spawn(read_capped(stdout, max_bytes)));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(read_capped(stderr, max_bytes)));

    let timeout = sandbox.command_timeout();
    let status = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(DomainError::Cancelled);
        }
        outcome = tokio::time::timeout(timeout, child.wait()) => {
            match outcome {
                Ok(res) => res.map_err(|err| DomainError::ToolError {
                    tool: tool_label.to_owned(),
                    message: format!("failed waiting for '{program}': {err}"),
                })?,
                Err(_elapsed) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(DomainError::ToolError {
                        tool: tool_label.to_owned(),
                        message: format!(
                            "command '{program}' timed out after {}ms",
                            timeout.as_millis()
                        ),
                    });
                }
            }
        }
    };

    let stdout_bytes = match stdout_handle {
        Some(handle) => handle
            .await
            .map_err(|err| DomainError::ToolError {
                tool: tool_label.to_owned(),
                message: format!("stdout task failed: {err}"),
            })?
            .unwrap_or_default(),
        None => Vec::new(),
    };

    let stderr_bytes = match stderr_handle {
        Some(handle) => handle
            .await
            .map_err(|err| DomainError::ToolError {
                tool: tool_label.to_owned(),
                message: format!("stderr task failed: {err}"),
            })?
            .unwrap_or_default(),
        None => Vec::new(),
    };

    let (stdout, _) = sandbox.truncate_bytes(&stdout_bytes);
    let (stderr, _) = sandbox.truncate_bytes(&stderr_bytes);

    let payload = json!({
        "exit_code": status.code(),
        "success": status.success(),
        "stdout": stdout,
        "stderr": stderr,
    });

    let encoded = serde_json::to_string(&payload).map_err(|err| DomainError::ToolError {
        tool: tool_label.to_owned(),
        message: format!("failed to serialize command output: {err}"),
    })?;

    if !status.success() {
        return Err(DomainError::ToolError {
            tool: tool_label.to_owned(),
            message: encoded,
        });
    }

    Ok(encoded)
}

#[async_trait]
impl Tool for RunCommandTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "run_command".to_owned(),
            description:
                "Executes an allowlisted program directly inside the sandboxed workspace (no shell)."
                    .to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "program": { "type": "string", "description": "Allowlisted binary name" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string", "description": "Optional relative working directory" }
                },
                "required": ["program"]
            }),
        }
    }

    async fn execute(
        &self,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<String, DomainError> {
        let args: RunCommandArgs = serde_json::from_value(arguments).map_err(|err| {
            DomainError::ToolError {
                tool: "run_command".to_owned(),
                message: format!("invalid arguments: {err}"),
            }
        })?;

        run_sandboxed_command(
            &self.sandbox,
            "run_command",
            &args.program,
            &args.args,
            args.cwd.as_deref(),
            cancel,
        )
        .await
    }
}
