//! Automated remediation for GitHub Code Scanning (`/security/code-scanning`) alerts.
//! Groups open alerts by rule id, delegates root-cause remediation to Hermes Agent
//! in a fresh clone, pushes a `fix/code-scanning-*` branch, and opens a PR.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::worker::agent::{AI_FIX_TIMEOUT, AgentClient, PostOptions};
use crate::worker::deps::TMP_BASE;
use crate::worker::git::{credential_url, redact_credentials, run_git, set_bot_identity};
use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::ops::security::{CodeScanningAlert, CodeScanningRule, fetch_open_code_scanning_alerts_result};
use crate::worker::pr::lockfix::head;

const CLONE_DEPTH: u32 = 20;
const MAX_ALERTS_PER_PLAN: usize = 20;
const MAX_HELP_CHARS: usize = 2500;
const DEFAULT_MAX_PER_REPO: usize = 3;
const DEFAULT_MAX_TOTAL_PLANS: usize = 10;

pub type CloneUrlOverride = dyn Fn(&str, &str) -> String + Send + Sync;

pub struct CodeScanningAutofixDeps {
    pub api: Arc<GitHubApi>,
    pub agent: Arc<AgentClient>,
    pub dry: bool,
    pub report: Arc<dyn Fn(String) + Send + Sync>,
    pub max_per_repo: Option<usize>,
    pub max_total_plans: Option<usize>,
    pub clone_url_override: Option<Arc<CloneUrlOverride>>,
}

#[derive(Debug, Clone)]
pub struct CodeScanningFixPlan {
    pub repo: String,
    pub rule_id: String,
    pub tool_name: String,
    pub severity: String,
    pub description: String,
    pub help: String,
    pub alerts: Vec<CodeScanningAlert>,
}

pub struct CodeScanningApplyOpts {
    pub token: String,
    pub default_branch: String,
}

pub struct CodeScanningApplyResult {
    pub ok: bool,
    pub pr_url: Option<String>,
    pub detail: String,
    pub manual: bool,
    pub already_open: bool,
}

#[derive(Debug, Clone)]
pub struct RepoCodeScanningSummary {
    pub repo: String,
    pub open_alerts: usize,
    pub fixable: usize,
    pub unreadable: bool,
    pub unavailable: bool,
}

pub struct CodeScanningAutofixSummary {
    pub opened: usize,
    pub already_open: usize,
    pub manual: usize,
    pub failed: usize,
    pub per_repo: Vec<RepoCodeScanningSummary>,
}

enum PrLookup {
    None,
    NoPr,
    Found(i64),
}

pub fn effective_severity(rule: &CodeScanningRule) -> String {
    rule.security_severity_level
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&rule.severity)
        .trim()
        .to_lowercase()
}

pub fn severity_rank(severity: &str) -> u8 {
    match severity.to_lowercase().as_str() {
        "critical" => 5,
        "high" | "error" => 4,
        "medium" => 3,
        "warning" => 2,
        "low" => 1,
        _ => 0,
    }
}

pub fn code_scanning_unit_slug(rule_id: &str) -> String {
    let mut sanitized = String::new();
    let mut prev_dash = false;
    for ch in rule_id.chars() {
        if ch.is_ascii_alphanumeric() {
            sanitized.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            sanitized.push('-');
            prev_dash = true;
        }
    }
    let trimmed = sanitized.trim_matches('-');
    let prefix: String = trimmed.chars().take(36).collect();
    let prefix = prefix.trim_end_matches('-');
    let digest = Sha256::digest(rule_id.as_bytes());
    let short_hash: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    if prefix.is_empty() {
        format!("rule-{short_hash}")
    } else {
        format!("{prefix}-{short_hash}")
    }
}

pub fn code_scanning_branch_name(plan: &CodeScanningFixPlan) -> String {
    format!("fix/code-scanning-{}", code_scanning_unit_slug(&plan.rule_id))
}

/// Group open alerts on the default branch by `rule.id`, sorted worst-severity first.
pub fn plan_code_scanning_fixes(
    repo: &str,
    default_branch: &str,
    alerts: &[CodeScanningAlert],
) -> Vec<CodeScanningFixPlan> {
    let expected_ref = format!("refs/heads/{default_branch}");
    let mut by_rule: HashMap<String, (CodeScanningFixPlan, HashSet<i64>)> = HashMap::new();

    for alert in alerts {
        let git_ref = alert.most_recent_instance.git_ref.trim();
        if !git_ref.is_empty() && git_ref != expected_ref {
            continue;
        }
        if alert.most_recent_instance.location.path.trim().is_empty() {
            continue;
        }
        let sev = effective_severity(&alert.rule);
        let entry = by_rule.entry(alert.rule.id.clone()).or_insert_with(|| {
            (
                CodeScanningFixPlan {
                    repo: repo.to_string(),
                    rule_id: alert.rule.id.clone(),
                    tool_name: alert.tool_name.clone(),
                    severity: sev.clone(),
                    description: alert.rule.description.clone(),
                    help: alert.rule.help.clone(),
                    alerts: Vec::new(),
                },
                HashSet::new(),
            )
        });
        if severity_rank(&sev) > severity_rank(&entry.0.severity) {
            entry.0.severity = sev;
        }
        if entry.0.description.is_empty() && !alert.rule.description.is_empty() {
            entry.0.description = alert.rule.description.clone();
        }
        if entry.0.help.is_empty() && !alert.rule.help.is_empty() {
            entry.0.help = alert.rule.help.clone();
        }
        if entry.1.insert(alert.number) {
            entry.0.alerts.push(alert.clone());
        }
    }

    let mut plans: Vec<CodeScanningFixPlan> = by_rule
        .into_values()
        .map(|(mut plan, _)| {
            plan.alerts.sort_by_key(|a| a.number);
            plan.alerts.truncate(MAX_ALERTS_PER_PLAN);
            plan
        })
        .collect();
    plans.sort_by(|a, b| {
        severity_rank(&b.severity)
            .cmp(&severity_rank(&a.severity))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
    plans
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}\n... [truncated]")
    } else {
        head
    }
}

pub fn build_code_scanning_prompt(plan: &CodeScanningFixPlan, default_branch: &str) -> String {
    let mut locations = String::new();
    for alert in &plan.alerts {
        let loc = &alert.most_recent_instance.location;
        let line_span = if loc.end_line > loc.start_line {
            format!("{}-{}", loc.start_line, loc.end_line)
        } else {
            format!("{}", loc.start_line)
        };
        let msg = alert.most_recent_instance.message.replace('\n', " ").trim().to_string();
        locations.push_str(&format!(
            "- Alert #{} ({}): `{}:{line_span}` — {msg}\n",
            alert.number, alert.html_url, loc.path
        ));
    }
    let help_section = if plan.help.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n### Rule guidance\n{}\n",
            truncate_chars(plan.help.trim(), MAX_HELP_CHARS)
        )
    };
    format!(
        "Fix GitHub Code Scanning alerts in `{}` (base branch `{default_branch}`).\n\n\
         - **Rule**: `{}`\n\
         - **Tool**: `{}`\n\
         - **Severity**: `{}`\n\
         - **Description**: {}\n\n\
         ### Open alert(s)\n{locations}{help_section}\n\
         ### Instructions\n\
         1. Inspect the referenced file(s) and surrounding context carefully.\n\
         2. Fix the root cause cleanly without breaking functionality or weakening tests/security.\n\
         3. Do NOT silence production issues with blanket suppressions.\n\
         4. Run the relevant repository checks/tests/builds to verify your fix.\n\
         5. Commit your changes locally with a Conventional Commit message (`fix(security): ...`).\n\
         6. Do NOT push and do NOT leave untracked temporary files.\n",
        plan.repo, plan.rule_id, plan.tool_name, plan.severity, plan.description
    )
}

pub fn build_code_scanning_pr_body(plan: &CodeScanningFixPlan, agent_snippet: &str) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Automated fix for **{}** code scanning alert(s) matching `{}` ({}, severity `{}`).",
        plan.alerts.len(),
        plan.rule_id,
        if plan.tool_name.is_empty() {
            "code scanning"
        } else {
            &plan.tool_name
        },
        plan.severity
    ));
    if !plan.description.is_empty() {
        lines.push(String::new());
        lines.push(plan.description.clone());
    }
    lines.push(String::new());
    lines.push("### Alerts addressed".to_string());
    for alert in &plan.alerts {
        let loc = &alert.most_recent_instance.location;
        lines.push(format!(
            "- [Alert #{}]({}) — `{}:{}`",
            alert.number, alert.html_url, loc.path, loc.start_line
        ));
    }
    let snippet = agent_snippet.trim();
    if !snippet.is_empty() {
        lines.push(String::new());
        lines.push("### Agent summary".to_string());
        lines.push(snippet.to_string());
    }
    lines.join("\n")
}

fn token_opts(token: &str) -> RequestOpts {
    RequestOpts {
        token: Some(token.to_string()),
        ..Default::default()
    }
}

fn token_opts_json(token: &str, json: serde_json::Value) -> RequestOpts {
    RequestOpts {
        token: Some(token.to_string()),
        json: Some(json),
        ..Default::default()
    }
}

async fn open_pr_for_branch(api: &GitHubApi, repo: &str, branch: &str, token: &str) -> PrLookup {
    let owner = repo.split('/').next().unwrap_or("");
    let res = api
        .request(
            "GET",
            &format!("/repos/{repo}/pulls?state=open&head={owner}:{branch}&per_page=1"),
            token_opts(token),
        )
        .await;
    if res.status != 200 || !res.data.is_array() {
        return PrLookup::None;
    }
    let arr = res.data.as_array().unwrap();
    if let Some(first) = arr.first() {
        PrLookup::Found(first.get("number").and_then(|v| v.as_i64()).unwrap_or(0))
    } else {
        PrLookup::NoPr
    }
}

async fn existing_branch_head(api: &GitHubApi, repo: &str, branch: &str, token: &str) -> Option<String> {
    let res = api
        .request(
            "GET",
            &format!("/repos/{repo}/git/ref/heads/{branch}"),
            token_opts(token),
        )
        .await;
    if res.status != 200 {
        return None;
    }
    res.data
        .pointer("/object/sha")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn failure_result(detail: String) -> CodeScanningApplyResult {
    CodeScanningApplyResult {
        ok: false,
        pr_url: None,
        detail,
        manual: false,
        already_open: false,
    }
}

fn manual_result(detail: String) -> CodeScanningApplyResult {
    CodeScanningApplyResult {
        ok: false,
        pr_url: None,
        detail,
        manual: true,
        already_open: false,
    }
}

fn env_max_total_plans() -> usize {
    std::env::var("PR_AGENT_CODE_SCANNING_MAX_PLANS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_TOTAL_PLANS)
}

/// Apply one code-scanning plan end to end: clone, run Hermes, commit if needed, push, open PR.
pub async fn apply_code_scanning_plan(
    deps: &CodeScanningAutofixDeps,
    plan: &CodeScanningFixPlan,
    opts: &CodeScanningApplyOpts,
) -> CodeScanningApplyResult {
    let branch = code_scanning_branch_name(plan);
    match open_pr_for_branch(&deps.api, &plan.repo, &branch, &opts.token).await {
        PrLookup::None => {
            return failure_result(format!(
                "could not read the existing-PR lookup for {branch} — deferring this plan"
            ));
        }
        PrLookup::Found(n) => {
            return CodeScanningApplyResult {
                ok: true,
                pr_url: None,
                detail: format!("already open as PR #{n}"),
                manual: false,
                already_open: true,
            };
        }
        PrLookup::NoPr => {}
    }

    let repo_slug = plan.repo.replace('/', "_");
    let unit_slug = code_scanning_unit_slug(&plan.rule_id);
    let workdir = format!("{TMP_BASE}/_cs_{repo_slug}_{unit_slug}");
    let _ = fs::remove_dir_all(&workdir);
    let _ = fs::create_dir_all(&workdir);

    let clone_url = match &deps.clone_url_override {
        Some(f) => f(&opts.token, &plan.repo),
        None => credential_url(&opts.token, &plan.repo),
    };
    let clone_args = vec![
        "clone".to_string(),
        clone_url.clone(),
        workdir.clone(),
        "--branch".to_string(),
        opts.default_branch.clone(),
        "--depth".to_string(),
        CLONE_DEPTH.to_string(),
    ];
    let cloned = run_git(&clone_args, None, Some(60));
    if cloned.code != 0 {
        let _ = fs::remove_dir_all(&workdir);
        return failure_result(format!(
            "clone failed: {}",
            head(&redact_credentials(&cloned.stderr), 200)
        ));
    }
    set_bot_identity(&workdir, None);
    let checked_out = run_git(
        &["checkout".to_string(), "-B".to_string(), branch.clone()],
        Some(&workdir),
        Some(30),
    );
    if checked_out.code != 0 {
        let _ = fs::remove_dir_all(&workdir);
        return failure_result(format!(
            "checkout failed: {}",
            head(&redact_credentials(&checked_out.stderr), 200)
        ));
    }
    let base_sha = run_git(&["rev-parse".to_string(), "HEAD".to_string()], Some(&workdir), Some(15));
    let base_sha = base_sha.stdout.trim().to_string();

    let prompt = build_code_scanning_prompt(plan, &opts.default_branch);
    let label = format!("code_scanning_{repo_slug}_{unit_slug}");
    let agent_res = deps
        .agent
        .post(
            &prompt,
            PostOptions {
                workdir: Some(workdir.clone()),
                label: Some(label),
                repo: Some(plan.repo.clone()),
                pr: None,
                timeout_sec: Some(AI_FIX_TIMEOUT),
                session_id: None,
            },
        )
        .await;
    if !agent_res.ok {
        let _ = fs::remove_dir_all(&workdir);
        return failure_result(format!(
            "Hermes agent failed: {}",
            head(&redact_credentials(&agent_res.snippet), 300)
        ));
    }

    let status = run_git(
        &["status".to_string(), "--porcelain".to_string()],
        Some(&workdir),
        Some(60),
    );
    if status.code == 0 && !status.stdout.trim().is_empty() {
        let _ = run_git(&["add".to_string(), "-A".to_string()], Some(&workdir), Some(120));
        let msg = format!("fix(security): resolve {} code scanning alert(s)", plan.rule_id);
        let committed = run_git(
            &["commit".to_string(), "-m".to_string(), msg],
            Some(&workdir),
            Some(120),
        );
        if committed.code != 0 {
            let _ = fs::remove_dir_all(&workdir);
            return failure_result(format!(
                "commit failed: {}",
                head(&redact_credentials(&committed.stderr), 200)
            ));
        }
    }

    let commits = if base_sha.is_empty() {
        0
    } else {
        let rev = run_git(
            &[
                "rev-list".to_string(),
                "--count".to_string(),
                format!("{base_sha}..HEAD"),
            ],
            Some(&workdir),
            Some(30),
        );
        rev.stdout.trim().parse::<i64>().unwrap_or(0)
    };
    if commits <= 0 {
        let _ = fs::remove_dir_all(&workdir);
        return manual_result("Hermes made no changes — needs manual review".to_string());
    }

    let remote_head = existing_branch_head(&deps.api, &plan.repo, &branch, &opts.token).await;
    let mut push_args = vec!["push".to_string()];
    if let Some(sha) = &remote_head {
        push_args.push(format!("--force-with-lease=refs/heads/{branch}:{sha}"));
    }
    push_args.push(clone_url);
    push_args.push(format!("HEAD:refs/heads/{branch}"));
    let pushed = run_git(&push_args, Some(&workdir), Some(300));
    if pushed.code != 0 {
        let _ = fs::remove_dir_all(&workdir);
        let err = redact_credentials(&format!("{}{}", pushed.stderr, pushed.stdout));
        return failure_result(format!("push failed: {}", head(&err, 260)));
    }

    let created = deps
        .api
        .request(
            "POST",
            &format!("/repos/{}/pulls", plan.repo),
            token_opts_json(
                &opts.token,
                json!({
                    "title": format!("fix(security): resolve {} code scanning alert(s)", plan.rule_id),
                    "head": branch,
                    "base": opts.default_branch,
                    "body": build_code_scanning_pr_body(plan, &agent_res.snippet),
                }),
            ),
        )
        .await;
    let _ = fs::remove_dir_all(&workdir);
    if created.status == 200 || created.status == 201 {
        let number = created.data.get("number").and_then(|v| v.as_i64()).unwrap_or(0);
        CodeScanningApplyResult {
            ok: true,
            pr_url: Some(format!("https://github.com/{}/pull/{number}", plan.repo)),
            detail: "PR opened".to_string(),
            manual: false,
            already_open: false,
        }
    } else if created.status == 422 {
        CodeScanningApplyResult {
            ok: true,
            pr_url: None,
            detail: "PR already exists".to_string(),
            manual: false,
            already_open: true,
        }
    } else {
        failure_result(format!("PR create failed (HTTP {})", created.status))
    }
}

/// Run code-scanning autofix across a list of repositories.
pub async fn run_code_scanning_autofix(
    deps: CodeScanningAutofixDeps,
    token: &str,
    repos: &[String],
) -> CodeScanningAutofixSummary {
    let mut opened = 0usize;
    let mut already_open = 0usize;
    let mut manual = 0usize;
    let mut failed = 0usize;
    let mut per_repo = Vec::new();
    let max_per_repo = deps.max_per_repo.unwrap_or(DEFAULT_MAX_PER_REPO);
    let max_total = deps.max_total_plans.unwrap_or_else(env_max_total_plans);
    let mut total_taken = 0usize;

    let say = |line: String| {
        (deps.report)(line);
    };

    for repo in repos {
        let alerts_result = fetch_open_code_scanning_alerts_result(&deps.api, repo, token).await;
        if alerts_result.unavailable {
            per_repo.push(RepoCodeScanningSummary {
                repo: repo.clone(),
                open_alerts: 0,
                fixable: 0,
                unreadable: false,
                unavailable: true,
            });
            continue;
        }
        if !alerts_result.ok && alerts_result.alerts.is_empty() {
            failed += 1;
            per_repo.push(RepoCodeScanningSummary {
                repo: repo.clone(),
                open_alerts: 0,
                fixable: 0,
                unreadable: true,
                unavailable: false,
            });
            say(format!(
                "   ⚠️  {repo}: code-scanning alerts unreadable (HTTP {}) — nothing fixed here",
                alerts_result.status
            ));
            continue;
        }
        if alerts_result.alerts.is_empty() {
            per_repo.push(RepoCodeScanningSummary {
                repo: repo.clone(),
                open_alerts: 0,
                fixable: 0,
                unreadable: false,
                unavailable: false,
            });
            continue;
        }

        let meta = deps
            .api
            .request("GET", &format!("/repos/{repo}"), token_opts(token))
            .await;
        let default_branch = if meta.status == 200 {
            meta.data
                .get("default_branch")
                .and_then(|v| v.as_str())
                .unwrap_or("main")
                .to_string()
        } else {
            "main".to_string()
        };

        let plans = plan_code_scanning_fixes(repo, &default_branch, &alerts_result.alerts);
        let fixable: usize = plans.iter().map(|p| p.alerts.len()).sum();
        per_repo.push(RepoCodeScanningSummary {
            repo: repo.clone(),
            open_alerts: alerts_result.alerts.len(),
            fixable,
            unreadable: false,
            unavailable: false,
        });
        if plans.is_empty() {
            continue;
        }

        let mut repo_taken = 0usize;
        for plan in &plans {
            if repo_taken >= max_per_repo || total_taken >= max_total {
                say(format!(
                    "   ⏭️  {repo}: {} more code-scanning fix(es) left for the next run (cap {max_per_repo}/repo, {max_total}/run)",
                    plans.len().saturating_sub(repo_taken)
                ));
                break;
            }
            if deps.dry {
                repo_taken += 1;
                total_taken += 1;
                say(format!(
                    "   🧪 dry run: would open Hermes autofix PR for {} ({} alert(s))",
                    plan.rule_id,
                    plan.alerts.len()
                ));
                continue;
            }
            let res = apply_code_scanning_plan(
                &deps,
                plan,
                &CodeScanningApplyOpts {
                    token: token.to_string(),
                    default_branch: default_branch.clone(),
                },
            )
            .await;
            if res.already_open {
                already_open += 1;
                say(format!(
                    "   ⏭️  {repo}: {} ({} alert(s)) — {}",
                    plan.rule_id,
                    plan.alerts.len(),
                    res.detail
                ));
                continue;
            }
            repo_taken += 1;
            total_taken += 1;
            if res.ok {
                opened += 1;
                say(format!(
                    "   ✅ {repo}: {} ({} alert(s)) {}",
                    plan.rule_id,
                    plan.alerts.len(),
                    res.pr_url.as_deref().unwrap_or(&res.detail)
                ));
            } else if res.manual {
                manual += 1;
                say(format!(
                    "   ℹ️  {repo}: {} needs a human — {}",
                    plan.rule_id, res.detail
                ));
            } else {
                failed += 1;
                say(format!("   ⚠️  {repo}: {} failed — {}", plan.rule_id, res.detail));
            }
        }
    }

    CodeScanningAutofixSummary {
        opened,
        already_open,
        manual,
        failed,
        per_repo,
    }
}
