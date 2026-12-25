//! CI triage for the fix PRs this worker opened.
//! Ported from `legacy/worker/src/ops/ciTriage.ts`.

use crate::worker::github::{GitHubApi, RequestOpts};

/// The transport-shaped symptoms worth one more try.
pub const FLAKY: &str = "timeout|timed out|ETIMEDOUT|ECONNRESET|ECONNREFUSED|socket hang up|502|503|504|context deadline exceeded|temporarily unavailable|rate limit";

pub struct TriageResult {
    pub lines: Vec<String>,
    pub rerun: usize,
    pub commented: usize,
}

/// Does this failure look like the infrastructure rather than the change?
pub fn looks_flaky(text: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(FLAKY).unwrap());
    RE.is_match(text)
}

/// The workflow run id out of a check run's `details_url`.
pub fn run_id_from_details_url(url: &str) -> Option<i64> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"/actions/runs/(\d+)").unwrap());
    RE.captures(url)
        .and_then(|caps| caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok()))
}

pub async fn run_triage(
    api: &GitHubApi,
    token: &str,
    repos: &[String],
    dry: bool,
    _log: &(dyn Fn(String) + Send + Sync),
) -> TriageResult {
    const PREFIX: &str = "fix/vuln-";
    let mut lines: Vec<String> = Vec::new();
    let mut rerun: usize = 0;
    let mut commented: usize = 0;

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

        for pr in pulls.data.as_array().unwrap() {
            let empty_head = serde_json::Map::new();
            let head = pr.get("head").and_then(|v| v.as_object()).unwrap_or(&empty_head);
            let ref_ = head.get("ref").and_then(|v| v.as_str()).unwrap_or("");
            if !ref_.starts_with(PREFIX) {
                continue;
            }
            let sha = head.get("sha").and_then(|v| v.as_str()).unwrap_or("");
            let number = pr.get("number").and_then(|v| v.as_i64()).unwrap_or(0);

            let checks = api
                .request(
                    "GET",
                    &format!("/repos/{repo}/commits/{sha}/check-runs?per_page=100"),
                    RequestOpts {
                        token: Some(token.to_string()),
                        ..Default::default()
                    },
                )
                .await;
            let Some(check_runs) = checks.data.get("check_runs").and_then(|v| v.as_array()) else {
                lines.push(format!(
                    "⚠️  {repo}#{number}: check runs unreadable (HTTP {})",
                    checks.status
                ));
                continue;
            };

            let failed: Vec<&serde_json::Value> = check_runs
                .iter()
                .filter(|check| {
                    check.get("conclusion").and_then(|v| v.as_str()) == Some("failure")
                        || check.get("conclusion").and_then(|v| v.as_str()) == Some("timed_out")
                })
                .collect();
            if failed.is_empty() {
                continue;
            }

            let text = failed
                .iter()
                .map(|check| {
                    let name = check.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let title = check
                        .get("output")
                        .and_then(|o| o.get("title").and_then(|v| v.as_str()))
                        .unwrap_or("");
                    let summary = check
                        .get("output")
                        .and_then(|o| o.get("summary").and_then(|v| v.as_str()))
                        .unwrap_or("");
                    format!("{name} {title} {summary}")
                })
                .collect::<Vec<_>>()
                .join(" ");

            if looks_flaky(&text) {
                let run_ids: Vec<i64> = failed
                    .iter()
                    .filter_map(|check| {
                        check
                            .get("details_url")
                            .and_then(|v| v.as_str())
                            .and_then(|url| run_id_from_details_url(url))
                    })
                    .collect::<std::collections::HashSet<_>>()
                    .into_iter()
                    .collect();
                if run_ids.is_empty() {
                    lines.push(format!(
                        "⚠️  {repo}#{number}: failure may be transient, but no workflow run is available to retry"
                    ));
                    continue;
                }
                if dry {
                    lines.push(format!(
                        "DRY {repo}#{number}: would re-run {} workflow run(s)",
                        run_ids.len()
                    ));
                    rerun += 1;
                    continue;
                }
                for id in run_ids {
                    let run_meta = api
                        .request(
                            "GET",
                            &format!("/repos/{repo}/actions/runs/{id}"),
                            RequestOpts {
                                token: Some(token.to_string()),
                                ..Default::default()
                            },
                        )
                        .await;
                    if run_meta.status == 200
                        && run_meta.data.get("run_attempt").and_then(|v| v.as_i64()).unwrap_or(1) > 1
                    {
                        lines.push(format!(
                            "⏭️  {repo}#{number}: workflow run {id} already retried once — skipping re-run"
                        ));
                        continue;
                    }
                    let res = api
                        .request(
                            "POST",
                            &format!("/repos/{repo}/actions/runs/{id}/rerun-failed-jobs"),
                            RequestOpts {
                                token: Some(token.to_string()),
                                ..Default::default()
                            },
                        )
                        .await;
                    if res.status == 201 || res.status == 200 || res.status == 204 {
                        rerun += 1;
                        lines.push(format!(
                            "🔁 {repo}#{number}: re-ran failed jobs of run {id} (transport-shaped failure)"
                        ));
                    } else {
                        lines.push(format!(
                            "⚠️  {repo}#{number}: could not re-run {id} (HTTP {})",
                            res.status
                        ));
                    }
                }
                continue;
            }

            // REAL: one comment per head SHA, naming what broke.
            let marker = format!("<!-- pr-agent:ci-triage:{sha} -->");
            let comments = api
                .request(
                    "GET",
                    &format!("/repos/{repo}/issues/{number}/comments?per_page=100"),
                    RequestOpts {
                        token: Some(token.to_string()),
                        ..Default::default()
                    },
                )
                .await;
            let already = comments
                .data
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .any(|c| c.get("body").and_then(|v| v.as_str()).unwrap_or("").contains(&marker))
                })
                .unwrap_or(false);
            if already {
                continue;
            }

            let mut parts: Vec<String> = Vec::new();
            parts.push(marker.clone());
            parts.push("### CI failed on this fix".to_string());
            parts.push(String::new());
            for check in &failed {
                let name = check.get("name").and_then(|v| v.as_str()).unwrap_or("check");
                let conclusion = check.get("conclusion").and_then(|v| v.as_str()).unwrap_or("");
                let details_url = check.get("details_url").and_then(|v| v.as_str());
                parts.push(match details_url {
                    Some(url) => format!("- **{name}** — `{conclusion}` ([log]({url}))"),
                    None => format!("- **{name}** — `{conclusion}`"),
                });
            }
            parts.push(String::new());
            parts.push(
                "This failure does not appear to be a network issue, so it was not retried automatically: fix the cause in this change or the repository before retrying.".to_string(),
            );
            let body = parts.join("\n");

            if dry {
                lines.push(format!(
                    "DRY {repo}#{number}: would comment on {} failing check(s)",
                    failed.len()
                ));
                commented += 1;
                continue;
            }
            let res = api
                .request(
                    "POST",
                    &format!("/repos/{repo}/issues/{number}/comments"),
                    RequestOpts {
                        token: Some(token.to_string()),
                        json: Some(serde_json::json!({ "body": body })),
                        ..Default::default()
                    },
                )
                .await;
            if res.status == 201 || res.status == 200 {
                commented += 1;
                let names: Vec<String> = failed
                    .iter()
                    .map(|c| c.get("name").and_then(|v| v.as_str()).unwrap_or("check").to_string())
                    .collect();
                lines.push(format!("💬 {repo}#{number}: commented on {}", names.join(", ")));
            } else {
                lines.push(format!("⚠️  {repo}#{number}: could not comment (HTTP {})", res.status));
            }
        }
    }

    TriageResult {
        lines,
        rerun,
        commented,
    }
}
