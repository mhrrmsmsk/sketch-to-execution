import { useEffect, useRef, useState } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  Folder,
  ListChecks,
  Loader2,
  Network,
  RotateCcw,
  Terminal,
  Wrench,
} from 'lucide-react';
import { AgentFlowDiagram } from './AgentFlowDiagram';
import type { AgentMessage, RunStage, RunState, TaskStatus, WorkflowEvent } from '../types';

interface CenterPanelProps {
  run: RunState | null;
  events: WorkflowEvent[];
  messages: AgentMessage[];
  brokerName: string;
  isResuming: boolean;
  onResume: () => Promise<void>;
}

const PIPELINE_STEPS: { label: string; stages: RunStage[] }[] = [
  { label: 'Ingested', stages: ['ingested'] },
  {
    label: 'Formalizing',
    stages: ['formalizing', 'formalized', 'deriving_requirements', 'requirements_derived'],
  },
  { label: 'Planning', stages: ['planning', 'planned', 'replanning'] },
  { label: 'Executing', stages: ['executing', 'verifying'] },
  { label: 'Completed', stages: ['completed'] },
];

function stepIndexForStage(stage: RunStage): number {
  const idx = PIPELINE_STEPS.findIndex((s) => s.stages.includes(stage));
  if (idx >= 0) return idx;
  if (stage === 'failed' || stage === 'cancelled') return 3;
  return 0;
}

function taskBadgeTokens(status: TaskStatus): { bg: string; fg: string } {
  switch (status) {
    case 'completed':
      return { bg: 'var(--status-ok-bg)', fg: 'var(--status-ok-text)' };
    case 'running':
      return { bg: 'var(--status-warn-bg)', fg: 'var(--status-warn-text)' };
    case 'failed':
      return { bg: 'var(--status-err-bg)', fg: 'var(--status-err-text)' };
    default:
      return { bg: 'var(--status-neutral-bg)', fg: 'var(--status-neutral-text)' };
  }
}

function formatEventLine(ev: WorkflowEvent): { tag: string; color: string; text: string } {
  switch (ev.event) {
    case 'run_started':
      return { tag: 'START', color: 'var(--status-info-text)', text: `workspace ${ev.workspace_dir}` };
    case 'run_resumed':
      return { tag: 'RESUME', color: 'var(--status-role-text)', text: `resumed at ${ev.stage}` };
    case 'stage_changed':
      return { tag: 'STAGE', color: 'var(--accent-text)', text: `${ev.from} → ${ev.to}` };
    case 'task_started':
      return {
        tag: 'TASK',
        color: 'var(--status-warn-text)',
        text: `${ev.task_id} started (attempt ${ev.attempt})`,
      };
    case 'task_completed':
      return {
        tag: 'DONE',
        color: 'var(--status-ok-text)',
        text: `${ev.task_id} completed (attempt ${ev.attempt})`,
      };
    case 'task_failed':
      return { tag: 'FAIL', color: 'var(--status-err-text)', text: `${ev.task_id}: ${ev.error}` };
    case 'tool_invoked': {
      const scope = ev.task_id ?? 'system';
      const detail = ev.error ? ` — ${ev.error.slice(0, 140)}` : '';
      return {
        tag: ev.success ? 'TOOL' : 'TOOL!',
        color: ev.success ? 'var(--status-info-text)' : 'var(--status-err-text)',
        text: `${ev.tool_name} (${scope}) → ${ev.success ? 'ok' : 'err'} ${ev.duration_ms}ms${detail}`,
      };
    }
    case 'verification_finished':
      return {
        tag: ev.passed ? 'VERIFY' : 'VERIFY!',
        color: ev.passed ? 'var(--status-ok-text)' : 'var(--status-warn-text)',
        text: `${ev.passed ? 'PASSED' : 'FAILED'} (retry ${ev.retry_count}): ${ev.feedback}`,
      };
    case 'budget_updated':
      return {
        tag: 'TOKENS',
        color: 'var(--label-2)',
        text: `${ev.usage.total_tokens.toLocaleString()} / ${ev.max_tokens.toLocaleString()}`,
      };
    case 'agent_message_sent':
      return {
        tag: 'MSG',
        color: 'var(--status-info-text)',
        text: `${ev.message.from_agent} → ${ev.message.to_agent} [${ev.message.topic}]: ${ev.message.summary}`,
      };
    case 'agent_spawned':
      return {
        tag: 'SPAWN',
        color: 'var(--status-role-text)',
        text: `${ev.name} (${ev.role_key})${ev.is_dynamic ? ' [dynamic]' : ''}`,
      };
    case 'tool_created':
      return {
        tag: 'NEWTOOL',
        color: 'var(--status-role-text)',
        text: `${ev.tool_name} (${ev.command})`,
      };
    case 'usage_recorded':
      return {
        tag: 'COST',
        color: 'var(--status-ok-text)',
        text: `${ev.record.agent_name}: ${ev.record.total_tokens} tok ($${ev.record.cost_usd.toFixed(6)})`,
      };
    case 'run_finished':
      return {
        tag: 'END',
        color: ev.stage === 'completed' ? 'var(--status-ok-text)' : 'var(--status-err-text)',
        text: ev.message ? `${ev.stage}: ${ev.message}` : ev.stage,
      };
  }
}

export function CenterPanel({
  run,
  events,
  messages,
  brokerName,
  isResuming,
  onResume,
}: CenterPanelProps) {
  const [viewMode, setViewMode] = useState<'flow' | 'tasks'>('flow');
  const logEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    logEndRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [events.length]);

  if (!run) {
    return (
      <main className="flex h-full flex-col items-center justify-center p-8 text-center">
        <img
          src="/logo-full.png"
          alt="Sketch Agent"
          className="mb-5 h-32 w-32 rounded-[24px] object-cover shadow-sm"
          style={{ border: '0.5px solid var(--separator)' }}
        />
        <h1 className="text-[20px] font-semibold tracking-[-0.01em]">
          Select or Start a Run
        </h1>
        <p className="mt-1.5 max-w-sm text-[14px] leading-relaxed" style={{ color: 'var(--label-2)' }}>
          Upload a sketch or draw directly on the canvas to formalize specifications, execute
          parallel role-assigned tasks, and inspect generated files.
        </p>
      </main>
    );
  }

  const currentStep = stepIndexForStage(run.stage);
  const pct =
    run.budget.max_total_tokens > 0
      ? Math.min(100, (run.token_usage.total_tokens / run.budget.max_total_tokens) * 100)
      : 0;
  const canResume = run.stage === 'failed' || run.stage === 'cancelled';

  return (
    <main className="flex h-full min-h-0 flex-col gap-4 overflow-hidden p-4">
      {/* Run Overview Card (Opaque Content Layer) */}
      <section className="apple-card p-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <h1 className="truncate font-mono text-[15px] font-semibold">{run.run_id}</h1>
              <span
                className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[12px] font-medium"
                style={{
                  background:
                    run.stage === 'completed'
                      ? 'var(--status-ok-bg)'
                      : canResume
                        ? 'var(--status-err-bg)'
                        : 'var(--status-info-bg)',
                  color:
                    run.stage === 'completed'
                      ? 'var(--status-ok-text)'
                      : canResume
                        ? 'var(--status-err-text)'
                        : 'var(--status-info-text)',
                }}
              >
                {run.stage === 'completed' && <CheckCircle2 className="h-3 w-3" aria-hidden="true" />}
                {canResume && <AlertCircle className="h-3 w-3" aria-hidden="true" />}
                {!canResume && run.stage !== 'completed' && (
                  <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />
                )}
                {run.stage}
              </span>
            </div>
            {run.instructions && (
              <p className="mt-1 text-[13px]" style={{ color: 'var(--label-2)' }}>
                <span className="font-medium" style={{ color: 'var(--label)' }}>
                  Target Stack:
                </span>{' '}
                {run.instructions}
              </p>
            )}
            <p
              className="mt-0.5 flex items-center gap-1.5 font-mono text-[11px]"
              style={{ color: 'var(--label-2)' }}
              title={run.workspace_dir}
            >
              <Folder className="h-3 w-3 shrink-0" aria-hidden="true" />
              <span className="truncate">{run.workspace_dir}</span>
            </p>
          </div>

          {canResume && (
            <button
              type="button"
              disabled={isResuming}
              onClick={() => void onResume()}
              className="apple-btn-tinted"
            >
              <RotateCcw className="h-3.5 w-3.5" aria-hidden="true" />
              {isResuming ? 'Resuming…' : 'Resume Run'}
            </button>
          )}
        </div>

        {/* Stage Progress Stepper */}
        <div className="mt-5 flex items-center gap-2">
          {PIPELINE_STEPS.map((step, i) => {
            const done = run.stage === 'completed' || i < currentStep;
            const active = run.stage !== 'completed' && i === currentStep;
            const failed = canResume && active;
            return (
              <div key={step.label} className="flex flex-1 flex-col gap-1.5">
                <div
                  className={`h-1.5 rounded-full transition-all ${active && !failed ? 'animate-pulse' : ''}`}
                  style={{
                    background: done
                      ? 'var(--green)'
                      : failed
                        ? 'var(--red)'
                        : active
                          ? 'var(--accent)'
                          : 'var(--fill)',
                  }}
                />
                <span
                  className="text-center text-[11px] font-medium"
                  style={{
                    color: done
                      ? 'var(--status-ok-text)'
                      : failed
                        ? 'var(--status-err-text)'
                        : active
                          ? 'var(--accent-text)'
                          : 'var(--label-2)',
                  }}
                >
                  {step.label}
                </span>
              </div>
            );
          })}
        </div>

        {/* Token Budget & Cost Bar */}
        <div className="mt-4">
          <div className="mb-1.5 flex items-center justify-between text-[12px]">
            <span style={{ color: 'var(--label-2)' }}>Token Budget &amp; Cost</span>
            <span className="font-mono font-medium">
              {run.token_usage.total_tokens.toLocaleString()} /{' '}
              {run.budget.max_total_tokens.toLocaleString()} ({pct.toFixed(1)}%) · $
              {(run.total_cost_usd ?? 0).toFixed(4)}
            </span>
          </div>
          <div className="h-2 overflow-hidden rounded-full" style={{ background: 'var(--fill)' }}>
            <div
              className="h-full rounded-full transition-all"
              style={{
                width: `${pct}%`,
                background: pct >= 90 ? 'var(--red)' : pct >= 70 ? 'var(--orange)' : 'var(--accent)',
              }}
            />
          </div>
        </div>

        <div className="mt-4 flex flex-wrap items-center justify-between gap-2">
          <div className="apple-segmented" role="group" aria-label="Center view mode">
            <button
              type="button"
              aria-pressed={viewMode === 'flow'}
              onClick={() => setViewMode('flow')}
            >
              <Network className="h-3.5 w-3.5" aria-hidden="true" />
              Live Agent Flow
            </button>
            <button
              type="button"
              aria-pressed={viewMode === 'tasks'}
              onClick={() => setViewMode('tasks')}
            >
              <ListChecks className="h-3.5 w-3.5" aria-hidden="true" />
              Tasks &amp; Logs
            </button>
          </div>
          <span className="text-[11px]" style={{ color: 'var(--label-2)' }}>
            {messages.length} broker messages · {run.dynamic_tools?.length ?? 0} custom tools
          </span>
        </div>

        {run.error_message && (
          <div
            role="alert"
            className="mt-3 flex items-start gap-2 rounded-[12px] px-3 py-2.5 text-[13px]"
            style={{ background: 'var(--status-err-bg)', color: 'var(--status-err-text)' }}
          >
            <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
            <span className="break-words">{run.error_message}</span>
          </div>
        )}
      </section>

      {viewMode === 'flow' ? (
        <AgentFlowDiagram run={run} messages={messages} brokerName={brokerName} />
      ) : (
        <>
          {/* Execution DAG Card */}
          <section className="apple-card flex min-h-0 flex-[1.2] flex-col p-4">
        <div className="mb-3 flex items-center justify-between px-1">
          <div className="flex items-center gap-2 text-[12px] font-semibold uppercase tracking-[0.02em]" style={{ color: 'var(--label-2)' }}>
            <Wrench className="h-3.5 w-3.5" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
            Execution DAG ({run.plan?.tasks.length ?? 0} tasks)
          </div>
          <span className="text-[12px]" style={{ color: 'var(--label-2)' }}>
            Retries: {run.retry_count}/{run.budget.max_retries}
          </span>
        </div>

        {!run.plan ? (
          <p
            className="flex flex-1 items-center justify-center text-[13px]"
            style={{ color: 'var(--label-2)' }}
          >
            Waiting for PlannerAgent to produce task DAG…
          </p>
        ) : (
          <div className="grid flex-1 grid-cols-1 gap-2.5 overflow-y-auto pr-1 xl:grid-cols-2">
            {run.plan.tasks.map((node) => {
              const tState = run.tasks[node.id];
              const status: TaskStatus = tState?.status ?? 'pending';
              const badge = taskBadgeTokens(status);
              return (
                <div key={node.id} className="apple-tile flex flex-col justify-between p-3.5">
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-1.5">
                        <span className="font-mono text-[13px] font-semibold">{node.id}</span>
                        {node.assigned_role && (
                          <span
                            className="truncate rounded-full px-2 py-0.5 font-mono text-[11px] font-medium"
                            style={{
                              background: 'var(--status-role-bg)',
                              color: 'var(--status-role-text)',
                            }}
                          >
                            {node.assigned_role}
                          </span>
                        )}
                      </div>
                      <span
                        className="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium"
                        style={{ background: badge.bg, color: badge.fg }}
                      >
                        {status === 'running' && (
                          <Loader2 className="h-2.5 w-2.5 animate-spin" aria-hidden="true" />
                        )}
                        {status === 'completed' && (
                          <CheckCircle2 className="h-2.5 w-2.5" aria-hidden="true" />
                        )}
                        {status === 'failed' && (
                          <AlertCircle className="h-2.5 w-2.5" aria-hidden="true" />
                        )}
                        {status}
                      </span>
                    </div>
                    <p className="mt-1.5 text-[13px] font-semibold">{node.title}</p>
                    <p
                      className="mt-0.5 line-clamp-2 text-[12px] leading-snug"
                      style={{ color: 'var(--label-2)' }}
                    >
                      {node.description}
                    </p>
                  </div>

                  <div className="mt-2.5 space-y-1">
                    {node.dependencies.length > 0 && (
                      <p className="text-[11px]" style={{ color: 'var(--label-2)' }}>
                        deps: <span className="font-mono">{node.dependencies.join(', ')}</span>
                      </p>
                    )}
                    {tState?.error && (
                      <p
                        className="truncate rounded-[8px] px-2 py-1 text-[11px]"
                        style={{
                          background: 'var(--status-err-bg)',
                          color: 'var(--status-err-text)',
                        }}
                      >
                        {tState.error}
                      </p>
                    )}
                    {!tState?.error && tState?.output && (
                      <p
                        className="truncate text-[11px] font-medium"
                        style={{ color: 'var(--status-ok-text)' }}
                      >
                        {tState.output}
                      </p>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </section>

      {/* Live SSE Log Stream Card */}
      <section className="apple-card flex min-h-0 flex-1 flex-col overflow-hidden">
        <div
          className="flex items-center justify-between px-4 py-2.5"
          style={{ borderBottom: '0.5px solid var(--separator)' }}
        >
          <div
            className="flex items-center gap-2 text-[12px] font-semibold uppercase tracking-[0.02em]"
            style={{ color: 'var(--label-2)' }}
          >
            <Terminal className="h-3.5 w-3.5" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
            Live Event Stream
          </div>
          <span className="text-[12px]" style={{ color: 'var(--label-2)' }}>
            {events.length} events
          </span>
        </div>
        <div
          className="flex-1 overflow-y-auto p-3 font-mono text-[12px] leading-relaxed"
          style={{ background: 'var(--bg-code)' }}
        >
          {events.length === 0 ? (
            <p style={{ color: 'var(--label-2)' }}>Waiting for SSE events…</p>
          ) : (
            events.map((ev, i) => {
              const formatted = formatEventLine(ev);
              return (
                <div
                  key={i}
                  className="flex gap-2.5 py-1"
                  style={{ borderBottom: '0.5px solid var(--separator)' }}
                >
                  <span className="w-16 shrink-0 font-semibold" style={{ color: formatted.color }}>
                    [{formatted.tag}]
                  </span>
                  <span className="break-all">{formatted.text}</span>
                </div>
              );
            })
          )}
          <div ref={logEndRef} />
        </div>
      </section>
        </>
      )}
    </main>
  );
}
