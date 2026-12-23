import { useCallback, useEffect, useRef, useState } from 'react';
import {
  BarChart3,
  Bot,
  CheckCircle2,
  LayoutGrid,
  Loader2,
  PanelLeft,
  PanelLeftClose,
  PanelRight,
  PanelRightClose,
  WifiOff,
} from 'lucide-react';
import {
  createRun,
  createWorker,
  deleteWorker,
  getHealthInfo,
  getRun,
  getRunMessages,
  listRunFiles,
  listRuns,
  listWorkers,
  readRunFile,
  resumeRun,
  subscribeRunEvents,
  updateWorker,
} from './api';
import { CenterPanel } from './components/CenterPanel';
import { LeftPanel, type InputMode } from './components/LeftPanel';
import { RightPanel } from './components/RightPanel';
import { SketchCanvas, type SketchCanvasHandle } from './components/SketchCanvas';
import { UsageView } from './components/UsageView';
import { WorkersView } from './components/WorkersView';
import type {
  AgentMessage,
  RunState,
  RunSummary,
  WorkerProfile,
  WorkerProfileInput,
  WorkflowEvent,
  WorkspaceFile,
  WorkspaceFileContent,
} from './types';

type ActiveTab = 'studio' | 'workers' | 'usage';

export default function App() {
  const canvasRef = useRef<SketchCanvasHandle | null>(null);
  const [activeTab, setActiveTab] = useState<ActiveTab>('studio');
  const [inputMode, setInputMode] = useState<InputMode>('upload');
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const [healthy, setHealthy] = useState<boolean | null>(null);
  const [brokerName, setBrokerName] = useState<string>('rabbitmq');
  const [runs, setRuns] = useState<RunSummary[]>([]);
  const [workers, setWorkers] = useState<WorkerProfile[]>([]);
  const [selectedWorkerIds, setSelectedWorkerIds] = useState<string[]>([]);
  const [workersInitialized, setWorkersInitialized] = useState(false);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(null);
  const [activeRun, setActiveRun] = useState<RunState | null>(null);
  const [events, setEvents] = useState<WorkflowEvent[]>([]);
  const [messages, setMessages] = useState<AgentMessage[]>([]);
  const [files, setFiles] = useState<WorkspaceFile[]>([]);
  const [selectedFilePath, setSelectedFilePath] = useState<string | null>(null);
  const [fileContent, setFileContent] = useState<WorkspaceFileContent | null>(null);
  const [isLoadingFile, setIsLoadingFile] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [isResuming, setIsResuming] = useState(false);

  const refreshRuns = useCallback(async () => {
    try {
      const list = await listRuns();
      setRuns(list);
    } catch {
      // backend might be starting up
    }
  }, []);

  const refreshWorkers = useCallback(async () => {
    try {
      const list = await listWorkers();
      setWorkers(list);
      setSelectedWorkerIds((prev) => {
        if (!workersInitialized) {
          setWorkersInitialized(true);
          return list.map((w) => w.id);
        }
        const validIds = new Set(list.map((w) => w.id));
        return prev.filter((id) => validIds.has(id));
      });
    } catch {
      // backend might be starting up
    }
  }, [workersInitialized]);

  const refreshRunState = useCallback(async (runId: string) => {
    try {
      const state = await getRun(runId);
      setActiveRun(state);
    } catch {
      // ignore transient error
    }
  }, []);

  const refreshFiles = useCallback(async (runId: string) => {
    try {
      const list = await listRunFiles(runId);
      setFiles(list);
    } catch {
      // ignore transient error
    }
  }, []);

  useEffect(() => {
    const poll = () => {
      void getHealthInfo().then((info) => {
        setHealthy(info.ok);
        setBrokerName(info.broker);
      });
      void refreshRuns();
    };
    poll();
    void refreshWorkers();
    const timer = setInterval(poll, 5000);
    return () => clearInterval(timer);
  }, [refreshRuns, refreshWorkers]);

  useEffect(() => {
    if (!selectedRunId) return;

    setEvents([]);
    setMessages([]);
    setFiles([]);
    setSelectedFilePath(null);
    setFileContent(null);

    void refreshRunState(selectedRunId);
    void refreshFiles(selectedRunId);
    void getRunMessages(selectedRunId)
      .then((list) => setMessages(list))
      .catch(() => {});

    const source = subscribeRunEvents(selectedRunId, (event) => {
      setEvents((prev) => [...prev, event]);
      if (event.event === 'agent_message_sent') {
        setMessages((prev) => {
          if (prev.some((m) => m.id === event.message.id)) return prev;
          return [...prev, event.message];
        });
      }
      if (
        event.event === 'stage_changed' ||
        event.event === 'task_started' ||
        event.event === 'task_completed' ||
        event.event === 'task_failed' ||
        event.event === 'agent_spawned' ||
        event.event === 'tool_created' ||
        event.event === 'budget_updated' ||
        event.event === 'usage_recorded' ||
        event.event === 'run_finished' ||
        event.event === 'run_resumed'
      ) {
        void refreshRunState(selectedRunId);
        void refreshRuns();
      }
      if (
        event.event === 'tool_invoked' ||
        event.event === 'task_completed' ||
        event.event === 'run_finished'
      ) {
        void refreshFiles(selectedRunId);
      }
    });

    return () => source.close();
  }, [selectedRunId, refreshRunState, refreshFiles, refreshRuns]);

  const handleToggleWorker = (workerId: string) => {
    setSelectedWorkerIds((prev) =>
      prev.includes(workerId) ? prev.filter((id) => id !== workerId) : [...prev, workerId],
    );
  };

  const handleStartRun = async (payload: {
    image: File | null;
    instructions: string;
    workspaceDir: string;
    workerIds: string[];
    maxConcurrency: number;
    maxRetries: number;
    tokenBudget: number;
  }) => {
    setIsSubmitting(true);
    try {
      let imageFile = payload.image;
      if (inputMode === 'draw') {
        if (!canvasRef.current) {
          throw new Error('Drawing canvas is not ready yet.');
        }
        imageFile = await canvasRef.current.exportPng();
      }
      if (!imageFile) {
        throw new Error('No sketch image provided.');
      }

      const { run_id } = await createRun({
        image: imageFile,
        instructions: payload.instructions,
        workspaceDir: payload.workspaceDir,
        workerIds: payload.workerIds,
        maxConcurrency: payload.maxConcurrency,
        maxRetries: payload.maxRetries,
        tokenBudget: payload.tokenBudget,
      });
      await refreshRuns();
      setInputMode('upload');
      setSelectedRunId(run_id);
    } finally {
      setIsSubmitting(false);
    }
  };

  const handleResumeRun = async () => {
    if (!selectedRunId) return;
    setIsResuming(true);
    try {
      await resumeRun(selectedRunId);
      await refreshRunState(selectedRunId);
      await refreshRuns();
    } finally {
      setIsResuming(false);
    }
  };

  const handleSelectFile = async (relPath: string) => {
    if (!selectedRunId) return;
    setSelectedFilePath(relPath);
    setIsLoadingFile(true);
    try {
      const content = await readRunFile(selectedRunId, relPath);
      setFileContent(content);
    } catch {
      setFileContent(null);
    } finally {
      setIsLoadingFile(false);
    }
  };

  const handleCreateWorker = async (input: WorkerProfileInput) => {
    const created = await createWorker(input);
    const list = await listWorkers();
    setWorkers(list);
    setSelectedWorkerIds((prev) => [...prev, created.id]);
  };

  const handleUpdateWorker = async (id: string, input: WorkerProfileInput) => {
    await updateWorker(id, input);
    const list = await listWorkers();
    setWorkers(list);
  };

  const handleDeleteWorker = async (id: string) => {
    await deleteWorker(id);
    const list = await listWorkers();
    setWorkers(list);
    setSelectedWorkerIds((prev) => prev.filter((wid) => wid !== id));
  };

  const studioGridCols =
    sidebarOpen && inspectorOpen
      ? 'lg:grid-cols-[320px_1fr_360px]'
      : sidebarOpen
        ? 'lg:grid-cols-[320px_1fr]'
        : inspectorOpen
          ? 'lg:grid-cols-[1fr_360px]'
          : 'lg:grid-cols-[1fr]';

  return (
    <div
      className="flex h-screen flex-col overflow-hidden"
      style={{ background: 'var(--bg-grouped)', color: 'var(--label)' }}
    >
      {/* Functional Layer: Liquid Glass Toolbar */}
      <header className="apple-glass apple-toolbar z-20 flex shrink-0 flex-wrap items-center justify-between gap-3 px-4 py-2">
        <div className="flex items-center gap-2">
          {activeTab === 'studio' && (
            <button
              type="button"
              className="apple-icon-btn"
              aria-label="Toggle sidebar"
              aria-expanded={sidebarOpen}
              title={sidebarOpen ? 'Hide sidebar' : 'Show sidebar'}
              onClick={() => setSidebarOpen((open) => !open)}
            >
              {sidebarOpen ? (
                <PanelLeftClose className="h-[18px] w-[18px]" aria-hidden="true" />
              ) : (
                <PanelLeft className="h-[18px] w-[18px]" aria-hidden="true" />
              )}
            </button>
          )}
          <img
            src="/logo-icon.png"
            alt="Sketch Agent logo"
            className="h-8 w-8 shrink-0 rounded-[9px] object-cover"
            style={{ border: '0.5px solid var(--glass-border)' }}
          />
          <span className="text-[15px] font-semibold tracking-[-0.015em]">
            Sketch Agent
          </span>
        </div>

        <nav className="apple-segmented" aria-label="Workspace view">
          <button
            type="button"
            aria-pressed={activeTab === 'studio'}
            onClick={() => setActiveTab('studio')}
          >
            <LayoutGrid className="h-3.5 w-3.5" aria-hidden="true" />
            Studio
          </button>
          <button
            type="button"
            aria-pressed={activeTab === 'workers'}
            onClick={() => setActiveTab('workers')}
          >
            <Bot className="h-3.5 w-3.5" aria-hidden="true" />
            Workers &amp; Roles ({workers.length})
          </button>
          <button
            type="button"
            aria-pressed={activeTab === 'usage'}
            onClick={() => setActiveTab('usage')}
          >
            <BarChart3 className="h-3.5 w-3.5" aria-hidden="true" />
            Usage
          </button>
        </nav>

        <div className="flex items-center gap-2">
          <div
            className="inline-flex items-center gap-1.5 rounded-full px-3 py-1 text-[12px] font-medium"
            style={{
              background:
                healthy === true
                  ? 'var(--status-ok-bg)'
                  : healthy === false
                    ? 'var(--status-err-bg)'
                    : 'var(--status-neutral-bg)',
              color:
                healthy === true
                  ? 'var(--status-ok-text)'
                  : healthy === false
                    ? 'var(--status-err-text)'
                    : 'var(--status-neutral-text)',
            }}
          >
            {healthy === true && <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" />}
            {healthy === false && <WifiOff className="h-3.5 w-3.5" aria-hidden="true" />}
            {healthy === null && <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />}
            <span>
              {healthy === true
                ? `Connected · ${brokerName}`
                : healthy === false
                  ? 'API Offline'
                  : 'Connecting…'}
            </span>
          </div>
          {activeTab === 'studio' && (
            <button
              type="button"
              className="apple-icon-btn"
              aria-label="Toggle files inspector"
              aria-expanded={inspectorOpen}
              title={inspectorOpen ? 'Hide files inspector' : 'Show files inspector'}
              onClick={() => setInspectorOpen((open) => !open)}
            >
              {inspectorOpen ? (
                <PanelRightClose className="h-[18px] w-[18px]" aria-hidden="true" />
              ) : (
                <PanelRight className="h-[18px] w-[18px]" aria-hidden="true" />
              )}
            </button>
          )}
        </div>
      </header>

      {/* Content + Sidebar Layout */}
      {activeTab === 'workers' ? (
        <WorkersView
          workers={workers}
          onCreate={handleCreateWorker}
          onUpdate={handleUpdateWorker}
          onDelete={handleDeleteWorker}
        />
      ) : activeTab === 'usage' ? (
        <UsageView
          onOpenRun={(runId) => {
            setInputMode('upload');
            setSelectedRunId(runId);
            setActiveTab('studio');
          }}
        />
      ) : (
        <div
          className={`grid min-h-0 flex-1 grid-cols-1 overflow-y-auto ${studioGridCols} lg:overflow-hidden`}
        >
          {sidebarOpen && (
            <LeftPanel
              runs={runs}
              workers={workers}
              selectedWorkerIds={selectedWorkerIds}
              onToggleWorker={handleToggleWorker}
              inputMode={inputMode}
              onInputModeChange={setInputMode}
              selectedRunId={selectedRunId}
              isSubmitting={isSubmitting}
              onSelectRun={(id) => {
                setInputMode('upload');
                setSelectedRunId(id);
              }}
              onStartRun={handleStartRun}
            />
          )}
          {inputMode === 'draw' ? (
            <main className="flex h-full min-h-[480px] flex-col gap-2.5 p-4 lg:min-h-0">
              <div className="flex items-center justify-between px-1">
                <h1 className="text-[15px] font-semibold tracking-[-0.01em]">
                  Architecture Canvas
                </h1>
                <span className="text-[12px]" style={{ color: 'var(--label-2)' }}>
                  Exports as PNG on Start Run
                </span>
              </div>
              <div className="min-h-0 flex-1">
                <SketchCanvas ref={canvasRef} />
              </div>
            </main>
          ) : (
            <CenterPanel
              run={activeRun}
              events={events}
              messages={messages}
              brokerName={brokerName}
              isResuming={isResuming}
              onResume={handleResumeRun}
            />
          )}
          {inspectorOpen && (
            <RightPanel
              files={files}
              selectedPath={selectedFilePath}
              fileContent={fileContent}
              isLoadingFile={isLoadingFile}
              onSelectFile={(p) => void handleSelectFile(p)}
              onRefresh={() => {
                if (selectedRunId) void refreshFiles(selectedRunId);
              }}
            />
          )}
        </div>
      )}
    </div>
  );
}
