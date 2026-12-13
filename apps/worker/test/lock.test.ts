import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { describe, expect, test } from "vitest"
import {
	acquireWithWait,
	lockDeferredLine,
	processStartTime,
	startTimeFromStat,
	TIMER_LOCK_BUDGET_MS,
	WorkerLock,
} from "../src/lock.ts"

describe("WorkerLock", () => {
	test("second acquire fails while the first holds it", () => {
		const p = join(mkdtempSync(join(tmpdir(), "wl-")), "l.lock")
		const a = WorkerLock.acquire(p)
		expect(a).not.toBeNull()
		expect(WorkerLock.acquire(p)).toBeNull()
		a?.release()
		expect(WorkerLock.acquire(p)).not.toBeNull()
	})

	test("recycles a stale lock whose PID is dead", () => {
		const p = join(mkdtempSync(join(tmpdir(), "wl-")), "l.lock")
		writeFileSync(p, "999999")
		const l = WorkerLock.acquire(p)
		expect(l).not.toBeNull()
		l?.release()
	})

	// A LIVE PID IS NOT PROOF THE HOLDER IS RUNNING. Measured on this host: a
	// lock file containing `1` (systemd, up for days, nothing to do with the
	// worker) blocked every caller for its whole budget and no wait ever cleared
	// it. The file records the process start time for exactly this case.
	test("recycles a lock naming a live PID with a DIFFERENT start time", () => {
		const p = join(mkdtempSync(join(tmpdir(), "wl-")), "recycled.lock")
		const mine = processStartTime(process.pid)
		expect(mine, "the test process must have a readable start time").not.toBeNull()
		// Same PID (ours), wrong start time — the shape of a recycled PID.
		writeFileSync(p, `${process.pid} 0`)
		const l = WorkerLock.acquire(p)
		expect(l).not.toBeNull()
		l?.release()
	})

	test("does NOT steal a lock whose live holder has the recorded start time", () => {
		const p = join(mkdtempSync(join(tmpdir(), "wl-")), "live.lock")
		const mine = processStartTime(process.pid)
		writeFileSync(p, `${process.pid} ${mine}`)
		expect(WorkerLock.acquire(p)).toBeNull()
		rmSync(p, { force: true })
	})

	test("a bare-PID file from before start times is still honoured for a live holder", () => {
		// BACKWARD COMPATIBLE: a lock written by the previous build carries no
		// second field. Treating that as recycled would steal a lock from a
		// worker that is genuinely running.
		const p = join(mkdtempSync(join(tmpdir(), "wl-")), "legacy.lock")
		writeFileSync(p, String(process.pid))
		expect(WorkerLock.acquire(p)).toBeNull()
		rmSync(p, { force: true })
	})

	test("writes the holder as `<pid> <starttime>`", () => {
		const p = join(mkdtempSync(join(tmpdir(), "wl-")), "written.lock")
		const l = WorkerLock.acquire(p)
		expect(l).not.toBeNull()
		expect(readFileSync(p, "utf8").trim()).toBe(`${process.pid} ${processStartTime(process.pid)}`)
		l?.release()
	})

	test("the start time is field 22, read after the LAST ')' in comm", () => {
		// comm can contain spaces and parentheses, so splitting on the first `)`
		// would read the wrong field entirely. Fields 3..21 then starttime (22).
		expect(
			startTimeFromStat(
				"1234 (my worker (x)) S 1 1234 1234 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 987654 0 0",
			),
		).toBe("987654")
		expect(startTimeFromStat("garbage")).toBeNull()
	})

	test("the timer budget is 600s, inside the units' TimeoutStartSec=1800", () => {
		// Sized to outlast a normal tick (AI_FIX_TIMEOUT is 30 minutes) while
		// leaving room for the work itself inside the unit's start timeout.
		expect(TIMER_LOCK_BUDGET_MS).toBe(600_000)
	})

	test("the give-up line names the holder and the wait", () => {
		const p = join(mkdtempSync(join(tmpdir(), "wl-")), "held.lock")
		writeFileSync(p, "12345 99")
		expect(lockDeferredLine("maintenance", p, 600_000)).toBe(
			"maintenance: deferred — lock held by pid 12345 (waited 600000ms); the next timer fire will do this work",
		)
		// An unreadable file says so rather than printing a guessed PID.
		rmSync(p, { force: true })
		expect(lockDeferredLine("vuln-fix", p, 1)).toContain("lock file unreadable")
	})
})

/**
 * `acquireWithWait` — the nightly job must outlast a tick, not lose to it.
 *
 * The tick holds the lock ~36s every 5 minutes; the sync holds it ~2.5 minutes
 * once a day. Failing instantly on contention gave the nightly a real chance of
 * dying on a collision that would clear in seconds, reported as
 * `Result: exit-code` — the same signal as a genuine failure, in a job whose
 * whole recent history was being misread because of that ambiguity.
 */
describe("acquireWithWait", () => {
	test("takes a free lock immediately", async () => {
		const path = join(mkdtempSync(join(tmpdir(), "lockw-")), "free.lock")
		const lock = await acquireWithWait(path, 500, 10)
		expect(lock).not.toBeNull()
		lock?.release()
		expect(existsSync(path)).toBe(false)
	})

	test("waits for a holder that releases, then succeeds", async () => {
		const path = join(mkdtempSync(join(tmpdir(), "lockw-")), "held.lock")
		// A live PID, so the lock is not recycled as stale.
		writeFileSync(path, String(process.pid))
		setTimeout(() => {
			rmSync(path, { force: true })
		}, 40)
		const lock = await acquireWithWait(path, 2_000, 10)
		expect(lock).not.toBeNull()
		lock?.release()
	})

	test("gives up after the budget instead of hanging forever", async () => {
		const path = join(mkdtempSync(join(tmpdir(), "lockw-")), "stuck.lock")
		writeFileSync(path, String(process.pid))
		const started = Date.now()
		const lock = await acquireWithWait(path, 120, 10)
		expect(lock).toBeNull()
		// Bounded: it must not outlast its budget by much, or the unit's
		// TimeoutStartSec would kill it with a less useful message.
		expect(Date.now() - started).toBeLessThan(1_000)
		rmSync(path, { force: true })
	})
})
