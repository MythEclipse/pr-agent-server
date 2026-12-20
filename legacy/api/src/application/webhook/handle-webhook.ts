// GitHub webhook endpoint: verify the HMAC signature, filter to actionable
// pull_request events, then hand a review job to the queue. Answers GitHub
// immediately (well under the 10s webhook budget); the queue worker owns the
// review itself and the notifications that follow it.

import { createHmac, timingSafeEqual } from "node:crypto"
import { z } from "zod"
import type { Config } from "../../infrastructure/config/legacy-config.ts"

export type { ReviewJob } from "../queue/review-queue.ts"

/**
 * The only thing this handler needs from a queue: somewhere to put a job.
 *
 * Declared as a PORT rather than narrowed to the in-memory `ReviewQueue` class,
 * because both backends satisfy it and only one of them is asynchronous — which
 * is exactly what the caller must know to await it. Typing it as the class made
 * the Postgres backend's promise invisible here, and that is how it went
 * unhandled.
 */
export interface IReviewQueuePort {
	enqueue(job: {
		owner: string
		repo: string
		pr: number
		/** The PR's head commit from the delivery, when it carries one. */
		headSha?: string
	}): "queued" | "deduped" | Promise<"queued" | "deduped">
}

export interface WebhookEnv {
	cfg: Config
	privateKeyPem: string
	webhookSecret: string
	analyticsDir: string
	discordWebhookUrl: string
	discordAlertWebhookUrl: string
}

const webhookPayload = z.object({
	action: z.string().optional(),
	pull_request: z
		.object({
			number: z.number().int().positive().optional(),
			state: z.string().optional(),
			url: z.string().optional(),
			draft: z.boolean().optional(),
			head: z.object({ sha: z.string().optional() }).optional(),
		})
		.optional(),
})

export async function handleWebhook(
	env: WebhookEnv,
	body: string,
	signatureHeader: string | null,
	event: string,
	queue: IReviewQueuePort,
	/**
	 * Called when the delivery CREATED WORK, so the dashboard can show the review
	 * as `queued` before it runs.
	 *
	 * A port rather than a direct repository call, and optional: the history is
	 * bookkeeping, and a webhook must never fail because a bookkeeping table did.
	 * The verdict below is what decides — `deduped` means the queue already has
	 * this job, so a second row would be a duplicate the operator would read as a
	 * second review.
	 */
	onQueued?: (job: { owner: string; repo: string; pr: number }) => Promise<unknown> | unknown,
): Promise<{ status: number; body: unknown }> {
	// HMAC verification (sha256)
	if (!signatureHeader) {
		return { status: 403, body: { error: "missing signature" } }
	}
	// Buffer's hex decoder silently drops invalid suffixes and odd nibbles.
	// Validate the full wire value before decoding, and never authenticate with
	// the public, empty key when configuration is missing.
	if (!env.webhookSecret || !/^sha256=[0-9a-f]{64}$/i.test(signatureHeader)) {
		return { status: 403, body: { error: "invalid signature" } }
	}
	const sig = signatureHeader.slice(7)
	const expected = createHmac("sha256", env.webhookSecret).update(body).digest("hex")
	const a = Buffer.from(sig, "hex")
	const b = Buffer.from(expected, "hex")
	if (a.length !== b.length || !timingSafeEqual(a, b)) {
		return { status: 403, body: { error: "invalid signature" } }
	}

	if (event !== "pull_request") {
		return { status: 200, body: { ok: true, ignored: true } }
	}

	let payload: z.infer<typeof webhookPayload>
	try {
		const parsed = webhookPayload.safeParse(JSON.parse(body))
		if (!parsed.success) return { status: 400, body: { error: "invalid payload" } }
		payload = parsed.data
	} catch {
		return { status: 400, body: { error: "invalid JSON" } }
	}

	const pr = payload.pull_request
	// `action` is the ONLY signal that a PR closed. `state` cannot carry it: on a
	// `closed` delivery GitHub sends the pull_request as it was last seen, so
	// `state` still reads "open". Guarding on state alone therefore enqueued a
	// full, billable LLM review for every PR that was merged or closed, on a PR
	// nobody could act on any more — and `publishPersistentComment` then edited
	// the comment there and announced "updated to latest commit" on a finished PR.
	// Probed before this fix: a closed payload reached the queue with
	// `{ ok: true, triggered: true }`.
	const action = payload.action
	const reviewableActions = new Set(["opened", "reopened", "synchronize", "ready_for_review"])
	if (typeof action === "string" && action.length > 0 && !reviewableActions.has(action)) {
		return { status: 200, body: { ok: true, ignored: true } }
	}
	if (!pr?.number || pr.state !== "open" || pr.draft) {
		return { status: 200, body: { ok: true, ignored: true } }
	}

	// extract owner/repo from the pull_request.url (api.github.com/repos/{o}/{r}/pulls/{n})
	let owner = ""
	let repo = ""
	if (pr.url) {
		const m = /\/repos\/([^/]+)\/([^/]+)\/pulls\//.exec(pr.url)
		if (m) {
			owner = m[1]
			repo = m[2]
		}
	}
	if (!owner || !repo) {
		return { status: 200, body: { ok: true, ignored: true, error: "no repo" } }
	}

	// Enqueue, and SURVIVE a store failure. This used to be fire-and-forget:
	// `queue.enqueue(...)` returned a promise nobody awaited, so a Postgres error
	// became an unhandled rejection — fatal on Node 24 — while the handler had
	// already answered `{triggered: true}`. Probed against a rejecting queue: the
	// 200 went out and then the process died.
	//
	// Answering 5xx is the point, not a nicety: GitHub redelivers a failed webhook
	// delivery, so a store outage delays the review instead of erasing it. A 200
	// here would tell GitHub the event was handled and nothing would ever retry it.
	// The insert is a single round-trip, well inside the 10s webhook budget.
	// The commit this delivery is about. A push after a review is NEW WORK, and
	// the persistent queue can only see that if it is told which commit arrived:
	// a `done` row is otherwise terminal, so the second commit on a PR was never
	// reviewed in production. Absent on some payload shapes — the queue then
	// falls back to deduping, which is the old behaviour.
	const headSha = typeof pr.head?.sha === "string" ? pr.head.sha : undefined
	let verdict: "queued" | "deduped"
	try {
		verdict = await queue.enqueue({ owner, repo, pr: pr.number, headSha })
	} catch (err) {
		console.error(`[webhook] enqueue failed for ${owner}/${repo}#${pr.number}:`, err)
		return { status: 500, body: { error: "enqueue failed" } }
	}

	// The history row, AFTER the queue accepted the job and only when it created
	// work. Awaited (so it lands before the review can start and flip it to
	// `running`) but never fatal: the job is already queued at this point, and a
	// 500 here would make GitHub redeliver a delivery that was in fact handled.
	if (verdict === "queued" && onQueued) {
		try {
			await onQueued({ owner, repo, pr: pr.number })
		} catch (err) {
			console.error(
				`[webhook] failed to record queued review for ${owner}/${repo}#${pr.number}:`,
				err,
			)
		}
	}
	return { status: 200, body: { ok: true, triggered: true } }
}
