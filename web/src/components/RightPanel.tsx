import { useState } from 'react';
import { Check, Copy, FileCode2, FolderOpen, RefreshCw } from 'lucide-react';
import type { WorkspaceFile, WorkspaceFileContent } from '../types';

interface RightPanelProps {
  files: WorkspaceFile[];
  selectedPath: string | null;
  fileContent: WorkspaceFileContent | null;
  isLoadingFile: boolean;
  onSelectFile: (path: string) => void;
  onRefresh: () => void;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function RightPanel({
  files,
  selectedPath,
  fileContent,
  isLoadingFile,
  onSelectFile,
  onRefresh,
}: RightPanelProps) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    if (!fileContent) return;
    try {
      await navigator.clipboard.writeText(fileContent.content);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // clipboard unavailable
    }
  };

  return (
    <aside
      className="flex h-full min-h-0 w-full flex-col"
      style={{
        background: 'var(--bg-cell)',
        borderLeft: '0.5px solid var(--separator)',
      }}
    >
      {/* Inspector File Tree */}
      <div
        className="flex h-[40%] min-h-[160px] flex-col"
        style={{ borderBottom: '0.5px solid var(--separator)' }}
      >
        <div
          className="flex items-center justify-between px-4 py-2.5"
          style={{ borderBottom: '0.5px solid var(--separator)' }}
        >
          <div
            className="flex items-center gap-2 text-[12px] font-semibold uppercase tracking-[0.02em]"
            style={{ color: 'var(--label-2)' }}
          >
            <FolderOpen className="h-3.5 w-3.5" style={{ color: 'var(--orange)' }} aria-hidden="true" />
            Files ({files.length})
          </div>
          <button
            type="button"
            onClick={onRefresh}
            aria-label="Refresh workspace files"
            className="flex h-8 w-8 items-center justify-center rounded-full transition hover:opacity-80"
            style={{ background: 'var(--fill-2)', color: 'var(--accent-text)' }}
          >
            <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto">
          {files.length === 0 ? (
            <p className="py-8 text-center text-[13px]" style={{ color: 'var(--label-2)' }}>
              No files generated yet.
            </p>
          ) : (
            <div>
              {files.map((f) => {
                const active = f.path === selectedPath;
                return (
                  <button
                    key={f.path}
                    type="button"
                    data-active={active}
                    onClick={() => onSelectFile(f.path)}
                    className="apple-list-row py-2"
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <FileCode2
                        className="h-4 w-4 shrink-0"
                        style={{ color: active ? 'var(--accent-text)' : 'var(--label-2)' }}
                        aria-hidden="true"
                      />
                      <span className="truncate font-mono text-[12px]">{f.path}</span>
                    </span>
                    <span
                      className="shrink-0 text-[11px]"
                      style={{ color: 'var(--label-2)' }}
                    >
                      {formatBytes(f.size)}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>

      {/* Code Viewer */}
      <div className="flex min-h-0 flex-1 flex-col" style={{ background: 'var(--bg-code)' }}>
        <div
          className="flex items-center justify-between gap-2 px-4 py-2"
          style={{
            background: 'var(--bg-cell)',
            borderBottom: '0.5px solid var(--separator)',
          }}
        >
          <span className="truncate font-mono text-[12px] font-medium">
            {selectedPath ?? 'No file selected'}
          </span>
          <button
            type="button"
            disabled={!fileContent}
            onClick={() => void handleCopy()}
            className="apple-btn-tinted min-h-[32px] px-3 text-[12px]"
          >
            {copied ? (
              <>
                <Check className="h-3.5 w-3.5" aria-hidden="true" />
                Copied
              </>
            ) : (
              <>
                <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                Copy
              </>
            )}
          </button>
        </div>

        <div className="flex-1 overflow-auto p-3.5">
          {isLoadingFile ? (
            <p className="text-[13px]" style={{ color: 'var(--label-2)' }}>
              Loading file…
            </p>
          ) : !fileContent ? (
            <p className="text-[13px]" style={{ color: 'var(--label-2)' }}>
              Select a file above to inspect its contents.
            </p>
          ) : (
            <pre className="text-[12px] leading-relaxed">
              <code>
                {fileContent.content.split('\n').map((line, i) => (
                  <div key={i} className="flex">
                    <span
                      className="mr-3 inline-block w-8 select-none text-right"
                      style={{ color: 'var(--label-2)' }}
                    >
                      {i + 1}
                    </span>
                    <span className="whitespace-pre">{line}</span>
                  </div>
                ))}
              </code>
            </pre>
          )}
        </div>
      </div>
    </aside>
  );
}
