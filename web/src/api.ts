import type {
  AgentMessage,
  HealthInfo,
  RunState,
  RunSummary,
  UsageAnalytics,
  UsageRecord,
  WorkerProfile,
  WorkerProfileInput,
  WorkflowEvent,
  WorkspaceBrowseResponse,
  WorkspaceFile,
  WorkspaceFileContent,
} from './types';

async function readError(res: Response): Promise<string> {
  try {
    const data = (await res.json()) as { error?: string };
    if (data.error) return data.error;
  } catch {
    // ignore json parse failure
  }
  return `HTTP ${res.status}`;
}

export async function checkHealth(): Promise<boolean> {
  const info = await getHealthInfo();
  return info.ok;
}

export async function getHealthInfo(): Promise<HealthInfo> {
  try {
    const res = await fetch('/health');
    if (!res.ok) {
      return { ok: false, broker: 'offline', broker_healthy: false };
    }
    const data = (await res.json()) as {
      status?: string;
      broker?: string;
      broker_healthy?: boolean;
    };
    return {
      ok: data.status === 'ok' || res.ok,
      broker: data.broker ?? 'unknown',
      broker_healthy: data.broker_healthy ?? false,
    };
  } catch {
    return { ok: false, broker: 'offline', broker_healthy: false };
  }
}

export async function getRunMessages(runId: string): Promise<AgentMessage[]> {
  const res = await fetch(`/api/runs/${encodeURIComponent(runId)}/messages`);
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as AgentMessage[];
}

export async function getRunUsage(runId: string): Promise<UsageRecord[]> {
  const res = await fetch(`/api/runs/${encodeURIComponent(runId)}/usage`);
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as UsageRecord[];
}

export async function getUsageAnalytics(): Promise<UsageAnalytics> {
  const res = await fetch('/api/usage');
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as UsageAnalytics;
}

export interface CreateRunPayload {
  image: File;
  instructions: string;
  workspaceDir?: string;
  workerIds?: string[];
  maxConcurrency: number;
  maxRetries: number;
  tokenBudget: number;
}

export async function createRun(payload: CreateRunPayload): Promise<{ run_id: string }> {
  const form = new FormData();
  form.append('image', payload.image);
  if (payload.instructions.trim()) {
    form.append('instructions', payload.instructions.trim());
  }
  if (payload.workspaceDir && payload.workspaceDir.trim()) {
    form.append('workspace_dir', payload.workspaceDir.trim());
  }
  if (payload.workerIds && payload.workerIds.length > 0) {
    form.append('worker_ids', JSON.stringify(payload.workerIds));
  }
  form.append('max_concurrency', String(payload.maxConcurrency));
  form.append('max_retries', String(payload.maxRetries));
  form.append('token_budget', String(payload.tokenBudget));

  const res = await fetch('/api/runs', { method: 'POST', body: form });
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as { run_id: string };
}

export async function listRuns(): Promise<RunSummary[]> {
  const res = await fetch('/api/runs');
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as RunSummary[];
}

export async function getRun(runId: string): Promise<RunState> {
  const res = await fetch(`/api/runs/${encodeURIComponent(runId)}`);
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as RunState;
}

export async function resumeRun(runId: string): Promise<{ run_id: string; status: string }> {
  const res = await fetch(`/api/runs/${encodeURIComponent(runId)}/resume`, {
    method: 'POST',
  });
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as { run_id: string; status: string };
}

export async function listRunFiles(runId: string): Promise<WorkspaceFile[]> {
  const res = await fetch(`/api/runs/${encodeURIComponent(runId)}/files`);
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  const data = (await res.json()) as { files: WorkspaceFile[] };
  return data.files;
}

export async function browseWorkspaces(path?: string): Promise<WorkspaceBrowseResponse> {
  const query = path && path.trim() ? `?path=${encodeURIComponent(path.trim())}` : '';
  const res = await fetch(`/api/workspaces${query}`);
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as WorkspaceBrowseResponse;
}

export async function createWorkspaceDir(
  path: string,
): Promise<{ path: string; full_path: string }> {
  const res = await fetch('/api/workspaces/mkdir', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ path }),
  });
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as { path: string; full_path: string };
}

export async function readRunFile(runId: string, relPath: string): Promise<WorkspaceFileContent> {
  const encodedPath = relPath
    .split('/')
    .map((segment) => encodeURIComponent(segment))
    .join('/');
  const res = await fetch(`/api/runs/${encodeURIComponent(runId)}/files/${encodedPath}`);
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as WorkspaceFileContent;
}

export async function listWorkers(): Promise<WorkerProfile[]> {
  const res = await fetch('/api/workers');
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as WorkerProfile[];
}

export async function createWorker(input: WorkerProfileInput): Promise<WorkerProfile> {
  const res = await fetch('/api/workers', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(input),
  });
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as WorkerProfile;
}

export async function updateWorker(id: string, input: WorkerProfileInput): Promise<WorkerProfile> {
  const res = await fetch(`/api/workers/${encodeURIComponent(id)}`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(input),
  });
  if (!res.ok) {
    throw new Error(await readError(res));
  }
  return (await res.json()) as WorkerProfile;
}

export async function deleteWorker(id: string): Promise<void> {
  const res = await fetch(`/api/workers/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });
  if (!res.ok) {
    throw new Error(await readError(res));
  }
}

export function subscribeRunEvents(
  runId: string,
  onEvent: (event: WorkflowEvent) => void,
  onError?: () => void,
): EventSource {
  const source = new EventSource(`/api/runs/${encodeURIComponent(runId)}/events`);
  source.onmessage = (msg) => {
    try {
      const parsed = JSON.parse(msg.data) as WorkflowEvent;
      onEvent(parsed);
    } catch {
      // ignore malformed frames
    }
  };
  source.onerror = () => {
    onError?.();
  };
  return source;
}
