import { Head, Link } from '@inertiajs/react';
import { BrandMark } from '@/components/brand-mark';

interface Props {
    error: {
        status: number;
        message: string;
    };
}

export default function Error({ error }: Props) {
    return (
        <>
            <Head title={`${error.status} Error`} />
            <div className="relative flex min-h-screen items-center justify-center overflow-hidden bg-slate-50 px-6 text-slate-900">
                <div
                    aria-hidden="true"
                    className="pointer-events-none absolute inset-0 bg-[linear-gradient(to_right,#cbd5e1_1px,transparent_1px),linear-gradient(to_bottom,#cbd5e1_1px,transparent_1px)] bg-[size:28px_28px] opacity-30 [mask-image:radial-gradient(ellipse_at_center,black,transparent_70%)]"
                />
                <main className="relative flex flex-col items-center gap-5 text-center">
                    <BrandMark size="xl" />
                    <div className="flex items-center gap-3 rounded-xl border border-slate-200 bg-white px-5 py-3 shadow-sm">
                        <span className="border-r border-slate-200 pr-3 font-pixel text-2xl font-bold text-slate-900">
                            {error.status}
                        </span>
                        <p className="text-sm text-slate-600">{error.message}</p>
                    </div>
                    <Link
                        href="/reviews"
                        className="inline-flex h-9 items-center justify-center rounded-lg bg-slate-900 px-4 text-sm font-medium text-white shadow-sm transition-colors hover:bg-slate-800"
                    >
                        Back to reviews
                    </Link>
                </main>
            </div>
        </>
    );
}
