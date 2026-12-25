//! Fork config + PR-Agent webhook sync — the daily sync, replacing the legacy
//! `sync-pr-agent-hooks-daily` job. Ported from `legacy/worker/src/ops/syncHooks.ts`.

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::ops::repo_list::list_all_owned_repos;
use crate::worker::ops::security::{
    AlertsResult, enable_automated_security_fixes, enable_vulnerability_alerts, fetch_open_dependabot_alerts_result,
};
use crate::worker::ops::vuln_fixer::{
    Lane, derivable_lanes, has_patch, lanes_in_config, missing_lanes, with_derived_lanes,
};
use crate::worker::templates::template_body;
use base64::Engine as _;

pub const OWNER_DEFAULT: &str = "MythEclipse";
pub const PR_AGENT_WEBHOOK_URL: &str = "https://pr-agent.asepharyana.my.id/api/v1/github_webhooks";
pub const WEBHOOK_EVENTS: [&str; 4] = [
    "issue_comment",
    "pull_request",
    "pull_request_review",
    "pull_request_review_comment",
];
pub const GMW_REPO: &str = "asepharyana/GMW";
pub const DEPENDABOT_FILE: &str = "dependabot.yml";
pub const GMW_DEPENDABOT_FILE: &str = "dependabot-gmw.yml";
pub const AUTO_MERGE_FILE: &str = "dependabot-auto-merge.yml";
pub const CODEQL_FILE: &str = "codeql.yml";
pub const AUTO_MERGE_OPTOUT_LABEL: &str = "dependabot-no-auto-merge";
pub const AUTO_MERGE_POLICY_NAME: &str = "Allow pull_request_target for Dependabot auto-merge";

const GITHUB_DIR: &str = ".github";
const WORKFLOWS_DIR: &str = ".github/workflows";
const LEGACY_AUTO_MERGE_PATH: &str = ".github/dependabot-auto-merge.yml";

fn dependabot_file_for(repo: &str) -> &str {
    if repo == GMW_REPO {
        GMW_DEPENDABOT_FILE
    } else {
        DEPENDABOT_FILE
    }
}

fn dependabot_path_for(repo: &str) -> String {
    format!("{GITHUB_DIR}/{}", dependabot_file_for(repo))
}

fn dependabot_template_for(repo: &str) -> &'static str {
    template_body(dependabot_file_for(repo)).expect("Dependabot template embedded in binary")
}

pub struct SyncHooksDeps {
    pub api: std::sync::Arc<GitHubApi>,
    pub gh_token: String,
    pub webhook_secret: String,
    pub sync_security: bool,
    pub derive_vuln_lanes: bool,
    pub dry: bool,
}

#[derive(Clone, Debug)]
pub struct LaneCoverage {
    pub repo: String,
    pub alerts: usize,
    pub unreachable: usize,
    pub unfixable: usize,
    pub added: Vec<Lane>,
}

#[derive(Clone, Debug)]
pub struct SyncSummary {
    pub lines: Vec<String>,
    pub ok: usize,
    pub skip: usize,
    pub lanes: Option<Vec<LaneCoverage>>,
}

struct Step {
    ok: bool,
    line: String,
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

/// Decode a `GET /repos/{repo}/contents/{path}` body to the file's bytes.
///
/// GitHub base64-wraps `content` at 60 characters with newlines between the
/// lines; the whitespace strip normalises that so a conditional write is
/// conditional in production.
fn decode_content(data: &serde_json::Value) -> Option<String> {
    let body = data.get("content").and_then(|v| v.as_str())?;
    let encoding = data.get("encoding").and_then(|v| v.as_str()).unwrap_or("");
    if encoding == "base64" {
        let raw: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if raw.is_empty() {
            return Some(String::new());
        }
        base64::engine::general_purpose::STANDARD
            .decode(raw)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    } else {
        Some(body.to_string())
    }
}

/// Step 1 — make sure the repo has the pr-agent webhook.
async fn sync_hook(api: &GitHubApi, repo: &str, token: &str, secret: &str, dry: bool) -> Step {
    let res = api
        .request("GET", &format!("/repos/{repo}/hooks"), token_opts(token))
        .await;
    let hooks = if res.status == 200 { res.data.as_array() } else { None };
    if hooks
        .map(|h| {
            h.iter().any(|hook| {
                hook.get("config").and_then(|c| c.get("url")).and_then(|u| u.as_str()) == Some(PR_AGENT_WEBHOOK_URL)
            })
        })
        .unwrap_or(false)
    {
        return Step {
            ok: false,
            line: format!("⏭️  {repo}: pr-agent webhook already present"),
        };
    }

    if dry {
        return Step {
            ok: true,
            line: format!("DRY {repo}: pr-agent webhook would be created"),
        };
    }

    let created = api
        .request(
            "POST",
            &format!("/repos/{repo}/hooks"),
            token_opts_json(
                token,
                serde_json::json!({
                    "name": "web",
                    "active": true,
                    "events": WEBHOOK_EVENTS,
                    "config": {
                        "url": PR_AGENT_WEBHOOK_URL,
                        "content_type": "json",
                        "secret": secret,
                    },
                }),
            ),
        )
        .await;
    if created.status == 200 || created.status == 201 {
        Step {
            ok: true,
            line: format!("✅ {repo}: pr-agent webhook created"),
        }
    } else {
        Step {
            ok: false,
            line: format!("⏭️  {repo}: pr-agent webhook not created (HTTP {})", created.status),
        }
    }
}

/// Step — make sure the repo's Actions policy allows `pull_request_target`
/// for the auto-merge workflow.
///
/// GitHub blocks `pull_request_target` on public repositories by default: the
/// run ends in `startup_failure` with zero jobs and no logs. The auto-merge
/// workflow deliberately runs from the base branch with a write token, so the
/// repository opts back in with an explicit policy scoped to that one workflow
/// file. The policy is idempotent by name — a repo that already has it is left
/// alone.
async fn sync_auto_merge_policy(api: &GitHubApi, repo: &str, token: &str, dry: bool) -> Step {
    let listed = api
        .request("GET", &format!("/repos/{repo}/actions/policies"), token_opts(token))
        .await;
    if listed.status != 200 {
        return Step {
            ok: false,
            line: format!(
                "⏭️  {repo}: Actions policies unreadable (HTTP {}) — auto-merge policy left alone",
                listed.status
            ),
        };
    }
    let exists = listed
        .data
        .get("policies")
        .and_then(|v| v.as_array())
        .map(|policies| {
            policies
                .iter()
                .any(|p| p.get("name").and_then(|n| n.as_str()) == Some(AUTO_MERGE_POLICY_NAME))
        })
        .unwrap_or(false);
    if exists {
        return Step {
            ok: false,
            line: format!("⏭️  {repo}: auto-merge Actions policy already present"),
        };
    }

    if dry {
        return Step {
            ok: true,
            line: format!("DRY {repo}: auto-merge Actions policy would be created"),
        };
    }

    let created = api
        .request(
            "POST",
            &format!("/repos/{repo}/actions/policies"),
            token_opts_json(
                token,
                serde_json::json!({
                    "name": AUTO_MERGE_POLICY_NAME,
                    "enforcement": "active",
                    "conditions": {
                        "workflow_path": {
                            "include": [format!("{WORKFLOWS_DIR}/{AUTO_MERGE_FILE}")],
                            "exclude": [],
                        }
                    },
                    "rules": [{
                        "type": "restrict_action_events",
                        "parameters": { "allowed_events": ["pull_request_target"] }
                    }],
                }),
            ),
        )
        .await;
    if created.status == 200 || created.status == 201 {
        Step {
            ok: true,
            line: format!("✅ {repo}: auto-merge Actions policy created"),
        }
    } else {
        Step {
            ok: false,
            line: format!(
                "⏭️  {repo}: auto-merge Actions policy not created (HTTP {})",
                created.status
            ),
        }
    }
}

/// Step 2/4 — make sure the auto-merge opt-out label exists.
async fn sync_opt_out_label(api: &GitHubApi, repo: &str, token: &str, dry: bool) -> Step {
    let existing = api
        .request(
            "GET",
            &format!("/repos/{repo}/labels/{}", AUTO_MERGE_OPTOUT_LABEL),
            token_opts(token),
        )
        .await;
    if existing.status == 200 {
        return Step {
            ok: false,
            line: format!("⏭️  {repo}: `{AUTO_MERGE_OPTOUT_LABEL}` label already present"),
        };
    }

    if dry {
        return Step {
            ok: true,
            line: format!("DRY {repo}: `{AUTO_MERGE_OPTOUT_LABEL}` label would be created"),
        };
    }

    let created = api
        .request(
            "POST",
            &format!("/repos/{repo}/labels"),
            token_opts_json(
                token,
                serde_json::json!({
                    "name": AUTO_MERGE_OPTOUT_LABEL,
                    "color": "fbca04",
                    "description": "Keep this Dependabot PR open — do not auto-merge it",
                }),
            ),
        )
        .await;
    if created.status == 200 || created.status == 201 {
        Step {
            ok: true,
            line: format!("✅ {repo}: `{AUTO_MERGE_OPTOUT_LABEL}` label created"),
        }
    } else if created.status == 422 {
        Step {
            ok: false,
            line: format!("⏭️  {repo}: `{AUTO_MERGE_OPTOUT_LABEL}` label already exists"),
        }
    } else {
        Step {
            ok: false,
            line: format!(
                "⏭️  {repo}: `{AUTO_MERGE_OPTOUT_LABEL}` label not created (HTTP {})",
                created.status
            ),
        }
    }
}

/// Step 3/4 — make sure one repo file matches its template.
async fn sync_file(api: &GitHubApi, repo: &str, path: &str, body: &str, token: &str, dry: bool) -> Step {
    let api_path = format!("/repos/{repo}/contents/{path}");
    let current = api.request("GET", &api_path, token_opts(token)).await;

    if current.status == 200 {
        if decode_content(&current.data).as_deref() == Some(body) {
            return Step {
                ok: false,
                line: format!("⏭️  {repo}: `{path}` already in sync"),
            };
        }
        if dry {
            return Step {
                ok: true,
                line: format!("DRY {repo}: `{path}` would be updated"),
            };
        }
        let sha = current.data.get("sha").and_then(|v| v.as_str()).unwrap_or("");
        let written = api
            .request(
                "PUT",
                &api_path,
                token_opts_json(
                    token,
                    serde_json::json!({
                        "message": format!("chore(deps): sync `{path}` from the ops template"),
                        "content": base64::engine::general_purpose::STANDARD.encode(body),
                        "sha": sha,
                    }),
                ),
            )
            .await;
        if written.status == 200 || written.status == 201 {
            Step {
                ok: true,
                line: format!("✅ {repo}: `{path}` updated"),
            }
        } else {
            Step {
                ok: false,
                line: format!("⏭️  {repo}: `{path}` not updated (HTTP {})", written.status),
            }
        }
    } else if current.status == 404 {
        if dry {
            return Step {
                ok: true,
                line: format!("DRY {repo}: `{path}` would be created"),
            };
        }
        let created = api
            .request(
                "PUT",
                &api_path,
                token_opts_json(
                    token,
                    serde_json::json!({
                        "message": format!("chore(deps): add `{path}` from the ops template"),
                        "content": base64::engine::general_purpose::STANDARD.encode(body),
                    }),
                ),
            )
            .await;
        if created.status == 200 || created.status == 201 {
            Step {
                ok: true,
                line: format!("✅ {repo}: `{path}` created"),
            }
        } else {
            Step {
                ok: false,
                line: format!("⏭️  {repo}: `{path}` not created (HTTP {})", created.status),
            }
        }
    } else {
        Step {
            ok: false,
            line: format!("⏭️  {repo}: `{path}` unreadable (HTTP {}) — left alone", current.status),
        }
    }
}

/// Retire a file that the sync used to install at a path nothing reads.
async fn remove_stale_file(api: &GitHubApi, repo: &str, path: &str, token: &str, dry: bool) -> Step {
    let api_path = format!("/repos/{repo}/contents/{path}");
    let current = api.request("GET", &api_path, token_opts(token)).await;

    if current.status == 404 {
        return Step {
            ok: false,
            line: format!("⏭️  {repo}: `{path}` already absent"),
        };
    }
    if current.status != 200 {
        return Step {
            ok: false,
            line: format!("⏭️  {repo}: `{path}` unreadable (HTTP {}) — left alone", current.status),
        };
    }

    let sha = current.data.get("sha").and_then(|v| v.as_str()).unwrap_or("");
    if sha.is_empty() {
        return Step {
            ok: false,
            line: format!("⏭️  {repo}: `{path}` has no sha — cannot delete safely"),
        };
    }

    if dry {
        return Step {
            ok: true,
            line: format!("DRY {repo}: `{path}` would be removed (stale path)"),
        };
    }

    let removed = api
        .request(
            "DELETE",
            &api_path,
            token_opts_json(
                token,
                serde_json::json!({
                    "message": format!("chore(deps): remove `{path}` — it lives in .github/workflows/"),
                    "sha": sha,
                }),
            ),
        )
        .await;
    if removed.status == 200 || removed.status == 204 {
        Step {
            ok: true,
            line: format!("✅ {repo}: `{path}` removed (stale path)"),
        }
    } else {
        Step {
            ok: false,
            line: format!("⏭️  {repo}: `{path}` not removed (HTTP {})", removed.status),
        }
    }
}

pub struct CodeScanningVerdict {
    pub allowed: bool,
    pub reason: String,
}

fn code_scanning_verdict(is_private: bool, advanced_security_enabled: bool) -> CodeScanningVerdict {
    if advanced_security_enabled {
        CodeScanningVerdict {
            allowed: true,
            reason: "GitHub Advanced Security is enabled".to_string(),
        }
    } else if is_private {
        CodeScanningVerdict {
            allowed: false,
            reason: "private repo without GitHub Advanced Security — CodeQL cannot upload its results, so the workflow would fail on every push".to_string(),
        }
    } else {
        CodeScanningVerdict {
            allowed: true,
            reason: "public repo — code scanning is free".to_string(),
        }
    }
}

async fn code_scanning_for(api: &GitHubApi, repo: &str, token: &str) -> CodeScanningVerdict {
    let res = api.request("GET", &format!("/repos/{repo}"), token_opts(token)).await;
    if res.status != 200 {
        return CodeScanningVerdict {
            allowed: true,
            reason: format!("repo metadata unreadable (HTTP {}) — left alone", res.status),
        };
    }
    let empty_meta = serde_json::Map::new();
    let meta = res.data.as_object().unwrap_or(&empty_meta);
    let advanced_security_enabled = meta
        .get("security_and_analysis")
        .and_then(|sa| sa.get("advanced_security"))
        .and_then(|adv| adv.get("status"))
        .and_then(|s| s.as_str())
        == Some("enabled");
    code_scanning_verdict(
        meta.get("private").and_then(|v| v.as_bool()) == Some(true),
        advanced_security_enabled,
    )
}

/// The Dependabot lanes a repo's tree can actually serve.
///
/// Dependabot records `dependency_file_not_found` for a lane whose directory
/// holds no manifest, which fails the whole scheduled "Dependabot Updates" run.
/// So a lane is emitted only when its manifest is present: `package.json` at
/// the root, `package.json` under `/apps/tauri`, `composer.json`, `Cargo.toml`,
/// `pom.xml`, or a Python manifest. `github-actions` always stays.
pub fn dependabot_lanes_for(root_names: &[String], tauri_package: bool) -> Vec<(String, String)> {
    let has = |name: &str| root_names.iter().any(|n| n == name);
    let mut lanes: Vec<(String, String)> = Vec::new();
    if has("package.json") {
        lanes.push(("npm".to_string(), "/".to_string()));
    }
    if tauri_package {
        lanes.push(("npm".to_string(), "/apps/tauri".to_string()));
    }
    if has("composer.json") {
        lanes.push(("composer".to_string(), "/".to_string()));
    }
    if has("Cargo.toml") {
        lanes.push(("cargo".to_string(), "/".to_string()));
    }
    if has("pom.xml") {
        lanes.push(("maven".to_string(), "/".to_string()));
    }
    if has("requirements.txt") || has("pyproject.toml") || has("Pipfile") || has("setup.py") {
        lanes.push(("pip".to_string(), "/".to_string()));
    }
    lanes.push(("github-actions".to_string(), "/".to_string()));
    lanes
}

fn yaml_scalar(raw: &str) -> String {
    raw.trim().trim_matches('"').trim_matches('\'').to_string()
}

fn entry_field(block: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    block
        .split('\n')
        .map(|l| l.trim())
        .map(|l| l.strip_prefix("- ").unwrap_or(l))
        .find(|l| l.starts_with(&prefix))
        .map(|l| yaml_scalar(&l[prefix.len()..]))
}

/// Drop every `updates:` entry whose `(package-ecosystem, directory)` is not in
/// `keep`, keeping the header comments and every kept entry byte for byte.
///
/// A lane's leading comment block travels with it: comments and blank lines
/// directly above `- package-ecosystem:` belong to that entry, not to the one
/// before it.
pub fn filter_dependabot_template(template: &str, keep: &[(String, String)]) -> String {
    let lines: Vec<&str> = template.split_inclusive('\n').collect();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim_start().starts_with("- package-ecosystem:"))
        .map(|(i, _)| i)
        .collect();
    if starts.is_empty() {
        return template.to_string();
    }
    // Where each entry's comment block begins (and the previous entry ends).
    let lead: Vec<usize> = starts
        .iter()
        .map(|&start| {
            let mut i = start;
            while i > 0 {
                let prev = lines[i - 1].trim();
                if prev.is_empty() || prev.starts_with('#') {
                    i -= 1;
                } else {
                    break;
                }
            }
            i
        })
        .collect();

    let mut out = String::new();
    for line in &lines[..lead[0]] {
        out.push_str(line);
    }
    for idx in 0..starts.len() {
        let end = lead.get(idx + 1).copied().unwrap_or(lines.len());
        let block: String = lines[lead[idx]..end].concat();
        let ecosystem = entry_field(&block, "package-ecosystem").unwrap_or_default();
        let directory = entry_field(&block, "directory").unwrap_or_default();
        if keep.iter().any(|(eco, dir)| *eco == ecosystem && *dir == directory) {
            out.push_str(&block);
        }
    }
    out
}

/// The Dependabot workflow body for a repo: the template filtered to the lanes
/// its tree can serve. With no root listing (API unreadable) the full template
/// is written rather than guessing the tree.
fn dependabot_body_for(root_names: Option<&[String]>, tauri_package: bool, template: &str) -> String {
    match root_names {
        Some(names) => filter_dependabot_template(template, &dependabot_lanes_for(names, tauri_package)),
        None => template.to_string(),
    }
}

/// Which CodeQL languages a repo needs, from the file names at its root.
///
/// NAME-BASED, not content-based: one `GET /contents/` per repo is the cheapest
/// honest signal, and a repo with `package.json` is a JS/TS repo whatever else it
/// holds. Rust is included now that CodeQL supports it with `build-mode: none`.
/// Every repo with any content also gets `actions`, so its workflow files are
/// scanned; a repo with no root entries at all gets nothing.
fn codeql_languages_for(root_names: &[String]) -> Vec<String> {
    if root_names.is_empty() {
        return Vec::new();
    }
    let mut langs: Vec<String> = Vec::new();
    if root_names.iter().any(|n| n == "package.json") {
        langs.push("javascript-typescript".to_string());
    }
    if root_names.iter().any(|n| n == "Cargo.toml") {
        langs.push("rust".to_string());
    }
    if root_names
        .iter()
        .any(|n| n == "pyproject.toml" || n == "requirements.txt")
    {
        langs.push("python".to_string());
    }
    if root_names.iter().any(|n| n == "go.mod") {
        langs.push("go".to_string());
    }
    langs.push("actions".to_string());
    langs
}

/// Whether a recursive git tree holds a Cargo manifest anywhere in the repo.
///
/// A Rust workspace can keep its manifest below the root (`rust/Cargo.toml`,
/// `apps/tauri/Cargo.toml`), which the root-name check cannot see.
fn tree_has_cargo_manifest(tree: &serde_json::Value) -> bool {
    tree.get("tree")
        .and_then(|t| t.as_array())
        .map(|entries| {
            entries.iter().any(|entry| {
                entry
                    .get("path")
                    .and_then(|p| p.as_str())
                    .map(|p| p == "Cargo.toml" || p.ends_with("/Cargo.toml"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// The CodeQL workflow body for a set of languages.
///
/// One matrix `include` entry per language, each with `build-mode: none`, so the
/// matrix has the same shape for interpreted and compiled languages and nothing
/// needs an `autobuild` step.
fn codeql_workflow_body(template: &str, languages: &[String]) -> Result<String, String> {
    if languages.is_empty() {
        return Err("codeql workflow needs at least one language".to_string());
    }
    let entries = languages
        .iter()
        .map(|l| format!("          - language: {l}\n            build-mode: none"))
        .collect::<Vec<_>>()
        .join("\n");
    let body = template.replace("          # __LANGUAGES__", &entries);
    if body.contains("__LANGUAGES__") {
        Err("codeql template still contains the language placeholder after substitution".to_string())
    } else {
        Ok(body)
    }
}

/// The base Dependabot template, for callers that need to reason about coverage.
pub fn dependabot_template_body() -> String {
    template_body("dependabot.yml")
        .expect("dependabot.yml template embedded in binary")
        .to_string()
}

/// The daily run: list the forks, then per fork sync the webhook and the
/// Dependabot files, and return the operator summary.
pub async fn run_sync_hooks(deps: SyncHooksDeps) -> SyncSummary {
    let mut lines: Vec<String> = Vec::new();
    let mut ok: usize = 0;
    let mut skip: usize = 0;
    macro_rules! record {
        ($step:expr $(,)?) => {{
            let step = $step;
            if step.ok {
                ok += 1;
            } else {
                skip += 1;
            }
            lines.push(step.line);
        }};
    }
    let mut coverage: Vec<LaneCoverage> = Vec::new();

    // Lane derivation follows security sync unless explicitly overridden.
    let derive_lanes = deps.derive_vuln_lanes || deps.sync_security;
    let token = deps.gh_token.clone();
    let secret = deps.webhook_secret.clone();
    let dry = deps.dry;

    if token.is_empty() {
        // No credential means no work, and the only honest thing to report is
        // why. No request is attempted.
        lines.push("⚠️  sync-hooks: no GitHub token available — nothing synced".to_string());
        return SyncSummary {
            lines,
            ok: 0,
            skip: 0,
            lanes: None,
        };
    }

    let listed = list_all_owned_repos(&deps.api, &token).await;
    if !listed.ok && listed.repos.is_empty() {
        let status = if listed.ok { 200 } else { listed.status };
        lines.push(format!("⚠️  sync-hooks: repo listing failed (HTTP {status})"));
        return SyncSummary {
            lines,
            ok: 0,
            skip: 0,
            lanes: None,
        };
    }
    if !listed.ok {
        lines.push(format!(
            "⚠️  sync-hooks: repo listing incomplete (HTTP {}) — {} repo(s) synced, the rest were NOT touched",
            listed.status,
            listed.repos.len()
        ));
    }
    let repos: Vec<String> = listed.repos.into_iter().map(|r| r.full_name).collect();

    for repo in repos {
        // The guard is here, before the hook listing, so a missing secret
        // issues no request against the hooks endpoint at all.
        if !secret.is_empty() {
            record!(sync_hook(&deps.api, &repo, &token, &secret, dry).await);
        }

        // One root listing per repo: it decides which Dependabot lanes are
        // valid (a lane without a manifest fails the whole Dependabot run) and
        // which CodeQL languages to scan. An unreadable listing leaves the
        // dependabot body at the full template and skips CodeQL, as before.
        let root = deps
            .api
            .request("GET", &format!("/repos/{repo}/contents/"), token_opts(&token))
            .await;
        let root_names: Option<Vec<String>> = if root.status == 200 {
            Some(
                root.data
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|entry| entry.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default(),
            )
        } else {
            None
        };
        let tauri_package = match &root_names {
            Some(names) if names.iter().any(|n| n == "apps") => {
                deps.api
                    .request(
                        "GET",
                        &format!("/repos/{repo}/contents/apps/tauri/package.json"),
                        token_opts(&token),
                    )
                    .await
                    .status
                    == 200
            }
            _ => false,
        };
        let dependabot_template = dependabot_template_for(&repo);
        let dependabot_body = dependabot_body_for(root_names.as_deref(), tauri_package, dependabot_template);
        let dependabot_template = dependabot_body.as_str();
        if derive_lanes {
            match fetch_open_dependabot_alerts_result(&deps.api, &repo, &token).await {
                AlertsResult { ok: false, status, .. } => {
                    record!(Step {
                        ok: false,
                        line: format!(
                            "⚠️  {repo}: alerts unreadable (HTTP {status}) — `{}` left alone",
                            dependabot_path_for(&repo)
                        )
                    });
                }
                AlertsResult { ok: true, alerts, .. } => {
                    let needs = derivable_lanes(&alerts);
                    let missing = missing_lanes(&needs, &lanes_in_config(dependabot_template));
                    let unreachable: usize = missing.iter().map(|lane| lane.fixable).sum();
                    let unfixable = alerts.iter().filter(|alert| !has_patch(alert)).count();
                    coverage.push(LaneCoverage {
                        repo: repo.clone(),
                        alerts: alerts.len(),
                        unreachable,
                        unfixable,
                        added: missing.clone(),
                    });
                    record!(
                        sync_file(
                            &deps.api,
                            &repo,
                            &dependabot_path_for(&repo),
                            &with_derived_lanes(dependabot_template, &needs),
                            &token,
                            dry,
                        )
                        .await,
                    );
                }
            }
        } else {
            record!(
                sync_file(
                    &deps.api,
                    &repo,
                    &dependabot_path_for(&repo),
                    dependabot_template,
                    &token,
                    dry,
                )
                .await
            );
        }

        record!(
            sync_file(
                &deps.api,
                &repo,
                &format!("{WORKFLOWS_DIR}/{AUTO_MERGE_FILE}"),
                &template_body(AUTO_MERGE_FILE).expect("auto-merge template embedded"),
                &token,
                dry,
            )
            .await,
        );
        record!(sync_opt_out_label(&deps.api, &repo, &token, dry).await);
        record!(sync_auto_merge_policy(&deps.api, &repo, &token, dry).await);

        let verdict = code_scanning_for(&deps.api, &repo, &token).await;
        if !verdict.allowed {
            record!(remove_stale_file(&deps.api, &repo, &format!("{WORKFLOWS_DIR}/{CODEQL_FILE}"), &token, dry,).await,);
        } else if let Some(root_names) = &root_names {
            let mut languages = codeql_languages_for(root_names);
            // A Rust workspace can keep its manifest below the root
            // (`rust/Cargo.toml`, `apps/tauri/Cargo.toml`), which the root-name
            // check cannot see. Probe the recursive tree only when the root did
            // not already say rust.
            if !languages.iter().any(|l| l == "rust") {
                let tree = deps
                    .api
                    .request(
                        "GET",
                        &format!("/repos/{repo}/git/trees/HEAD?recursive=1"),
                        token_opts(&token),
                    )
                    .await;
                if tree.status == 200 && tree_has_cargo_manifest(&tree.data) {
                    let at = languages.iter().position(|l| l == "actions").unwrap_or(languages.len());
                    languages.insert(at, "rust".to_string());
                }
            }
            if !languages.is_empty() {
                match codeql_workflow_body(
                    template_body(CODEQL_FILE).expect("codeql template embedded"),
                    &languages,
                ) {
                    Ok(body) => record!(
                        sync_file(
                            &deps.api,
                            &repo,
                            &format!("{WORKFLOWS_DIR}/{CODEQL_FILE}"),
                            &body,
                            &token,
                            dry,
                        )
                        .await,
                    ),
                    Err(_) => record!(Step {
                        ok: false,
                        line: format!("⚠️  {repo}: codeql workflow could not be rendered"),
                    }),
                }
            }
        }

        record!(remove_stale_file(&deps.api, &repo, LEGACY_AUTO_MERGE_PATH, &token, dry,).await);

        if deps.sync_security {
            if dry {
                record!(Step {
                    ok: true,
                    line: format!("DRY {repo}: vulnerability alerts would be enabled")
                });
                record!(Step {
                    ok: true,
                    line: format!("DRY {repo}: automated security fixes would be enabled")
                });
            } else {
                let alerts = enable_vulnerability_alerts(&deps.api, &repo, &token).await;
                record!(Step {
                    ok: alerts.ok,
                    line: alerts.line
                });
                let fixes = enable_automated_security_fixes(&deps.api, &repo, &token).await;
                record!(Step {
                    ok: fixes.ok,
                    line: fixes.line
                });
            }
        }
    }

    SyncSummary {
        lines,
        ok,
        skip,
        lanes: if derive_lanes { Some(coverage) } else { None },
    }
}
