// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * Disposition closes for PRs the worker cannot carry any further: empty diffs
 * (already superseded by the base branch) and reviews that stayed unsafe for
 * too long at one head SHA.
 *
 * ORDER IS LOAD-BEARING, matching `./ci::close_stale_ci_pr` and
 * `./pins::close_toolchain_pr`: post the explanatory comment FIRST, best-effort,
 * then PATCH the PR closed regardless of whether the comment landed. The
 * comment is the only record of why the worker closed the PR.
 */

use serde_json::json;

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::pr::ci::CloseResult;
use crate::worker::pr::context::SAFETY_GATE_CLOSE_ATTEMPTS;

async fn comment_and_close(api: &GitHubApi, token: &str, repo: &str, pr: i64, body: String) -> CloseResult {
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

pub async fn close_empty_pr(api: &GitHubApi, token: &str, repo: &str, pr: i64) -> CloseResult {
    let body = "⛔ Auto-closed by PR Queue Worker — **no reviewable code changes**.\n\n\
        PR-Agent reported `No reviewable code changes found` and GitHub confirms this PR \
        has no changed files against its base branch. The change is already in the base \
        branch (or the PR was opened against the wrong base), so there is nothing left \
        to review, repair or merge.\n\n\
        If this change is still needed, push the intended commits onto the branch against \
        the current base and re-open the PR, or open a fresh one.";
    comment_and_close(api, token, repo, pr, body.to_string()).await
}

pub async fn close_blocked_review_pr(
    api: &GitHubApi,
    token: &str,
    repo: &str,
    pr: i64,
    score: i64,
    reasons: &[String],
) -> CloseResult {
    let reasons = reasons.iter().map(|r| format!("- {r}")).collect::<Vec<_>>().join("\n");
    let body = format!(
        "⛔ Auto-closed by PR Queue Worker — **unresolved review blockers**.\n\n\
        PR-Agent still scores this head {score}/10 after {SAFETY_GATE_CLOSE_ATTEMPTS} \
        safety-gate attempts at the same commit (~1 hour), so the worker could not \
        auto-fix it and will not merge blocked code:\n\
        {reasons}\n\n\
        To land this change, address the review findings and push a new commit (or open a \
        fresh PR against the current base), then re-open the PR for another review."
    );
    comment_and_close(api, token, repo, pr, body).await
}
