export type RunStage =
  | 'ingested'
  | 'formalizing'
  | 'formalized'
  | 'deriving_requirements'
  | 'requirements_derived'
  | 'planning'
  | 'planned'
  | 'executing'
  | 'verifying'
  | 'replanning'
  | 'completed'
  | 'failed'
  | 'cancelled';

export type TaskStatus = 'pending' | 'running' | 'completed' | 'failed' | 'skipped';

export interface TokenUsage {
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
}

export interface BudgetConfig {
  max_total_tokens: number;
  max_retries: number;
  max_concurrency: number;
  max_worker_steps: number;
  max_image_bytes: number;
}

export interface EnvironmentSpec {
  languages: string[];
  frameworks: string[];
  services: string[];
  system_requirements: string[];
  environment_variables: string[];
}

export interface JobRequirements {
  functional_requirements: { id: string; title: string; description: string; priority: string }[];
  non_functional_requirements: string[];
  acceptance_criteria: { id: string; description: string; verification_method: string }[];
  verification_commands: string[];
  environment?: EnvironmentSpec;
}

export interface DynamicToolSpec {
  name: string;
  description: string;
  command: string;
  args_template: string[];
  parameters_schema?: Record<string, unknown>;
  target_roles: string[];
}

export interface AgentMessage {
  id: string;
  run_id: string;
  from_agent: string;
  to_agent: string;
  topic: string;
  summary: string;
  payload_preview?: string | null;
  timestamp: string;
}

export interface UsageRecord {
  id: string;
  run_id: string;
  agent_name: string;
  model: string;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cost_usd: number;
  created_at: string;
}

export interface DailyUsagePoint {
  date: string;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cost_usd: number;
  call_count: number;
}

export interface AgentUsageBreakdown {
  agent_name: string;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cost_usd: number;
  call_count: number;
}

export interface ModelUsageBreakdown {
  model: string;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cost_usd: number;
  call_count: number;
}

export interface RunUsageBreakdown {
  run_id: string;
  stage: string;
  instructions: string | null;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cost_usd: number;
  created_at: string;
}

export interface UsageAnalytics {
  total_prompt_tokens: number;
  total_completion_tokens: number;
  total_tokens: number;
  total_cost_usd: number;
  total_runs: number;
  total_calls: number;
  by_day: DailyUsagePoint[];
  by_agent: AgentUsageBreakdown[];
  by_model: ModelUsageBreakdown[];
  by_run: RunUsageBreakdown[];
}

export interface HealthInfo {
  ok: boolean;
  broker: string;
  broker_healthy: boolean;
}

export interface RunSummary {
  run_id: string;
  stage: RunStage;
  workspace_dir: string;
  instructions: string | null;
  token_usage: TokenUsage;
  total_cost_usd?: number;
  retry_count: number;
  created_at: string;
  updated_at: string;
}

export interface WorkerProfile {
  id: string;
  name: string;
  role_key: string;
  description: string;
  system_prompt: string;
  model_override: string | null;
  allowed_tools: string[];
  max_steps: number;
  is_dynamic?: boolean;
  created_at: string;
  updated_at: string;
}

export interface WorkerProfileInput {
  name: string;
  role_key: string;
  description: string;
  system_prompt: string;
  model_override: string | null;
  allowed_tools: string[];
  max_steps: number;
}

export interface TaskNode {
  id: string;
  title: string;
  description: string;
  dependencies: string[];
  expected_outputs: string[];
  assigned_role?: string | null;
}

export interface ExecutionPlan {
  summary: string;
  tasks: TaskNode[];
}

export interface TaskState {
  task_id: string;
  status: TaskStatus;
  attempt: number;
  output: string | null;
  error: string | null;
  updated_at: string;
}

export interface VerificationReport {
  passed: boolean;
  feedback: string;
  failed_task_ids: string[];
}

export interface RunState {
  run_id: string;
  stage: RunStage;
  image_path: string;
  image_media_type: string;
  workspace_dir: string;
  instructions: string | null;
  worker_profiles?: WorkerProfile[];
  dynamic_tools?: DynamicToolSpec[];
  orchestrator_initialized?: boolean;
  budget: BudgetConfig;
  token_usage: TokenUsage;
  total_cost_usd?: number;
  retry_count: number;
  requirements?: JobRequirements | null;
  plan: ExecutionPlan | null;
  tasks: Record<string, TaskState>;
  last_verification: VerificationReport | null;
  error_message: string | null;
  created_at: string;
  updated_at: string;
}

export type WorkflowEvent =
  | { event: 'run_started'; run_id: string; workspace_dir: string }
  | { event: 'run_resumed'; run_id: string; stage: RunStage }
  | { event: 'stage_changed'; run_id: string; from: RunStage; to: RunStage }
  | { event: 'task_started'; run_id: string; task_id: string; attempt: number }
  | { event: 'task_completed'; run_id: string; task_id: string; attempt: number }
  | { event: 'task_failed'; run_id: string; task_id: string; error: string }
  | {
      event: 'tool_invoked';
      run_id: string;
      task_id: string | null;
      tool_name: string;
      success: boolean;
      duration_ms: number;
      error: string | null;
    }
  | {
      event: 'verification_finished';
      run_id: string;
      passed: boolean;
      retry_count: number;
      feedback: string;
    }
  | { event: 'budget_updated'; run_id: string; usage: TokenUsage; max_tokens: number }
  | { event: 'agent_message_sent'; message: AgentMessage }
  | {
      event: 'agent_spawned';
      run_id: string;
      name: string;
      role_key: string;
      description: string;
      is_dynamic: boolean;
    }
  | {
      event: 'tool_created';
      run_id: string;
      tool_name: string;
      description: string;
      command: string;
      target_roles: string[];
    }
  | { event: 'usage_recorded'; record: UsageRecord }
  | { event: 'run_finished'; run_id: string; stage: RunStage; message: string | null };

export interface WorkspaceFile {
  path: string;
  size: number;
}

export interface WorkspaceFileContent {
  path: string;
  content: string;
  size: number;
}

export interface WorkspaceDirEntry {
  name: string;
  path: string;
  file_count: number;
}

export interface WorkspaceBrowseResponse {
  root: string;
  host_root: string | null;
  current_path: string;
  full_path: string;
  allow_absolute: boolean;
  entries: WorkspaceDirEntry[];
}
