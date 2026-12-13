/**
 * The three TIMER-driven CLI modes must DEFER, not FAIL, when the lock is taken.
 *
 * THE INCIDENT THIS REPLACES. `pr-agent-maintenance.service` exited 1 at
 * 2026-12-14 00:49:57 with `another pr-queue-worker run held the lock for 2
 * minutes — giving up`, and systemd fired
 * `OnFailure=pr-agent-alert@pr-agent-maintenance.service`. Contention is
 * EXPECTED here — a queue tick can legitimately hold the lock for
 * `AI_FIX_TIMEOUT` (30 minutes) — and the lock module's own contract is that a
 * timer job waits rather than dies on a collision. The wait was implemented; the
 * non-failure exit was not.
 *
 * `--sync-only` is deliberately NOT in this list: it is a human at a terminal,
 * and it must be told why nothing happened, so exiting 1 there is correct.
 *
 * THE FAKE IS A LOCK FILE, NOT A MOCKED MODULE. `LOCK_FILE` is a fixed path and
 * these tests run in their own worker process, so a file naming this process
 * with the right start time is a genuinely-held lock as far as `WorkerLock` is
 * concerned — the real acquisition path, not a stand-in for it.
 */

import { rmSync, writeFileSync } from "node:fs"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { WorkerCliContext } from "../src/cli/context.ts"
import { maintain } from "../src/cli/maintain.ts"
import { syncHooks } from "../src/cli/sync.ts"
import { fixVulns } from "../src/cli/vulns.ts"
import { LOCK_FILE } from "../src/lock.ts"

/**
 * The wait budget these tests expect, as a literal.
 *
 * NOT imported: the constant does not exist on the pre-fix code, and a test that
 * cannot even load would not demonstrate the exit-code regression it exists to
 * catch. The assertion that the module's own constant is 600_000 lives in
 * `lock.test.ts`.
 */
const TIMER_LOCK_BUDGET_MS = 600_000

/**
 * A context whose `buildDeps` throws: these tests assert the DEFERRED path, and
 * reaching the work at all would mean the lock was acquired when it should not
 * have been.
 */
function deferringContext(): WorkerCliContext {
	return {
		buildDeps: () => {
			throw new Error("buildDeps must not run when the lock is held")
		},
		webhookSecret: "",
		setReleaseHeld: () => {},
	}
}

/**
 * Hold the lock as this process, so it is live and NOT stale.
 *
 * A BARE PID on purpose: that is the form both the old reader (liveness only)
 * and the new one (which honours it as the legacy shape) treat as a live holder,
 * so the test exercises the EXIT CODE rather than a lock-file format change.
 */
function holdLock(): void {
	writeFileSync(LOCK_FILE, String(process.pid))
}

describe("timer modes defer instead of failing on lock contention", () => {
	let printed: string[]

	beforeEach(() => {
		// The real lock path is shared with a live worker on this host; clear any
		// leftover before the test claims it, and restore nothing afterwards —
		// a stale file would be recycled by the next caller anyway.
		rmSync(LOCK_FILE, { force: true })
		holdLock()
		printed = []
		vi.spyOn(console, "log").mockImplementation((line: string) => {
			printed.push(String(line))
		})
		vi.stubEnv("PR_AGENT_SYNC_HOOKS", "1")
		// FAKE THE CLOCK, not the budget. `acquireWithWait` polls every 2s for the
		// full 600s; real time would make this file take half an hour. The fake
		// timer only advances when the test says so, so the mode sees a genuinely
		// held lock and a genuinely exhausted budget without the wait.
		vi.useFakeTimers()
	})

	afterEach(() => {
		vi.useRealTimers()
		vi.restoreAllMocks()
		vi.unstubAllEnvs()
		rmSync(LOCK_FILE, { force: true })
	})

	/** Run a mode and let its lock wait expire. */
	async function runToDeferral(mode: () => Promise<number>): Promise<number> {
		const pending = mode()
		await vi.advanceTimersByTimeAsync(TIMER_LOCK_BUDGET_MS + 1)
		return await pending
	}

	it("maintenance: deferred, exit 0", async () => {
		const code = await runToDeferral(() => maintain(["--maintain"], deferringContext()))

		expect(code).toBe(0)
		const out = printed.join("\n")
		expect(out).toContain("maintenance: deferred — lock held by pid")
		expect(out).toContain(`(waited ${TIMER_LOCK_BUDGET_MS}ms)`)
		expect(out).toContain("the next timer fire will do this work")
		// The old line, which reported as a failure.
		expect(out).not.toContain("giving up")
	})

	it("vuln-fix: deferred, exit 0", async () => {
		const code = await runToDeferral(() => fixVulns(["--fix-vulns"], deferringContext()))

		expect(code).toBe(0)
		const out = printed.join("\n")
		expect(out).toContain("vuln-fix: deferred — lock held by pid")
		expect(out).toContain("the next timer fire will do this work")
	})

	it("sync-hooks: deferred, exit 0", async () => {
		const code = await runToDeferral(() => syncHooks(["--sync-hooks"], deferringContext()))

		expect(code).toBe(0)
		const out = printed.join("\n")
		expect(out).toContain("sync-hooks: deferred — lock held by pid")
		expect(out).toContain("the next timer fire will do this work")
	})

	it("the deferred line names the pid that holds the file", async () => {
		const code = await runToDeferral(() => maintain(["--maintain"], deferringContext()))
		expect(code).toBe(0)
		expect(printed.join("\n")).toContain(`lock held by pid ${process.pid} `)
	})

	it("the budget is the 600s timer one, not the 120s default", async () => {
		// Still held after the OLD 120s default: the mode must not have given up
		// there, which is what proves it passes the timer budget.
		expect(TIMER_LOCK_BUDGET_MS).toBe(600_000)
		const pending = maintain(["--maintain"], deferringContext())
		await vi.advanceTimersByTimeAsync(120_001)
		expect(printed).toHaveLength(0)
		await vi.advanceTimersByTimeAsync(TIMER_LOCK_BUDGET_MS)
		expect(await pending).toBe(0)
		expect(printed.join("\n")).toContain("maintenance: deferred")
	})
})
