# sketch-agent

A production-grade, fault-tolerant Rust **Sketch-to-Execution** multi-agent system built with a **Hexagonal (Ports & Adapters)** Cargo workspace architecture.

## Architecture

```text
                ┌─────────────────────┐
                │   sketch-cli        │  (swappable with Tauri / Axum / SSE)
                └──────────┬──────────┘
                           │
                ┌──────────▼──────────┐
                │   sketch-engine     │  WorkflowEngine + Multi-Agent Pipeline
                │  Formalizer -> Req  │  Planner -> Orchestrator -> Verifier
                └──────────┬──────────┘
                           │ depends ONLY on
                ┌──────────▼──────────┐
                │    sketch-ports     │  LlmClient, StateStore, Tool, ToolExecutor, EventSink
                └──────────┬──────────┘
                           │
       ┌───────────────────┼───────────────────┐
       ▼                   ▼                   ▼
  sketch-llm         sketch-storage       sketch-tools
  OpenAI-compat      SQLite (sqlx)        ToolManagementAgent (bounded mpsc)
  Retry + Backoff    InMemoryStateStore   SandboxGuard + Built-in Tools
  MockLlmClient      Embedded Migrations  Audit Trail
       │                   │                   │
       └───────────────────┴───────────────────┘
                           │
                ┌──────────▼──────────┐
                │   sketch-domain     │  Pure domain models, DAG validator, errors (zero IO)
                └─────────────────────┘
```

## Workspace Layout

- `crates/domain` — Pure domain models (`RunId` UUID v7, `RunState`, `FormalSpec`, `JobRequirements`, `ExecutionPlan`, `TaskNode`, `VerificationReport`, `ToolRequest`, `BudgetConfig`), Kahn DAG cycle validator, and `DomainError`. Zero IO dependencies.
- `crates/ports` — Async trait boundaries (`LlmClient`, `StateStore`, `Tool`, `ToolExecutor`, `EventSink`) plus `complete_structured` schema helper.
- `crates/llm` — OpenAI-compatible VLM/LLM client (`reqwest`), exponential backoff + jitter + timeout + schema-repair `ResilientLlmClient`, env config, and deterministic `MockLlmClient`.
- `crates/storage` — `SqliteStateStore` (`sqlx` with embedded migrations in `migrations/0001_init.sql`) and `InMemoryStateStore`.
- `crates/tools` — Centralized `ToolManagementAgent` actor (bounded `mpsc` + `oneshot` replies), extensible `ToolRegistry` (MCP-ready), `SandboxGuard`, built-in tools (`read_file`, `write_file`, `list_dir`, `run_command`), and full audit trail.
- `crates/engine` — `FormalizerAgent`, `RequirementsAgent`, `PlannerAgent`, `OrchestratorAgent` (topological waves, `Semaphore`, `JoinSet`), stateless `WorkerAgent`, `VerificationAgent` (deterministic + LLM-as-a-Judge), `BudgetTracker`, and top-level `WorkflowEngine`.
- `crates/cli` — Thin `clap` CLI binary (`sketch-agent`) with `run`, `resume`, `status`, structured `tracing`, and `SIGINT`/`SIGTERM` graceful shutdown.
- `prompts/` — Versioned system prompt templates compiled via `include_str!`.
- `tests/integration_workflow.rs` — End-to-end integration tests.

## Configuration

Copy `.env.example` to `.env` for live OpenAI-compatible endpoints:

- `LLM_BASE_URL` (default: `https://api.openai.com/v1`)
- `LLM_API_KEY` (required when not passing `--mock`)
- `VLM_MODEL` (default: `gpt-4o`)
- `LLM_MODEL` (default: `gpt-4o-mini`)
- `LLM_TIMEOUT_SECS` (default: `60`)
- `LLM_MAX_RETRIES` (default: `3`)
- `LLM_MAX_SCHEMA_REPAIRS` (default: `2`)
- `RUST_LOG` (default: `info`)

## CLI Usage

```bash
# Run offline with deterministic MockLlmClient
cargo run -p sketch-cli -- run \
  --image path/to/sketch.png \
  --output-dir ./out \
  --max-concurrency 4 \
  --max-retries 3 \
  --mock

# Inspect status, task checkpoints, and audit count
cargo run -p sketch-cli -- status --run-id <RUN_ID> --output-dir ./out

# Resume a cancelled or interrupted run from SQLite checkpoint
cargo run -p sketch-cli -- resume --run-id <RUN_ID> --output-dir ./out --mock
```

## Verification

```bash
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
