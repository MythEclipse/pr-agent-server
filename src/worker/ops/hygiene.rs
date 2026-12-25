//! Branch and PR hygiene for the branches this worker owns.
//! Ported from `legacy/worker/src/ops/hygiene.ts`.

use crate::worker::github::{GitHubApi, RequestOpts};

#[derive(Clone)]
pub struct OpenPr {
    number: i64,
    ref_: String,
    #[allow(dead_code)]
    sha: String,
    title: String,
    created_at: String,
}

pub struct HygieneResult {
    pub lines: Vec<String>,
    pub closed: usize,
    pub deleted: usize,
}

/// The package a bump PR is about, from the title this worker writes
/// (`fix(deps): bump <pkg> to <version> …`).
pub fn package_from_title(title: &str) -> Option<String> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"bump (\S+) to (\S+)").unwrap());
    RE.captures(title)
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
}

/// Pick the PRs that a newer PR for the same package has superseded.
/// Newest wins, by creation time. Returns the ones to close, never the winner.
pub fn superseded_prs(prs: &[OpenPr]) -> Vec<OpenPr> {
    let mut by_package: std::collections::HashMap<String, Vec<OpenPr>> = std::collections::HashMap::new();
    for pr in prs {
        let Some(pkg) = package_from_title(&pr.title) else {
            continue;
        };
        by_package.entry(pkg).or_default().push((*pr).clone());
    }
    let mut losers: Vec<OpenPr> = Vec::new();
    for list in by_package.values() {
        if list.len() < 2 {
            continue;
        }
        let mut sorted = list.clone();
        sorted.sort_by(|a, b| {
            parse_when(&b.created_at)
                .cmp(&parse_when(&a.created_at))
                .then_with(|| b.number.cmp(&a.number))
        });
        losers.extend(sorted.iter().skip(1).cloned());
    }
    losers
}

fn parse_when(created_at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .map(|dt| dt.timestamp())
        .unwrap_or(0)
}

pub async fn run_hygiene(
    api: &GitHubApi,
    token: &str,
    repos: &[String],
    dry: bool,
    _log: &(dyn Fn(String) + Send + Sync),
) -> HygieneResult {
    const PREFIX: &str = "fix/vuln-";
    let mut lines: Vec<String> = Vec::new();
    let mut closed: usize = 0;
    let mut deleted: usize = 0;

    for repo in repos {
        let pulls = api
            .request(
                "GET",
                &format!("/repos/{repo}/pulls?state=open&per_page=100"),
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        if pulls.status != 200 || !pulls.data.is_array() {
            lines.push(format!(
                "⚠️  {repo}: could not read open PRs (HTTP {}) — no changes made",
                pulls.status
            ));
            continue;
        }

        let owned: Vec<OpenPr> = pulls
            .data
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|pr| {
                let head = pr.get("head").and_then(|v| v.as_object())?;
                let ref_ = head.get("ref").and_then(|v| v.as_str())?;
                if !ref_.starts_with(PREFIX) {
                    return None;
                }
                Some(OpenPr {
                    number: pr.get("number").and_then(|v| v.as_i64()).unwrap_or(0),
                    ref_: ref_.to_string(),
                    sha: head.get("sha").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    title: pr.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    created_at: pr.get("created_at").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                })
            })
            .collect();

        for loser in superseded_prs(&owned) {
            if dry {
                lines.push(format!(
                    "DRY {repo}: would close #{} ({}) — superseded",
                    loser.number, loser.ref_
                ));
                closed += 1;
                continue;
            }
            let commented = api
                .request(
                    "POST",
                    &format!("/repos/{repo}/issues/{}/comments", loser.number),
                    RequestOpts {
                        token: Some(token.to_string()),
                        json: Some(serde_json::json!({
                            "body": "Superseded by a newer fix PR for the same package, which was computed from the current advisory. Closing this one so there is a single branch to review.",
                        })),
                        ..Default::default()
                    },
                )
                .await;
            let res = api
                .request(
                    "PATCH",
                    &format!("/repos/{repo}/pulls/{}", loser.number),
                    RequestOpts {
                        token: Some(token.to_string()),
                        json: Some(serde_json::json!({ "state": "closed" })),
                        ..Default::default()
                    },
                )
                .await;
            if res.status == 200 {
                closed += 1;
                let comment_suffix = if commented.status >= 400 {
                    format!(" (comment failed: HTTP {})", commented.status)
                } else {
                    String::new()
                };
                lines.push(format!(
                    "🧹 {repo}: closed #{} as superseded{comment_suffix}",
                    loser.number
                ));
            } else {
                lines.push(format!(
                    "⚠️  {repo}: could not close #{} (HTTP {})",
                    loser.number, res.status
                ));
            }
        }

        // Re-read after closing, so a branch whose PR this run just closed is
        // deleted now instead of in the next pass.
        let after = api
            .request(
                "GET",
                &format!("/repos/{repo}/pulls?state=open&per_page=100"),
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        let still_open: std::collections::HashSet<String> = after
            .data
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|pr| {
                        pr.get("head")
                            .and_then(|h| h.get("ref").and_then(|v| v.as_str()))
                            .map(|r| r.to_string())
                    })
                    .collect()
            })
            .unwrap_or_else(|| owned.iter().map(|pr| pr.ref_.clone()).collect());

        let branches = api
            .request(
                "GET",
                &format!("/repos/{repo}/branches?per_page=100"),
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        if branches.status != 200 || !branches.data.is_array() {
            lines.push(format!(
                "⚠️  {repo}: could not read branches (HTTP {}) — no changes made",
                branches.status
            ));
            continue;
        }

        for branch in branches.data.as_array().unwrap() {
            let name = branch.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if !name.starts_with(PREFIX) {
                continue;
            }
            if still_open.contains(name) {
                continue;
            }
            if dry {
                lines.push(format!("DRY {repo}: would delete branch `{name}` (no open PR)"));
                deleted += 1;
                continue;
            }
            let encoded: String = name.split('/').map(encode_uri_component).collect::<Vec<_>>().join("/");
            let res = api
                .request(
                    "DELETE",
                    &format!("/repos/{repo}/git/refs/heads/{encoded}"),
                    RequestOpts {
                        token: Some(token.to_string()),
                        ..Default::default()
                    },
                )
                .await;
            if res.status == 204 || res.status == 422 {
                deleted += 1;
                lines.push(format!("🧹 {repo}: deleted branch `{name}` (no open PR)"));
            } else {
                lines.push(format!("⚠️  {repo}: could not delete `{name}` (HTTP {})", res.status));
            }
        }
    }

    HygieneResult { lines, closed, deleted }
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}
