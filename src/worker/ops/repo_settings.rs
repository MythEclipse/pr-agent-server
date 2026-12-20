//! Enforce the security settings, do not just report them.
//! Ported from `legacy/worker/src/ops/repoSettings.ts`.

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::ops::security::{SecurityStep, enable_automated_security_fixes, enable_vulnerability_alerts};

pub struct RepoSettingState {
    pub repo: String,
    pub readable: bool,
    pub vulnerability_alerts: Option<bool>,
    pub automated_security_fixes: Option<bool>,
    pub secret_scanning: Option<bool>,
    pub secret_scanning_push_protection: Option<bool>,
}

pub struct EnforcedResult {
    pub converged: bool,
    pub blocked: Vec<String>,
    pub unavailable: Vec<String>,
}

pub async fn read_settings(api: &GitHubApi, repo: &str, token: &str) -> RepoSettingState {
    let repo_res = api
        .request(
            "GET",
            &format!("/repos/{repo}"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    let analysis = repo_res
        .data
        .get("security_and_analysis")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let alerts = api
        .request(
            "GET",
            &format!("/repos/{repo}/vulnerability-alerts"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    let asf = api
        .request(
            "GET",
            &format!("/repos/{repo}/automated-security-fixes"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;

    let readable = repo_res.status == 200;
    let vulnerability_alerts = match alerts.status {
        204 => Some(true),
        404 => Some(false),
        _ => None,
    };
    let automated_security_fixes = if asf.status == 200 {
        let enabled = asf.data.get("enabled").and_then(|v| v.as_bool()) == Some(true);
        let paused = asf.data.get("paused").and_then(|v| v.as_bool()) == Some(true);
        Some(enabled && !paused)
    } else if asf.status == 404 {
        Some(false)
    } else {
        None
    };
    let secret_scanning = if analysis
        .get("secret_scanning")
        .and_then(|v| v.get("status"))
        .and_then(|s| s.as_str())
        == Some("enabled")
    {
        Some(true)
    } else if readable {
        Some(false)
    } else {
        None
    };
    let secret_scanning_push_protection = if analysis
        .get("secret_scanning_push_protection")
        .and_then(|v| v.get("status"))
        .and_then(|s| s.as_str())
        == Some("enabled")
    {
        Some(true)
    } else if readable {
        Some(false)
    } else {
        None
    };

    RepoSettingState {
        repo: repo.to_string(),
        readable,
        vulnerability_alerts,
        automated_security_fixes,
        secret_scanning,
        secret_scanning_push_protection,
    }
}

/// Turn secret scanning and push protection on.
async fn enable_secret_scanning(
    api: &GitHubApi,
    repo: &str,
    token: &str,
    state: &RepoSettingState,
    dry: bool,
) -> SecurityStep {
    let need_scan = state.secret_scanning == Some(false);
    let need_push = state.secret_scanning_push_protection == Some(false);
    if !need_scan && !need_push {
        return SecurityStep {
            ok: false,
            line: format!("⏭️  {repo}: secret scanning + push protection already enabled"),
            unavailable: None,
        };
    }
    if !state.readable {
        return SecurityStep {
            ok: false,
            line: format!("⚠️  {repo}: cannot read repo settings (permission: administration)"),
            unavailable: None,
        };
    }
    if dry {
        let what: Vec<&str> = [
            need_scan.then_some("secret scanning"),
            need_push.then_some("push protection"),
        ]
        .into_iter()
        .flatten()
        .collect();
        return SecurityStep {
            ok: true,
            line: format!("🔐 {repo}: would enable {}", what.join(" + ")),
            unavailable: None,
        };
    }

    let mut body = serde_json::json!({ "security_and_analysis": {} });
    let analysis = body.get_mut("security_and_analysis").unwrap().as_object_mut().unwrap();
    if need_scan {
        analysis.insert(
            "secret_scanning".to_string(),
            serde_json::json!({ "status": "enabled" }),
        );
    }
    if need_push {
        analysis.insert(
            "secret_scanning_push_protection".to_string(),
            serde_json::json!({ "status": "enabled" }),
        );
    }

    let res = api
        .request(
            "PATCH",
            &format!("/repos/{repo}"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(body),
                ..Default::default()
            },
        )
        .await;
    if res.status == 200 {
        let what: Vec<&str> = [
            need_scan.then_some("secret scanning"),
            need_push.then_some("push protection"),
        ]
        .into_iter()
        .flatten()
        .collect();
        return SecurityStep {
            ok: true,
            line: format!("🔐 {repo}: enabled {}", what.join(" + ")),
            unavailable: None,
        };
    }
    if res.status == 422 {
        return SecurityStep {
            ok: false,
            unavailable: Some(true),
            line: format!(
                "⏭️  {repo}: secret scanning not available (HTTP 422 — needs GitHub Advanced Security on a private repo)"
            ),
        };
    }
    let mut line = format!("⚠️  {repo}: secret scanning NOT enabled (HTTP {})", res.status);
    if res.status == 403 {
        line += " — the App needs `administration: write`";
    }
    SecurityStep {
        ok: false,
        line,
        unavailable: None,
    }
}

/// Converge the whole fleet, one repo at a time.
pub async fn enforce_repo_settings(
    api: &GitHubApi,
    repos: &[String],
    token: &str,
    dry: bool,
    log: &(dyn Fn(String) + Send + Sync),
) -> EnforcedResult {
    let mut steps: Vec<SecurityStep> = Vec::new();
    let mut blocked: Vec<String> = Vec::new();
    let mut unavailable: Vec<String> = Vec::new();

    for repo in repos {
        let state = read_settings(api, repo, token).await;
        let desired = state.vulnerability_alerts == Some(true)
            && state.automated_security_fixes == Some(true)
            && state.secret_scanning == Some(true)
            && state.secret_scanning_push_protection == Some(true);
        if desired {
            steps.push(SecurityStep {
                ok: false,
                line: format!("⏭️  {repo}: all four security settings already on"),
                unavailable: None,
            });
            continue;
        }

        if state.vulnerability_alerts != Some(true) {
            steps.push(if dry {
                SecurityStep {
                    ok: true,
                    line: format!("🛡️  {repo}: would enable vulnerability alerts"),
                    unavailable: None,
                }
            } else {
                enable_vulnerability_alerts(api, repo, token).await
            });
        }
        if state.automated_security_fixes != Some(true) {
            steps.push(if dry {
                SecurityStep {
                    ok: true,
                    line: format!("🛡️  {repo}: would enable automated security fixes"),
                    unavailable: None,
                }
            } else {
                enable_automated_security_fixes(api, repo, token).await
            });
        }
        steps.push(enable_secret_scanning(api, repo, token, &state, dry).await);

        // Re-read rather than trusting the writes: the only signal that matters
        // is the state afterwards.
        let after = read_settings(api, repo, token).await;
        let mut still_off: Vec<&str> = Vec::new();
        if after.vulnerability_alerts != Some(true) {
            still_off.push("vulnerability alerts");
        }
        if after.automated_security_fixes != Some(true) {
            still_off.push("automated security fixes");
        }
        let scan_still_off = after.secret_scanning != Some(true) || after.secret_scanning_push_protection != Some(true);
        if !still_off.is_empty() {
            blocked.push(format!("{repo}: {}", still_off.join(", ")));
        } else if scan_still_off {
            let last_unavailable = steps.last().map(|s| s.unavailable == Some(true)).unwrap_or(false);
            if last_unavailable {
                unavailable.push(format!("{repo}: secret scanning"));
            } else {
                blocked.push(format!("{repo}: secret scanning, push protection"));
            }
        }
    }

    for step in &steps {
        log(step.line.clone());
    }

    EnforcedResult {
        converged: blocked.is_empty(),
        blocked,
        unavailable,
    }
}
