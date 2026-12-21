import { Link, usePage } from '@inertiajs/react';
import { type ReactNode } from 'react';
import { BrandMark } from '@/components/brand-mark';
import { SignOutButton } from '@/components/sign-out-button';
import { cn } from '@/libs/clsx';

export interface SharedAuthUser {
    id: number;
    name: string;
    email: string;
    role: string;
    isAdmin: boolean;
}

export function useAuthUser(): SharedAuthUser | null {
    const page = usePage<{ auth?: { user?: SharedAuthUser | null } }>();
    return page.props.auth?.user ?? null;
}

function ReviewsIcon() {
    return (
        <svg viewBox="0 0 24 24" fill="none" className="size-4" aria-hidden="true">
            <path d="M5 6h14M5 12h14M5 18h9" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
        </svg>
    );
}

function TerminalIcon() {
    return (
        <svg viewBox="0 0 24 24" fill="none" className="size-4" aria-hidden="true">
            <rect x="3" y="4" width="18" height="16" rx="2.5" stroke="currentColor" strokeWidth="2" />
            <path
                d="m7 9 3 3-3 3M13 15h4"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
            />
        </svg>
    );
}

export default function AppLayout({
    children,
    active = 'reviews',
}: {
    children: ReactNode;
    active?: 'reviews' | 'agent';
}) {
    const user = useAuthUser();
    const identity = user?.email ?? user?.name ?? 'Signed in';
    const navClass = (isActive: boolean) =>
        cn(
            'flex items-center gap-2.5 rounded-lg px-3 py-2 text-sm font-medium transition-colors',
            isActive ? 'bg-slate-900 text-white shadow-sm' : 'text-slate-600 hover:bg-slate-100 hover:text-slate-900',
        );

    return (
        <div className="min-h-screen">
            <aside className="fixed inset-y-0 left-0 z-30 hidden w-64 flex-col border-r border-slate-200 bg-white lg:flex">
                <Link href="/reviews" className="group flex items-center gap-3 px-5 py-5">
                    <BrandMark size="md" className="transition-transform group-hover:-translate-y-0.5" />
                    <span className="flex flex-col leading-tight">
                        <span className="font-pixel text-base font-bold tracking-wide text-slate-900">PR-Agent</span>
                        <span className="text-[11px] font-medium tracking-wider text-slate-500 uppercase">
                            Review console
                        </span>
                    </span>
                </Link>

                <nav className="flex-1 space-y-1 px-3 py-2">
                    <p className="px-3 pb-1 text-[11px] font-semibold tracking-wider text-slate-400 uppercase">
                        Workspace
                    </p>
                    <Link href="/reviews" className={navClass(active === 'reviews')}>
                        <ReviewsIcon />
                        Reviews
                    </Link>
                    <Link href="/agent" className={navClass(active === 'agent')}>
                        <TerminalIcon />
                        Agent runs
                    </Link>
                </nav>

                <div className="border-t border-slate-200 p-3">
                    <div className="mb-2 flex items-center gap-2.5 px-2">
                        <span className="flex size-8 shrink-0 items-center justify-center rounded-full bg-slate-100 text-xs font-semibold text-slate-600">
                            {identity.slice(0, 1).toUpperCase()}
                        </span>
                        <span className="min-w-0">
                            <span className="block truncate text-xs font-medium text-slate-700">
                                {user?.name ?? 'Operator'}
                            </span>
                            <span className="block truncate text-xs text-slate-400">{identity}</span>
                        </span>
                    </div>
                    <SignOutButton className="w-full" />
                </div>
            </aside>

            <header className="sticky top-0 z-30 flex items-center justify-between gap-3 border-b border-slate-200 bg-white/90 px-4 py-3 backdrop-blur lg:hidden">
                <Link href="/reviews" className="flex items-center gap-2.5">
                    <BrandMark size="sm" />
                    <span className="font-pixel text-base font-bold tracking-wide text-slate-900">PR-Agent</span>
                </Link>
                <nav className="flex items-center gap-2">
                    <Link
                        href="/reviews"
                        className={cn(
                            'rounded-lg px-2.5 py-1.5 text-sm font-medium',
                            active === 'reviews' ? 'bg-slate-900 text-white' : 'text-slate-600 hover:bg-slate-100',
                        )}
                    >
                        Reviews
                    </Link>
                    <Link
                        href="/agent"
                        className={cn(
                            'rounded-lg px-2.5 py-1.5 text-sm font-medium',
                            active === 'agent' ? 'bg-slate-900 text-white' : 'text-slate-600 hover:bg-slate-100',
                        )}
                    >
                        Agent
                    </Link>
                    <SignOutButton />
                </nav>
            </header>

            <div className="lg:pl-64">
                <main className="mx-auto w-full max-w-6xl px-4 py-6 sm:px-6 lg:px-8 lg:py-10">{children}</main>
            </div>
        </div>
    );
}
