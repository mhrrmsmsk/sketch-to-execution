import { useMemo, useState } from 'react';
import {
  ArrowRight,
  Bot,
  Brain,
  CheckCircle2,
  ClipboardList,
  Cpu,
  Eye,
  Filter,
  Loader2,
  MessageSquare,
  ShieldCheck,
  Sparkles,
  Wrench,
  XCircle,
} from 'lucide-react';
import type { AgentMessage, RunStage, RunState } from '../types';

interface AgentFlowDiagramProps {
  run: RunState;
  messages: AgentMessage[];
  brokerName: string;
}

type NodeStatus = 'idle' | 'active' | 'done' | 'error';

interface FlowNode {
  id: string;
  label: string;
  subtitle: string;
  status: NodeStatus;
  isDynamic?: boolean;
  icon: typeof Eye;
  msgCount: number;
}

function statusColors(status: NodeStatus): { bg: string; border: string; badgeBg: string; badgeFg: string; label: string } {
  switch (status) {
    case 'active':
      return {
        bg: 'var(--status-info-bg)',
        border: 'var(--accent)',
        badgeBg: 'var(--status-info-bg)',
        badgeFg: 'var(--status-info-text)',
        label: 'Running',
      };
    case 'done':
      return {
        bg: 'var(--bg-cell)',
        border: 'var(--green)',
        badgeBg: 'var(--status-ok-bg)',
        badgeFg: 'var(--status-ok-text)',
        label: 'Done',
      };
    case 'error':
      return {
        bg: 'var(--status-err-bg)',
        border: 'var(--red)',
        badgeBg: 'var(--status-err-bg)',
        badgeFg: 'var(--status-err-text)',
        label: 'Error',
      };
    default:
      return {
        bg: 'var(--bg-2)',
        border: 'var(--separator)',
        badgeBg: 'var(--status-neutral-bg)',
        badgeFg: 'var(--status-neutral-text)',
        label: 'Idle',
      };
  }
}

function stageDone(stage: RunStage, completedStages: RunStage[]): boolean {
  return completedStages.includes(stage);
}

export function AgentFlowDiagram({ run, messages, brokerName }: AgentFlowDiagramProps) {
  const [selectedNode, setSelectedNode] = useState<string | null>(null);

  const countFor = useMemo(() => {
    const map = new Map<string, number>();
    for (const msg of messages) {
      map.set(msg.from_agent, (map.get(msg.from_agent) ?? 0) + 1);
      map.set(msg.to_agent, (map.get(msg.to_agent) ?? 0) + 1);
    }
    return map;
  }, [messages]);

  const activeEdge = useMemo(() => {
    const last = messages[messages.length - 1];
    if (!last || run.stage === 'completed' || run.stage === 'failed' || run.stage === 'cancelled') {
      return null;
    }
    return { from: last.from_agent, to: last.to_agent, topic: last.topic };
  }, [messages, run.stage]);

  const formalizerStatus: NodeStatus =
    run.stage === 'formalizing'
      ? 'active'
      : stageDone(run.stage, [
            'formalized',
            'deriving_requirements',
            'requirements_derived',
            'planning',
            'planned',
            'executing',
            'verifying',
            'replanning',
            'completed',
          ])
        ? 'done'
        : run.stage === 'failed'
          ? 'error'
          : 'idle';

  const baStatus: NodeStatus =
    run.stage === 'deriving_requirements'
      ? 'active'
      : run.requirements ||
          stageDone(run.stage, [
            'requirements_derived',
            'planning',
            'planned',
            'executing',
            'verifying',
            'replanning',
            'completed',
          ])
        ? 'done'
        : 'idle';

  const plannerStatus: NodeStatus =
    run.stage === 'planning' || run.stage === 'replanning'
      ? 'active'
      : run.plan
        ? 'done'
        : 'idle';

  const orchestratorStatus: NodeStatus =
    run.stage === 'executing' || run.stage === 'planned'
      ? 'active'
      : run.stage === 'completed'
        ? 'done'
        : run.stage === 'failed'
          ? 'error'
          : 'idle';

  const toolCreatorStatus: NodeStatus =
    run.dynamic_tools && run.dynamic_tools.length > 0
      ? 'done'
      : run.orchestrator_initialized
        ? 'done'
        : run.stage === 'planned'
          ? 'active'
          : 'idle';

  const toolManagerStatus: NodeStatus =
    run.stage === 'executing'
      ? 'active'
      : (run.dynamic_tools?.length ?? 0) > 0 || run.stage === 'completed'
        ? 'done'
        : 'idle';

  const verifierStatus: NodeStatus =
    run.stage === 'verifying'
      ? 'active'
      : run.last_verification
        ? run.last_verification.passed
          ? 'done'
          : 'error'
        : 'idle';

  const pipelineNodes: FlowNode[] = [
    {
      id: 'formalizer',
      label: 'Formalizer',
      subtitle: 'VLM Sketch Analysis',
      status: formalizerStatus,
      icon: Eye,
      msgCount: countFor.get('formalizer') ?? 0,
    },
    {
      id: 'business_analyst',
      label: 'Business Analyst',
      subtitle: 'Reqs & Environment',
      status: baStatus,
      icon: ClipboardList,
      msgCount: countFor.get('business_analyst') ?? 0,
    },
    {
      id: 'planner',
      label: 'Planner',
      subtitle: 'Task DAG Builder',
      status: plannerStatus,
      icon: Cpu,
      msgCount: countFor.get('planner') ?? 0,
    },
    {
      id: 'orchestrator',
      label: 'Orchestrator',
      subtitle: 'Main Brain',
      status: orchestratorStatus,
      icon: Brain,
      msgCount: countFor.get('orchestrator') ?? 0,
    },
  ];

  const workerNodes: FlowNode[] = useMemo(() => {
    const roleSet = new Map<string, { label: string; isDynamic: boolean }>();
    for (const wp of run.worker_profiles ?? []) {
      roleSet.set(wp.role_key, { label: wp.name, isDynamic: Boolean(wp.is_dynamic) });
    }
    for (const task of run.plan?.tasks ?? []) {
      const role = task.assigned_role ?? 'default';
      if (!roleSet.has(role)) {
        roleSet.set(role, {
          label: role === 'default' ? 'Default Worker' : role,
          isDynamic: false,
        });
      }
    }
    if (roleSet.size === 0) {
      roleSet.set('default', { label: 'Default Worker', isDynamic: false });
    }

    return Array.from(roleSet.entries()).map(([roleKey, meta]) => {
      const tasksForRole = (run.plan?.tasks ?? []).filter(
        (t) => (t.assigned_role ?? 'default') === roleKey,
      );
      const states = tasksForRole.map((t) => run.tasks[t.id]?.status ?? 'pending');
      let status: NodeStatus = 'idle';
      let subtitle = `${tasksForRole.length} task(s)`;
      const runningTask = tasksForRole.find((t) => run.tasks[t.id]?.status === 'running');
      if (runningTask) {
        status = 'active';
        subtitle = `Running ${runningTask.id}`;
      } else if (states.some((s) => s === 'failed')) {
        status = 'error';
        subtitle = 'Task failed';
      } else if (tasksForRole.length > 0 && states.every((s) => s === 'completed')) {
        status = 'done';
        subtitle = `${tasksForRole.length} done`;
      }
      const id = `worker:${roleKey}`;
      return {
        id,
        label: meta.label,
        subtitle,
        status,
        isDynamic: meta.isDynamic,
        icon: Bot,
        msgCount: countFor.get(id) ?? 0,
      };
    });
  }, [run, countFor]);

  const serviceNodes: FlowNode[] = [
    {
      id: 'tool_creator',
      label: 'Tool Creator',
      subtitle: `${run.dynamic_tools?.length ?? 0} tool(s) built`,
      status: toolCreatorStatus,
      icon: Sparkles,
      msgCount: countFor.get('tool_creator') ?? 0,
    },
    {
      id: 'tool_manager',
      label: 'Tool Manager',
      subtitle: 'Sandbox Actor',
      status: toolManagerStatus,
      icon: Wrench,
      msgCount: countFor.get('tool_manager') ?? 0,
    },
    {
      id: 'verifier',
      label: 'Verification Agent',
      subtitle: run.last_verification
        ? run.last_verification.passed
          ? 'Passed'
          : 'Needs retry'
        : 'Checks + Judge',
      status: verifierStatus,
      icon: ShieldCheck,
      msgCount: countFor.get('verifier') ?? 0,
    },
  ];

  const filteredMessages = useMemo(() => {
    if (!selectedNode) return [...messages].reverse();
    return messages
      .filter((m) => m.from_agent === selectedNode || m.to_agent === selectedNode)
      .reverse();
  }, [messages, selectedNode]);

  const renderNodeCard = (node: FlowNode) => {
    const colors = statusColors(node.status);
    const Icon = node.icon;
    const isSelected = selectedNode === node.id;
    const isInActiveEdge =
      activeEdge && (activeEdge.from === node.id || activeEdge.to === node.id);

    return (
      <button
        key={node.id}
        type="button"
        onClick={() => setSelectedNode((prev) => (prev === node.id ? null : node.id))}
        className="flex min-w-0 flex-col gap-1.5 rounded-[14px] p-3 text-left transition-all"
        style={{
          background: colors.bg,
          border: `${isSelected || isInActiveEdge ? '1.5px' : '1px'} solid ${isSelected ? 'var(--accent)' : colors.border}`,
          boxShadow: isSelected ? '0 0 0 3px var(--status-info-bg)' : undefined,
        }}
      >
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-1.5">
            <Icon className="h-4 w-4 shrink-0" style={{ color: colors.badgeFg }} aria-hidden="true" />
            <span className="truncate text-[12px] font-semibold">{node.label}</span>
          </div>
          <span
            className="inline-flex shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-medium"
            style={{ background: colors.badgeBg, color: colors.badgeFg }}
          >
            {node.status === 'active' && (
              <Loader2 className="h-2.5 w-2.5 animate-spin" aria-hidden="true" />
            )}
            {node.status === 'done' && <CheckCircle2 className="h-2.5 w-2.5" aria-hidden="true" />}
            {node.status === 'error' && <XCircle className="h-2.5 w-2.5" aria-hidden="true" />}
            {colors.label}
          </span>
        </div>

        <div className="flex items-center justify-between gap-1.5">
          <span className="truncate text-[11px]" style={{ color: 'var(--label-2)' }}>
            {node.subtitle}
          </span>
          <div className="flex shrink-0 items-center gap-1">
            {node.isDynamic && (
              <span
                className="rounded-full px-1.5 py-0.5 text-[10px] font-medium"
                style={{ background: 'var(--status-role-bg)', color: 'var(--status-role-text)' }}
              >
                Dynamic
              </span>
            )}
            {node.msgCount > 0 && (
              <span
                className="rounded-full px-1.5 py-0.5 font-mono text-[10px]"
                style={{ background: 'var(--fill-2)', color: 'var(--label-2)' }}
              >
                {node.msgCount}
              </span>
            )}
          </div>
        </div>
      </button>
    );
  };

  const env = run.requirements?.environment;
  const hasEnv =
    env &&
    (env.languages.length > 0 ||
      env.frameworks.length > 0 ||
      env.services.length > 0 ||
      env.system_requirements.length > 0);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-hidden">
      {/* Architecture Flow Card */}
      <section className="apple-card flex flex-col gap-4 p-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Brain className="h-4 w-4" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
            <h2 className="text-[13px] font-semibold">Live Multi-Agent Flow</h2>
            <span
              className="rounded-full px-2 py-0.5 font-mono text-[11px] font-medium"
              style={{ background: 'var(--status-info-bg)', color: 'var(--status-info-text)' }}
            >
              Broker: {brokerName}
            </span>
          </div>
          {activeEdge && (
            <div
              className="flex items-center gap-1.5 rounded-full px-2.5 py-0.5 font-mono text-[11px]"
              style={{ background: 'var(--status-warn-bg)', color: 'var(--status-warn-text)' }}
            >
              <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />
              <span>{activeEdge.from}</span>
              <ArrowRight className="h-3 w-3" aria-hidden="true" />
              <span>{activeEdge.to}</span>
            </div>
          )}
        </div>

        {/* Top Pipeline Row with SVG Animated Connector */}
        <div className="relative">
          <div className="grid grid-cols-2 gap-2.5 xl:grid-cols-4">
            {pipelineNodes.map((node) => renderNodeCard(node))}
          </div>
          <svg
            aria-hidden="true"
            className="pointer-events-none my-1.5 h-3 w-full"
            viewBox="0 0 400 12"
            preserveAspectRatio="none"
          >
            <line
              x1="20"
              y1="6"
              x2="380"
              y2="6"
              stroke={activeEdge ? 'var(--accent)' : 'var(--separator)'}
              strokeWidth="2"
              className={activeEdge ? 'flow-edge-active' : undefined}
            />
          </svg>
        </div>

        {/* Middle Row: Dynamic Worker Agents */}
        <div>
          <div className="mb-1.5 flex items-center justify-between px-0.5">
            <span
              className="text-[11px] font-semibold uppercase tracking-[0.02em]"
              style={{ color: 'var(--label-2)' }}
            >
              Worker Pool ({workerNodes.length})
            </span>
            <span className="text-[11px]" style={{ color: 'var(--label-2)' }}>
              Click any agent to filter messages
            </span>
          </div>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 xl:grid-cols-3">
            {workerNodes.map((node) => renderNodeCard(node))}
          </div>
        </div>

        {/* Bottom Row: Tool Creation, Sandbox Tool Manager & Verification Agent */}
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
          {serviceNodes.map((node) => renderNodeCard(node))}
        </div>

        {/* Detected Environment & Created Dynamic Tools Chips */}
        {(hasEnv || (run.dynamic_tools?.length ?? 0) > 0) && (
          <div
            className="flex flex-wrap gap-2 pt-2.5 text-[11px]"
            style={{ borderTop: '0.5px solid var(--separator)' }}
          >
            {env?.languages.map((lang) => (
              <span
                key={`lang-${lang}`}
                className="rounded-full px-2 py-0.5 font-medium"
                style={{ background: 'var(--fill-2)', color: 'var(--label)' }}
              >
                {lang}
              </span>
            ))}
            {env?.frameworks.map((fw) => (
              <span
                key={`fw-${fw}`}
                className="rounded-full px-2 py-0.5 font-medium"
                style={{ background: 'var(--status-info-bg)', color: 'var(--status-info-text)' }}
              >
                {fw}
              </span>
            ))}
            {env?.services.map((svc) => (
              <span
                key={`svc-${svc}`}
                className="rounded-full px-2 py-0.5 font-medium"
                style={{ background: 'var(--status-ok-bg)', color: 'var(--status-ok-text)' }}
              >
                {svc}
              </span>
            ))}
            {run.dynamic_tools?.map((tool) => (
              <span
                key={`tool-${tool.name}`}
                title={tool.description}
                className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono font-medium"
                style={{ background: 'var(--status-role-bg)', color: 'var(--status-role-text)' }}
              >
                <Wrench className="h-2.5 w-2.5" aria-hidden="true" />
                {tool.name}
              </span>
            ))}
          </div>
        )}
      </section>

      {/* Broker Message Stream */}
      <section className="apple-card flex min-h-0 flex-1 flex-col overflow-hidden">
        <div
          className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5"
          style={{ borderBottom: '0.5px solid var(--separator)' }}
        >
          <div className="flex items-center gap-2 text-[12px] font-semibold uppercase tracking-[0.02em]" style={{ color: 'var(--label-2)' }}>
            <MessageSquare className="h-3.5 w-3.5" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
            Broker Messages ({filteredMessages.length})
          </div>
          {selectedNode && (
            <button
              type="button"
              onClick={() => setSelectedNode(null)}
              className="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-medium"
              style={{ background: 'var(--status-info-bg)', color: 'var(--status-info-text)' }}
            >
              <Filter className="h-3 w-3" aria-hidden="true" />
              {selectedNode} ×
            </button>
          )}
        </div>

        <div
          className="apple-scroll flex-1 overflow-y-auto p-3"
          style={{ background: 'var(--bg-code)' }}
        >
          {filteredMessages.length === 0 ? (
            <p className="py-6 text-center text-[13px]" style={{ color: 'var(--label-2)' }}>
              No inter-agent messages recorded yet.
            </p>
          ) : (
            <div className="space-y-2">
              {filteredMessages.map((msg) => (
                <div
                  key={msg.id}
                  className="rounded-[10px] px-3 py-2 text-[12px]"
                  style={{
                    background: 'var(--bg-cell)',
                    border: '0.5px solid var(--separator)',
                  }}
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
                      <span className="font-semibold" style={{ color: 'var(--accent-text)' }}>
                        {msg.from_agent}
                      </span>
                      <ArrowRight className="h-3 w-3" style={{ color: 'var(--label-2)' }} aria-hidden="true" />
                      <span className="font-semibold" style={{ color: 'var(--status-ok-text)' }}>
                        {msg.to_agent}
                      </span>
                      <span
                        className="rounded-full px-2 py-0.5 text-[10px] font-medium"
                        style={{ background: 'var(--fill-2)', color: 'var(--label-2)' }}
                      >
                        {msg.topic}
                      </span>
                    </div>
                    <span className="font-mono text-[10px]" style={{ color: 'var(--label-2)' }}>
                      {new Date(msg.timestamp).toLocaleTimeString()}
                    </span>
                  </div>
                  <p className="mt-1 text-[12px]">{msg.summary}</p>
                  {msg.payload_preview && (
                    <p
                      className="mt-0.5 truncate font-mono text-[11px]"
                      style={{ color: 'var(--label-2)' }}
                    >
                      {msg.payload_preview}
                    </p>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </section>
    </div>
  );
}
