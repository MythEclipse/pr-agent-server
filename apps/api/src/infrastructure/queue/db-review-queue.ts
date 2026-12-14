// The QueueRepository-backed review queue.
//
// This is the half of P3 that makes the review queue survive a restart. It
// exposes the same surface the in-memory implementation does — enqueue with
// coalescing dedupe, a `run` callback, and `drain()` for tests — but state
// lives in Postgres rather than in a Set that a crash erases.

import type { ReviewJob } from "../../application/queue/review-queue.ts"
import type { QueueRepository, TQueueStats } from "../../domain/review/queue-repository.ts"

export interface IDbReviewQueue {
	enqueue(job: ReviewJob): Promise<"queued" | "deduped">
	/** Re-claim interrupted work and start pumping. Call once on boot. */
	start(): Promise<void>
	/** Stop polling and claiming new jobs. */
	stop(): void
	/** Resolves when nothing is in flight. */
	drain(): Promise<void>
	/** Row counts, the same four the in-memory queue reports. */
	stats(): Promise<TQueueStats>
	readonly backend: "db"
}

export interface DbReviewQueueOptions {
	store: QueueRepository
	concurrency: number
	run: (job: ReviewJob) => Promise<void>
	log?: (message: string) => void
	pollIntervalMs?: number
	/** Awaited after persisting a newly queued job and before pumping it. */
	onQueued?: (job: ReviewJob) => void | Promise<void>
}

/**
 * How many attempts a job gets before it is left failed for good.
 *
 * THREE, because the failures worth retrying are transient (a 502, a rate limit,
 * a clone timeout) and three is enough to ride out a bad minute without turning a
 * permanently broken PR into an endless loop of model calls.
 */
const RETRY_MAX_ATTEMPTS = 3
/** Only recent failures are retried: an old one would comment on a stale head. */
const RETRY_WINDOW_MS = 24 * 60 * 60 * 1000
/** How often the failed-job sweep runs while the process is up. */
const RETRY_EVERY_MS = 30 * 60 * 1000

/**
 * Persistent review queue. `claimDue` is SKIP LOCKED under the hood, so two
 * API processes can share one database without double-reviewing a PR — which
 * would otherwise post a second GitHub comment for the same head SHA.
 */
export function makeDbReviewQueue(opts: DbReviewQueueOptions): IDbReviewQueue {
	const { store, concurrency, run, pollIntervalMs = 1_000 } = opts
	const writeLog = opts.log ?? console.error
	const log = (message: string) => {
		try {
			writeLog(message)
		} catch {
			// Logging must not interrupt queue recovery.
		}
	}
	const cap = Math.max(1, Math.floor(concurrency))

	let inFlight = 0
	let pumping = false
	let stopped = false
	let retryTimer: ReturnType<typeof setInterval> | undefined
	let sleepTimer: ReturnType<typeof setTimeout> | undefined

	const execute = async (job: ReviewJob): Promise<void> => {
		inFlight++
		const key = `${job.owner}/${job.repo}#${job.pr}`
		try {
			let error: string | null = null
			try {
				await run(job)
			} catch (err) {
				error = String(err)
				log(`[queue] review FAILED for ${key}: ${error}`)
			}
			// Retain the slot and retry only persistence during an outage. Replaying
			// the review would repeat the LLM call and GitHub publication, while
			// releasing it would strand a running row until the next restart.
			for (;;) {
				try {
					await store.complete(key, error)
					break
				} catch (err) {
					log(`[queue] completion deferred for ${key}: ${String(err)} — retrying`)
					await new Promise<void>((resolve) => setTimeout(resolve, pollIntervalMs))
				}
			}
		} finally {
			inFlight--
			// Every completion frees capacity, including ordinary successful runs.
			// Waiting for ALL reviews to finish can strand pending PRs behind one
			// slow review even though another concurrency slot is available.
			void pump()
		}
	}

	const pump = async (): Promise<void> => {
		if (stopped || pumping) return
		const slots = cap - inFlight
		if (slots <= 0) return
		pumping = true
		try {
			const due = await store.claimDue(slots)
			for (const job of due) {
				void execute({ owner: job.owner, repo: job.repo, pr: job.pr })
			}
		} catch (err) {
			log(`[queue] claim failed: ${String(err)}`)
		} finally {
			pumping = false
		}
	}

	const loop = async (): Promise<void> => {
		while (!stopped) {
			await pump()
			if (stopped) break
			// Keep polling even at capacity: a completion may race an active pump.
			await new Promise<void>((r) => {
				sleepTimer = setTimeout(r, pollIntervalMs)
				sleepTimer.unref?.()
			})
		}
	}

	return {
		backend: "db",
		async enqueue(job: ReviewJob) {
			const { deduped } = await store.enqueue({
				owner: job.owner,
				repo: job.repo,
				pr: job.pr,
				// The commit the delivery is about. `enqueue` needs it to tell a
				// re-request for work already done from new work on a finished
				// PR — see the conflict clause in the repository.
				headSha: job.headSha ?? null,
			})
			if (!deduped) {
				await opts.onQueued?.(job)
				void pump()
			}
			return deduped ? ("deduped" as const) : ("queued" as const)
		},
		async start() {
			const requeued = await store.requeueInterrupted()
			if (requeued > 0) {
				log(`[queue] requeued ${requeued} job(s) interrupted by a restart`)
			}
			// AND THE FAILURES. A `failed` row was terminal: `enqueue` re-arms one
			// only when the SAME PR gets another webhook, and a PR that failed and
			// then went quiet never gets one — measured on the live database, 8 rows
			// sat in `failed` with nothing that would ever look at them again. Most
			// were transient (a 502 from the gateway, a rate limit, a clone timeout),
			// which is the class a retry fixes and a person does not.
			//
			// At boot AND every half hour: boot alone would leave a failure that
			// happens right after a deploy sitting until the next one, and this is a
			// single indexed UPDATE against a table with hundreds of rows.
			const retryFailed = async (): Promise<void> => {
				try {
					const again = await store.requeueFailed({
						maxAttempts: RETRY_MAX_ATTEMPTS,
						withinMs: RETRY_WINDOW_MS,
					})
					if (again > 0) log(`[queue] requeued ${again} failed job(s) for another attempt`)
				} catch (err) {
					log(`[queue] failed-job requeue skipped: ${String(err)}`)
				}
			}
			await retryFailed()
			retryTimer = setInterval(() => void retryFailed(), RETRY_EVERY_MS)
			// `unref` so a test (or a short-lived process) is not held open by a
			// housekeeping timer that has nothing to do.
			retryTimer.unref?.()
			void loop()
		},
		stop() {
			stopped = true
			if (retryTimer) {
				clearInterval(retryTimer)
				retryTimer = undefined
			}
			if (sleepTimer) {
				clearTimeout(sleepTimer)
				sleepTimer = undefined
			}
		},
		/**
		 * The same four counters the in-memory queue reports, so the admin
		 * endpoint describes whichever backend is mounted. Without this the
		 * endpoint had to reach for the DB store directly, and under
		 * QUEUE_BACKEND=memory it reported four zeros while the memory queue was
		 * busy — a failing job was simply not visible anywhere.
		 */
		async stats() {
			return store.stats()
		},
		async drain() {
			// WAIT FOR THE ROWS, NOT FOR `inFlight`.
			//
			// `inFlight` only counts what has been CLAIMED. Probed: six jobs at
			// concurrency 2 returned from `drain()` after 123ms with 2 completed and
			// 4 rows still `pending`/`running` — because the `while (inFlight > 0)`
			// loop saw zero between poll ticks and resolved immediately. That makes
			// `drain()` useless for both of its callers: a test asserting on the
			// results reads a half-finished queue, and a graceful shutdown lets the
			// process exit with unclaimed work still in the table.
			//
			// So: stop the loop taking new work, then wait until nothing is left
			// unsettled in the store. `inFlight > 0` is still checked because a job
			// claimed but not yet marked running-in-store is invisible to `stats()`.
			while (true) {
				if (stopped) {
					if (inFlight === 0) return
				} else {
					await pump()
					const stats = await store.stats()
					if (inFlight === 0 && stats.pending === 0 && stats.running === 0) return
				}
				await new Promise<void>((r) => setTimeout(r, pollIntervalMs))
			}
		},
	}
}
