// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * Read GitHub's COMBINED COMMIT STATUS for a head.
 *
 * WHY THE PAT FALLBACK EXISTS — measured, not assumed. `GET /commits/{sha}/status`
 * needs the `statuses` permission, and the App installation on this fleet has
 * exactly `checks`, `issues`, `contents`, `metadata`, `pull_requests`. So this
 * call could never succeed for the App, and the gate turned that into `unknown`.
 * The owner PAT carries the `repo` scope, which covers commit statuses, so it is
 * used as a second opinion rather than a retry.
 */

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::pr::ci::CiResult;

pub struct CommitStatusResult {
    pub count: i64,
    pub blocked: Option<CiResult>,
}

pub async fn check_commit_status(api: &GitHubApi, token: &str, repo: &str, sha: &str, pat: &str) -> CommitStatusResult {
    let unknown = |msg: String| CommitStatusResult {
        count: 0,
        blocked: Some(CiResult {
            ok: false,
            unknown: true,
            msg,
            ..Default::default()
        }),
    };
    let path = format!("/repos/{repo}/commits/{sha}/status");
    let mut res = api
        .request(
            "GET",
            &path,
            RequestOpts {
                token: Some(token.to_string()),
                json: None,
                retries: None,
            },
        )
        .await;
    let mut used_pat = false;
    // 401/403 is a PERMISSION answer, not a transient one: retrying the same
    // token changes nothing, and this is exactly the hole the PAT fills.
    if (res.status == 401 || res.status == 403) && !pat.is_empty() {
        let via_pat = api
            .request(
                "GET",
                &path,
                RequestOpts {
                    token: Some(pat.to_string()),
                    json: None,
                    retries: None,
                },
            )
            .await;
        if via_pat.status == 200 {
            res = via_pat;
            used_pat = true;
        } else {
            return unknown(format!(
                "⚠️ Commit status unavailable (HTTP {} as the App, HTTP {} as the owner PAT){}",
                res.status,
                via_pat.status,
                if res.status == 403 {
                    " — the App needs `statuses: read`"
                } else {
                    ""
                }
            ));
        }
    }
    if res.status != 200 {
        return unknown(format!(
            "⚠️ Commit status unavailable (HTTP {}){}",
            res.status,
            if res.status == 403 {
                " — the App needs `statuses: read`, and no owner PAT was available"
            } else {
                ""
            }
        ));
    }
    // GITHUB'S COMBINED STATE HAS FOUR VALUES, NOT THREE.
    if !res.data.is_object()
        || !res.data.get("statuses").map(|v| v.is_array()).unwrap_or(false)
        || !["pending", "success", "failure", "error"]
            .contains(&res.data.get("state").and_then(|v| v.as_str()).unwrap_or(""))
    {
        return unknown("⚠️ Invalid combined commit status — not merging".to_string());
    }
    let _used_pat = used_pat;
    let count = res.data.get("total_count").and_then(|v| v.as_i64()).unwrap_or_else(|| {
        res.data
            .get("statuses")
            .and_then(|v| v.as_array())
            .map(|a| a.len() as i64)
            .unwrap_or(0)
    });
    if count == 0 {
        return CommitStatusResult {
            count: 0,
            blocked: None,
        }; // GitHub reports pending when no contexts exist.
    }
    let state = res.data.get("state").and_then(|v| v.as_str()).unwrap_or("");
    if state == "success" {
        return CommitStatusResult { count, blocked: None };
    }
    let names: String = res
        .data
        .get("statuses")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|s| s.get("state").and_then(|v| v.as_str()) != Some("success"))
                .take(3)
                .filter_map(|s| s.get("context").and_then(|v| v.as_str()).map(str::to_string))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| "commit status contexts".to_string());
    let names = if names.is_empty() {
        "commit status contexts"
    } else {
        &names
    };
    let blocked = if state == "failure" || state == "error" {
        Some(CiResult {
            ok: false,
            msg: format!("CI FAILED: {names}"),
            ..Default::default()
        })
    } else {
        Some(CiResult {
            ok: false,
            pending: true,
            msg: format!("CI pending: {names}"),
            ..Default::default()
        })
    };
    CommitStatusResult { count, blocked }
}
