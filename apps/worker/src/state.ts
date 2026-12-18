/**
 * Fix-state / sync-state JSON — port of `scripts/pr-queue-worker.py`
 * lines 236-298 (fix state) and 1006-1022 (sync state).
 *
 * CUT-OVER CONTRACT (Task 17): these files survive the Python→TS switch, so the
 * on-disk format must stay parseable by the Python reader. Two files, two
 * different serializers — deliberately NOT unified:
 *   - fix state  → `JSON.stringify(state)`, compact, no indent (Python line 249)
 *   - sync state → `JSON.stringify(state, null, 1)`, indent=1 (Python line 1020)
 * Repo keys are full `owner/repo` names; PR keys are STRINGIFIED numbers.
 *
 * Note: JSON.parse/JSON.stringify omit the `": "` separator spaces Python's
 * `json.dumps` emits, so the fix-state bytes are not identical — they are
 * PARSE-equivalent, which is what the Python reader needs. The sync state
 * (indent=1) matches the live file byte-for-byte.
 *
 * SAVE SEMANTICS: the Python mutators (`mark_fixed`, `mark_skip`,
 * `mark_skip_notified`) persist as a side effect, so a caller that forgets to
 * save re-fixes the same PR every tick. Here each mutator takes an OPTIONAL
 * `file`: pass it and the write happens for you (Python parity); omit it and
 * the mutation stays in memory (which is what the unit tests do, so they
 * never touch the production state path). Prefer passing the file.
 */
import { readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"

/** Python `FIX_STATE_FILE` (line 66) — the canonical path for `saveFixState`. */
export const FIX_STATE_FILE = "/tmp/pr-queue-fix-state.json"
/** Python `SYNC_STATE_FILE` (line 985). */
export const SYNC_STATE_FILE = "/tmp/pr-queue-sync-state.json"

/** Per-PR record. `skip_reason` is absent (not null) when there is no skip. */
export interface PrEntry {
	repair_sha?: string
	repair_runs?: number
	/** Unix seconds: allow another bounded repair batch after this time. */
	repair_after?: number
	sha?: string
	skip_reason?: string
	notified?: boolean
	/**
	 * Consecutive failed attempts at `sha`, cleared by `markFixed`/`markSkip`.
	 *
	 * THE ATTEMPT TALLY. `skip_reason` only ever got set for `[INFRA]` failures
	 * (CLI missing, timeout, gateway down). An ORDINARY failure recorded nothing
	 * at all, so the next tick saw a PR with no state, concluded it was untried,
	 * and paid for the identical work again. GMW#109 sat that way for days:
	 * `🔴 SAFETY BLOCKED (score: 0/10)` every five minutes, and neither the block
	 * nor the "agent ran but no commit" line below it left a single byte behind.
	 *
	 * It is a DIAGNOSTIC, NOT A DEADLINE. An earlier version capped it with
	 * `MAX_ATTEMPTS` and pinned the PR past the cap, which was wrong — a PR that
	 * cannot be fixed must keep being retried, not be written off, and pinning it
	 * is a permanent stall rather than an escalation. Nothing reads this to
	 * decide whether to give up; it exists so the report can say "attempt 47" and
	 * so a human can see at a glance that a PR is stuck rather than merely slow.
	 *
	 * Counted from scratch whenever the head SHA moves, because a new head is
	 * new work and must not inherit the previous head's tally.
	 */
	attempts?: number
	/**
	 * The head the `attempts` tally belongs to. SEPARATE from `sha` on purpose:
	 * `sha` is what `alreadyFixed` reads as "fixed here", so keying the tally off
	 * it made a recorded failure indistinguishable from a recorded success and
	 * suppressed every retry. See `bumpAttempt`.
	 */
	attempt_sha?: string
	/**
	 * How many commits the recorded fix actually produced. 0 means "the agent
	 * ran and found nothing to improve", which is what `shouldRetryAiFix` keys on
	 * to tell that apart from "the agent's fix landed and still did not help".
	 */
	fix_commits?: number
	/**
	 * Agent runs at `budget_sha` that ENDED BY RUNNING OUT OF THEIR OWN BUDGET —
	 * `--max-turns` reached, or `AI_FIX_TIMEOUT` elapsed. Distinct from
	 * `attempts`, and the distinction is the whole point:
	 *
	 *   - `attempts` counts FAILURES of every kind and has no ceiling (see its
	 *     doc comment): a PR that cannot be fixed keeps being retried.
	 *   - this counts a specific, expensive EVENT — a run that burned its full
	 *     turn/time allowance without reaching a verdict. Each one costs up to
	 *     `AI_FIX_TIMEOUT` (1800s) of a paid model.
	 *
	 * WHY IT NEEDS ITS OWN CEILING. A timeout is not evidence that retrying is
	 * wrong (the model may just have been slow), so it must not be pinned — but
	 * it is also not free, and unbounded it becomes "1800s every five minutes,
	 * forever" on a PR whose blocker no agent can reach. Measured on
	 * hub#61 + pr-agent-server#27, both a `@moonrepo/cli@2.6.3` bump whose
	 * platform binaries were never published: there is no code change that makes
	 * those CI runs green, so every run was guaranteed to exhaust its budget.
	 *
	 * Past `AI_FIX_BUDGET_CEILING` the agent simply stops being offered at this
	 * head and the PR falls through to the ordinary CI gate — NOT a `skip_reason`,
	 * so the report stays truthful ("we spent the budget, it did not help") and a
	 * head that moves still releases everything.
	 */
	budget_runs?: number
	/** The head the `budget_runs` tally belongs to — separate from `sha` for the
	 *  same reason as `attempt_sha`. */
	budget_sha?: string
	/**
	 * The reason this bump was judged UNSHIPPABLE (see `pr/bump-guard.ts`), and
	 * the head it was judged at.
	 *
	 * Cached for cost, not for correctness: deciding it costs a registry read per
	 * platform binary the package declares (up to eight for `@moonrepo/cli`), and
	 * a five-minute tick would repeat that sweep forever on a PR nobody is going
	 * to fix. Keyed on `bad_bump_sha` so a new head re-opens the question — a
	 * force-push that moves the bump to a published version must be re-examined.
	 */
	bad_bump?: string
	bad_bump_sha?: string
	/**
	 * The head at which the Dependabot rebase ladder was last advanced, plus the
	 * rung it reached.
	 *
	 * WHY THE SHA. A successful rebase MOVES the head, so a record keyed on the
	 * SHA releases itself and the next tick examines the PR afresh — no separate
	 * cleanup. It also stops a five-minute tick from re-posting while Dependabot
	 * works.
	 *
	 * WHY THE RUNG. `@dependabot rebase` is not always actionable: it answers
	 * "already up-to-date, request a recreate" on a branch that is not behind, and
	 * "the dependabot.yml entry was deleted, close the PR" when the ecosystem
	 * config is gone. Recording only "requested, waiting" would leave those PRs
	 * waiting forever — a permanent stall of a new shape. The rung is what lets the
	 * next tick at the SAME head escalate instead of repeating.
	 */
	rebase_requested_sha?: string
	rebase_step?: string
	rebase_requested_at?: number
	/**
	 * Consecutive FAILED requests for one rung at one head, and which rung/head
	 * they belong to.
	 *
	 * WHY. A non-2xx answer (a 403 from an App without push access, a deleted
	 * dependabot.yml lane, a GitHub outage) left `rebase_step` untouched, so the
	 * next tick re-asked the SAME rung and the ladder never advanced. A
	 * deterministic refusal therefore looped forever with no end state. Counting
	 * the failures lets the resolver treat a rung as spent after
	 * `REBASE_MAX_FAILURES` tries and escalate, so the ladder always terminates.
	 */
	rebase_fail_sha?: string
	rebase_fail_step?: string
	rebase_fail_count?: number
	/**
	 * Conflict-resolution runs at `conflict_sha` that ended WITHOUT pushing a
	 * commit — i.e. runs that resolved nothing.
	 *
	 * WHY THIS TALLY EXISTS AT ALL. The resolver's success arm used to fire on
	 * `ok` alone, and `runAiFix` returns `ok: true` for a CLEAN TREE — the agent
	 * ran, found nothing to change, and pushed nothing. That is the honest answer
	 * for a quality pass and a NON-answer for a conflict: the branch is exactly
	 * as dirty as it was. Recording it as `markFixed` pinned the head SHA, and
	 * because nothing about a no-op run moves a head, every later tick printed
	 *
	 *   ⏭️  Already fixed at this SHA — skip AI fix
	 *   🔴 Merge conflicts (mergeable_state: dirty) — resolving before approving
	 *   ⏭️  Skipping (conflict, already attempted at this SHA)
	 *
	 * forever. Measured on MythEclipse/BotWa#29 and #27 (2026-11-16): both had
	 * `fix_commits: 0` recorded at their live head, so `already` was true at a
	 * SHA that could never change, and the resolver's `!already` gate meant the
	 * agent was never asked again. The report claimed "already attempted" about a
	 * run that had in fact attempted nothing.
	 *
	 * SO THE NO-PUSH RUN IS COUNTED HERE INSTEAD OF CLAIMED AS A FIX. It has a
	 * ceiling (a run is up to `AI_FIX_TIMEOUT`) and, past the ceiling, the
	 * resolver escalates to a human rather than pinning — see
	 * `CONFLICT_ATTEMPT_CEILING`.
	 *
	 * Keyed on its own `conflict_sha`, never on `sha`, for the same reason as
	 * `attempt_sha`: `sha` is what `alreadyFixed` reads as "fixed here", so
	 * writing a tally into it is how a failure gets mistaken for a success.
	 */
	conflict_runs?: number
	/** The head the `conflict_runs` tally belongs to — separate from `sha`. */
	conflict_sha?: string
	[key: string]: unknown
}

/**
 * Record a failed attempt at `headSha` and return the running count.
 *
 * Idempotent per SHA: calling it for a different head resets to 1, because the
 * previous head's failures say nothing about this one. Only ever increments
 * when the SHA still matches, so a PR that moved does not inherit a stale
 * tally.
 *
 * NO CEILING. There is deliberately no maximum and no "give up" behaviour here
 * or anywhere that reads this number — see the `attempts` field's doc comment.
 *
 * WHY IT NO LONGER TOUCHES `entry.sha`. `bumpAttempt` used to set `sha` so the
 * tally would reset when the head moved. But `sha` is the SAME field
 * `alreadyFixed` reads as "the fix succeeded at this head", so recording a
 * failure silently marked the PR as DONE — `stepAiFix` then hit
 * `⏭️  Already fixed at this SHA` and the agent was never asked again. That is
 * the exact failure this worker exists to prevent, and it is unreachable to
 * notice from a report, because every line of it looks like success. The tally
 * is now keyed on its own `attempt_sha`, so a failed attempt stays a failed
 * attempt and only `markFixed` may claim a head.
 */
export function bumpAttempt(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): number {
	const entry = prEntry(state, repo, pr)
	const prior = entry.attempt_sha === headSha ? Number(entry.attempts ?? 0) : 0
	const next = (Number.isFinite(prior) ? prior : 0) + 1
	entry.attempt_sha = headSha
	entry.attempts = next
	return next
}

/** The attempt count for `headSha`, or 0 if this head was never tried. */
export function attemptCount(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): number {
	const entry = prEntry(state, repo, pr)
	// Keyed on `attempt_sha`, not `sha` — see `bumpAttempt`. Reading `sha` here
	// would count a SUCCESS as a tally of failures.
	if (entry.attempt_sha !== headSha) return 0
	const n = Number(entry.attempts ?? 0)
	return Number.isFinite(n) ? n : 0
}

/**
 * Record an agent run at `headSha` that exhausted its OWN budget (turn cap or
 * wall-clock timeout) and return the running count.
 *
 * Separate from `bumpAttempt` on purpose — see the `budget_runs` field. This one
 * has a ceiling and `attempts` deliberately does not.
 */
export function bumpBudgetRun(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): number {
	const entry = prEntry(state, repo, pr)
	const prior = entry.budget_sha === headSha ? Number(entry.budget_runs ?? 0) : 0
	const next = (Number.isFinite(prior) ? prior : 0) + 1
	entry.budget_sha = headSha
	entry.budget_runs = next
	return next
}

/** How many budget-exhausting runs this head has already paid for. */
export function budgetRunCount(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): number {
	const entry = prEntry(state, repo, pr)
	if (entry.budget_sha !== headSha) return 0
	const n = Number(entry.budget_runs ?? 0)
	return Number.isFinite(n) ? n : 0
}

/**
 * Record a conflict-resolution run at `headSha` that pushed NOTHING, and return
 * the running count.
 *
 * This is the counterweight to the resolver's old success arm, which treated a
 * clean-tree `ok: true` as "resolved" and called `markFixed`. See the
 * `conflict_runs` field for the live loop that produced.
 *
 * Idempotent per SHA in the same way as `bumpAttempt`: a different head resets
 * to 1, because the previous head's failures say nothing about this one.
 */
export function bumpConflictRun(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): number {
	const entry = prEntry(state, repo, pr)
	const prior = entry.conflict_sha === headSha ? Number(entry.conflict_runs ?? 0) : 0
	const next = (Number.isFinite(prior) ? prior : 0) + 1
	entry.conflict_sha = headSha
	entry.conflict_runs = next
	return next
}

/** How many no-push conflict runs this head has already paid for. */
export function conflictRunCount(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): number {
	const entry = prEntry(state, repo, pr)
	if (entry.conflict_sha !== headSha) return 0
	const n = Number(entry.conflict_runs ?? 0)
	return Number.isFinite(n) ? n : 0
}

/** The cached "unshippable bump" reason for this head, or undefined. */
export function badBumpReason(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): string | undefined {
	const entry = prEntry(state, repo, pr)
	if (entry.bad_bump_sha !== headSha) return undefined
	return typeof entry.bad_bump === "string" ? entry.bad_bump : undefined
}

/**
 * Remember that this head's bump is unshippable, so later ticks skip the
 * registry sweep. Pass `file` to persist, like every other mutator here.
 */
export function markBadBump(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
	reason: string,
	file?: string,
): PrEntry {
	const entry = prEntry(state, repo, pr)
	entry.bad_bump = reason
	entry.bad_bump_sha = headSha
	if (file !== undefined) saveFixState(file, state)
	return entry
}

/** `{ "owner/repo": { "<pr>": PrEntry } }` */
export type FixState = Record<string, Record<string, PrEntry>>

/**
 * Sync bookkeeping per fork. The field set belongs to the sync task, which is
 * not ported yet, so the entry stays opaque rather than speculative.
 */
export type SyncState = Record<string, Record<string, unknown>>

/** Read a JSON file, falling back when it is missing, unreadable or corrupt. */
function readJsonTolerant<T>(file: string, fallback: T): T {
	try {
		const parsed: unknown = JSON.parse(readFileSync(file, "utf8"))
		if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
			return fallback
		}
		return parsed as T
	} catch {
		return fallback
	}
}

export function loadFixState(file: string = FIX_STATE_FILE): FixState {
	return readJsonTolerant<FixState>(file, {})
}

/**
 * Above this many open PRs, dead entries are worth clearing out.
 *
 * Sized to the FLEET, not to a round number. This worker watches 8 repos and a
 * typical tick sees 0–3 open PRs; the file held 36 entries on 2026-10-16, all of
 * them for closed or merged PRs. At the original 25 the prune would essentially
 * never have run, which makes it decoration rather than a guard.
 *
 * The threshold is a FLOOR ON SCAN QUALITY, not a statement about how busy the
 * queue is. `gatherOpenPrs` returns `[]` when `/app/installations` fails and
 * deliberately ignores the HTTP status (scan.ts), so a token problem, a rate
 * limit, or a GitHub outage all look exactly like "no open PRs". Pruning on a
 * short list is therefore how a state file gets destroyed. The only safe rule is
 * one that treats a suspiciously small scan as no information at all.
 *
 * Which means: on a quiet day — the common day — the prune simply does not run.
 * That is the intended trade. An overgrown file is a cosmetic problem; a wiped
 * one is an unrecoverable one.
 */
export const PRUNE_THRESHOLD = 5

/**
 * Drop fix-state entries for PRs that are no longer open.
 *
 * WHY. The file only ever grew. On 2026-10-16 it still held mcpedia #23–#28, every
 * one merged, including #28's `attempts: 99` — a number that reads as "currently
 * stuck" long after the PR closed. Nothing read those entries: `alreadyFixed` and
 * `getSkipReason` are keyed on repo + PR + SHA, and a closed PR never returns at
 * the same head, so they are dead weight that costs a human credibility every
 * time they open the file.
 *
 * DELIBERATELY CONSERVATIVE, in both directions:
 *
 *   - it only removes entries for PRs it can see are NOT open, so a wrong open-PR
 *     set can leave the file untouched but can never drop live state; and
 *   - it does nothing while `openPrs.size <= threshold`, so a transiently empty
 *     scan (a rate-limited API call returning `[]`) cannot wipe the file. An empty
 *     set is also ignored outright for the same reason.
 *
 * The worst case for this function is that it never runs. The worst case for
 * removing its guard would be a wiped state file, which is unrecoverable.
 *
 * @param openPrs `"repo/number"` keys the caller currently sees as open.
 */
export function pruneClosedFixState(
	state: FixState,
	openPrs: Set<string>,
	opts: { threshold?: number } = {},
): number {
	const threshold = opts.threshold ?? PRUNE_THRESHOLD
	// An empty set means "we do not know", not "nothing is open". Treating it as
	// the latter is precisely how a state file gets deleted by a bad API read.
	if (openPrs.size === 0 || openPrs.size <= threshold) return 0

	let removed = 0
	for (const [repo, prs] of Object.entries(state)) {
		for (const key of Object.keys(prs)) {
			if (!openPrs.has(`${repo}/${key}`)) {
				delete prs[key]
				removed += 1
			}
		}
		if (Object.keys(prs).length === 0) delete state[repo]
	}
	return removed
}

function writeJsonAtomic(file: string, payload: string): void {
	const tmp = `${file}.${process.pid}.tmp`
	writeFileSync(tmp, payload)
	try {
		renameSync(tmp, file)
	} catch (err) {
		try {
			rmSync(tmp, { force: true })
		} catch {
			// best effort
		}
		throw err
	}
}

/** Compact, no indent — byte-compatible with Python's `json.dumps(state)`. */
export function saveFixState(file: string, state: FixState): void {
	try {
		writeJsonAtomic(file, JSON.stringify(state))
	} catch {
		// avoid crashing the tick on transient tmpfs ENOSPC
	}
}

export function loadSyncState(file: string = SYNC_STATE_FILE): SyncState {
	return readJsonTolerant<SyncState>(file, {})
}

/** indent=1, mirroring Python's `json.dumps(state, indent=1)`. OSError is swallowed. */
export function saveSyncState(file: string, state: SyncState): void {
	try {
		writeJsonAtomic(file, JSON.stringify(state, null, 1))
	} catch {
		/* Python: `except OSError: pass` */
	}
}

/**
 * Get the per-PR entry, creating it if absent, and migrate the legacy format
 * `{repo: {pr: "sha"}}` (bare string) to the dict form IN PLACE. Python
 * `_pr_entry`, lines 251-259.
 */
export function prEntry(state: FixState, repo: string, pr: number | string): PrEntry {
	// Spelled as two statements rather than `?? (state[repo] = {})`: an
	// assignment nested in an expression reads as a typo at a glance.
	if (state[repo] === undefined) state[repo] = {}
	const repoState = state[repo] as Record<string, unknown>
	const key = String(pr)
	const existing = repoState[key]
	if (typeof existing === "string") {
		// legacy: {"pr": "sha"} → {"sha": "sha", "notified": false} (no skip_reason)
		repoState[key] = { sha: existing, notified: false }
	} else if (existing === undefined) {
		repoState[key] = {}
	}
	return repoState[key] as PrEntry
}

/** True when the PR was already fixed (or permanently skipped) at this SHA. */
export function alreadyFixed(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): boolean {
	return prEntry(state, repo, pr).sha === headSha
}

/**
 * Should the AI fix be OFFERED AGAIN even though this head was already recorded
 * as fixed?
 *
 * WHY. `alreadyFixed` is the right answer for a code PR: the agent's work landed,
 * and asking again just burns a 30-minute run to reach the same conclusion. It is
 * the WRONG answer when the recorded success did not unblock the PR — observed
 * live on mcpedia#28, where a vitest 5.0.3→5.0.4 dev-dep bump recorded a clean
 * tree (nothing to improve, honestly), was therefore marked fixed at that head,
 * and then sat on `⏭️  Already fixed at this SHA — skip AI fix` forever while CI
 * stayed red:
 *
 *   ⏭️  Already fixed at this SHA — skip AI fix
 *   🧪 CI: CI FAILED: moon check
 *   🔁 CI still red: CI FAILED: moon check (attempt 97 at this SHA)
 *
 * The recorded "fixed" was about the DIFF, and the blocker was somewhere the
 * agent never looks — CI configuration. So the agent is offered once more, but
 * only under conditions that keep it from becoming a 30-minute loop:
 *
 *   - the PR is a DEPENDABOT bump, because a human PR's author may be mid-push
 *     and re-running the agent over their shoulder is noise; and
 *   - the recorded work made no commit (`commits === 0`), because that is what
 *     distinguishes "the agent found nothing to improve" from "the agent's fix
 *     landed and still did not help". The second needs a human, not another
 *     identical run.
 *
 * @param commits how many commits the recorded fix actually produced.
 */
export function shouldRetryAiFix(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
	author: string,
): boolean {
	if (!alreadyFixed(state, repo, pr, headSha)) return false
	if (author !== "dependabot[bot]") return false
	return Number(prEntry(state, repo, pr).fix_commits ?? 0) === 0
}

/**
 * Mark the PR as fixed at `headSha`. Pass `file` to persist (Python parity).
 *
 * `commits` is how many commits the agent actually produced, and it is what
 * `shouldRetryAiFix` reads to tell "nothing to improve" (0) apart from "the fix
 * landed and still did not unblock this PR" (>0). Defaults to 0 so every existing
 * caller keeps its current behaviour.
 */
export function markFixed(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
	commits = 0,
	file?: string,
): PrEntry {
	const entry = prEntry(state, repo, pr)
	entry.sha = headSha
	entry.fix_commits = commits
	delete entry.skip_reason
	entry.notified = false
	// Success resets the tally: the next failure at this SHA starts from 1, not
	// from wherever a previous run left it. Without this a PR that fails once,
	// succeeds, then fails again would skip straight to escalation.
	delete entry.attempts
	delete entry.attempt_sha
	// The budget tally goes with it, for the same reason: a fix that landed is
	// not evidence about how many timeouts this head can still afford, and
	// carrying the count forward would make a later, unrelated timeout look like
	// the last one in a spent budget.
	delete entry.budget_runs
	delete entry.budget_sha
	// A landed fix also answers the conflict question at this head, so the
	// no-push conflict tally goes too. Leaving it would let a LATER conflict on
	// a fresh head inherit a spent ceiling.
	delete entry.conflict_runs
	delete entry.conflict_sha
	if (file !== undefined) saveFixState(file, state)
	return entry
}

/** The permanent skip reason for this PR+SHA, or undefined for any other SHA. */
export function getSkipReason(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): string | undefined {
	const entry = prEntry(state, repo, pr)
	return entry.sha === headSha ? entry.skip_reason : undefined
}

/** Permanently skip AI-fix/merge for this PR at this SHA. Pass `file` to persist. */
export function markSkip(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
	reason: string,
	file?: string,
): PrEntry {
	const entry = prEntry(state, repo, pr)
	// THE NOTICE IS PER HEAD, so a skip at a NEW head must be announced again.
	//
	// `wasSkipNotified` is `entry.notified && entry.sha === headSha`. Writing the
	// new head here while leaving `notified` set from the PREVIOUS head made the
	// pair agree on the new SHA, so `notifySkipOnce` short-circuited and the
	// operator was never told this head had been skipped. Measured: a PR skipped
	// once at SHA A, then skipped for a different reason at SHA B, produced no
	// notification at B — the exact silent loss the per-head key exists to avoid.
	//
	// Only on a HEAD CHANGE: re-recording the same skip (a resolver that failed
	// twice in one tick, a retried write) must not re-arm the notice, or every
	// repeat of the same failure would post to the channel again.
	if (entry.sha !== headSha) entry.notified = false
	entry.sha = headSha
	entry.skip_reason = reason
	// A skip RESOLVES the condition, so the tally goes with it. Leaving it
	// behind would mean that if the skip were ever cleared by hand, the very next
	// failure would escalate straight back to a pin with no fresh attempts.
	delete entry.attempts
	delete entry.attempt_sha
	delete entry.conflict_runs
	delete entry.conflict_sha
	if (file !== undefined) saveFixState(file, state)
	return entry
}

/** True if the skip notification for this PR+SHA was already sent. */
export function wasSkipNotified(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): boolean {
	const entry = prEntry(state, repo, pr)
	return Boolean(entry.notified) && entry.sha === headSha
}

/** Record that the skip notification went out. Pass `file` to persist. */
export function markSkipNotified(
	state: FixState,
	repo: string,
	pr: number | string,
	// Kept for call-site symmetry with markFixed/markSkip; the Python signature
	// carries the head sha here and the port preserved it.
	_headSha: string,
	file?: string,
): PrEntry {
	const entry = prEntry(state, repo, pr)
	entry.notified = true
	if (file !== undefined) saveFixState(file, state)
	return entry
}

/**
 * The rung the rebase ladder already reached at this head, or `undefined`.
 *
 * `undefined` means the ladder has not been started for this SHA — a fresh head,
 * or a PR never seen before. Any returned rung means "this head already spent that
 * rung", so the caller escalates to the next one instead of repeating. The rung is
 * deliberately NOT a skip: nothing here stops the PR from being examined again.
 */
export function rebaseStepAt(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): string | undefined {
	const entry = prEntry(state, repo, pr)
	return entry.rebase_requested_sha === headSha ? entry.rebase_step : undefined
}

/**
 * Unix epoch seconds when the current `rebase_step` was requested at `headSha`,
 * or `undefined` if not recorded.
 */
export function rebaseRequestedAt(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
): number | undefined {
	const entry = prEntry(state, repo, pr)
	if (entry.rebase_requested_sha !== headSha) return undefined
	const ts = entry.rebase_requested_at
	return typeof ts === "number" && Number.isFinite(ts) ? ts : undefined
}

/** Record the rung the ladder reached at this head. */
export function markRebaseStep(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
	step: string,
	file?: string,
	nowSec?: number,
): PrEntry {
	const entry = prEntry(state, repo, pr)
	entry.rebase_requested_sha = headSha
	entry.rebase_step = step
	// A rung that was reached ends the failure streak for the rung it replaced.
	delete entry.rebase_fail_sha
	delete entry.rebase_fail_step
	delete entry.rebase_fail_count
	if (typeof nowSec === "number" && Number.isFinite(nowSec)) {
		entry.rebase_requested_at = nowSec
	} else {
		delete entry.rebase_requested_at
	}
	if (file !== undefined) saveFixState(file, state)
	return entry
}

/**
 * Count one FAILED request for `step` at `headSha`, returning the streak.
 *
 * Keyed on (head, step) so a moved head or a new rung starts from zero — the
 * same identity `rebaseStepAt` uses. `markRebaseStep` clears the streak when a
 * rung is actually reached.
 */
export function bumpRebaseFailure(
	state: FixState,
	repo: string,
	pr: number | string,
	headSha: string,
	step: string,
): number {
	const entry = prEntry(state, repo, pr)
	if (entry.rebase_fail_sha !== headSha || entry.rebase_fail_step !== step) {
		entry.rebase_fail_sha = headSha
		entry.rebase_fail_step = step
		entry.rebase_fail_count = 0
	}
	entry.rebase_fail_count = Number(entry.rebase_fail_count ?? 0) + 1
	return entry.rebase_fail_count
}
