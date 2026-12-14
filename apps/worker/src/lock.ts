/**
 * Worker lock — port of `scripts/pr-queue-worker.py` lines 200-234
 * (`get_lock` / `release_lock`).
 *
 * Atomic claim via `O_CREAT|O_EXCL` (`openSync(..., "wx")` in Node/Bun), so two
 * workers can never both believe they hold it. A lock file left behind by a
 * crashed / `kill -9`ed worker is recycled by checking whether the recorded PID
 * is still alive under `/proc`.
 *
 * A LIVE PID IS NOT ENOUGH TO SAY "THE HOLDER IS STILL RUNNING". PIDs are
 * recycled: measured on this host, a lock file containing `1` (systemd, up for
 * eleven days, nothing to do with the worker) blocked every caller for its whole
 * budget, and no amount of waiting cleared it — the PID was alive, so the lock
 * was never stale. The file therefore records the process START TIME as well
 * (`<pid> <starttime>`, field 22 of `/proc/<pid>/stat`), and a lock is stale
 * when the PID is gone OR its start time differs from the recorded one.
 */
import {
	closeSync,
	linkSync,
	openSync,
	readFileSync,
	statSync,
	unlinkSync,
	writeSync,
} from "node:fs"

/** Python `LOCK_FILE` (line 65) — the canonical path the run loop must claim. */
export const LOCK_FILE = "/tmp/pr-queue-worker.lock"

/**
 * Field 22 (`starttime`, in clock ticks since boot) of one `/proc/<pid>/stat`
 * line, or null when the line has no such field.
 *
 * SPLIT ON THE LAST `)`, because field 2 is `comm` and it can contain both
 * spaces and parentheses (`(my worker (x))`), so the first `)` is not the end of
 * it. Field 3 is the next token, and `starttime` is the 20th from there.
 */
export function startTimeFromStat(stat: string): string | null {
	const end = stat.lastIndexOf(")")
	if (end < 0) return null
	return (
		stat
			.slice(end + 2)
			.trim()
			.split(/\s+/)[19] ?? null
	)
}

/**
 * The start time of a live process, or null when the process does not exist.
 *
 * Exported so the caller can compare a recorded start time with the live one:
 * a lock naming a live PID whose start time has CHANGED is a recycled PID, not
 * the holder.
 */
export function processStartTime(pid: number): string | null {
	let raw: string
	try {
		raw = readFileSync(`/proc/${pid}/stat`, "utf8")
	} catch {
		return null
	}
	return startTimeFromStat(raw)
}

/**
 * The recorded holder of `path` as `<pid> <starttime>` would write it, or null
 * when the file is gone or unreadable.
 *
 * Used by the timer modes to say WHO held the lock in their give-up line: after
 * the fact the file is gone, so a line that names neither the holder nor the
 * wait cannot be diagnosed from the journal.
 */
export function lockHolder(path: string): string | null {
	try {
		const raw = readFileSync(path, "utf8").trim()
		return raw === "" ? null : raw
	} catch {
		return null
	}
}

/**
 * How long a TIMER-driven mode waits for the lock before deferring to the next
 * fire: 10 minutes.
 *
 * Sized to outlast a normal queue tick, which can legitimately hold the lock for
 * `AI_FIX_TIMEOUT` (30 minutes) — so contention is expected, not exceptional —
 * while staying inside the units' `TimeoutStartSec=1800` with room left for the
 * work itself. The default budget in `acquireWithWait` stays at 120s: the tick
 * and the manual modes rely on failing fast.
 */
export const TIMER_LOCK_BUDGET_MS = 600_000

/**
 * The line a TIMER-driven mode prints when it could not get the lock in time.
 *
 * NOT A FAILURE. The lock's own contract (`acquireWithWait`) is that a nightly
 * job waits rather than dies on a collision: a tick can legitimately hold the
 * lock for up to `AI_FIX_TIMEOUT` (30 minutes), so contention is expected. The
 * next timer fire does the work. Exiting 1 here is what made
 * `pr-agent-maintenance.service` report `Result: exit-code` at 00:49 and fire
 * `OnFailure=pr-agent-alert@…`, a signal indistinguishable from a real failure.
 *
 * IT NAMES THE HOLDER AND THE WAIT, because the journal is all anyone has
 * afterwards and the lock file is gone by then: `held the lock for 2 minutes`
 * could not be diagnosed at all.
 */
export function lockDeferredLine(prefix: string, path: string, waitedMs: number): string {
	const holder = lockHolder(path)
	const who =
		holder === null
			? "lock file unreadable when reporting"
			: `lock held by pid ${holder.split(/\s+/)[0] ?? holder}`
	return `${prefix}: deferred — ${who} (waited ${waitedMs}ms); the next timer fire will do this work`
}

/**
 * Wait up to `budgetMs` for the worker lock, then give up.
 *
 * WHY A DAILY JOB MUST WAIT AND A TICK MUST NOT. The tick runs every five
 * minutes and holds the lock for ~36s; the nightly sync runs once a day and holds
 * it for ~2.5 MINUTES. Failing instantly on contention is fine for the tick —
 * another one is along in five minutes — but for the nightly it means a ~1-in-8
 * chance of dying on a collision that would have cleared in seconds, reported as
 * `Result: exit-code`, which is indistinguishable from a real failure. That is
 * precisely the noise this job was just dug out of.
 *
 * The budget is a few tick lengths, so a normal tick always clears inside it,
 * while a genuinely stuck run still fails rather than hanging the unit past its
 * `TimeoutStartSec`.
 */
export async function acquireWithWait(
	path: string,
	budgetMs = 120_000,
	pollMs = 2_000,
): Promise<WorkerLock | null> {
	const deadline = Date.now() + budgetMs
	for (;;) {
		const lock = WorkerLock.acquire(path)
		if (lock) return lock
		if (Date.now() >= deadline) return null
		await new Promise((resolve) => setTimeout(resolve, pollMs))
	}
}

export class WorkerLock {
	private readonly ino: number | null
	private constructor(
		private readonly path: string,
		ino: number | null,
	) {
		this.ino = ino
	}

	/**
	 * Try to claim `path`. Returns null when another live worker holds it.
	 * Throws only for non-`EEXIST` errors (e.g. a permission problem), matching
	 * Python, where only `FileExistsError` is caught.
	 */
	static acquire(path: string): WorkerLock | null {
		const claimed = WorkerLock.claim(path)
		if (claimed !== null) return new WorkerLock(path, claimed)

		// EEXIST — read the recorded holder and decide whether it is still the
		// same process that took the lock.
		let alive = false
		let staleIno: number | null = null
		try {
			staleIno = statSync(path).ino
			const raw = readFileSync(path, "utf8").trim()
			// `<pid> <starttime>` is the current form; a bare PID is the older one.
			const [pidField, startField] = raw.split(/\s+/)
			// `int(raw)` semantics: whole-string integer only. `Number.parseInt`
			// would accept "12abc"; `Number` would accept "" as 0.
			const pid = /^[+-]?\d+$/.test(pidField ?? "") ? Number(pidField) : Number.NaN
			if (Number.isNaN(pid)) throw new Error(`non-numeric PID in ${path}`)
			const start = processStartTime(pid)
			if (start === null) {
				alive = false // the PID is gone
			} else if (startField === undefined) {
				// BACKWARD COMPATIBLE: a file written before start times were
				// recorded carries no second field. Declaring it stale on that
				// basis would steal a lock from a worker that is genuinely
				// running, so the old liveness-only rule stands for these.
				alive = true
			} else {
				// A live PID whose start time has changed is a RECYCLED PID — an
				// unrelated process that inherited the number, not the holder.
				alive = start === startField
			}
		} catch {
			alive = false // unreadable or non-numeric → treat as stale, same as Python
		}
		if (alive) return null

		// Stale lock: the holder is dead, so stealing is safe. Retry exactly ONCE —
		// a retry loop would spin against a lock that keeps being recreated.
		try {
			if (staleIno === null || statSync(path).ino === staleIno) {
				unlinkSync(path) // Python `unlink(missing_ok=True)`
			}
		} catch {
			/* already gone, or unremovable — the retry below decides */
		}
		const retried = WorkerLock.claim(path)
		return retried !== null ? new WorkerLock(path, retried) : null
	}

	/** Release the lock. Safe to call more than once. */
	release(): void {
		try {
			if (this.ino === null || statSync(this.path).ino === this.ino) {
				unlinkSync(this.path)
			}
		} catch {
			/* missing_ok semantics */
		}
	}

	private static claim(path: string): number | null {
		const tmp = `${path}.${process.pid}.${Math.random().toString(36).slice(2)}.tmp`
		let fd: number | null = null
		try {
			fd = openSync(tmp, "wx", 0o600)
			const start = processStartTime(process.pid)
			writeSync(fd, start === null ? String(process.pid) : `${process.pid} ${start}`)
			closeSync(fd)
			fd = null
			linkSync(tmp, path)
			return statSync(path).ino
		} catch (err) {
			if ((err as NodeJS.ErrnoException).code === "EEXIST") return null
			throw err
		} finally {
			if (fd !== null) {
				try {
					closeSync(fd)
				} catch {
					/* already closed */
				}
			}
			try {
				unlinkSync(tmp)
			} catch {
				/* already unlinked or never created */
			}
		}
	}
}
