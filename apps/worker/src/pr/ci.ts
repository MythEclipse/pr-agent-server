// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/**
 * CI gate + stale-CI close — port of `scripts/pr-queue-worker.py` lines
 * 395-406 (`check_ci_passed`) and 564-580 (`close_stale_ci_pr`), plus the
 * `STALE_CI_CLOSE_DAYS` constant from line 586.
 *
 * The gate answers one question: is the head SHA's CI green? The close answers
 * the follow-up — a dependabot bump whose CI has failed for days will never
 * pass (the bump is incompatible with the stack), so the worker closes it
 * instead of printing "Waiting for green CI" on it forever.
 *
 * MESSAGE STRINGS ARE THE CONTRACT. They are interpolated into the report
 * buffer and into the close comment, and the worker's own logic branches on
 * substrings of them (`"typecheck" in ci_msg` at Python line 1958, which drives
 * the bun.lock / uv.lock pre-fix). Rewording, re-punctuating or re-ordering any
 * of them silently changes behaviour, so they are transcribed byte for byte.
 *
 * The `failed[:3]` / `pending[:3]` slice is a cap on a NOTIFICATION, not a
 * filter: a 12-check failure list reports its first three, exactly as Python did.
 */
import { checkCommitStatus } from "./commit-status.ts"
import type { GhClient } from "./scan.ts"
import { hasConfiguredPrWorkflow } from "./workflows.ts"

/** Python `STALE_CI_CLOSE_DAYS` (line 586) — used in the close comment. */
export const STALE_CI_CLOSE_DAYS = 2

/**
 * Python's `(ok, msg)` pair, as an object. `unknown` is the port's addition: it
 * separates "CI is red" from "we could not read CI", which the Python collapsed
 * into one `ok` and which the caller must branch on — `unknown` waits, red
 * closes a stale Dependabot PR.
 *
 * `pending` is the port's SECOND addition, for the same reason. `ok: false`
 * covers two opposite facts: a suite that FAILED and a suite that has not
 * FINISHED. A caller that only reads `ok` therefore cannot tell them apart, and
 * the stale-CI gate did exactly that — it closed a human PR as "stale failing
 * CI" while its checks were still running. Pending waits; failed may close.
 */
export type CiResult = { ok: boolean; msg: string; unknown?: boolean; pending?: boolean }

/**
 * Python's `(status, comment_status)` pair from `close_stale_ci_pr` (line 580).
 * A superset of the `{status}` shape the task brief specifies: the PATCH status
 * is what the caller gates on (Python line 2056-2057), but the comment status
 * is the one diagnostic worth keeping when a close "succeeded" without the
 * explanation actually landing.
 */
export type CloseResult = { status: number; commentStatus: number }

/** The first `n` check names, joined — Python lines 403 and 405. */
const NAME_CAP = 3
const joinNames = (checks: any[]): string =>
	checks
		.slice(0, NAME_CAP)
		.map((c) => c?.name)
		.join(", ")

/**
 * Check-run names that belong to THIS worker's own tooling, not to the repo's
 * test suite, and must never be counted as CI evidence.
 *
 * WHY THIS IS NOT OPTIONAL. `GET /commits/{sha}/check-runs` returns the check
 * runs of every app on the commit, the auto-merge workflow included. That
 * workflow is installed by `ops/syncHooks.ts` on every repo in the fleet, and it
 * is a MERGE JOB, not a test: it reports `failure` precisely when it declined to
 * merge, and `cancelled` whenever `concurrency.cancel-in-progress` superseded a
 * run. Both are in `FAILED_CONCLUSIONS`, so this gate read the worker's own
 * refusal as a red test suite.
 *
 * Measured on MythEclipse/web1#20, 2026-11-12. The head's only check runs were
 * `Auto-merge dependency PR: failure` and `Auto-merge dependency PR: cancelled`
 * — two copies of the merge job and nothing else; the repo has no test workflow
 * at all. The report line was
 *
 *   🧪 CI: CI FAILED: Auto-merge dependency PR, Auto-merge dependency PR
 *   🔁 CI still red: ... (attempt 86 at this SHA — retrying next tick)
 *
 * so a repo with NO CI was treated as permanently red, and the attempt tally ran
 * to 86. The same list is what the workflow's own internal gate already filters
 * out with `SELF_CHECK_NAME`; the two sides must agree on the name, so it is
 * spelled once here and asserted against the template by `ops.test.ts`.
 *
 * The `Dependabot auto-merge` name is included as well because that is the
 * WORKFLOW's name and GitHub reports a run's check run under the JOB name — a
 * repo whose copy was never re-synced still carries whichever variant it had.
 * Filtering both is harmless: neither is a test suite.
 */
export const SELF_CHECK_NAMES: readonly string[] = [
	"Auto-merge dependency PR",
	"Dependabot auto-merge",
]

/**
 * True when a check run belongs to the worker's own auto-merge tooling.
 *
 * EXPORTED because `ci-evidence.ts` must apply the SAME filter before handing a
 * failure to the agent: a red self-check is a merge job that declined, not a
 * failing test, and inviting the agent to "fix" it wastes a paid run on tooling
 * it must not touch. One predicate, so the two readers cannot drift.
 */
export const isSelfCheck = (check: any): boolean =>
	SELF_CHECK_NAMES.includes(typeof check?.name === "string" ? check.name : "")

/**
 * Every `conclusion` that means the run did NOT pass.
 *
 * GitHub's set is `success | failure | neutral | cancelled | skipped |
 * timed_out | action_required | stale | startup_failure`. Only `success`,
 * `neutral` and `skipped` are non-blocking; the five below are all "the suite
 * did not run to a pass", and a required-check rule refuses to merge on every
 * one of them. Enumerating the red set rather than the green set is deliberate:
 * a conclusion GitHub adds later defaults to GREEN under a green-list, and this
 * gate's failure mode is a merge.
 */
const PASSED_CONCLUSIONS = new Set(["success", "neutral", "skipped"])

/** Page size and hard stop for the check-run walk. */
const CHECK_PAGE_SIZE = 100
const MAX_CHECK_PAGES = 10

/**
 * EVERY check run on a head, not just the first page.
 *
 * `GET /commits/{sha}/check-runs` returns 30 runs by default. A matrix workflow
 * (`test (18)`, `test (20)`, …) exceeds that routinely, and the runs come back
 * ordered — so a failing shard past run 30 was simply not in the list this gate
 * judged. The gate saw zero failures, answered `✅ N checks green`, and the
 * worker merged a commit whose CI was red. Nothing in the response said the list
 * was truncated; `total_count` is the only hint, and it was ignored.
 *
 * A non-200 on the FIRST page is handed back to the caller, because the
 * `unknown` arm depends on distinguishing "could not read the gate" from "no
 * checks". A non-200 on a LATER page returns what was read so far: a partial
 * list that already contains a failure is still a failure, and discarding it
 * would report green — the exact mistake this helper exists to prevent.
 *
 * `complete` is what keeps the rest of that promise. Paging made a NEW state
 * reachable: page 1 full of green runs, page 2 answering 500 (or the page cap
 * being hit). The runs then look entirely healthy while the list was never
 * finished, so `ok: true` would be a guess about the half nobody read — and the
 * merge gate walks straight through `ok`. Callers must treat `complete: false`
 * as "no verdict", never as green.
 */
export async function listCheckRuns(
	api: GhClient,
	token: string,
	repo: string,
	sha: string,
): Promise<{ status: number; runs: any[]; complete: boolean }> {
	const runs: any[] = []
	let status = 200
	// The last `total_count` GitHub reported, so a cap-limited walk can still be
	// proven complete (or not).
	let lastTotal: number | null = null
	for (let page = 1; page <= MAX_CHECK_PAGES; page++) {
		const res = await api.request(
			"GET",
			`/repos/${repo}/commits/${sha}/check-runs?per_page=${CHECK_PAGE_SIZE}&page=${page}`,
			{ token },
		)
		status = res.status
		if (status !== 200) return { status, runs, complete: false }
		const body = res.data as { check_runs?: unknown; total_count?: unknown } | null
		if (!body || !Array.isArray(body.check_runs)) return { status, runs, complete: false }
		const pageRuns = body.check_runs as any[]
		runs.push(...pageRuns)
		const total = typeof body.total_count === "number" ? body.total_count : null
		if (total !== null && runs.length >= total) return { status, runs, complete: true }
		if (pageRuns.length === 0)
			return { status, runs, complete: total === null || runs.length >= total }
		if (total === null && pageRuns.length < CHECK_PAGE_SIZE) return { status, runs, complete: true }
		lastTotal = total
	}
	// The CAP ended this walk, not GitHub. Only `total_count` can prove the list
	// is nevertheless whole; without it, it is partial by definition.
	const total = typeof lastTotal === "number" ? lastTotal : null
	return { status, runs, complete: total !== null && runs.length >= total }
}

/**
 * Python `check_ci_passed(token, repo_full, sha)` (lines 395-406).
 *
 * No CI CONFIGURED is a pass, not a failure: a repo with no checks has nothing
 * to wait for, and blocking it would wedge the worker on a PR that can never
 * turn green. That reading is only safe for a request that SUCCEEDED. The
 * Python answered a failed `request` (status 0, `data: {}` per github.ts) the
 * same way as an empty one — it keyed off the data, not the status — and this
 * port copied that, until GitHub's 2026-10-07 incident made the aliasing
 * expensive: every `/check-runs` call came back 500, `check_runs` read empty,
 * the gate said "No CI configured", and two red Dependabot PRs walked all the
 * way to `stepMerge`. A non-200 now returns `unknown` instead, which the caller
 * treats as "we do not know" — never as green, and never as a reason to close
 * the PR either, because the CI verdict is the very thing that is missing.
 *
 * The check list is read defensively: `data.get("check_runs", [])` only works
 * on a dict, and the Python guards that with `isinstance(data, dict)`. The
 * guard is reproduced rather than assumed, because a null body is a real
 * response shape (a 204 or an error envelope), not a hypothetical.
 */
export async function checkCiPassed(
	api: GhClient,
	token: string,
	repo: string,
	sha: string,
	/**
	 * Owner PAT, used only where the App is REFUSED.
	 *
	 * The App installation on this fleet has `checks`, `issues`, `contents`,
	 * `metadata`, `pull_requests` — no `statuses`. So the combined-status read below
	 * answered 403 on every head, the gate said `unknown`, and every caller treats
	 * unknown as "wait for the next tick". Measured on MythEclipse/web1#24: the PR
	 * waited indefinitely and the report blamed a transient GitHub fault.
	 *
	 * `""` preserves the old behaviour exactly (an App-only caller), which is what
	 * the tests and any repo without a PAT configured get.
	 */
	pat = "",
): Promise<CiResult> {
	const { status, runs: all, complete } = await listCheckRuns(api, token, repo, sha)
	// Filtered BEFORE anything counts them, exactly like the workflow's own
	// `SELF_CHECK_NAME` filter — see `SELF_CHECK_NAMES`. `total`, `failed` and
	// `pending` must all describe the repo's real CI, or a merge job that refused
	// to merge reads as a red test suite.
	const checks = all.filter((c) => !isSelfCheck(c))
	if (all.length === 0 && status !== 200) {
		return { ok: false, unknown: true, msg: `⚠️ CI status unavailable (HTTP ${status})` }
	}

	// Python lines 400-405. The FAILURE SET, not the single string "failure".
	//
	// GitHub reports nine conclusions, and only `success` means a run passed.
	// This gate used to test `conclusion === "failure"` alone and then treat
	// every `completed` check as green, so a `cancelled`, `timed_out`,
	// `startup_failure`, `action_required` or `stale` run — none of which
	// executed any of the suite — walked through the gate and the worker merged
	// on it. Probed directly: all five returned `✅ 1 checks green`.
	//
	// `neutral` and `skipped` stay GREEN deliberately. They are GitHub's
	// non-blocking verdicts (a path-filtered job, a conditional step) and a
	// required-check rule does not count them as failures either; treating them
	// as red would block every PR in a repo that skips a job on some paths.
	const failed = checks.filter(
		(c) => c?.status === "completed" && !PASSED_CONCLUSIONS.has(c?.conclusion),
	)
	if (failed.length) return { ok: false, msg: `CI FAILED: ${joinNames(failed)}` }
	// A FAILURE OUTRANKS A PENDING RUN (checked above), and pending is flagged
	// rather than merely messaged: `ok: false` alone made a still-running suite
	// indistinguishable from a red one to every caller, which is how a PR was
	// auto-closed as "stale failing CI" while its tests were still running.
	const pending = checks.filter((c) => c?.status !== "completed")
	if (pending.length) return { ok: false, pending: true, msg: `CI pending: ${joinNames(pending)}` }

	// GREEN ONLY IF THE LIST WAS READ TO THE END.
	//
	// Paging introduced a state a single read could not produce: page 1 full of
	// green runs, page 2 answering 500/403 (or the page cap hit). Every run that
	// WAS read is healthy, so the code above falls through to `ok: true` — a
	// verdict about the half of the suite nobody read. `gates.ts` walks straight
	// through `ok` into the merge, which is the one outcome this module exists to
	// prevent. `unknown` is the honest answer: no failure seen, no verdict either.
	if (!complete)
		return {
			ok: false,
			unknown: true,
			msg: `⚠️ CI partially read (${checks.length} checks seen) — not merging on an incomplete list`,
		}

	const legacy = await checkCommitStatus(api, token, repo, sha, pat)
	if (legacy.blocked) return legacy.blocked
	if (!checks.length && legacy.count === 0) {
		return {
			ok: true,
			msg: all.length
				? "✅ No test CI configured (only this worker's own merge job) — skipping CI gate"
				: "✅ No CI configured — skipping CI gate",
		}
	}
	return { ok: true, msg: `✅ ${checks.length + legacy.count} checks green` }
}

/**
 * Wrap a SHA's CI query so that "this head was never tested" is NOT read as green.
 *
 * THE BUG THIS EXISTS FOR, found by running the loop against a real PR rather than
 * by reading the code. The AI fix committed with the message
 * `fix: auto-fix code quality [skip ci]`, and `[skip ci]` is honoured by GitHub
 * Actions — so NO workflow ran on the commit the agent had just pushed. The only
 * check on that head was a third-party security app. `checkCiPassed` then saw zero
 * failing and zero pending checks and answered `✅ 1 checks green`.
 *
 * The consequence was not theoretical: the worker APPROVED AND MERGED that PR
 * (pr-agent-server#19, `Auto-merge PR #19`) onto a main that was never tested. A red
 * PR can be merged by its own unverified fix.
 *
 * So a caller that KNOWS the head touched code must demand evidence that a real
 * suite ran. The check only ever ADDS refusal: a red or pending verdict passes
 * through untouched.
 *
 * EVIDENCE IS "A GITHUB ACTIONS RUN", NOT A JOB NAME.
 *
 * The first cut required a check literally named `verify` — this repo's own CI
 * job. That is correct HERE and wrong for the rest of the fleet: `verify` is
 * the name in THIS repo's `.github/workflows/ci.yml`, while the other repos name
 * their jobs `Test`, `Build`, `Lint and format`, `CI`, … So after an AI fix
 * pushed a commit, `checkHeadCi` demanded `verify`, found none, and answered
 * `unknown` — and the merge gate refuses an unknown. Those PRs could never
 * merge, no matter how green their real suite was, and the report blamed a
 * `[skip ci]` commit that had not happened.
 *
 * What the gate actually needs to prove is that a WORKFLOW ran on this head,
 * because that is what `[skip ci]` suppresses and what a third-party security
 * app cannot stand in for. GitHub reports the owning app on every check run as
 * `app.slug`, and Actions is `"github-actions"`. So a run owned by Actions is
 * evidence; a run owned by any other app is not. The worker's own auto-merge
 * job is Actions-owned too, which is why `isSelfCheck` still filters it by
 * name first.
 *
 * `expectedChecks` remains as an EXTRA accepted name, so a caller can pin a
 * specific job where it knows one, and the existing contract is unchanged: the
 * requirement only ever ADDS refusal.
 *
 * @param expectedChecks job names that also count as evidence. Empty disables
 *   the requirement entirely, preserving `checkCiPassed` for repos with no CI.
 */
export async function checkCiWithSuiteRequirement(
	api: GhClient,
	token: string,
	repo: string,
	sha: string,
	expectedChecks: readonly string[],
	/** Owner PAT for the App's permission holes — see `checkCiPassed`. */
	pat = "",
): Promise<CiResult> {
	const result = await checkCiPassed(api, token, repo, sha, pat)
	// Only a GREEN verdict is suspicious this way.
	if (!result.ok || expectedChecks.length === 0) return result

	// EVERY run, for the same reason as `checkCiPassed`: the expected job may sit
	// past the first page of a matrix workflow, and reading only the first page
	// would report "No real CI ran" on a head that ran the whole suite.
	//
	// An INCOMPLETE read is not a green read either. Returning `result` here would
	// hand back the green verdict this function exists to double-check, on a list
	// that was never finished — so the requirement is unverifiable and the answer
	// is `unknown`.
	const { status, runs, complete } = await listCheckRuns(api, token, repo, sha)
	if (status !== 200 || !complete)
		return {
			ok: false,
			unknown: true,
			msg: `⚠️ Could not confirm a real CI run on this head (check list incomplete) — not merging`,
		}
	const real = runs.filter((c) => !isSelfCheck(c))
	const names = new Set(real.map((c) => String(c?.name ?? "")))
	if (expectedChecks.some((name) => names.has(name))) return result
	// A GitHub Actions run on this head is the evidence `[skip ci]` removes and
	// that no third-party app can substitute for. See the doc comment above for
	// why this is the app and not a job name.
	if (real.some((c) => c?.app?.slug === "github-actions")) return result

	// If the repo has NO active, non-self GitHub Actions workflow that triggers
	// on PR commits (e.g. only `dependabot-auto-merge.yml` or no `.github/workflows`
	// at all), a `github-actions` CI run will never exist — do not deadlock on
	// "likely a [skip ci] commit". Fail-closed: only `"no"` waives the requirement.
	if ((await hasConfiguredPrWorkflow(api, token, repo, sha, pat, SELF_CHECK_NAMES)) === "no") {
		return result
	}

	return {
		ok: false,
		unknown: true,
		msg: `⚠️ No real CI ran on this head (only: ${[...names].join(", ") || "nothing"}) — likely a [skip ci] commit`,
	}
}

/**
 * Python `close_stale_ci_pr(token, repo_full, pr_num, title, ci_msg)`
 * (lines 564-580).
 *
 * ORDER IS LOAD-BEARING: the comment is POSTed BEFORE the PR is closed, and
 * the comment is best-effort — Python line 576 assigns the comment result and
 * both call sites (lines 1893, 2056) discard it with `_`, so the close happens
 * regardless of whether the comment landed. The comment still goes first
 * because it is the only record of WHY the PR was closed, and a close with no
 * comment leaves a dependabot author with a silent rejection.
 *
 * The em-dashes, backticks and the exact wording are transcribed from Python
 * lines 567-575; they land verbatim on a public PR.
 */
export async function closeStaleCiPr(
	api: GhClient,
	token: string,
	repo: string,
	pr: number,
	_title: string,
	ciMsg: string,
): Promise<CloseResult> {
	// `title` is a parameter in the Python signature (line 564) that the comment
	// body never reads. It is KEPT so this call site is the Python's call site —
	// the next task wires the PR loop and should be able to paste the Python's
	// argument list unchanged. `noUnusedParameters` is off, so an unused
	// parameter is not an error here.
	const body =
		`⛔ Auto-closed by PR Queue Worker — **stale failing CI**.\n\n` +
		`This PR is ${STALE_CI_CLOSE_DAYS}+ days old and CI is failing: ` +
		`\`${ciMsg}\`. It will not be merged while CI is failing. The worker would otherwise ` +
		`wait on it forever.\n\n` +
		// The wording matters. This comment used to call the PR "this dependency
		// bump" and tell the author to open a proper PR — accurate while only
		// dependabot PRs were ever closed, and WRONG now that the policy is
		// inverted and this only ever fires on a human PR. Leaving the old text
		// would tell someone their hand-written work was a dependency bump.
		`To continue this change, re-open the PR and fix CI, or open a new ` +
		`PR that passes.`

	const comment = await api.request("POST", `/repos/${repo}/issues/${pr}/comments`, {
		token,
		json: { body },
	})
	// Python line 579: the close is NOT conditional on the comment succeeding.
	const closed = await api.request("PATCH", `/repos/${repo}/pulls/${pr}`, {
		token,
		json: { state: "closed" },
	})
	return { status: closed.status, commentStatus: comment.status }
}
