use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use sketch_domain::DomainError;

/// Configuration governing sandbox isolation and execution limits.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub workspace_dir: PathBuf,
    pub allowed_commands: HashSet<String>,
    pub command_timeout: Duration,
    pub max_output_bytes: usize,
    pub max_file_bytes: usize,
}

impl SandboxConfig {
    /// Creates a restrictive default sandbox configuration anchored at `workspace_dir`.
    #[must_use]
    pub fn new(workspace_dir: PathBuf) -> Self {
        let allowed_commands = [
            "cargo", "rustc", "mkdir", "ls", "cat", "echo", "pwd", "wc", "head", "tail", "grep",
            "find", "git", "sqlite3", "python3", "node", "npm",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        Self {
            workspace_dir,
            allowed_commands,
            command_timeout: Duration::from_secs(30),
            max_output_bytes: 64 * 1024,
            max_file_bytes: 2 * 1024 * 1024,
        }
    }

    /// Adds a command binary name to the allowlist.
    #[must_use]
    pub fn with_allowed_command(mut self, command: impl Into<String>) -> Self {
        self.allowed_commands.insert(command.into());
        self
    }

    /// Sets the per-command execution timeout.
    #[must_use]
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// Sets the maximum stdout/stderr bytes retained per command.
    #[must_use]
    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }
}

/// Security boundary enforcing canonical path confinement, command allowlisting, and size limits.
#[derive(Debug, Clone)]
pub struct SandboxGuard {
    canonical_workspace: PathBuf,
    config: SandboxConfig,
}

impl SandboxGuard {
    /// Ensures `workspace_dir` exists and canonicalizes it as the sandbox root.
    pub fn new(config: SandboxConfig) -> Result<Self, DomainError> {
        std::fs::create_dir_all(&config.workspace_dir).map_err(|err| DomainError::ToolError {
            tool: "sandbox".to_owned(),
            message: format!(
                "failed to create workspace directory '{}': {err}",
                config.workspace_dir.display()
            ),
        })?;

        let canonical_workspace =
            std::fs::canonicalize(&config.workspace_dir).map_err(|err| DomainError::ToolError {
                tool: "sandbox".to_owned(),
                message: format!(
                    "failed to canonicalize workspace directory '{}': {err}",
                    config.workspace_dir.display()
                ),
            })?;

        Ok(Self {
            canonical_workspace,
            config,
        })
    }

    /// Returns the canonicalized workspace root path.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.canonical_workspace
    }

    /// Returns the configured command timeout.
    #[must_use]
    pub fn command_timeout(&self) -> Duration {
        self.config.command_timeout
    }

    /// Returns the maximum stdout/stderr bytes permitted per command.
    #[must_use]
    pub fn max_output_bytes(&self) -> usize {
        self.config.max_output_bytes
    }

    /// Returns the maximum file read/write size in bytes.
    #[must_use]
    pub fn max_file_bytes(&self) -> usize {
        self.config.max_file_bytes
    }

    /// Canonicalizes an existing path and rejects any path escaping `workspace_root`.
    pub fn resolve_existing_path(&self, raw: &str) -> Result<PathBuf, DomainError> {
        let candidate = self.join_candidate(raw)?;
        if !candidate.starts_with(&self.canonical_workspace) {
            return Err(DomainError::SandboxViolation {
                reason: format!("path '{raw}' escapes workspace sandbox"),
            });
        }
        let canonical = std::fs::canonicalize(&candidate).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                DomainError::ToolError {
                    tool: "sandbox".to_owned(),
                    message: format!("path not found: '{raw}'"),
                }
            } else {
                DomainError::SandboxViolation {
                    reason: format!("cannot canonicalize path '{raw}': {err}"),
                }
            }
        })?;

        if !canonical.starts_with(&self.canonical_workspace) {
            return Err(DomainError::SandboxViolation {
                reason: format!("path '{raw}' escapes workspace sandbox"),
            });
        }

        Ok(canonical)
    }

    /// Validates a target write path (which may not exist yet) against workspace confinement
    /// and symlink escapes via canonicalization of the nearest existing ancestor.
    pub fn resolve_write_path(&self, raw: &str) -> Result<PathBuf, DomainError> {
        let candidate = self.join_candidate(raw)?;
        let normalized = lexical_normalize(&candidate)?;

        if !normalized.starts_with(&self.canonical_workspace) {
            return Err(DomainError::SandboxViolation {
                reason: format!("write path '{raw}' escapes workspace sandbox"),
            });
        }

        // Canonicalize the deepest existing ancestor to defeat symlink escapes.
        let mut ancestor = normalized.as_path();
        let mut suffix: Vec<std::ffi::OsString> = Vec::new();
        while !ancestor.exists() {
            let Some(name) = ancestor.file_name() else {
                return Err(DomainError::SandboxViolation {
                    reason: format!("write path '{raw}' has no valid ancestor inside workspace"),
                });
            };
            suffix.push(name.to_os_string());
            let Some(parent) = ancestor.parent() else {
                return Err(DomainError::SandboxViolation {
                    reason: format!("write path '{raw}' escapes workspace root"),
                });
            };
            ancestor = parent;
        }

        let canonical_ancestor = std::fs::canonicalize(ancestor).map_err(|err| {
            DomainError::SandboxViolation {
                reason: format!("failed to canonicalize ancestor for '{raw}': {err}"),
            }
        })?;

        if !canonical_ancestor.starts_with(&self.canonical_workspace) {
            return Err(DomainError::SandboxViolation {
                reason: format!("write path '{raw}' resolves outside workspace via symlink"),
            });
        }

        let mut resolved = canonical_ancestor;
        for part in suffix.into_iter().rev() {
            resolved.push(part);
        }

        if !resolved.starts_with(&self.canonical_workspace) {
            return Err(DomainError::SandboxViolation {
                reason: format!("write path '{raw}' escapes workspace sandbox"),
            });
        }

        Ok(resolved)
    }

    /// Rejects path-qualified binaries and commands not in the configured allowlist.
    pub fn validate_command(&self, program: &str) -> Result<(), DomainError> {
        let trimmed = program.trim();
        if trimmed.is_empty() {
            return Err(DomainError::SandboxViolation {
                reason: "command program must not be empty".to_owned(),
            });
        }
        if trimmed.contains('/') || trimmed.contains('\\') {
            return Err(DomainError::SandboxViolation {
                reason: format!("command '{trimmed}' must not contain path separators"),
            });
        }
        if !self.config.allowed_commands.contains(trimmed) {
            return Err(DomainError::SandboxViolation {
                reason: format!("command '{trimmed}' is not in the sandbox allowlist"),
            });
        }
        Ok(())
    }

    /// Converts bytes to lossy UTF-8 truncated to `max_output_bytes`.
    #[must_use]
    pub fn truncate_bytes(&self, bytes: &[u8]) -> (String, bool) {
        if bytes.len() <= self.config.max_output_bytes {
            return (String::from_utf8_lossy(bytes).into_owned(), false);
        }
        let clipped = &bytes[..self.config.max_output_bytes];
        let mut text = String::from_utf8_lossy(clipped).into_owned();
        text.push_str("\n...[output truncated]...");
        (text, true)
    }

    fn join_candidate(&self, raw: &str) -> Result<PathBuf, DomainError> {
        if raw.contains('\0') {
            return Err(DomainError::SandboxViolation {
                reason: "path must not contain null bytes".to_owned(),
            });
        }
        let path = Path::new(raw);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.canonical_workspace.join(path)
        };
        lexical_normalize(&joined)
    }
}

fn lexical_normalize(path: &Path) -> Result<PathBuf, DomainError> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(DomainError::SandboxViolation {
                        reason: format!("path '{}' attempts traversal above root", path.display()),
                    });
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Ok(normalized)
}
