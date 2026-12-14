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
		<Card className="w-full max-w-sm">
			<CardHeader>
				<CardTitle>PR-Agent</CardTitle>
				<CardDescription>Sign in to view PR reviews.</CardDescription>
			</CardHeader>
			<CardContent className="flex flex-col gap-4">
				<Button
					type="button"
					variant="outline"
					onClick={onGoogle}
					disabled={googlePending}
					className="w-full"
				>
					{googlePending ? "Redirecting…" : "Continue with Google"}
				</Button>

				<div className="flex items-center gap-3">
					<span className="h-px flex-1 bg-slate-200" />
					<span className="text-xs tracking-wide text-slate-400 uppercase">or</span>
					<span className="h-px flex-1 bg-slate-200" />
				</div>

				<form className="flex flex-col gap-3" onSubmit={onSubmit}>
					<Input
						type="email"
						autoComplete="username"
						placeholder="you@example.com"
						value={email}
						onChange={(e) => setEmail(e.target.value)}
						required
					/>
					<Input
						type="password"
						autoComplete="current-password"
						placeholder="••••••••"
						value={password}
						onChange={(e) => setPassword(e.target.value)}
						required
					/>
					{shownError ? <p className="text-sm text-red-600">{shownError}</p> : null}
					<Button type="submit" disabled={pending}>
						{pending ? "Signing in…" : "Sign in"}
					</Button>
				</form>
			</CardContent>
		</Card>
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
