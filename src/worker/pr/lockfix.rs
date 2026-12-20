// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * Lockfile pre-fixes for trivial (dependabot) PRs — port of
 * `scripts/pr-queue-worker.py` lines 589-597 (`is_trivial_pr`) and the clone /
 * workdir lifecycle shared with the relock flow.
 *
 * FOUR INVARIANTS (from the TS):
 * 1. TRUNCATION WIDTHS DIFFER PER SITE and are carried individually.
 * 2. CREDENTIALS ARE REDACTED OUT OF EVERY SUMMARY via `reportable`.
 * 3. EVERY EXIT PATH REMOVES THE WORKDIR.
 * 4. NO MODULE-SCOPE EFFECTS: `process.env` and the filesystem are reached only
 *    through the injected `deps`.
 *
 * The `Workdirs` type and the real filesystem implementation live in
 * `crate::worker::deps`; this module re-exports them and adds the lockfix
 * helpers (`head`, `reportable`, `clone_pr`, `is_trivial_pr`).
 */

use crate::worker::deps::{self, Workdirs};
use crate::worker::git::{self, set_bot_identity};
use crate::worker::github::GitHubApi;
use crate::worker::pr::managers;
use crate::worker::pr::relock;

/// Parent of all three workdirs (Python `TMP_BASE`).
pub const TMP_BASE: &str = deps::TMP_BASE;

/// How old a workdir must be before the sweep will touch it.
pub const SWEEP_MIN_AGE_HOURS: u64 = deps::SWEEP_MIN_AGE_HOURS;
/// Prompt-audit keep window.
pub const PROMPT_AUDIT_KEEP_DAYS: u64 = deps::PROMPT_AUDIT_KEEP_DAYS;

pub use deps::{sweep_prompt_audits, sweep_stale_workdirs, workdir_pr_key};
pub use managers::{PackageManager, detect_package_managers};
pub use relock::{fix_bun_lock, fix_lockfile, fix_uv_lock};

const CLONE_TIMEOUT_SEC: u64 = 60;

/**
 * Python's `err[:n]`, by CODE POINT.
 *
 * `String::slice` counts UTF-8 bytes, so an emoji on the boundary is cut in
 * half and renders as U+FFFD. Exported because `autofix.rs` needs the same
 * semantics for its `[:200]` / `[:300]` summaries.
 */
pub fn head(text: &str, n: usize) -> String {
    let points: Vec<char> = text.chars().collect();
    if points.len() <= n {
        text.to_string()
    } else {
        points.into_iter().take(n).collect()
    }
}

/**
 * The single door between a command's output and a reported summary. Narrow by
 * design: only http(s) URL userinfo is rewritten.
 */
pub fn reportable(text: &str) -> String {
    git::redact_credentials(text)
}

/// The credentialed clone URL — byte-identical to `git.ts`'s private spelling.
fn credential_url(token: &str, repo: &str) -> String {
    crate::worker::git::credential_url(token, repo)
}

/**
 * The clone, returning the RESULT rather than a boolean.
 *
 * Same order as the Python (`clone`, url, dir, THEN `--branch`/`--depth`),
 * same 60s budget, same post-clone bot identity. `depth: None` omits the flag.
 */
pub fn clone_pr(
    deps: &crate::worker::deps::WorkerDeps,
    repo: &str,
    branch: &str,
    token: &str,
    workdir: &str,
    depth: Option<u32>,
) -> git::GitResult {
    let mut args = vec![
        "clone".to_string(),
        credential_url(token, repo),
        workdir.to_string(),
        "--branch".to_string(),
        branch.to_string(),
    ];
    if let Some(d) = depth {
        args.push("--depth".to_string());
        args.push(d.to_string());
    }
    let r = deps.run(&args, None, Some(CLONE_TIMEOUT_SEC));
    if r.code == 0 {
        set_bot_identity(workdir, None);
    }
    r
}

/**
 * The real `Workdirs`, on node:fs — re-exported from `deps` for callers that
 * imported it from `./lockfix` in the TS. Kept as a re-export so the type is
 * the single canonical one.
 */
pub type WorkdirsReExport = Workdirs;

/**
 * Python's `is_trivial_pr(title, author)` (lines 589-597).
 *
 * Matching is a SUBSTRING test against the LOWERCASED title. `author` is
 * deliberately unused (the Python never reads it); it stays in the signature
 * because the pipeline calls it with an author.
 */
pub fn is_trivial_pr(title: &str, _author: &str) -> bool {
    const TRIVIAL_TITLE_KEYWORDS: &[&str] = &[
        "dependabot",
        "update",
        "bump",
        "chore(deps)",
        "pin dependencies",
        "update version",
        "docs:",
        "readme",
        "changelog",
    ];
    let title_lower = title.to_lowercase();
    TRIVIAL_TITLE_KEYWORDS.iter().any(|kw| title_lower.contains(kw))
}

/**
 * True when the repo tree at `sha` holds a `bun.lock` or `bun.lockb`.
 *
 * Delegates to `detect_package_managers`, so its failure mode and its notion of
 * "is a lockfile" cannot drift from the dispatcher's.
 */
pub async fn repo_has_bun_lock(api: &GitHubApi, token: &str, repo: &str, sha: &str) -> bool {
    managers::detect_package_managers(api, token, repo, sha)
        .await
        .iter()
        .any(|pm| pm.id == "bun")
}
