// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * CI gate + stale-CI close — port of `scripts/pr-queue-worker.py` lines
 * 395-406 (`check_ci_passed`) and 564-580 (`close_stale_ci_pr`), plus the
 * `STALE_CI_CLOSE_DAYS` constant from line 586.
 *
 * MESSAGE STRINGS ARE THE CONTRACT. They are interpolated into the report
 * buffer and into the close comment, and the worker's own logic branches on
 * substrings of them (`"typecheck" in ci_msg` at Python line 1958 drives the
 * bun.lock / uv.lock pre-fix). Rewording, re-punctuating or re-ordering any of
 * them silently changes behaviour, so they are transcribed byte for byte.
 */

use serde_json::{Value, json};

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::pr::commit_status::check_commit_status;
use crate::worker::pr::workflows::has_configured_pr_workflow;

pub const STALE_CI_CLOSE_DAYS: u64 = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CiResult {
    pub ok: bool,
    pub msg: String,
    pub unknown: bool,
    pub pending: bool,
}

pub struct CloseResult {
    pub status: u16,
    pub comment_status: u16,
}

const NAME_CAP: usize = 3;

fn join_names(checks: &[Value]) -> String {
    checks
        .iter()
        .take(NAME_CAP)
        .map(|c| {
            c.as_object()
                .and_then(|o| o.get("name").and_then(|v| v.as_str()))
                .unwrap_or("undefined")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub const SELF_CHECK_NAMES: &[&str] = &["Auto-merge dependency PR", "Dependabot auto-merge"];

/// Owning GitHub App slug of a check run. GitHub's REST payload nests it as
/// `app.slug`; a bare string is accepted for stubbed/legacy payloads.
pub fn check_app_slug(check: &Value) -> Option<&str> {
    let app = check.as_object()?.get("app")?;
    app.as_str()
        .or_else(|| app.get("slug").and_then(|v| v.as_str()))
}

pub fn is_self_check(check: &Value) -> bool {
    SELF_CHECK_NAMES.contains(
        &check
            .as_object()
            .and_then(|o| o.get("name").and_then(|v| v.as_str()))
            .unwrap_or(""),
    )
}

const PASSED_CONCLUSIONS: &[&str] = &["success", "neutral", "skipped"];

const CHECK_PAGE_SIZE: u32 = 100;
const MAX_CHECK_PAGES: u32 = 10;

pub async fn list_check_runs(api: &GitHubApi, token: &str, repo: &str, sha: &str) -> (u16, Vec<Value>, bool) {
    let mut runs: Vec<Value> = Vec::new();
    let mut status: u16 = 200;
    let mut last_total: Option<i64> = None;
    for page in 1..=MAX_CHECK_PAGES {
        let res = api
            .request(
                "GET",
                &format!("/repos/{repo}/commits/{sha}/check-runs?per_page={CHECK_PAGE_SIZE}&page={page}"),
                RequestOpts {
                    token: Some(token.to_string()),
                    json: None,
                    retries: None,
                },
            )
            .await;
        status = res.status;
        if status != 200 {
            return (status, runs.clone(), false);
        }
        let Some(body) = res.data.as_object() else {
            return (status, runs.clone(), false);
        };
        let Some(page_runs) = body.get("check_runs").and_then(|v| v.as_array()) else {
            return (status, runs.clone(), false);
        };
        runs.extend(page_runs.iter().cloned());
        let total = body.get("total_count").and_then(|v| v.as_i64());
        if let Some(total) = total {
            if (runs.len() as i64) >= total {
                return (status, runs.clone(), true);
            }
        }
        if page_runs.is_empty() {
            let seen = runs.len() as i64;
            return (status, runs, total.map_or(true, |t| seen >= t));
        }
        if total.is_none() && (page_runs.len() as u32) < CHECK_PAGE_SIZE {
            return (status, runs.clone(), true);
        }
        last_total = total;
    }
    let total = last_total;
    let seen = runs.len() as i64;
    (status, runs, total.map_or(false, |t| seen >= t))
}

pub async fn check_ci_passed(api: &GitHubApi, token: &str, repo: &str, sha: &str, pat: &str) -> CiResult {
    let (status, all, complete) = list_check_runs(api, token, repo, sha).await;
    let checks: Vec<Value> = all.iter().filter(|c| !is_self_check(c)).cloned().collect();
    if all.is_empty() && status != 200 {
        return CiResult {
            ok: false,
            unknown: true,
            msg: format!("⚠️ CI status unavailable (HTTP {status})"),
            ..Default::default()
        };
    }
    let failed: Vec<Value> = checks
        .iter()
        .filter(|c| {
            c.as_object().and_then(|o| o.get("status").and_then(|v| v.as_str())) == Some("completed")
                && !PASSED_CONCLUSIONS.contains(
                    &c.as_object()
                        .and_then(|o| o.get("conclusion").and_then(|v| v.as_str()))
                        .unwrap_or(""),
                )
        })
        .cloned()
        .collect();
    if !failed.is_empty() {
        return CiResult {
            ok: false,
            msg: format!("CI FAILED: {}", join_names(&failed)),
            ..Default::default()
        };
    }
    let pending: Vec<Value> = checks
        .iter()
        .filter(|c| c.as_object().and_then(|o| o.get("status").and_then(|v| v.as_str())) != Some("completed"))
        .cloned()
        .collect();
    if !pending.is_empty() {
        return CiResult {
            ok: false,
            pending: true,
            msg: format!("CI pending: {}", join_names(&pending)),
            ..Default::default()
        };
    }
    if !complete {
        return CiResult {
            ok: false,
            unknown: true,
            msg: format!(
                "⚠️ CI partially read ({} checks seen) — not merging on an incomplete list",
                checks.len()
            ),
            ..Default::default()
        };
    }
    let legacy = check_commit_status(api, token, repo, sha, pat).await;
    if let Some(blocked) = legacy.blocked {
        return blocked;
    }
    if checks.is_empty() && legacy.count == 0 {
        let msg = if all.is_empty() {
            "✅ No test CI configured (only this worker's own merge job) — skipping CI gate"
        } else {
            "✅ No CI configured — skipping CI gate"
        };
        return CiResult {
            ok: true,
            msg: msg.to_string(),
            ..Default::default()
        };
    }
    CiResult {
        ok: true,
        msg: format!("✅ {} checks green", checks.len() + legacy.count as usize),
        ..Default::default()
    }
}

pub async fn check_ci_with_suite_requirement(
    api: &GitHubApi,
    token: &str,
    repo: &str,
    sha: &str,
    expected_checks: &[String],
    pat: &str,
) -> CiResult {
    let result = check_ci_passed(api, token, repo, sha, pat).await;
    if !result.ok || expected_checks.is_empty() {
        return result;
    }
    let (status, runs, complete) = list_check_runs(api, token, repo, sha).await;
    if status != 200 || !complete {
        return CiResult {
            ok: false,
            unknown: true,
            msg: "⚠️ Could not confirm a real CI run on this head (check list incomplete) — not merging".to_string(),
            ..Default::default()
        };
    }
    let real: Vec<Value> = runs.iter().filter(|c| !is_self_check(c)).cloned().collect();
    let names: std::collections::HashSet<String> = real
        .iter()
        .filter_map(|c| {
            c.as_object()
                .and_then(|o| o.get("name").and_then(|v| v.as_str()))
                .map(str::to_string)
        })
        .collect();
    if expected_checks.iter().any(|name| names.contains(name)) {
        return result;
    }
    if real
        .iter()
        .any(|c| check_app_slug(c) == Some("github-actions"))
    {
        return result;
    }
    let names_vec: Vec<String> = names.into_iter().collect();
    let joined = if names_vec.is_empty() {
        "nothing".to_string()
    } else {
        names_vec.join(", ")
    };
    let has_wf = has_configured_pr_workflow(api, token, repo, sha, pat, SELF_CHECK_NAMES).await;
    if has_wf == "no" {
        return result;
    }
    CiResult {
        ok: false,
        unknown: true,
        msg: format!("⚠️ No real CI ran on this head (only: {joined}) — likely a [skip ci] commit"),
        ..Default::default()
    }
}

/**
 * Python `close_stale_ci_pr(token, repo_full, pr_num, title, ci_msg)`
 * (lines 564-580).
 *
 * ORDER IS LOAD-BEARING: the comment is posted BEFORE the PR is closed, and the
 * comment is best-effort — Python assigns the comment result and both call
 * sites discard it, so the close happens regardless of whether the comment
 * landed. The comment still goes first because it is the only record of WHY
 * the PR was closed.
 */
pub async fn close_stale_ci_pr(
    api: &GitHubApi,
    token: &str,
    repo: &str,
    pr: i64,
    _title: &str,
    ci_msg: &str,
) -> CloseResult {
    let body = format!(
        "⛔ Auto-closed by PR Queue Worker — **stale failing CI**.\\n\\n\
        This PR is {STALE_CI_CLOSE_DAYS}+ days old and CI is failing: \
        `{ci_msg}`. It will not be merged while CI is failing. The worker would otherwise \
        wait on it forever.\\n\\n\
        To continue this change, re-open the PR and fix CI, or open a new PR that passes."
    );
    let comment = api
        .request(
            "POST",
            &format!("/repos/{repo}/issues/{pr}/comments"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(json!({ "body": body })),
                retries: None,
            },
        )
        .await;
    // Python line 579: the close is NOT conditional on the comment succeeding.
    let closed = api
        .request(
            "PATCH",
            &format!("/repos/{repo}/pulls/{pr}"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(json!({ "state": "closed" })),
                retries: None,
            },
        )
        .await;
    CloseResult {
        status: closed.status,
        comment_status: comment.status,
    }
}
