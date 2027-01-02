import type { HTMLAttributes } from 'react';
import { cn } from '@/libs/clsx';

type TBadgeTone = 'neutral' | 'success' | 'danger' | 'info' | 'warning';

const TONES: Record<TBadgeTone, string> = {
    neutral: 'bg-slate-100 text-slate-700 ring-slate-200',
    success: 'bg-emerald-50 text-emerald-700 ring-emerald-200',
    danger: 'bg-red-50 text-red-700 ring-red-200',
    info: 'bg-sky-50 text-sky-700 ring-sky-200',
    warning: 'bg-amber-50 text-amber-800 ring-amber-200',
};

const DOTS: Record<TBadgeTone, string> = {
    neutral: 'bg-slate-400',
    success: 'bg-emerald-500',
    danger: 'bg-red-500',
    info: 'bg-sky-500 animate-pulse',
    warning: 'bg-amber-500 animate-pulse',
};

/** Maps a review status onto a tone. Kept here so every view colours it the same. */
export const STATUS_TONE: Record<string, TBadgeTone> = {
    success: 'success',
    failed: 'danger',
    running: 'info',
    queued: 'warning',
};

export function Badge({
    tone = 'neutral',
    className,
    children,
    ...props
}: HTMLAttributes<HTMLSpanElement> & { tone?: TBadgeTone }) {
    return (
        <span
            className={cn(
                'inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-medium whitespace-nowrap ring-1 ring-inset',
                TONES[tone],
                className,
            )}
            {...props}
        >
            <span aria-hidden className={cn('size-1.5 rounded-full', DOTS[tone])} />
            {children}
        </span>
    );
}

/** Display labels are separate from API status values. */
export const STATUS_LABEL: Record<string, string> = {
    queued: 'Queued',
    running: 'Reviewing',
    success: 'Completed',
    failed: 'Failed',
};

/** Human names for the review kinds the API records. */
export const KIND_LABEL: Record<string, string> = {
    review: 'Review',
    describe: 'Describe',
    improve: 'Improve',
};

export const AGENT_STATUS_TONE: Record<string, TBadgeTone> = {
    running: 'info',
    success: 'success',
    failed: 'danger',
    timed_out: 'warning',
    budget_exhausted: 'warning',
};

export const AGENT_STATUS_LABEL: Record<string, string> = {
    running: 'Running',
    success: 'Completed',
    failed: 'Failed',
    timed_out: 'Timed out',
    budget_exhausted: 'Turn limit',
};

export const AGENT_KIND_LABEL: Record<string, string> = {
    review: 'PR review',
    autofix: 'PR fix',
    code_scanning: 'Code scanning',
    sync_conflicts: 'Sync conflict',
    sync_quality: 'Sync quality',
    other: 'Agent task',
};
