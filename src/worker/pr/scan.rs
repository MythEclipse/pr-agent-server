//! Open-PR fan-out — port of `legacy/worker/src/pr/scan.ts`
//! (`scripts/pr-queue-worker.py` lines 301-316, `gather_open_prs`).
//!
//! The worker asks GitHub which installations the App is on, then for each
//! installation which repositories it can see, then for the open PRs of each
//! repository. Each PR is returned with the installation token that can act on
//! it, because every later step (comment, review, close, merge) reuses that
//! token.
//!
//! The types here are structural: `GitHubApi` satisfies `GhClient` so production
//! wiring is unchanged while the fan-out rules stay testable.

use futures::stream::{self, StreamExt};
use serde_json::Value;

use crate::worker::deps::WorkerDeps;
use crate::worker::github::{GitHubApi, RequestOpts};

const SCAN_REPO_CONCURRENCY: usize = 8;

/// `GhClient` plus the token minting `gather_open_prs` needs.
#[allow(async_fn_in_trait)]
pub trait GhClient {
    async fn request(&self, method: &str, path: &str, opts: RequestOpts) -> crate::worker::github::GhResult;
    async fn installation_token(&self, install_id: i64) -> String;
}

impl GhClient for GitHubApi {
    async fn request(&self, method: &str, path: &str, opts: RequestOpts) -> crate::worker::github::GhResult {
        self.request(method, path, opts).await
    }
    async fn installation_token(&self, install_id: i64) -> String {
        self.installation_token(install_id).await
    }
}

/// Python's `(token, repo_full, pr)` triple, as an object.
#[derive(Clone, Debug)]
pub struct OpenPr {
    pub token: String,
    pub repo: String,
    pub pr: Option<Value>,
}

/// GitHub's page size ceiling for these endpoints.
const PER_PAGE: u32 = 100;

/// Read every page of an `installation/repositories` listing.
///
/// Pagination is by `page`; the loop stops when a page returns nothing or when
/// the accumulated count reaches `total_count` (whichever comes first, so a
/// server that ignores `page` cannot loop forever).
async fn list_installation_repos(api: &GitHubApi, token: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for page in 1..=100u32 {
        let res = api
            .request(
                "GET",
                &format!("/installation/repositories?per_page={PER_PAGE}&page={page}"),
                RequestOpts {
                    token: Some(token.to_string()),
                    json: None,
                    retries: None,
                },
            )
            .await;
        if res.status != 200 {
            break;
        }
        let data = match res.data.as_object() {
            Some(d) => d,
            None => break,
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
            let should_break = match &res.link {
                Some(link) => !link.contains("rel=\"next\""),
                None => (batch_len as u32) < PER_PAGE,
            };
            if should_break {
                break;
            }
        }
    }
    out
}

/// Read every page of an open-PR listing for one repo.
async fn list_open_prs(api: &GitHubApi, token: &str, full_name: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for page in 1..=100u32 {
        let res = api
            .request(
                "GET",
                &format!("/repos/{full_name}/pulls?state=open&per_page={PER_PAGE}&page={page}&sort=updated"),
                RequestOpts {
                    token: Some(token.to_string()),
                    json: None,
                    retries: None,
                },
            )
            .await;
        let Some(arr) = res.data.as_array() else {
            break;
        };
        out.extend(arr.iter().cloned());
        if (arr.len() as u32) < PER_PAGE {
            break;
        }
        if let Some(link) = &res.link {
            if !link.contains("rel=\"next\"") {
                break;
            }
        }
    }
    out
}

/// Follow every installation page; Link takes precedence over page length.
async fn list_installations(api: &GitHubApi) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for page in 1..=100u32 {
        let res = api
            .request(
                "GET",
                &format!("/app/installations?per_page={PER_PAGE}&page={page}"),
                RequestOpts {
                    token: None,
                    json: None,
                    retries: None,
                },
            )
            .await;
        if res.status != 200 {
            break;
        }
        let Some(arr) = res.data.as_array() else {
            break;
        };
        if arr.is_empty() {
            break;
        }
        out.extend(arr.iter().cloned());
        let should_break = match &res.link {
            Some(link) => !link.contains("rel=\"next\""),
            None => (arr.len() as u32) < PER_PAGE,
        };
        if should_break {
            break;
        }
    }
    out
}

/// Python `gather_open_prs()` (lines 301-316).
///
/// `GET /app/installations` → per installation
/// `GET /installation/repositories` → `GET /repos/{full}/pulls?state=open&per_page=20&sort=updated`.
///
/// Two filters are load-bearing, both copied exactly:
///   - an installation whose token is empty is skipped: a failed token mint
///     would otherwise produce calls that all 401 and look like a repo with no
///     PRs;
///   - a pulls body that is not an array contributes nothing: a rate-limit or
///     404 object is not "zero PRs".
pub async fn gather_open_prs(deps: &WorkerDeps) -> Vec<OpenPr> {
    let mut results: Vec<OpenPr> = Vec::new();
    let installs = list_installations(&deps.api).await;
    for inst in installs {
        let id = inst.as_object().and_then(|o| o.get("id").and_then(|v| v.as_i64()));
        let Some(id) = id else {
            continue;
        };
        if !crate::support::owner_scope::installation_allowed(&inst) {
            continue; // the mirror account is never reviewed
        }
        let token = deps.api.installation_token(id).await;
        if token.is_empty() {
            continue; // Python lines 308-309
        }
        let list = list_installation_repos(&deps.api, &token).await;
        let repo_names: Vec<String> = list
            .into_iter()
            .filter_map(|repo| {
                let obj = repo.as_object()?;
                if obj.get("private").and_then(|v| v.as_bool()) == Some(true) {
                    return None;
                }
                obj.get("full_name")
                    .and_then(|v| v.as_str())
                    .filter(|full| crate::support::owner_scope::repo_allowed(full))
                    .map(str::to_string)
            })
            .collect();
        let per_repo: Vec<(String, Vec<Value>)> = stream::iter(repo_names)
            .map(|full_name| {
                let api = deps.api.clone();
                let token = token.clone();
                async move {
                    let prs = list_open_prs(&api, &token, &full_name).await;
                    (full_name, prs)
                }
            })
            .buffer_unordered(SCAN_REPO_CONCURRENCY)
            .collect()
            .await;
        for (full_name, prs) in per_repo {
            for pr in prs {
                results.push(OpenPr {
                    token: token.clone(),
                    repo: full_name.clone(),
                    pr: Some(pr),
                });
            }
        }
    }
    results
}
