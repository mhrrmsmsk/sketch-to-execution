use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use sketch_domain::DomainError;
use sketch_ports::{Tool, ToolDefinition};
use tokio_util::sync::CancellationToken;

use crate::sandbox::SandboxGuard;

/// Built-in sandboxed `read_file` tool.
pub struct ReadFileTool {
    sandbox: Arc<SandboxGuard>,
}

impl ReadFileTool {
    #[must_use]
    pub fn new(sandbox: Arc<SandboxGuard>) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
struct ReadFileArgs {
    path: String,
}

#[async_trait]
impl Tool for ReadFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read_file".to_owned(),
            description: "Reads a UTF-8 text file inside the sandboxed workspace.".to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative path within workspace" }
                },
                "required": ["path"]
            }),
        }
    }

    async fn execute(
        &self,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<String, DomainError> {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        let args: ReadFileArgs = serde_json::from_value(arguments).map_err(|err| {
            DomainError::ToolError {
                tool: "read_file".to_owned(),
                message: format!("invalid arguments: {err}"),
            }
        })?;

        let resolved = self.sandbox.resolve_existing_path(&args.path)?;
        let metadata = tokio::fs::metadata(&resolved)
            .await
            .map_err(|err| DomainError::ToolError {
                tool: "read_file".to_owned(),
                message: format!("failed to stat '{}': {err}", args.path),
            })?;

        if metadata.len() > self.sandbox.max_file_bytes() as u64 {
            return Err(DomainError::ToolError {
                tool: "read_file".to_owned(),
                message: format!(
                    "file '{}' ({} bytes) exceeds limit of {} bytes",
                    args.path,
                    metadata.len(),
                    self.sandbox.max_file_bytes()
                ),
            });
        }

        let bytes = tokio::select! {
            () = cancel.cancelled() => return Err(DomainError::Cancelled),
            res = tokio::fs::read(&resolved) => res.map_err(|err| DomainError::ToolError {
                tool: "read_file".to_owned(),
                message: format!("failed to read '{}': {err}", args.path),
            })?,
        };

        let (text, _truncated) = self.sandbox.truncate_bytes(&bytes);
        Ok(text)
    }
}

/// Built-in sandboxed `write_file` tool.
pub struct WriteFileTool {
    sandbox: Arc<SandboxGuard>,
}

impl WriteFileTool {
    #[must_use]
    pub fn new(sandbox: Arc<SandboxGuard>) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
struct WriteFileArgs {
    path: String,
    content: String,
}

#[async_trait]
impl Tool for WriteFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "write_file".to_owned(),
            description: "Writes UTF-8 content to a file inside the sandboxed workspace."
                .to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative path within workspace" },
                    "content": { "type": "string", "description": "UTF-8 file contents" }
                },
                "required": ["path", "content"]
            }),
        }
    }

    async fn execute(
        &self,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<String, DomainError> {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        let args: WriteFileArgs = serde_json::from_value(arguments).map_err(|err| {
            DomainError::ToolError {
                tool: "write_file".to_owned(),
                message: format!("invalid arguments: {err}"),
            }
        })?;

        if args.content.len() > self.sandbox.max_file_bytes() {
            return Err(DomainError::ToolError {
                tool: "write_file".to_owned(),
                message: format!(
                    "content size ({} bytes) exceeds limit of {} bytes",
                    args.content.len(),
                    self.sandbox.max_file_bytes()
                ),
            });
        }

        let resolved = self.sandbox.resolve_write_path(&args.path)?;
        if resolved == self.sandbox.workspace_root() {
            return Err(DomainError::ToolError {
                tool: "write_file".to_owned(),
                message: format!("path '{}' points to the workspace root directory", args.path),
            });
        }
        if let Some(parent) = resolved.parent() {
            if !parent.starts_with(self.sandbox.workspace_root()) {
                return Err(DomainError::SandboxViolation {
                    reason: format!("parent directory for '{}' escapes workspace sandbox", args.path),
                });
            }
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|err| DomainError::ToolError {
                    tool: "write_file".to_owned(),
                    message: format!("failed to create parent directory: {err}"),
                })?;
        }

        tokio::select! {
            () = cancel.cancelled() => return Err(DomainError::Cancelled),
            res = tokio::fs::write(&resolved, args.content.as_bytes()) => res.map_err(|err| {
                DomainError::ToolError {
                    tool: "write_file".to_owned(),
                    message: format!("failed to write '{}': {err}", args.path),
                }
            })?,
        }

        Ok(format!("wrote {} bytes to {}", args.content.len(), args.path))
    }
}

/// Built-in sandboxed `list_dir` tool.
pub struct ListDirTool {
    sandbox: Arc<SandboxGuard>,
}

impl ListDirTool {
    #[must_use]
    pub fn new(sandbox: Arc<SandboxGuard>) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
struct ListDirArgs {
    #[serde(default = "default_dir")]
    path: String,
}

fn default_dir() -> String {
    ".".to_owned()
}

#[async_trait]
impl Tool for ListDirTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_dir".to_owned(),
            description: "Lists entries in a directory inside the sandboxed workspace.".to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory path relative to workspace", "default": "." }
                }
            }),
        }
    }

    async fn execute(
        &self,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<String, DomainError> {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        let args: ListDirArgs = serde_json::from_value(arguments).map_err(|err| {
            DomainError::ToolError {
                tool: "list_dir".to_owned(),
                message: format!("invalid arguments: {err}"),
            }
        })?;

        let resolved = self.sandbox.resolve_existing_path(&args.path)?;
        let mut reader =
            tokio::fs::read_dir(&resolved)
                .await
                .map_err(|err| DomainError::ToolError {
                    tool: "list_dir".to_owned(),
                    message: format!("failed to read directory '{}': {err}", args.path),
                })?;

        let mut entries = Vec::new();
        while let Some(entry) = reader.next_entry().await.map_err(|err| {
            DomainError::ToolError {
                tool: "list_dir".to_owned(),
                message: format!("failed to iterate directory '{}': {err}", args.path),
            }
        })? {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let file_type = entry.file_type().await.ok();
            let suffix = if file_type.is_some_and(|ft| ft.is_dir()) {
                "/"
            } else {
                ""
            };
            entries.push(format!("{name}{suffix}"));
        }

        entries.sort();
        Ok(entries.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::sandbox::SandboxConfig;

    #[tokio::test]
    async fn write_file_creates_missing_parent_directories(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(dir.path().to_path_buf()))?);
        let tool = WriteFileTool::new(sandbox);

        for (rel, body) in [
            ("static/index.html", "<h1>hello</h1>"),
            ("src/nested/main.rs", "fn main() {}\n"),
        ] {
            let res = tool
                .execute(
                    json!({ "path": rel, "content": body }),
                    CancellationToken::new(),
                )
                .await?;
            assert!(res.contains(rel));
            let written = tokio::fs::read_to_string(dir.path().join(rel)).await?;
            assert_eq!(written, body);
        }

        let root_err = tool
            .execute(
                json!({ "path": ".", "content": "nope" }),
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(root_err, Err(DomainError::ToolError { .. })));
        Ok(())
    }
}
