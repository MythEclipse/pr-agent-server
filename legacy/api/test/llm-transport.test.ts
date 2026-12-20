import { afterEach, describe, expect, test, vi } from "vitest"
import { loadConfig } from "../src/infrastructure/config/legacy-config.ts"
import { callWithFallback, chatCompletion } from "../src/infrastructure/llm/llm.ts"

const cfg = loadConfig()
const opts = { model: "test", system: "s", user: "u", cfg }
const success = () =>
	Response.json({ choices: [{ message: { content: "ok" }, finish_reason: "stop" }] })

afterEach(() => vi.unstubAllGlobals())

describe("LLM transport", () => {
	test("retries a plain-text gateway 503 on the same model", async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(new Response("gateway unavailable", { status: 503 }))
			.mockImplementationOnce(async () => success())
		vi.stubGlobal("fetch", fetchMock)
		const result = await callWithFallback({
			models: ["test"],
			system: "s",
			user: "u",
			cfg,
			retries: 1,
		})
		expect(result.content).toBe("ok")
		expect(fetchMock).toHaveBeenCalledTimes(2)
	})

	test("preserves plain-text HTTP errors", async () => {
		vi.stubGlobal("fetch", async () => new Response("bad request", { status: 400 }))
		await expect(chatCompletion(opts)).rejects.toThrow("LLM request failed (400): bad request")
	})

	test("honors a signal that was aborted before the call", async () => {
		vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
			init.signal?.throwIfAborted()
			return success()
		})
		const controller = new AbortController()
		controller.abort()
		await expect(chatCompletion({ ...opts, signal: controller.signal })).rejects.toThrow(/abort/i)
	})

	test("releases the caller's abort listener after a completed request", async () => {
		vi.stubGlobal("fetch", async () => success())
		const controller = new AbortController()
		const add = vi.spyOn(controller.signal, "addEventListener")
		const remove = vi.spyOn(controller.signal, "removeEventListener")
		await chatCompletion({ ...opts, signal: controller.signal })
		for (const [event, listener] of add.mock.calls) {
			if (event === "abort") expect(remove).toHaveBeenCalledWith("abort", listener)
		}
	})
})
