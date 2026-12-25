//! Security fixes & Dependabot vulnerability alert synchronization.
//! Ported from `legacy/worker/src/ops/security.ts`.

use super::vuln_fixer::{VulnAlert, alert_from_value};
use crate::worker::github::{GitHubApi, RequestOpts};

/// The page size GitHub caps this endpoint at, and the hard stop on pagination.
pub const ALERT_PAGE_SIZE: u64 = 100;
pub const ALERT_MAX_PAGES: u64 = 50;

#[derive(Debug, Clone)]
pub struct SecurityStep {
    pub ok: bool,
    pub line: String,
    pub unavailable: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct AlertsResult {
    pub ok: bool,
    pub status: u16,
    pub alerts: Vec<VulnAlert>,
}

/// Enable Dependabot vulnerability alerts on a repo.
/// PUT /repos/{owner}/{repo}/vulnerability-alerts returns 204 No Content on success.
pub async fn enable_vulnerability_alerts(api: &GitHubApi, repo: &str, token: &str) -> SecurityStep {
    let current = api
        .request(
            "GET",
            &format!("/repos/{repo}/vulnerability-alerts"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    if current.status == 204 {
        return SecurityStep {
            ok: false,
            line: format!("⏭️  {repo}: vulnerability alerts already enabled"),
            unavailable: None,
        };
    }

    let res = api
        .request(
            "PUT",
            &format!("/repos/{repo}/vulnerability-alerts"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    if res.status == 204 || res.status == 200 {
        return SecurityStep {
            ok: true,
            line: format!("🛡️  {repo}: vulnerability alerts enabled"),
            unavailable: None,
        };
    }
    SecurityStep {
        ok: false,
        line: format!("⏭️  {repo}: vulnerability alerts not enabled (HTTP {})", res.status),
        unavailable: None,
    }
}

/// Enable GitHub Automated Security Fixes (Dependabot security PR generation).
/// PUT /repos/{owner}/{repo}/automated-security-fixes returns 204 No Content on success.
pub async fn enable_automated_security_fixes(api: &GitHubApi, repo: &str, token: &str) -> SecurityStep {
    let current = api
        .request(
            "GET",
            &format!("/repos/{repo}/automated-security-fixes"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    if current.status == 200
        && current.data.get("enabled").and_then(|v| v.as_bool()) == Some(true)
        && current.data.get("paused").and_then(|v| v.as_bool()) != Some(true)
    {
        return SecurityStep {
            ok: false,
            line: format!("⏭️  {repo}: automated security fixes already enabled"),
            unavailable: None,
        };
    }

    let res = api
        .request(
            "PUT",
            &format!("/repos/{repo}/automated-security-fixes"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    if res.status == 204 || res.status == 200 {
        return SecurityStep {
            ok: true,
            line: format!("🛡️  {repo}: automated security fixes enabled"),
            unavailable: None,
        };
    }
    SecurityStep {
        ok: false,
        line: format!("⏭️  {repo}: automated security fixes not enabled (HTTP {})", res.status),
        unavailable: None,
    }
}

/// The `rel="next"` target out of a `Link` header, as a path this client can call.
fn next_page_path(link: &str) -> Option<String> {
    static LINK_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new("<([^>]+)>\\s*;\\s*rel=\"?next\"?").unwrap());
    static URL_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r#"^https?://[^/]+(/.*)$"#).unwrap());
    for part in link.split(',') {
        if let Some(caps) = LINK_RE.captures(part) {
            let url = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            if let Some(scheme) = URL_RE.captures(url) {
                return Some(scheme.get(1).map(|m| m.as_str()).unwrap_or(url).to_string());
            }
            return Some(url.to_string());
        }
    }
    None
}

/// Fetch every open Dependabot alert for a repository, following the cursor.
pub async fn fetch_open_dependabot_alerts_result(api: &GitHubApi, repo: &str, token: &str) -> AlertsResult {
    let mut all: Vec<VulnAlert> = Vec::new();
    let mut path = Some(format!(
        "/repos/{repo}/dependabot/alerts?state=open&per_page={}",
        ALERT_PAGE_SIZE
    ));
    for _ in 0..ALERT_MAX_PAGES {
        let Some(current) = path.take() else {
            break;
        };
        let res = api
            .request(
                "GET",
                &current,
                RequestOpts {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            )
            .await;
        if res.status != 200 || !res.data.is_array() {
            return AlertsResult {
                ok: false,
                status: res.status,
                alerts: all,
            };
        }
        let arr = res.data.as_array().unwrap();
        for item in arr {
            if let Some(alert) = alert_from_value(item) {
                all.push(alert);
            }
        }
        path = if arr.len() < ALERT_PAGE_SIZE as usize {
            None
        } else {
            next_page_path(res.link.as_deref().unwrap_or(""))
        };
    }
    // The cap ending the walk is not a complete answer: a full last page that
    // still advertises a `rel="next"` means there are more alerts than the cap.
    if path.is_some() {
        return AlertsResult {
            ok: false,
            status: 200,
            alerts: all,
        };
    }
    AlertsResult {
        ok: true,
        status: 200,
        alerts: all,
    }
}

/// Fetch open Dependabot alerts for a repository.
///
/// Thin wrapper over `fetch_open_dependabot_alerts_result` for callers that only
/// want the list. Prefer the result form anywhere the answer decides a write:
/// this one collapses "failed" into "none".
pub async fn fetch_open_dependabot_alerts(api: &GitHubApi, repo: &str, token: &str) -> Vec<VulnAlert> {
    fetch_open_dependabot_alerts_result(api, repo, token).await.alerts
}
