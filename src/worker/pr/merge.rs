//! Approve + merge actions — port of `scripts/pr-queue-worker.py` lines
//! 455-458 (`approve_pr`) and 460-470 (`merge_pr`).
//!
//! THE 403 RETRY IS THE WHOLE POINT OF `merge_pr`. A GitHub App without the
//! `workflows` permission cannot merge a PR that touches `.github/workflows/*`,
//! and merging such a PR *is* a push of those files — so the App gets a 403 on a
//! PR the owner could merge. The fix is to retry the same PUT as the owner (a
//! `gh` CLI PAT), and to REPORT THAT RESULT rather than the first one.
//!
//! Both functions return the HTTP status VERBATIM and do not throw — the reason
//! is a property of the injected client.

use crate::worker::github::{GitHubApi, RequestOpts};
use serde_json::Value;

pub type MergeStatus = u16;

/** Python's `(status, data)` pair from `merge_pr`, as an object. */
pub struct MergeResult {
    pub status: u16,
    pub data: Value,
}

/** The one thing `merge_pr` needs from the outside world. */
pub struct MergeDeps {
    /** Python `_fetch_gh_token()` (lines 599-605). `""` means "no PAT". */
    pub fetch_gh_token: Box<dyn Fn() -> String + Send + Sync>,
}

/**
 * Python `approve_pr(token, repo_full, pr_num)` (lines 455-458).
 *
 * The body is transcribed verbatim, emoji and period included: it lands on a
 * public PR as an approval comment. Pin the review to the checked commit so a
 * concurrent push cannot receive an approval based on the previous head's review.
 */
pub async fn approve_pr(api: &GitHubApi, token: &str, repo: &str, pr: i64, sha: &str) -> u16 {
    let res = api
        .request(
            "POST",
            &format!("/repos/{repo}/pulls/{pr}/reviews"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(serde_json::json!({
                    "event": "APPROVE",
                    "body": "✅ Auto-approved by PR Queue Worker.",
                    "commit_id": sha
                })),
                retries: None,
            },
        )
        .await;
    res.status // Python line 458
}

/**
 * Python `merge_pr(token, repo_full, pr_num, sha)` (lines 460-470).
 *
 * `sha` is the head sha, sent as a pre-merge condition: GitHub refuses the merge
 * if the head moved. `merge_method: "merge"` keeps a merge commit.
 *
 * ONLY 403 is retried. A 405 (not mergeable) and a 409 (head moved) are
 * definitive answers that the owner PAT would receive identically.
 */
pub async fn merge_pr(deps: &MergeDeps, api: &GitHubApi, token: &str, repo: &str, pr: i64, sha: &str) -> MergeResult {
    let path = format!("/repos/{repo}/pulls/{pr}/merge");
    // Key order is the Python dict's (line 461).
    let json = serde_json::json!({
        "commit_title": format!("Auto-merge PR #{pr}"),
        "merge_method": "merge",
        "sha": sha
    });

    // THE PAT IS PREFERRED, NOT JUST A 403 FALLBACK.
    //
    // A merge performed with an App installation token does NOT fire the
    // resulting `push` event. Merging with a user PAT does fire `push`, so the
    // deploy runs. That is why the PAT is tried first.
    let pat = (deps.fetch_gh_token)();
    if !pat.is_empty() {
        let via_pat = api
            .request(
                "PUT",
                &path,
                RequestOpts {
                    token: Some(pat.clone()),
                    json: Some(json.clone()),
                    retries: None,
                },
            )
            .await;
        // A PAT that is merely unauthorised (401/403) or lacks private-repo
        // visibility (404) falls through to the App; anything else is a real
        // answer and is returned as-is.
        if via_pat.status != 401 && via_pat.status != 403 && via_pat.status != 404 {
            return MergeResult {
                status: via_pat.status,
                data: via_pat.data,
            };
        }
        eprintln!(
            "[merge] {repo}#{pr}: PAT merge returned HTTP {} — falling back to the App token, whose push will NOT trigger workflows",
            via_pat.status
        );
    }

    let first = api
        .request(
            "PUT",
            &path,
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(json),
                retries: None,
            },
        )
        .await;
    if pat.is_empty() && first.status == 403 {
        eprintln!(
            "[merge] {repo}#{pr}: HTTP {} and `gh auth token` returned nothing — the owner retry did not run, so this is the App's refusal alone",
            first.status
        );
    }
    MergeResult {
        status: first.status,
        data: first.data,
    }
}
