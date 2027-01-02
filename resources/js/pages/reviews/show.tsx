import { Head, Link, router } from '@inertiajs/react';
import { type ReactNode, useEffect } from 'react';
import { Markdown } from '@/components/markdown';
import { Badge, KIND_LABEL, STATUS_LABEL, STATUS_TONE } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import AppLayout from '@/layouts/AppLayout';
import { cn } from '@/libs/clsx';
import { elapsedSeconds, formatDuration, formatWhen } from '@/libs/format-when';
import type { ReviewRow } from './index';

interface Props {
    review: ReviewRow;
}

function BackLink() {
    return (
        <Link
            href="/reviews"
            className="inline-flex items-center gap-1.5 text-sm text-slate-500 transition-colors hover:text-slate-900"
        >
            <span aria-hidden="true">←</span> Review history
        </Link>
    );
}

function MetaRow({ label, children }: { label: string; children: ReactNode }) {
    return (
        <div className="flex items-start justify-between gap-4 py-2.5">
            <dt className="shrink-0 text-xs font-medium tracking-wide text-slate-500 uppercase">{label}</dt>
            <dd className="min-w-0 text-right text-sm text-slate-800">{children}</dd>
        </div>
    );
}

function ScoreChip({ score }: { score: number | string | null | undefined }) {
    const value = typeof score === 'number' ? score : Number(score);
    const known = score !== null && score !== undefined && Number.isFinite(value);
    const tone = !known
        ? 'bg-slate-100 text-slate-500 ring-slate-200'
        : value >= 70
          ? 'bg-emerald-50 text-emerald-700 ring-emerald-200'
          : value >= 50
            ? 'bg-amber-50 text-amber-800 ring-amber-200'
            : 'bg-red-50 text-red-700 ring-red-200';
    return (
        <span
            className={cn(
                'inline-flex rounded-md px-2 py-0.5 text-sm font-semibold tabular-nums ring-1 ring-inset',
                tone,
            )}
        >
            {score ?? '—'}
        </span>
    );
}

export default function ReviewsShow({ review: row }: Props) {
    const live = row.status === 'queued' || row.status === 'running';
    const prUrl = `https://github.com/${row.owner}/${row.repo}/pull/${row.pr}`;

    useEffect(() => {
        if (!live) return;
        const timer = setInterval(() => router.reload({ only: ['review'] }), 3_000);
        return () => clearInterval(timer);
    }, [live]);

    return (
        <>
            <Head title={`${row.owner}/${row.repo} #${row.pr}`} />
            <AppLayout active="reviews">
                <div className="flex flex-col gap-5">
                    <div>
                        <BackLink />
                        <header className="mt-3 flex flex-wrap items-start justify-between gap-4">
                            <div className="min-w-0">
                                <div className="flex flex-wrap items-center gap-2">
                                    <h1 className="truncate text-2xl font-semibold tracking-tight text-slate-900">
                                        {row.owner}/{row.repo} <span className="text-slate-400">#{row.pr}</span>
                                    </h1>
                                    <span className="rounded bg-slate-100 px-2 py-0.5 text-xs font-medium text-slate-600">
                                        {KIND_LABEL[row.kind] ?? row.kind}
                                    </span>
                                </div>
                                <p className="mt-1 text-sm text-slate-500">
                                    Reviewed {formatWhen(row.started_at ?? row.created_at)}
                                </p>
                            </div>
                            <div className="flex items-center gap-2">
                                <Badge tone={STATUS_TONE[row.status] ?? 'neutral'}>
                                    {STATUS_LABEL[row.status] ?? row.status}
                                </Badge>
                                <a
                                    href={prUrl}
                                    target="_blank"
                                    rel="noreferrer noopener"
                                    className="inline-flex h-8 items-center justify-center gap-1.5 rounded-lg border border-slate-300 bg-white px-3 text-sm font-medium text-slate-700 shadow-sm transition-colors hover:bg-slate-50 hover:text-slate-900"
                                >
                                    View PR on GitHub <span aria-hidden="true">↗</span>
                                </a>
                            </div>
                        </header>
                    </div>

                    {row.error ? (
                        <Card className="border-red-200 bg-red-50/40">
                            <CardHeader>
                                <CardTitle className="text-red-700">Review failed</CardTitle>
                            </CardHeader>
                            <CardContent>
                                <pre className="overflow-x-auto text-sm whitespace-pre-wrap text-red-700">
                                    {row.error}
                                </pre>
                            </CardContent>
                        </Card>
                    ) : null}

                    <div className="grid gap-5 lg:grid-cols-3">
                        <Card className="lg:col-span-2">
                            <CardHeader className="flex-row items-center justify-between">
                                <CardTitle>Review</CardTitle>
                                {live ? (
                                    <span className="inline-flex items-center gap-2 text-xs font-medium text-sky-700">
                                        <span className="size-1.5 animate-pulse rounded-full bg-sky-500" />
                                        Live — updates automatically
                                    </span>
                                ) : null}
                            </CardHeader>
                            <CardContent>
                                {row.markdown ? (
                                    <Markdown source={row.markdown} />
                                ) : (
                                    <div className="flex flex-col items-center gap-2 py-10 text-center">
                                        {live ? (
                                            <span className="size-5 animate-spin rounded-full border-2 border-slate-200 border-t-slate-600" />
                                        ) : null}
                                        <p className="text-sm text-slate-500">
                                            {row.status === 'queued'
                                                ? 'Queued for review. Results will appear here when the review finishes.'
                                                : row.status === 'running'
                                                  ? 'Review in progress. This page updates automatically.'
                                                  : 'No review content was recorded.'}
                                        </p>
                                    </div>
                                )}
                            </CardContent>
                        </Card>

                        <div className="flex flex-col gap-5">
                            <Card>
                                <CardHeader>
                                    <CardTitle>Details</CardTitle>
                                </CardHeader>
                                <CardContent>
                                    <dl className="divide-y divide-slate-100">
                                        <MetaRow label="Score">
                                            <ScoreChip score={row.score} />
                                        </MetaRow>
                                        <MetaRow label="Model">
                                            <span className="block break-words">{row.model ?? '—'}</span>
                                            {row.served_model && row.served_model !== row.model ? (
                                                <span className="mt-0.5 block text-xs text-amber-600">
                                                    served {row.served_model}
                                                </span>
                                            ) : null}
                                        </MetaRow>
                                        <MetaRow label="Duration">
                                            <span className="tabular-nums">
                                                {formatDuration(elapsedSeconds(row.started_at, row.finished_at))}
                                            </span>
                                        </MetaRow>
                                        <MetaRow label="Started">{formatWhen(row.started_at)}</MetaRow>
                                        <MetaRow label="Finished">{formatWhen(row.finished_at)}</MetaRow>
                                        <MetaRow label="Commit">
                                            <span className="font-mono text-xs">
                                                {row.head_sha?.slice(0, 12) ?? '—'}
                                            </span>
                                        </MetaRow>
                                        <MetaRow label="GitHub comment">
                                            <span className="font-mono text-xs">{row.github_comment_id ?? '—'}</span>
                                        </MetaRow>
                                    </dl>
                                </CardContent>
                            </Card>
                        </div>
                    </div>
                </div>
            </AppLayout>
        </>
    );
}
