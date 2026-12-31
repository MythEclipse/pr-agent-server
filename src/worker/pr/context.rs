// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * The per-PR context, the flat injection surface, and the small helpers every
 * pipeline step shares — extracted from `./pipeline` so that file comes back
 * under the 400-line cap. THIS IS A MOVE, NOT A REWRITE.
 *
 * The constants (`AI_FIX_ENABLED`, `TITLE_CAP`, `SECONDS_PER_DAY`), the
 * `[INFRA]` pair, the synthesised no-code review body, `PrResult`/`Ctx`,
 * and every helper (`title_of`, `str_of`, `ctime`, `age_days`, `persist`,
 * `notify_skip_once`, `refetch_head`, `moved_sha`) are the original lines with
 * Python references intact. `scripts/pr-queue-worker.py` is still the reference
 * and the report strings are still contracts.
 */

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::Value;

use chrono::{Datelike, TimeZone, Timelike};

use crate::worker::github::RequestOpts;
use crate::worker::pr::ci::CiResult;
use crate::worker::pr::fix_loop::EXPECTED_CI_CHECKS;
use crate::worker::pr::review::find_review_comment;
use crate::worker::state::{FixState, bump_attempt, mark_skip_notified, was_skip_notified};

// ── Constants ───────────────────────────────────────────────────────────────

/** Python `AI_FIX_ENABLED = True` — gates four sites; every one is a gate, not a report. */
pub const AI_FIX_ENABLED: bool = true;

/** How many times the AI fix may be RE-OFFERED at one head SHA after a recorded run that produced no commit. */
pub const AI_FIX_RETRY_CEILING: i64 = 3;

/** How many agent runs at ONE head SHA may end by exhausting their own budget before the agent stops being offered there. */
pub const AI_FIX_BUDGET_CEILING: i64 = 3;

/** How many conflict-resolution runs at ONE head SHA may end WITHOUT pushing a commit before the resolver stops spending the agent and escalates. */
pub const CONFLICT_ATTEMPT_CEILING: i64 = 2;

/** How many five-minute ticks an unresolvable safety-gate block may survive at one head SHA before the worker closes the PR (~1 hour). */
pub const SAFETY_GATE_CLOSE_ATTEMPTS: i64 = 12;

/** Python line 1866, `pr.get("title", "untitled")[:60]`. */
const TITLE_CAP: usize = 60;
/** Python line 2051, the `86400` in the dependabot age arithmetic. */
const SECONDS_PER_DAY: u64 = 86_400;

/** Python line 2100, the `else` arm of a failed conflict fix — a contract string. */
pub const UNRESOLVABLE_CONFLICT: &str = "Unresolvable merge conflict (AI repair made no push)";

/** Python line 2026, `summary.replace("[INFRA] ", "")` — replaces ALL occurrences. */
pub fn strip_infra(s: &str) -> String {
    s.replace("[INFRA] ", "")
}
/** Python line 2022, `summary.startswith("[INFRA]")`. */
pub fn is_infra(s: &str) -> bool {
    s.starts_with("[INFRA]")
}

/** Did this `[INFRA]` failure happen because the run used up its OWN allowance? */
pub fn is_budget_exhaustion(s: &str) -> bool {
    static TIMEOUT_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)timed out after \d+s").unwrap());
    static TURN_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)reached its \d+-turn budget").unwrap());
    static MAX_TURNS_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)Reached max turns|max turns \(\d+\)").unwrap());
    is_infra(s) && (TIMEOUT_RE.is_match(s) || TURN_RE.is_match(s) || MAX_TURNS_RE.is_match(s))
}

/** Is this `[INFRA]` failure TRANSIENT — one that must be retried? */
pub fn is_transient_infra(s: &str) -> bool {
    static PERMANENT_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)binary not found|install not found|no Anthropic credential|no Hermes credential|no agent credential|not authenticated",
        )
        .unwrap()
    });
    static SIGNAL_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)exited\s+(?:12[9]|1[3-9]\d)\b").unwrap());
    static TRANSIENT_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:403|408|429|5\d\d)\b|rate.?limit|too many requests|insufficient (?:credit|quota)|quota|overloaded|capacity|try again|retryable|APIConnectionError|APITimeoutError|ReadTimeout|ConnectTimeout|RemoteProtocolError|RateLimitError|ECONNREFUSED|ECONNRESET|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|EPIPE|socket hang up|fetch failed|network error|terminated")
            .unwrap()
    });
    if !is_infra(s) {
        return false;
    }
    // A missing binary or an unusable credential is a property of the INSTALL — permanent.
    if PERMANENT_RE.is_match(s) {
        return false;
    }
    // A PROCESS KILLED BY A SIGNAL SAYS NOTHING ABOUT THE BRANCH. `exited 143` = SIGTERM, `137` = SIGKILL, `130` = SIGINT.
    if SIGNAL_RE.is_match(s) {
        return true;
    }
    // A run that used up its own allowance is retryable (bounded by AI_FIX_BUDGET_CEILING elsewhere).
    if is_budget_exhaustion(s) {
        return true;
    }
    TRANSIENT_RE.is_match(s)
}

/** Python lines 1915-1923, verbatim. A dependabot lockfile-only bump never gets a "PR Reviewer Guide". */
pub const NO_CODE_REVIEW: &str = "## PR Reviewer Guide 🔍\n⏱️ Estimated effort to review: 1 🔵⚪⚪⚪⚪\n🏅 Score: 100\n🔒 No security concerns identified\n⚡ No major issues detected\n🧪 No relevant tests\nNo code changes to review (dependency/lockfile-only bump).";

// ── Re-exported runtime surface ─────────────────────────────────────────────

pub use crate::worker::deps::WorkerDeps;

// ── Result and context types ────────────────────────────────────────────────

/** The brief's per-PR result: one flag per counter, `true` when it fired. */
#[derive(Clone, Copy, Debug, Default)]
pub struct PrResult {
    pub merged: bool,
    pub triggered: bool,
    pub fixed: bool,
    pub skipped: bool,
}

/** Per-PR: the Python's loop-locals plus the running outcome, mutated in place. */
#[derive(Clone, Debug)]
pub struct Ctx {
    /** The installation token, reused by every later step (Python's `token`). */
    pub token: String,
    pub repo: String,
    pub pr_num: i64,
    pub title: String,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    pub author: String,
    /** True when the PR's head branch lives on a fork repository. */
    pub is_fork_pr: bool,
    /** Tri-state, because the Python tests `is False` and null means "computing". */
    pub mergeable: Option<bool>,
    pub created_at: Option<Value>,
    pub fix_state: FixState,
    /** Set when GitHub reports the PR was closed or merged mid-tick; stops all remaining steps. */
    pub closed: bool,
    /** Set by the trivial-PR branch; suppresses the AI fix. */
    pub no_code_review: bool,
    /** Python's `score`, carried into the Discord payload. */
    pub score: Value,
    pub out: PrResult,
    /** Per-PR memo of CI verdicts, keyed by head SHA and whether a pushed fix is recorded. */
    pub ci_cache: Option<HashMap<String, CiResult>>,
    /** Per-PR memo of the plain CI verdict. */
    pub ci_passed_cache: Option<HashMap<String, CiResult>>,
    /** Per-PR memo of the review comment for a head. */
    pub review_cache: Option<HashMap<String, Option<String>>>,
}

// ── Small helpers ───────────────────────────────────────────────────────────

pub fn title_of(pr: &Value) -> String {
    pr.get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("untitled")
        .to_string()
}

pub fn display_title(title: &str) -> String {
    title.chars().take(TITLE_CAP).collect()
}

pub fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/** `time.ctime()` (1850) in the Python's LOCAL time. */
pub fn ctime(epoch_sec: f64) -> String {
    let dt = chrono::Local
        .timestamp_opt(epoch_sec as i64, 0)
        .single()
        .unwrap_or_else(chrono::Local::now);
    let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // `time.ctime` pads HOURS/MINUTES/SECONDS to two digits but NOT the day;
    // the space it leaves makes single-digit days render as "Jan  1" (two spaces).
    format!(
        "{} {} {:>2} {:02}:{:02}:{:02} {}",
        days[dt.weekday().num_days_from_sunday() as usize],
        months[dt.month0() as usize],
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.year()
    )
}

/**
 * Python line 2051: `(time.time() - mktime(strptime(created, "%Y-%m-%dT%H:%M:%SZ"))) / 86400`
 * inside a `try`, `age_days = 0` on any failure.
 */
pub fn age_days(created: &Option<Value>, now_sec: f64) -> f64 {
    let Some(Value::String(s)) = created else {
        return 0.0;
    };
    let ts = match chrono::DateTime::parse_from_rfc3339(s) {
        Ok(d) => d.timestamp() as f64,
        Err(_) => return 0.0,
    };
    (now_sec - ts) / SECONDS_PER_DAY as f64
}

/** `mark_*` saves in the Python (a side effect of the mutator); dry does not. */
pub fn persist(deps: &WorkerDeps, state: &FixState) {
    if !deps.dry {
        deps.save_fix_state(state);
    }
}

/** Merge only this PR's entry onto disk so parallel PR tasks do not clobber each other. */
pub fn persist_pr(deps: &WorkerDeps, c: &Ctx) {
    if !deps.dry {
        let pr_key = c.pr_num.to_string();
        let entry = c
            .fix_state
            .get(&c.repo)
            .and_then(|v| v.as_object())
            .and_then(|o| o.get(&pr_key));
        deps.save_fix_state_entry(&c.repo, &pr_key, entry);
    }
}

/**
 * `notify_skip_once` (485-495): the alert fires ONCE per PR+head_sha+reason.
 * The send comes BEFORE the flag is written (the Python's order).
 */
pub async fn notify_skip_once(deps: &WorkerDeps, c: &mut Ctx, reason: &str) -> bool {
    if was_skip_notified(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha) {
        return false;
    }
    if !deps.dry {
        deps.notify(
            &c.repo,
            c.pr_num,
            "skipped",
            &format!("⏭️ Skipped: {reason} — will not retry until the PR head changes"),
            "",
            &format!("https://github.com/{}/pull/{}", c.repo, c.pr_num),
        )
        .await;
    }
    mark_skip_notified(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), None);
    persist_pr(deps, c);
    true
}

/**
 * Record a failed attempt, and pin the PR once the same head has failed too
 * many times. Returns the attempt count so a caller can word its report line.
 */
pub async fn note_failure(deps: &WorkerDeps, c: &mut Ctx, label: &str) -> i64 {
    let attempts = bump_attempt(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    persist_pr(deps, c);
    deps.report.push(format!(
        "   🔁 {label} (attempt {attempts} at this SHA — retrying next tick)"
    ));
    attempts
}

/** Python line 2029/2103/2159: report the notify only when it actually sent. */
pub async fn report_skip_notice(deps: &WorkerDeps, c: &mut Ctx, reason: &str) {
    if notify_skip_once(deps, c, reason).await {
        deps.report.push(format!("   🔔 Skip notified: {reason}"));
    }
}

/** The post-push head re-fetch. Returns the fresh PR object or null. */
pub async fn refetch_head(deps: &WorkerDeps, c: &Ctx) -> Option<Value> {
    let res = deps
        .api
        .request(
            "GET",
            &format!("/repos/{}/pulls/{}", c.repo, c.pr_num),
            RequestOpts {
                token: Some(c.token.clone()),
                json: None,
                retries: None,
            },
        )
        .await;
    if res.status == 200 && res.data.is_object() {
        Some(res.data)
    } else {
        None
    }
}

/** A fresh sha counts only when the PR actually moved. */
pub fn moved_sha(pr: &Value, from: &str) -> Option<String> {
    let sha = pr
        .get("head")
        .and_then(|h| h.get("sha").and_then(|v| v.as_str()))
        .unwrap_or("");
    if !sha.is_empty() && sha != from {
        Some(sha.to_string())
    } else {
        None
    }
}

// ── CI + review memoisation ─────────────────────────────────────────────────

fn fix_entry<'a>(fix_state: &'a FixState, repo: &str, pr: &str) -> Option<&'a Value> {
    fix_state.get(repo).and_then(|v| v.as_object()).and_then(|o| o.get(pr))
}

fn pushed_fix(fix_state: &FixState, repo: &str, pr: &str, head_sha: &str) -> bool {
    let Some(e) = fix_entry(fix_state, repo, pr) else {
        return false;
    };
    e.get("sha").and_then(|v| v.as_str()) == Some(head_sha)
        && e.get("fix_commits").and_then(|v| v.as_i64()).unwrap_or(0) > 0
}

/** Keep the real-suite requirement for a pushed AI fix across gates and ticks. */
pub async fn check_head_ci(deps: &WorkerDeps, c: &Ctx) -> CiResult {
    let pushed_fix = pushed_fix(&c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    let expected: Vec<String> = if pushed_fix {
        EXPECTED_CI_CHECKS.iter().map(|s| (*s).to_string()).collect()
    } else {
        Vec::new()
    };
    let pat = deps.fetch_gh_token();
    crate::worker::pr::ci::check_ci_with_suite_requirement(
        deps.api.as_ref(),
        &c.token,
        &c.repo,
        &c.head_sha,
        &expected,
        &pat,
    )
    .await
}

/** The tick's CI verdict for this head, read at most once per (head, fix) pair. */
pub async fn head_ci_cached(deps: &WorkerDeps, c: &mut Ctx) -> CiResult {
    let pushed_fix = pushed_fix(&c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    let key = format!(
        "{}#{}@{}:{}",
        c.repo,
        c.pr_num,
        c.head_sha,
        if pushed_fix { "fix" } else { "plain" }
    );
    if let Some(hit) = c.ci_cache.get_or_insert_with(HashMap::new).get(&key).cloned() {
        return hit;
    }
    let pending = check_head_ci(deps, c).await;
    c.ci_cache.get_or_insert_with(HashMap::new).insert(key, pending.clone());
    pending
}

/** The plain CI verdict for this head, read at most once per tick. */
pub async fn ci_passed_cached(deps: &WorkerDeps, c: &mut Ctx) -> CiResult {
    let key = format!("{}#{}@{}", c.repo, c.pr_num, c.head_sha);
    if let Some(hit) = c.ci_passed_cache.get_or_insert_with(HashMap::new).get(&key).cloned() {
        return hit;
    }
    let pat = deps.fetch_gh_token();
    let pending = crate::worker::pr::ci::check_ci_passed(deps.api.as_ref(), &c.token, &c.repo, &c.head_sha, &pat).await;
    c.ci_passed_cache
        .get_or_insert_with(HashMap::new)
        .insert(key, pending.clone());
    pending
}

/** The review comment for this head, listed at most once per tick. */
pub async fn review_comment_cached(deps: &WorkerDeps, c: &mut Ctx) -> Option<String> {
    let key = format!("{}#{}@{}", c.repo, c.pr_num, c.head_sha);
    if let Some(hit) = c
        .review_cache
        .get_or_insert_with(HashMap::new)
        .get(&key)
        .cloned()
        .flatten()
    {
        return Some(hit);
    }
    let pending = find_review_comment(deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &c.head_sha).await;
    c.review_cache
        .get_or_insert_with(HashMap::new)
        .insert(key, pending.clone());
    pending
}
