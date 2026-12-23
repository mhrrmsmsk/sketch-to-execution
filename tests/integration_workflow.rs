use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use sketch_domain::{
    BudgetConfig, DomainError, ExecutionPlan, RunId, RunStage, RunState, TaskId, TaskNode,
    TaskStatus, ToolRequest,
};
use sketch_engine::WorkflowEngine;
use sketch_llm::{MockLlmClient, ResilientLlmClient, RetryPolicy};
use sketch_ports::{EventSink, NoopEventSink, StateStore, ToolExecutor, WorkflowEvent};
use sketch_storage::{InMemoryStateStore, SqliteStateStore};
use sketch_tools::{SandboxConfig, SandboxGuard, ToolManagementAgent, ToolRegistry};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// Minimal valid 1x1 PNG image bytes.
const MINIMAL_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
    0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
    0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
    0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn write_test_png(dir: &TempDir) -> Result<PathBuf, std::io::Error> {
    let path = dir.path().join("sketch.png");
    std::fs::write(&path, MINIMAL_PNG)?;
    Ok(path)
}

fn task_node(id: &str, deps: &[&str]) -> TaskNode {
    TaskNode {
        id: TaskId::new(id),
        title: format!("Task {id}"),
        description: format!("Produce artifact for {id}"),
        dependencies: deps.iter().map(|d| TaskId::new(*d)).collect(),
        expected_outputs: vec![format!("{id}.txt")],
        assigned_role: None,
    }
}

struct CancelAfterTaskSink {
    target_task: TaskId,
    cancel: CancellationToken,
}

#[async_trait]
impl EventSink for CancelAfterTaskSink {
    async fn emit(&self, event: WorkflowEvent) {
        if let WorkflowEvent::TaskCompleted { task_id, .. } = event {
            if task_id == self.target_task {
                self.cancel.cancel();
            }
        }
    }
}

#[tokio::test]
async fn dag_cycle_rejected_before_execution() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let image_path = write_test_png(&tmp)?;
    let workspace_dir = tmp.path().join("workspace");

    let cyclic_plan = ExecutionPlan {
        summary: "cyclic test plan".to_owned(),
        tasks: vec![
            task_node("a", &["c"]),
            task_node("b", &["a"]),
            task_node("c", &["b"]),
        ],
    };

    let mock_llm = MockLlmClient::new().with_custom_plan(cyclic_plan);
    let store = Arc::new(InMemoryStateStore::new());
    let sink: Arc<dyn EventSink> = Arc::new(NoopEventSink);
    let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let tool_shutdown = CancellationToken::new();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        store.clone(),
        sink.clone(),
        16,
        4,
        tool_shutdown.clone(),
    );

    let engine = WorkflowEngine::new(
        Arc::new(mock_llm),
        Arc::new(tool_handle),
        store.clone(),
        sink,
    );

    let result = engine
        .start_run(
            &image_path,
            &workspace_dir,
            BudgetConfig::default(),
            CancellationToken::new(),
        )
        .await;

    tool_shutdown.cancel();
    let _ = tool_task.await;

    assert!(matches!(result, Err(DomainError::CycleDetected { .. })));

    let runs = store.list_runs().await?;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].stage, RunStage::Failed);
    let audits = store.load_tool_audits(runs[0].run_id).await?;
    assert!(audits.is_empty(), "no tools should execute on a cyclic DAG");
    Ok(())
}

#[tokio::test]
async fn parallel_topological_execution_respects_semaphore_limit(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let image_path = write_test_png(&tmp)?;
    let workspace_dir = tmp.path().join("workspace");

    // 4 independent tasks in wave 2 behind root task-0; cap concurrency at 2.
    let wide_plan = ExecutionPlan {
        summary: "wide parallel DAG".to_owned(),
        tasks: vec![
            task_node("t0", &[]),
            task_node("t1", &["t0"]),
            task_node("t2", &["t0"]),
            task_node("t3", &["t0"]),
            task_node("t4", &["t0"]),
            task_node("t5", &["t1", "t2", "t3", "t4"]),
        ],
    };

    let mock_llm = MockLlmClient::new()
        .with_custom_plan(wide_plan)
        .with_worker_delay(Duration::from_millis(80));
    let mock_handle = mock_llm.clone();

    let store = Arc::new(InMemoryStateStore::new());
    let sink: Arc<dyn EventSink> = Arc::new(NoopEventSink);
    let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let tool_shutdown = CancellationToken::new();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        store.clone(),
        sink.clone(),
        32,
        4,
        tool_shutdown.clone(),
    );

    let engine = WorkflowEngine::new(
        Arc::new(mock_llm),
        Arc::new(tool_handle),
        store.clone(),
        sink,
    );

    let budget = BudgetConfig {
        max_concurrency: 2,
        ..BudgetConfig::default()
    };

    let final_state = engine
        .start_run(&image_path, &workspace_dir, budget, CancellationToken::new())
        .await?;

    tool_shutdown.cancel();
    let _ = tool_task.await;

    assert_eq!(final_state.stage, RunStage::Completed);
    assert_eq!(
        mock_handle.peak_concurrent_workers(),
        2,
        "workers should run in parallel up to semaphore cap of 2"
    );
    for id in ["t0", "t1", "t2", "t3", "t4", "t5"] {
        assert!(
            workspace_dir.join(format!("{id}.txt")).exists(),
            "expected output artifact {id}.txt to exist"
        );
    }
    Ok(())
}

#[tokio::test]
async fn sandbox_blocks_traversal_and_enforces_command_timeout(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let workspace_dir = tmp.path().join("sandbox_ws");
    let config = SandboxConfig::new(workspace_dir.clone())
        .with_allowed_command("sleep")
        .with_command_timeout(Duration::from_millis(120))
        .with_max_output_bytes(40);
    let sandbox = Arc::new(SandboxGuard::new(config)?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let store = Arc::new(InMemoryStateStore::new());
    let run_id = RunId::new();
    store
        .save_run(&RunState::new(
            run_id,
            "sketch.png".to_owned(),
            "image/png".to_owned(),
            "AAAA".to_owned(),
            workspace_dir.to_string_lossy().into_owned(),
            BudgetConfig::default(),
        ))
        .await?;

    let tool_shutdown = CancellationToken::new();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        store.clone(),
        Arc::new(NoopEventSink),
        16,
        2,
        tool_shutdown.clone(),
    );

    let read_escape = tool_handle
        .execute(
            ToolRequest {
                run_id,
                task_id: Some(TaskId::new("sec-1")),
                tool_name: "read_file".to_owned(),
                arguments: json!({ "path": "../secret.txt" }),
            },
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(read_escape, Err(DomainError::SandboxViolation { .. })));

    let write_escape = tool_handle
        .execute(
            ToolRequest {
                run_id,
                task_id: Some(TaskId::new("sec-2")),
                tool_name: "write_file".to_owned(),
                arguments: json!({ "path": "sub/../../escape.txt", "content": "nope" }),
            },
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(
        write_escape,
        Err(DomainError::SandboxViolation { .. })
    ));

    let shell_cmd = tool_handle
        .execute(
            ToolRequest {
                run_id,
                task_id: Some(TaskId::new("sec-3")),
                tool_name: "run_command".to_owned(),
                arguments: json!({ "program": "bash", "args": ["-c", "id"] }),
            },
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(shell_cmd, Err(DomainError::SandboxViolation { .. })));

    let timeout_res = tool_handle
        .execute(
            ToolRequest {
                run_id,
                task_id: Some(TaskId::new("sec-4")),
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
        .is_some_and(|e| e.contains("timed out")));

    let audits = store.load_tool_audits(run_id).await?;
    assert_eq!(audits.len(), 4);
    assert!(audits.iter().all(|a| !a.success));

    tool_shutdown.cancel();
    let _ = tool_task.await;
    Ok(())
}

#[tokio::test]
async fn verification_failure_retries_only_affected_tasks_and_succeeds(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let image_path = write_test_png(&tmp)?;
    let workspace_dir = tmp.path().join("workspace");

    // Default diamond: task-1 -> {task-2a, task-2b} -> task-3
    let mock_llm = MockLlmClient::new()
        .with_fail_first_verifications(1, vec![TaskId::new("task-2a")]);
    let mock_handle = mock_llm.clone();

    let store = Arc::new(InMemoryStateStore::new());
    let sink: Arc<dyn EventSink> = Arc::new(NoopEventSink);
    let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let tool_shutdown = CancellationToken::new();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        store.clone(),
        sink.clone(),
        32,
        4,
        tool_shutdown.clone(),
    );

    let engine = WorkflowEngine::new(
        Arc::new(mock_llm),
        Arc::new(tool_handle),
        store,
        sink,
    );

    let state = engine
        .start_run(
            &image_path,
            &workspace_dir,
            BudgetConfig::default(),
            CancellationToken::new(),
        )
        .await?;

    tool_shutdown.cancel();
    let _ = tool_task.await;

    assert_eq!(state.stage, RunStage::Completed);
    assert_eq!(state.retry_count, 1);
    assert_eq!(mock_handle.task_execution_count("task-1"), 1);
    assert_eq!(mock_handle.task_execution_count("task-2b"), 1);
    assert_eq!(mock_handle.task_execution_count("task-2a"), 2);
    assert_eq!(mock_handle.task_execution_count("task-3"), 2);
    Ok(())
}

#[tokio::test]
async fn mid_run_cancellation_resumes_cleanly_from_sqlite_checkpoint(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let image_path = write_test_png(&tmp)?;
    let workspace_dir = tmp.path().join("workspace");
    let db_path = tmp.path().join("checkpoint.db");

    let run_cancel = CancellationToken::new();
    let sink1: Arc<dyn EventSink> = Arc::new(CancelAfterTaskSink {
        target_task: TaskId::new("task-1"),
        cancel: run_cancel.clone(),
    });

    let mock1 = MockLlmClient::new();
    let mock1_handle = mock1.clone();
    let store1 = Arc::new(SqliteStateStore::connect(&db_path).await?);
    let sandbox1 = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry1 = Arc::new(ToolRegistry::with_builtins(sandbox1));
    let tool_shutdown1 = CancellationToken::new();
    let (tool_handle1, tool_task1) = ToolManagementAgent::spawn(
        registry1,
        store1.clone(),
        sink1.clone(),
        32,
        1,
        tool_shutdown1.clone(),
    );

    let engine1 = WorkflowEngine::new(
        Arc::new(mock1),
        Arc::new(tool_handle1),
        store1.clone(),
        sink1,
    );

    let first_outcome = engine1
        .start_run(
            &image_path,
            &workspace_dir,
            BudgetConfig {
                max_concurrency: 1,
                ..BudgetConfig::default()
            },
            run_cancel,
        )
        .await;

    tool_shutdown1.cancel();
    let _ = tool_task1.await;

    assert!(matches!(first_outcome, Err(DomainError::Cancelled)));

    let runs = store1.list_runs().await?;
    assert_eq!(runs.len(), 1);
    let run_id = runs[0].run_id;
    let saved_opt = store1.load_run(run_id).await?;
    let Some(saved) = saved_opt else {
        return Err("expected persisted run in sqlite".into());
    };
    assert_eq!(saved.stage, RunStage::Cancelled);
    assert!(saved.formal_spec.is_some());
    assert!(saved.requirements.is_some());
    assert!(saved.plan.is_some());
    assert_eq!(
        saved.tasks.get(&TaskId::new("task-1")).map(|t| t.status),
        Some(TaskStatus::Completed)
    );
    assert_eq!(mock1_handle.task_execution_count("task-1"), 1);

    // Re-open SQLite DB with a fresh WorkflowEngine and resume.
    drop(engine1);
    drop(store1);

    let store2 = Arc::new(SqliteStateStore::connect(&db_path).await?);
    let mock2 = MockLlmClient::new();
    let mock2_handle = mock2.clone();
    let sink2: Arc<dyn EventSink> = Arc::new(NoopEventSink);
    let sandbox2 = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry2 = Arc::new(ToolRegistry::with_builtins(sandbox2));
    let tool_shutdown2 = CancellationToken::new();
    let (tool_handle2, tool_task2) = ToolManagementAgent::spawn(
        registry2,
        store2.clone(),
        sink2.clone(),
        32,
        2,
        tool_shutdown2.clone(),
    );

    let engine2 = WorkflowEngine::new(
        Arc::new(mock2),
        Arc::new(tool_handle2),
        store2.clone(),
        sink2,
    );

    let resumed = engine2.resume_run(run_id, CancellationToken::new()).await?;

    tool_shutdown2.cancel();
    let _ = tool_task2.await;

    assert_eq!(resumed.stage, RunStage::Completed);
    // Earlier stages and task-1 must NOT have been re-executed after resume.
    assert_eq!(mock2_handle.call_count("FormalSpec"), 0);
    assert_eq!(mock2_handle.call_count("JobRequirements"), 0);
    assert_eq!(mock2_handle.call_count("ExecutionPlan"), 0);
    assert_eq!(mock2_handle.task_execution_count("task-1"), 0);
    assert_eq!(mock2_handle.task_execution_count("task-2a"), 1);
    assert_eq!(mock2_handle.task_execution_count("task-2b"), 1);
    assert_eq!(mock2_handle.task_execution_count("task-3"), 1);
    Ok(())
}

#[tokio::test]
async fn token_budget_exhaustion_halts_run_cleanly() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let image_path = write_test_png(&tmp)?;
    let workspace_dir = tmp.path().join("workspace");

    // 250 tokens per call; budget of 400 permits Formalizer (250) and halts after Requirements (500).
    let mock_llm = MockLlmClient::new().with_tokens_per_call(200, 50);
    let store = Arc::new(InMemoryStateStore::new());
    let sink: Arc<dyn EventSink> = Arc::new(NoopEventSink);
    let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let tool_shutdown = CancellationToken::new();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        store.clone(),
        sink.clone(),
        16,
        2,
        tool_shutdown.clone(),
    );

    let engine = WorkflowEngine::new(
        Arc::new(mock_llm),
        Arc::new(tool_handle),
        store.clone(),
        sink,
    );

    let budget = BudgetConfig {
        max_total_tokens: 400,
        ..BudgetConfig::default()
    };

    let outcome = engine
        .start_run(&image_path, &workspace_dir, budget, CancellationToken::new())
        .await;

    tool_shutdown.cancel();
    let _ = tool_task.await;

    assert!(matches!(
        outcome,
        Err(DomainError::BudgetExceeded {
            used_tokens: 500,
            max_tokens: 400
        })
    ));

    let runs = store.list_runs().await?;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].stage, RunStage::Failed);
    assert_eq!(runs[0].token_usage.total_tokens, 500);
    Ok(())
}

#[tokio::test]
async fn resilient_llm_recovers_from_transient_and_malformed_responses(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let image_path = write_test_png(&tmp)?;
    let workspace_dir = tmp.path().join("workspace");

    let mock_llm = MockLlmClient::new()
        .with_transient_errors(1)
        .with_malformed_json_responses(1);
    let policy = RetryPolicy {
        max_retries: 2,
        base_delay: Duration::from_millis(5),
        max_delay: Duration::from_millis(20),
        jitter_fraction: 0.1,
        request_timeout: Duration::from_secs(2),
        max_schema_repairs: 2,
    };
    let resilient = ResilientLlmClient::new(Arc::new(mock_llm), policy);

    let store = Arc::new(InMemoryStateStore::new());
    let sink: Arc<dyn EventSink> = Arc::new(NoopEventSink);
    let sandbox = Arc::new(SandboxGuard::new(SandboxConfig::new(workspace_dir.clone()))?);
    let registry = Arc::new(ToolRegistry::with_builtins(sandbox));
    let tool_shutdown = CancellationToken::new();
    let (tool_handle, tool_task) = ToolManagementAgent::spawn(
        registry,
        store.clone(),
        sink.clone(),
        16,
        4,
        tool_shutdown.clone(),
    );

    let engine = WorkflowEngine::new(
        Arc::new(resilient),
        Arc::new(tool_handle),
        store,
        sink,
    );

    let state = engine
        .start_run(
            &image_path,
            &workspace_dir,
            BudgetConfig::default(),
            CancellationToken::new(),
        )
        .await?;

    tool_shutdown.cancel();
    let _ = tool_task.await;

    assert_eq!(state.stage, RunStage::Completed);
    Ok(())
}
