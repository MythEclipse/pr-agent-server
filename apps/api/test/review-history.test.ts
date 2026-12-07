// Review HISTORY is written, and the dashboard reads it.
//
// This file exists because of a measured production fact: the live database had
// 88 `review_queue_jobs` rows in state='done' and ZERO rows in `reviews`. Every
// review the system had ever run was invisible in the UI, and the list page's
// "No reviews yet." was not a rendering bug — nothing had ever inserted a row.
//
// So these tests drive the real repository (PGlite applies the committed
// migrations, exactly as a deploy does) and assert the two properties the UI
// depends on: a row exists per attempt, and it reaches a terminal status with
// the fields the detail page renders.

import { afterEach, beforeEach, describe, expect, test } from "vitest"
import { extractReviewScore, makeRecordReview } from "../src/application/review/record-review.ts"
import { createReviewRepository } from "../src/infrastructure/db/repositories/review-repository.ts"
import { createTestDb, type ITestDb } from "./helpers/test-db.ts"

let store: ITestDb

beforeEach(async () => {
	store = await createTestDb()
})

afterEach(async () => {
	await store.close()
})

describe("review history", () => {
	test("restart recovery heals old queued rows without a start time, but preserves newer rows", async () => {
		const reviews = createReviewRepository(store.db)
		const before = new Date("2026-01-02T00:00:00Z")
		const old = await reviews.insertReview({
			owner: "o",
			repo: "r",
			pr: 1,
			status: "queued",
			startedAt: null,
			createdAt: new Date("2026-01-01T00:00:00Z"),
		})
		const recent = await reviews.insertReview({
			owner: "o",
			repo: "r",
			pr: 2,
			status: "queued",
			startedAt: null,
			createdAt: new Date("2026-01-03T00:00:00Z"),
		})
		expect(await reviews.markInterrupted(before, "interrupted")).toBe(1)
		expect(await reviews.getReview(old.id)).toMatchObject({
			status: "failed",
			error: "interrupted",
			finishedAt: expect.any(Date),
		})
		expect(await reviews.getReview(recent.id)).toMatchObject({ status: "queued", finishedAt: null })
		expect(await reviews.markInterrupted(before, "interrupted again")).toBe(0)
	})

	test("restart recovery preserves terminal rows even when their finish time is missing", async () => {
		const reviews = createReviewRepository(store.db)
		for (const status of ["success", "failed"] as const) {
			await reviews.insertReview({
				owner: "o",
				repo: "r",
				pr: 1,
				status,
				startedAt: new Date("2026-01-01T00:00:00Z"),
				finishedAt: null,
			})
		}
		expect(await reviews.markInterrupted(new Date("2026-01-02T00:00:00Z"), "interrupted")).toBe(0)
		expect((await reviews.listReviews({})).rows.map((row) => row.status)).toEqual([
			"failed",
			"success",
		])
	})

	test("a successful review leaves ONE row the dashboard can list", async () => {
		const reviews = createReviewRepository(store.db)
		const history = makeRecordReview({ reviews })

		// A healthy store must return an id; null here would mean the insert failed
		// silently and every assertion below would be testing nothing.
		const id = await history.start({ owner: "o", repo: "r", pr: 5 })
		expect(id, "insert returned no id").not.toBeNull()
		if (id === null) return
		// `running`, not `queued`: `start()` runs when the queue has already handed
		// the job over, so the row it writes describes a review that is executing.
		// It used to say `queued`, which made the status `running` unreachable and
		// made `queued` mean "executing, or abandoned".
		expect((await reviews.getReview(id))?.status).toBe("running")

		await history.finish(id, {
			owner: "o",
			repo: "r",
			pr: 5,
			status: "success",
			model: "claude-sonnet-5",
			markdown: "## PR Reviewer Guide 🔍",
			score: "82/100",
			headSha: "abc123",
		})

		const page = await reviews.listReviews({ owner: "o", repo: "r" })
		expect(page.total).toBe(1)
		const row = page.rows[0]
		expect(row?.status).toBe("success")
		expect(row?.model).toBe("claude-sonnet-5")
		expect(row?.markdown).toBe("## PR Reviewer Guide 🔍")
		expect(row?.score).toBe("82/100")
		expect(row?.headSha).toBe("abc123")
		// The detail page renders a duration from these two.
		expect(row?.startedAt).toBeInstanceOf(Date)
		expect(row?.finishedAt).toBeInstanceOf(Date)
	})

	test("a failed review records the error and no markdown", async () => {
		const reviews = createReviewRepository(store.db)
		const history = makeRecordReview({ reviews })

		const id = await history.start({ owner: "o", repo: "r", pr: 6 })
		expect(id, "insert returned no id").not.toBeNull()
		if (id === null) return
		await history.finish(id, {
			owner: "o",
			repo: "r",
			pr: 6,
			status: "failed",
			error: "All models failed: failed to parse review response",
		})

		const row = await reviews.getReview(id)
		expect(row?.status).toBe("failed")
		expect(row?.error).toContain("failed to parse")
		expect(row?.markdown).toBeNull()
	})

	test("each attempt is its own row, so a re-review keeps history", async () => {
		const reviews = createReviewRepository(store.db)
		const history = makeRecordReview({ reviews })

		for (const sha of ["first", "second"]) {
			const id = await history.start({ owner: "o", repo: "r", pr: 7 })
			expect(id, "insert returned no id").not.toBeNull()
			if (id === null) continue
			await history.finish(id, { owner: "o", repo: "r", pr: 7, status: "success", headSha: sha })
		}

		const page = await reviews.listReviews({ owner: "o", repo: "r", pr: 7 })
		expect(page.total).toBe(2)
		expect(page.rows.map((r) => r.headSha)).toEqual(["second", "first"])
	})

	test("a delivery writes `queued`, then the run flips that SAME row to `running`", async () => {
		const reviews = createReviewRepository(store.db)
		const history = makeRecordReview({ reviews })

		const queuedId = await history.enqueue({ owner: "o", repo: "r", pr: 9 })
		expect(queuedId, "enqueue returned no id").not.toBeNull()
		if (queuedId === null) return

		const queued = await reviews.getReview(queuedId)
		expect(queued?.status).toBe("queued")
		// No start time: the wait is not part of the run, and the detail page's
		// duration must measure the run.
		expect(queued?.startedAt).toBeNull()

		const runningId = await history.start({ owner: "o", repo: "r", pr: 9 })

		// THE SAME ROW. A second row would be listed as a second review that never
		// finishes, and it would inflate the `running` counter permanently.
		expect(runningId).toBe(queuedId)
		const running = await reviews.getReview(queuedId)
		expect(running?.status).toBe("running")
		expect(running?.startedAt).toBeInstanceOf(Date)
	})

	test("countByStatus reports every status, including the ones with no rows", async () => {
		const reviews = createReviewRepository(store.db)
		const history = makeRecordReview({ reviews })

		// One running, one queued, one finished.
		const running = await history.start({ owner: "o", repo: "r", pr: 1 })
		if (running !== null) {
			await history.finish(running, { owner: "o", repo: "r", pr: 1, status: "success" })
		}
		const stillQueued = await history.enqueue({ owner: "o", repo: "r", pr: 2 })
		expect(stillQueued).not.toBeNull()
		const inFlight = await history.enqueue({ owner: "o", repo: "r", pr: 3 })
		if (inFlight !== null) await history.start({ owner: "o", repo: "r", pr: 3 })

		// Every key present: the dashboard renders a counter per status and a
		// missing key would make the counter disappear rather than read zero.
		expect(await reviews.countByStatus()).toEqual({
			queued: 1,
			running: 1,
			success: 1,
			failed: 0,
		})
	})

	test("an open row left by a dead process is failed on the next boot", async () => {
		const reviews = createReviewRepository(store.db)
		const history = makeRecordReview({ reviews })

		const id = await history.start({ owner: "o", repo: "r", pr: 11 })
		expect(id, "insert returned no id").not.toBeNull()
		if (id === null) return
		// The process dies here: `finish()` never runs, which is exactly the state
		// 9 rows were found in on the live database — the oldest five days old,
		// and the entire content of the dashboard's `queued` filter.
		const healed = await reviews.markInterrupted(
			new Date(Date.now() + 1_000),
			"interrupted: the process exited while this review was running",
		)
		expect(healed).toBe(1)

		const row = await reviews.getReview(id)
		expect(row?.status).toBe("failed")
		expect(row?.error).toContain("interrupted")
		expect(row?.finishedAt).toBeInstanceOf(Date)
	})

	test("markInterrupted leaves a review that is still running alone", async () => {
		const reviews = createReviewRepository(store.db)
		const history = makeRecordReview({ reviews })

		const id = await history.start({ owner: "o", repo: "r", pr: 12 })
		expect(id, "insert returned no id").not.toBeNull()
		if (id === null) return

		// A sweep whose cutoff predates the row: another process's boot must not
		// fail work that this process is still running.
		const healed = await reviews.markInterrupted(new Date(Date.now() - 60_000), "interrupted")
		expect(healed).toBe(0)
		expect((await reviews.getReview(id))?.status).toBe("running")
	})

	test("a history write failure never fails the review it describes", async () => {
		// The comment is already on the PR by the time this runs. Turning a
		// successful review into a thrown error because one UPDATE failed would
		// make the queue re-run work that already happened.
		const history = makeRecordReview({
			reviews: {
				insertReview: async () => {
					throw new Error("db down")
				},
				updateReview: async () => {
					throw new Error("db down")
				},
				markRunning: async () => {
					throw new Error("db down")
				},
				markInterrupted: async () => 0,
				countByStatus: async () => ({ queued: 0, running: 0, success: 0, failed: 0 }),
				getReview: async () => null,
				listReviews: async () => ({ rows: [], total: 0 }),
			},
		})
		await expect(
			history.finish(1, { owner: "o", repo: "r", pr: 1, status: "success" }),
		).resolves.toBeUndefined()
	})
})

describe("score extraction", () => {
	test("reads the score out of the model's YAML", () => {
		expect(extractReviewScore({ review: { score: 89 } })).toBe("89")
		expect(extractReviewScore({ review: { score: "82/100" } })).toBe("82/100")
	})
	test("returns null rather than the string 'undefined'", () => {
		// `String(undefined)` reaching this column would render as the literal
		// text "undefined" in the Score cell, which reads as a real value.
		expect(extractReviewScore(null)).toBeNull()
		expect(extractReviewScore({})).toBeNull()
		expect(extractReviewScore({ review: {} })).toBeNull()
		expect(extractReviewScore({ review: { score: "" } })).toBeNull()
	})
})
