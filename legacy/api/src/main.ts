// Composition root and entry point (skill §2.6).
//
// Order matters: infrastructure -> use-cases -> router -> Hono app. Nothing
// below this file constructs its own dependencies.
//
// MOUNT ORDER IS LOAD-BEARING. The six legacy routes are mounted BEFORE the
// oRPC handler so their exact paths and response shapes survive unchanged;
// /api/v1/github_webhooks in particular must never become an oRPC procedure,
// because GitHub posts to it with an HMAC-signed raw body and no session.

import { realpathSync } from "node:fs"
import { fileURLToPath } from "node:url"
import type { ServerType } from "@hono/node-server"
import { serve } from "@hono/node-server"
import { OpenAPIGenerator } from "@orpc/openapi"
import { OpenAPIHandler } from "@orpc/openapi/fetch"
import { RPCHandler } from "@orpc/server/fetch"
import type { Context } from "hono"
import { Hono } from "hono"
import { cors } from "hono/cors"
import { logger } from "hono/logger"
import { requestId } from "hono/request-id"
import { ReviewQueue } from "./application/queue/review-queue.ts"
import { recordReviewAnalytics } from "./application/review/record-analytics.ts"
import { extractReviewScore, makeRecordReview } from "./application/review/record-review.ts"
import { buildUseCases } from "./application/use-cases.ts"
import { describeAdminLockout, listAdminEmails } from "./infrastructure/auth/admin-lockout.ts"
import { isEmailAllowed, parseAllowlist } from "./infrastructure/auth/allowlist.ts"
import { buildAuth } from "./infrastructure/auth/better-auth.ts"
import { loadEnv, type TEnv } from "./infrastructure/config/env.ts"
import { loadConfig } from "./infrastructure/config/legacy-config.ts"
import { resolvePrivateKeyPem } from "./infrastructure/config/private-key.ts"
import { createDb } from "./infrastructure/db/client.ts"
import { createQueueRepository } from "./infrastructure/db/repositories/queue-repository.ts"
import { createReviewRepository } from "./infrastructure/db/repositories/review-repository.ts"
import { makeDbReviewQueue } from "./infrastructure/queue/db-review-queue.ts"
import { startLegacyRoutes } from "./presentation/http/legacy-routes.ts"
import { serveSpa } from "./presentation/http/spa.ts"
import { buildContext, type TSession } from "./presentation/orpc/context.ts"
import { buildRouter } from "./presentation/routers/index.ts"

export interface StartOptions {
	env?: TEnv
	/** Injected in tests so no listener is bound. */
	skipListen?: boolean
}

export async function startApp(options: StartOptions = {}) {
	const env = options.env ?? loadEnv()
	const cfg = loadConfig()

	// 1. infrastructure
	const { db, close } = createDb(env.DATABASE_URL)
	const reviews = createReviewRepository(db)
	const queueStore = createQueueRepository(db)
	const auth = buildAuth({
		db,
		secret: env.BETTER_AUTH_SECRET,
		baseURL: env.BETTER_AUTH_URL,
		trustedOrigins: [env.WEB_ORIGIN],
		// Parsed here, not in buildAuth: the allowlist is configuration, and
		// `buildAuth` should not have to know the env var's comma format.
		allowedEmails: parseAllowlist(env.AUTH_ALLOWED_EMAILS),
		// Both halves or nothing. A provider with an empty secret would only fail
		// later, at the token exchange, with a confusing 401 from Google.
		...(env.GOOGLE_CLIENT_ID && env.GOOGLE_CLIENT_SECRET
			? {
					google: { clientId: env.GOOGLE_CLIENT_ID, clientSecret: env.GOOGLE_CLIENT_SECRET },
				}
			: {}),
	})

	// An empty allowlist denies everybody, which is the safe default but would be
	// baffling without this line: every sign-in fails with "not authorised" and
	// nothing says why.
	if (parseAllowlist(env.AUTH_ALLOWED_EMAILS).length === 0) {
		console.warn(
			"[boot] AUTH_ALLOWED_EMAILS is empty — NOBODY can sign in. Set it to a comma-separated list of allowed addresses.",
		)
	}
	if (!(env.GOOGLE_CLIENT_ID && env.GOOGLE_CLIENT_SECRET)) {
		console.warn("[boot] GOOGLE_CLIENT_ID/SECRET unset — Google sign-in is disabled")
	}

	// 2. use-cases. The legacy pipeline keeps its original signatures; only the
	// bound dependencies come from here.
	//
	// The App private key MUST be resolved here. The pre-migration server read
	// it in legacy-server.ts; this composition root is what the Node cutover
	// actually serves, and it used to pass a literal "" — so every webhook
	// review failed with `[@octokit/auth-app] privateKey option is required`
	// while the key sat readable on disk.
	const privateKeyPem = resolvePrivateKeyPem()
	if (!privateKeyPem) {
		console.warn(
			`[boot] no GitHub App private key found (PR_AGENT_APP_DIR=${process.env.PR_AGENT_APP_DIR ?? "unset"}); reviews will fail until it exists`,
		)
	}
	const { runReview } = await import("./legacy/tools/review.ts")
	const useCases = buildUseCases({
		reviews,
		legacy: {
			runReview: (owner, repo, pr) => runReview(cfg, owner, repo, pr, privateKeyPem),
			runDescribe: async () => {
				throw new Error("describe stays CLI-only")
			},
			runImprove: async () => {
				throw new Error("improve stays CLI-only")
			},
		},
	})

	// 3. router
	// No argument: the router reaches its dependencies through the oRPC context
	// (`context.useCases`, `context.queueStore`), so passing them here as well
	// was a second, unused route to the same objects.
	const router = buildRouter()

	// 4. app
	const app = new Hono()
	app.use("*", requestId())
	app.use("*", logger())
	app.use("*", cors({ origin: env.WEB_ORIGIN, credentials: true }))

	// 4a. better-auth handles its own routes under the prefix the web client
	// and the GitHub manifest already expect.
	app.all("/api/auth/*", async (c: Context): Promise<Response> => auth.handler(c.req.raw))

	// 4b. legacy routes: /health, /setup/callback, the webhook, notify,
	// /api/metrics, /api/analytics, and the 404 fallthrough.
	//
	// Review HISTORY is written here, around the run. `reviews` is what the
	// dashboard reads and nothing used to write to it — measured on the live
	// database: 88 completed queue jobs, 0 review rows, so the UI was empty
	// forever.
	//
	// The row now follows the job through three states instead of two: `queued`
	// when the webhook creates work, `running` when the queue hands it to
	// `runJob`, then success/failed. Before this, `start()` inserted `queued` and
	// NOTHING wrote `running` — so the dashboard's `running` filter could never
	// match a row while `queued` listed reviews that were executing, and (9 rows
	// on the live database) reviews whose process had died days earlier.
	const history = makeRecordReview({ reviews })

	const runJob = async (job: { owner: string; repo: string; pr: number }): Promise<void> => {
		const reviewId = await history.start({ owner: job.owner, repo: job.repo, pr: job.pr })
		// `/api/metrics` and `/api/analytics` read files under PR_AGENT_ANALYTICS_DIR.
		// Nothing wrote them from this path, so the Prometheus counter stayed at 0
		// while reviews ran (see record-analytics.ts). Same env var, same default,
		// as `legacy-routes.ts` — one directory, two readers.
		const analyticsDir = process.env.PR_AGENT_ANALYTICS_DIR || "/var/lib/pr-agent-server/analytics"
		try {
			// The port returns a real `ReviewResult`, so the fields below are typed
			// rather than hand-cast from `unknown`.
			const r = await useCases.legacy.runReview(job.owner, job.repo, job.pr)
			await history.finish(reviewId, {
				owner: job.owner,
				repo: job.repo,
				pr: job.pr,
				status: "success",
				model: r.model,
				// The honest attribution. The gateway rewrites `claude-sonnet-5`
				// to a free-tier model and only this field reveals it.
				servedModel: r.servedModel,
				markdown: r.markdown,
				score: extractReviewScore(r.data ?? null),
				headSha: r.headSha,
			})
			await recordReviewAnalytics(
				{ analyticsDir },
				{ owner: job.owner, repo: job.repo, pr: job.pr },
				{
					status: "success",
					model: r.servedModel || r.model,
					promptTokens: r.promptTokens,
					completionTokens: r.completionTokens,
					cachedTokens: r.cachedTokens,
					markdownLength: r.markdown.length,
				},
			)
		} catch (err) {
			// Rethrown, not logged-and-swallowed. `db-review-queue` records a
			// rejection as `failed` with the error, while a resolved promise is
			// recorded `done` — so catching here marked every failed review as a
			// success. The queue drained, nothing was ever retried, and the PR
			// silently never got its review comment. A failing review must be a
			// failing job.
			await history.finish(reviewId, {
				owner: job.owner,
				repo: job.repo,
				pr: job.pr,
				status: "failed",
				error: err instanceof Error ? err.message : String(err),
			})
			console.error(`[queue] review FAILED for ${job.owner}/${job.repo}#${job.pr}: ${String(err)}`)
			// Before the rethrow, so a failed review is counted too — a counter that
			// only sees successes makes a broken deploy look healthy.
			await recordReviewAnalytics(
				{ analyticsDir },
				{ owner: job.owner, repo: job.repo, pr: job.pr },
				{ status: "failed", error: err instanceof Error ? err.message : String(err) },
			)
			throw err
		}
	}

	const queue =
		env.QUEUE_BACKEND === "db"
			? makeDbReviewQueue({
					store: queueStore,
					concurrency: 2,
					run: runJob,
					onQueued: async (job) => {
						await history.enqueue(job)
					},
				})
			: new ReviewQueue({
					concurrency: 2,
					run: runJob,
					onQueued: (job) => {
						void history.enqueue(job)
					},
				})

	const analyticsToken = process.env.PR_AGENT_ANALYTICS_TOKEN?.trim() || ""
	startLegacyRoutes(app, {
		queue,
		authorizeAnalytics: async (req) => {
			if (analyticsToken && req.headers.get("authorization") === `Bearer ${analyticsToken}`) {
				return true
			}
			const session = await resolveSession(req.headers)
			return session?.role === "admin"
		},
	})

	// HEAL THE HISTORY ROWS A DEAD PROCESS LEFT OPEN, before the queue can claim
	// anything. `markInterrupted` fails unfinished queued/running rows that
	// started (or were created without starting) before now. This assumes this
	// process replaces the previous queue consumer on boot.
	//
	// Without this, a crash left a row `queued`/`running` forever. Measured on
	// the live database before this: 9 such rows, the oldest five days old, all
	// with `finished_at IS NULL` while the queue itself had nothing pending and
	// nothing running — and they were the entire content of the dashboard's
	// `queued` filter.
	try {
		const interruptedStatuses =
			env.QUEUE_BACKEND === "db" ? (["running"] as const) : (["queued", "running"] as const)
		const healed = await reviews.markInterrupted(
			new Date(),
			"interrupted: the process exited while this review was running",
			[...interruptedStatuses],
		)
		if (healed > 0) console.log(`[history] marked ${healed} interrupted review(s) as failed`)
	} catch (err) {
		console.error("[history] failed to mark interrupted reviews:", err)
	}

	if (env.QUEUE_BACKEND === "db") await (queue as { start(): Promise<void> }).start()

	// The admin stats endpoint must describe the queue that is RUNNING. The
	// Postgres store is mounted either way, so reading it directly made
	// QUEUE_BACKEND=memory report four zeros while that queue was busy — and a
	// failing job there was invisible from the dashboard.
	const queueStats = async () => queue.stats()

	// 4c. oRPC, registered last so it never shadows a legacy path. The context
	// is built per request at the call site, which is where the session cookie
	// is actually readable.
	const allowedEmails = parseAllowlist(env.AUTH_ALLOWED_EMAILS)
	// Boot-time only: names the misconfiguration once, instead of the per-request
	// 401s that made the dashboard look empty with no explanation.
	const adminEmails = await listAdminEmails(db)
	for (const line of describeAdminLockout(adminEmails, allowedEmails)) console.warn(line)

	const resolveSession = async (headers: Headers): Promise<TSession | null> => {
		const result = await auth.api.getSession({ headers })
		if (!result?.user) return null
		// SECOND allowlist check, on every request.
		//
		// The create-hook above stops a NEW account, but a row can already exist —
		// the seeded admin is exactly that — and the list can be tightened later.
		// Without this, "remove them from AUTH_ALLOWED_EMAILS" would not remove them:
		// their existing session would keep working until it expired, and their row
		// would still be there for the next sign-in. Checking here means the list is
		// the authority at all times, which is what an operator assumes it means.
		if (!isEmailAllowed(result.user.email, allowedEmails)) {
			console.warn(
				`[auth] refusing existing session for ${result.user.email}: no longer on AUTH_ALLOWED_EMAILS`,
			)
			return null
		}
		return {
			userId: result.user.id,
			email: result.user.email,
			name: result.user.name,
			role: (result.user as { role?: string }).role === "admin" ? "admin" : "user",
		}
	}

	const rpc = new RPCHandler(router)
	const openApiHandler = new OpenAPIHandler(router)
	app.all("/rpc/*", async (c: Context): Promise<Response> => {
		const context = await buildContext(c.req.raw.headers, {
			useCases,
			reviews,
			queueStore,
			queueStats,
			resolveSession,
		})
		// oRPC matches procedures relative to its mount point, so hand it the
		// path with the /rpc prefix removed: /rpc/review/list -> /review/list.
		const url = new URL(c.req.url)
		url.pathname = url.pathname.replace(/^\/rpc/, "") || "/"
		const result = await rpc.handle(new Request(url, c.req.raw), { context })
		if (result.matched) return result.response
		return c.json({ error: "not found" }, 404)
	})

	// 4d. OpenAPI for the oRPC surface, which is otherwise only reachable as
	// POSTs to /rpc. oRPC 1.x has no apiPrefix/docsUrl options (those were 0.x),
	// so the paths are ours to mount. The handler resolves procedures relative
	// to its own root, so — exactly like /rpc above — the prefix is stripped
	// before it sees the request.
	const spec = await new OpenAPIGenerator().generate(router, {
		info: { title: "PR-Agent API", version: "1.0.0" },
	})
	const mountDocs = async (c: Context): Promise<Response> => {
		const url = new URL(c.req.url)
		url.pathname = url.pathname.replace(/^\/api\/docs/, "") || "/"
		// GET /api/docs/spec is the spec itself. Checked before the handler,
		// which would otherwise match its own /spec route.
		if (url.pathname === "/spec") return c.json(spec as unknown as Record<string, unknown>)
		if (c.req.method === "GET" && url.pathname === "/") {
			return c.html(renderDocsPage("/api/docs/spec"))
		}
		const result = await openApiHandler.handle(new Request(url, c.req.raw), {
			context: await buildContext(c.req.raw.headers, {
				useCases,
				reviews,
				queueStore,
				queueStats,
				resolveSession,
			}),
		})
		if (result.matched) return result.response
		return c.json({ error: "not found" }, 404)
	}
	app.all("/api/docs", mountDocs)
	app.all("/api/docs/*", mountDocs)

	// 4e. The built dashboard, served from WEB_DIST_PATH. LAST, deliberately:
	// its app.get("*") is a catch-all, and Hono matches in registration order,
	// so registering this before /api/docs would hand every docs request to
	// index.html. A request for a real file wins; anything else falls through
	// to index.html for the client-side router.
	if (env.WEB_DIST_PATH) serveSpa(app, env.WEB_DIST_PATH)

	if (options.skipListen) {
		return { app, close, db, auth, router }
	}

	const server = serve({ fetch: app.fetch, port: env.PORT })
	const address = server.address()
	const port = typeof address === "object" && address !== null ? address.port : env.PORT
	console.log(`PR-Agent API listening on :${port} (queue=${env.QUEUE_BACKEND})`)

	let shuttingDown = false
	const shutdown = async (signal: string) => {
		if (shuttingDown) return
		shuttingDown = true
		console.log(`[shutdown] received ${signal}, draining queue...`)
		try {
			server.close()
			if ("stop" in queue && typeof queue.stop === "function") queue.stop()
			await Promise.race([
				queue.drain(),
				new Promise<void>((resolve) => setTimeout(resolve, 15_000)),
			])
			await close()
		} catch (err) {
			console.error("[shutdown] error during graceful shutdown:", err)
		} finally {
			process.exit(0)
		}
	}
	process.once("SIGTERM", () => void shutdown("SIGTERM"))
	process.once("SIGINT", () => void shutdown("SIGINT"))

	return { app, server: server as ServerType, close, db, auth, router }
}

/**
 * Render the `/api/docs` page — a dependency-free docs UI. It reads the spec
 * with fetch and renders the procedure list itself rather than pulling Swagger
 * UI from a CDN: the API host is often the only reachable host on the box, and
 * an operator debugging the webhook should not need egress to read the spec.
 *
 * Exported for the wiring test, which parses the inlined <script> to prove it is
 * valid JavaScript. That check has to run against the REAL module: the page is
 * built inside a TS template literal, and re-evaluating its source text with
 * `new Function` produced a different program and a misleading failure.
 */
export function renderDocsPage(specPath: string): string {
	return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>PR-Agent API</title>
<style>
  body { font: 14px/1.5 ui-monospace, monospace; margin: 2rem auto; max-width: 60rem; padding: 0 1rem; }
  h1 { font-size: 1.2rem; }
  code { background: #f4f4f5; padding: 0.1rem 0.3rem; border-radius: 3px; }
  li { margin: 0.2rem 0; }
  .m { color: #16a34a; font-weight: 600; }
  .err { color: #b91c1c; }
</style>
</head>
<body>
<h1>PR-Agent API</h1>
<p>OpenAPI document: <a href="${specPath}">${specPath}</a></p>
<ul id="ops"><li class="err">loading…</li></ul>
<script type="module">
  const list = document.getElementById("ops")
  try {
    const spec = await (await fetch(${JSON.stringify(specPath)})).json()
    const rows = Object.entries(spec.paths ?? {}).flatMap(([path, item]) =>
      Object.keys(item).map((method) => ({ path, method })),
    )
    list.innerHTML = rows.length
      ? rows.map(({ path, method }) => \`<li><span class="m">\${method.toUpperCase()}</span> <code>\${path}</code></li>\`).join("")
      : \`<li class="err">no procedures exposed</li>\`
  } catch (err) {
    list.innerHTML = \`<li class="err">\${String(err)}</li>\`
  }
</script>
</body>
</html>`
}

function isEntrypoint(): boolean {
	const entry = process.argv[1]
	if (!entry) return false
	try {
		return realpathSync(entry) === realpathSync(fileURLToPath(import.meta.url))
	} catch {
		return false
	}
}

if (isEntrypoint()) {
	await startApp()
}
