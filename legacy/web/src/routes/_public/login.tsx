// The login page. Access is by INVITATION ONLY: this form never offers to create
// an account, because better-auth's role field is `input: false` and a signup
// path would have nowhere to put a role.
//
// Two ways in:
//   - email + password, for the admin account seeded at deploy time;
//   - Google, for any address on the server's AUTH_ALLOWED_EMAILS list. Google
//     authenticates anybody, so the allowlist — not this page — is the boundary.

import { createFileRoute, redirect, useNavigate } from "@tanstack/react-router"
import { type FormEvent, useState } from "react"
import { Button } from "#/components/ui/button.tsx"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "#/components/ui/card.tsx"
import { Input } from "#/components/ui/input.tsx"
import { authClient } from "#/libs/auth/client.ts"
import { getCachedSession } from "#/router.tsx"

export const Route = createFileRoute("/_public/login")({
	validateSearch: (search: Record<string, unknown>): { error?: string } => ({
		error: typeof search.error === "string" ? search.error : undefined,
	}),
	beforeLoad: async ({ context }) => {
		const session = await getCachedSession(context.queryClient)
		const user = session.data?.user as { role?: string } | undefined
		if (user?.role === "admin") throw redirect({ to: "/reviews" })
	},
	component: LoginPage,
})

function LoginPage() {
	const navigate = useNavigate()
	const { error: callbackError } = Route.useSearch()
	const [email, setEmail] = useState("")
	const [password, setPassword] = useState("")
	const [error, setError] = useState<string | null>(null)
	const [pending, setPending] = useState(false)
	const [googlePending, setGooglePending] = useState(false)

	async function onSubmit(event: FormEvent) {
		event.preventDefault()
		setPending(true)
		setError(null)
		try {
			const result = await authClient.signIn.email({ email, password })
			if (result.error) {
				setError(result.error.message ?? "Sign-in failed. Try again.")
				return
			}
			await navigate({ to: "/reviews" })
		} catch {
			setError("Network error while signing in. Please try again.")
		} finally {
			setPending(false)
		}
	}

	async function onGoogle() {
		setGooglePending(true)
		setError(null)
		try {
			const result = await authClient.signIn.social({
				provider: "google",
				callbackURL: `${window.location.origin}/reviews`,
				errorCallbackURL: `${window.location.origin}/login`,
			})
			if (result?.error) {
				setError(result.error.message ?? "Google Sign-in failed. Try again.")
				setGooglePending(false)
			}
		} catch {
			setError("Network error starting Google sign-in. Please try again.")
			setGooglePending(false)
		}
	}

	// The server's rejection message is shown verbatim: it is written to be safe
	// (it does not say whether the address exists, or who IS allowed). A callback
	// error arrives as a CODE from better-auth, so it needs translating — showing
	// the operator a bare "redirect_uri_mismatch" tells them nothing actionable.
	const shownError = error ?? describeOAuthError(callbackError)

	return (
		<div className="flex flex-col gap-6">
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
					<Button
						type="button"
						variant="outline"
						onClick={onGoogle}
						disabled={googlePending}
						className="w-full"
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
						{googlePending ? "Redirecting…" : "Continue with Google"}
					</Button>

					<div className="flex items-center gap-3">
						<span className="h-px flex-1 bg-slate-200" />
						<span className="text-[11px] font-medium tracking-wider text-slate-400 uppercase">
							or
						</span>
						<span className="h-px flex-1 bg-slate-200" />
					</div>

					<form className="flex flex-col gap-3" onSubmit={onSubmit}>
						<label htmlFor="login-email" className="flex flex-col gap-1.5">
							<span className="text-xs font-medium text-slate-600">Email</span>
							<Input
								id="login-email"
								type="email"
								autoComplete="username"
								placeholder="you@example.com"
								value={email}
								onChange={(e) => setEmail(e.target.value)}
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
								value={password}
								onChange={(e) => setPassword(e.target.value)}
								required
							/>
						</label>
						{shownError ? (
							<p
								role="alert"
								className="rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700"
							>
								{shownError}
							</p>
						) : null}
						<Button type="submit" disabled={pending} className="mt-1 w-full">
							{pending ? "Signing in…" : "Sign in"}
						</Button>
					</form>
				</CardContent>
			</Card>

			<p className="text-center text-xs text-slate-400">
				Access is invitation-only. Ask an administrator for an account.
			</p>
		</div>
	)
}

/**
 * Turn a better-auth callback error code into something an operator can act on.
 *
 * The redirect carries a short code (`?error=access_denied`), and rendering it raw
 * leaves the user staring at a slug. These are the codes better-auth actually
 * emits for this flow — measured, not guessed: `error?error=<code>` 302s to
 * `/?error=<code>` for every one of them.
 *
 * Unknown codes fall through as a generic message rather than the raw slug, so a
 * future change in better-auth never puts an internal identifier on screen.
 */
function describeOAuthError(code: string | undefined): string | null {
	if (!code) return null
	switch (code) {
		case "access_denied":
			return "Google sign-in was cancelled or denied. Try again."
		case "state_mismatch":
			return "This sign-in attempt expired or failed verification. Try again."
		case "redirect_uri_mismatch":
			return "Google rejected the callback URL. Ask the administrator to register it in Google Cloud."
		case "account_not_linked":
			return "This Google account is not linked to a dashboard account."
		case "email_not_found":
		case "not_allowed":
			return "This account does not have access to this dashboard."
		default:
			return "Google Sign-in failed. Please try again."
	}
}
