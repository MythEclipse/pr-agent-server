import { Head, Link } from '@inertiajs/react';
import { type ReactNode } from 'react';
import { Markdown } from '@/components/markdown';
import { AGENT_KIND_LABEL, AGENT_STATUS_LABEL, AGENT_STATUS_TONE, Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import AppLayout from '@/layouts/AppLayout';
import { cn } from '@/libs/clsx';
import { elapsedSeconds, formatDuration, formatWhen } from '@/libs/format-when';
import { useLivePoll } from '@/libs/use-live-poll';
import { type AgentRunRow, runTitle } from './index';

export interface AgentStepRow {
    id: number;
    run_id: number;
    seq: number;
    turn: number;
    step_type: string;
    tool_call_id: string | null;
    tool_name: string | null;
    command: string | null;
    content: string | null;
    exit_code: number | null;
    timed_out: boolean;
    truncated_bytes: number;
    duration_ms: number | null;
    prompt_tokens: number | null;
    completion_tokens: number | null;
    created_at: string;
}

interface Props {
    run: AgentRunRow;
    steps: AgentStepRow[];
}

function MetaRow({ label, children }: { label: string; children: ReactNode }) {
    return (
        <div className="flex items-start justify-between gap-4 py-2.5">
            <dt className="shrink-0 text-xs font-medium tracking-wide text-slate-500 uppercase">{label}</dt>
            <dd className="min-w-0 text-right text-sm text-slate-800">{children}</dd>
        </div>
    );
}

function StepCard({ step }: { step: AgentStepRow }) {
    if (step.step_type === 'tool') {
        const isTerminal = !step.tool_name || step.tool_name === 'terminal';
        const isRunning =
            !step.timed_out && step.exit_code === null && step.duration_ms === null && step.content === null;
        const failed = step.timed_out || (step.exit_code !== null && step.exit_code !== 0);
        const statusLabel = step.timed_out
            ? 'TIMEOUT'
            : step.exit_code !== null
              ? `exit ${step.exit_code}`
              : isRunning
                ? 'running'
                : 'done';
        const statusTone = step.timed_out
            ? 'bg-amber-500/20 text-amber-300'
            : failed
              ? 'bg-red-500/20 text-red-300'
              : isRunning
                ? 'bg-sky-500/20 text-sky-300'
                : 'bg-emerald-500/20 text-emerald-300';
        const showOutput = step.content !== null || step.duration_ms !== null || step.exit_code !== null;
        return (
            <div className="overflow-hidden rounded-xl border border-slate-800 bg-slate-950 text-slate-100 shadow-sm">
                <div
                    className={cn(
                        'flex flex-wrap items-center justify-between gap-2 bg-slate-900/90 px-4 py-2.5 text-xs',
                        showOutput && 'border-b border-slate-800',
                    )}
                >
                    <div className="flex min-w-0 items-center gap-2">
                        <span className="shrink-0 rounded bg-slate-800 px-1.5 py-0.5 font-mono text-[11px] text-slate-300">
                            T{step.turn} · #{step.seq}
                        </span>
                        {isTerminal ? (
                            <span className="shrink-0 font-mono text-emerald-400">$</span>
                        ) : (
                            <span className="shrink-0 rounded bg-sky-500/20 px-1.5 py-0.5 font-mono text-[11px] text-sky-300">
                                {step.tool_name}
                            </span>
                        )}
                        <code className="truncate font-mono text-slate-100">
                            {step.command || step.tool_name || 'tool'}
                        </code>
                    </div>
                    <div className="flex shrink-0 items-center gap-2 font-mono text-[11px]">
                        {step.duration_ms !== null ? (
                            <span className="text-slate-400 tabular-nums">{step.duration_ms}ms</span>
                        ) : null}
                        {step.truncated_bytes > 0 ? (
                            <span className="rounded bg-amber-500/20 px-1.5 py-0.5 text-amber-300">
                                truncated {step.truncated_bytes}B
                            </span>
                        ) : null}
                        <span className={cn('rounded px-1.5 py-0.5 font-semibold', statusTone)}>{statusLabel}</span>
                    </div>
                </div>
                {showOutput ? (
                    <pre className="max-h-96 overflow-auto px-4 py-3 font-mono text-xs leading-relaxed whitespace-pre-wrap break-words text-slate-200">
                        {step.content ?? '(no output)'}
                    </pre>
                ) : null}
            </div>
        );
    }

    if (step.step_type === 'retry') {
        return (
            <div className="rounded-xl border border-sky-200 bg-sky-50/70 px-4 py-3 text-sm text-sky-900">
                <div className="mb-1 flex flex-wrap items-center justify-between gap-2 text-xs font-medium text-sky-700">
                    <span>
                        Turn {step.turn} · #{step.seq} · Reconnecting
                    </span>
                    <span className="flex items-center gap-2 font-mono text-[11px]">
                        {step.timed_out ? (
                            <span className="rounded bg-amber-500/20 px-1.5 py-0.5 font-semibold text-amber-800">
                                TIMEOUT
                            </span>
                        ) : null}
                        {step.duration_ms !== null ? (
                            <span className="tabular-nums">wait {step.duration_ms}ms</span>
                        ) : null}
                        <span>{formatWhen(step.created_at)}</span>
                    </span>
                </div>
                <p className="font-mono text-xs break-words">{step.content ?? 'Retrying connection…'}</p>
            </div>
        );
    }

    if (step.step_type === 'error') {
        return (
            <div className="rounded-xl border border-amber-200 bg-amber-50/70 px-4 py-3 text-sm text-amber-900">
                <div className="mb-1 flex items-center justify-between gap-2 text-xs font-medium text-amber-700">
                    <span>
                        Turn {step.turn} · #{step.seq} · Tool error ({step.tool_name ?? 'unknown'})
                    </span>
                    <span className="font-mono text-[11px]">{formatWhen(step.created_at)}</span>
                </div>
                <pre className="overflow-x-auto font-mono text-xs whitespace-pre-wrap break-words">
                    {step.content ?? ''}
                </pre>
            </div>
        );
    }

    return (
        <div className="rounded-xl border border-slate-200 bg-white px-4 py-3 shadow-sm">
            <div className="mb-2 flex flex-wrap items-center justify-between gap-2 text-xs text-slate-500">
                <span className="font-medium text-slate-700">
                    Turn {step.turn} · #{step.seq} · Assistant
                </span>
                <span className="flex items-center gap-2 font-mono text-[11px] tabular-nums">
                    {step.prompt_tokens !== null || step.completion_tokens !== null ? (
                        <span>
                            {step.prompt_tokens ?? 0} in / {step.completion_tokens ?? 0} out
                        </span>
                    ) : null}
                    <span>{formatWhen(step.created_at)}</span>
                </span>
            </div>
            <div className="text-sm text-slate-700">
                <Markdown source={step.content ?? ''} />
            </div>
        </div>
    );
}

export default function AgentShow({ run, steps }: Props) {
    const live = run.status === 'running';
    const prUrl = run.repo && run.pr !== null ? `https://github.com/${run.repo}/pull/${run.pr}` : null;
    const poll = useLivePoll({
        enabled: live,
        only: ['run', 'steps'],
        intervalMs: 2_000,
    });

    return (
        <>
            <Head title={`${runTitle(run)} · Agent`} />
            <AppLayout active="agent">
                <div className="flex flex-col gap-5">
                    <div>
                        <Link
                            href="/agent"
                            className="inline-flex items-center gap-1.5 text-sm text-slate-500 transition-colors hover:text-slate-900"
                        >
                            <span aria-hidden="true">←</span> Agent runs
                        </Link>
                        <header className="mt-3 flex flex-wrap items-start justify-between gap-4">
                            <div className="min-w-0">
                                <div className="flex flex-wrap items-center gap-2">
                                    <h1 className="truncate text-2xl font-semibold tracking-tight text-slate-900">
                                        {runTitle(run)}
                                    </h1>
                                    <span className="rounded bg-slate-100 px-2 py-0.5 text-xs font-medium text-slate-600">
                                        {AGENT_KIND_LABEL[run.kind] ?? run.kind}
                                    </span>
                                </div>
                                <p className="mt-1 text-sm text-slate-500">
                                    Started {formatWhen(run.started_at)} ·{' '}
                                    <span className="font-mono text-xs">{run.label}</span>
                                </p>
                            </div>
                            <div className="flex items-center gap-2">
                                <Badge tone={AGENT_STATUS_TONE[run.status] ?? 'neutral'}>
                                    {AGENT_STATUS_LABEL[run.status] ?? run.status}
                                </Badge>
                                {prUrl ? (
                                    <a
                                        href={prUrl}
                                        target="_blank"
                                        rel="noreferrer noopener"
                                        className="inline-flex h-8 items-center justify-center gap-1.5 rounded-lg border border-slate-300 bg-white px-3 text-sm font-medium text-slate-700 shadow-sm transition-colors hover:bg-slate-50 hover:text-slate-900"
                                    >
                                        View PR on GitHub <span aria-hidden="true">↗</span>
                                    </a>
                                ) : null}
                            </div>
                        </header>
                    </div>

                    {run.error ? (
                        <Card className="border-red-200 bg-red-50/40">
                            <CardHeader>
                                <CardTitle className="text-red-700">Agent stopped with error</CardTitle>
                            </CardHeader>
                            <CardContent>
                                <pre className="overflow-x-auto text-sm whitespace-pre-wrap text-red-700">
                                    {run.error}
                                </pre>
                            </CardContent>
                        </Card>
                    ) : null}

                    <div className="grid gap-5 lg:grid-cols-3">
                        <div className="flex flex-col gap-4 lg:col-span-2">
                            <Card>
                                <CardHeader className="flex-row flex-wrap items-center justify-between gap-2">
                                    <CardTitle>Process trace ({steps.length} steps)</CardTitle>
                                    <div className="flex flex-wrap items-center gap-2">
                                        {poll.state === 'reconnecting' ? (
                                            <span className="inline-flex items-center gap-2 rounded-full border border-amber-200 bg-amber-50 px-2.5 py-1 text-xs font-medium text-amber-800">
                                                <span className="size-1.5 animate-pulse rounded-full bg-amber-500" />
                                                Reconnecting
                                                {poll.nextRetrySec > 0 ? ` in ${poll.nextRetrySec}s` : ''} (attempt{' '}
                                                {poll.attempt})
                                            </span>
                                        ) : live ? (
                                            <span className="inline-flex items-center gap-2 text-xs font-medium text-sky-700">
                                                <span
                                                    className={cn(
                                                        'size-1.5 rounded-full bg-sky-500',
                                                        poll.state === 'syncing' ? 'animate-ping' : 'animate-pulse',
                                                    )}
                                                />
                                                {poll.state === 'syncing' ? 'Syncing…' : 'Live — every 2s'}
                                            </span>
                                        ) : null}
                                        {live || poll.state === 'reconnecting' ? (
                                            <Button
                                                variant="outline"
                                                size="sm"
                                                onClick={poll.reconnectNow}
                                                disabled={poll.state === 'syncing'}
                                            >
                                                {poll.state === 'reconnecting' ? 'Reconnect now' : 'Reconnect'}
                                            </Button>
                                        ) : null}
                                    </div>
                                </CardHeader>
                                {poll.state === 'reconnecting' && poll.lastError ? (
                                    <div className="mx-6 mb-2 rounded-lg border border-amber-200 bg-amber-50/70 px-3 py-2 text-xs text-amber-800">
                                        Live updates paused: {poll.lastError}. Retrying automatically with backoff, or
                                        click <strong>Reconnect now</strong>.
                                    </div>
                                ) : null}
                                <CardContent className="flex flex-col gap-3">
                                    {steps.length === 0 ? (
                                        <div className="flex flex-col items-center gap-2 py-10 text-center">
                                            {live ? (
                                                <span className="size-5 animate-spin rounded-full border-2 border-slate-200 border-t-slate-600" />
                                            ) : null}
                                            <p className="text-sm text-slate-500">
                                                {live
                                                    ? 'Waiting for the first model turn and terminal call…'
                                                    : 'No execution steps were recorded for this run.'}
                                            </p>
                                        </div>
                                    ) : (
                                        steps.map((step) => <StepCard key={step.id} step={step} />)
                                    )}
                                </CardContent>
                            </Card>

                            {run.final_response ? (
                                <Card>
                                    <CardHeader>
                                        <CardTitle>Final response</CardTitle>
                                    </CardHeader>
                                    <CardContent>
                                        <Markdown source={run.final_response} />
                                    </CardContent>
                                </Card>
                            ) : null}

                            <Card>
                                <CardHeader>
                                    <CardTitle>Task prompt</CardTitle>
                                </CardHeader>
                                <CardContent>
                                    <details>
                                        <summary className="cursor-pointer text-sm font-medium text-slate-600 hover:text-slate-900">
                                            Show prompt sent to the agent
                                        </summary>
                                        <pre className="mt-3 max-h-96 overflow-auto rounded-lg bg-slate-50 p-3 font-mono text-xs whitespace-pre-wrap break-words text-slate-700">
                                            {run.prompt}
                                        </pre>
                                    </details>
                                </CardContent>
                            </Card>
                        </div>

                        <div className="flex flex-col gap-5">
                            <Card>
                                <CardHeader>
                                    <CardTitle>Details</CardTitle>
                                </CardHeader>
                                <CardContent>
                                    <dl className="divide-y divide-slate-100">
                                        <MetaRow label="Tool">
                                            <span className="rounded bg-slate-900 px-1.5 py-0.5 font-mono text-xs text-white">
                                                {run.tool_name}
                                            </span>
                                        </MetaRow>
                                        <MetaRow label="Turns">
                                            <span className="tabular-nums">
                                                {run.max_turns > 0
                                                    ? `${run.turns_used} / ${run.max_turns}`
                                                    : `${run.turns_used} (unlimited)`}
                                            </span>
                                        </MetaRow>
                                        <MetaRow label="Commands">
                                            <span className="tabular-nums">{run.tool_calls_count}</span>
                                        </MetaRow>
                                        <MetaRow label="Tokens">
                                            <span className="block tabular-nums">
                                                {run.total_tokens.toLocaleString()}
                                            </span>
                                            <span className="block text-xs text-slate-400 tabular-nums">
                                                {run.prompt_tokens.toLocaleString()} in ·{' '}
                                                {run.completion_tokens.toLocaleString()} out
                                            </span>
                                        </MetaRow>
                                        <MetaRow label="Model">
                                            <span className="block break-words">{run.model}</span>
                                            {run.served_model && rowServedMismatch(run.model, run.served_model) ? (
                                                <span className="mt-0.5 block text-xs text-amber-600">
                                                    served {run.served_model}
                                                </span>
                                            ) : null}
                                        </MetaRow>
                                        <MetaRow label="Duration">
                                            <span className="tabular-nums">
                                                {formatDuration(elapsedSeconds(run.started_at, run.finished_at))}
                                            </span>
                                        </MetaRow>
                                        <MetaRow label="Started">{formatWhen(run.started_at)}</MetaRow>
                                        <MetaRow label="Finished">{formatWhen(run.finished_at)}</MetaRow>
                                        <MetaRow label="Label">
                                            <span className="font-mono text-xs">{run.label}</span>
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

function rowServedMismatch(model: string, served: string): boolean {
    return served !== model;
}
