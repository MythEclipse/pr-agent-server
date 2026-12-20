/**
 * The terminal gates and the shared conflict resolver — extracted verbatim from
 * `./pipeline` for the 400-line cap. THIS IS A MOVE, NOT A REWRITE.
 *
 * `resolveConflict` is the one block the Python wrote TWICE (2071-2105 and
 * 2134-2161), byte-identical except for the report line and whether the head is
 * re-fetched, so it is one function here with those two differences as
 * parameters. It is exported because its two call sites are in different files:
 * `stepMerge` below, and `processPr` in `./pipeline`.
 *
 * NOTE: the resolver no longer takes an `already` argument. The Python's
 * `!already` gate conflated "the AI fix already ran here" with "this conflict
 * was already attempted", which deadlocked the queue — see `resolveConflict`.
 *
 * `stepSafetyAndCi` and `stepMerge` are here because every one of their arms
 * ENDS the PR's turn — the safety block's `score` is carried out through `Ctx`
 * and the two dry-run arms are the ones that report what they would have done.
 * The stale-dependabot age arithmetic (Python 2051) is `ageDays` in `./context`.
 */

import {
	budgetRunCount,
	bumpAttempt,
	bumpBudgetRun,
	bumpConflictRun,
	bumpRebaseFailure,
	conflictRunCount,
	markFixed,
	markRebaseStep,
	markSkip,
	rebaseRequestedAt,
	rebaseStepAt,
} from "../state.ts"
import { checkPrStillValid, killOrphanedAgent, runAiFix } from "./autofix.ts"
import { closeStaleCiPr, STALE_CI_CLOSE_DAYS } from "./ci.ts"
import {
	AI_FIX_BUDGET_CEILING,
	AI_FIX_ENABLED,
	ageDays,
	CONFLICT_ATTEMPT_CEILING,
	type Ctx,
	headCiCached,
	isBudgetExhaustion,
	isInfra,
	isTransientInfra,
	movedSha,
	noteFailure,
	persist,
	refetchHead,
	reportSkipNotice,
	stripInfra,
	strOf,
	subDeps,
	UNRESOLVABLE_CONFLICT,
	type WorkerDeps,
} from "./context.ts"
import { approvePr, mergePr } from "./merge.ts"
import {
	closeUnrebasableBump,
	REBASE_COMMENTS,
	REBASE_LADDER,
	REBASE_MAX_FAILURES,
	REBASE_WAIT_SECONDS,
	type RebaseStep,
	requestDependabotRebase,
} from "./rebase.ts"
import { analyzeReviewSafety } from "./safety.ts"

// ── The conflict resolver, used from TWO sites (2071-2105 and 2134-2161) ────

/**
 * The "resolve this conflict with the agent, once per head SHA" block. The
 * Python writes it twice, byte-identical except for the report line and for
 * whether the head is re-fetched, so it is one function here with those two
 * differences as parameters: `recheck` is the 2066 site, and the 409 site does
 * NOT re-fetch.
 *
 * Always ends the PR's turn — success, failure and give-up all `continue` — so
 * it returns nothing and the caller counts the outcomes.
 *
 * THE `already` PARAMETER IS GONE, AND THAT IS THE FIX. It used to gate the
 * agent on `!already`, where `already` is `alreadyFixed(...)` — "a fix was
 * recorded at this head". That is a statement about the AI-FIX phase, not about
 * a conflict, and conflating the two deadlocked the queue:
 *
 *   - `runAiFix` returns `ok: true` for a CLEAN TREE (it ran, found nothing,
 *     pushed nothing). The resolver read `ok` as "conflict resolved" and called
 *     `markFixed` — pinning the head it started from, which no no-op run can
 *     ever move.
 *   - On the next tick `already` was therefore TRUE at a SHA that could never
 *     change, so `!already` was false, the agent was never offered, and the
 *     resolver printed "already attempted at this SHA" about a run that had
 *     attempted nothing. Forever.
 *
 * Measured on MythEclipse/BotWa#29 and #27 (2026-11-16), both carrying
 * `fix_commits: 0` in the state file at their live head.
 *
 * The gate is now `conflictRunCount < CONFLICT_ATTEMPT_CEILING`, which counts
 * the thing it claims to count: no-push conflict runs at this SHA. A head that
 * MOVES resets it, because a moved head is new work.
 */
export async function resolveConflict(
	deps: WorkerDeps,
	c: Ctx,
	onFixed: string,
	recheck: boolean,
): Promise<void> {
	// The only way to reach the end of this function is `AI_FIX_ENABLED === false`,
	// because every other arm returns. It is deliberately NOT worded as "already
	// attempted": nothing was attempted, and that false claim is what made the
	// BotWa#29/#27 report unreadable for days.
	const giveUp =
		"   ⏭️  Conflict resolution is disabled (AI_FIX_ENABLED=false) — leaving this to a human"

	// ── DEPENDABOT FIRST: ask Dependabot to rebase, do NOT spend the agent ───
	//
	// A conflicted dependency bump is not an agent problem. The agent edits source
	// files and cannot regenerate a lockfile or a pin graph, so it makes no push,
	// and `resolveConflict`'s failure arm then writes
	// `Unresolvable merge conflict (Hermes Agent made no push)` as a `skip_reason`
	// — enforced "until head SHA changes", which no failed run ever does. The PR
	// was pinned permanently; ML-Tapi#4/#5 sat on exactly that line.
	//
	// `@dependabot rebase` is Dependabot's own documented remedy: it re-creates
	// the bump on the current base and regenerates the lockfile with the resolver
	// that understands the ecosystem. It costs no tokens and it MOVES THE HEAD,
	// which releases the pin (and every other head-keyed record) by itself.
	//
	// Once per head PER RUNG: `rebase_requested_sha` + `rebase_step` record how far
	// the ladder got, so a five-minute tick cannot repeat a rung while Dependabot
	// works — and the next tick at the same head ESCALATES instead of repeating.
	// That distinction is the whole point: `@dependabot rebase` is a no-op on a
	// branch that is not behind (it answers "already up-to-date, request a
	// recreate") and impossible when the `dependabot.yml` entry that created the PR
	// is gone (it answers "close the PR so Dependabot can create a new one"). Both
	// are real answers measured on the fleet the hour this shipped; recording
	// "requested, waiting" without escalating would stall them forever.
	//
	// THE IDENTITY IS PART OF THE ANSWER. Dependabot only obeys a slash command
	// from an identity with push access, and the App installation is not one — the
	// first live attempt got, in public on ML-Tapi#4, "Sorry, only users with push
	// access can use that command." So the PAT is preferred, and a 2xx from the App
	// is reported as a request that may not be obeyed rather than as success.
	const fixEntry = c.fixState[c.repo]?.[String(c.prNum)]
	const editedByAgent = fixEntry?.sha === c.headSha && Number(fixEntry?.fix_commits ?? 0) > 0
	const conflictRuns = conflictRunCount(c.fixState, c.repo, c.prNum, c.headSha)
	const budgetRuns = budgetRunCount(c.fixState, c.repo, c.prNum, c.headSha)

	if (
		c.author === "dependabot[bot]" &&
		!(
			editedByAgent &&
			AI_FIX_ENABLED &&
			!c.isForkPr &&
			conflictRuns < CONFLICT_ATTEMPT_CEILING &&
			budgetRuns < AI_FIX_BUDGET_CEILING
		)
	) {
		const reached = rebaseStepAt(c.fixState, c.repo, c.prNum, c.headSha)
		if (reached && reached !== "close") {
			const requestedAt = rebaseRequestedAt(c.fixState, c.repo, c.prNum, c.headSha)
			if (requestedAt !== undefined) {
				const elapsed = deps.now() - requestedAt
				if (elapsed >= 0 && elapsed < REBASE_WAIT_SECONDS) {
					const minsLeft = Math.max(1, Math.ceil((REBASE_WAIT_SECONDS - elapsed) / 60))
					deps.report.push(
						`   ⏳ Waiting for Dependabot to finish \`${REBASE_COMMENTS[reached as RebaseStep]}\` (~${minsLeft}m before escalating)`,
					)
					return
				}
			}
		}
		const nextIdx = reached
			? REBASE_LADDER.indexOf(reached as RebaseStep) + 1
			: editedByAgent
				? REBASE_LADDER.indexOf("recreate")
				: 0
		if (nextIdx >= REBASE_LADDER.length) {
			deps.report.push("   ⏭️  Dependabot recovery exhausted at this commit — manual review needed")
			return
		}
		const step = REBASE_LADDER[nextIdx]
		if (deps.dry) {
			deps.report.push(
				step === "close"
					? "   🧪 dry run: would close this unrebasable bump so Dependabot can re-open it"
					: `   🧪 dry run: would comment \`${REBASE_COMMENTS[step]}\``,
			)
			return
		}
		const rebaseDeps = { fetchGhToken: deps.fetchGhToken }
		if (step === "close") {
			// REACHED DETERMINISTICALLY, not by reading Dependabot's prose. Both
			// `@dependabot rebase` and `@dependabot recreate` were already issued for
			// this exact SHA on two earlier ticks and the head has not moved, so
			// Dependabot cannot fix this branch. Closing loses nothing: the bump is
			// regenerated by the next Dependabot run from the current config, and it
			// is strictly better than an open PR no tool can merge.
			//
			// A prose gate here ("only close if the reply says close") was the first
			// cut and it degraded the whole ladder to "leaving this bump for a
			// human" — after a recreate the last reply is an unrelated
			// acknowledgement, so the gate never opened. That is the non-automatic
			// outcome this module exists to remove.
			deps.report.push(
				"   🧹 Rebase and recreate both failed to move this branch — closing so Dependabot can re-open it...",
			)
			const { status } = await closeUnrebasableBump(rebaseDeps, deps.api, c.token, c.repo, c.prNum)
			if (status >= 200 && status < 300) {
				markRebaseStep(c.fixState, c.repo, c.prNum, c.headSha, step, undefined, deps.now())
				persist(deps, c.fixState)
				deps.report.push("   ✅ Closed — Dependabot will open a fresh bump from the current config")
				return
			}
			deps.report.push(`   ⚠️  Could not close the bump (HTTP ${status})`)
			const failures = bumpRebaseFailure(c.fixState, c.repo, c.prNum, c.headSha, step)
			await noteFailure(deps, c, `dependabot close failed (HTTP ${status})`)
			if (failures >= REBASE_MAX_FAILURES) {
				// SPENT RUNG. A refusal that repeats at the same head will not clear
				// on the next tick, so mark the rung reached with a timestamp already
				// past the wait: the next tick reports the ladder exhausted (manual
				// review) instead of re-sending a request that keeps failing.
				markRebaseStep(
					c.fixState,
					c.repo,
					c.prNum,
					c.headSha,
					step,
					undefined,
					deps.now() - REBASE_WAIT_SECONDS,
				)
				persist(deps, c.fixState)
				deps.report.push(`   ⏭️  Close refused ${failures}× at this SHA — manual review needed`)
			}
			return
		}
		deps.report.push(
			step === "rebase"
				? "   🔧 Conflicted dependency bump — asking Dependabot to rebase..."
				: "   🔧 Rebase was a no-op — asking Dependabot to recreate the branch...",
		)
		const { status, via } = await requestDependabotRebase(
			rebaseDeps,
			deps.api,
			c.token,
			c.repo,
			c.prNum,
			step,
		)
		if (status >= 200 && status < 300) {
			markRebaseStep(c.fixState, c.repo, c.prNum, c.headSha, step, undefined, deps.now())
			persist(deps, c.fixState)
			deps.report.push(
				via === "pat"
					? step === "rebase"
						? "   ⏳ Rebase requested — Dependabot will re-create the bump on the current base"
						: "   ⏳ Recreate requested — Dependabot will rebuild the branch from scratch"
					: "   ⏳ Comment posted as the App — Dependabot may refuse it (no push access)",
			)
			return
		}
		// A failed comment must not silently fall through to the agent: that is
		// the expensive path this branch exists to avoid, and a refusal here is
		// reported so the operator can see the request never landed.
		deps.report.push(`   ⚠️  Could not comment the rebase request (HTTP ${status})`)
		const failures = bumpRebaseFailure(c.fixState, c.repo, c.prNum, c.headSha, step)
		await noteFailure(deps, c, `dependabot rebase request failed (HTTP ${status})`)
		if (failures >= REBASE_MAX_FAILURES) {
			// SPENT RUNG. Same rule as the close arm: after this many refusals the
			// ladder advances instead of re-asking a rung that keeps failing. The
			// timestamp sits one full wait in the past so the next tick escalates
			// immediately rather than announcing a wait on a request never sent.
			markRebaseStep(
				c.fixState,
				c.repo,
				c.prNum,
				c.headSha,
				step,
				undefined,
				deps.now() - REBASE_WAIT_SECONDS,
			)
			persist(deps, c.fixState)
			deps.report.push(
				step === "rebase"
					? `   ⏭️  Rebase request refused ${failures}× at this SHA — escalating to recreate next tick`
					: `   ⏭️  Recreate request refused ${failures}× at this SHA — escalating to close next tick`,
			)
		}
		return
	}

	// THE CEILING, READ BEFORE THE AGENT IS OFFERED. `conflictRunCount` counts
	// no-push conflict runs at THIS head, which is the only quantity that says
	// whether re-asking is new information. It is deliberately not `alreadyFixed`:
	// that records the AI-FIX phase, and a clean-tree no-op there says nothing
	// about whether the branch still conflicts. See the doc comment above.
	if (conflictRuns >= CONFLICT_ATTEMPT_CEILING) {
		// NOT a `skip_reason`. A pin is enforced "until head SHA changes", and the
		// whole point of this arm is that a deterministic conflict may need a
		// human — while a base-branch fix or a maintainer push must still release
		// it. So the PR stays open, stays counted, and stays mergeable the moment
		// the conflict clears by any other means.
		deps.report.push(
			`   ⏭️  Conflict unresolved after ${conflictRuns} agent run(s) at this SHA — needs a human`,
		)
		return
	}

	if (AI_FIX_ENABLED) {
		if (c.isForkPr) {
			deps.report.push("   ⏭️  Fork PR — skipping agent conflict resolution")
			return
		}
		if (budgetRuns >= AI_FIX_BUDGET_CEILING) {
			deps.report.push(
				`   ⏭️  Conflict repair budget spent ${budgetRuns}× at this SHA — needs a human`,
			)
			return
		}
		if (deps.dry) {
			deps.report.push("   🧪 dry run: would ask the agent to resolve the merge conflict")
			return
		}
		const [valid] = await checkPrStillValid(deps.api, c.token, c.repo, c.prNum, c.headSha)
		if (valid) {
			deps.report.push("   🤖 Asking Hermes Agent to resolve merge conflicts…")
			killOrphanedAgent(deps.procs, c.repo, c.prNum)
			const { ok, summary, tipSha, commits } = await runAiFix(
				subDeps(deps),
				c.repo,
				c.prNum,
				c.title,
				c.headSha,
				c.headRef,
				c.baseRef,
				c.token,
			)
			// A CONFLICT IS ONLY RESOLVED BY A PUSH. `ok` alone is not enough:
			// `runAiFix` returns `ok: true` for a clean tree — the agent ran and
			// changed nothing — which for a quality pass is a fine answer and for
			// a conflict is no answer at all. Treating it as success is what
			// pinned BotWa#29 and #27 at a head no no-op run could move.
			if (ok && commits > 0) {
				deps.report.push(`   ✨ Conflict resolved: ${summary}`)
				// The pushed tip, not the pre-push head — the same rule as
				// `stepAiFix`, and for the same reason: a record naming the head the
				// agent started from is invalidated by the resolve's own push, and
				// the next tick then offers the agent the branch all over again.
				// `commits` IS PART OF THE RECORD, and leaving it out was a hole in
				// the merge gate. `checkHeadCi` demands a real suite run only when
				// the recorded fix pushed something (`fix_commits > 0`); a conflict
				// resolve that pushed a commit recorded 0 by default, so the gate
				// treated the head as untested-but-trustworthy and could merge it on
				// a third-party app's green check alone — the `[skip ci]` trap this
				// whole mechanism exists to close, reachable through the resolver.
				const prevConflictRuns =
					c.fixState[c.repo]?.[String(c.prNum)]?.conflict_sha === c.headSha
						? Number(c.fixState[c.repo]?.[String(c.prNum)]?.conflict_runs ?? 0)
						: 0
				markFixed(c.fixState, c.repo, c.prNum, tipSha || c.headSha, commits)
				persist(deps, c.fixState)
				c.out.fixed = true
				if (recheck) {
					const fresh = await refetchHead(deps, c)
					const sha = movedSha(fresh, c.headSha)
					if (sha) deps.report.push(onFixed)
					if (fresh?.mergeable === false) {
						deps.report.push(
							"   ⚠️  Branch still conflicts after the push — the next tick re-examines it",
						)
						c.fixState[c.repo] ??= {}
						c.fixState[c.repo][String(c.prNum)] ??= {}
						const entry = c.fixState[c.repo][String(c.prNum)]
						entry.conflict_sha = sha ?? c.headSha
						entry.conflict_runs = prevConflictRuns + 1
						persist(deps, c.fixState)
					}
				} else {
					deps.report.push(onFixed)
				}
				return
			}
			if (ok) {
				// Ran, pushed nothing. Counted against the ceiling rather than
				// claimed as a fix, so the next tick either asks again (budget
				// remains) or escalates to a human (budget spent).
				const runs = bumpConflictRun(c.fixState, c.repo, c.prNum, c.headSha)
				persist(deps, c.fixState)
				deps.report.push(`   ⏭️  No conflict repair was pushed: ${summary}`)
				const left = CONFLICT_ATTEMPT_CEILING - runs
				deps.report.push(
					left > 0
						? `   🔁 Conflict still unresolved (${runs}/${CONFLICT_ATTEMPT_CEILING} at this SHA — retrying next tick)`
						: `   ⏭️  Conflict still unresolved after ${runs} run(s) — needs a human, not another identical run`,
				)
				return
			}
			deps.report.push(`   ⚠️  Conflict repair failed: ${summary}`)
			// Same transient/permanent split as `stepAiFix`, and for the same reason:
			// a gateway 4xx/5xx here would otherwise be recorded in `skip_reason` and
			// enforced "until head SHA changes", which no conflict-resolution run will
			// ever move. A budget exhaustion is the same shape but counted separately,
			// so an expensive timeout cannot repeat without limit.
			if (isBudgetExhaustion(summary)) {
				const runs = bumpBudgetRun(c.fixState, c.repo, c.prNum, c.headSha)
				persist(deps, c.fixState)
				deps.report.push(
					runs < AI_FIX_BUDGET_CEILING
						? `   🔁 Agent exhausted its budget (${runs}/${AI_FIX_BUDGET_CEILING} at this SHA — retrying next tick)`
						: `   ⏭️  Conflict repair budget spent (${runs}/${AI_FIX_BUDGET_CEILING}) — needs a human`,
				)
				return
			}
			if (isTransientInfra(summary)) {
				const attempts = bumpAttempt(c.fixState, c.repo, c.prNum, c.headSha)
				persist(deps, c.fixState)
				deps.report.push(
					`   🔁 Transient infra failure — will retry next tick (attempt ${attempts})`,
				)
				return
			}
			const why = isInfra(summary) ? stripInfra(summary) : UNRESOLVABLE_CONFLICT
			markSkip(c.fixState, c.repo, c.prNum, c.headSha, why)
			persist(deps, c.fixState)
			await reportSkipNotice(deps, c, why)
			return
		}
		// The PR moved (or was closed) between the scan and this point, so the
		// head this decision was made against no longer exists. Say that rather
		// than claiming an attempt that never ran — the next tick starts from the
		// real head and asks the agent there.
		deps.report.push("   ⏭️  PR changed before conflict repair — checking again next tick")
		return
	}
	deps.report.push(giveUp)
}

// ── STEP C/D — safety + CI gate (2031-2064) ─────────────────────────────────

/** True when the PR stops here. */
export async function stepSafetyAndCi(deps: WorkerDeps, c: Ctx, review: string): Promise<boolean> {
	const safety = analyzeReviewSafety(review)
	for (const reason of safety.reasons) deps.report.push(`   ${reason}`)
	if (!safety.safe) {
		deps.report.push(`   🔴 Merge blocked by review (score: ${safety.score}/10)`)
		// Counted, because this arm used to be invisible: a block is not an
		// `[INFRA]` failure, so nothing was written and the identical block
		// recurred every five minutes indefinitely. Now it escalates.
		await noteFailure(deps, c, `safety gate blocked the review (score ${safety.score}/10)`)
		c.out.skipped = true
		return true
	}
	deps.report.push(`   ✅ Review passed (score: ${safety.score}/10)`)
	c.score = safety.score

	const ci = await headCiCached(deps, c)
	deps.report.push(`   🧪 CI: ${ci.msg}`)
	// An unreadable gate is not a green one, and it must stop BEFORE the stale
	// branch below — otherwise "we do not know" gets answered with a close.
	if (ci.unknown) {
		deps.report.push("   ⏳ Cannot verify CI — merge paused until the next tick")
		// NOT counted. An unknown gate is transient by definition — GitHub 5xx,
		// a rate limit, a runner registering — and the whole point of this arm
		// is to wait it out. Counting it would pin a PR for a GitHub outage.
		c.out.skipped = true
		return true
	}
	// PENDING IS NOT FAILED, and it must stop BEFORE the stale-close arm below.
	//
	// `checkCiPassed` answers `ok: false` both for a suite that failed and for
	// one that has not finished, so this gate used to read a running suite as a
	// red one. On a PR older than `STALE_CI_CLOSE_DAYS` that meant the worker
	// CLOSED it with "⛔ Auto-closed … stale failing CI" while its checks were
	// still queued — measured: `CI pending: test` then
	// `⛔ CI failing for 319.0d — closing stale PR` in the same tick.
	//
	// A pending run carries no verdict at all, so there is nothing to close on.
	// Not counted, for the same reason as `unknown`: waiting is the whole
	// remedy, and a tally would only pin the SHA.
	if (ci.pending) {
		deps.report.push(
			`   ⏳ ${ci.msg} — still running; waiting for the verdict, not closing on pending checks`,
		)
		c.out.skipped = true
		return true
	}
	if (ci.ok) return false

	// STALE-RED-CI DISPOSITION. MythEclipse's policy, 2026-10-16, and it INVERTS
	// what this arm used to do.
	//
	// ONLY A FAILED SUITE REACHES HERE. `unknown` and `pending` both returned
	// above, so the close below is always a verdict on evidence — not on a
	// suite that has not spoken yet.
	//
	// A HUMAN PR that is broken, low-quality or harmful is DISPOSABLE: close it. A
	// DEPENDABOT bump must never be closed automatically — closing one is a silent
	// loss. The update vanishes with no trace, and nothing notices for two weeks,
	// until a later `pnpm audit` or the next Dependabot run trips over the gap. Those
	// get the AI fix instead, even at the cost of a long agent run: a breaking change
	// is still worth attempting, and a human is there to reject a bad result.
	//
	// So the previous wiring — `closeStaleCiPr` fired ONLY for dependabot, and a
	// human PR was only ever counted — had both cases exactly backwards.
	//
	// Both paths stay bounded, by different mechanisms:
	//   - human: a terminal close once the PR is older than the threshold, so a red
	//     CI stops being an infinite wait;
	//   - dependabot: unbounded counting with the agent offered again, because
	//     closing it is the one outcome that is worse than a slow queue.
	//
	// THE AGE GUARD IS THE SAFETY OF AUTO-CLOSING. A PR mid-review must not vanish
	// because CI is briefly red, so nothing is closed before the threshold.
	const staleAge = ageDays(c.createdAt, deps.now())
	const isDependabot = c.author === "dependabot[bot]"
	if (staleAge > STALE_CI_CLOSE_DAYS) {
		if (isDependabot) {
			// Reported, not closed. The worker is choosing the slow, recoverable
			// outcome over the silent one.
			deps.report.push(
				`   ⏳ Dependency PR is ${staleAge.toFixed(1)}d old with failing CI — keeping it open for repair`,
			)
		} else {
			deps.report.push(`   ⛔ PR is ${staleAge.toFixed(1)}d old with failing CI — closing stale PR`)
			if (deps.dry) {
				deps.report.push(`   🧪 dry run: would close #${c.prNum} (stale failing CI)`)
				c.out.skipped = true
				return true
			}
			const { status } = await closeStaleCiPr(deps.api, c.token, c.repo, c.prNum, c.title, ci.msg)
			if (status === 200) {
				deps.report.push(`   ✅ Closed #${c.prNum} (stale failing CI)`)
				c.out.skipped = true
				return true
			}
			deps.report.push(`   ⚠️  Could not close PR (HTTP ${status})`)
		}
	}
	deps.report.push("   ⏳ Waiting for CI to pass")
	// COUNTED FOR EVERY AUTHOR. This used to be dependabot-only, on the reasoning
	// that a human PR's red CI is fixed by the author pushing — true, and the head
	// SHA moving is the signal to retry. But leaving the counter unwritten made the
	// arm INVISIBLE: a human PR whose CI never recovers printed
	// `⏳ Waiting for green CI` on every tick forever with no state, no tally, and
	// nothing to grep for. That is the same "no rules" gap the `attempts` field's
	// doc comment records for GMW#109, left untouched for the author the worker is
	// least likely to be watching.
	//
	// Counting costs nothing here. It is a diagnostic with no ceiling and nothing
	// reads it to decide whether to give up — so a mid-push author is unaffected,
	// and a genuinely stuck PR becomes answerable ("attempt 40") instead of merely
	// slow.
	//
	// Still NOT a skip. See `isTransientInfra`: a `skip_reason` is enforced "until
	// head SHA changes", and for red CI the fix IS a head move, so a pin would be
	// the permanent stall fixed on 2026-10-15.
	await noteFailure(deps, c, `CI still red: ${ci.msg}`)
	c.out.skipped = true
	return true
}

// ── STEP E — approve + merge (2110-2170) ────────────────────────────────────

/**
 * The cause of a RETRYABLE merge failure — GitHub's own 5xx, or no answer at
 * all (`0`) — or `null` when the answer is a refusal the next tick cannot fix.
 */
const transientMergeCause = (status: number): string | null => {
	if (status === 0) return "no response from GitHub"
	return status >= 500 ? `GitHub HTTP ${status}` : null
}

/**
 * Re-read mergeability IMMEDIATELY before publishing an approval.
 *
 * WHY THIS GATE EXISTS. `stepMerge` used to approve first and merge second, and
 * `mergeable` had been read ONCE — during the queue scan, seconds earlier. GitHub
 * computes mergeability asynchronously and returns `null` while it does, so the
 * scan-time value is frequently stale or unknown. Two PRs were approved and then
 * refused on 2026-10-15 (hub#46, pr-agent-server#5) and the report blamed branch
 * protection, which neither repo had.
 *
 * An approval is the expensive half of this step: it is a PUBLIC, ATTRIBUTED
 * review on the PR that survives the failed merge. Merging is idempotent and
 * cheap to retry; endorsing a PR that cannot merge is not, and no later fix to a
 * message undoes it. So the check runs before the irreversible action, not after.
 *
 * `null` is the case that matters most. It means "GitHub is still computing",
 * NOT "no conflicts" — the pipeline's own `c.mergeable === false` test already
 * treats null as non-conflicting for Python parity, but that is safe for
 * deciding whether to ATTEMPT a merge and unsafe for deciding whether to
 * PUBLISH an endorsement. Unknown is reported as unknown and left for a later
 * tick.
 *
 * @returns a line to report and stop on, or `null` to proceed to approve+merge.
 */
async function mergeableGate(deps: WorkerDeps, c: Ctx): Promise<boolean> {
	const fresh = await refetchHead(deps, c)
	if (fresh?.state !== "open" || fresh.merged || fresh.draft || fresh.head?.sha !== c.headSha) {
		deps.report.push("   ⏳ PR changed or is no longer ready — approval paused until the next tick")
		return true
	}
	const pr = fresh as { mergeable?: unknown; mergeable_state?: unknown } | null
	const state = strOf(pr?.mergeable_state)

	// `false` is a definitive conflict answer, so it goes straight to the
	// conflict resolver — the same treatment the scan-time check gives it.
	if (pr?.mergeable === false) {
		deps.report.push(
			`   🔴 Merge conflicts${state ? ` (mergeable_state: ${state})` : ""} — resolving before approving`,
		)
		await resolveConflict(
			deps,
			c,
			"   🔄 Branch updated to a new commit (conflict fix pushed)",
			true,
		)
		return true
	}

	// `null` means GitHub has not finished computing. Approving on an unknown is
	// the failure this whole gate exists to prevent, so the tick ends here and
	// the next one — seconds later — gets a real answer.
	if (pr?.mergeable === null || pr?.mergeable === undefined) {
		deps.report.push("   ⏳ GitHub is checking mergeability — approval paused until the next tick")
		await noteFailure(deps, c, "mergeability unknown (GitHub still computing)")
		return true
	}

	return false
}

/** True when the PR merged. */
export async function stepMerge(deps: WorkerDeps, c: Ctx): Promise<boolean> {
	const url = `https://github.com/${c.repo}/pull/${c.prNum}`

	// BEFORE the approval, not after the merge attempt: an approval is a public,
	// attributed review that outlives a failed merge, so the irreversible action
	// is the one that must be gated.
	if (await mergeableGate(deps, c)) {
		c.out.skipped = true
		return false
	}

	deps.report.push("   👍 Submitting approval…")
	if (deps.dry) {
		deps.report.push(`   🧪 dry run: would approve and merge #${c.prNum}`)
		return false
	}
	const approveStatus = await approvePr(deps.api, c.token, c.repo, c.prNum, c.headSha)
	deps.report.push(
		approveStatus === 200 || approveStatus === 201
			? "   ✅ Approval submitted"
			: `   ⚠️  Approval failed (HTTP ${approveStatus})`,
	)

	deps.report.push("   🔀 Merging PR…")
	const { status, data } = await mergePr(
		{ fetchGhToken: deps.fetchGhToken },
		deps.api,
		c.token,
		c.repo,
		c.prNum,
		c.headSha,
	)
	if (status === 200) {
		deps.report.push(`   ✅ PR merged — commit: ${data?.sha ?? "?"}`)
		await deps.notify(c.repo, c.prNum, "done", `PR merged (${c.title})`, c.score, url)
		return true
	}
	if (status === 405) {
		// A 405 does NOT mean branch protection. GitHub returns it for two
		// genuinely different reasons, and this report used to assert the wrong
		// one unconditionally: `mergeable_state: "dirty"` (real conflicts) and an
		// unsatisfied required-check rule. On 2026-10-15 hub#46 and
		// pr-agent-server#5 were both reported "⚠️  Branch protection blocks
		// merge" while BOTH repos had no protection and no rulesets at all —
		// `GET /branches/main/protection` was 404. The real cause was a stale
		// conflict, and the message pointed a human at the one thing that was
		// not wrong.
		//
		// `mergeable_state` is readable BEFORE merging and is the field that
		// actually separates the cases: `dirty` = conflicts, `blocked` = policy
		// (required reviews / required checks), `behind` = base moved,
		// `unstable` = a non-required check is failing.
		//
		// So read it back and report what it says. `mergeable_state` is `null`
		// while GitHub computes, which is why the unknown case is named instead
		// of guessed.
		const fresh = await refetchHead(deps, c)
		// `refetchHead` returns `any | null`, narrowed by an inline shape rather
		// than an `asObject` helper this module does not have.
		const ms = strOf((fresh as { mergeable_state?: unknown } | null)?.mergeable_state)
		deps.report.push(
			ms === "dirty"
				? "   ⚠️  Merge refused — merge CONFLICTS (mergeable_state: dirty)"
				: ms === "blocked"
					? "   ⚠️  Branch protection blocks merge (mergeable_state: blocked)"
					: ms === "unstable"
						? "   ⚠️  Merge refused — a check is failing (mergeable_state: unstable)"
						: ms === "behind"
							? "   ⚠️  Merge refused — base branch moved (mergeable_state: behind)"
							: `   ⚠️  Merge refused HTTP 405 (mergeable_state: ${ms || "unknown"})`,
		)
		// Counted: a 405 is a standing refusal that no retry can clear on its
		// own, so without a tally this line repeats forever. A repo-side rule
		// change does NOT move the head SHA — which is exactly why this needed
		// counting and not just "retry until the head moves".
		await noteFailure(deps, c, `merge refused HTTP 405 (${ms || "mergeable_state unknown"})`)
		return false
	}
	if (status === 409) {
		const fresh = await refetchHead(deps, c)
		const freshSha = strOf((fresh as { head?: { sha?: unknown } } | null)?.head?.sha)
		if (freshSha && freshSha !== c.headSha) {
			deps.report.push("   🔄 Head moved during merge — retrying next tick")
			return false
		}
		// GitHub said mergeable and then refused — a stale `mergeable` read. Same
		// one-attempt resolve as the 2066 gate, and equally not retried.
		deps.report.push("   ⚠️  Merge conflict")
		await resolveConflict(deps, c, "   🔄 Will re-merge next tick after CI settles", false)
		return false
	}
	// An outage is not a refusal: the next tick retries it, so calling this a
	// failed review — what GitHub's 2026-10-07 incident produced four times over —
	// would tell the operator that work was rejected when nothing was decided.
	const cause = transientMergeCause(status)
	if (cause) {
		deps.report.push(`   ⚠️  Merge deferred: ${cause} — will retry next tick`)
		await deps.notify(
			c.repo,
			c.prNum,
			"retry",
			`Merge deferred: ${cause} (transient) — will retry next tick`,
			c.score,
			url,
		)
		return false
	}
	if (status === 404) {
		// A 404 is NOT a refusal and NOT an outage — it means the repo or the PR
		// no longer exists. Observed on asepharyana/discord-forum-bridge#1 after
		// that repository was deleted: the head SHA can never move, so
		// `noteFailure` counted the same 404 up to attempt 57 while the report
		// said a merge "failed" every five minutes, and each tick sent a
		// `failed` notification for a PR that existed nowhere.
		//
		// Retrying is pointless here, but so is closing the PR: there is nothing
		// left to close. The only honest action is to stop tracking it, which is
		// what `markSkip` does — the disposition is recorded at this head so the
		// PR is never read again, and the reason survives so a human can see why
		// it vanished from the queue.
		deps.report.push("   ⚠️  Merge: HTTP 404 — repo or PR no longer exists")
		markSkip(
			c.fixState,
			c.repo,
			c.prNum,
			c.headSha,
			`gone: merge returned 404 (${data?.message ?? "Not Found"})`,
		)
		persist(deps, c.fixState)
		deps.report.push("   ⏭️  Tracking stopped — repo or PR is gone; no further merge attempts")
		return false
	}
	deps.report.push(`   ⚠️  Merge failed (HTTP ${status})`)
	// Counted. A 4xx that is not 404/405/409 is a standing refusal — a bad merge
	// method, a missing permission, a draft PR — and none of those clear by
	// trying again. The head SHA cannot move for any of them, so this arm would
	// report the same HTTP status on every tick forever.
	await noteFailure(deps, c, `merge refused with HTTP ${status}`)
	await deps.notify(
		c.repo,
		c.prNum,
		"failed",
		`Merge failed HTTP ${status}: ${data?.message ?? ""}`,
		c.score,
		url,
	)
	return false
}
