//! Security fixes & Dependabot vulnerability alert synchronization.
//! Ported from `legacy/worker/src/ops/security.ts`.

use super::vuln_fixer::{VulnAlert, alert_from_value};
use crate::worker::github::{GitHubApi, RequestOpts};
use serde::Serialize;
use serde_json::Value;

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

#[derive(Debug, Clone, Serialize)]
pub struct CodeScanningLocation {
    pub path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub start_column: i64,
    pub end_column: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeScanningInstance {
    pub git_ref: String,
    pub commit_sha: String,
    pub state: String,
    pub message: String,
    pub location: CodeScanningLocation,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeScanningRule {
    pub id: String,
    pub name: String,
    pub severity: String,
    pub security_severity_level: Option<String>,
    pub description: String,
    pub full_description: String,
    pub help: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeScanningAlert {
    pub number: i64,
    pub state: String,
    pub url: String,
    pub html_url: String,
    pub created_at: String,
    pub rule: CodeScanningRule,
    pub tool_name: String,
    pub most_recent_instance: CodeScanningInstance,
}

#[derive(Debug, Clone)]
pub struct CodeScanningAlertsResult {
    pub ok: bool,
    pub status: u16,
    pub unavailable: bool,
    pub alerts: Vec<CodeScanningAlert>,
}

pub fn code_scanning_url(repo: &str) -> String {
    format!("https://github.com/{repo}/security/code-scanning")
}

pub fn code_scanning_alert_from_value(value: &Value) -> Option<CodeScanningAlert> {
    let number = value.get("number").and_then(Value::as_i64).unwrap_or(0);
    if number <= 0 {
        return None;
    }
    let rule = value.get("rule")?;
    let rule_id = rule.get("id").and_then(Value::as_str).unwrap_or("").trim();
    if rule_id.is_empty() {
        return None;
    }
    let instance = value.get("most_recent_instance");
    let location = instance.and_then(|i| i.get("location"));
    let start_line = location
        .and_then(|l| l.get("start_line"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let end_line = location
        .and_then(|l| l.get("end_line"))
        .and_then(Value::as_i64)
        .unwrap_or(start_line);
    Some(CodeScanningAlert {
        number,
        state: value.get("state").and_then(Value::as_str).unwrap_or("").to_string(),
        url: value.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
        html_url: value.get("html_url").and_then(Value::as_str).unwrap_or("").to_string(),
        created_at: value
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        rule: CodeScanningRule {
            id: rule_id.to_string(),
            name: rule.get("name").and_then(Value::as_str).unwrap_or(rule_id).to_string(),
            severity: rule.get("severity").and_then(Value::as_str).unwrap_or("").to_string(),
            security_severity_level: rule
                .get("security_severity_level")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.trim().is_empty()),
            description: rule
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            full_description: rule
                .get("full_description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            help: rule.get("help").and_then(Value::as_str).unwrap_or("").to_string(),
        },
        tool_name: value
            .pointer("/tool/name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        most_recent_instance: CodeScanningInstance {
            git_ref: instance
                .and_then(|i| i.get("ref"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            commit_sha: instance
                .and_then(|i| i.get("commit_sha"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            state: instance
                .and_then(|i| i.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            message: instance
                .and_then(|i| i.pointer("/message/text"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            location: CodeScanningLocation {
                path: location
                    .and_then(|l| l.get("path"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                start_line,
                end_line,
                start_column: location
                    .and_then(|l| l.get("start_column"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                end_column: location
                    .and_then(|l| l.get("end_column"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            },
        },
    })
}

fn is_code_scanning_unavailable(status: u16, data: &Value) -> bool {
    if status == 404 {
        return true;
    }
    if status == 403 {
        let msg = data.get("message").and_then(Value::as_str).unwrap_or("").to_lowercase();
        return msg.contains("not enabled") || msg.contains("advanced security") || msg.contains("no analysis");
    }
    false
}

/// Fetch every open GitHub Code Scanning alert for a repository.
/// Repos without Code Scanning enabled are returned with `ok: true, unavailable: true`.
pub async fn fetch_open_code_scanning_alerts_result(
    api: &GitHubApi,
    repo: &str,
    token: &str,
) -> CodeScanningAlertsResult {
    let mut all: Vec<CodeScanningAlert> = Vec::new();
    let mut path = Some(format!(
        "/repos/{repo}/code-scanning/alerts?state=open&per_page={ALERT_PAGE_SIZE}"
    ));
    for page_idx in 0..ALERT_MAX_PAGES {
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
        if page_idx == 0 && is_code_scanning_unavailable(res.status, &res.data) {
            return CodeScanningAlertsResult {
                ok: true,
                status: res.status,
                unavailable: true,
                alerts: Vec::new(),
            };
        }
        if res.status != 200 || !res.data.is_array() {
            return CodeScanningAlertsResult {
                ok: false,
                status: res.status,
                unavailable: false,
                alerts: all,
            };
        }
        let arr = res.data.as_array().unwrap();
        for item in arr {
            if let Some(alert) = code_scanning_alert_from_value(item) {
                all.push(alert);
            }
        }
        path = if arr.len() < ALERT_PAGE_SIZE as usize {
            None
        } else {
            next_page_path(res.link.as_deref().unwrap_or(""))
        };
    }
    if path.is_some() {
        return CodeScanningAlertsResult {
            ok: false,
            status: 200,
            unavailable: false,
            alerts: all,
        };
    }
    CodeScanningAlertsResult {
        ok: true,
        status: 200,
        unavailable: false,
        alerts: all,
    }
}
