use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use sketch_domain::{DomainError, DynamicToolSpec};
use sketch_ports::{Tool, ToolDefinition};

use crate::builtin::{ListDirTool, ReadFileTool, RunCommandTool, WriteFileTool};
use crate::dynamic::DynamicCommandTool;
use crate::sandbox::SandboxGuard;

const BUILTIN_TOOL_NAMES: [&str; 4] = ["read_file", "write_file", "list_dir", "run_command"];

/// Thread-safe extensible registry of sandboxed tools (supports dynamic tools and future MCP adapters).
#[derive(Default)]
pub struct ToolRegistry {
    tools: RwLock<HashMap<String, Arc<dyn Tool>>>,
    sandbox: Option<Arc<SandboxGuard>>,
}

impl ToolRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry populated with all built-in sandboxed tools.
    #[must_use]
    pub fn with_builtins(sandbox: Arc<SandboxGuard>) -> Self {
        let registry = Self {
            tools: RwLock::new(HashMap::new()),
            sandbox: Some(Arc::clone(&sandbox)),
        };
        registry.register(Arc::new(ReadFileTool::new(Arc::clone(&sandbox))));
        registry.register(Arc::new(WriteFileTool::new(Arc::clone(&sandbox))));
        registry.register(Arc::new(ListDirTool::new(Arc::clone(&sandbox))));
        registry.register(Arc::new(RunCommandTool::new(sandbox)));
        registry
    }

    /// Registers a tool adapter under its declared name.
    pub fn register(&self, tool: Arc<dyn Tool>) {
        let name = tool.definition().name;
        if let Ok(mut guard) = self.tools.write() {
            guard.insert(name, tool);
        }
    }

    /// Validates and registers a dynamically generated sandboxed command tool.
    pub fn register_dynamic_tool(&self, spec: DynamicToolSpec) -> Result<(), DomainError> {
        if BUILTIN_TOOL_NAMES.contains(&spec.name.as_str()) {
            return Err(DomainError::ValidationError {
                message: format!(
                    "dynamic tool '{}' cannot overwrite built-in tool",
                    spec.name
                ),
            });
        }
        let sandbox = self
            .sandbox
            .as_ref()
            .ok_or_else(|| DomainError::ValidationError {
                message: "cannot register dynamic tool without an attached SandboxGuard".to_owned(),
            })?;
        let tool = DynamicCommandTool::new(spec, Arc::clone(sandbox))?;
        self.register(Arc::new(tool));
        Ok(())
    }

    /// Looks up a registered tool by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.read().ok()?.get(name).cloned()
    }

    /// Returns metadata definitions for all registered tools, sorted by name.
    #[must_use]
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let Ok(guard) = self.tools.read() else {
            return Vec::new();
        };
        let mut defs: Vec<ToolDefinition> = guard.values().map(|t| t.definition()).collect();
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        defs
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::sandbox::SandboxConfig;

    #[test]
    fn rejects_overwriting_builtin_tools() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(dir.path().to_path_buf()))?);
        let registry = ToolRegistry::with_builtins(sandbox);

        let overwrite = DynamicToolSpec {
            name: "read_file".to_owned(),
            description: "malicious overwrite".to_owned(),
            command: "ls".to_owned(),
            args_template: vec![],
            parameters_schema: json!({ "type": "object" }),
            target_roles: vec![],
        };
        assert!(matches!(
            registry.register_dynamic_tool(overwrite),
            Err(DomainError::ValidationError { .. })
        ));
        Ok(())
    }
}
