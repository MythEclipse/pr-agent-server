//! Fork discovery and upstream comparison — port of `legacy/worker/src/sync/repos.ts`.
//!
//! `list_installations` / `list_installation_repos` / `list_check_runs` are not
//! part of the sync cluster's TS sources (they live in `pr/scan.ts` / `pr/ci.ts`,
//! which are not yet ported to this crate), so they are reconstructed here on top
//! of `GitHubApi::request`.

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::sync::merge::SYNC_PR_PREFIX;
use crate::worker::sync::types::{ForkRepo, UpstreamInfo, UpstreamStatusOpts};
use serde_json::Value;

/// List the GitHub App's installations: `GET /app/installations`.
pub async fn list_installations(api: &GitHubApi) -> Result<Vec<Value>, String> {
    const PER_PAGE: u32 = 100;
    let mut out: Vec<Value> = Vec::new();
    for page in 1..=100u32 {
        let result = api
            .request(
                "GET",
                &format!("/app/installations?per_page={PER_PAGE}&page={page}"),
                RequestOpts::default(),
            )
            .await;
        if result.status != 200 {
            if page == 1 {
                return Err(format!("list installations failed: HTTP {}", result.status));
            }
            break;
        }
        let Some(arr) = result.data.as_array() else {
            break;
        };
        if arr.is_empty() {
            break;
        }
        out.extend(arr.iter().cloned());
        let should_break = match &result.link {
            Some(link) => !link.contains("rel=\"next\""),
            None => (arr.len() as u32) < PER_PAGE,
        };
        if should_break {
            break;
        }
    }
    Ok(out)
}

/// List an installation's repositories: `GET /installation/repositories`.
pub async fn list_installation_repos(api: &GitHubApi, token: &str) -> Result<Vec<Value>, String> {
    const PER_PAGE: u32 = 100;
    let mut out: Vec<Value> = Vec::new();
    for page in 1..=100u32 {
        let result = api
            .request(
                "GET",
                &format!("/installation/repositories?per_page={PER_PAGE}&page={page}"),
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        if result.status != 200 {
            if page == 1 {
                return Err(format!("list installation repos failed: HTTP {}", result.status));
            }
            break;
        }
        let Some(data) = result.data.as_object() else {
            break;
        };
        let batch = data
            .get("repositories")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if batch.is_empty() {
            break;
        }
        let batch_len = batch.len();
        out.extend(batch);
        let total = data.get("total_count").and_then(|v| v.as_i64()).unwrap_or(0);
        if total > 0 {
            if (out.len() as i64) >= total {
                break;
            }
        } else {
            let should_break = match &result.link {
                Some(link) => !link.contains("rel=\"next\""),
                None => (batch_len as u32) < PER_PAGE,
            };
            if should_break {
                break;
            }
        }
    }
    Ok(out)
}

/// `list_fork_repos()` — `[token, fork, parent, default_branch]` for every fork.
pub async fn list_fork_repos(api: &GitHubApi) -> Vec<ForkRepo> {
    let mut out: Vec<ForkRepo> = Vec::new();
    let Ok(installations) = list_installations(api).await else {
        return out;
    };
    for inst in installations {
        let Some(id) = inst.get("id").and_then(|v| v.as_i64()) else {
            continue;
        };
        // The mirror account is never synced: its repos are rewritten from the
        // primary every 30 minutes, so a sync push there is work thrown away.
        if !crate::support::owner_scope::installation_allowed(&inst) {
            continue;
        }
        let token = api.installation_token(id).await;
        if token.is_empty() {
            continue;
        }
        let Ok(list) = list_installation_repos(api, &token).await else {
            continue;
        };
        for r in list {
            if r.get("private").and_then(|v| v.as_bool()) == Some(true) {
                continue;
            }
            let full = r.get("full_name").and_then(|v| v.as_str()).unwrap_or("");
            if full.is_empty() || !crate::support::owner_scope::repo_allowed(full) {
                continue;
            }
            let is_fork = r.get("fork").and_then(|v| v.as_bool()).unwrap_or(false);
            if !is_fork {
                continue;
            }
            let meta_result = api
                .request(
                    "GET",
                    &format!("/repos/{full}"),
                    RequestOpts {
                        token: Some(token.clone()),
                        ..Default::default()
                    },
                )
                .await;
            let meta = &meta_result.data;
            let parent_full = meta
                .get("parent")
                .and_then(|v| v.as_object())
                .and_then(|p| p.get("full_name").and_then(|v| v.as_str()))
                .unwrap_or("");
            if meta_result.status != 200 || parent_full.is_empty() {
                continue;
            }
            let default_branch = meta.get("default_branch").and_then(|v| v.as_str()).unwrap_or("main");
            out.push(ForkRepo {
                token: token.clone(),
                fork: full.to_string(),
                parent: parent_full.to_string(),
                default_branch: default_branch.to_string(),
            });
        }
    }
    out
}

/// `int(data.get("ahead_by", 0))` — non-finite/absent becomes 0.
fn to_int(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok().map(|f| f.trunc() as i64).unwrap_or(0),
        Some(Value::Bool(b)) => {
            if *b {
                1
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// `upstream_status(...)` — `(merge_count, divergence, upstream_tip)` or None.
pub async fn upstream_status(
    api: &GitHubApi,
    token: &str,
    fork: &str,
    parent: &str,
    local_branch: &str,
    upstream_branch: &str,
    opts: UpstreamStatusOpts,
) -> Option<UpstreamInfo> {
    let owner = if parent.contains('/') {
        parent.split('/').next().unwrap_or(parent)
    } else {
        parent
    };
    let path = format!("/repos/{fork}/compare/{local_branch}...{owner}:{upstream_branch}");
    let mut result = api
        .request(
            "GET",
            &path,
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    // The PAT retry: on a non-200, retry once with the owner PAT.
    if result.status != 200 {
        if let Some(fetch_gh_token) = &opts.fetch_gh_token {
            let pat = (fetch_gh_token)();
            if !pat.is_empty() {
                result = api
                    .request(
                        "GET",
                        &path,
                        RequestOpts {
                            token: Some(pat),
                            ..Default::default()
                        },
                    )
                    .await;
            }
        }
    }
    let body = result.data.as_object()?;
    if result.status != 200 {
        return None;
    }
    let commits = body
        .get("commits")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut tip = commits
        .last()
        .and_then(|c| c.get("sha").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    if tip.is_empty() {
        let second = api
            .request(
                "GET",
                &format!("/repos/{parent}/commits/{upstream_branch}"),
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        if second.status == 200 {
            tip = second
                .data
                .get("sha")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
        }
    }
    let merge_count = to_int(body.get("ahead_by"));
    let divergence = to_int(body.get("behind_by"));
    Some((merge_count, divergence, tip))
}

/// `_sync_open_pr(...)` — number of an already-open upstream-sync PR targeting
/// `base_branch`, else 0. Throws (Err) on a non-200 or pagination runaway.
pub async fn sync_open_pr(api: &GitHubApi, token: &str, fork: &str, base_branch: &str) -> Result<u32, String> {
    for page in 1..=100 {
        let result = api
            .request(
                "GET",
                &format!("/repos/{fork}/pulls?state=open&per_page=50&page={page}"),
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        if result.status != 200 {
            return Err(format!(
                "Cannot confirm existing sync PRs for {fork} (HTTP {})",
                result.status
            ));
        }
        let prs = match result.data.as_array() {
            Some(prs) => prs,
            None => {
                return Err(format!(
                    "Cannot confirm existing sync PRs for {fork} (HTTP {})",
                    result.status
                ));
            }
        };
        for pr in prs {
            let head_ref = pr
                .get("head")
                .and_then(|h| h.as_object())
                .and_then(|h| h.get("ref").and_then(|v| v.as_str()))
                .unwrap_or("");
            let base_ref = pr
                .get("base")
                .and_then(|b| b.as_object())
                .and_then(|b| b.get("ref").and_then(|v| v.as_str()))
                .unwrap_or("");
            if head_ref.starts_with(SYNC_PR_PREFIX) && base_ref == base_branch {
                let n = pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
                if n > 0 {
                    return Ok(n as u32);
                }
            }
        }
        let _link_has_next = result
            .link
            .as_deref()
            .map(|l| l.contains("rel=\"next\""))
            .unwrap_or(false);
        let should_stop = prs.is_empty()
            || match &result.link {
                Some(link) => !link.contains("rel=\"next\""),
                None => prs.len() < 50,
            };
        if should_stop {
            return Ok(0);
        }
    }
    Err(format!(
        "Existing sync PR list for {fork} exceeded the pagination limit"
    ))
}
