use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use chrono::Utc;
use sketch_domain::{DomainError, DynamicToolSpec, ToolAuditEntry, ToolRequest, ToolResult};
use sketch_ports::{EventSink, StateStore, ToolDefinition, ToolExecutor, WorkflowEvent};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, instrument, warn};
use uuid::Uuid;

use crate::registry::ToolRegistry;

struct ToolEnvelope {
    request: ToolRequest,
    reply: oneshot::Sender<Result<ToolResult, DomainError>>,
    cancel: CancellationToken,
}

/// Clonable client handle for communicating with `ToolManagementAgent` over a bounded `mpsc` channel.
#[derive(Clone)]
pub struct ToolManagerHandle {
    tx: mpsc::Sender<ToolEnvelope>,
    registry: Arc<ToolRegistry>,
}

#[async_trait]
impl ToolExecutor for ToolManagerHandle {
    fn available_tools(&self) -> Vec<ToolDefinition> {
        self.registry.definitions()
    }

    fn register_dynamic_tool(&self, spec: DynamicToolSpec) -> Result<(), DomainError> {
        self.registry.register_dynamic_tool(spec)
    }

    async fn execute(
        &self,
        request: ToolRequest,
        cancel: CancellationToken,
    ) -> Result<ToolResult, DomainError> {
        if cancel.is_cancelled() {
            return Err(DomainError::Cancelled);
        }

        let (reply_tx, reply_rx) = oneshot::channel();
        let envelope = ToolEnvelope {
            request,
            reply: reply_tx,
            cancel: cancel.clone(),
        };

        tokio::select! {
            () = cancel.cancelled() => return Err(DomainError::Cancelled),
            res = self.tx.send(envelope) => {
                if res.is_err() {
                    return Err(DomainError::ToolError {
                        tool: "tool_manager".to_owned(),
                        message: "ToolManagementAgent channel closed".to_owned(),
                    });
                }
            }
        }

        tokio::select! {
            () = cancel.cancelled() => Err(DomainError::Cancelled),
            res = reply_rx => res.map_err(|_| DomainError::ToolError {
                tool: "tool_manager".to_owned(),
                message: "ToolManagementAgent dropped reply channel".to_owned(),
            })?,
        }
    }
}

/// Centralized security, backpressure, concurrency, and audit actor for all tool invocations.
pub struct ToolManagementAgent {
    rx: mpsc::Receiver<ToolEnvelope>,
    registry: Arc<ToolRegistry>,
    store: Arc<dyn StateStore>,
    sink: Arc<dyn EventSink>,
    concurrency: Arc<Semaphore>,
    shutdown: CancellationToken,
}

impl ToolManagementAgent {
    /// Spawns the `ToolManagementAgent` actor backed by a bounded `mpsc` channel.
    #[must_use]
    pub fn spawn(
        registry: Arc<ToolRegistry>,
        store: Arc<dyn StateStore>,
        sink: Arc<dyn EventSink>,
        channel_capacity: usize,
        max_concurrent_tools: usize,
        shutdown: CancellationToken,
    ) -> (ToolManagerHandle, JoinHandle<()>) {
        let cap = channel_capacity.max(1);
        let max_conc = max_concurrent_tools.max(1);
        let (tx, rx) = mpsc::channel(cap);

        let actor = Self {
            rx,
            registry: Arc::clone(&registry),
            store,
            sink,
            concurrency: Arc::new(Semaphore::new(max_conc)),
            shutdown,
        };

        let join_handle = tokio::spawn(actor.run());
        let handle = ToolManagerHandle { tx, registry };
        (handle, join_handle)
    }

    async fn run(mut self) {
        debug!("ToolManagementAgent actor started");
        let mut inflight = tokio::task::JoinSet::new();

        loop {
            tokio::select! {
                () = self.shutdown.cancelled() => {
                    debug!("ToolManagementAgent received shutdown signal");
                    break;
                }
                maybe_env = self.rx.recv() => {
                    let Some(env) = maybe_env else {
                        debug!("ToolManagementAgent channel closed; draining in-flight calls");
                        break;
                    };

                    let permit = tokio::select! {
                        () = self.shutdown.cancelled() => {
                            let _ = env.reply.send(Err(DomainError::Cancelled));
                            break;
                        }
                        res = Arc::clone(&self.concurrency).acquire_owned() => match res {
                            Ok(p) => p,
                            Err(_) => break,
                        },
                    };

                    let registry = Arc::clone(&self.registry);
                    let store = Arc::clone(&self.store);
                    let sink = Arc::clone(&self.sink);
                    let shutdown = self.shutdown.clone();

                    inflight.spawn(async move {
                        let _permit = permit;
                        let combined_cancel = shutdown.child_token();
                        let req_cancel = env.cancel.clone();
                        let cancel_monitor = tokio::spawn({
                            let combined = combined_cancel.clone();
                            async move {
                                tokio::select! {
                                    () = req_cancel.cancelled() => combined.cancel(),
                                    () = combined.cancelled() => {}
                                }
                            }
                        });

                        let result =
                            dispatch_and_audit(registry, store, sink, env.request, combined_cancel.clone())
                                .await;
                        combined_cancel.cancel();
                        let _ = cancel_monitor.await;
                        let _ = env.reply.send(result);
                    });
                }
                Some(_done) = inflight.join_next(), if !inflight.is_empty() => {}
            }
        }

        while inflight.join_next().await.is_some() {}
        debug!("ToolManagementAgent actor stopped");
    }
}

#[instrument(
    skip(registry, store, sink, request, cancel),
    fields(
        run_id = %request.run_id,
        task_id = %request.task_id.as_ref().map_or("-", |t| t.as_str()),
        tool_name = %request.tool_name
    )
)]
async fn dispatch_and_audit(
    registry: Arc<ToolRegistry>,
    store: Arc<dyn StateStore>,
    sink: Arc<dyn EventSink>,
    request: ToolRequest,
    cancel: CancellationToken,
) -> Result<ToolResult, DomainError> {
    let started = Instant::now();
    let args_json =
        serde_json::to_string(&request.arguments).unwrap_or_else(|_| "{}".to_owned());

    let outcome = match registry.get(&request.tool_name) {
        Some(tool) => tool.execute(request.arguments, cancel).await,
        None => Err(DomainError::ToolError {
            tool: request.tool_name.clone(),
            message: format!("unknown tool '{}'", request.tool_name),
        }),
    };

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let (success, output, error_text, return_val) = match outcome {
        Ok(out) => {
            let res = ToolResult {
                tool_name: request.tool_name.clone(),
                success: true,
                output: out.clone(),
                error: None,
                duration_ms,
            };
            (true, out, None, Ok(res))
        }
        Err(DomainError::Cancelled) => {
            let err_msg = "cancelled".to_owned();
            (false, String::new(), Some(err_msg), Err(DomainError::Cancelled))
        }
        Err(err @ DomainError::SandboxViolation { .. }) => {
            let err_msg = err.to_string();
            warn!(error = %err_msg, "sandbox violation blocked by ToolManagementAgent");
            (false, String::new(), Some(err_msg), Err(err))
        }
        Err(err) => {
            let err_msg = err.to_string();
            let res = ToolResult {
                tool_name: request.tool_name.clone(),
                success: false,
                output: String::new(),
                error: Some(err_msg.clone()),
                duration_ms,
            };
            (false, String::new(), Some(err_msg), Ok(res))
        }
    };

    let preview: String = output.chars().take(256).collect();
    let event_error = error_text.clone();
    let audit = ToolAuditEntry {
        id: Uuid::now_v7().to_string(),
        run_id: request.run_id,
        task_id: request.task_id.clone(),
        tool_name: request.tool_name.clone(),
        arguments_json: args_json,
        success,
        output_preview: preview,
        error: error_text,
        duration_ms,
        timestamp: Utc::now(),
    };

    if let Err(err) = store.record_tool_audit(&audit).await {
        warn!(error = %err, "failed to persist tool audit entry");
    }

    sink.emit(WorkflowEvent::ToolInvoked {
        run_id: request.run_id,
        task_id: request.task_id,
        tool_name: request.tool_name,
        success,
        duration_ms,
        error: event_error,
    })
    .await;

    return_val
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use sketch_domain::{BudgetConfig, RunId, RunState};
    use sketch_ports::NoopEventSink;
    use sketch_storage::InMemoryStateStore;
    use tempfile::TempDir;

    use super::*;
    use crate::sandbox::{SandboxConfig, SandboxGuard};

    async fn setup_actor(
        config: SandboxConfig,
    ) -> Result<(RunId, Arc<InMemoryStateStore>, ToolManagerHandle, CancellationToken), DomainError>
    {
        let sandbox = Arc::new(SandboxGuard::new(config)?);
        let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
        let store = Arc::new(InMemoryStateStore::new());
        let run_id = RunId::new();
        store
            .save_run(&RunState::new(
                run_id,
                "s.png".to_owned(),
                "image/png".to_owned(),
                "AAAA".to_owned(),
                ".".to_owned(),
                BudgetConfig::default(),
            ))
            .await?;

        let shutdown = CancellationToken::new();
        let (handle, _jh) = ToolManagementAgent::spawn(
            registry,
            store.clone(),
            Arc::new(NoopEventSink),
            16,
            4,
            shutdown.clone(),
        );
        Ok((run_id, store, handle, shutdown))
    }

    #[tokio::test]
    async fn rejects_path_traversal_and_disallowed_commands_with_audit() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let config = SandboxConfig::new(dir.path().to_path_buf());
        let (run_id, store, handle, shutdown) = setup_actor(config).await?;

        let traversal_write = handle
            .execute(
                ToolRequest {
                    run_id,
                    task_id: None,
                    tool_name: "write_file".to_owned(),
                    arguments: json!({ "path": "../escape.txt", "content": "boom" }),
                },
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(traversal_write, Err(DomainError::SandboxViolation { .. })));

        let traversal_read = handle
            .execute(
                ToolRequest {
                    run_id,
                    task_id: None,
                    tool_name: "read_file".to_owned(),
                    arguments: json!({ "path": "/etc/passwd" }),
                },
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(traversal_read, Err(DomainError::SandboxViolation { .. })));

        let shell_attempt = handle
            .execute(
                ToolRequest {
                    run_id,
                    task_id: None,
                    tool_name: "run_command".to_owned(),
                    arguments: json!({ "program": "sh", "args": ["-c", "echo hi"] }),
                },
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(shell_attempt, Err(DomainError::SandboxViolation { .. })));

        let audits = store.load_tool_audits(run_id).await?;
        assert_eq!(audits.len(), 3);
        assert!(audits.iter().all(|a| !a.success));

        shutdown.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn enforces_command_timeout_and_output_truncation() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new()?;
        let config = SandboxConfig::new(dir.path().to_path_buf())
            .with_allowed_command("sleep")
            .with_command_timeout(Duration::from_millis(120))
            .with_max_output_bytes(32);
        let (run_id, store, handle, shutdown) = setup_actor(config).await?;

        let timeout_res = handle
            .execute(
                ToolRequest {
                    run_id,
                    task_id: None,
                    tool_name: "run_command".to_owned(),
                    arguments: json!({ "program": "sleep", "args": ["5"] }),
                },
                CancellationToken::new(),
            )
            .await?;
        assert!(!timeout_res.success);
        assert!(timeout_res
            .error
            .as_deref()
            .is_some_and(|m| m.contains("timed out")));

        let echo_res = handle
            .execute(
                ToolRequest {
                    run_id,
                    task_id: None,
                    tool_name: "run_command".to_owned(),
                    arguments: json!({
                        "program": "echo",
                        "args": ["abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"]
                    }),
                },
                CancellationToken::new(),
            )
            .await?;
        assert!(echo_res.success);
        assert!(echo_res.output.contains("output truncated"));

        let audits = store.load_tool_audits(run_id).await?;
        assert_eq!(audits.len(), 2);

        shutdown.cancel();
        Ok(())
    }
}
