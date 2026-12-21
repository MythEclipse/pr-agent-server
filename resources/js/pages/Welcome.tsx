import { Head, Link } from '@inertiajs/react';
import { BrandMark } from '@/components/brand-mark';

interface Props {
    laravelVersion: string;
}

export default function Welcome({ laravelVersion }: Props) {
    return (
        <>
            <Head title="Automated PR Review Console" />
            <div className="relative flex min-h-screen items-center justify-center overflow-hidden bg-slate-50 p-6 text-slate-900">
                <div
                    aria-hidden="true"
                    className="pointer-events-none absolute inset-0 bg-[linear-gradient(to_right,#cbd5e1_1px,transparent_1px),linear-gradient(to_bottom,#cbd5e1_1px,transparent_1px)] bg-[size:28px_28px] opacity-35 [mask-image:radial-gradient(ellipse_at_center,black,transparent_75%)]"
                />
                <main className="relative flex w-full max-w-4xl flex-col overflow-hidden rounded-2xl border border-slate-200 bg-white shadow-xl shadow-slate-900/5 lg:flex-row">
                    <div className="flex flex-1 flex-col justify-between gap-6 p-8 lg:p-10">
                        <div className="flex flex-col gap-5">
                            <div className="flex items-center gap-3">
                                <BrandMark size="lg" />
                                <div className="leading-tight">
                                    <h1 className="font-pixel text-2xl font-bold tracking-wide text-slate-900">
                                        PR-Agent
                                    </h1>
                                    <p className="text-xs font-medium tracking-wider text-slate-500 uppercase">
                                        Review console
                                    </p>
                                </div>
                            </div>
                            <p className="text-sm leading-relaxed text-slate-600">
                                Automated pull request reviews, diff audits, queue monitoring, and instant scoring —
                                built on Rust and served through a crisp pixel-styled console.
                            </p>
                        </div>

                        <div className="flex flex-wrap items-center justify-between gap-4 border-t border-slate-100 pt-5">
                            <Link
                                href="/reviews"
                                className="inline-flex h-10 items-center justify-center rounded-lg bg-slate-900 px-5 text-sm font-medium text-white shadow-sm transition-colors hover:bg-slate-800"
                            >
                                Open console
                            </Link>
                            <span className="font-mono text-xs text-slate-400">Laravel Rust v{laravelVersion}</span>
                        </div>
                    </div>

                    <div className="relative flex shrink-0 items-center justify-center bg-[#090d16] p-4 lg:w-[440px]">
                        <img
                            src="/images/og-image.png"
                            alt="PR-Agent pixelated review console banner"
                            className="pixelated w-full rounded-lg border border-slate-800 object-cover"
                        />
                    </div>
                </main>
            </div>
        </>
    );
}
