import { useEffect, useState } from 'react';
import { AlertCircle, Bot, CheckCircle2, ChevronRight, Plus, Save, Trash2 } from 'lucide-react';
import type { WorkerProfile, WorkerProfileInput } from '../types';

const AVAILABLE_TOOLS = ['read_file', 'write_file', 'list_dir', 'run_command'] as const;

interface WorkersViewProps {
  workers: WorkerProfile[];
  onCreate: (input: WorkerProfileInput) => Promise<void>;
  onUpdate: (id: string, input: WorkerProfileInput) => Promise<void>;
  onDelete: (id: string) => Promise<void>;
}

const EMPTY_FORM: WorkerProfileInput = {
  name: '',
  role_key: '',
  description: '',
  system_prompt: '',
  model_override: null,
  allowed_tools: [...AVAILABLE_TOOLS],
  max_steps: 25,
};

export function WorkersView({ workers, onCreate, onUpdate, onDelete }: WorkersViewProps) {
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<WorkerProfileInput>(EMPTY_FORM);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [message, setMessage] = useState<{ kind: 'ok' | 'err'; text: string } | null>(null);

  useEffect(() => {
    if (editingId === 'new') return;
    if (!editingId && workers.length > 0) {
      selectWorker(workers[0]);
    } else if (editingId) {
      const stillExists = workers.find((w) => w.id === editingId);
      if (!stillExists) {
        setEditingId(null);
        setForm(EMPTY_FORM);
      }
    }
  }, [workers, editingId]);

  const selectWorker = (worker: WorkerProfile) => {
    setEditingId(worker.id);
    setForm({
      name: worker.name,
      role_key: worker.role_key,
      description: worker.description,
      system_prompt: worker.system_prompt,
      model_override: worker.model_override,
      allowed_tools: [...worker.allowed_tools],
      max_steps: worker.max_steps,
    });
    setMessage(null);
  };

  const startNew = () => {
    setEditingId('new');
    setForm(EMPTY_FORM);
    setMessage(null);
  };

  const toggleTool = (tool: string) => {
    setForm((prev) => {
      const exists = prev.allowed_tools.includes(tool);
      return {
        ...prev,
        allowed_tools: exists
          ? prev.allowed_tools.filter((t) => t !== tool)
          : [...prev.allowed_tools, tool],
      };
    });
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!form.name.trim() || !form.role_key.trim()) {
      setMessage({ kind: 'err', text: 'Name and Role Key are required.' });
      return;
    }
    setSaving(true);
    setMessage(null);
    try {
      const payload: WorkerProfileInput = {
        ...form,
        name: form.name.trim(),
        role_key: form.role_key.trim(),
        description: form.description.trim(),
        system_prompt: form.system_prompt.trim(),
        model_override: form.model_override?.trim() ? form.model_override.trim() : null,
        max_steps: Math.max(1, form.max_steps),
      };
      if (editingId === 'new' || !editingId) {
        await onCreate(payload);
        setEditingId(null);
        setMessage({ kind: 'ok', text: 'Worker profile created.' });
      } else {
        await onUpdate(editingId, payload);
        setMessage({ kind: 'ok', text: 'Worker profile saved.' });
      }
    } catch (err) {
      setMessage({
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to save worker profile.',
      });
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    if (!editingId || editingId === 'new') return;
    setDeleting(true);
    setMessage(null);
    try {
      await onDelete(editingId);
      setEditingId(null);
      setForm(EMPTY_FORM);
      setMessage({ kind: 'ok', text: 'Worker profile deleted.' });
    } catch (err) {
      setMessage({
        kind: 'err',
        text: err instanceof Error ? err.message : 'Failed to delete worker profile.',
      });
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div
      className="grid min-h-0 flex-1 grid-cols-1 overflow-hidden lg:grid-cols-[320px_1fr]"
      style={{ background: 'var(--bg-grouped)' }}
    >
      {/* Liquid Glass Sidebar */}
      <aside className="apple-glass apple-sidebar flex min-h-0 flex-col p-4">
        <div className="mb-3 flex items-center justify-between">
          <div className="flex items-center gap-2 text-[14px] font-semibold">
            <Bot className="h-4 w-4" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
            Workers &amp; Roles
          </div>
          <button type="button" onClick={startNew} className="apple-btn-tinted min-h-[34px] px-3">
            <Plus className="h-3.5 w-3.5" aria-hidden="true" />
            New
          </button>
        </div>

        <div className="flex-1 overflow-y-auto pr-0.5">
          {workers.length === 0 ? (
            <p className="py-8 text-center text-[13px]" style={{ color: 'var(--label-2)' }}>
              No worker profiles yet.
            </p>
          ) : (
            <div className="apple-list">
              {workers.map((worker) => {
                const active = worker.id === editingId;
                return (
                  <button
                    key={worker.id}
                    type="button"
                    data-active={active}
                    onClick={() => selectWorker(worker)}
                    className="apple-list-row"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center justify-between gap-2">
                        <span className="truncate text-[13px] font-semibold">{worker.name}</span>
                        <span
                          className="rounded-full px-2 py-0.5 font-mono text-[10px] font-medium"
                          style={{
                            background: 'var(--status-role-bg)',
                            color: 'var(--status-role-text)',
                          }}
                        >
                          {worker.role_key}
                        </span>
                      </div>
                      <p
                        className="mt-1 line-clamp-2 text-[12px]"
                        style={{ color: 'var(--label-2)' }}
                      >
                        {worker.description || 'No description'}
                      </p>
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
      </aside>

      {/* Opaque System-Settings Style Form */}
      <main className="overflow-y-auto p-6">
        <form onSubmit={handleSave} className="apple-card mx-auto max-w-2xl space-y-5 p-6">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div>
              <h1 className="text-[20px] font-semibold tracking-[-0.01em]">
                {editingId === 'new' || !editingId ? 'Create Worker Profile' : 'Edit Worker Profile'}
              </h1>
              <p className="mt-0.5 text-[13px]" style={{ color: 'var(--label-2)' }}>
                Configure role prompt, model override, step budget, and sandboxed tool access.
              </p>
            </div>
            {editingId && editingId !== 'new' && (
              <button
                type="button"
                disabled={deleting}
                onClick={() => void handleDelete()}
                className="apple-btn-destructive"
              >
                <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                {deleting ? 'Deleting…' : 'Delete Worker'}
              </button>
            )}
          </div>

          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <div>
              <label
                htmlFor="worker-name"
                className="mb-1.5 block text-[12px] font-medium"
                style={{ color: 'var(--label-2)' }}
              >
                Name
              </label>
              <input
                id="worker-name"
                type="text"
                required
                value={form.name}
                onChange={(e) => setForm((p) => ({ ...p, name: e.target.value }))}
                placeholder="e.g., QA Engineer"
                className="apple-field min-h-[40px] px-3"
              />
            </div>

            <div>
              <label
                htmlFor="worker-role-key"
                className="mb-1.5 block text-[12px] font-medium"
                style={{ color: 'var(--label-2)' }}
              >
                Role Key
              </label>
              <input
                id="worker-role-key"
                type="text"
                required
                value={form.role_key}
                onChange={(e) => setForm((p) => ({ ...p, role_key: e.target.value }))}
                placeholder="e.g., qa_engineer"
                className="apple-field min-h-[40px] px-3 font-mono"
              />
            </div>
          </div>

          <div>
            <label
              htmlFor="worker-desc"
              className="mb-1.5 block text-[12px] font-medium"
              style={{ color: 'var(--label-2)' }}
            >
              Description
            </label>
            <input
              id="worker-desc"
              type="text"
              value={form.description}
              onChange={(e) => setForm((p) => ({ ...p, description: e.target.value }))}
              placeholder="Summary used by PlannerAgent when assigning DAG tasks"
              className="apple-field min-h-[40px] px-3"
            />
          </div>

          <div>
            <label
              htmlFor="worker-prompt"
              className="mb-1.5 block text-[12px] font-medium"
              style={{ color: 'var(--label-2)' }}
            >
              System Prompt
            </label>
            <textarea
              id="worker-prompt"
              rows={5}
              value={form.system_prompt}
              onChange={(e) => setForm((p) => ({ ...p, system_prompt: e.target.value }))}
              placeholder="Role-specific instructions appended to the base WorkerAgent prompt…"
              className="apple-field px-3 py-2"
            />
          </div>

          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <div>
              <label
                htmlFor="worker-model"
                className="mb-1.5 block text-[12px] font-medium"
                style={{ color: 'var(--label-2)' }}
              >
                Model Override (optional)
              </label>
              <input
                id="worker-model"
                type="text"
                value={form.model_override ?? ''}
                onChange={(e) =>
                  setForm((p) => ({ ...p, model_override: e.target.value || null }))
                }
                placeholder="Uses global LLM_MODEL if empty"
                className="apple-field min-h-[40px] px-3 font-mono"
              />
            </div>

            <div>
              <label
                htmlFor="worker-steps"
                className="mb-1.5 block text-[12px] font-medium"
                style={{ color: 'var(--label-2)' }}
              >
                Max Steps
              </label>
              <input
                id="worker-steps"
                type="number"
                min={1}
                max={200}
                value={form.max_steps}
                onChange={(e) =>
                  setForm((p) => ({ ...p, max_steps: Number(e.target.value) || 25 }))
                }
                className="apple-field min-h-[40px] px-3 font-mono"
              />
            </div>
          </div>

          <div>
            <p className="mb-2 text-[12px] font-medium" style={{ color: 'var(--label-2)' }}>
              Allowed Tools
            </p>
            <div className="apple-list">
              {AVAILABLE_TOOLS.map((tool) => {
                const checked = form.allowed_tools.includes(tool);
                return (
                  <div key={tool} className="apple-list-row">
                    <span className="font-mono text-[13px] font-medium">{tool}</span>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={checked}
                      aria-label={`Allow tool ${tool}`}
                      onClick={() => toggleTool(tool)}
                      className="apple-switch"
                    />
                  </div>
                );
              })}
            </div>
          </div>

          {message && (
            <div
              role="status"
              className="flex items-center gap-2 rounded-[10px] px-3 py-2 text-[13px]"
              style={{
                background: message.kind === 'ok' ? 'var(--status-ok-bg)' : 'var(--status-err-bg)',
                color: message.kind === 'ok' ? 'var(--status-ok-text)' : 'var(--status-err-text)',
              }}
            >
              {message.kind === 'ok' ? (
                <CheckCircle2 className="h-4 w-4 shrink-0" aria-hidden="true" />
              ) : (
                <AlertCircle className="h-4 w-4 shrink-0" aria-hidden="true" />
              )}
              <span>{message.text}</span>
            </div>
          )}

          <div className="flex justify-end">
            <button type="submit" disabled={saving} className="apple-btn-primary">
              <Save className="h-4 w-4" aria-hidden="true" />
              {saving
                ? 'Saving…'
                : editingId === 'new' || !editingId
                  ? 'Create Worker'
                  : 'Save Changes'}
            </button>
          </div>
        </form>
      </main>
    </div>
  );
}
