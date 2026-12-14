/**
 * Per-PR decision pipeline + tick runner — port of `scripts/pr-queue-worker.py`
 * lines 1833-2186 (`main`), plus `notify_skip_once` (485-495) and the no-code
 * review body (1915-1923). This file is now ONLY the orchestrator: the step
 * bodies, the conflict resolver and the shared vocabulary moved to siblings.
 *
 *   ./context — `Ctx`, the flat `WorkerDeps` injection surface, the constants
 *               and every small helper (`notifySkipOnce`, `refetchHead`, …).
 *   ./steps   — STEP A0 (pin guard), A (review), A2 (lockfile pre-fix),
 *               B (AI fix). Runs before any gate.
 *   ./gates   — the conflict resolver, STEP C/D (safety + CI) and STEP E
 *               (approve + merge). Every arm ends the PR's turn.
 *
 * THE ORDER IS THE PRODUCT. A PR walks exactly one path: pin guard →
 * review/trigger → permanent skip → AI fix → safety → CI → mergeable →
 * approve+merge, and each gate ends the PR's turn. The pin guard is BEFORE the
 * review (1885) and its `continue` is UNCONDITIONAL (1899), so a failed close
 * abandons the PR without counting it skipped. A TRIGGERED review is NOT a skip
 * (1934). The wiring below is the Python's order, unchanged.
 *
 * EVERY REPORT STRING IS A LITERAL. They land on a Discord channel an operator
 * reads, and several are contracts (the `[INFRA]` prefix, `⏭️  Permanently
 * skipped:`, `Unresolvable merge conflict`). The emoji, the two spaces after
 * `⏭️`/`⚠️` and the 3-space indent are the Python's.
 *
 * `deps` is ONE flat object and is the UNION of the ported modules' own deps
 * (`AiFixDeps`, `LockfixDeps`, `MergeDeps`, `RunUpstreamSyncDeps`), not a
 * parallel abstraction. Every global the Python reached for is a field, which
 * is what makes a whole tick testable without a socket.
 *
 * `runTick` is deliberately NOT responsible for `bootstrapEnv()`: the Python
 * did that at import time, before its config constants resolved, and
 * `src/index.ts` is where it has to happen (see env.ts's call-order note).
 *
 * The re-exports below keep this module's public surface exactly what it was
 * before the split — `index.ts` and the tests import from here, and neither
 * should have to learn that the steps moved.
 */

import { LOCK_FILE } from "../lock.ts"
import { alreadyFixed, getSkipReason, pruneClosedFixState } from "../state.ts"
import { runUpstreamSync } from "../sync/run.ts"
import type { ReportPort } from "./autofix.ts"
import {
	AI_FIX_ENABLED,
	type Ctx,
	checkHeadCi,
	ctime,
	notifySkipOnce,
	type PrResult,
	strOf,
	titleOf,
	type WorkerDeps,
} from "./context.ts"
import { resolveConflict, stepMerge, stepSafetyAndCi } from "./gates.ts"
import { findReviewComment } from "./review.ts"
import { analyzeReviewSafety } from "./safety.ts"
import { gatherOpenPrs, type OpenPr } from "./scan.ts"
import { stepAiFix, stepBumpGuard, stepPinGuard, stepReview } from "./steps.ts"

export {
	ctime,
	type LockPort,
	type Notify,
	type PrResult,
	UNRESOLVABLE_CONFLICT,
	type WorkerDeps,
} from "./context.ts"

/** Python's four counters (1859-1862), summed across the tick's PRs. */
export type PrCounts = { merged: number; triggered: number; fixed: number; skipped: number }

/** The four counter keys, for the tick's accumulate loop. */
const COUNTERS: (keyof PrCounts)[] = ["merged", "triggered", "fixed", "skipped"]

type DependabotCiStatus = {
	state: "not-dependabot" | "green" | "red" | "pending" | "unknown"
	message?: string
}

async function dependabotCiStatus(deps: WorkerDeps, c: Ctx): Promise<DependabotCiStatus> {
	if (c.author !== "dependabot[bot]") return { state: "not-dependabot" }

	const ci = await checkHeadCi(deps, c)
	if (ci.ok) return { state: "green", message: ci.msg }
	// A RUNNING suite is neither green nor red. Reporting it as red printed
	// "🔧 Dependabot CI is red — offering Claude Code a fix" and cleared
	// `already` for a bump whose checks had simply not finished.
	if (ci.pending) return { state: "pending", message: ci.msg }
	return { state: ci.unknown ? "unknown" : "red", message: ci.msg }
}

// ── process_pr ──────────────────────────────────────────────────────────────

/**
 * One PR, start to finish, in the Python's order. Every human-readable line
 * reaches `deps.report` by the time this returns — the Python's BUFFER
 * discipline — and the four booleans say which counters that PR moved.
 *
 * `already` is read ONCE (1940) and threaded to `stepAiFix` only. It is
 * deliberately NOT passed to the conflict resolver any more: `already` records
 * the AI-FIX phase, and a clean-tree no-op there says nothing about whether the
 * branch still conflicts. Using it as the resolver's gate is what deadlocked
 * MythEclipse/BotWa#29 and #27 — see `resolveConflict`.
 */
export async function processPr(deps: WorkerDeps, open: OpenPr): Promise<PrResult> {
	const { token, repo, pr } = open
	const c: Ctx = {
		token,
		repo,
		prNum: pr?.number,
		title: titleOf(pr),
		headSha: strOf(pr?.head?.sha),
		headRef: strOf(pr?.head?.ref),
		baseRef: strOf(pr?.base?.ref),
		author: strOf(pr?.user?.login),
		isForkPr: Boolean(pr?.head?.repo?.full_name && pr.head.repo.full_name !== repo),
		mergeable: typeof pr?.mergeable === "boolean" ? pr.mergeable : null,
		createdAt: pr?.created_at,
		fixState: deps.loadFixState(),
		noCodeReview: false,
		score: "",
		out: { merged: false, triggered: false, fixed: false, skipped: false },
	}

	deps.report.push(`\n${"─".repeat(40)}`)
	deps.report.push(`🔀 ${repo} #${c.prNum} — ${c.title.slice(0, 60)}`)
	deps.report.push(`   👤 ${c.author} | branch: ${c.headRef} → ${c.baseRef}`)

	if (pr?.merged || pr?.state !== "open") {
		deps.report.push("   ⏭️  PR is already merged or closed")
		c.out.skipped = true // Python lines 1877-1879
		return c.out
	}
	// A DRAFT IS NOT READY, AND THE WORKER MUST NOT DO ITS WORK FOR IT.
	//
	// Nothing here filtered `draft`, so a WIP PR went through the whole pipeline:
	// a PR-Agent review was triggered, the agent ran (up to 1800s), and
	// `stepMerge` published a PUBLIC approval — then GitHub refused the merge
	// with 405 because a draft cannot be merged. The approval outlives the failed
	// merge, so the worker left a permanent endorsement on a PR its author had
	// explicitly marked unfinished. That is the same "approved but not mergeable"
	// artifact `mergeableGate` exists to prevent, reached by a different route.
	//
	// Draft is a state the author controls, so waiting costs nothing and cannot
	// pin the PR: `ready_for_review` moves it out of draft and the next tick
	// processes it normally. The webhook path already ignores drafts for the same
	// reason (handle-webhook.ts); this is the polling path catching up.
	if (pr?.draft === true) {
		deps.report.push("   ⏭️  Draft PR — waiting for the author to mark it ready for review")
		c.out.skipped = true
		return c.out
	}
	if (await stepPinGuard(deps, c)) return c.out
	// BEFORE the review: a bump that cannot install does not need a review, an AI
	// fix, or a CI wait — and paying for any of the three on it is the bug this
	// guard exists for. Placed here rather than after `stepReview` because a
	// triggered review would otherwise end the tick and defer the verdict.
	if (await stepBumpGuard(deps, c)) return c.out

	const earlySkipReason = getSkipReason(c.fixState, repo, c.prNum, c.headSha)
	if (earlySkipReason) {
		deps.report.push(`   ⏭️  Permanently skipped: ${earlySkipReason} (until head SHA changes)`)
		await notifySkipOnce(deps, c, earlySkipReason)
		c.out.skipped = true
		return c.out
	}

	const dependabotStatus = await dependabotCiStatus(deps, c)
	const existingReview =
		dependabotStatus.state === "green"
			? await findReviewComment(deps.api, c.token, c.repo, c.prNum, c.headSha)
			: null
	if (
		dependabotStatus.state === "green" &&
		!dependabotStatus.message?.includes("No CI configured") &&
		!dependabotStatus.message?.includes("No test CI configured") &&
		(!existingReview || analyzeReviewSafety(existingReview).safe) &&
		!(
			c.fixState[repo]?.[String(c.prNum)]?.sha === c.headSha &&
			Number(c.fixState[repo]?.[String(c.prNum)]?.fix_commits ?? 0) > 0
		)
	) {
		deps.report.push(
			`   🤖 Dependabot CI green (${dependabotStatus.message}) — merging without AI review`,
		)
		c.score = "N/A"
		c.out.merged = await stepMerge(deps, c)
		if (!c.out.merged) c.out.skipped = true
		return c.out
	}

	let review = await stepReview(deps, c)
	if (review === null) return c.out // Triggered review: NOT a skip (line 1934).

	let already = alreadyFixed(c.fixState, repo, c.prNum, c.headSha)
	if (dependabotStatus.state === "red") {
		already = false
		deps.report.push("   🔧 Dependabot CI failed — checking repair options with Hermes Agent")
	}
	const skipReason = getSkipReason(c.fixState, repo, c.prNum, c.headSha)
	if (skipReason) {
		// Respect the recorded reason until the head changes; re-running every cron
		// tick is exactly what the skip exists to prevent (1942-1949).
		deps.report.push(`   ⏭️  Permanently skipped: ${skipReason} (until head SHA changes)`)
		// Python line 1947 calls `notify_skip_once(...)` as a BARE statement — the
		// notification fires, but no `🔔 Skip notified` line is appended. Only the
		// three `if notify_skip_once(...):` sites (2028, 2102, 2158) report it, so
		// routing this through `reportSkipNotice` would put a line in the ops
		// channel on every tick of every permanently-skipped PR. This is the single
		// site in the port that must notify silently.
		await notifySkipOnce(deps, c, skipReason)
		c.out.skipped = true
		return c.out
	}

	const reviewedHead = c.headSha
	await stepAiFix(deps, c, already, review)
	if (c.headSha !== reviewedHead) {
		// A pushed fix (or concurrent author push) invalidates the old verdict.
		c.noCodeReview = false
		review = await stepReview(deps, c, false)
		if (review === null) return c.out
	}
	if (await stepSafetyAndCi(deps, c, review)) return c.out

	// `=== false`, NOT falsy: GitHub's `mergeable` is null while it computes, and
	// the Python treats that as "not a conflict" (line 2066).
	if (c.mergeable === false) {
		deps.report.push("   🔴 Merge conflicts")
		await resolveConflict(
			deps,
			c,
			"   🔄 Branch updated to a new commit (conflict fix pushed)",
			true,
		)
		c.out.skipped = true
		return c.out
	}
	c.out.merged = await stepMerge(deps, c)
	// Python: every non-merged arm falls into skipped_count.
	if (!c.out.merged) c.out.skipped = true
	return c.out
}

// ── run_tick ────────────────────────────────────────────────────────────────

/**
 * One cron tick: lock → upstream sync → PR fan-out → summary → flush, with the
 * lock released on every exit including a throw.
 *
 * THE TWO SILENT EXITS ARE SILENT ON PURPOSE. A lost lock (1837) and a tick with
 * nothing to do and nothing to sync (1847) both return before a single BUFFER
 * line: the report is Discord-posted on a non-TTY, and an empty tick posting
 * "0 PRs" every five minutes is how a channel stops being read.
 *
 * The Python's BUFFER is one global that the sync, the AI fix and the summary
 * all append to in that order. The collector here is the same object for all
 * three, so the interleaving survives — and it also returns the lines, which is
 * what the brief's `Promise<string[]>` promises.
 */
export async function runTick(deps: WorkerDeps): Promise<string[]> {
	const lines: string[] = []
	const start = deps.now()
	// Set by the workdir sweep below and reported on both the normal and the
	// empty-queue return path. Declared here because the sweep runs before the
	// report header is built.
	let sweepNotice = ""

	const lock = deps.lock.acquire(LOCK_FILE)
	if (!lock) return lines // Python lines 1837-1838
	deps.onLockAcquired?.(() => lock.release())

	const report: ReportPort = {
		push: (line: string) => {
			lines.push(line)
			deps.report.push(line)
		},
	}
	const tick: WorkerDeps = { ...deps, report }

	try {
		const syncLines = await runUpstreamSync(
			{
				run: deps.run,
				workdirs: deps.workdirs,
				agent: deps.agent,
				api: deps.api,
				fetchGhToken: deps.fetchGhToken,
				postDiscord: deps.postDiscord,
				loadState: deps.loadSyncState,
				saveState: deps.saveSyncState,
				now: deps.now,
				report,
				repoOverrides: deps.repoOverrides,
			},
			{ dry: deps.dry },
		)
		const allPrs = await gatherOpenPrs(deps.api)
		// Sweep BEFORE the empty-queue early return. The sweep used to sit after
		// it, which meant it never ran in the one state that matters most: with
		// zero open PRs the whole queue is stale, and that is exactly when the
		// early return fired. Measured on 2026-10-17 — 0 open PRs across every
		// repo, 56 stale workdirs, and no sweep line in the report.
		//
		// Safe to run unconditionally because `sweepStaleWorkdirs` requires BOTH
		// that the PR be absent from the open set AND that the directory be older
		// than `SWEEP_MIN_AGE_HOURS`. A failed or partial scan can therefore only
		// remove directories that are already old; a live clone is never old,
		// because a tick reuses and re-fetches it. The two conditions agreeing is
		// what makes this correct under a bad scan, and it is why the age floor is
		// not just a nicety.
		//
		// NOT a `skip_reason` and NOT left to chance: this is the same leak that
		// filled a 7.8G tmpfs and broke an unrelated service's deploy.
		if (!deps.dry) {
			const openKeys = new Set(
				allPrs.map((o) => `${o.repo}/${o.pr?.number}`).filter((k) => !k.endsWith("undefined")),
			)
			const swept = deps.workdirs.sweepStale?.(openKeys) ?? 0
			if (swept > 0) {
				// Reported before the header so the count lands even on the
				// empty-queue return path below.
				sweepNotice = `   🧹 Swept ${swept} stale clone workdir(s) / prompt audit(s) for closed PRs`
			}
		}
		if (!allPrs.length && !syncLines.length) {
			if (sweepNotice) lines.push(sweepNotice)
			return lines // Python lines 1847-1848
		}

		report.push(`🔍 PR Queue Worker — ${ctime(start)}`)
		report.push("=".repeat(50))
		if (sweepNotice) report.push(sweepNotice)
		for (const line of syncLines) report.push(line) // Python lines 1852-1853
		if (allPrs.length) {
			report.push(`📋 Found ${allPrs.length} open PR(s) to process`)
			if (AI_FIX_ENABLED) report.push("   ✨ AI repair enabled (Hermes Agent)")
		}

		const counts: PrCounts = { merged: 0, triggered: 0, fixed: 0, skipped: 0 }
		for (const open of allPrs) {
			try {
				const r = await processPr(tick, open)
				for (const k of COUNTERS) if (r[k]) counts[k] += 1
			} catch (err) {
				report.push(`   ⚠️  ${open.repo}#${open.pr?.number}: ${String(err)}`)
				counts.skipped += 1
			}
		}

		// Prune AFTER the PRs are processed, so this tick's own entries survive
		// even if a PR is merged in the loop above. `allPrs` is the freshly
		// gathered open set, which is exactly the authority the prune needs — and
		// the reason it is safe: it ran against a real, non-empty scan rather than
		// an assumed one.
		if (!deps.dry) {
			const fixState = deps.loadFixState()
			const openKeys = new Set(
				allPrs.map((o) => `${o.repo}/${o.pr?.number}`).filter((k) => !k.endsWith("undefined")),
			)
			const removed = pruneClosedFixState(fixState, openKeys)
			if (removed > 0) {
				deps.saveFixState(fixState)
				report.push(`   🧹 Pruned ${removed} fix-state entr(ies) for closed/merged PRs`)
			}
			// Sweep the clone workdirs for those same closed PRs. The state prune
			// above has always had a sibling missing: `/tmp/pr-queue-work` was
			// cleaned ONLY on an error path, because the clone is deliberately
			// REUSED across ticks (see the reuse comment in `autofix.ts`), so it
			// accumulated one directory per PR ever touched and nothing removed
			// the ones whose PR had long since closed. On 2026-10-17 that reached
			// 56 dirs / 1.8G on a 7.8G tmpfs and filled it, failing an unrelated
			// service's deploy with `No space left on device` — the tar staged
			// its payload in /tmp.
			//
			// Safe by the same two rules as the state prune: it runs against a
			// real non-empty scan, and it only removes workdirs whose PR is NOT
			// open. A wrong open-PR set can therefore leave a workdir behind, but
			// can never delete one that is in use. The skip threshold is reused
			// rather than re-invented so a transiently empty scan cannot wipe
			// every clone at once — re-cloning is cheap but not free, and the
			// agent would lose a reused worktree mid-convergence.
			const swept = deps.workdirs.sweepStale?.(openKeys) ?? 0
			if (swept > 0) {
				report.push(`   🧹 Swept ${swept} stale clone workdir(s) for closed PRs`)
			}
		}

		report.push(`\n${"=".repeat(50)}`)
		report.push(`📊 Summary (${(deps.now() - start).toFixed(1)}s)`) // Python line 2175
		if (AI_FIX_ENABLED) report.push(`   ✨ AI fixes applied: ${counts.fixed}`)
		report.push(`   ✅ Merged: ${counts.merged}`)
		report.push(`   📡 Reviews triggered: ${counts.triggered}`)
		report.push(`   ⏭️  Skipped: ${counts.skipped}`)
		report.push("=".repeat(50))

		// `flush_log` (2183). On a non-TTY the flush posts to the ops channel, which
		// is one of the four effects `--dry` suppresses, so a rehearsal stays local.
		if (!deps.dry) await deps.flushReport()
	} finally {
		lock.release() // Python line 2186
	}
	return lines
}
