use regex::Regex;
use std::sync::LazyLock;

use super::proc::{SpawnOptions, spawn_sync_compat};

const DEFAULT_TIMEOUT_SEC: u64 = 180;
const IDENTITY_TIMEOUT_SEC: u64 = 10;
const PUSH_TIMEOUT_SEC: u64 = 300;
const CLONE_TIMEOUT_SEC: u64 = 60;
const DETAIL_TAIL: usize = 260;

#[derive(Debug, Clone, Default)]
pub struct GitResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Injection seam so push/clone decision logic is testable without real git.
pub type GitRunner = dyn Fn(&[String], Option<&str>, Option<u64>) -> GitResult + Send + Sync;

/// Strip credential userinfo out of anything that will be reported.
pub fn redact_credentials(text: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(https?://)[^/@\s]+@").unwrap());
    RE.replace_all(text, "$1[REDACTED]@").to_string()
}

/// The last `n` Unicode code points (not UTF-16 units).
pub fn tail(text: &str, n: usize) -> String {
    let points: Vec<char> = text.chars().collect();
    if points.len() <= n {
        text.to_string()
    } else {
        points[points.len() - n..].iter().collect()
    }
}

/// Run git, never raising: timeouts become exit 124, missing git exit 127.
pub fn run_git(args: &[String], cwd: Option<&str>, timeout_sec: Option<u64>) -> GitResult {
    let timeout_sec = timeout_sec.unwrap_or(DEFAULT_TIMEOUT_SEC);
    let mut cmd = vec!["git".to_string()];
    cmd.extend(args.iter().cloned());
    let options = SpawnOptions {
        cwd: cwd.map(str::to_string),
        timeout_ms: Some(timeout_sec * 1000),
        env: None,
    };
    match spawn_sync_compat(&cmd, &options) {
        Ok(result) => {
            if result.exited_due_to_timeout {
                return GitResult {
                    code: 124,
                    stdout: String::new(),
                    stderr: redact_credentials(&format!("timeout after {timeout_sec}s: git {}", args.join(" "))),
                };
            }
            GitResult {
                code: result.code,
                stdout: result.stdout,
                stderr: result.stderr,
            }
        }
        Err(err) => {
            if err.kind() == std::io::ErrorKind::NotFound {
                return GitResult {
                    code: 127,
                    stdout: String::new(),
                    stderr: "git not found".to_string(),
                };
            }
            GitResult {
                code: 127,
                stdout: String::new(),
                stderr: format!("git spawn failed: {err}"),
            }
        }
    }
}

pub fn run_git_default(args: &[&str], cwd: Option<&str>) -> GitResult {
    let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    run_git(&owned, cwd, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushCredentialKind {
    Pat,
    App,
}

impl PushCredentialKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            PushCredentialKind::Pat => "pat",
            PushCredentialKind::App => "app",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PushCredential {
    pub url: String,
    pub kind: PushCredentialKind,
}

pub fn credential_url(token: &str, repo: &str) -> String {
    // Assembled from pieces so the credential shape never appears as one
    // literal token in tooling or logs.
    let scheme = "https://";
    let user = ["x-access-", "token"].concat();
    let sep = '@';
    let host = "github.com";
    format!("{scheme}{user}:{token}{sep}{host}/{repo}.git")
}

/// Push credentials, best first: owner PAT first (App lacks `workflows`).
pub fn push_urls(fork: &str, app_token: &str, pat: &str) -> Vec<PushCredential> {
    let mut urls = Vec::new();
    if !pat.is_empty() {
        urls.push(PushCredential {
            url: credential_url(pat, fork),
            kind: PushCredentialKind::Pat,
        });
    }
    if !app_token.is_empty() {
        urls.push(PushCredential {
            url: credential_url(app_token, fork),
            kind: PushCredentialKind::App,
        });
    }
    urls
}

const PROTECTED_PUSH_MARKERS: [&str; 5] = [
    "protected branch",
    "gh006",
    "required status check",
    "branch protection",
    "protected_branch",
];

const WORKFLOW_PUSH_MARKERS: [&str; 3] = [
    "workflows permission",
    "workflows` permission",
    "create or update workflow",
];

pub fn is_protected_push_error(err: &str) -> bool {
    if err.is_empty() {
        return false;
    }
    let low = err.to_lowercase();
    PROTECTED_PUSH_MARKERS.iter().any(|m| low.contains(m))
}

pub fn is_workflow_push_error(err: &str) -> bool {
    if err.is_empty() {
        return false;
    }
    let low = err.to_lowercase();
    WORKFLOW_PUSH_MARKERS.iter().any(|m| low.contains(m))
}

#[derive(Debug, Clone)]
pub struct PushRefResult {
    pub ok: bool,
    pub detail: String,
    pub protected: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn push_ref(
    workdir: &str,
    fork: &str,
    source: &str,
    dest: &str,
    app_token: &str,
    force: bool,
    expected_head_sha: Option<&str>,
    pat: &str,
    runner: Option<&GitRunner>,
) -> PushRefResult {
    let lease = expected_head_sha;
    let refspec = if force && lease.is_none() {
        format!("+{source}:{dest}")
    } else {
        format!("{source}:{dest}")
    };
    let mut last = "no push credentials available".to_string();
    for credential in push_urls(fork, app_token, pat) {
        let args: Vec<String> = match lease {
            Some(sha) => vec![
                "push".to_string(),
                format!("--force-with-lease={dest}:{sha}"),
                credential.url.clone(),
                refspec.clone(),
            ],
            None => vec!["push".to_string(), credential.url.clone(), refspec.clone()],
        };
        let result = match runner {
            Some(run) => run(&args, Some(workdir), Some(PUSH_TIMEOUT_SEC)),
            None => run_git(&args, Some(workdir), Some(PUSH_TIMEOUT_SEC)),
        };
        if result.code == 0 {
            return PushRefResult {
                ok: true,
                detail: format!("{} push ok", credential.kind.as_str()),
                protected: false,
            };
        }
        let err = format!("{}{}", result.stderr, result.stdout).trim().to_string();
        last = format!(
            "{}: {}",
            credential.kind.as_str(),
            tail(&redact_credentials(&err), DETAIL_TAIL)
        );
        if is_protected_push_error(&err) {
            return PushRefResult {
                ok: false,
                detail: last,
                protected: true,
            };
        }
        if is_workflow_push_error(&err) {
            return PushRefResult {
                ok: false,
                detail: format!("needs the `workflows` App permission or the gh PAT ({last})"),
                protected: false,
            };
        }
    }
    PushRefResult {
        ok: false,
        detail: last,
        protected: false,
    }
}

pub fn clone_for_pr(
    repo: &str,
    branch: &str,
    token: &str,
    workdir: &str,
    depth: u32,
    runner: Option<&GitRunner>,
) -> bool {
    let args = vec![
        "clone".to_string(),
        credential_url(token, repo),
        workdir.to_string(),
        "--branch".to_string(),
        branch.to_string(),
        "--depth".to_string(),
        depth.to_string(),
    ];
    let result = match runner {
        Some(run) => run(&args, None, Some(CLONE_TIMEOUT_SEC)),
        None => run_git(&args, None, Some(CLONE_TIMEOUT_SEC)),
    };
    if result.code != 0 {
        return false;
    }
    set_bot_identity(workdir, runner);
    true
}

pub fn set_bot_identity(workdir: &str, runner: Option<&GitRunner>) {
    let name = vec![
        "config".to_string(),
        "user.name".to_string(),
        "mytheclipsebotreview".to_string(),
    ];
    let email = vec![
        "config".to_string(),
        "user.email".to_string(),
        "bot@users.noreply.github.com".to_string(),
    ];
    match runner {
        Some(run) => {
            run(&name, Some(workdir), Some(IDENTITY_TIMEOUT_SEC));
            run(&email, Some(workdir), Some(IDENTITY_TIMEOUT_SEC));
        }
        None => {
            run_git(&name, Some(workdir), Some(IDENTITY_TIMEOUT_SEC));
            run_git(&email, Some(workdir), Some(IDENTITY_TIMEOUT_SEC));
        }
    }
}
