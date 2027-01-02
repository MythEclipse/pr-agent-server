import { Head, Link, router } from '@inertiajs/react';
import { useEffect, useState } from 'react';
import { Badge, KIND_LABEL, STATUS_LABEL, STATUS_TONE } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import AppLayout from '@/layouts/AppLayout';
import { cn } from '@/libs/clsx';
import { elapsedSeconds, formatDuration, formatWhen } from '@/libs/format-when';

export interface ReviewRow {
    id: number;
    owner: string;
    repo: string;
    pr: number;
    kind: string;
    status: string;
    model: string | null;
    served_model: string | null;
    markdown: string | null;
    score: string | null;
    error: string | null;
    github_comment_id: string | null;
    head_sha: string | null;
    started_at: string | null;
    finished_at: string | null;
    created_at: string;
    updated_at: string;
}

interface Counts {
    queued: number;
    running: number;
    success: number;
    failed: number;
}

interface QueueStats {
    pending: number;
    running: number;
    done: number;
    failed: number;
}

interface Filters {
    owner?: string | null;
    repo?: string | null;
    pr?: number | null;
    status?: string | null;
    kind?: string | null;
    limit?: number | null;
    offset?: number | null;
}

interface Props {
    rows: ReviewRow[];
    total: number;
    counts: Counts;
    queue: QueueStats;
    filters: Filters;
}

const STATUSES = ['', 'success', 'failed', 'running', 'queued'] as const;
const PAGE_SIZE = 25;
const COUNTS_POLL_MS = 10_000;
const LIVE_POLL_MS = 4_000;

function scoreClass(score: number | string | null | undefined): string {
    const value = typeof score === 'number' ? score : Number(score);
    if (score === null || score === undefined || !Number.isFinite(value)) {
        return 'bg-slate-100 text-slate-500 ring-slate-200';
    }
    if (value >= 70) return 'bg-emerald-50 text-emerald-700 ring-emerald-200';
    if (value >= 50) return 'bg-amber-50 text-amber-800 ring-amber-200';
    return 'bg-red-50 text-red-700 ring-red-200';
}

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

export default function ReviewsIndex({ rows, total, counts, queue, filters }: Props) {
    const status = filters.status ?? '';
    const offset = filters.offset ?? 0;
    const page = Math.floor(offset / PAGE_SIZE);
    const totalPages = Math.max(1, Math.ceil(total / PAGE_SIZE));
    const [repoFilter, setRepoFilter] = useState(filters.repo ?? '');
    const [debouncedRepo, setDebouncedRepo] = useState(filters.repo ?? '');
    const [fetching, setFetching] = useState(false);

    const live = (counts?.queued ?? 0) + (counts?.running ?? 0);
    const totalAll = (counts?.queued ?? 0) + (counts?.running ?? 0) + (counts?.success ?? 0) + (counts?.failed ?? 0);

    function navigate(next: { status?: string; repo?: string; offset?: number }) {
        const query: Record<string, string | number> = { limit: PAGE_SIZE };
        const nextStatus = next.status ?? status;
        const nextRepo = next.repo ?? debouncedRepo;
        const nextOffset = next.offset ?? 0;
        if (nextStatus) query.status = nextStatus;
        if (nextRepo) query.repo = nextRepo;
        if (filters.owner) query.owner = filters.owner;
        if (filters.pr !== null && filters.pr !== undefined) query.pr = filters.pr;
        if (filters.kind) query.kind = filters.kind;
        if (nextOffset > 0) query.offset = nextOffset;
        setFetching(true);
        router.get('/reviews', query, {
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

    useEffect(() => {
        const countsTimer = setInterval(() => {
            router.reload({ only: ['counts', 'queue'] });
        }, COUNTS_POLL_MS);
        let liveTimer: ReturnType<typeof setInterval> | null = null;
        if (live > 0) {
            liveTimer = setInterval(() => {
                router.reload({ only: ['rows', 'total', 'counts', 'queue'] });
            }, LIVE_POLL_MS);
        }
        return () => {
            clearInterval(countsTimer);
            if (liveTimer) clearInterval(liveTimer);
        };
    }, [live]);

    return (
        <>
            <Head title="Reviews" />
            <AppLayout active="reviews">
                <div className="flex flex-col gap-6">
                    <header className="flex flex-wrap items-end justify-between gap-4">
                        <div>
                            <h1 className="text-2xl font-semibold tracking-tight text-slate-900">Reviews</h1>
                            <p className="mt-1 text-sm text-slate-500">
                                Every pull request review the worker has run, newest first.
                            </p>
                        </div>
                        <div className="flex items-center gap-2">
                            {live > 0 ? (
                                <span className="inline-flex items-center gap-2 rounded-full border border-sky-200 bg-sky-50 px-3 py-1.5 text-xs font-medium text-sky-700">
                                    <span className="size-1.5 animate-pulse rounded-full bg-sky-500" />
                                    {counts?.running ?? 0} reviewing · {counts?.queued ?? 0} queued
                                </span>
                            ) : null}
                            <Button
                                variant="outline"
                                size="sm"
                                onClick={() => router.reload({ only: ['rows', 'total', 'counts', 'queue'] })}
                                disabled={fetching}
                            >
                                <RefreshIcon spinning={fetching} />
                                {fetching ? 'Refreshing…' : 'Refresh'}
                            </Button>
                        </div>
                    </header>

                    <section className="grid grid-cols-2 gap-3 lg:grid-cols-4">
                        <StatCard
                            label="Total reviews"
                            value={totalAll}
                            hint="Tracked history, all statuses"
                            accent="slate"
                        />
                        <StatCard
                            label="Completed"
                            value={counts?.success ?? 0}
                            hint="Finished without error"
                            accent="emerald"
                        />
                        <StatCard
                            label="Failed"
                            value={counts?.failed ?? 0}
                            hint="Errored during review"
                            accent="red"
                        />
                        <StatCard
                            label="In queue"
                            value={live}
                            hint={
                                queue
                                    ? `${queue.pending} pending · ${queue.running} running on the worker`
                                    : 'Waiting or running now'
                            }
                            accent="sky"
                        />
                    </section>

                    <Card>
                        <div className="flex flex-col gap-3 border-b border-slate-200 p-4 lg:flex-row lg:items-center lg:justify-between">
                            <div className="relative w-full lg:max-w-xs">
                                <span className="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 text-slate-400">
                                    <SearchIcon />
                                </span>
                                <Input
                                    placeholder="Filter by repository"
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
                                            {STATUS_LABEL[s] ?? 'All'}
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
                                            <th className="px-5 py-2.5 font-medium">Pull request</th>
                                            <th className="px-5 py-2.5 font-medium">Status</th>
                                            <th className="px-5 py-2.5 font-medium">Score</th>
                                            <th className="px-5 py-2.5 font-medium">Model</th>
                                            <th className="px-5 py-2.5 font-medium">Duration</th>
                                            <th className="px-5 py-2.5 font-medium">When</th>
                                            <th className="px-5 py-2.5" />
                                        </tr>
                                    </thead>
                                    <tbody>
                                        {rows.length === 0 ? (
                                            <tr>
                                                <td colSpan={7} className="px-5 py-14 text-center">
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
                                                            href={`/reviews/${row.id}`}
                                                            className="font-medium text-slate-900 hover:text-sky-700 hover:underline"
                                                        >
                                                            {row.owner}/{row.repo}{' '}
                                                            <span className="text-slate-400">#{row.pr}</span>
                                                        </Link>
                                                        <span className="ml-2 rounded bg-slate-100 px-1.5 py-0.5 text-[11px] font-medium text-slate-500">
                                                            {KIND_LABEL[row.kind] ?? row.kind}
                                                        </span>
                                                    </td>
                                                    <td className="px-5 py-3">
                                                        <Badge tone={STATUS_TONE[row.status] ?? 'neutral'}>
                                                            {STATUS_LABEL[row.status] ?? row.status}
                                                        </Badge>
                                                    </td>
                                                    <td className="px-5 py-3">
                                                        <span
                                                            className={cn(
                                                                'inline-flex min-w-9 justify-center rounded-md px-2 py-0.5 text-xs font-semibold tabular-nums ring-1 ring-inset',
                                                                scoreClass(row.score),
                                                            )}
                                                        >
                                                            {row.score ?? '—'}
                                                        </span>
                                                    </td>
                                                    <td className="max-w-[14rem] px-5 py-3 text-slate-600">
                                                        <span className="block truncate">{row.model ?? '—'}</span>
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
                                                        {formatWhen(row.created_at)}
                                                    </td>
                                                    <td className="px-5 py-3 text-right">
                                                        <Link
                                                            href={`/reviews/${row.id}`}
                                                            className="text-slate-300 transition-colors group-hover:text-slate-600"
                                                            aria-label={`Open review ${row.id}`}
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
                                            href={`/reviews/${row.id}`}
                                            className="flex flex-col gap-2 p-4 hover:bg-slate-50"
                                        >
                                            <div className="flex items-start justify-between gap-3">
                                                <span className="font-medium text-slate-900">
                                                    {row.owner}/{row.repo}{' '}
                                                    <span className="text-slate-400">#{row.pr}</span>
                                                </span>
                                                <Badge tone={STATUS_TONE[row.status] ?? 'neutral'}>
                                                    {STATUS_LABEL[row.status] ?? row.status}
                                                </Badge>
                                            </div>
                                            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-slate-500">
                                                <span>{KIND_LABEL[row.kind] ?? row.kind}</span>
                                                <span className="tabular-nums">score {row.score ?? '—'}</span>
                                                <span>{formatWhen(row.created_at)}</span>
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
            <p className="text-sm font-medium text-slate-700">{hasFilter ? 'No matching reviews' : 'No reviews yet'}</p>
            <p className="text-xs text-slate-400">
                {hasFilter
                    ? 'Try a different repository or status filter.'
                    : 'Review history starts when tracking is enabled. Earlier reviews are not included. Open a PR to see new reviews.'}
            </p>
        </div>
    );
}
