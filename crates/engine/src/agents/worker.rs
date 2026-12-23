use serde_json::{json, Value};
use sketch_domain::{
    DomainError, DynamicToolSpec, EnvironmentSpec, RunId, TaskNode, TokenUsage, ToolRequest,
    WorkerProfile,
};
use sketch_ports::{
    LlmClient, LlmMessage, LlmMessageRole, ToolCall, ToolChatRequest, ToolDefinition, ToolExecutor,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, instrument};

const SYSTEM_PROMPT: &str = include_str!("../../../../prompts/worker.md");
const MAX_CONSECUTIVE_IDENTICAL_FAILURES: usize = 3;
const RUN_COMMAND_MAX_CHARS: usize = 2_000;
const READ_FILE_MAX_CHARS: usize = 4_000;
const MANIFEST_PREVIEW_MAX_CHARS: usize = 2_000;
const MAX_RECENT_TOOL_MESSAGES: usize = 3;
const PRUNED_TOOL_PLACEHOLDER: &str =
    r#"{"pruned": true, "note": "earlier tool output omitted to save context"}"#;
const KEY_MANIFEST_FILES: [&str; 4] = [
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "requirements.txt",
];
/// Default maximum number of tool-calling turns allowed per worker task.
pub const DEFAULT_MAX_WORKER_STEPS: usize = 25;

/// Reads an optional positive `MAX_WORKER_STEPS` override from the environment.
#[must_use]
pub fn max_worker_steps_from_env() -> Option<usize> {
    std::env::var("MAX_WORKER_STEPS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
}

/// Returns strict OpenAI function-calling tool definitions for the four built-in tools,
/// appending any extra (e.g., future MCP) tool definitions supplied by `ToolExecutor`.
#[must_use]
pub fn worker_tool_definitions(extra: &[ToolDefinition]) -> Vec<ToolDefinition> {
    let mut defs = vec![
        ToolDefinition {
            name: "read_file".to_owned(),
            description: "Reads a UTF-8 text file inside the sandboxed workspace.".to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative path of the file inside the workspace"
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "write_file".to_owned(),
            description:
                "Writes complete UTF-8 content to a file inside the sandboxed workspace, auto-creating missing parent directories."
                    .to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative path of the file inside the workspace"
                    },
                    "content": {
                        "type": "string",
                        "description": "Complete UTF-8 file contents to write"
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "list_dir".to_owned(),
            description: "Lists entries inside a workspace directory.".to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative directory path inside the workspace (use \".\" for workspace root)"
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "run_command".to_owned(),
            description:
                "Runs an allowlisted program directly inside the sandboxed workspace (no shell)."
                    .to_owned(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Allowlisted binary name (e.g., cargo, rustc, ls, cat, mkdir, git, sqlite3, npm, node)"
                    },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Argument list passed directly to the command"
                    }
                },
                "required": ["command", "args"],
                "additionalProperties": false
            }),
        },
    ];

    let builtins = ["read_file", "write_file", "list_dir", "run_command"];
    for tool in extra {
        if !builtins.contains(&tool.name.as_str()) {
            defs.push(tool.clone());
        }
    }

    defs
}

fn normalize_tool_call(call: &ToolCall) -> Result<(String, Value), (String, String, String)> {
    let tool_name = call.name.as_str();
    let args = &call.arguments;

    match tool_name {
        "read_file" => match args.get("path").and_then(Value::as_str).map(str::trim) {
            Some(path) if !path.is_empty() => Ok(("read_file".to_owned(), json!({ "path": path }))),
            _ => Err((
                "read_file".to_owned(),
                args.to_string(),
                "missing required parameter 'path' for tool 'read_file'".to_owned(),
            )),
        },
        "write_file" => {
            let path = args.get("path").and_then(Value::as_str).map(str::trim);
            let content = args.get("content").and_then(Value::as_str);
            match (path, content) {
                (Some(p), Some(c)) if !p.is_empty() => {
                    Ok(("write_file".to_owned(), json!({ "path": p, "content": c })))
                }
                (None, _) => Err((
                    "write_file".to_owned(),
                    args.to_string(),
                    "missing required parameter 'path' for tool 'write_file'".to_owned(),
                )),
                (Some(""), _) => Err((
                    "write_file".to_owned(),
                    args.to_string(),
                    "parameter 'path' must not be empty for tool 'write_file'".to_owned(),
                )),
                (Some(_), None) => Err((
                    "write_file".to_owned(),
                    args.to_string(),
                    "missing required parameter 'content' for tool 'write_file'".to_owned(),
                )),
                (Some(_), Some(_)) => Err((
                    "write_file".to_owned(),
                    args.to_string(),
                    "invalid parameters for tool 'write_file'".to_owned(),
                )),
            }
        }
        "list_dir" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or(".");
            Ok(("list_dir".to_owned(), json!({ "path": path })))
        }
        "run_command" => {
            let raw_cmd = args
                .get("command")
                .or_else(|| args.get("program"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let parsed_args: Vec<String> = args
                .get("args")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();

            if let Some(program) = raw_cmd {
                return Ok((
                    "run_command".to_owned(),
                    json!({ "program": program, "args": parsed_args }),
                ));
            }

            if let Some((first, rest)) = parsed_args.split_first() {
                let program = first.trim();
                if !program.is_empty() {
                    return Ok((
                        "run_command".to_owned(),
                        json!({ "program": program, "args": rest }),
                    ));
                }
            }

            Err((
                "run_command".to_owned(),
                args.to_string(),
                "missing required parameter 'command' for tool 'run_command'".to_owned(),
            ))
        }
        other => Ok((other.to_owned(), args.clone())),
    }
}

fn truncate_head(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}\n...[truncated]")
}

fn truncate_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let skip = total - max_chars;
    let kept: String = text.chars().skip(skip).collect();
    format!("...[truncated]\n{kept}")
}

fn prune_old_tool_messages(messages: &mut [LlmMessage], keep_recent: usize) {
    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(idx, msg)| (msg.role == LlmMessageRole::Tool).then_some(idx))
        .collect();

    if tool_indices.len() <= keep_recent {
        return;
    }

    let prune_count = tool_indices.len() - keep_recent;
    for idx in &tool_indices[..prune_count] {
        messages[*idx].text = PRUNED_TOOL_PLACEHOLDER.to_owned();
    }
}

async fn collect_workspace_snapshot(
    run_id: RunId,
    task_id: &sketch_domain::TaskId,
    tool_executor: &dyn ToolExecutor,
    available_tools: &[ToolDefinition],
    cancel: CancellationToken,
) -> Result<Option<String>, DomainError> {
    let has_list = available_tools.iter().any(|t| t.name == "list_dir");
    if !has_list {
        return Ok(None);
    }

    let list_req = ToolRequest {
        run_id,
        task_id: Some(task_id.clone()),
        tool_name: "list_dir".to_owned(),
        arguments: json!({ "path": "." }),
    };

    let listing = match tool_executor.execute(list_req, cancel.clone()).await {
        Ok(res) if res.success => res.output,
        Err(DomainError::Cancelled) => return Err(DomainError::Cancelled),
        _ => return Ok(None),
    };

    let mut sections = Vec::new();
    let trimmed_listing = listing.trim();
    if trimmed_listing.is_empty() {
        sections.push("Files (root): (empty)".to_owned());
    } else {
        sections.push(format!("Files (root):\n{trimmed_listing}"));
    }

    let has_read = available_tools.iter().any(|t| t.name == "read_file");
    if has_read {
        let entries: Vec<&str> = listing.lines().map(str::trim).collect();
        for manifest in KEY_MANIFEST_FILES {
            if !entries.contains(&manifest) {
                continue;
            }
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }
            let read_req = ToolRequest {
                run_id,
                task_id: Some(task_id.clone()),
                tool_name: "read_file".to_owned(),
                arguments: json!({ "path": manifest }),
            };
            match tool_executor.execute(read_req, cancel.clone()).await {
                Ok(res) if res.success => {
                    let preview = truncate_head(&res.output, MANIFEST_PREVIEW_MAX_CHARS);
                    sections.push(format!("--- {manifest} ---\n{preview}"));
                }
                Err(DomainError::Cancelled) => return Err(DomainError::Cancelled),
                _ => {}
            }
        }
    }

    Ok(Some(sections.join("\n\n")))
}

/// Outcome returned by a stateless `WorkerAgent` execution.
#[derive(Debug, Clone)]
pub struct WorkerOutcome {
    pub output: String,
    pub usage: TokenUsage,
    pub model: String,
}

/// Stateless, single-task executor using native OpenAI function calling (`tools` / `tool_calls`).
pub struct WorkerAgent {
    max_steps: usize,
    _max_schema_repairs: usize,
    role_key: Option<String>,
    role_system_prompt: Option<String>,
    allowed_tools: Option<Vec<String>>,
    model_override: Option<String>,
    dynamic_tools: Vec<DynamicToolSpec>,
    environment: Option<EnvironmentSpec>,
}

impl Default for WorkerAgent {
    fn default() -> Self {
        Self::new(
            max_worker_steps_from_env().unwrap_or(DEFAULT_MAX_WORKER_STEPS),
            2,
        )
    }
}

impl WorkerAgent {
    #[must_use]
    pub const fn new(max_steps: usize, max_schema_repairs: usize) -> Self {
        Self {
            max_steps,
            _max_schema_repairs: max_schema_repairs,
            role_key: None,
            role_system_prompt: None,
            allowed_tools: None,
            model_override: None,
            dynamic_tools: Vec::new(),
            environment: None,
        }
    }

    /// Attaches dynamically created tool specs so role targeting is enforced.
    #[must_use]
    pub fn with_dynamic_tools(mut self, tools: Vec<DynamicToolSpec>) -> Self {
        self.dynamic_tools = tools;
        self
    }

    /// Attaches the target `EnvironmentSpec` derived by the Business Analyst Agent.
    #[must_use]
    pub fn with_environment(mut self, env: Option<EnvironmentSpec>) -> Self {
        self.environment = env;
        self
    }

    /// Builds a `WorkerAgent` configured from an optional `WorkerProfile`,
    /// falling back to defaults when no matching profile is provided.
    #[must_use]
    pub fn from_profile(
        profile: Option<&WorkerProfile>,
        default_max_steps: usize,
        max_schema_repairs: usize,
    ) -> Self {
        let Some(p) = profile else {
            return Self::new(default_max_steps.max(1), max_schema_repairs);
        };

        let role_prompt = {
            let trimmed = p.system_prompt.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let allowed_tools = if p.allowed_tools.is_empty() {
            None
        } else {
            Some(p.allowed_tools.clone())
        };
        let model_override = p
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        Self {
            max_steps: p.max_steps.max(1),
            _max_schema_repairs: max_schema_repairs,
            role_key: Some(p.role_key.clone()),
            role_system_prompt: role_prompt,
            allowed_tools,
            model_override,
            dynamic_tools: Vec::new(),
            environment: None,
        }
    }

    fn is_tool_allowed(&self, name: &str) -> bool {
        if let Some(dyn_spec) = self.dynamic_tools.iter().find(|t| t.name == name) {
            if !dyn_spec.target_roles.is_empty() {
                let role = self.role_key.as_deref().unwrap_or("");
                return dyn_spec.target_roles.iter().any(|r| r == role);
            }
            return true;
        }
        match &self.allowed_tools {
            Some(list) => list.iter().any(|allowed| allowed == name),
            None => true,
        }
    }

    /// Executes a single `TaskNode` to completion, failure, or cancellation.
    #[instrument(skip(self, llm, tool_executor, task, feedback, cancel), fields(run_id = %run_id, task_id = %task.id))]
    pub async fn execute_task(
        &self,
        run_id: RunId,
        task: &TaskNode,
        feedback: Option<&str>,
        llm: &dyn LlmClient,
        tool_executor: &dyn ToolExecutor,
        cancel: CancellationToken,
    ) -> Result<WorkerOutcome, DomainError> {
        let extra_tools: Vec<ToolDefinition> = tool_executor
            .available_tools()
            .into_iter()
            .filter(|t| self.is_tool_allowed(&t.name))
            .collect();
        let tool_defs: Vec<ToolDefinition> = worker_tool_definitions(&extra_tools)
            .into_iter()
            .filter(|t| self.is_tool_allowed(&t.name))
            .collect();

        let system_prompt = match &self.role_system_prompt {
            Some(role_prompt) => format!("{SYSTEM_PROMPT}\n\n## Role Instructions\n{role_prompt}"),
            None => SYSTEM_PROMPT.to_owned(),
        };

        let mut task_prompt = format!(
            "TASK_ID: {}\nTITLE: {}\nDESCRIPTION: {}\nEXPECTED_OUTPUTS: {:?}",
            task.id, task.title, task.description, task.expected_outputs
        );
        if let Some(role) = &task.assigned_role {
            task_prompt.push_str(&format!("\nASSIGNED_ROLE: {role}"));
        }
        if let Some(env) = &self.environment {
            if !env.languages.is_empty()
                || !env.frameworks.is_empty()
                || !env.services.is_empty()
            {
                if let Ok(env_json) = serde_json::to_string(env) {
                    task_prompt.push_str(&format!("\nTARGET_ENVIRONMENT: {env_json}"));
                }
            }
        }
        if let Some(fb) = feedback {
            task_prompt.push_str(&format!("\nVERIFICATION_FEEDBACK: {fb}"));
        }
        if let Some(snapshot) = collect_workspace_snapshot(
            run_id,
            &task.id,
            tool_executor,
            &extra_tools,
            cancel.clone(),
        )
        .await?
        {
            task_prompt.push_str(&format!("\n\nWORKSPACE_SNAPSHOT:\n{snapshot}"));
        }

        let mut messages = vec![
            LlmMessage::system(system_prompt),
            LlmMessage::user(task_prompt),
        ];
        let mut total_usage = TokenUsage::default();
        let mut last_model = self.model_override.clone().unwrap_or_default();
        let mut last_failed_call: Option<(String, String)> = None;
        let mut consecutive_same_failures = 0usize;

        for step_idx in 0..self.max_steps {
            if cancel.is_cancelled() {
                return Err(DomainError::Cancelled);
            }

            prune_old_tool_messages(&mut messages, MAX_RECENT_TOOL_MESSAGES);
            let mut request = ToolChatRequest::new(messages.clone(), tool_defs.clone());
            request.model_override = self.model_override.clone();
            let response = llm.chat_with_tools(request, cancel.clone()).await?;
            total_usage.add(&response.usage);
            if !response.model.is_empty() {
                last_model = response.model;
            }

            if response.tool_calls.is_empty() {
                let summary = response
                    .content
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Completed task '{}'", task.id));
                debug!(step = step_idx, summary = %summary, "worker completed task");
                return Ok(WorkerOutcome {
                    output: summary,
                    usage: total_usage,
                    model: last_model,
                });
            }

            messages.push(LlmMessage::assistant_tool_calls(
                response.content,
                response.tool_calls.clone(),
            ));

            for call in response.tool_calls {
                if cancel.is_cancelled() {
                    return Err(DomainError::Cancelled);
                }

                let (tool_name, args_key, succeeded, output, error_msg) =
                    match normalize_tool_call(&call) {
                        Err((name, args_key, validation_err)) => {
                            debug!(
                                step = step_idx,
                                tool_call = ?call,
                                error = %validation_err,
                                "worker tool call failed local argument validation"
                            );
                            (name, args_key, false, String::new(), Some(validation_err))
                        }
                        Ok((name, arguments)) => {
                            let args_key = serde_json::to_string(&arguments)
                                .unwrap_or_else(|_| "{}".to_owned());
                            if !self.is_tool_allowed(&name) {
                                (
                                    name.clone(),
                                    args_key,
                                    false,
                                    String::new(),
                                    Some(format!(
                                        "tool '{name}' is not allowed for this worker role"
                                    )),
                                )
                            } else {
                                let tool_req = ToolRequest {
                                    run_id,
                                    task_id: Some(task.id.clone()),
                                    tool_name: name.clone(),
                                    arguments,
                                };

                                match tool_executor.execute(tool_req, cancel.clone()).await {
                                    Ok(res) if res.success => {
                                        (name, args_key, true, res.output, None)
                                    }
                                    Ok(res) => {
                                        let err_text = res
                                            .error
                                            .unwrap_or_else(|| "tool execution failed".to_owned());
                                        (name, args_key, false, res.output, Some(err_text))
                                    }
                                    Err(DomainError::Cancelled) => {
                                        return Err(DomainError::Cancelled);
                                    }
                                    Err(err) => (
                                        name,
                                        args_key,
                                        false,
                                        String::new(),
                                        Some(err.to_string()),
                                    ),
                                }
                            }
                        }
                    };

                if succeeded {
                    last_failed_call = None;
                    consecutive_same_failures = 0;
                    let formatted_output = match tool_name.as_str() {
                        "run_command" => truncate_tail(&output, RUN_COMMAND_MAX_CHARS),
                        "read_file" => truncate_head(&output, READ_FILE_MAX_CHARS),
                        _ => output,
                    };
                    let tool_content = json!({
                        "success": true,
                        "output": formatted_output
                    })
                    .to_string();
                    messages.push(LlmMessage::tool_result(&call.id, tool_content));
                } else {
                    let exact_error = error_msg.unwrap_or_else(|| "unknown tool error".to_owned());
                    let call_sig = (tool_name.clone(), args_key);
                    if last_failed_call.as_ref() == Some(&call_sig) {
                        consecutive_same_failures = consecutive_same_failures.saturating_add(1);
                    } else {
                        last_failed_call = Some(call_sig);
                        consecutive_same_failures = 1;
                    }

                    let (formatted_output, formatted_error) = match tool_name.as_str() {
                        "run_command" => (
                            truncate_tail(&output, RUN_COMMAND_MAX_CHARS),
                            truncate_tail(&exact_error, RUN_COMMAND_MAX_CHARS),
                        ),
                        "read_file" => (
                            truncate_head(&output, READ_FILE_MAX_CHARS),
                            exact_error.clone(),
                        ),
                        _ => (output, exact_error.clone()),
                    };

                    let tool_content = json!({
                        "success": false,
                        "output": formatted_output,
                        "error": formatted_error
                    })
                    .to_string();
                    messages.push(LlmMessage::tool_result(&call.id, tool_content));

                    if consecutive_same_failures >= MAX_CONSECUTIVE_IDENTICAL_FAILURES {
                        return Err(DomainError::ToolError {
                            tool: tool_name.clone(),
                            message: format!(
                                "aborted after {consecutive_same_failures} consecutive identical failures of '{tool_name}': {exact_error}"
                            ),
                        });
                    }
                }
            }
        }

        Err(DomainError::ToolError {
            tool: "worker".to_owned(),
            message: format!(
                "task '{}' exceeded maximum worker steps ({})",
                task.id, self.max_steps
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use sketch_domain::{TaskId, ToolResult};
    use sketch_ports::{LlmMessageRole, LlmRequest, LlmResponse, ToolChatResponse};

    use super::*;

    struct ScriptedLlm {
        responses: Mutex<VecDeque<ToolChatResponse>>,
        seen_requests: Mutex<Vec<ToolChatRequest>>,
    }

    impl ScriptedLlm {
        fn new(responses: Vec<ToolChatResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                seen_requests: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> usize {
            self.seen_requests.lock().map(|v| v.len()).unwrap_or(0)
        }
    }

    #[async_trait]
    impl LlmClient for ScriptedLlm {
        async fn complete(
            &self,
            _request: LlmRequest,
            _cancel: CancellationToken,
        ) -> Result<LlmResponse, DomainError> {
            Err(DomainError::LlmError {
                message: "unexpected complete() call in worker test".to_owned(),
                retryable: false,
            })
        }

        async fn chat_with_tools(
            &self,
            request: ToolChatRequest,
            _cancel: CancellationToken,
        ) -> Result<ToolChatResponse, DomainError> {
            if let Ok(mut seen) = self.seen_requests.lock() {
                seen.push(request);
            }
            self.responses
                .lock()
                .ok()
                .and_then(|mut q| q.pop_front())
                .ok_or_else(|| DomainError::LlmError {
                    message: "scripted LLM ran out of responses".to_owned(),
                    retryable: false,
                })
        }
    }

    struct ScriptedToolExecutor {
        outcomes: Mutex<VecDeque<Result<ToolResult, DomainError>>>,
        recorded_requests: Mutex<Vec<ToolRequest>>,
    }

    impl ScriptedToolExecutor {
        fn new(outcomes: Vec<Result<ToolResult, DomainError>>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into()),
                recorded_requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<ToolRequest> {
            self.recorded_requests
                .lock()
                .map(|v| v.clone())
                .unwrap_or_default()
        }
    }

    #[async_trait]
    impl ToolExecutor for ScriptedToolExecutor {
        fn available_tools(&self) -> Vec<ToolDefinition> {
            vec![]
        }

        async fn execute(
            &self,
            request: ToolRequest,
            _cancel: CancellationToken,
        ) -> Result<ToolResult, DomainError> {
            if let Ok(mut recorded) = self.recorded_requests.lock() {
                recorded.push(request);
            }
            self.outcomes
                .lock()
                .ok()
                .and_then(|mut q| q.pop_front())
                .ok_or_else(|| DomainError::ToolError {
                    tool: "scripted".to_owned(),
                    message: "scripted tool executor ran out of outcomes".to_owned(),
                })?
        }
    }

    fn sample_task() -> TaskNode {
        TaskNode {
            id: TaskId::new("t-1"),
            title: "Test task".to_owned(),
            description: "Run native function calls".to_owned(),
            dependencies: vec![],
            expected_outputs: vec!["out.txt".to_owned()],
            assigned_role: None,
        }
    }

    fn tool_resp(tool_calls: Vec<ToolCall>) -> ToolChatResponse {
        ToolChatResponse {
            content: None,
            tool_calls,
            usage: TokenUsage::new(10, 5),
            model: "scripted".to_owned(),
        }
    }

    fn text_resp(text: &str) -> ToolChatResponse {
        ToolChatResponse {
            content: Some(text.to_owned()),
            tool_calls: Vec::new(),
            usage: TokenUsage::new(10, 5),
            model: "scripted".to_owned(),
        }
    }

    #[test]
    fn worker_tool_definitions_have_strict_required_parameters() {
        let defs = worker_tool_definitions(&[]);
        assert_eq!(defs.len(), 4);

        let required_of = |name: &str| -> Option<Vec<String>> {
            defs.iter()
                .find(|d| d.name == name)
                .and_then(|d| d.parameters_schema.get("required"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
        };

        assert_eq!(
            required_of("write_file"),
            Some(vec!["path".to_owned(), "content".to_owned()])
        );
        assert_eq!(required_of("read_file"), Some(vec!["path".to_owned()]));
        assert_eq!(required_of("list_dir"), Some(vec!["path".to_owned()]));
        assert_eq!(
            required_of("run_command"),
            Some(vec!["command".to_owned(), "args".to_owned()])
        );
    }

    #[tokio::test]
    async fn native_tool_calls_correlate_tool_results_and_complete_with_text(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let llm = ScriptedLlm::new(vec![
            tool_resp(vec![
                ToolCall {
                    id: "call_w1".to_owned(),
                    name: "write_file".to_owned(),
                    arguments: json!({ "path": "src/main.rs", "content": "fn main() {}\n" }),
                },
                ToolCall {
                    id: "call_r1".to_owned(),
                    name: "run_command".to_owned(),
                    arguments: json!({ "command": "cargo", "args": ["check"] }),
                },
            ]),
            text_resp("Wrote src/main.rs and cargo check succeeded."),
        ]);
        let tools = ScriptedToolExecutor::new(vec![
            Ok(ToolResult {
                tool_name: "write_file".to_owned(),
                success: true,
                output: "wrote 13 bytes".to_owned(),
                error: None,
                duration_ms: 1,
            }),
            Ok(ToolResult {
                tool_name: "run_command".to_owned(),
                success: true,
                output: "ok".to_owned(),
                error: None,
                duration_ms: 2,
            }),
        ]);

        let agent = WorkerAgent::new(5, 0);
        let outcome = agent
            .execute_task(
                RunId::new(),
                &sample_task(),
                None,
                &llm,
                &tools,
                CancellationToken::new(),
            )
            .await?;

        assert_eq!(outcome.output, "Wrote src/main.rs and cargo check succeeded.");
        let recorded = tools.requests();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].tool_name, "write_file");
        assert_eq!(
            recorded[0].arguments,
            json!({ "path": "src/main.rs", "content": "fn main() {}\n" })
        );
        assert_eq!(recorded[1].tool_name, "run_command");
        assert_eq!(
            recorded[1].arguments,
            json!({ "program": "cargo", "args": ["check"] })
        );

        let guard = llm.seen_requests.lock().ok();
        let Some(reqs) = guard else {
            return Err("mutex poisoned".into());
        };
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].tools.len(), 4);

        let second_msgs = &reqs[1].messages;
        assert!(second_msgs
            .iter()
            .any(|m| m.role == LlmMessageRole::Assistant && m.tool_calls.len() == 2));
        let tool_msgs: Vec<&LlmMessage> = second_msgs
            .iter()
            .filter(|m| m.role == LlmMessageRole::Tool)
            .collect();
        assert_eq!(tool_msgs.len(), 2);
        assert_eq!(tool_msgs[0].tool_call_id.as_deref(), Some("call_w1"));
        assert_eq!(tool_msgs[1].tool_call_id.as_deref(), Some("call_r1"));
        Ok(())
    }

    #[tokio::test]
    async fn run_command_falls_back_to_first_arg_and_recovers_from_tool_error(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let llm = ScriptedLlm::new(vec![
            tool_resp(vec![ToolCall {
                id: "call_bad".to_owned(),
                name: "run_command".to_owned(),
                arguments: json!({ "command": "rm", "args": ["-rf", "x"] }),
            }]),
            tool_resp(vec![ToolCall {
                id: "call_fb".to_owned(),
                name: "run_command".to_owned(),
                arguments: json!({ "command": "", "args": ["cargo", "check"] }),
            }]),
            text_resp("Recovered via fallback"),
        ]);
        let tools = ScriptedToolExecutor::new(vec![
            Err(DomainError::SandboxViolation {
                reason: "command 'rm' is not in the sandbox allowlist".to_owned(),
            }),
            Ok(ToolResult {
                tool_name: "run_command".to_owned(),
                success: true,
                output: "ok".to_owned(),
                error: None,
                duration_ms: 1,
            }),
        ]);

        let agent = WorkerAgent::new(5, 0);
        let outcome = agent
            .execute_task(
                RunId::new(),
                &sample_task(),
                None,
                &llm,
                &tools,
                CancellationToken::new(),
            )
            .await?;

        assert_eq!(outcome.output, "Recovered via fallback");
        let recorded = tools.requests();
        assert_eq!(recorded.len(), 2);
        assert_eq!(
            recorded[1].arguments,
            json!({ "program": "cargo", "args": ["check"] })
        );

        let saw_error_msg = llm.seen_requests.lock().ok().is_some_and(|reqs| {
            reqs.iter().flat_map(|r| r.messages.iter()).any(|m| {
                m.role == LlmMessageRole::Tool
                    && m.tool_call_id.as_deref() == Some("call_bad")
                    && m.text
                        .contains("command 'rm' is not in the sandbox allowlist")
            })
        });
        assert!(saw_error_msg);
        Ok(())
    }

    #[tokio::test]
    async fn aborts_early_after_three_consecutive_identical_failures() {
        let failing_call = ToolCall {
            id: "call_fail".to_owned(),
            name: "run_command".to_owned(),
            arguments: json!({ "command": "cargo", "args": ["check"] }),
        };
        let llm = ScriptedLlm::new(vec![
            tool_resp(vec![failing_call.clone()]),
            tool_resp(vec![failing_call.clone()]),
            tool_resp(vec![failing_call.clone()]),
            tool_resp(vec![failing_call]),
        ]);
        let fail_res = || {
            Ok(ToolResult {
                tool_name: "run_command".to_owned(),
                success: false,
                output: String::new(),
                error: Some("compile error: missing semicolon".to_owned()),
                duration_ms: 5,
            })
        };
        let tools = ScriptedToolExecutor::new(vec![fail_res(), fail_res(), fail_res(), fail_res()]);

        let agent = WorkerAgent::new(25, 0);
        let err = agent
            .execute_task(
                RunId::new(),
                &sample_task(),
                None,
                &llm,
                &tools,
                CancellationToken::new(),
            )
            .await;

        assert!(matches!(
            err,
            Err(DomainError::ToolError { ref tool, ref message })
                if tool == "run_command"
                    && message.contains("3 consecutive identical failures")
                    && message.contains("missing semicolon")
        ));
        assert_eq!(llm.calls(), 3);
    }

    #[tokio::test]
    async fn prunes_older_tool_messages_and_keeps_last_three_intact(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut responses = Vec::new();
        let mut outcomes = Vec::new();
        for idx in 1..=5 {
            responses.push(tool_resp(vec![ToolCall {
                id: format!("call_{idx}"),
                name: "write_file".to_owned(),
                arguments: json!({
                    "path": format!("file_{idx}.txt"),
                    "content": format!("body {idx}")
                }),
            }]));
            outcomes.push(Ok(ToolResult {
                tool_name: "write_file".to_owned(),
                success: true,
                output: format!("result_payload_{idx}"),
                error: None,
                duration_ms: 1,
            }));
        }
        responses.push(text_resp("All 5 files written."));

        let llm = ScriptedLlm::new(responses);
        let tools = ScriptedToolExecutor::new(outcomes);
        let agent = WorkerAgent::new(10, 0);

        let outcome = agent
            .execute_task(
                RunId::new(),
                &sample_task(),
                None,
                &llm,
                &tools,
                CancellationToken::new(),
            )
            .await?;
        assert_eq!(outcome.output, "All 5 files written.");

        let guard = llm.seen_requests.lock().ok();
        let Some(reqs) = guard else {
            return Err("mutex poisoned".into());
        };
        let Some(last_req) = reqs.last() else {
            return Err("expected at least one request".into());
        };
        let tool_msgs: Vec<&LlmMessage> = last_req
            .messages
            .iter()
            .filter(|m| m.role == LlmMessageRole::Tool)
            .collect();
        assert_eq!(tool_msgs.len(), 5);
        for (i, msg) in tool_msgs.iter().enumerate() {
            assert_eq!(msg.tool_call_id.as_deref(), Some(format!("call_{}", i + 1).as_str()));
            if i < 2 {
                assert_eq!(msg.text, PRUNED_TOOL_PLACEHOLDER);
            } else {
                assert!(msg.text.contains(&format!("result_payload_{}", i + 1)));
            }
        }
        Ok(())
    }

    #[test]
    fn truncates_run_command_tail_and_read_file_head() {
        let cmd_out = format!("{}TAIL_ERROR_LINE", "a".repeat(2_500));
        let truncated_cmd = truncate_tail(&cmd_out, RUN_COMMAND_MAX_CHARS);
        assert!(truncated_cmd.starts_with("...[truncated]\n"));
        assert!(truncated_cmd.ends_with("TAIL_ERROR_LINE"));

        let file_out = format!("HEAD_START_LINE{}", "b".repeat(4_500));
        let truncated_file = truncate_head(&file_out, READ_FILE_MAX_CHARS);
        assert!(truncated_file.starts_with("HEAD_START_LINE"));
        assert!(truncated_file.ends_with("\n...[truncated]"));
    }

    struct SnapshotToolExecutor {
        recorded: Mutex<Vec<ToolRequest>>,
    }

    #[async_trait]
    impl ToolExecutor for SnapshotToolExecutor {
        fn available_tools(&self) -> Vec<ToolDefinition> {
            worker_tool_definitions(&[])
        }

        async fn execute(
            &self,
            request: ToolRequest,
            _cancel: CancellationToken,
        ) -> Result<ToolResult, DomainError> {
            if let Ok(mut guard) = self.recorded.lock() {
                guard.push(request.clone());
            }
            let output = match request.tool_name.as_str() {
                "list_dir" => "Cargo.toml\nsrc/\n".to_owned(),
                "read_file" => "[package]\nname = \"demo\"\n".to_owned(),
                _ => "ok".to_owned(),
            };
            Ok(ToolResult {
                tool_name: request.tool_name,
                success: true,
                output,
                error: None,
                duration_ms: 1,
            })
        }
    }

    #[tokio::test]
    async fn injects_workspace_snapshot_when_list_and_read_tools_available(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let llm = ScriptedLlm::new(vec![text_resp("Snapshot inspected.")]);
        let tools = SnapshotToolExecutor {
            recorded: Mutex::new(Vec::new()),
        };

        let agent = WorkerAgent::new(3, 0);
        let outcome = agent
            .execute_task(
                RunId::new(),
                &sample_task(),
                None,
                &llm,
                &tools,
                CancellationToken::new(),
            )
            .await?;
        assert_eq!(outcome.output, "Snapshot inspected.");

        let user_prompt = llm
            .seen_requests
            .lock()
            .ok()
            .and_then(|reqs| reqs.first().and_then(|r| r.messages.get(1).map(|m| m.text.clone())))
            .unwrap_or_default();
        assert!(user_prompt.contains("WORKSPACE_SNAPSHOT:"));
        assert!(user_prompt.contains("Cargo.toml"));
        assert!(user_prompt.contains("name = \"demo\""));
        Ok(())
    }

    #[tokio::test]
    async fn from_profile_applies_prompt_tools_model_and_max_steps(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let now = chrono::Utc::now();
        let profile = WorkerProfile {
            id: uuid::Uuid::now_v7(),
            name: "Read Only Reviewer".to_owned(),
            role_key: "reviewer".to_owned(),
            description: "Inspects files only".to_owned(),
            system_prompt: "Never modify files; only inspect.".to_owned(),
            model_override: Some("custom-model-v1".to_owned()),
            allowed_tools: vec!["read_file".to_owned()],
            max_steps: 4,
            is_dynamic: false,
            created_at: now,
            updated_at: now,
        };

        let llm = ScriptedLlm::new(vec![
            tool_resp(vec![ToolCall {
                id: "call_denied".to_owned(),
                name: "write_file".to_owned(),
                arguments: json!({ "path": "hack.txt", "content": "nope" }),
            }]),
            text_resp("Reviewed cleanly."),
        ]);
        let tools = ScriptedToolExecutor::new(vec![]);
        let mut task = sample_task();
        task.assigned_role = Some("reviewer".to_owned());

        let agent = WorkerAgent::from_profile(Some(&profile), 25, 0);
        let outcome = agent
            .execute_task(
                RunId::new(),
                &task,
                None,
                &llm,
                &tools,
                CancellationToken::new(),
            )
            .await?;

        assert_eq!(outcome.output, "Reviewed cleanly.");
        assert!(tools.requests().is_empty());

        let guard = llm.seen_requests.lock().ok();
        let Some(reqs) = guard else {
            return Err("mutex poisoned".into());
        };
        assert_eq!(reqs[0].model_override.as_deref(), Some("custom-model-v1"));
        assert_eq!(reqs[0].tools.len(), 1);
        assert_eq!(reqs[0].tools[0].name, "read_file");
        assert!(reqs[0].messages[0]
            .text
            .contains("Never modify files; only inspect."));
        assert!(reqs[1].messages.iter().any(|m| {
            m.role == LlmMessageRole::Tool
                && m.text.contains("not allowed for this worker role")
        }));
        Ok(())
    }
}
