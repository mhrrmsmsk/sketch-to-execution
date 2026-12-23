use async_trait::async_trait;
use sketch_ports::{EventSink, WorkflowEvent};

/// Terminal progress sink emitting concise structured status lines.
#[derive(Debug, Default, Clone, Copy)]
pub struct TerminalEventSink;

fn format_short_error(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

#[async_trait]
impl EventSink for TerminalEventSink {
    async fn emit(&self, event: WorkflowEvent) {
        match event {
            WorkflowEvent::RunStarted {
                run_id,
                workspace_dir,
            } => {
                println!("[run {run_id}] started (workspace: {workspace_dir})");
            }
            WorkflowEvent::RunResumed { run_id, stage } => {
                println!("[run {run_id}] resumed at stage '{stage}'");
            }
            WorkflowEvent::StageChanged { run_id, from, to } => {
                println!("[run {run_id}] stage: {from} -> {to}");
            }
            WorkflowEvent::TaskStarted {
                run_id,
                task_id,
                attempt,
            } => {
                println!("[run {run_id}] task '{task_id}' started (attempt {attempt})");
            }
            WorkflowEvent::TaskCompleted {
                run_id,
                task_id,
                attempt,
            } => {
                println!("[run {run_id}] task '{task_id}' completed (attempt {attempt})");
            }
            WorkflowEvent::TaskFailed {
                run_id,
                task_id,
                error,
            } => {
                eprintln!("[run {run_id}] task '{task_id}' failed: {error}");
            }
            WorkflowEvent::ToolInvoked {
                run_id,
                task_id,
                tool_name,
                success,
                duration_ms,
                error,
            } => {
                let scope = task_id.as_ref().map_or("system", |t| t.as_str());
                if success {
                    println!(
                        "[run {run_id}] tool '{tool_name}' ({scope}) -> ok ({duration_ms}ms)"
                    );
                } else if let Some(err) = error.as_deref() {
                    let short_err = format_short_error(err, 160);
                    println!(
                        "[run {run_id}] tool '{tool_name}' ({scope}) -> err ({duration_ms}ms): {short_err}"
                    );
                } else {
                    println!(
                        "[run {run_id}] tool '{tool_name}' ({scope}) -> err ({duration_ms}ms)"
                    );
                }
            }
            WorkflowEvent::VerificationFinished {
                run_id,
                passed,
                retry_count,
                feedback,
            } => {
                let verdict = if passed { "PASSED" } else { "FAILED" };
                println!(
                    "[run {run_id}] verification {verdict} (retry={retry_count}): {feedback}"
                );
            }
            WorkflowEvent::BudgetUpdated {
                run_id,
                usage,
                max_tokens,
            } => {
                println!(
                    "[run {run_id}] tokens: {}/{} (prompt={}, completion={})",
                    usage.total_tokens, max_tokens, usage.prompt_tokens, usage.completion_tokens
                );
            }
            WorkflowEvent::AgentMessageSent { message } => {
                println!(
                    "[run {}] msg {} -> {} [{}]: {}",
                    message.run_id,
                    message.from_agent,
                    message.to_agent,
                    message.topic,
                    message.summary
                );
            }
            WorkflowEvent::AgentSpawned {
                run_id,
                name,
                role_key,
                is_dynamic,
                ..
            } => {
                let kind = if is_dynamic { "dynamic" } else { "configured" };
                println!("[run {run_id}] agent spawned ({kind}): {name} [{role_key}]");
            }
            WorkflowEvent::ToolCreated {
                run_id,
                tool_name,
                command,
                ..
            } => {
                println!("[run {run_id}] tool created: {tool_name} ({command})");
            }
            WorkflowEvent::UsageRecorded { record } => {
                println!(
                    "[run {}] usage {}: {} tok (${:.6}, model={})",
                    record.run_id,
                    record.agent_name,
                    record.total_tokens,
                    record.cost_usd,
                    record.model
                );
            }
            WorkflowEvent::RunFinished {
                run_id,
                stage,
                message,
            } => {
                if let Some(msg) = message {
                    println!("[run {run_id}] finished with stage '{stage}': {msg}");
                } else {
                    println!("[run {run_id}] finished with stage '{stage}'");
                }
            }
        }
    }
}
