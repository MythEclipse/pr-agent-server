// Regression cover for the Hono 4 → 5 major bump: the whole route surface the
// composition root mounts on a real Hono app, exercised through `app.request`.
// It imports the exact Hono symbols main.ts uses (`hono`, `hono/cors`,
// `hono/logger`, `hono/request-id`, `Context`, `c.req.raw`, `c.json`,
// `c.notFound`), so a future major that removes an API or changes an import
// pattern fails here rather than on the box.
//
// Mount order mirrors main.ts: middleware, /api/auth proxy, legacy routes,
// /rpc, /api/docs, SPA catch-all, notFound last.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { OpenAPIGenerator } from "@orpc/openapi"
import { OpenAPIHandler } from "@orpc/openapi/fetch"
import { RPCHandler } from "@orpc/server/fetch"
import type { Context } from "hono"
import { Hono } from "hono"
import { cors } from "hono/cors"
import { logger } from "hono/logger"
import { requestId } from "hono/request-id"
import { afterEach, beforeEach, describe, expect, test } from "vitest"
import { createDb } from "../src/infrastructure/db/client.ts"
import { createQueueRepository } from "../src/infrastructure/db/repositories/queue-repository.ts"
import { createReviewRepository } from "../src/infrastructure/db/repositories/review-repository.ts"
import { startLegacyRoutes } from "../src/presentation/http/legacy-routes.ts"
import { serveSpa } from "../src/presentation/http/spa.ts"
import { buildContext } from "../src/presentation/orpc/context.ts"
import { publicProcedure } from "../src/presentation/orpc/middleware.ts"
import { buildRouter } from "../src/presentation/routers/index.ts"
import { createTestDb } from "./helpers/test-db.ts"

let dist: string
let app: Hono
let closeDb: (() => Promise<void>) | undefined

beforeEach(async () => {
	dist = mkdtempSync(join(tmpdir(), "http-surface-"))
	writeFileSync(join(dist, "index.html"), "<!doctype html><title>PR-Agent Reviews</title>")

	app = new Hono()
	app.use("*", requestId())
	app.use("*", logger())
	app.use("*", cors({ origin: "http://localhost:5173", credentials: true }))

	// /api/auth/* — better-auth handles its own routes off the raw Request.
	app.all("/api/auth/*", async (c: Context): Promise<Response> => {
		const stub = { handler: (_req: Request) => new Response("auth", { status: 200 }) }
		return stub.handler(c.req.raw)
	})

	startLegacyRoutes(app, {
		queue: {
			enqueue: () => "queued",
		},
	})

	// /rpc/* — oRPC mounted exactly as main.ts does; unmatched paths are 404 JSON.
	const router = buildRouter()
	const rpc = new RPCHandler(router)
	const { db, close } = createDb("postgres://unused:unused@127.0.0.1:1/unused")
	const reviews = createReviewRepository(db)
	const queueStore = createQueueRepository(db)
	const queueStats = async () => ({}) as never
	const resolveSession = async () => null
	app.all("/rpc/*", async (c: Context): Promise<Response> => {
		const context = await buildContext(c.req.raw.headers, {
			useCases: {} as never,
			reviews,
			queueStore,
			queueStats,
			resolveSession,
		})
		const url = new URL(c.req.url)
		url.pathname = url.pathname.replace(/^\/rpc/, "") || "/"
		const result = await rpc.handle(new Request(url, c.req.raw), { context })
		if (result.matched) return result.response
		return c.json({ error: "not found" }, 404)
	})
	closeDb = close

	// /api/docs — spec endpoint; the docs page render is covered by wiring.test.ts.
	const spec = await new OpenAPIGenerator().generate(router, {
		info: { title: "PR-Agent API", version: "1.0.0" },
	})
	const openApiHandler = new OpenAPIHandler(router)
	app.all(
		"/api/docs",
		async (c: Context): Promise<Response> => c.json(spec as unknown as Record<string, unknown>),
	)
	app.all("/api/docs/*", async (c: Context): Promise<Response> => {
		const url = new URL(c.req.url)
		if (url.pathname === "/spec" || url.pathname === "/api/docs/spec") {
			return c.json(spec as unknown as Record<string, unknown>)
		}
		const context = await buildContext(c.req.raw.headers, {
			useCases: {} as never,
			reviews,
			queueStore,
			queueStats,
			resolveSession,
		})
		const result = await openApiHandler.handle(new Request(url, c.req.raw), { context })
		if (result.matched) return result.response
		return c.html("<html></html>")
	})

	// SPA, registered last so its catch-all claims nothing an earlier route owns.
	serveSpa(app, dist)

	app.notFound((c) => c.json({ error: "not found" }, 404))
})

afterEach(async () => {
	await closeDb?.()
	rmSync(dist, { recursive: true, force: true })
})

describe("http surface — installed Hono major", () => {
	test("middleware runs and /health keeps its contract", async () => {
		const res = await app.request("/health")
		expect(res.status).toBe(200)
		expect(res.headers.get("content-type")).toBe("application/json")
		const body = (await res.json()) as { status: string; model: string }
		expect(body.status).toBe("ok")
		expect(typeof body.model).toBe("string")
		// requestId() sets a response header; a broken import fails before this.
		expect(typeof res.headers.get("x-request-id")).toBe("string")
	})

	test("/api/auth/* reaches the auth handler off c.req.raw, not the SPA", async () => {
		const res = await app.request("/api/auth/session")
		expect(res.status).toBe(200)
		expect(await res.text()).toBe("auth")
	})

	test("/rpc/* is not swallowed by the SPA catch-all", async () => {
		const res = await app.request("/rpc/whatever")
		expect(res.status).toBe(404)
		expect(res.headers.get("content-type")).toBe("application/json")
		expect(await res.json()).toEqual({ error: "not found" })
	})

	// Regression: a route that actually queries through `reviews`/`queueStore`
	// must reach a live connection while the request is handled. If the store
	// is closed before requests run (the old `void close()` placement), the
	// query fails against a destroyed pool instead.
	test("a /rpc handler querying through the repositories reaches a live connection", async () => {
		const store = await createTestDb()
		const reviews = createReviewRepository(store.db)
		const queueStore = createQueueRepository(store.db)

		const probe = {
			ping: publicProcedure.handler(async ({ context }) => {
				const row = await context.reviews.getReview(1)
				const stats = await context.queueStore.stats()
				return { found: !!row, pending: stats.pending }
			}),
		}

		const probeApp = new Hono()
		probeApp.all("/rpc/*", async (c: Context): Promise<Response> => {
			const context = await buildContext(c.req.raw.headers, {
				useCases: {} as never,
				reviews,
				queueStore,
				queueStats: async () => ({}) as never,
				resolveSession: async () => null,
			})
			const url = new URL(c.req.url)
			url.pathname = url.pathname.replace(/^\/rpc/, "") || "/"
			const result = await new RPCHandler(probe).handle(new Request(url, c.req.raw), { context })
			if (result.matched) return result.response
			return c.json({ error: "not found" }, 404)
		})

		const res = await probeApp.request("/rpc/ping", { method: "POST" })
		expect(res.status).toBe(200)
		expect(await res.json()).toEqual({
			json: { found: false, pending: 0 },
		})

		await store.close()
	})

	test("/api/docs/spec returns the generated spec", async () => {
		const res = await app.request("/api/docs/spec")
		expect(res.status).toBe(200)
		const body = await res.json()
		expect(body).toHaveProperty("info")
		expect(body).toHaveProperty("paths")
	})

	test("unknown /api/* paths are 404 JSON, never the SPA shell", async () => {
		// /api/docs/* is the one exception: mountDocs hands the docs page to
		// the client-side docs router, just as main.ts does.
		for (const path of ["/api/nonexistent", "/api/v1/nope"]) {
			const res = await app.request(path)
			expect(res.status, path).toBe(404)
			expect(res.headers.get("content-type"), path).not.toContain("text/html")
			expect(await res.json()).toEqual({ error: "not found" })
		}
	})

	test("a deep link falls back to index.html for the client-side router", async () => {
		const res = await app.request("/reviews/12")
		expect(res.status).toBe(200)
		expect(res.headers.get("content-type")).toBe("text/html; charset=utf-8")
		expect(await res.text()).toContain("PR-Agent Reviews")
	})

	test("a missing asset is 404, not index.html", async () => {
		const res = await app.request("/assets/gone.js")
		expect(res.status).toBe(404)
	})

	test("an entirely unknown path hits the app-level notFound", async () => {
		// GET unknown paths are claimed by the SPA catch-all (index.html);
		// notFound handles what no route claims — e.g. an unknown method.
		const res = await app.request("/definitely-not-a-route", { method: "POST" })
		expect(res.status).toBe(404)
		expect(await res.json()).toEqual({ error: "not found" })
	})
})
