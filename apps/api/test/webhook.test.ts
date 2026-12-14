import { createHmac } from "node:crypto"
import { describe, expect, test } from "vitest"
import { type ReviewJob, ReviewQueue } from "../src/application/queue/review-queue.ts"
import { handleWebhook, type WebhookEnv } from "../src/application/webhook/handle-webhook.ts"
import { loadConfig } from "../src/infrastructure/config/legacy-config.ts"

const env: WebhookEnv = {
	cfg: loadConfig(),
	privateKeyPem: "",
	webhookSecret: "s3cret",
	analyticsDir: "",
	discordWebhookUrl: "",
	discordAlertWebhookUrl: "",
}
const sign = (b: string) => `sha256=${createHmac("sha256", "s3cret").update(b).digest("hex")}`
// Real queue with a recording no-op worker; `sink` records the jobs it accepts.
const fakeQueue = (sink: ReviewJob[] = []) =>
	new ReviewQueue({
		run: async (j) => {
			sink.push(j)
		},
	})

describe("webhook", () => {
	test("rejects signatures made with an unconfigured secret", async () => {
		const body = "{}"
		const signature = `sha256=${createHmac("sha256", "").update(body).digest("hex")}`
		const r = await handleWebhook(
			{ ...env, webhookSecret: "" },
			body,
			signature,
			"ping",
			fakeQueue(),
		)
		expect(r.status).toBe(403)
	})

	test.each(["bare", "suffix", "odd hex"])("rejects malformed signature: %s", async (shape) => {
		const body = "{}"
		const valid = sign(body)
		const signature = shape === "bare" ? valid.slice(7) : valid + (shape === "suffix" ? "zz" : "a")
		const r = await handleWebhook(env, body, signature, "ping", fakeQueue())
		expect(r.status).toBe(403)
	})

	test.each(["null", "[]", "42", '"text"'])("rejects non-object JSON: %s", async (body) => {
		const r = await handleWebhook(env, body, sign(body), "pull_request", fakeQueue())
		expect(r.status).toBe(400)
	})

	test("rejects a bad signature with 403", async () => {
		const r = await handleWebhook(env, "{}", "sha256=deadbeef", "pull_request", fakeQueue())
		expect(r.status).toBe(403)
	})
	test("rejects a missing signature with 403", async () => {
		const r = await handleWebhook(env, "{}", null, "pull_request", fakeQueue())
		expect(r.status).toBe(403)
	})
	test("ignores non-pull_request events with 200", async () => {
		const body = JSON.stringify({ zen: "hi" })
		const r = await handleWebhook(env, body, sign(body), "ping", fakeQueue())
		expect(r).toEqual({ status: 200, body: { ok: true, ignored: true } })
	})
	test("ignores draft PRs", async () => {
		const body = JSON.stringify({
			action: "opened",
			pull_request: {
				number: 5,
				state: "open",
				draft: true,
				url: "https://api.github.com/repos/o/r/pulls/5",
			},
		})
		const r = await handleWebhook(env, body, sign(body), "pull_request", fakeQueue())
		expect(r.body).toEqual({ ok: true, ignored: true })
	})
	test("ignores a closed/merged PR, whose payload still says state: open", async () => {
		// GitHub sends the pull_request as it was LAST SEEN on a `closed`
		// delivery, so `state` reads "open" and the state guard cannot see it.
		// `action` is the only signal. Without this guard every merged PR bought a
		// full LLM review that could not be acted on, and its comment was edited
		// and announced as "updated to latest commit" after the PR was finished.
		const jobs: ReviewJob[] = []
		const body = JSON.stringify({
			action: "closed",
			pull_request: {
				number: 9,
				state: "open",
				draft: false,
				url: "https://api.github.com/repos/o/r/pulls/9",
			},
		})
		const r = await handleWebhook(env, body, sign(body), "pull_request", fakeQueue(jobs))
		expect(r.body).toEqual({ ok: true, ignored: true })
		expect(jobs).toEqual([])
	})
	test("enqueues an open non-draft PR and answers fast", async () => {
		const jobs: ReviewJob[] = []
		const body = JSON.stringify({
			action: "opened",
			pull_request: {
				number: 7,
				state: "open",
				draft: false,
				url: "https://api.github.com/repos/o/r/pulls/7",
			},
		})
		const r = await handleWebhook(env, body, sign(body), "pull_request", fakeQueue(jobs))
		expect(r.status).toBe(200)
		expect(r.body).toEqual({ ok: true, triggered: true })
		expect(jobs).toEqual([{ owner: "o", repo: "r", pr: 7 }])
	})

	// THE HEAD SHA IS WHAT MAKES A PUSH REVIEWABLE.
	//
	// The persistent queue treats a `done` row as terminal unless the delivery
	// names a different commit. If this handler drops the SHA, a push after a
	// review dedupes against the finished job and the new commit is never
	// reviewed — which is exactly what production did.
	test("passes the PR's head commit to the queue", async () => {
		const jobs: ReviewJob[] = []
		const body = JSON.stringify({
			action: "synchronize",
			pull_request: {
				number: 12,
				state: "open",
				draft: false,
				url: "https://api.github.com/repos/o/r/pulls/12",
				head: { sha: "abc1234def5678" },
			},
		})
		await handleWebhook(env, body, sign(body), "pull_request", fakeQueue(jobs))
		expect(jobs).toEqual([{ owner: "o", repo: "r", pr: 12, headSha: "abc1234def5678" }])
	})

	test("a failing store answers 5xx so GitHub redelivers, and does not crash", async () => {
		// The queue is async (QUEUE_BACKEND=db) and this call used to be
		// fire-and-forget: a Postgres error became an unhandled rejection — fatal
		// on Node 24 — AFTER the handler had already answered `triggered: true`.
		// Probed before the fix: the 200 went out and then the process died.
		//
		// 5xx is the correct answer because GitHub redelivers a failed delivery, so
		// a store outage delays the review instead of erasing it.
		const body = JSON.stringify({
			action: "opened",
			pull_request: {
				number: 8,
				state: "open",
				draft: false,
				url: "https://api.github.com/repos/o/r/pulls/8",
			},
		})
		const failing = {
			enqueue: async (): Promise<"queued" | "deduped"> => {
				throw new Error("ECONNREFUSED 5432")
			},
		}
		const r = await handleWebhook(env, body, sign(body), "pull_request", failing)
		expect(r.status).toBe(500)
		expect(r.body).toEqual({ error: "enqueue failed" })
	})

	test.each(["labeled", "edited", "assigned"])("ignores non-code PR action: %s", async (action) => {
		const jobs: ReviewJob[] = []
		const body = JSON.stringify({
			action,
			pull_request: {
				number: 15,
				state: "open",
				draft: false,
				url: "https://api.github.com/repos/o/r/pulls/15",
			},
		})
		const r = await handleWebhook(env, body, sign(body), "pull_request", fakeQueue(jobs))
		expect(r).toEqual({ status: 200, body: { ok: true, ignored: true } })
		expect(jobs).toEqual([])
	})
})
