import { useEffect, useState } from 'react';
import { BarChart3, Coins, Cpu, Layers, RefreshCw, TrendingUp } from 'lucide-react';
import { getUsageAnalytics } from '../api';
import type { UsageAnalytics } from '../types';

interface UsageViewProps {
  onOpenRun: (runId: string) => void;
}

function formatUsd(amount: number): string {
  if (amount === 0) return '$0.00';
  if (amount < 0.01) return `$${amount.toFixed(6)}`;
  if (amount < 1) return `$${amount.toFixed(4)}`;
  return `$${amount.toFixed(2)}`;
}

function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}

export function UsageView({ onOpenRun }: UsageViewProps) {
  const [data, setData] = useState<UsageAnalytics | null>(null);
  const [metric, setMetric] = useState<'tokens' | 'cost'>('tokens');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await getUsageAnalytics();
      setData(result);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load usage analytics.');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  if (loading && !data) {
    return (
      <main className="flex flex-1 items-center justify-center p-8 text-[14px]" style={{ color: 'var(--label-2)' }}>
        Loading usage &amp; cost analytics…
      </main>
    );
  }

  if (error || !data) {
    return (
      <main className="flex flex-1 flex-col items-center justify-center gap-3 p-8 text-center">
        <p className="text-[14px]" style={{ color: 'var(--status-err-text)' }}>
          {error ?? 'No analytics available.'}
        </p>
        <button type="button" onClick={() => void load()} className="apple-btn-tinted">
          <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
          Retry
        </button>
      </main>
    );
  }

  const avgCostPerRun = data.total_runs > 0 ? data.total_cost_usd / data.total_runs : 0;
  const primaryModel = data.by_model[0]?.model ?? '—';
  const maxDayValue = Math.max(
    1e-9,
    ...data.by_day.map((d) => (metric === 'tokens' ? d.total_tokens : d.cost_usd)),
  );
  const maxAgentTokens = Math.max(1, ...data.by_agent.map((a) => a.total_tokens));

  const promptPct =
    data.total_tokens > 0 ? (data.total_prompt_tokens / data.total_tokens) * 100 : 50;
  const circumference = 2 * Math.PI * 38;
  const promptDash = (promptPct / 100) * circumference;

  return (
    <main className="apple-scroll flex-1 overflow-y-auto p-5">
      <div className="mx-auto max-w-6xl space-y-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h1 className="flex items-center gap-2 text-[22px] font-semibold tracking-[-0.02em]">
              <BarChart3 className="h-5 w-5" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
              Usage &amp; Cost Analytics
            </h1>
            <p className="mt-0.5 text-[13px]" style={{ color: 'var(--label-2)' }}>
              Token consumption and estimated USD costs across all agents, models, and runs.
            </p>
          </div>
          <button type="button" onClick={() => void load()} className="apple-btn-tinted">
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} aria-hidden="true" />
            Refresh
          </button>
        </div>

        {/* KPI Cards */}
        <section className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <div className="apple-card p-4">
            <div className="flex items-center justify-between text-[12px]" style={{ color: 'var(--label-2)' }}>
              <span>Total Cost</span>
              <Coins className="h-4 w-4" style={{ color: 'var(--green)' }} aria-hidden="true" />
            </div>
            <p className="mt-2 font-mono text-[24px] font-semibold">{formatUsd(data.total_cost_usd)}</p>
            <p className="mt-0.5 text-[12px]" style={{ color: 'var(--label-2)' }}>
              Avg {formatUsd(avgCostPerRun)} / run
            </p>
          </div>

          <div className="apple-card p-4">
            <div className="flex items-center justify-between text-[12px]" style={{ color: 'var(--label-2)' }}>
              <span>Total Tokens</span>
              <Layers className="h-4 w-4" style={{ color: 'var(--accent-text)' }} aria-hidden="true" />
            </div>
            <p className="mt-2 font-mono text-[24px] font-semibold">{formatTokens(data.total_tokens)}</p>
            <p className="mt-0.5 font-mono text-[11px]" style={{ color: 'var(--label-2)' }}>
              {formatTokens(data.total_prompt_tokens)} in · {formatTokens(data.total_completion_tokens)} out
            </p>
          </div>

          <div className="apple-card p-4">
            <div className="flex items-center justify-between text-[12px]" style={{ color: 'var(--label-2)' }}>
              <span>Runs &amp; LLM Calls</span>
              <TrendingUp className="h-4 w-4" style={{ color: 'var(--orange)' }} aria-hidden="true" />
            </div>
            <p className="mt-2 font-mono text-[24px] font-semibold">{data.total_runs}</p>
            <p className="mt-0.5 text-[12px]" style={{ color: 'var(--label-2)' }}>
              {data.total_calls} recorded agent calls
            </p>
          </div>

          <div className="apple-card p-4">
            <div className="flex items-center justify-between text-[12px]" style={{ color: 'var(--label-2)' }}>
              <span>Primary Model</span>
              <Cpu className="h-4 w-4" style={{ color: 'var(--status-role-text)' }} aria-hidden="true" />
            </div>
            <p className="mt-2 truncate font-mono text-[16px] font-semibold" title={primaryModel}>
              {primaryModel}
            </p>
            <p className="mt-0.5 text-[12px]" style={{ color: 'var(--label-2)' }}>
              {data.by_model.length} model(s) used
            </p>
          </div>
        </section>

        {/* Charts Row */}
        <section className="grid grid-cols-1 gap-4 lg:grid-cols-[1.6fr_1fr]">
          {/* Daily Trend Bar Chart */}
          <div className="apple-card p-5">
            <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
              <h2 className="text-[14px] font-semibold">Daily Trend</h2>
              <div className="apple-segmented" role="group" aria-label="Trend metric">
                <button
                  type="button"
                  aria-pressed={metric === 'tokens'}
                  onClick={() => setMetric('tokens')}
                >
                  Tokens
                </button>
                <button
                  type="button"
                  aria-pressed={metric === 'cost'}
                  onClick={() => setMetric('cost')}
                >
                  Cost ($)
                </button>
              </div>
            </div>

            {data.by_day.length === 0 ? (
              <p className="py-12 text-center text-[13px]" style={{ color: 'var(--label-2)' }}>
                No usage recorded yet. Start a run to populate charts.
              </p>
            ) : (
              <div className="w-full overflow-x-auto">
                <svg
                  className="h-52 w-full min-w-[300px]"
                  viewBox={`0 0 ${Math.max(data.by_day.length * 56, 320)} 200`}
                  role="img"
                  aria-label="Daily usage bar chart"
                >
                  {[0.25, 0.5, 0.75, 1].map((line) => (
                    <line
                      key={line}
                      x1="8"
                      x2={Math.max(data.by_day.length * 56, 320) - 8}
                      y1={165 - line * 140}
                      y2={165 - line * 140}
                      stroke="var(--separator)"
                      strokeWidth="0.6"
                    />
                  ))}
                  {data.by_day.map((d, i) => {
                    const val = metric === 'tokens' ? d.total_tokens : d.cost_usd;
                    const height = Math.max(4, (val / maxDayValue) * 140);
                    const x = 18 + i * 56;
                    const y = 165 - height;
                    return (
                      <g key={d.date}>
                        <title>
                          {d.date}: {d.total_tokens.toLocaleString()} tok · {formatUsd(d.cost_usd)} ({d.call_count} calls)
                        </title>
                        <rect
                          x={x}
                          y={y}
                          width="32"
                          height={height}
                          rx="6"
                          fill={metric === 'tokens' ? 'var(--accent)' : 'var(--green)'}
                        />
                        <text
                          x={x + 16}
                          y={y - 6}
                          textAnchor="middle"
                          fontSize="10"
                          fill="var(--label-2)"
                        >
                          {metric === 'tokens' ? formatTokens(val) : formatUsd(val)}
                        </text>
                        <text
                          x={x + 16}
                          y="184"
                          textAnchor="middle"
                          fontSize="10"
                          fill="var(--label-2)"
                        >
                          {d.date.slice(5)}
                        </text>
                      </g>
                    );
                  })}
                </svg>
              </div>
            )}
          </div>

          {/* Prompt vs Completion Donut + Model Breakdown */}
          <div className="apple-card flex flex-col gap-4 p-5">
            <h2 className="text-[14px] font-semibold">Token Split &amp; Models</h2>
            <div className="flex items-center gap-4">
              <svg width="96" height="96" viewBox="0 0 100 100" role="img" aria-label="Prompt vs completion split">
                <circle cx="50" cy="50" r="38" fill="none" stroke="var(--green)" strokeWidth="14" />
                <circle
                  cx="50"
                  cy="50"
                  r="38"
                  fill="none"
                  stroke="var(--accent)"
                  strokeWidth="14"
                  strokeDasharray={`${promptDash} ${circumference}`}
                  transform="rotate(-90 50 50)"
                />
                <text x="50" y="54" textAnchor="middle" fontSize="13" fontWeight="600" fill="var(--label)">
                  {promptPct.toFixed(0)}%
                </text>
              </svg>
              <div className="space-y-1.5 text-[12px]">
                <div className="flex items-center gap-2">
                  <span className="h-2.5 w-2.5 rounded-full" style={{ background: 'var(--accent)' }} />
                  <span>Prompt: {formatTokens(data.total_prompt_tokens)}</span>
                </div>
                <div className="flex items-center gap-2">
                  <span className="h-2.5 w-2.5 rounded-full" style={{ background: 'var(--green)' }} />
                  <span>Completion: {formatTokens(data.total_completion_tokens)}</span>
                </div>
              </div>
            </div>

            <div className="space-y-2 pt-2" style={{ borderTop: '0.5px solid var(--separator)' }}>
              {data.by_model.map((m) => (
                <div key={m.model} className="flex items-center justify-between text-[12px]">
                  <span className="truncate pr-2 font-mono">{m.model}</span>
                  <span className="shrink-0 font-mono" style={{ color: 'var(--label-2)' }}>
                    {formatTokens(m.total_tokens)} · {formatUsd(m.cost_usd)}
                  </span>
                </div>
              ))}
              {data.by_model.length === 0 && (
                <p className="text-[12px]" style={{ color: 'var(--label-2)' }}>
                  No model data yet.
                </p>
              )}
            </div>
          </div>
        </section>

        {/* Agent Cost Breakdown */}
        <section className="apple-card p-5">
          <h2 className="mb-3 text-[14px] font-semibold">Usage by Agent Role</h2>
          {data.by_agent.length === 0 ? (
            <p className="py-4 text-[13px]" style={{ color: 'var(--label-2)' }}>
              No agent usage records yet.
            </p>
          ) : (
            <div className="space-y-2.5">
              {data.by_agent.map((a) => {
                const widthPct = Math.max(2, (a.total_tokens / maxAgentTokens) * 100);
                return (
                  <div key={a.agent_name} className="space-y-1">
                    <div className="flex items-center justify-between text-[12px]">
                      <span className="font-mono font-medium">{a.agent_name}</span>
                      <span className="font-mono" style={{ color: 'var(--label-2)' }}>
                        {a.total_tokens.toLocaleString()} tok · {formatUsd(a.cost_usd)} ({a.call_count} calls)
                      </span>
                    </div>
                    <div className="h-2 overflow-hidden rounded-full" style={{ background: 'var(--fill)' }}>
                      <div
                        className="h-full rounded-full"
                        style={{ width: `${widthPct}%`, background: 'var(--accent)' }}
                      />
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </section>

        {/* Per-Run Cost Table */}
        <section className="apple-card overflow-hidden">
          <div className="px-5 py-3" style={{ borderBottom: '0.5px solid var(--separator)' }}>
            <h2 className="text-[14px] font-semibold">Runs Cost History</h2>
          </div>
          <div className="overflow-x-auto">
            <table className="w-full text-left text-[12px]">
              <thead style={{ background: 'var(--bg-2)', color: 'var(--label-2)' }}>
                <tr>
                  <th className="px-5 py-2.5 font-medium">Run ID</th>
                  <th className="px-4 py-2.5 font-medium">Stage</th>
                  <th className="px-4 py-2.5 font-medium">Stack / Instructions</th>
                  <th className="px-4 py-2.5 text-right font-medium">Tokens</th>
                  <th className="px-5 py-2.5 text-right font-medium">Cost (USD)</th>
                </tr>
              </thead>
              <tbody>
                {data.by_run.map((r) => (
                  <tr
                    key={r.run_id}
                    onClick={() => onOpenRun(r.run_id)}
                    className="cursor-pointer transition-colors hover:opacity-85"
                    style={{ borderTop: '0.5px solid var(--separator)' }}
                  >
                    <td className="px-5 py-2.5 font-mono font-medium" style={{ color: 'var(--accent-text)' }}>
                      {r.run_id.slice(0, 8)}…{r.run_id.slice(-4)}
                    </td>
                    <td className="px-4 py-2.5">{r.stage}</td>
                    <td className="max-w-xs truncate px-4 py-2.5" style={{ color: 'var(--label-2)' }}>
                      {r.instructions ?? '—'}
                    </td>
                    <td className="px-4 py-2.5 text-right font-mono">{r.total_tokens.toLocaleString()}</td>
                    <td className="px-5 py-2.5 text-right font-mono font-semibold">
                      {formatUsd(r.cost_usd)}
                    </td>
                  </tr>
                ))}
                {data.by_run.length === 0 && (
                  <tr>
                    <td colSpan={5} className="px-5 py-6 text-center" style={{ color: 'var(--label-2)' }}>
                      No runs recorded yet.
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </section>
      </div>
    </main>
  );
}
