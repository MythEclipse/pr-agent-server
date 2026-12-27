//! Every repo this token owns, read across pages.
//! Ported from `legacy/worker/src/ops/repoList.ts`.

use crate::worker::github::{GitHubApi, RequestOpts};

pub struct RepoInfo {
    pub full_name: String,
}

pub struct RepoList {
    pub ok: bool,
    pub status: u16,
    pub repos: Vec<RepoInfo>,
}

/// GitHub's maximum page size for this endpoint.
const REPO_PAGE_SIZE: u64 = 100;

/// Hard stop: 20 pages is 2000 repos.
const REPO_MAX_PAGES: u64 = 20;

pub async fn list_all_owned_repos(api: &GitHubApi, token: &str) -> RepoList {
    let mut repos: Vec<RepoInfo> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for page in 1..=REPO_MAX_PAGES {
        let res = api
            .request(
                "GET",
                &format!("/user/repos?affiliation=owner&per_page={REPO_PAGE_SIZE}&page={page}&sort=full_name"),
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        if res.status != 200 || !res.data.is_array() {
            return RepoList {
                ok: false,
                status: res.status,
                repos,
            };
        }
        let rows = res.data.as_array().unwrap();
        for row in rows {
            if let Some(repo) = to_owned_repo(row) {
                // Deduping by name keeps a repo created between two page
                // requests from shifting into a double sync.
                if seen.insert(repo.full_name.clone()) {
                    repos.push(repo);
                }
            }
        }
        if rows.len() < REPO_PAGE_SIZE as usize {
            return RepoList {
                ok: true,
                status: 200,
                repos,
            };
        }
    }
    // The cap ended the walk, so the list is whole only if it happens to be
    // exactly REPO_MAX_PAGES * REPO_PAGE_SIZE long — which cannot be proven.
    RepoList {
        ok: false,
        status: 200,
        repos,
    }
}

/// A listing row -> `RepoInfo`, or `None` when the row cannot be acted on.
/// Private, archived and disabled repos are dropped here, at the edge.
pub fn to_owned_repo(row: &serde_json::Value) -> Option<RepoInfo> {
    let full_name = row.get("full_name").and_then(|v| v.as_str())?;
    if full_name.is_empty() {
        return None;
    }
    if row.get("private") == Some(&serde_json::Value::Bool(true))
        || row.get("archived") == Some(&serde_json::Value::Bool(true))
        || row.get("disabled") == Some(&serde_json::Value::Bool(true))
    {
        return None;
    }
    Some(RepoInfo {
        full_name: full_name.to_string(),
    })
}
