//! `openSyncPr` — push the merged workdir as an `upstream-sync-<ts>` branch and
//! open a PR against the base branch.
//! Port of `legacy/worker/src/sync/openpr.ts`.

use crate::worker::git::{self, GitRunner, push_ref};
use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::sync::merge::{head, sha8, SYNC_PR_PREFIX};
use crate::worker::sync::types::OpenPrOpts;
use serde_json::json;

/// Python's `subprocess.run(..., timeout=60)`.
const CHECKOUT_TIMEOUT_SEC: u64 = 60;

/// Python's `time.strftime("%Y%m%d-%H%M%S")`, rendered in UTC.
fn sync_branch_stamp(epoch_sec: f64) -> String {
    use chrono::TimeZone;
    let dt = chrono::Utc
        .timestamp_opt(epoch_sec as i64, 0)
        .single()
        .unwrap_or_else(chrono::Utc::now);
    dt.format("%Y%m%d-%H%M%S").to_string()
}

/// `open_sync_pr(...)` — returns the PR number, or 0 on failure.
pub async fn open_sync_pr(
    run: &dyn GitRunner,
    api: &GitHubApi,
    token: &str,
    workdir: &str,
    fork: &str,
    parent: &str,
    base_branch: &str,
    upstream_branch: &str,
    upstream_sha: &str,
    merge_count: i64,
    divergence: i64,
    resolution: &str,
    opts: OpenPrOpts,
) -> u32 {
    let sync_branch = format!("{}{}", SYNC_PR_PREFIX, sync_branch_stamp(opts.now));
    let checkout = run(
        &vec![
            "checkout".to_string(),
            "-b".to_string(),
            sync_branch.clone(),
        ],
        Some(workdir),
        Some(CHECKOUT_TIMEOUT_SEC),
    );
    if checkout.code != 0 {
        return 0;
    }
    let pushed = push_ref(
        workdir,
        fork,
        "HEAD",
        &format!("refs/heads/{}", sync_branch),
        token,
        false,
        None,
        &opts.fetch_gh_token,
        Some(run),
    );
    if !pushed.ok {
        return 0;
    }

    let body = format!(
        "⬆️ Automated upstream sync from `{parent}` (branch `{upstream_branch}`).\n\
        \n\
        - upstream commits merged: **{merge_count}**\n\
        - fork-only commits preserved: **{divergence}**\n\
        - upstream tip: `{upstream_sha}`\n\
        - merge: {resolution}\n\
        \n\
        Opened by pr-queue-worker because `{base_branch}` is a protected branch, so the\\merge goes through the normal pipeline (PR-Agent review → AI fix → CI → approve → merge).\n\
        \n\
        Compare: https://github.com/{fork}/compare/{base_branch}...{parent}:{upstream_branch}",
    );
    let title = format!(
        "⬆️ upstream-sync: merge {}@{} into {}",
        parent,
        sha8(upstream_sha),
        base_branch,
    );
    let result = api
        .request(
            "POST",
            &format!("/repos/{fork}/pulls"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(json!({
                    "title": title,
                    "head": sync_branch,
                    "base": base_branch,
                    "body": body,
                })),
                ..Default::default()
            },
        )
        .await;
    if result.status == 200 || result.status == 201 {
        let n = result.data.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
        return n as u32;
    }
    0
}
