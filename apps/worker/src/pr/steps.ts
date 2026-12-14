/**
 * STEPS A0 / A / A2 / B — the walk from "a PR arrived" to "the AI fix has run or
 * declined to", extracted verbatim from `./pipeline` for the 400-line cap. THIS
 * IS A MOVE, NOT A REWRITE.
 *
 * The ORDER here is the product and it is unchanged: the pin guard runs BEFORE
 * the review and its end-of-turn is unconditional (Python 1885/1899), a
 * triggered review is NOT a skip (1934), and the trivial-PR lockfile pre-fix
 * (1953-1986) runs before the agent. Every report string, the emoji, the two
 * spaces after `⏭️`/`⚠️` and the 3-space indent are the Python's.
 *
 * The three-way bun/uv arm in `stepLockPrefix` keeps its explanatory comment
 * because it is the load-bearing part of that function, not decoration.
 */

import {
	badBumpReason,
	budgetRunCount,
	bumpAttempt,
	bumpBudgetRun,
	markBadBump,
	markFixed,
	markSkip,
} from "../state.ts"
import { checkPrStillValid, killOrphanedAgent, runAiFix } from "./autofix.ts"
import { commentBadBump, findBadBump } from "./bump-guard.ts"
import { checkCiPassed } from "./ci.ts"
import {
	AI_FIX_BUDGET_CEILING,
	AI_FIX_ENABLED,
	AI_FIX_RETRY_CEILING,
	type Ctx,
	isBudgetExhaustion,
	isInfra,
	isTransientInfra,
	movedSha,
	NO_CODE_REVIEW,
	persist,
	refetchHead,
	reportSkipNotice,
	stripInfra,
	subDeps,
	type WorkerDeps,
} from "./context.ts"
import {
	CI_WAIT_TIMEOUT_MS,
	EXPECTED_CI_CHECKS,
	iterationLine,
	MAX_FIX_ITERATIONS,
	shouldIterateAgain,
	waitForCiSettled,
} from "./fix-loop.ts"
import { detectPackageManagers, fixLockfile, isTrivialPr } from "./lockfix.ts"
import { mentionsLockfile, primaryLockfile } from "./managers.ts"
import { closeToolchainPr, TOOLCHAIN_PINS, toolchainPinViolation } from "./pins.ts"
import { findReviewComment, findTrivialNoReviewMarker, triggerReview } from "./review.ts"
import { analyzeReviewSafety } from "./safety.ts"

// ── STEP A0 — toolchain pin guard (1882-1899) ───────────────────────────────

/** True when the PR's turn is over. Closes dependabot bumps of a pinned major. */
export async function stepPinGuard(deps: WorkerDeps, c: Ctx): Promise<boolean> {
	if (c.author !== "dependabot[bot]") return false
	const violation = toolchainPinViolation(c.repo, c.title)
	if (!violation) return false
	const [pkg, oldVer, newVer] = violation

	deps.report.push(
		`   ⛔ Toolchain pin violation: ${pkg} ${oldVer} → ${newVer} (allowed major ${TOOLCHAIN_PINS[c.repo][pkg]})`,
	)
	if (deps.dry) {
		deps.report.push(`   🧪 dry run: would close #${c.prNum} (pin violation)`)
		c.out.skipped = true
		return true
	}
	const { status } = await closeToolchainPr(deps.api, c.token, c.repo, c.prNum, pkg, oldVer, newVer)
	if (status === 200) {
		deps.report.push(`   ✅ Closed #${c.prNum} (pin violation)`)
		c.out.skipped = true // Python counts a skip ONLY on a 200 close.
	} else {
		deps.report.push(`   ⚠️  Could not close PR (HTTP ${status}) — PR remains open`)
	}
	return true
}

// ── STEP A — review (1901-1936) ─────────────────────────────────────────────

/**
 * Returns the review body, or null when the PR STOPS for this tick — a review
 * was just triggered and needs a cycle.
 */
export async function stepReview(
	deps: WorkerDeps,
	c: Ctx,
	allowNoCodeMarker = true,
): Promise<string | null> {
	// THE HEAD SHA IS PART OF THE QUESTION. A guide published for an earlier
	// commit is not a review of this one, and accepting it let the worker score
	// and approve a diff nobody had looked at. `findReviewComment` refuses any
	// review that does not name this head; the tick then re-triggers, which
	// edits the persistent comment in place and stamps the marker.
	const found = await findReviewComment(deps.api, c.token, c.repo, c.prNum, c.headSha)
	if (found) {
		deps.report.push("   📝 Review found for the current commit")
		return found
	}
	// The trivial-PR branch (1912-1923) is a fix, not an optimisation: a
	// lockfile-only bump yields "No code suggestions found" rather than a guide,
	// and re-triggering every five minutes produced duplicate comment spam.
	if (
		allowNoCodeMarker &&
		isTrivialPr(c.title, c.author) &&
		(await findTrivialNoReviewMarker(deps.api, c.token, c.repo, c.prNum))
	) {
		deps.report.push("   📝 PR-Agent found no code to review; checking CI before merge")
		c.noCodeReview = true
		return NO_CODE_REVIEW
	}
	deps.report.push("   📡 No review for this commit — requesting PR-Agent review…")
	if (deps.dry) {
		deps.report.push("   [dry] Would trigger PR-Agent review")
		return null
	}
	const result = await triggerReview(
		{
			api: deps.api,
			fetchImpl: deps.fetchImpl,
			webhookSecret: deps.webhookSecret,
			webhookUrl: deps.webhookUrl,
		},
		c.repo,
		c.prNum,
		c.title,
		c.headSha,
		c.headRef,
		c.baseRef,
	)
	if (typeof result === "number" && result >= 200 && result < 300) {
		deps.report.push(`   ✅ PR-Agent review requested (HTTP ${result})`)
		c.out.triggered = true
	} else {
		deps.report.push(`   ⚠️  Review request failed: ${result}`)
	}
	return null
}

// ── STEP A2 — lockfile pre-fix for trivial PRs (1953-1986) ─────────────────

/**
 * For a lockfile-only PR whose CI is red, re-resolve and push the stale
 * lockfile BEFORE the AI agent runs — deterministically, for EVERY toolchain the
 * repo actually uses.
 *
 * THE CONDITION THIS USED TO HAVE WAS THE BUG. `early.msg.includes("typecheck")`
 * (ported from Python 1958) gated the whole step on a failing check being
 * *named* `typecheck`. This repo's CI names its job `Lint and format`, `Test`,
 * `Build` and `Drizzle drift`, and npm/pnpm/yarn installs all run in an
 * `Install` step — so for the fleet's actual failures the deterministic repair
 * never ran at all: the trivial bump fell through to the AI agent, which edits
 * source files and cannot regenerate a lockfile. The gate is now "CI is red", and
 * the TOOLCHAIN is decided by what is in the tree rather than by what a check is
 * called.
 *
 * EVERY DETECTED TOOLCHAIN IS REPAIRED, in table order, and the loop stops at the
 * first push that lands because that push changes the commit CI is judging. A
 * repo holding both `pnpm-lock.yaml` and `uv.lock` therefore gets whichever one
 * was actually stale, rather than a coin flip on detection order.
 *
 * THE UV GUARD SURVIVES. A CI message that already names `uv.lock` means the file
 * uv would re-resolve is the one being complained about, so re-resolving costs a
 * clone and changes nothing (Python 1973). The guard is now per toolchain — the
 * message naming `bun.lock` skips only the bun arm — which is the same rule with
 * the toolchain made explicit.
 */
export async function stepLockPrefix(deps: WorkerDeps, c: Ctx): Promise<void> {
	if (c.isForkPr) {
		deps.report.push("   ⏭️  Fork PR — skipping lockfile repair")
		return
	}
	const early = await checkCiPassed(deps.api, c.token, c.repo, c.headSha, deps.fetchGhToken())
	// A RUNNING SUITE IS NOT A RED ONE. `ok: false` covers three different
	// verdicts now (failed, pending, unreadable), and this arm's whole purpose is
	// "CI is red, so pre-fix the lockfile and push". Pushing a lockfile commit
	// while the checks are still running changes the head CI is judging and
	// throws away the run in progress — so pending and unknown both leave it
	// alone; the caller re-enters on the next tick and reads a settled verdict.
	if (early.ok || early.pending || early.unknown) return

	// The message naming a toolchain's own lockfile skips only that toolchain
	// (Python 1973): re-resolving the file CI just complained about costs a clone
	// and changes nothing.
	const candidates = (await detectPackageManagers(deps.api, c.token, c.repo, c.headSha)).filter(
		(pm) => !mentionsLockfile(early.msg, pm),
	)
	for (const pm of candidates) {
		deps.report.push(`   🔧 CI failed — checking whether ${primaryLockfile(pm)} needs repair…`)
		if (deps.dry) {
			deps.report.push("   🧪 dry run: would re-resolve and push the lockfile")
			return
		}
		const { ok, summary } = await fixLockfile(
			subDeps(deps),
			pm,
			c.repo,
			c.prNum,
			c.headRef,
			c.baseRef,
		)
		if (!ok) {
			// A failed repair reports nothing and moves on (Python 1965) — the PR
			// is not blocked, the agent still gets its turn, and the CI gate stays
			// the authority on whether it may merge.
			continue
		}
		deps.report.push(`   ✅ ${summary}`)
		const sha = movedSha(await refetchHead(deps, c), c.headSha)
		if (sha) {
			deps.report.push("   🔄 Branch updated to a new commit")
			c.headSha = sha
		}
		return
	}
}

// ── STEP A1 — unshippable-bump guard ────────────────────────────────────────

/**
 * Refuse a Dependabot bump that cannot install, BEFORE any agent run.
 *
 * THE COST THIS SAVES. `hub#61` + `pr-agent-server#27` were a
 * `@moonrepo/cli@2.6.3` bump whose platform binaries were never published. The
 * agent's prompt says "Make the failing job pass. Do not work around it", and no
 * edit to that branch can — so each run was guaranteed to burn its full
 * `--max-turns`/1800s budget and then be pinned. This check is two registry
 * reads on the FIRST tick instead.
 *
 * It returns true when the PR's turn is over. The PR is NOT closed: closing a
 * Dependabot bump is a silent loss, so the evidence is commented and a human
 * decides. The cached reason makes later ticks free.
 *
 * `deps.fetchRegistry` is optional: an install that does not wire it keeps the
 * previous behaviour exactly (every bump passes), which is the safe default —
 * this guard may only ever ADD a refusal on positive evidence.
 */
export async function stepBumpGuard(deps: WorkerDeps, c: Ctx): Promise<boolean> {
	if (c.author !== "dependabot[bot]") return false
	const cached = badBumpReason(c.fixState, c.repo, c.prNum, c.headSha)
	if (cached) {
		deps.report.push(`   ⛔ Unshippable bump (cached at this SHA): ${cached}`)
		c.out.skipped = true
		return true
	}
	if (!deps.fetchRegistry) return false

	const bad = await findBadBump(c.title, deps.fetchRegistry)
	if (!bad) return false

	deps.report.push(`   ⛔ Unshippable bump: ${bad.reason}`)
	markBadBump(c.fixState, c.repo, c.prNum, c.headSha, bad.reason)
	persist(deps, c.fixState)
	if (deps.dry) {
		deps.report.push(`   🧪 dry run: would comment the evidence on #${c.prNum}`)
		c.out.skipped = true
		return true
	}
	const status = await commentBadBump(deps.api, c.token, c.repo, c.prNum, bad)
	deps.report.push(
		status >= 200 && status < 300
			? "   💬 Evidence posted — PR left open for manual review; AI repair skipped"
			: `   ⚠️  Could not comment the evidence (HTTP ${status})`,
	)
	c.out.skipped = true
	return true
}

// ── STEP B — AI fix (1951-2029) ─────────────────────────────────────────────

/**
 * Runs the agent on the PR branch, or skips because this SHA was handled
 * already. `check_pr_still_valid` runs FIRST (1993) so a PR closed under us is
 * not paid for, and its NEW head is adopted (1998-2000) so the merge path
 * re-reads reality instead of a stale sha.
 */
export async function stepAiFix(
	deps: WorkerDeps,
	c: Ctx,
	already: boolean,
	review = "",
): Promise<void> {
	// Repair lockfiles first, then decide from current CI and review evidence.
	// A no-code verdict is not evidence that a failing install needs no repair.
	const beforeLockRepair = c.headSha
	if (isTrivialPr(c.title, c.author) && !already) await stepLockPrefix(deps, c)
	// The old review no longer describes a lockfile repair that just landed.
	if (c.headSha !== beforeLockRepair) return
	if (!AI_FIX_ENABLED) return

	// THE BUDGET CEILING. A run that ends by exhausting its own allowance (turn
	// cap or wall clock) is retryable — see `isTransientInfra` — but it costs up
	// to `AI_FIX_TIMEOUT` (1800s) of a paid model, so it cannot be retried
	// without limit. Past `AI_FIX_BUDGET_CEILING` the agent is simply not
	// offered, and the PR falls through to the ordinary CI gate.
	//
	// NOT a skip, deliberately: a `skip_reason` is enforced "until head SHA
	// changes", which is a permanent stall for a blocker that lives outside the
	// branch. The PR stays visible, stays counted, and stays mergeable the
	// moment CI is green for any other reason (a base-branch fix, a maintainer
	// bumping the dependency properly).
	const budgetRuns = budgetRunCount(c.fixState, c.repo, c.prNum, c.headSha)
	if (budgetRuns >= AI_FIX_BUDGET_CEILING) {
		deps.report.push(
			`   ⏭️  Agent budget spent ${budgetRuns}× at this SHA — leaving it to the CI gate (not a skip)`,
		)
		return
	}
	if (deps.dry) {
		deps.report.push("   🧪 dry run: would run AI repair")
		return
	}

	if (c.isForkPr) {
		deps.report.push("   ⏭️  Fork PR — skipping AI repair")
		return
	}

	// ── NO AGENT RUN WHEN CI IS ALREADY GREEN ────────────────────────────────
	//
	// THE ORDER THIS FIXES. `stepAiFix` ran unconditionally: nothing between the
	// review and this call ever asked whether CI had anything wrong with it. So a
	// human PR that was already green — reviewed, mergeable, ready — still paid
	// for a full `AI_FIX_TIMEOUT` (1800s) agent run whose prompt is literally
	// "improve code quality of ALL changed files", and the agent then PUSHED that
	// rewrite onto the contributor's branch. The merge gate sat behind it, so the
	// PR could not merge until the rewrite finished, and what finally merged was
	// not the change that had been reviewed.
	//
	// Measured on MythEclipse/GMW#6: reviewed at 10:22, CI green at `f30321a0`,
	// `mergeable: true`, and the worker spent 16+ minutes rewriting the branch
	// instead of merging it. The queue lock is held for the whole run, so every
	// other PR in the fleet waited behind a PR that had no problem.
	//
	// The review is the product here: this worker exists to read a change and
	// decide whether it may land. Rewriting a green branch before that decision
	// inverts it — the operator reviewed one diff and got another.
	//
	// So the agent is offered ONLY when there is a failure to fix. This is the
	// same rule `stepLockPrefix` already applies for trivial PRs ("CI is red" is
	// its entry condition); it was simply never applied to the ordinary path.
	//
	// `unknown` does NOT buy a run either. An unreadable gate is transient
	// (GitHub 5xx, a rate limit, a runner still registering) and spending 30
	// minutes of a paid model on a guess is worse than waiting one tick — the
	// CI gate downstream refuses to merge on an unknown gate anyway.
	const ciNow = await checkCiPassed(deps.api, c.token, c.repo, c.headSha, deps.fetchGhToken())
	const reviewBlocked = review.length > 0 && !analyzeReviewSafety(review).safe
	if (ciNow.ok && !reviewBlocked) {
		deps.report.push(`   ✅ CI passed (${ciNow.msg}) — no repair needed; checking merge readiness`)
		return
	}
	if (ciNow.unknown) {
		deps.report.push(`   ⏳ Cannot read CI (${ciNow.msg}) — waiting before attempting repair`)
		return
	}
	// PENDING is not RED. `checkCiPassed` answers `ok: false` for both, and the
	// explicit `pending` flag separates them — reading pending as red would
	// launch the agent against a suite that has not finished, which is the same
	// waste this block exists to stop. The downstream CI gate waits for pending
	// too, so waiting here costs one tick and nothing else.
	if (ciNow.pending) {
		deps.report.push(`   ⏳ ${ciNow.msg} — waiting for results before attempting repair`)
		return
	}
	const entry = c.fixState[c.repo]?.[String(c.prNum)]
	const repairRuns =
		entry?.repair_sha === c.headSha && deps.now() < Number(entry.repair_after ?? 0)
			? Number(entry.repair_runs ?? 0)
			: 0
	if (repairRuns >= AI_FIX_RETRY_CEILING) {
		deps.report.push(
			`   ⏭️  Repair attempts spent ${repairRuns}× at this SHA — cooling down before retrying`,
		)
		return
	}
	deps.report.push(
		reviewBlocked
			? "   🔧 Review found blockers — starting a repair from the findings"
			: `   🔧 CI failed (${ciNow.msg}) — starting AI repair`,
	)

	// ── FIX UNTIL CI IS GREEN ────────────────────────────────────────────────
	//
	// The single-shot flow below this line ends the moment a commit is pushed.
	// Nothing asked whether that push actually fixed CI, so a fix that did not
	// work looked exactly like one that did — and since the push moves the head,
	// the next tick's `alreadyFixed` printed "Already fixed at this SHA" and
	// waited forever. mcpedia#28 spent 97 ticks that way.
	//
	// This loop closes it: run the agent, wait for GitHub to settle CI on the new
	// head, read the NEW failure, and run again with that failure in the prompt —
	// until green, or the budget is spent. Every iteration reports itself, so the
	// operator sees the spend rather than discovering it.
	const maxIterations = MAX_FIX_ITERATIONS
	for (let iteration = 1; iteration <= maxIterations; iteration += 1) {
		const [valid, newSha, newMergeable, reason] = await checkPrStillValid(
			deps.api,
			c.token,
			c.repo,
			c.prNum,
			c.headSha,
		)
		if (!valid) {
			deps.report.push(`   ⏭️  Repair paused: ${reason}`)
			if (newSha) {
				c.headSha = newSha
				c.mergeable = typeof newMergeable === "boolean" ? newMergeable : null
			}
			return
		}

		c.fixState[c.repo] ??= {}
		c.fixState[c.repo][String(c.prNum)] ??= {}
		const repairEntry = c.fixState[c.repo][String(c.prNum)]
		const priorRuns =
			repairEntry.repair_sha === c.headSha && deps.now() < Number(repairEntry.repair_after ?? 0)
				? Number(repairEntry.repair_runs ?? 0)
				: 0
		if (priorRuns >= AI_FIX_RETRY_CEILING) return
		repairEntry.repair_sha = c.headSha
		repairEntry.repair_runs = priorRuns + 1
		repairEntry.repair_after = deps.now() + 30 * 60
		persist(deps, c.fixState)
		killOrphanedAgent(deps.procs, c.repo, c.prNum)
		const { ok, summary, commits, tipSha } = await runAiFix(
			subDeps(deps),
			c.repo,
			c.prNum,
			c.title,
			c.headSha,
			c.headRef,
			c.baseRef,
			c.token,
			reviewBlocked ? review : "",
		)

		if (!ok) {
			// A genuine failure ends the loop: retrying an [INFRA] fault or a
			// clone error costs another 30 minutes and reaches the same place.
			await reportAiFixFailure(deps, c, summary)
			return
		}

		deps.report.push(`   ✨ ${summary}`)
		markFixed(c.fixState, c.repo, c.prNum, tipSha || c.headSha, commits)
		persist(deps, c.fixState)
		if (commits > 0) c.out.fixed = true

		if (commits === 0) {
			// Nothing was pushed. There is no new head, but there may still be a RED
			// CI — and that is not nothing. The agent found no code to improve, which
			// for a CI blocker (a config fault, a bad test assertion) is the honest
			// answer and also exactly the state mcpedia#28 died in: `Already fixed`
			// then silence, forever.
			//
			// So instead of returning, read the CURRENT failure and say it. It costs
			// one API round-trip and turns a dead end into a diagnosis the operator
			// and the notification can act on. It does NOT re-run the agent: the same
			// tree with the same evidence would produce the same nothing, which is
			// the loop the retry ceiling exists to prevent.
			deps.report.push("   ⏭️  Agent made no commit — checking CI on the current head")
			const fresh = await refetchHead(deps, c)
			const sha = movedSha(fresh, c.headSha)
			if (sha) c.headSha = sha
			const current = await checkCiPassed(deps.api, c.token, c.repo, c.headSha, deps.fetchGhToken())
			// Same distinction as above: a suite that is still running is not a
			// failure the agent failed to fix, and saying so sends the operator
			// after a red build that does not exist.
			if (!current.ok && !current.unknown && !current.pending) {
				deps.report.push(`   ⚠️  CI is red and the agent could not fix it: ${current.msg}`)
				deps.report.push("   ⏭️  No repair landed; manual review may be needed")
			}
			return
		}

		// New commit on the branch: adopt the head and WAIT for CI on it.
		const fresh = await refetchHead(deps, c)
		const sha = movedSha(fresh, c.headSha) ?? (tipSha && tipSha !== c.headSha ? tipSha : null)
		if (sha) {
			deps.report.push("   🔄 Branch updated — checking the new commit before merge")
			c.headSha = sha
			c.mergeable = typeof fresh?.mergeable === "boolean" ? fresh.mergeable : null
		}

		const verdict = await waitForCiSettled(deps.api, c.token, c.repo, c.headSha, {
			sleep: deps.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms))),
			startupGraceMs: deps.sleep ? 60_000 : 0,
			// The fix MUST be verified by the real suite: a head with no workflow run
			// reads as green on zero checks otherwise, which is how an untested fix
			// got auto-merged.
			expectedChecks: EXPECTED_CI_CHECKS,
			// Same PAT the gate uses: without it the poll would spend its whole
			// timeout on an `unknown` that cannot resolve — the App has no
			// `statuses` permission, so the combined-status read is a permanent 403.
			pat: deps.fetchGhToken(),
		})
		if (reviewBlocked) return // A new review must judge the repaired head before another repair.
		if (verdict.ci.ok) {
			deps.report.push(`   ✅ CI green after iteration ${iteration} — ${verdict.ci.msg}`)
			return
		}
		if (verdict.timedOut) {
			deps.report.push(
				`   ⏳ CI still pending after ${Math.round(CI_WAIT_TIMEOUT_MS / 1000)}s — leaving it to the CI gate`,
			)
			return
		}
		// An unknown gate is not an invitation to retry: a fix aimed at an
		// unreadable failure would be guesswork, and silence is not a pass.
		if (verdict.ci.unknown) {
			deps.report.push(`   ⚠️  ${verdict.ci.msg} — cannot verify, not iterating`)
			return
		}
		if (!shouldIterateAgain(verdict, iteration, maxIterations)) {
			deps.report.push(
				`   ⚠️  CI still red after ${maxIterations} fix iteration(s) — ${verdict.ci.msg}`,
			)
			deps.report.push("   ⏭️  Repair paused — the next tick checks CI on the new head")
			return
		}
		deps.report.push(iterationLine(iteration, maxIterations, verdict.ci))
	}
}

/**
 * Report a fix attempt that FAILED (as opposed to one that completed with no
 * commit). Extracted so the iteration loop can call it without duplicating the
 * transient/permanent split — that split is the difference between "retry next
 * tick" and "pin this SHA forever", and two copies of it would eventually drift.
 */
async function reportAiFixFailure(deps: WorkerDeps, c: Ctx, summary: string): Promise<void> {
	deps.report.push(`   ⚠️  AI repair did not complete: ${summary}`)
	// A run cut off by its own turn/time allowance is counted FIRST, because it
	// is both retryable (never pinned — see `isTransientInfra`) and expensive
	// (capped by `AI_FIX_BUDGET_CEILING`). The two arms below cannot express
	// that: one pins, the other counts without a ceiling.
	if (isBudgetExhaustion(summary)) {
		const runs = bumpBudgetRun(c.fixState, c.repo, c.prNum, c.headSha)
		persist(deps, c.fixState)
		const left = AI_FIX_BUDGET_CEILING - runs
		deps.report.push(
			left > 0
				? `   🔁 Agent exhausted its budget (${runs}/${AI_FIX_BUDGET_CEILING} at this SHA — retrying next tick)`
				: `   ⏭️  Agent budget spent (${runs}/${AI_FIX_BUDGET_CEILING}) — leaving it to the CI gate, not a skip`,
		)
		return
	}
	if (isInfra(summary) && !isTransientInfra(summary)) {
		// Infra-level failure (CLI missing / no credential): permanently skip at
		// this SHA, or retrying every 5 min would just loop (2023-2025).
		const why = stripInfra(summary)
		markSkip(c.fixState, c.repo, c.prNum, c.headSha, why)
		persist(deps, c.fixState)
		await reportSkipNotice(deps, c, why)
		return
	}
	if (isTransientInfra(summary)) {
		// A TRANSIENT infra failure — a 4xx/5xx from the gateway, a quota or
		// rate-limit refusal, a socket error. Deliberately NOT recorded: a
		// `skip_reason` is enforced "until head SHA changes", and nothing will
		// move that SHA, because the fix is quota or a token rather than a code
		// change. Recording it is how a 403 FreeTierError once pinned hub#46 and
		// pr-agent-server#5 for good with a healthy agent sitting behind them.
		//
		// `bumpAttempt` records the failure as a DIAGNOSTIC (the report can then
		// say "attempt 7"), and it is still not a ceiling — nothing reads it to
		// decide to give up, so the next tick simply tries again.
		const attempts = bumpAttempt(c.fixState, c.repo, c.prNum, c.headSha)
		persist(deps, c.fixState)
		deps.report.push(`   🔁 Transient infra failure — will retry next tick (attempt ${attempts})`)
	}
}
