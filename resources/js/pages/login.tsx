import { Head, useForm } from '@inertiajs/react';
import { type FormEvent } from 'react';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';

interface LoginProps {
    googleEnabled: boolean;
    status?: string | null;
}

export default function Login({ googleEnabled, status }: LoginProps) {
    const form = useForm({ email: '', password: '', remember: false });
    const error = form.errors.email ?? form.errors.password ?? status ?? null;

    function onSubmit(event: FormEvent) {
        event.preventDefault();
        form.post('/login', {
            onFinish: () => form.reset('password'),
        });
    }

    return (
        <>
            <Head title="Sign in" />
            <div className="relative flex min-h-screen items-center justify-center overflow-hidden p-6">
                <div
                    aria-hidden="true"
                    className="pointer-events-none absolute inset-0 bg-[linear-gradient(to_right,#e2e8f0_1px,transparent_1px),linear-gradient(to_bottom,#e2e8f0_1px,transparent_1px)] bg-[size:56px_56px] opacity-40 [mask-image:radial-gradient(ellipse_at_center,black,transparent_70%)]"
                />
                <div
                    aria-hidden="true"
                    className="pointer-events-none absolute top-[-12rem] left-1/2 h-96 w-[40rem] -translate-x-1/2 rounded-full bg-sky-200/40 blur-3xl"
                />
                <div className="relative flex w-full max-w-sm flex-col gap-6">
                    <div className="flex flex-col items-center gap-3 text-center">
                        <span className="flex size-11 items-center justify-center rounded-xl bg-slate-900 text-white shadow-lg shadow-slate-900/10">
                            <svg viewBox="0 0 24 24" fill="none" className="size-5" aria-hidden="true">
                                <path
                                    d="M6 4v9a3 3 0 0 0 3 3h6"
                                    stroke="currentColor"
                                    strokeWidth="2"
                                    strokeLinecap="round"
                                />
                                <circle cx="6" cy="4" r="2" fill="currentColor" />
                                <circle cx="18" cy="16" r="2" fill="currentColor" />
                                <path d="M18 8v6" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
                                <circle cx="18" cy="6" r="2" fill="currentColor" />
                            </svg>
                        </span>
                        <div>
                            <h1 className="text-xl font-semibold tracking-tight text-slate-900">PR-Agent</h1>
                            <p className="mt-0.5 text-sm text-slate-500">Review console for your pull requests</p>
                        </div>
                    </div>

                    <Card className="shadow-lg shadow-slate-900/5">
                        <CardHeader>
                            <CardTitle>Sign in</CardTitle>
                            <CardDescription>Use your dashboard account to continue.</CardDescription>
                        </CardHeader>
                        <CardContent className="flex flex-col gap-4">
                            {googleEnabled ? (
                                <>
                                    <a
                                        href="/auth/google/redirect"
                                        className="inline-flex h-10 w-full shrink-0 items-center justify-center gap-2 rounded-lg border border-slate-300 bg-white px-4 text-sm font-medium text-slate-700 shadow-sm transition-colors hover:bg-slate-50 hover:text-slate-900"
                                    >
                                        <svg viewBox="0 0 24 24" className="size-4" aria-hidden="true">
                                            <path
                                                fill="#4285F4"
                                                d="M22.56 12.25c0-.78-.07-1.53-.2-2.25H12v4.26h5.92a5.06 5.06 0 0 1-2.2 3.32v2.77h3.57c2.08-1.92 3.27-4.74 3.27-8.1Z"
                                            />
                                            <path
                                                fill="#34A853"
                                                d="M12 23c2.97 0 5.46-.98 7.28-2.66l-3.57-2.77c-.98.66-2.23 1.06-3.71 1.06-2.86 0-5.29-1.93-6.16-4.53H2.18v2.84A11 11 0 0 0 12 23Z"
                                            />
                                            <path
                                                fill="#FBBC05"
                                                d="M5.84 14.1a6.6 6.6 0 0 1 0-4.2V7.06H2.18a11 11 0 0 0 0 9.88l3.66-2.84Z"
                                            />
                                            <path
                                                fill="#EA4335"
                                                d="M12 5.38c1.62 0 3.06.56 4.21 1.64l3.15-3.15C17.45 2.09 14.97 1 12 1A11 11 0 0 0 2.18 7.06l3.66 2.84C6.71 7.3 9.14 5.38 12 5.38Z"
                                            />
                                        </svg>
                                        Continue with Google
                                    </a>
                                    <div className="flex items-center gap-3">
                                        <span className="h-px flex-1 bg-slate-200" />
                                        <span className="text-[11px] font-medium tracking-wider text-slate-400 uppercase">
                                            or
                                        </span>
                                        <span className="h-px flex-1 bg-slate-200" />
                                    </div>
                                </>
                            ) : null}

                            <form className="flex flex-col gap-3" onSubmit={onSubmit}>
                                <label htmlFor="login-email" className="flex flex-col gap-1.5">
                                    <span className="text-xs font-medium text-slate-600">Email</span>
                                    <Input
                                        id="login-email"
                                        type="email"
                                        autoComplete="username"
                                        placeholder="you@example.com"
                                        value={form.data.email}
                                        onChange={(e) => form.setData('email', e.target.value)}
                                        required
                                    />
                                </label>
                                <label htmlFor="login-password" className="flex flex-col gap-1.5">
                                    <span className="text-xs font-medium text-slate-600">Password</span>
                                    <Input
                                        id="login-password"
                                        type="password"
                                        autoComplete="current-password"
                                        placeholder="••••••••"
                                        value={form.data.password}
                                        onChange={(e) => form.setData('password', e.target.value)}
                                        required
                                    />
                                </label>
                                {error ? (
                                    <p
                                        role="alert"
                                        className="rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700"
                                    >
                                        {error}
                                    </p>
                                ) : null}
                                <Button type="submit" disabled={form.processing} className="mt-1 w-full">
                                    {form.processing ? 'Signing in…' : 'Sign in'}
                                </Button>
                            </form>
                        </CardContent>
                    </Card>

                    <p className="text-center text-xs text-slate-400">
                        Access is invitation-only. Ask an administrator for an account.
                    </p>
                </div>
            </div>
        </>
    );
}
