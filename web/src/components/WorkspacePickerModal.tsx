import { useCallback, useEffect, useState } from 'react';
import {
  AlertCircle,
  ArrowUp,
  ChevronRight,
  Folder,
  FolderOpen,
  FolderPlus,
  Loader2,
  X,
} from 'lucide-react';
import { browseWorkspaces, createWorkspaceDir } from '../api';
import type { WorkspaceBrowseResponse } from '../types';

interface WorkspacePickerModalProps {
  open: boolean;
  initialPath: string;
  onClose: () => void;
  onSelect: (path: string) => void;
}

function parentPathOf(rel: string): string {
  const parts = rel.split('/').filter(Boolean);
  parts.pop();
  return parts.join('/');
}

export function WorkspacePickerModal({
  open,
  initialPath,
  onClose,
  onSelect,
}: WorkspacePickerModalProps) {
  const [data, setData] = useState<WorkspaceBrowseResponse | null>(null);
  const [currentPath, setCurrentPath] = useState('');
  const [newFolderName, setNewFolderName] = useState('');
  const [loading, setLoading] = useState(false);
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadDir = useCallback(async (target: string) => {
    setLoading(true);
    setError(null);
    try {
      const resp = await browseWorkspaces(target);
      setData(resp);
      setCurrentPath(resp.current_path);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to list directories.');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    setNewFolderName('');
    void loadDir(initialPath.startsWith('/') ? '' : initialPath);
  }, [open, initialPath, loadDir]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [open, onClose]);

  if (!open) return null;

  const breadcrumbs = currentPath.split('/').filter(Boolean);
  const rootLabel = data?.host_root || data?.root || 'workspaces';

  const handleCreateFolder = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = newFolderName.trim().replace(/^\/+|\/+$/g, '');
    if (!trimmed) return;
    if (trimmed.includes('..')) {
      setError('Folder name cannot contain ".."');
      return;
    }
    const target = currentPath ? `${currentPath}/${trimmed}` : trimmed;
    setCreating(true);
    setError(null);
    try {
      await createWorkspaceDir(target);
      setNewFolderName('');
      await loadDir(target);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to create folder.');
    } finally {
      setCreating(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ background: 'rgba(0, 0, 0, 0.42)' }}
      role="dialog"
      aria-modal="true"
      aria-labelledby="workspace-picker-title"
      onClick={onClose}
    >
      <div
        className="apple-card flex max-h-[82vh] w-full max-w-lg flex-col overflow-hidden shadow-xl"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div
          className="flex items-center justify-between px-4 py-3"
          style={{ borderBottom: '0.5px solid var(--separator)' }}
        >
          <div className="flex items-center gap-2">
            <FolderOpen className="h-4 w-4" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
            <h2 id="workspace-picker-title" className="text-[15px] font-semibold">
              Choose Project Directory
            </h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close directory picker"
            className="apple-icon-btn"
          >
            <X className="h-4 w-4" aria-hidden="true" />
          </button>
        </div>

        {/* Breadcrumb Bar */}
        <div
          className="flex flex-wrap items-center gap-1 px-4 py-2 text-[12px]"
          style={{ background: 'var(--bg-2)', borderBottom: '0.5px solid var(--separator)' }}
        >
          <button
            type="button"
            onClick={() => void loadDir('')}
            className="rounded px-1.5 py-0.5 font-mono font-medium hover:underline"
            style={{ color: currentPath ? 'var(--accent-text)' : 'var(--label)' }}
            title={rootLabel}
          >
            {rootLabel}
          </button>
          {breadcrumbs.map((segment, idx) => {
            const pathUpTo = breadcrumbs.slice(0, idx + 1).join('/');
            const isLast = idx === breadcrumbs.length - 1;
            return (
              <span key={pathUpTo} className="flex items-center gap-1">
                <ChevronRight className="h-3 w-3" style={{ color: 'var(--label-3)' }} aria-hidden="true" />
                <button
                  type="button"
                  onClick={() => void loadDir(pathUpTo)}
                  className="rounded px-1 py-0.5 font-mono hover:underline"
                  style={{
                    color: isLast ? 'var(--label)' : 'var(--accent-text)',
                    fontWeight: isLast ? 600 : 400,
                  }}
                >
                  {segment}
                </button>
              </span>
            );
          })}
          {currentPath && (
            <button
              type="button"
              onClick={() => void loadDir(parentPathOf(currentPath))}
              className="ml-auto inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium"
              style={{ background: 'var(--fill-2)', color: 'var(--label)' }}
            >
              <ArrowUp className="h-3 w-3" aria-hidden="true" />
              Up
            </button>
          )}
        </div>

        {/* New Folder Form */}
        <form
          onSubmit={handleCreateFolder}
          className="flex items-center gap-2 px-4 py-2.5"
          style={{ borderBottom: '0.5px solid var(--separator)' }}
        >
          <input
            type="text"
            value={newFolderName}
            onChange={(e) => setNewFolderName(e.target.value)}
            placeholder="New folder name (e.g. my-app)"
            aria-label="New folder name"
            className="apple-field min-h-[36px] flex-1 px-3 font-mono text-[12px]"
          />
          <button
            type="submit"
            disabled={creating || !newFolderName.trim()}
            className="apple-btn-tinted shrink-0"
          >
            {creating ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
            ) : (
              <FolderPlus className="h-3.5 w-3.5" aria-hidden="true" />
            )}
            Create
          </button>
        </form>

        {/* Directory Listing */}
        <div className="apple-scroll min-h-[200px] flex-1 overflow-y-auto p-3">
          {error && (
            <div
              role="alert"
              className="mb-2 flex items-start gap-2 rounded-[10px] px-3 py-2 text-[12px]"
              style={{ background: 'var(--status-err-bg)', color: 'var(--status-err-text)' }}
            >
              <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
              <span>{error}</span>
            </div>
          )}

          {loading ? (
            <div className="flex items-center justify-center gap-2 py-12 text-[13px]" style={{ color: 'var(--label-2)' }}>
              <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
              Loading folders…
            </div>
          ) : data && data.entries.length === 0 ? (
            <p className="py-10 text-center text-[13px]" style={{ color: 'var(--label-2)' }}>
              No subfolders here yet. Create a folder above or use this directory.
            </p>
          ) : (
            <div className="apple-list">
              {(data?.entries ?? []).map((entry) => (
                <div key={entry.path} className="apple-list-row py-2">
                  <button
                    type="button"
                    onClick={() => void loadDir(entry.path)}
                    className="flex min-w-0 flex-1 items-center gap-2.5 text-left"
                  >
                    <Folder className="h-4 w-4 shrink-0" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
                    <div className="min-w-0">
                      <p className="truncate font-mono text-[13px] font-medium">{entry.name}</p>
                      <p className="text-[11px]" style={{ color: 'var(--label-2)' }}>
                        {entry.file_count} item(s)
                      </p>
                    </div>
                  </button>
                  <div className="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => void loadDir(entry.path)}
                      className="rounded-full px-2.5 py-1 text-[11px] font-medium"
                      style={{ background: 'var(--fill-2)', color: 'var(--label)' }}
                    >
                      Open
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        onSelect(entry.path);
                        onClose();
                      }}
                      className="rounded-full px-2.5 py-1 text-[11px] font-semibold"
                      style={{ background: 'var(--status-info-bg)', color: 'var(--status-info-text)' }}
                    >
                      Select
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Footer */}
        <div
          className="flex flex-wrap items-center justify-between gap-2 px-4 py-3"
          style={{ background: 'var(--bg-2)', borderTop: '0.5px solid var(--separator)' }}
        >
          <span
            className="min-w-0 truncate font-mono text-[11px]"
            style={{ color: 'var(--label-2)' }}
            title={currentPath || rootLabel}
          >
            Selected: {currentPath || '(root)'}
          </span>
          <div className="flex shrink-0 items-center gap-2">
            <button type="button" onClick={onClose} className="apple-btn-tinted">
              Cancel
            </button>
            <button
              type="button"
              onClick={() => {
                onSelect(currentPath);
                onClose();
              }}
              className="apple-btn-primary min-h-[36px] px-4 text-[13px]"
            >
              Use This Folder
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
