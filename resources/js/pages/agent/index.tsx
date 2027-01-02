import { Head, Link, router } from '@inertiajs/react';
import { useEffect, useState } from 'react';
import { AGENT_KIND_LABEL, AGENT_STATUS_LABEL, AGENT_STATUS_TONE, Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import AppLayout from '@/layouts/AppLayout';
import { cn } from '@/libs/clsx';
import { elapsedSeconds, formatDuration, formatWhen } from '@/libs/format-when';
import { useLivePoll } from '@/libs/use-live-poll';

export interface AgentRunRow {
    id: number;
    label: string;
    kind: string;
    repo: string | null;
    pr: number | null;
    status: string;
    model: string;
    served_model: string | null;
    tool_name: string;
    max_turns: number;
    turns_used: number;
    tool_calls_count: number;
    prompt_tokens: number;
    completion_tokens: number;
    total_tokens: number;
    prompt: string;
    final_response: string | null;
    error: string | null;
    started_at: string;
    finished_at: string | null;
    created_at: string;
    updated_at: string;
}

interface Counts {
    running: number;
    success: number;
    failed: number;
    timed_out: number;
    budget_exhausted: number;
}

interface RuntimeSummary {
    mode: string;
    tools: string[];
    model: string;
    base_url: string;
    max_turns: number;
    ai_fix_timeout_sec: number;
    sync_timeout_sec: number;
    cmd_timeout_sec: number;
    max_output_bytes: number;
    max_context_bytes: number;
    max_concurrency: number;
    request_retries: number;
    per_request_timeout_sec: number;
    credential_configured: boolean;
}

interface Filters {
    repo?: string | null;
    status?: string | null;
    kind?: string | null;
    limit?: number | null;
    offset?: number | null;
}

interface Props {
    rows: AgentRunRow[];
    total: number;
    counts: Counts;
    runtime: RuntimeSummary;
    filters: Filters;
}

const STATUSES = ['', 'running', 'success', 'failed', 'timed_out', 'budget_exhausted'] as const;
const PAGE_SIZE = 25;
const COUNTS_POLL_MS = 10_000;
const LIVE_POLL_MS = 3_000;

function SearchIcon() {
    return (
        <svg viewBox="0 0 24 24" fill="none" className="size-4" aria-hidden="true">
            <circle cx="11" cy="11" r="6" stroke="currentColor" strokeWidth="2" />
            <path d="m16 16 4 4" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
        </svg>
    );
}

function RefreshIcon({ spinning }: { spinning: boolean }) {
    return (
        <svg viewBox="0 0 24 24" fill="none" className={cn('size-4', spinning && 'animate-spin')} aria-hidden="true">
            <path
                d="M20 12a8 8 0 1 1-2.34-5.66M20 4v4h-4"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
            />
        </svg>
    );
}

function StatCard({
    label,
    value,
    hint,
    accent,
}: {
    label: string;
    value: number;
    hint?: string;
    accent: 'slate' | 'emerald' | 'red' | 'sky';
}) {
    const accents: Record<string, string> = {
        slate: 'bg-slate-900',
        emerald: 'bg-emerald-500',
        red: 'bg-red-500',
        sky: 'bg-sky-500',
    };
    return (
        <Card className="relative overflow-hidden">
            <CardContent className="flex flex-col gap-1 p-5">
                <span className={cn('absolute inset-x-0 top-0 h-0.5', accents[accent])} />
                <span className="text-xs font-medium tracking-wide text-slate-500 uppercase">{label}</span>
                <span className="text-2xl font-semibold tabular-nums text-slate-900">{value}</span>
                {hint ? <span className="text-xs text-slate-400">{hint}</span> : null}
            </CardContent>
        </Card>
    );
}

function formatTokens(n: number): string {
    if (!Number.isFinite(n) || n <= 0) return '—';
    if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
    return String(n);
}

export function runTitle(row: AgentRunRow): string {
    if (row.repo && row.pr !== null) return `${row.repo} #${row.pr}`;
    if (row.repo) return row.repo;
    return row.label;
}

export default function AgentIndex({ rows, total, counts, runtime, filters }: Props) {
    const status = filters.status ?? '';
    const offset = filters.offset ?? 0;
    const page = Math.floor(offset / PAGE_SIZE);
    const totalPages = Math.max(1, Math.ceil(total / PAGE_SIZE));
    const [repoFilter, setRepoFilter] = useState(filters.repo ?? '');
    const [debouncedRepo, setDebouncedRepo] = useState(filters.repo ?? '');
    const [fetching, setFetching] = useState(false);

    const running = counts?.running ?? 0;
    const stopped = (counts?.failed ?? 0) + (counts?.timed_out ?? 0) + (counts?.budget_exhausted ?? 0);
    const totalAll = running + (counts?.success ?? 0) + stopped;
    const poll = useLivePoll({
        enabled: true,
        only: running > 0 ? ['rows', 'total', 'counts', 'runtime'] : ['counts', 'runtime'],
        intervalMs: running > 0 ? LIVE_POLL_MS : COUNTS_POLL_MS,
    });

    function navigate(next: { status?: string; repo?: string; offset?: number }) {
        const query: Record<string, string | number> = { limit: PAGE_SIZE };
        const nextStatus = next.status ?? status;
        const nextRepo = next.repo ?? debouncedRepo;
        const nextOffset = next.offset ?? 0;
        if (nextStatus) query.status = nextStatus;
        if (nextRepo) query.repo = nextRepo;
        if (filters.kind) query.kind = filters.kind;
        if (nextOffset > 0) query.offset = nextOffset;
        setFetching(true);
        router.get('/agent', query, {
            preserveState: true,
            replace: true,
            onFinish: () => setFetching(false),
        });
    }

    useEffect(() => {
        const timer = setTimeout(() => {
            const trimmed = repoFilter.trim();
            if (trimmed !== debouncedRepo) {
                setDebouncedRepo(trimmed);
                navigate({ repo: trimmed, offset: 0 });
            }
        }, 250);
        return () => clearTimeout(timer);
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [repoFilter]);

    return (
        <>
            <Head title="Agent runs" />
            <AppLayout active="agent">
                <div className="flex flex-col gap-6">
                    <header className="flex flex-wrap items-end justify-between gap-4">
                        <div>
                            <h1 className="text-2xl font-semibold tracking-tight text-slate-900">Agent runs</h1>
                            <p className="mt-1 text-sm text-slate-500">
                                Execution history for Hermes Agent runs (toolsets:{' '}
                                <code className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-xs text-slate-700">
                                    {runtime.tools.join(', ')}
                                </code>
                                ).
                            </p>
                        </div>
                        <div className="flex flex-wrap items-center gap-2">
                            {poll.state === 'reconnecting' ? (
                                <span className="inline-flex items-center gap-2 rounded-full border border-amber-200 bg-amber-50 px-3 py-1.5 text-xs font-medium text-amber-800">
                                    <span className="size-1.5 animate-pulse rounded-full bg-amber-500" />
                                    Reconnecting{poll.nextRetrySec > 0 ? ` in ${poll.nextRetrySec}s` : ''} (attempt{' '}
                                    {poll.attempt})
                                </span>
                            ) : running > 0 ? (
                                <span className="inline-flex items-center gap-2 rounded-full border border-sky-200 bg-sky-50 px-3 py-1.5 text-xs font-medium text-sky-700">
                                    <span className="size-1.5 animate-pulse rounded-full bg-sky-500" />
                                    {running} running
                                </span>
                            ) : null}
                            <Button
                                variant="outline"
                                size="sm"
                                onClick={poll.reconnectNow}
                                disabled={fetching || poll.state === 'syncing'}
                            >
                                <RefreshIcon spinning={fetching || poll.state === 'syncing'} />
                                {poll.state === 'reconnecting'
                                    ? 'Reconnect now'
                                    : fetching || poll.state === 'syncing'
                                      ? 'Syncing…'
                                      : 'Reconnect'}
                            </Button>
                        </div>
                    </header>

                    {poll.state === 'reconnecting' && poll.lastError ? (
                        <div className="rounded-lg border border-amber-200 bg-amber-50/70 px-4 py-2.5 text-xs text-amber-800">
                            Live connection interrupted: {poll.lastError}. Retrying automatically with backoff.
                        </div>
                    ) : null}

                    <Card className="bg-slate-50/70">
                        <CardContent className="flex flex-wrap items-center gap-x-6 gap-y-2 p-4 text-xs text-slate-600">
                            <span className="inline-flex items-center gap-1.5">
                                <span className="font-medium text-slate-500 uppercase">Runtime</span>
                                <span className="font-mono font-medium text-slate-900">{runtime.mode}</span>
                            </span>
                            <span className="inline-flex items-center gap-1.5">
                                <span className="font-medium text-slate-500 uppercase">Tool</span>
                                <span className="rounded bg-slate-900 px-1.5 py-0.5 font-mono text-[11px] text-white">
                                    {runtime.tools.join(', ')}
                                </span>
                            </span>
                            <span className="inline-flex items-center gap-1.5">
                                <span className="font-medium text-slate-500 uppercase">Model</span>
                                <span className="font-mono text-slate-800">{runtime.model}</span>
                            </span>
                            <span className="inline-flex items-center gap-1.5">
                                <span className="font-medium text-slate-500 uppercase">Limits</span>
                                <span className="tabular-nums text-slate-800">
                                    {runtime.max_turns > 0 ? `${runtime.max_turns} turns` : 'unlimited turns'} ·{' '}
                                    {runtime.ai_fix_timeout_sec}s fix · {runtime.sync_timeout_sec}s sync · ×
                                    {runtime.max_concurrency}
                                </span>
                            </span>
                            <span className="inline-flex items-center gap-1.5">
                                <span className="font-medium text-slate-500 uppercase">Key</span>
                                <Badge tone={runtime.credential_configured ? 'success' : 'warning'}>
                                    {runtime.credential_configured ? 'Configured' : 'Missing in web env'}
                                </Badge>
                            </span>
                        </CardContent>
                    </Card>

                    <section className="grid grid-cols-2 gap-3 lg:grid-cols-4">
                        <StatCard label="Total runs" value={totalAll} hint="Recorded executions" accent="slate" />
                        <StatCard
                            label="Completed"
                            value={counts?.success ?? 0}
                            hint="Finished cleanly"
                            accent="emerald"
                        />
                        <StatCard
                            label="Failed / limits"
                            value={stopped}
                            hint={`${counts?.failed ?? 0} failed · ${counts?.timed_out ?? 0} timeout · ${counts?.budget_exhausted ?? 0} turn limit`}
                            accent="red"
                        />
                        <StatCard label="Running" value={running} hint="Active turns right now" accent="sky" />
                    </section>

                    <Card>
                        <div className="flex flex-col gap-3 border-b border-slate-200 p-4 lg:flex-row lg:items-center lg:justify-between">
                            <div className="relative w-full lg:max-w-xs">
                                <span className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-slate-400">
                                    <SearchIcon />
                                </span>
                                <Input
                                    placeholder="Filter by repo or label"
                                    value={repoFilter}
                                    onChange={(e) => setRepoFilter(e.target.value)}
                                    className="pl-9"
                                />
                            </div>
                            <div className="flex flex-wrap items-center gap-1.5">
                                {STATUSES.map((s) => {
                                    const active = status === s;
                                    const count = s ? counts?.[s as keyof Counts] : undefined;
                                    return (
                                        <button
                                            key={s || 'all'}
                                            type="button"
                                            onClick={() => navigate({ status: s, offset: 0 })}
                                            className={cn(
                                                'inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-sm font-medium transition-colors',
                                                active
                                                    ? 'bg-slate-900 text-white shadow-sm'
                                                    : 'text-slate-600 hover:bg-slate-100 hover:text-slate-900',
                                            )}
                                        >
                                            {AGENT_STATUS_LABEL[s] ?? 'All'}
                                            {s && counts ? (
                                                <span
                                                    className={cn(
                                                        'rounded px-1.5 text-xs tabular-nums',
                                                        active
                                                            ? 'bg-white/15 text-white'
                                                            : 'bg-slate-100 text-slate-500',
                                                    )}
                                                >
                                                    {count}
                                                </span>
                                            ) : null}
                                        </button>
                                    );
                                })}
                            </div>
                        </div>

                        <CardContent className="p-0">
                            <div className="hidden md:block">
                                <table className="w-full text-sm">
                                    <thead className="border-b border-slate-200 bg-slate-50/70 text-left text-xs tracking-wide text-slate-500 uppercase">
                                        <tr>
                                            <th className="px-5 py-2.5 font-medium">Run</th>
                                            <th className="px-5 py-2.5 font-medium">Status</th>
                                            <th className="px-5 py-2.5 font-medium">Turns / Cmds</th>
                                            <th className="px-5 py-2.5 font-medium">Tokens</th>
                                            <th className="px-5 py-2.5 font-medium">Model</th>
                                            <th className="px-5 py-2.5 font-medium">Duration</th>
                                            <th className="px-5 py-2.5 font-medium">When</th>
                                            <th className="px-5 py-2.5" />
                                        </tr>
                                    </thead>
                                    <tbody>
                                        {rows.length === 0 ? (
                                            <tr>
                                                <td colSpan={8} className="px-5 py-14 text-center">
                                                    <EmptyState hasFilter={Boolean(status || debouncedRepo)} />
                                                </td>
                                            </tr>
                                        ) : (
                                            rows.map((row) => (
                                                <tr
                                                    key={row.id}
                                                    className="group border-b border-slate-100 last:border-0 hover:bg-slate-50/70"
                                                >
                                                    <td className="px-5 py-3">
                                                        <Link
                                                            href={`/agent/${row.id}`}
                                                            className="font-medium text-slate-900 hover:text-sky-700 hover:underline"
                                                        >
                                                            {runTitle(row)}
                                                        </Link>
                                                        <span className="ml-2 rounded bg-slate-100 px-1.5 py-0.5 text-[11px] font-medium text-slate-500">
                                                            {AGENT_KIND_LABEL[row.kind] ?? row.kind}
                                                        </span>
                                                        <span className="block font-mono text-[11px] text-slate-400">
                                                            {row.label}
                                                        </span>
                                                    </td>
                                                    <td className="px-5 py-3">
                                                        <Badge tone={AGENT_STATUS_TONE[row.status] ?? 'neutral'}>
                                                            {AGENT_STATUS_LABEL[row.status] ?? row.status}
                                                        </Badge>
                                                    </td>
                                                    <td className="px-5 py-3 text-slate-600 tabular-nums">
                                                        {row.max_turns > 0
                                                            ? `${row.turns_used}/${row.max_turns}`
                                                            : `${row.turns_used} turns`}{' '}
                                                        · {row.tool_calls_count} cmd
                                                    </td>
                                                    <td className="px-5 py-3 text-slate-600 tabular-nums">
                                                        {formatTokens(row.total_tokens)}
                                                    </td>
                                                    <td className="max-w-[14rem] px-5 py-3 text-slate-600">
                                                        <span className="block truncate">{row.model}</span>
                                                        {row.served_model && row.served_model !== row.model ? (
                                                            <span className="block truncate text-xs text-amber-600">
                                                                served {row.served_model}
                                                            </span>
                                                        ) : null}
                                                    </td>
                                                    <td className="px-5 py-3 text-slate-600 tabular-nums">
                                                        {formatDuration(
                                                            elapsedSeconds(row.started_at, row.finished_at),
                                                        )}
                                                    </td>
                                                    <td className="px-5 py-3 whitespace-nowrap text-slate-600">
                                                        {formatWhen(row.started_at)}
                                                    </td>
                                                    <td className="px-5 py-3 text-right">
                                                        <Link
                                                            href={`/agent/${row.id}`}
                                                            className="text-slate-300 transition-colors group-hover:text-slate-600"
                                                            aria-label={`Open agent run ${row.id}`}
                                                        >
                                                            →
                                                        </Link>
                                                    </td>
                                                </tr>
                                            ))
                                        )}
                                    </tbody>
                                </table>
                            </div>

                            <div className="divide-y divide-slate-100 md:hidden">
                                {rows.length === 0 ? (
                                    <div className="px-5 py-12 text-center">
                                        <EmptyState hasFilter={Boolean(status || debouncedRepo)} />
                                    </div>
                                ) : (
                                    rows.map((row) => (
                                        <Link
                                            key={row.id}
                                            href={`/agent/${row.id}`}
                                            className="flex flex-col gap-2 p-4 hover:bg-slate-50"
                                        >
                                            <div className="flex items-start justify-between gap-3">
                                                <span className="font-medium text-slate-900">{runTitle(row)}</span>
                                                <Badge tone={AGENT_STATUS_TONE[row.status] ?? 'neutral'}>
                                                    {AGENT_STATUS_LABEL[row.status] ?? row.status}
                                                </Badge>
                                            </div>
                                            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-slate-500">
                                                <span>{AGENT_KIND_LABEL[row.kind] ?? row.kind}</span>
                                                <span className="tabular-nums">
                                                    {row.max_turns > 0
                                                        ? `${row.turns_used}/${row.max_turns}`
                                                        : row.turns_used}{' '}
                                                    turns · {row.tool_calls_count} cmd
                                                </span>
                                                <span>{formatWhen(row.started_at)}</span>
                                            </div>
                                        </Link>
                                    ))
                                )}
                            </div>
                        </CardContent>
                    </Card>

                    {total > PAGE_SIZE ? (
                        <div className="flex items-center justify-between gap-3">
                            <span className="text-sm text-slate-500">
                                Showing {page * PAGE_SIZE + 1}–{Math.min((page + 1) * PAGE_SIZE, total)} of {total}
                            </span>
                            <div className="flex items-center gap-2">
                                <Button
                                    variant="outline"
                                    size="sm"
                                    disabled={page === 0}
                                    onClick={() => navigate({ offset: Math.max(0, page - 1) * PAGE_SIZE })}
                                >
                                    Previous
                                </Button>
                                <span className="text-sm text-slate-500 tabular-nums">
                                    Page {page + 1} of {totalPages}
                                </span>
                                <Button
                                    variant="outline"
                                    size="sm"
                                    disabled={(page + 1) * PAGE_SIZE >= total}
                                    onClick={() => navigate({ offset: (page + 1) * PAGE_SIZE })}
                                >
                                    Next
                                </Button>
                            </div>
                        </div>
                    ) : null}
                </div>
            </AppLayout>
        </>
    );
}

function EmptyState({ hasFilter }: { hasFilter: boolean }) {
    return (
        <div className="mx-auto flex max-w-sm flex-col items-center gap-2">
            <span className="flex size-10 items-center justify-center rounded-full bg-slate-100 text-slate-400">
                <SearchIcon />
            </span>
            <p className="text-sm font-medium text-slate-700">
                {hasFilter ? 'No matching agent runs' : 'No agent runs yet'}
            </p>
            <p className="text-xs text-slate-400">
                {hasFilter
                    ? 'Try a different repository or status filter.'
                    : 'Runs appear here live as soon as the worker launches the internal agent for PR fixes or upstream sync conflicts.'}
            </p>
        </div>
    );
}
