// The six legacy HTTP routes, mounted onto Hono.
//
// These are NOT oRPC procedures and must not be rewritten as such. GitHub
// posts to /api/v1/github_webhooks with an HMAC-signed raw body and no
// session; the ops box scrapes /api/metrics; the worker calls
// /api/v1/notify_review over loopback. Their paths, response shapes and
// fallthrough behaviour are contracts, preserved verbatim from the Bun server.

import { createHmac, timingSafeEqual } from "node:crypto"
import type { Hono } from "hono"
import {
	handleWebhook,
	type IReviewQueuePort,
	type WebhookEnv,
} from "../../application/webhook/handle-webhook.ts"
import { loadConfig } from "../../infrastructure/config/legacy-config.ts"
import { resolvePrivateKeyPem } from "../../infrastructure/config/private-key.ts"
import { sendDiscord } from "../../infrastructure/notify/discord.ts"
import { analyticsRoutes } from "./analytics.ts"
import { setupCallback } from "./setup.ts"

export interface LegacyRouteDeps {
	queue: IReviewQueuePort
	/**
	 * Records a `queued` history row when a delivery creates work. Passed in from
	 * the composition root, which is the only place that owns the repository —
	 * and optional, because the webhook path must work without a history table.
	 */
	onQueued?: (job: { owner: string; repo: string; pr: number }) => Promise<unknown> | unknown
	/** Optional auth gate for `/api/analytics` (which exposes repo/PR URLs and errors). */
	authorizeAnalytics?: (req: Request) => Promise<boolean> | boolean
}

export function startLegacyRoutes(app: Hono, deps: LegacyRouteDeps): void {
	const cfg = loadConfig()
	const appDir = process.env.PR_AGENT_APP_DIR || "/var/lib/pr-agent-server"
	const queue = deps.queue

	const fullEnv: WebhookEnv = {
		cfg,
		// The App private key, resolved the same way the composition root does.
		// This used to be a literal "", so the webhook verified the signature,
		// enqueued the job, and the review that ran afterwards had no key at all:
		// `[@octokit/auth-app] privateKey option is required`, swallowed by
		// runJob's catch, recorded by the queue as a successful `done`. The PR
		// then never gained a review comment, so the worker triggered a review
		// every tick and never reached merge.
		privateKeyPem: resolvePrivateKeyPem(),
		webhookSecret: process.env.GITHUB_WEBHOOK_SECRET ?? "",
		analyticsDir: process.env.PR_AGENT_ANALYTICS_DIR || "/var/lib/pr-agent-server/analytics",
		discordWebhookUrl: process.env.DISCORD_WEBHOOK_URL ?? "",
		discordAlertWebhookUrl: process.env.DISCORD_ALERT_WEBHOOK_URL ?? "",
	}

	// 1. /health — any method, exactly the shape the health watchdog expects.
	app.all("/health", (c) => c.json({ status: "ok", model: cfg.modelReview }))

	// 2. /setup/callback — the GitHub App manifest flow.
	app.all("/setup/callback", async (c) => {
		const result = await setupCallback(new URL(c.req.url), appDir, {
			allowOverwrite: process.env.PR_AGENT_ALLOW_SETUP_OVERWRITE === "1",
		})
		return result ?? c.json({ status: "ok", message: "callback received" })
	})

	// 3. the webhook, on both the manifest path and the legacy root alias.
	const webhook = async (c: {
		json: (b: unknown, s?: never) => Response
		req: { text(): Promise<string>; header(k: string): string | undefined }
	}): Promise<Response> => {
		const body = await c.req.text()
		const sig = c.req.header("x-hub-signature-256") ?? null
		const event = c.req.header("x-github-event") || ""
		const result = await handleWebhook(fullEnv, body, sig, event, queue, deps.onQueued)
		return c.json(result.body, result.status as never)
	}
	app.post("/api/v1/github_webhooks", webhook)
	app.post("/", webhook)

	// 4. Authenticate notifications even when a proxy makes the API reachable.
	app.all("/api/v1/notify_review", async (c) => {
		if (c.req.method !== "POST") {
			return c.json({ ok: false, error: "method not allowed" }, 405)
		}
		try {
			const raw = await c.req.text()
			const signature = c.req.header("x-pr-agent-signature-256") ?? ""
			const expected = `sha256=${createHmac("sha256", fullEnv.webhookSecret).update("notify_review\n").update(raw).digest("hex")}`
			if (
				!fullEnv.webhookSecret ||
				!/^sha256=[0-9a-f]{64}$/.test(signature) ||
				!timingSafeEqual(Buffer.from(signature), Buffer.from(expected))
			) {
				return c.json({ ok: false, error: "invalid notification signature" }, 403)
			}
			const body = JSON.parse(raw) as {
				repo?: string
				pr?: string | number
				status?: string
				summary?: string
				score?: string
				url?: string
			}
			const repo = body.repo || ""
			const prNum = String(body.pr ?? "")
			const status = body.status || "done"
			const summary = String(body.summary || "")
			const score = String(body.score || "")
			const url = String(body.url || "")
			const statusLabel: Record<string, string> = {
				done: "Completed",
				failed: "Failed",
				retry: "Retry pending",
				skipped: "Skipped",
			}
			const content =
				`PR ${repo}#${prNum} — ${statusLabel[status] ?? status}` +
				(score ? ` · score ${score}` : "") +
				`\n${summary}\n${url}`
			if (fullEnv.discordWebhookUrl) {
				void sendDiscord(fullEnv.discordWebhookUrl, content).catch(() => {})
			} else {
				console.log(`[notify] ${repo}#${prNum} ${status} ${score} ${url}`)
			}
			return c.json({ ok: true })
		} catch (e) {
			return c.json({ ok: false, error: String(e) }, 400)
		}
	})

	// 5. Prometheus + the analytics JSON summary, both off the JSONL files.
	const analyticsOr404 = (c: {
		req: { url: string }
		json: (b: unknown, s: 404) => Response
	}): Response =>
		analyticsRoutes(new URL(c.req.url), fullEnv) ?? c.json({ error: "not found" }, 404)
	app.all("/api/metrics", analyticsOr404)
	app.all("/api/analytics", async (c) => {
		if (deps.authorizeAnalytics && !(await deps.authorizeAnalytics(c.req.raw))) {
			return c.json({ error: "unauthorized" }, 401)
		}
		return analyticsOr404(c)
	})

	// 6. The fallthrough. Deliberately NOT app.all("*"): that would swallow
	// /rpc/*, which is mounted after this function by the composition root,
	// and every oRPC call would 404 before reaching its handler. Hono's
	// notFound runs only after every registered route misses, so /rpc/* falls
	// through to the oRPC route registered later and only genuinely unknown
	// paths get this body.
	app.notFound((c) => c.json({ error: "not found" }, 404))
}
