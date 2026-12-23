import { useRef, useState } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  ChevronRight,
  Clock,
  FolderOpen,
  Image as ImageIcon,
  Loader2,
  PenTool,
  Play,
  UploadCloud,
  X,
} from 'lucide-react';
import { WorkspacePickerModal } from './WorkspacePickerModal';
import type { RunStage, RunSummary, WorkerProfile } from '../types';

export type InputMode = 'upload' | 'draw';

interface LeftPanelProps {
  runs: RunSummary[];
  workers: WorkerProfile[];
  selectedWorkerIds: string[];
  onToggleWorker: (workerId: string) => void;
  inputMode: InputMode;
  onInputModeChange: (mode: InputMode) => void;
  selectedRunId: string | null;
  isSubmitting: boolean;
  onSelectRun: (runId: string) => void;
  onStartRun: (payload: {
    image: File | null;
    instructions: string;
    workspaceDir: string;
    workerIds: string[];
    maxConcurrency: number;
    maxRetries: number;
    tokenBudget: number;
  }) => Promise<void>;
}

function stageBadgeTokens(stage: RunStage): { bg: string; fg: string } {
  if (stage === 'completed') {
    return { bg: 'var(--status-ok-bg)', fg: 'var(--status-ok-text)' };
  }
  if (stage === 'failed' || stage === 'cancelled') {
    return { bg: 'var(--status-err-bg)', fg: 'var(--status-err-text)' };
  }
  return { bg: 'var(--status-info-bg)', fg: 'var(--status-info-text)' };
}

function formatTokenBudget(tokens: number): string {
  if (tokens >= 1_000_000) {
    const val = tokens / 1_000_000;
    return `${Number.isInteger(val) ? val : val.toFixed(1)}m`;
  }
  if (tokens >= 1_000) {
    const val = tokens / 1_000;
    return `${Number.isInteger(val) ? val : val.toFixed(1)}k`;
  }
  return String(tokens);
}

export function LeftPanel({
  runs,
  workers,
  selectedWorkerIds,
  onToggleWorker,
  inputMode,
  onInputModeChange,
  selectedRunId,
  isSubmitting,
  onSelectRun,
  onStartRun,
}: LeftPanelProps) {
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const [instructions, setInstructions] = useState('');
  const [workspaceDir, setWorkspaceDir] = useState('');
  const [pickerOpen, setPickerOpen] = useState(false);
  const [maxConcurrency, setMaxConcurrency] = useState(4);
  const [maxRetries, setMaxRetries] = useState(3);
  const [tokenBudget, setTokenBudget] = useState(200000);
  const [workersOpen, setWorkersOpen] = useState(false);
  const [limitsOpen, setLimitsOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const pickFile = (next: File | null) => {
    if (!next) return;
    if (!['image/png', 'image/jpeg'].includes(next.type)) {
      setError('Please upload a PNG or JPG image.');
      return;
    }
    setError(null);
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    setFile(next);
    setPreviewUrl(URL.createObjectURL(next));
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (inputMode === 'upload' && !file) {
      setError('Attach a sketch image before starting.');
      return;
    }
    setError(null);
    try {
      await onStartRun({
        image: inputMode === 'upload' ? file : null,
        instructions,
        workspaceDir,
        workerIds: selectedWorkerIds,
        maxConcurrency,
        maxRetries,
        tokenBudget,
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to start run.');
    }
  };

  return (
    <aside className="apple-glass apple-sidebar apple-scroll flex h-full min-h-0 w-full flex-col overflow-y-auto">
      <form
        onSubmit={handleSubmit}
        className="shrink-0 space-y-3.5 p-4"
        style={{ borderBottom: '0.5px solid var(--separator)' }}
      >
        <h2 className="text-[13px] font-semibold uppercase tracking-[0.02em]" style={{ color: 'var(--label-2)' }}>
          New Run
        </h2>

        {/* Segmented Control */}
        <div
          className="apple-segmented apple-segmented--full"
          role="group"
          aria-label="Sketch input mode"
        >
          <button
            type="button"
            aria-pressed={inputMode === 'upload'}
            onClick={() => {
              setError(null);
              onInputModeChange('upload');
            }}
          >
            <ImageIcon className="h-3.5 w-3.5" aria-hidden="true" />
            Upload
          </button>
          <button
            type="button"
            aria-pressed={inputMode === 'draw'}
            onClick={() => {
              setError(null);
              onInputModeChange('draw');
            }}
          >
            <PenTool className="h-3.5 w-3.5" aria-hidden="true" />
            Draw
          </button>
        </div>

        {inputMode === 'upload' ? (
          <div
            role="button"
            tabIndex={0}
            aria-label="Upload PNG or JPG sketch image"
            onClick={() => fileInputRef.current?.click()}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') fileInputRef.current?.click();
            }}
            onDragOver={(e) => {
              e.preventDefault();
              setDragging(true);
            }}
            onDragLeave={() => setDragging(false)}
            onDrop={(e) => {
              e.preventDefault();
              setDragging(false);
              pickFile(e.dataTransfer.files[0] ?? null);
            }}
            className="flex min-h-[120px] cursor-pointer flex-col items-center justify-center overflow-hidden rounded-[14px] transition"
            style={{
              background: dragging ? 'var(--status-info-bg)' : 'var(--bg-cell)',
              border: dragging ? '1.5px dashed var(--accent)' : '1px dashed var(--separator)',
            }}
          >
            <input
              ref={fileInputRef}
              type="file"
              accept="image/png,image/jpeg"
              className="hidden"
              onChange={(e) => pickFile(e.target.files?.[0] ?? null)}
            />
            {previewUrl ? (
              <div className="w-full p-2">
                <img
                  src={previewUrl}
                  alt="Sketch preview"
                  className="max-h-32 w-full rounded-[10px] bg-white object-contain"
                />
                <p
                  className="mt-1.5 truncate text-center text-[12px]"
                  style={{ color: 'var(--label-2)' }}
                >
                  {file?.name}
                </p>
              </div>
            ) : (
              <div className="flex flex-col items-center gap-1.5 p-4 text-center">
                <UploadCloud className="h-6 w-6" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
                <p className="text-[13px] font-medium">Drop PNG or JPG</p>
                <p className="text-[12px]" style={{ color: 'var(--label-2)' }}>
                  Click to browse files
                </p>
              </div>
            )}
          </div>
        ) : (
          <div
            className="rounded-[14px] p-3 text-[12px] leading-relaxed"
            style={{
              background: 'var(--status-info-bg)',
              color: 'var(--status-info-text)',
            }}
          >
            Sketch your architecture on the canvas in the center pane, then press{' '}
            <strong>Export &amp; Start Run</strong>.
          </div>
        )}

        <div>
          <label
            htmlFor="instructions-input"
            className="mb-1.5 block text-[12px] font-medium"
            style={{ color: 'var(--label-2)' }}
          >
            Target Stack / Instructions
          </label>
          <textarea
            id="instructions-input"
            value={instructions}
            onChange={(e) => setInstructions(e.target.value)}
            rows={2}
            placeholder="e.g., Python FastAPI + PostgreSQL"
            className="apple-field px-3 py-2"
          />
        </div>

        {/* Project Directory Picker */}
        <div>
          <label
            htmlFor="workspace-dir-input"
            className="mb-1.5 block text-[12px] font-medium"
            style={{ color: 'var(--label-2)' }}
          >
            Project Directory
          </label>
          <div className="flex items-center gap-1.5">
            <div className="relative min-w-0 flex-1">
              <input
                id="workspace-dir-input"
                type="text"
                value={workspaceDir}
                onChange={(e) => setWorkspaceDir(e.target.value)}
                placeholder="e.g., my-app (optional)"
                className="apple-field min-h-[36px] px-3 pr-7 font-mono text-[12px]"
              />
              {workspaceDir && (
                <button
                  type="button"
                  onClick={() => setWorkspaceDir('')}
                  aria-label="Clear project directory"
                  className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 hover:opacity-80"
                  style={{ color: 'var(--label-2)' }}
                >
                  <X className="h-3.5 w-3.5" aria-hidden="true" />
                </button>
              )}
            </div>
            <button
              type="button"
              onClick={() => setPickerOpen(true)}
              className="apple-btn-tinted shrink-0 px-3"
              title="Browse or create project folder"
            >
              <FolderOpen className="h-3.5 w-3.5" aria-hidden="true" />
              Browse
            </button>
          </div>
          <p className="mt-1 truncate text-[11px]" style={{ color: 'var(--label-2)' }}>
            {workspaceDir.trim()
              ? `Output: ${workspaceDir.trim()}`
              : 'Auto-creates a folder per run if left empty.'}
          </p>
        </div>

        {/* Active Workers Collapsible Disclosure */}
        {workers.length > 0 && (
          <div className="apple-disclosure">
            <button
              type="button"
              className="apple-disclosure-trigger"
              aria-expanded={workersOpen}
              aria-controls="active-workers-panel"
              onClick={() => setWorkersOpen((open) => !open)}
            >
              <span>Active Workers</span>
              <span className="flex items-center gap-1.5">
                <span className="font-mono text-[12px]" style={{ color: 'var(--label-2)' }}>
                  {selectedWorkerIds.length}/{workers.length}
                </span>
                <ChevronRight
                  className="apple-disclosure-chevron"
                  data-open={workersOpen}
                  aria-hidden="true"
                />
              </span>
            </button>
            {workersOpen && (
              <div id="active-workers-panel" className="apple-disclosure-body">
                {workers.map((w) => {
                  const checked = selectedWorkerIds.includes(w.id);
                  return (
                    <div key={w.id} className="apple-list-row py-2">
                      <div className="min-w-0">
                        <p className="truncate text-[13px] font-medium">{w.name}</p>
                        <p
                          className="truncate font-mono text-[11px]"
                          style={{ color: 'var(--label-2)' }}
                        >
                          {w.role_key}
                        </p>
                      </div>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={checked}
                        aria-label={`Toggle ${w.name}`}
                        onClick={() => onToggleWorker(w.id)}
                        className="apple-switch"
                      />
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}

        {/* Run Limits Collapsible Disclosure */}
        <div className="apple-disclosure">
          <button
            type="button"
            className="apple-disclosure-trigger"
            aria-expanded={limitsOpen}
            aria-controls="run-limits-panel"
            onClick={() => setLimitsOpen((open) => !open)}
          >
            <span>Run Limits</span>
            <span className="flex items-center gap-1.5">
              <span className="font-mono text-[12px]" style={{ color: 'var(--label-2)' }}>
                {maxConcurrency}w · {maxRetries}r · {formatTokenBudget(tokenBudget)}
              </span>
              <ChevronRight
                className="apple-disclosure-chevron"
                data-open={limitsOpen}
                aria-hidden="true"
              />
            </span>
          </button>
          {limitsOpen && (
            <div id="run-limits-panel" className="apple-disclosure-body grid grid-cols-3 gap-2 p-3">
              <div>
                <label
                  htmlFor="workers-count"
                  className="mb-1 block text-[11px] font-medium uppercase tracking-[0.02em]"
                  style={{ color: 'var(--label-2)' }}
                >
                  Workers
                </label>
                <input
                  id="workers-count"
                  type="number"
                  min={1}
                  max={32}
                  value={maxConcurrency}
                  onChange={(e) => setMaxConcurrency(Number(e.target.value) || 1)}
                  className="apple-field min-h-[36px] px-2 font-mono"
                />
              </div>
              <div>
                <label
                  htmlFor="retries-count"
                  className="mb-1 block text-[11px] font-medium uppercase tracking-[0.02em]"
                  style={{ color: 'var(--label-2)' }}
                >
                  Retries
                </label>
                <input
                  id="retries-count"
                  type="number"
                  min={0}
                  max={20}
                  value={maxRetries}
                  onChange={(e) => setMaxRetries(Number(e.target.value) || 0)}
                  className="apple-field min-h-[36px] px-2 font-mono"
                />
              </div>
              <div>
                <label
                  htmlFor="tokens-budget"
                  className="mb-1 block text-[11px] font-medium uppercase tracking-[0.02em]"
                  style={{ color: 'var(--label-2)' }}
                >
                  Tokens
                </label>
                <input
                  id="tokens-budget"
                  type="number"
                  min={1000}
                  step={10000}
                  value={tokenBudget}
                  onChange={(e) => setTokenBudget(Number(e.target.value) || 200000)}
                  className="apple-field min-h-[36px] px-2 font-mono"
                />
              </div>
            </div>
          )}
        </div>

        {error && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-[10px] px-3 py-2 text-[12px]"
            style={{
              background: 'var(--status-err-bg)',
              color: 'var(--status-err-text)',
            }}
          >
            <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            <span>{error}</span>
          </div>
        )}

        <button
          type="submit"
          disabled={isSubmitting || (inputMode === 'upload' && !file)}
          className="apple-btn-primary w-full"
        >
          <Play className="h-4 w-4" aria-hidden="true" />
          {isSubmitting
            ? 'Starting Run…'
            : inputMode === 'draw'
              ? 'Export & Start Run'
              : 'Start Run'}
        </button>
      </form>

      {/* Recent Runs Inset Grouped List */}
      <div className="flex flex-1 flex-col p-4">
        <div
          className="mb-2 flex items-center gap-1.5 px-1 text-[12px] font-semibold uppercase tracking-[0.02em]"
          style={{ color: 'var(--label-2)' }}
        >
          <Clock className="h-3.5 w-3.5" aria-hidden="true" />
          Recent Runs ({runs.length})
        </div>
        <div>
          {runs.length === 0 ? (
            <p className="py-6 text-center text-[13px]" style={{ color: 'var(--label-2)' }}>
              No runs recorded yet.
            </p>
          ) : (
            <div className="apple-list">
              {runs.map((run) => {
                const active = run.run_id === selectedRunId;
                const badge = stageBadgeTokens(run.stage);
                return (
                  <button
                    key={run.run_id}
                    type="button"
                    data-active={active}
                    onClick={() => onSelectRun(run.run_id)}
                    className="apple-list-row"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center justify-between gap-2">
                        <span className="truncate font-mono text-[12px] font-medium">
                          {run.run_id.slice(0, 8)}…{run.run_id.slice(-4)}
                        </span>
                        <span
                          className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium"
                          style={{ background: badge.bg, color: badge.fg }}
                        >
                          {run.stage === 'completed' && (
                            <CheckCircle2 className="h-2.5 w-2.5" aria-hidden="true" />
                          )}
                          {(run.stage === 'failed' || run.stage === 'cancelled') && (
                            <AlertCircle className="h-2.5 w-2.5" aria-hidden="true" />
                          )}
                          {!['completed', 'failed', 'cancelled'].includes(run.stage) && (
                            <Loader2 className="h-2.5 w-2.5 animate-spin" aria-hidden="true" />
                          )}
                          {run.stage}
                        </span>
                      </div>
                      {run.instructions && (
                        <p
                          className="mt-0.5 truncate text-[12px]"
                          style={{ color: 'var(--label-2)' }}
                        >
                          {run.instructions}
                        </p>
                      )}
                      <div
                        className="mt-1 flex items-center justify-between text-[11px]"
                        style={{ color: 'var(--label-2)' }}
                      >
                        <span>{run.token_usage.total_tokens.toLocaleString()} tok</span>
                        <span>{new Date(run.created_at).toLocaleTimeString()}</span>
                      </div>
                    </div>
                    <ChevronRight
                      className="h-4 w-4 shrink-0"
                      style={{ color: 'var(--label-3)' }}
                      aria-hidden="true"
                    />
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>
      <WorkspacePickerModal
        open={pickerOpen}
        initialPath={workspaceDir}
        onClose={() => setPickerOpen(false)}
        onSelect={(path) => setWorkspaceDir(path)}
      />
    </aside>
  );
}
