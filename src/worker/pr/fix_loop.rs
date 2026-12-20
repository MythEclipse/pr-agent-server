// FIX UNTIL CI IS GREEN — the loop the worker never had.
//
// THE PROBLEM, measured rather than theorised. `run_ai_fix` ends the moment it has
// pushed a commit. Nothing then asks whether the push actually made CI pass. The
// next tick sees `already_fixed` for the new head, prints `⏭️ Already fixed at this
// SHA`, and waits — so a fix that did NOT work is indistinguishable from one that
// did, until the head happens to move for some other reason. mcpedia#28 sat in
// exactly that state for 97 consecutive ticks.
//
// What this module adds: after a push, WAIT for GitHub to finish reporting CI on
// the new head, then loop — with the NEW failure read as evidence — until CI is
// green, or the iteration budget is spent. Each iteration is a fresh agent run
// whose prompt contains what actually failed last time, so the loop converges
// instead of repeating.
//
// WHY THE BUDGET IS SMALL AND HARD. Every iteration is up to `AI_FIX_TIMEOUT`
// (1800s) of a paid model. Three iterations is an hour and a half on ONE PR, and
// the whole tick runs under a lockfile with a 5-minute cadence. So the loop is
// deliberately bounded, and it reports every iteration so the operator can see it
// spending that budget rather than discovering it afterwards.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::worker::github::GitHubApi;
use crate::worker::pr::ci::CiResult;
use crate::worker::pr::ci::check_ci_with_suite_requirement;

/** How many fix→wait→re-check iterations one tick may do. */
pub const MAX_FIX_ITERATIONS: u32 = 3;

/**
 * How long to wait for CI to settle on a pushed head, in one poll.
 *
 * GitHub needs to queue a runner, run the suite, and report. On this infra a CI
 * run takes ~1.5–4 minutes, so 20s polls with a 10-minute ceiling is enough to
 * cover a normal run and gives up on a wedged one.
 */
pub const CI_POLL_INTERVAL_MS: u64 = 20_000;
pub const CI_WAIT_TIMEOUT_MS: u64 = 10 * 60 * 1000;

/**
 * Check names that must have run for a GREEN verdict to be believed.
 *
 * `verify` is this repo's CI job (`.github/workflows/ci.yml`). Without a
 * requirement like this, a head with NO workflow run reads as green — which is
 * exactly what the `[skip ci]` fix commit produced: one third-party check, zero
 * failing, zero pending, verdict green, on a commit that was never tested. The
 * worker merged that PR.
 *
 * THIS NAME IS AN EXTRA ACCEPTED NAME, NOT THE ONLY ONE. `check_ci_with_suite_requirement`
 * also accepts any check run owned by the GitHub Actions app (`app.slug ==="
 * github-actions"`), which is the evidence `[skip ci]` removes.
 */
pub const EXPECTED_CI_CHECKS: &[&str] = &["verify"];

pub struct PollOpts {
    /** Injected so tests do not wait in real time. */
    pub sleep: Box<dyn Fn(u64) -> Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>,
    pub now: Option<Box<dyn Fn() -> u64 + Send + Sync>>,
    pub interval_ms: Option<u64>,
    pub timeout_ms: Option<u64>,
    /**
     * Check names that must have reported for a GREEN verdict to be believed.
     * Empty means "trust whatever GitHub says".
     */
    pub expected_checks: Option<Vec<String>>,
    /** Owner PAT, used only where the App is refused. */
    pub pat: Option<String>,
    pub startup_grace_ms: Option<u64>,
}

pub struct PollResult {
    /** The final verdict. `unknown` (could not read) is passed through. */
    pub ci: CiResult,
    /** How many polls it took — 1 means it was already settled. */
    pub polls: u32,
    /** True when the wait timed out with checks still pending. */
    pub timed_out: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/**
 * Wait until CI on `sha` is no longer PENDING, then return its verdict.
 *
 * "Pending" is the only state worth waiting on. A red CI is a FINAL answer and is
 * returned immediately: waiting on it would burn ten minutes to learn what the
 * first poll already said.
 */
pub async fn wait_for_ci_settled(api: &GitHubApi, token: &str, repo: &str, sha: &str, opts: PollOpts) -> PollResult {
    let interval = opts.interval_ms.unwrap_or(CI_POLL_INTERVAL_MS);
    let timeout = opts.timeout_ms.unwrap_or(CI_WAIT_TIMEOUT_MS);
    let now = opts.now.unwrap_or(Box::new(now_ms));
    let started_at = now();
    let deadline = started_at + timeout;
    let startup_grace_ms = opts.startup_grace_ms.unwrap_or(0);

    let mut polls: u32 = 0;
    #[allow(unused_assignments)]
    let mut last = CiResult {
        ok: false,
        unknown: true,
        msg: "CI not read yet".to_string(),
        ..Default::default()
    };
    loop {
        polls += 1;
        last = if let Some(checks) = &opts.expected_checks {
            if !checks.is_empty() {
                check_ci_with_suite_requirement(api, token, repo, sha, checks, opts.pat.as_deref().unwrap_or("")).await
            } else {
                crate::worker::pr::ci::check_ci_passed(api, token, repo, sha, opts.pat.as_deref().unwrap_or("")).await
            }
        } else {
            crate::worker::pr::ci::check_ci_passed(api, token, repo, sha, opts.pat.as_deref().unwrap_or("")).await
        };

        let awaiting_registration =
            last.unknown && last.msg.contains("No real CI ran") && now() - started_at < startup_grace_ms;
        let pending = (!last.ok && !last.unknown && last.pending) || awaiting_registration;
        if !pending {
            return PollResult {
                ci: last,
                polls,
                timed_out: false,
            };
        }
        if now() >= deadline {
            return PollResult {
                ci: last,
                polls,
                timed_out: true,
            };
        }
        (opts.sleep)(interval).await;
    }
}

/**
 * Is another fix iteration worth attempting?
 *
 * Stops on: green (done), unknown (the gate cannot be read, so a fix would be
 * aimed at nothing), a spent budget, or the wait timing out. An unknown verdict is
 * NOT an invitation to retry — that was the failure mode where GitHub 5xx made
 * every check read empty and the worker treated silence as a pass.
 */
pub fn should_iterate_again(verdict: &PollResult, iteration: u32, max_iterations: Option<u32>) -> bool {
    if verdict.ci.ok {
        return false;
    }
    if verdict.ci.unknown {
        return false;
    }
    if verdict.timed_out {
        return false;
    }
    iteration < max_iterations.unwrap_or(MAX_FIX_ITERATIONS)
}

/** One line per iteration, so the operator can see the budget being spent. */
pub fn iteration_line(iteration: u32, max: u32, ci: &CiResult) -> String {
    format!("   🔁 Fix iteration {iteration}/{max}: {}", ci.msg)
}

use std::pin::Pin;
