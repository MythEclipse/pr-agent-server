//! Dependabot security remediation: clone, bump manifests/lockfiles, push
//! branches and open fix PRs. Ported from `legacy/worker/src/ops/vulnAutofix.ts`.

use crate::worker::deps::{TMP_BASE, run_proc};
use crate::worker::git::{GitResult, redact_credentials, run_git, set_bot_identity};
use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::ops::security::fetch_open_dependabot_alerts_result;
use crate::worker::ops::vuln_fixer::{VulnAlert, dependabot_url};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::sync::LazyLock;

fn dedup_vec(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items.into_iter().filter(|v| seen.insert(v.clone())).collect()
}

pub struct VulnAutofixDeps {
    pub api: std::sync::Arc<GitHubApi>,
    pub dry: bool,
    pub report: std::sync::Arc<dyn Fn(String) + Send + Sync>,
}

pub struct RepoFixSummary {
    pub repo: String,
    pub open_alerts: usize,
    pub fixable: usize,
    pub unreadable: bool,
}

pub struct VulnAutofixSummary {
    pub opened: usize,
    pub already_patched: usize,
    pub blocked_upstream: usize,
    pub manual: usize,
    pub failed: usize,
    pub per_repo: Vec<RepoFixSummary>,
}

pub struct ApplyOpts {
    pub token: String,
    pub default_branch: String,
}

pub struct ApplyResult {
    pub ok: bool,
    pub pr_url: Option<String>,
    pub detail: String,
    pub manual: bool,
    pub already_patched: bool,
    pub blocked_upstream: bool,
    pub already_open: bool,
}

enum PrLookup {
    None,
    NoPr,
    Found(i64),
}

const CLONE_DEPTH: u32 = 20;
const UPDATE_TIMEOUT_SEC: u64 = 900;

static CARGO_AMBIGUOUS: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)specification .* is ambiguous").unwrap());
static COMPOSER_RETRY_ON: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new("does not satisfy that requirement|requires php|conflicts with|locked to version|not satisfiable")
        .unwrap()
});
static PNPM_LOCK_BLOCK: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?m)^(?:packages|snapshots):\s*\n((?:(?:[ \t]+\S.*|\s*)\n?)*)").unwrap());
static CARGO_NAME_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"(?m)^\s*name\s*=\s*"([^"]+)""#).unwrap());
static CARGO_VERSION_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"(?m)^\s*version\s*=\s*"([^"]+)""#).unwrap());
static PNPM_PACKAGE_MANAGER_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^pnpm@(\d+)").unwrap());
static YARN_PACKAGE_MANAGER_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^yarn@(\d+)").unwrap());
static JSON_INDENT_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\n([^\S\n]+)").unwrap());
static YAML_NEEDS_QUOTES_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"[:#@<>*&!|]").unwrap());
static OVERRIDES_HEADER_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^overrides:\s*$").unwrap());
static OVERRIDES_BLOCK_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^\s+\S|^\s*$").unwrap());
static COMPOSER_LINE_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)locked to version|conflicts with|requires|satisfiable by").unwrap());
static COMPOSER_NAME_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([a-z0-9][a-z0-9._-]*/[a-z0-9][a-z0-9._-]*)").unwrap());
static NPM_ERESOLVE_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)ERESOLVE|peer dep").unwrap());
static CARGO_PARENT_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"required by package `([A-Za-z0-9_.-]+) v").unwrap());

/// One unit of work: a single package, on a single manifest, in one repo.
#[derive(Debug, Clone)]
pub struct VulnFixPlan {
    pub repo: String,
    /// Dependabot config ecosystem (`npm`, `cargo`, `composer`, …).
    pub ecosystem: String,
    /// The file the alert names — usually the lockfile.
    pub manifest_path: String,
    /// Directory to run the update in, `/` for the repo root.
    pub directory: String,
    pub package_name: String,
    /// The version to move to. Highest patched version across the group.
    pub patched_version: String,
    /// Worst severity in the group, for the PR body.
    pub severity: String,
    pub alert_numbers: Vec<i64>,
    pub ghsa_ids: Vec<String>,
    /// Every alert in this group is on a transitive dependency.
    pub transitive: bool,
    /// The advisory's own vulnerable range.
    pub vulnerable_range: String,
}

/// The update command for a plan, or the reason it needs a human.
pub enum FixCommand {
    Command {
        argv: Vec<String>,
        retry_on: Option<regex::Regex>,
        fallback: Option<Vec<String>>,
    },
    Manual {
        detail: String,
    },
}

pub struct ForcedTarget;
pub enum ForcedTargetKind {
    PackageJson,
    PnpmWorkspaceYaml,
}

pub struct ForcedWrite {
    pub text: String,
    pub label: String,
    pub key: String,
    pub target: ForcedTargetKind,
}

pub struct ForcedOpts<'a> {
    pub scope_to_range: Option<&'a str>,
    pub workspace_yaml: &'a str,
    pub package_manager: &'a str,
}

struct ForceCtx<'a> {
    override_written: &'a mut bool,
    override_label: &'a mut String,
    argv: &'a mut Vec<String>,
    fallback: &'a mut Option<Vec<String>>,
}

/// Dotted-version comparison good enough to pick the highest patch.
pub fn compare_versions(a: &str, b: &str) -> i32 {
    fn split(v: &str) -> (Vec<i64>, Vec<String>) {
        let v = v.strip_prefix('v').unwrap_or(v);
        let mut parts = v.split('-');
        let core = parts.next().unwrap_or("");
        let nums: Vec<i64> = core.split('.').map(|p| p.parse::<i64>().unwrap_or(0)).collect();
        let pre_raw = parts.collect::<Vec<_>>().join("-");
        let pre = if pre_raw.is_empty() {
            Vec::new()
        } else {
            pre_raw.split('.').map(|s| s.to_string()).collect()
        };
        (nums, pre)
    }

    fn compare_pre(a: &[String], b: &[String]) -> i32 {
        let len = a.len().max(b.len());
        for i in 0..len {
            let Some(x) = a.get(i) else { return -1 };
            let Some(y) = b.get(i) else { return 1 };
            if x == y {
                continue;
            }
            let x_num = x.parse::<i64>().map(|n| n.to_string() == x.as_str()).unwrap_or(false);
            let y_num = y.parse::<i64>().map(|n| n.to_string() == y.as_str()).unwrap_or(false);
            return match (x_num, y_num) {
                (true, true) => {
                    let xn: i64 = x.parse().unwrap();
                    let yn: i64 = y.parse().unwrap();
                    if xn < yn { -1 } else { 1 }
                }
                (true, false) => -1,
                (false, true) => 1,
                (false, false) => {
                    if x < y {
                        -1
                    } else {
                        1
                    }
                }
            };
        }
        0
    }

    let (a_nums, a_pre) = split(a);
    let (b_nums, b_pre) = split(b);
    let len = a_nums.len().max(b_nums.len());
    for i in 0..len {
        let x = a_nums.get(i).copied().unwrap_or(0);
        let y = b_nums.get(i).copied().unwrap_or(0);
        if x != y {
            return if x < y { -1 } else { 1 };
        }
    }
    match (a_pre.is_empty(), b_pre.is_empty()) {
        (true, true) => 0,
        (true, false) => 1,
        (false, true) => -1,
        (false, false) => compare_pre(&a_pre, &b_pre),
    }
}

fn worse(a: &str, b: &str) -> String {
    let rank = |s: &str| match s.to_lowercase().as_str() {
        "critical" => 4,
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    };
    if rank(b) > rank(a) {
        b.to_string()
    } else {
        a.to_string()
    }
}

fn basename(path: &str) -> &str {
    path.rsplit_once('/').map(|(_, after)| after).unwrap_or(path)
}

/// Group a repo's open alerts into one plan per (manifest, package).
pub fn plan_vuln_fixes(repo: &str, alerts: &[VulnAlert]) -> Vec<VulnFixPlan> {
    let mut by_key: HashMap<String, VulnFixPlan> = HashMap::new();
    for alert in alerts {
        let patched = alert
            .security_vulnerability
            .first_patched_version
            .as_ref()
            .map(|p| p.identifier.as_str())
            .unwrap_or("");
        if patched.trim().is_empty() {
            continue;
        }
        let pkg = &alert.dependency.package.name;
        let manifest_path = &alert.dependency.manifest_path;
        if pkg.is_empty() || manifest_path.is_empty() {
            continue;
        }
        let ecosystem = alert.dependency.package.ecosystem.clone();
        let key = format!("{manifest_path}\u{0}{pkg}");
        match by_key.get_mut(&key) {
            Some(existing) => {
                if compare_versions(patched, &existing.patched_version) > 0 {
                    existing.patched_version = patched.to_string();
                    // The range that belongs to the patch we keep: scoping a
                    // force to the range of a lower patch would leave the
                    // other advisory reachable.
                    existing.vulnerable_range = alert.security_vulnerability.vulnerable_version_range.clone();
                } else if existing.vulnerable_range.is_empty() {
                    existing.vulnerable_range = alert.security_vulnerability.vulnerable_version_range.clone();
                }
                // A group is "transitive" only if every advisory in it is.
                if alert.dependency.relationship.as_deref() != Some("transitive") {
                    existing.transitive = false;
                }
                existing.severity = worse(existing.severity.as_str(), &alert_severity(alert));
                if !existing.alert_numbers.contains(&alert.number) {
                    existing.alert_numbers.push(alert.number);
                }
                let ghsa = alert.security_advisory.ghsa_id.as_str();
                if !ghsa.is_empty() && !existing.ghsa_ids.iter().any(|g| g == ghsa) {
                    existing.ghsa_ids.push(ghsa.to_string());
                }
            }
            None => {
                by_key.insert(
                    key.clone(),
                    VulnFixPlan {
                        repo: repo.to_string(),
                        ecosystem,
                        manifest_path: manifest_path.clone(),
                        directory: directory_of(manifest_path),
                        package_name: pkg.clone(),
                        patched_version: patched.to_string(),
                        severity: alert_severity(alert),
                        alert_numbers: vec![alert.number],
                        ghsa_ids: {
                            let g = alert.security_advisory.ghsa_id.as_str();
                            if g.is_empty() { Vec::new() } else { vec![g.to_string()] }
                        },
                        transitive: alert.dependency.relationship.as_deref() == Some("transitive"),
                        vulnerable_range: alert.security_vulnerability.vulnerable_version_range.clone(),
                    },
                );
            }
        }
    }
    let mut out: Vec<VulnFixPlan> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        a.manifest_path
            .cmp(&b.manifest_path)
            .then_with(|| a.package_name.cmp(&b.package_name))
    });
    out
}

fn alert_severity(alert: &VulnAlert) -> String {
    if !alert.security_vulnerability.severity.is_empty() {
        alert.security_vulnerability.severity.clone()
    } else {
        alert.security_advisory.severity.clone()
    }
}

/// The ecosystem's own "move this dependency to that version" command.
pub fn fix_command_for(plan: &VulnFixPlan, yarn_berry: bool) -> FixCommand {
    let file = basename(&plan.manifest_path).to_lowercase();
    let pkg = &plan.package_name;
    let ver = &plan.patched_version;
    match file.as_str() {
        "package-lock.json" | "npm-shrinkwrap.json" => {
            let mut argv = vec![
                "npm".to_string(),
                "install".to_string(),
                "--package-lock-only".to_string(),
                "--ignore-scripts".to_string(),
                "--no-audit".to_string(),
                "--no-fund".to_string(),
            ];
            argv.push(format!("{pkg}@{ver}"));
            let mut fallback = argv.clone();
            fallback.push("--legacy-peer-deps".to_string());
            FixCommand::Command {
                argv,
                retry_on: None,
                fallback: Some(fallback),
            }
        }
        "pnpm-lock.yaml" => FixCommand::Command {
            argv: vec![
                "pnpm".to_string(),
                "update".to_string(),
                format!("{pkg}@{ver}"),
                "--lockfile-only".to_string(),
                "--ignore-scripts".to_string(),
            ],
            retry_on: None,
            fallback: None,
        },
        "yarn.lock" => {
            let argv = if yarn_berry {
                vec!["yarn".to_string(), "up".to_string(), format!("{pkg}@{ver}")]
            } else {
                vec!["yarn".to_string(), "upgrade".to_string(), format!("{pkg}@{ver}")]
            };
            FixCommand::Command {
                argv,
                retry_on: None,
                fallback: None,
            }
        }
        "composer.lock" => {
            let argv = vec![
                "composer".to_string(),
                "update".to_string(),
                pkg.clone(),
                "--with-dependencies".to_string(),
                "--no-interaction".to_string(),
                "--no-scripts".to_string(),
            ];
            let fallback = vec![
                "composer".to_string(),
                "update".to_string(),
                pkg.clone(),
                "--with-all-dependencies".to_string(),
                "--no-interaction".to_string(),
                "--no-scripts".to_string(),
                "--ignore-platform-req=php".to_string(),
            ];
            FixCommand::Command {
                argv,
                retry_on: Some(COMPOSER_RETRY_ON.clone()),
                fallback: Some(fallback),
            }
        }
        "cargo.lock" => FixCommand::Command {
            argv: vec![
                "cargo".to_string(),
                "update".to_string(),
                "-p".to_string(),
                pkg.clone(),
                "--precise".to_string(),
                ver.clone(),
            ],
            retry_on: Some(CARGO_AMBIGUOUS.clone()),
            fallback: None,
        },
        "gemfile.lock" => FixCommand::Command {
            argv: vec![
                "bundle".to_string(),
                "update".to_string(),
                pkg.clone(),
                "--conservative".to_string(),
            ],
            retry_on: None,
            fallback: None,
        },
        "uv.lock" => FixCommand::Command {
            argv: vec![
                "uv".to_string(),
                "lock".to_string(),
                "--upgrade-package".to_string(),
                format!("{pkg}=={ver}"),
            ],
            retry_on: None,
            fallback: None,
        },
        "go.sum" | "go.mod" => FixCommand::Command {
            argv: vec!["go".to_string(), "get".to_string(), format!("{pkg}@{ver}")],
            retry_on: None,
            fallback: None,
        },
        _ => FixCommand::Manual {
            detail: format!(
                "no single-command update for {file} ({}) — Dependabot's own lane covers it",
                plan.ecosystem
            ),
        },
    }
}

/// The directory of a manifest path, in the form the update command needs.
fn directory_of(manifest_path: &str) -> String {
    let trimmed = manifest_path.trim_start_matches('/');
    match trimmed.rfind('/') {
        Some(i) => format!("/{}", &trimmed[..i]),
        None => "/".to_string(),
    }
}

/// The declared range for a package in package.json, or `null` when not declared.
pub fn npm_direct_range(manifest: &Value, pkg: &str) -> Option<String> {
    for section in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        let block = match manifest.get(section) {
            Some(b) if b.is_object() => b,
            _ => continue,
        };
        if let Some(range) = block.get(pkg).and_then(|v| v.as_str()) {
            return Some(range.to_string());
        }
    }
    None
}

/// The version npm actually installed at the top level, from the lockfile.
pub fn npm_locked_version(lock_path: &str, pkg: &str) -> Option<String> {
    let raw = fs::read_to_string(lock_path).ok()?;
    let lock: Value = serde_json::from_str(&raw).ok()?;
    lock.get("packages").and_then(|v| v.as_object()).and_then(|packages| {
        packages
            .get(format!("node_modules/{pkg}").as_str())
            .and_then(|e| e.get("version").and_then(|v| v.as_str()))
            .map(|s| s.to_string())
    })
}

/// The install command that re-resolves a lockfile after a forced version
/// has been written into package.json.
pub fn install_only_for(file: &str) -> Vec<String> {
    match file {
        "package-lock.json" | "npm-shrinkwrap.json" => vec![
            "npm".to_string(),
            "install".to_string(),
            "--package-lock-only".to_string(),
            "--ignore-scripts".to_string(),
            "--no-audit".to_string(),
            "--no-fund".to_string(),
        ],
        "pnpm-lock.yaml" => vec![
            "pnpm".to_string(),
            "install".to_string(),
            "--lockfile-only".to_string(),
            "--ignore-scripts".to_string(),
        ],
        "yarn.lock" => vec!["yarn".to_string(), "install".to_string()],
        _ => Vec::new(),
    }
}

/// Turn an advisory's vulnerable range into a selector npm will accept.
pub fn npm_range(range: &str) -> String {
    range
        .split(',')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// How many packages a lockfile records, or `null` when this format does not say.
pub fn lock_package_count(lock_path: &str) -> Option<usize> {
    let raw = fs::read_to_string(lock_path).ok()?;
    let file = basename(lock_path).to_lowercase();
    if file == "package-lock.json" || file == "npm-shrinkwrap.json" {
        let lock: Value = serde_json::from_str(&raw).ok()?;
        let packages = lock
            .get("packages")
            .and_then(|v| v.as_object())
            .map(|p| p.len())
            .unwrap_or(0);
        Some(packages)
    } else if file == "pnpm-lock.yaml" {
        let block = PNPM_LOCK_BLOCK
            .captures(&raw)
            .and_then(|caps| caps.get(1).map(|m| m.as_str()))
            .unwrap_or("");
        let count = block
            .lines()
            .filter(|line| {
                line.len() > 2
                    && line.as_bytes()[..2] == *b"  "
                    && !line.as_bytes()[2..]
                        .first()
                        .map(|c| c.is_ascii_whitespace())
                        .unwrap_or(false)
            })
            .count();
        Some(count)
    } else if file == "cargo.lock" {
        Some(raw.split("[[package]]").count().saturating_sub(1))
    } else {
        None
    }
}

/// Every version of `pkg` a lockfile still resolves, or `null` when the
/// format is not one this can read.
pub fn locked_versions_of(lock_path: &str, pkg: &str) -> Option<Vec<String>> {
    let raw = fs::read_to_string(lock_path).ok()?;
    let file = basename(lock_path).to_lowercase();
    if file == "package-lock.json" || file == "npm-shrinkwrap.json" {
        let lock: Value = serde_json::from_str(&raw).ok()?;
        let mut out: Vec<String> = Vec::new();
        if let Some(packages) = lock.get("packages").and_then(|v| v.as_object()) {
            for (path, entry) in packages {
                if path.ends_with(&format!("node_modules/{pkg}")) {
                    if let Some(v) = entry.get("version").and_then(|v| v.as_str()) {
                        out.push(v.to_string());
                    }
                }
            }
        } else {
            let deps = lock.get("dependencies").and_then(|v| v.as_object())?;
            walk_npm_deps(deps, pkg, &mut out);
        }
        Some(out)
    } else if file == "cargo.lock" {
        let mut out: Vec<String> = Vec::new();
        for block in raw.split("[[package]]").skip(1) {
            let name = CARGO_NAME_RE
                .captures(block)
                .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()));
            let version = CARGO_VERSION_RE
                .captures(block)
                .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()));
            if name.as_deref() == Some(pkg) {
                if let Some(v) = version {
                    out.push(v);
                }
            }
        }
        Some(out)
    } else if file == "composer.lock" {
        let lock: Value = serde_json::from_str(&raw).ok()?;
        let mut out: Vec<String> = Vec::new();
        let packages = lock
            .get("packages")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let packages_dev = lock
            .get("packages-dev")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for entry in packages.iter().chain(packages_dev.iter()) {
            if entry.get("name").and_then(|v| v.as_str()) == Some(pkg) {
                if let Some(v) = entry.get("version").and_then(|v| v.as_str()) {
                    out.push(v.to_string());
                }
            }
        }
        Some(out)
    } else if file == "pnpm-lock.yaml" {
        let escaped = regex::escape(pkg);
        let re = regex::Regex::new(&format!(r#"(?m)^\s*'?/?{escaped}[@/]([^:'\s(]+)'?:"#)).unwrap();
        let out: Vec<String> = re
            .captures_iter(&raw)
            .filter_map(|caps| caps.get(1).map(|m| m.as_str().to_string()))
            .collect();
        Some(out)
    } else {
        None
    }
}

fn walk_npm_deps(deps: &serde_json::Map<String, Value>, pkg: &str, out: &mut Vec<String>) {
    for (name, entry) in deps {
        if name == pkg {
            if let Some(v) = entry.get("version").and_then(|v| v.as_str()) {
                out.push(v.to_string());
            }
        }
        if let Some(child) = entry.get("dependencies").and_then(|v| v.as_object()) {
            walk_npm_deps(child, pkg, out);
        }
    }
}

/// Extract a bare semver-like version string from a pinned range/value (e.g. `"^11.0.31"` -> `"11.0.31"`).
fn extract_pinned_version(raw: &str) -> Option<&str> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches(">=")
        .trim_start_matches("<=")
        .trim_start_matches(['=', '^', '~'])
        .trim();
    trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
        .then_some(trimmed)
}

fn workspace_override_version<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    let lines: Vec<&str> = raw.split('\n').collect();
    let start = lines.iter().position(|line| OVERRIDES_HEADER_RE.is_match(line))?;
    let mut end = start + 1;
    while end < lines.len() && OVERRIDES_BLOCK_RE.is_match(lines[end]) {
        end += 1;
    }
    let escaped = regex::escape(key);
    let key_re = regex::Regex::new(&format!("^\\s+['\"]?{escaped}['\"]?\\s*:\\s*(.*)$")).unwrap();
    for line in &lines[start + 1..end] {
        if let Some(caps) = key_re.captures(line) {
            return caps.get(1).and_then(|m| extract_pinned_version(m.as_str()));
        }
    }
    None
}

/// Write the ecosystem's own "resolve this package to that version" entry
/// into package.json (or pnpm-workspace.yaml for pnpm 10+).
pub fn write_forced_version(
    raw: &str,
    file: &str,
    pkg: &str,
    patched_version: &str,
    opts: ForcedOpts<'_>,
) -> Option<ForcedWrite> {
    let (field, label) = match file {
        "package-lock.json" | "npm-shrinkwrap.json" => (vec!["overrides"], "overrides"),
        "pnpm-lock.yaml" => {
            let major = PNPM_PACKAGE_MANAGER_RE
                .captures(opts.package_manager)
                .and_then(|caps| caps.get(1).map(|m| m.as_str().parse::<u32>().unwrap_or(0)))
                .unwrap_or(0);
            if major > 0 && major < 10 {
                (vec!["pnpm", "overrides"], "pnpm.overrides")
            } else {
                let key = opts
                    .scope_to_range
                    .map_or_else(|| pkg.to_string(), |scope| format!("{pkg}@{}", npm_range(scope)));
                if let Some(existing_ver) = workspace_override_version(opts.workspace_yaml, &key)
                    && compare_versions(patched_version, existing_ver) <= 0
                {
                    return None;
                }
                return Some(ForcedWrite {
                    text: write_workspace_override(opts.workspace_yaml, &key, patched_version),
                    label: "overrides (pnpm-workspace.yaml)".to_string(),
                    key,
                    target: ForcedTargetKind::PnpmWorkspaceYaml,
                });
            }
        }
        "yarn.lock" => {
            if opts.scope_to_range.is_some() {
                return None;
            }
            (vec!["resolutions"], "resolutions")
        }
        _ => return None,
    };

    let mut manifest: Value = serde_json::from_str(raw).ok()?;
    if !manifest.is_object() {
        return None;
    }
    let mut block = manifest.as_object_mut().unwrap();
    for segment in field.iter().take(field.len().saturating_sub(1)) {
        let entry = block.entry(segment.to_string()).or_insert_with(|| Value::Null);
        if !entry.is_object() {
            *entry = Value::Object(serde_json::Map::new());
        }
        block = entry.as_object_mut().unwrap();
    }
    let leaf = field.last().copied().unwrap_or("overrides");
    let key = opts
        .scope_to_range
        .map_or_else(|| pkg.to_string(), |scope| format!("{pkg}@{}", npm_range(scope)));
    let existing = block
        .get(leaf)
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let existing_map = existing.as_object().cloned().unwrap_or_default();
    if let Some(existing_val) = existing_map.get(&key).and_then(Value::as_str)
        && let Some(existing_ver) = extract_pinned_version(existing_val)
        && compare_versions(patched_version, existing_ver) <= 0
    {
        return None;
    }
    let mut new_map = serde_json::Map::with_capacity(existing_map.len() + 1);
    for (k, v) in existing_map {
        new_map.insert(k, v);
    }
    new_map.insert(key.clone(), Value::String(patched_version.to_string()));
    block.insert(leaf.to_string(), Value::Object(new_map));

    let indent = JSON_INDENT_RE
        .captures(raw)
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
        .unwrap_or_else(|| "\t".to_string());
    let text = json_to_string_with_indent(&manifest, &indent) + "\n";
    Some(ForcedWrite {
        text,
        label: label.to_string(),
        key,
        target: ForcedTargetKind::PackageJson,
    })
}

/// Append (or replace) one entry under `overrides:` in a `pnpm-workspace.yaml`.
pub fn write_workspace_override(raw: &str, key: &str, version: &str) -> String {
    let entry = if YAML_NEEDS_QUOTES_RE.is_match(key) {
        format!("  \"{key}\": {version}")
    } else {
        format!("  {key}: {version}")
    };
    let mut lines: Vec<String> = if raw.is_empty() {
        Vec::new()
    } else {
        raw.trim_end().split('\n').map(|s| s.to_string()).collect()
    };
    let start = lines.iter().position(|line| OVERRIDES_HEADER_RE.is_match(line));
    match start {
        None => {
            let mut out = lines.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("overrides:\n");
            out.push_str(&entry);
            out.push('\n');
            out
        }
        Some(start) => {
            let mut end = start + 1;
            while end < lines.len() && OVERRIDES_BLOCK_RE.is_match(&lines[end]) {
                end += 1;
            }
            let escaped = regex::escape(key);
            let key_re = regex::Regex::new(&format!("^\\s+['\"]?{escaped}['\"]?\\s*:")).unwrap();
            let existing = (start + 1..end).position(|i| key_re.is_match(&lines[i]));
            match existing {
                Some(i) => {
                    if let Some(existing_ver) = lines[start + 1 + i]
                        .split_once(':')
                        .and_then(|(_, rhs)| extract_pinned_version(rhs))
                        && compare_versions(version, existing_ver) <= 0
                    {
                        return lines.join("\n") + "\n";
                    }
                    lines[start + 1 + i] = entry;
                    lines.join("\n") + "\n"
                }
                None => {
                    lines.insert(end, entry);
                    lines.join("\n") + "\n"
                }
            }
        }
    }
}

/// Serialize a JSON value keeping the document's own indentation.
fn json_to_string_with_indent(value: &Value, indent: &str) -> String {
    let mut out = String::new();
    emit_value(value, indent, 0, &mut out);
    out
}

fn emit_value(value: &Value, indent: &str, level: usize, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap()),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            let pad = indent.repeat(level + 1);
            let pad_end = indent.repeat(level);
            let last = items.len() - 1;
            for (i, item) in items.iter().enumerate() {
                out.push_str(&pad);
                emit_value(item, indent, level + 1, out);
                out.push_str(if i == last { "\n" } else { ",\n" });
            }
            out.push_str(&pad_end);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            let pad = indent.repeat(level + 1);
            let pad_end = indent.repeat(level);
            let mut iter = map.iter().peekable();
            while let Some((k, v)) = iter.next() {
                out.push_str(&pad);
                out.push_str(&serde_json::to_string(k).unwrap());
                out.push_str(": ");
                emit_value(v, indent, level + 1, out);
                out.push_str(if iter.peek().is_some() { ",\n" } else { "\n" });
            }
            out.push_str(&pad_end);
            out.push('}');
        }
    }
}

/// The packages a composer conflict names as the reason it cannot proceed.
pub fn composer_blockers(output: &str, pkg: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in output.split('\n') {
        if !COMPOSER_LINE_RE.is_match(line) {
            continue;
        }
        for caps in COMPOSER_NAME_RE.captures_iter(line) {
            let name = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if name == pkg || name.starts_with("ext-") || name.starts_with("lib-") {
                continue;
            }
            if !out.contains(&name.to_string()) {
                out.push(name.to_string());
            }
        }
    }
    out.into_iter().take(3).collect()
}

/// Cargo's own words for "that package name matches more than one locked copy".
pub fn cargo_specs_in(output: &str, pkg: &str) -> Vec<String> {
    let escaped = regex::escape(pkg);
    let re = regex::Regex::new(&format!(r"(?m)^\s*{escaped}@(\d[^\s,;]*)\s*$")).unwrap();
    let mut out: Vec<String> = Vec::new();
    for caps in re.captures_iter(output) {
        let version = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        if version.is_empty() {
            continue;
        }
        let spec = format!("{pkg}@{version}");
        if !out.contains(&spec) {
            out.push(spec);
        }
    }
    out
}

/// The `name@version` specifications worth retrying with: every locked copy
/// still below the patched version, ascending.
pub fn cargo_vulnerable_specs(output: &str, pkg: &str, patched_version: &str) -> Vec<String> {
    let mut specs: Vec<(String, String)> = Vec::new();
    for spec in cargo_specs_in(output, pkg) {
        let version = spec[pkg.len() + 1..].to_string();
        if compare_versions(&version, patched_version) >= 0 {
            continue;
        }
        specs.push((spec, version));
    }
    specs.sort_by(|a, b| compare_versions(&a.1, &b.1).cmp(&0));
    specs.into_iter().map(|(spec, _)| spec).collect()
}

/// The one specification worth retrying with, or null when there is not
/// exactly one.
pub fn cargo_vulnerable_spec(output: &str, pkg: &str, patched_version: &str) -> Option<String> {
    let specs = cargo_vulnerable_specs(output, pkg, patched_version);
    (specs.len() == 1).then(|| specs.into_iter().next().unwrap())
}

/// Move a cargo parent crate, disambiguating when the lockfile holds more
/// than one copy of it.
pub fn move_cargo_parent(
    exec: &dyn Fn(&[String], Option<&str>, u64) -> GitResult,
    parent: &str,
    cwd: &str,
    timeout_sec: u64,
) -> GitResult {
    let r = exec(
        &[
            "cargo".to_string(),
            "update".to_string(),
            "-p".to_string(),
            parent.to_string(),
        ],
        Some(cwd),
        timeout_sec,
    );
    if r.code != 0 && CARGO_AMBIGUOUS.is_match(&format!("{}{}", r.stderr, r.stdout)) {
        let specs = cargo_specs_in(&format!("{}{}", r.stderr, r.stdout), parent);
        if !specs.is_empty() {
            let mut failed: Option<GitResult> = None;
            for spec in &specs {
                let retry = exec(
                    &[
                        "cargo".to_string(),
                        "update".to_string(),
                        "-p".to_string(),
                        spec.clone(),
                    ],
                    Some(cwd),
                    timeout_sec,
                );
                if retry.code != 0 {
                    failed = Some(retry);
                    break;
                }
            }
            return failed.unwrap_or(GitResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            });
        }
    }
    r
}

/// A short, stable discriminator for a plan's manifest.
fn manifest_discriminator(plan: &VulnFixPlan) -> String {
    let base = basename(&plan.manifest_path);
    if plan.directory == "/" && base == "package-lock.json" {
        return String::new();
    }
    let hash = hex::encode(Sha256::digest(plan.manifest_path.as_bytes()));
    format!("-{}", &hash[..8])
}

/// The shared `<pkg>-<version><manifest-discriminator>` slug for a plan.
pub fn unit_slug(plan: &VulnFixPlan) -> String {
    let base = format!("{}-{}", plan.package_name, plan.patched_version)
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    let mut collapsed = String::new();
    let mut prev_dash = false;
    for c in base.chars() {
        if c == '-' {
            if prev_dash {
                continue;
            }
            prev_dash = true;
        } else {
            prev_dash = false;
        }
        collapsed.push(c);
    }
    let base = collapsed.trim_start_matches(['.', '-']).trim_end_matches(['.', '-']);
    let base = if base.is_empty() { "dependency" } else { base };
    let base = base.chars().take(60).collect::<String>();
    format!("{base}{}", manifest_discriminator(plan))
}

/// A branch name GitHub will accept: no `@`, no `/` from a scoped package.
pub fn vuln_branch_name(plan: &VulnFixPlan) -> String {
    format!("fix/vuln-{}", unit_slug(plan))
}

/// `https://github.com/<repo>/security/dependabot/<n>` — the page a human opens.
fn alert_url(repo: &str, number: i64) -> String {
    format!("https://github.com/{repo}/security/dependabot/{number}")
}

fn token_opts(token: &str) -> RequestOpts {
    RequestOpts {
        token: Some(token.to_string()),
        ..Default::default()
    }
}

fn token_opts_json(token: &str, json: Value) -> RequestOpts {
    RequestOpts {
        token: Some(token.to_string()),
        json: Some(json),
        ..Default::default()
    }
}

/// The PR body.
pub fn build_vuln_pr_body(plan: &VulnFixPlan, opts: &PrBodyOpts) -> String {
    let advisories = if plan.ghsa_ids.is_empty() {
        "security advisory"
    } else {
        &plan.ghsa_ids.join(", ")
    };
    let links: String = plan
        .alert_numbers
        .iter()
        .map(|n| format!("- [alert #{n}]({})", alert_url(&plan.repo, *n)))
        .collect::<Vec<_>>()
        .join("\n");
    let command = fix_command_for(plan, opts.yarn_berry);
    let argv = match &command {
        FixCommand::Command { argv, .. } if opts.overrides => Some(vec![
            "npm".to_string(),
            "install".to_string(),
            "--package-lock-only".to_string(),
            "--ignore-scripts".to_string(),
            "--no-audit".to_string(),
            "--no-fund".to_string(),
        ]),
        FixCommand::Command { argv, .. } => Some(argv.clone()),
        FixCommand::Manual { .. } => None,
    };
    let command_line = argv
        .map(|a| a.join(" "))
        .unwrap_or_else(|| "(no automatic command)".to_string());
    let mut body = format!(
        "Bumps `{}` to **{}** in `{}` to clear {} ({} severity).\n\n{}\n\nAll alerts on this page: {}\n\nOpened by pr-queue-worker: `automated-security-fixes` was enabled on this repo and the advisory had a published patched version, but no PR had been opened for it, so the worker applied the update itself. The lockfile is the only file this PR should touch; CI and the normal review gate decide whether it merges.\n",
        plan.package_name,
        plan.patched_version,
        plan.manifest_path,
        advisories,
        if plan.severity.is_empty() {
            "unknown"
        } else {
            &plan.severity
        },
        links,
        dependabot_url(&plan.repo),
    );
    if opts.overrides {
        body.push_str("\n**Pinned with `overrides`.** The advisory is on a TRANSITIVE dependency, and `npm install <pkg>@<version>` would \"fix\" it by promoting the package into `dependencies` — a change to this repo's dependency contract that the advisory did not ask for. The `overrides` entry is npm's own idiom: the dependency list stays as it is, the lockfile resolves the vulnerable package to the patched version, and `npm ci` honours it.\n");
    }
    if opts.legacy_peer_deps {
        body.push_str("\n**Resolved with `--legacy-peer-deps`.** npm refused the bump with `ERESOLVE` — a peer conflict this repo already had, between packages unrelated to the advisory. The flag is npm's documented escape hatch; CI still has to install this lockfile before the PR can merge, so a resolution that does not really work fails there rather than here.\n");
    }
    let cd = if plan.directory == "/" {
        "."
    } else {
        plan.directory.as_str()
    };
    let run_line = if opts.legacy_peer_deps {
        format!("{command_line} --legacy-peer-deps")
    } else {
        command_line.clone()
    };
    body.push_str(&format!("Re-run locally with:\n\n```\ncd {cd}\n{run_line}\n```"));
    body
}

pub struct PrBodyOpts {
    pub legacy_peer_deps: bool,
    pub overrides: bool,
    pub yarn_berry: bool,
}

fn head(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

fn failure_result(detail: String) -> ApplyResult {
    ApplyResult {
        ok: false,
        pr_url: None,
        detail,
        manual: false,
        already_patched: false,
        blocked_upstream: false,
        already_open: false,
    }
}

fn manual_result(detail: String) -> ApplyResult {
    ApplyResult {
        ok: false,
        pr_url: None,
        detail,
        manual: true,
        already_patched: false,
        blocked_upstream: false,
        already_open: false,
    }
}

fn already_patched_result(detail: String) -> ApplyResult {
    ApplyResult {
        ok: false,
        pr_url: None,
        detail,
        manual: false,
        already_patched: true,
        blocked_upstream: false,
        already_open: false,
    }
}

fn blocked_upstream_result(detail: String) -> ApplyResult {
    ApplyResult {
        ok: false,
        pr_url: None,
        detail,
        manual: false,
        already_patched: false,
        blocked_upstream: true,
        already_open: false,
    }
}

/// True when a `git status --porcelain` body names `path` as a whole path.
fn porcelain_touches(stdout: &str, path: &str) -> bool {
    for raw in stdout.split('\n') {
        let line = raw.trim_end();
        if line.len() < 4 {
            continue;
        }
        let rest = &line[3..];
        let (from, to) = match rest.split_once(" -> ") {
            Some((f, t)) => (f, Some(t)),
            None => (rest, None),
        };
        if from == path || to.map(|t| t == path).unwrap_or(false) {
            return true;
        }
    }
    false
}

/// Is there already an open PR for this branch?
async fn open_pr_for_branch(api: &GitHubApi, repo: &str, branch: &str, token: &str) -> PrLookup {
    let owner = repo.split('/').next().unwrap_or("");
    let res = api
        .request(
            "GET",
            &format!("/repos/{repo}/pulls?state=open&head={owner}:{branch}&per_page=1"),
            token_opts(token),
        )
        .await;
    if res.status != 200 {
        return PrLookup::NoPr;
    }
    let Some(arr) = res.data.as_array() else {
        return PrLookup::NoPr;
    };
    if arr.is_empty() {
        return PrLookup::NoPr;
    }
    let n = arr[0]
        .get("number")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok())));
    match n {
        Some(n) if n > 0 => PrLookup::Found(n),
        _ => PrLookup::None,
    }
}

/// The remote head of `branch`, or `None` when it does not exist.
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
        .get("object")
        .and_then(|o| o.get("sha").and_then(|s| s.as_str()))
        .map(|s| s.to_string())
}

/// Write the forced version into package.json and switch the command to a
/// plain install.
fn force_version(plan: &VulnFixPlan, pkg_path: &str, workspace_path: &str, ctx: &mut ForceCtx<'_>) -> Option<String> {
    let raw = fs::read_to_string(pkg_path).ok()?;
    let manifest: Value = serde_json::from_str(&raw).ok()?;
    let mut workspace_yaml = String::new();
    let _ = fs::read_to_string(workspace_path).map(|s| workspace_yaml = s);
    let package_manager = manifest.get("packageManager").and_then(|v| v.as_str()).unwrap_or("");
    let file = basename(&plan.manifest_path).to_lowercase();
    let scope_to_range = npm_direct_range(&manifest, &plan.package_name).is_some() && !plan.vulnerable_range.is_empty();
    let opts = ForcedOpts {
        scope_to_range: scope_to_range.then_some(plan.vulnerable_range.as_str()),
        workspace_yaml: &workspace_yaml,
        package_manager,
    };
    let written = write_forced_version(&raw, &file, &plan.package_name, &plan.patched_version, opts)?;
    *ctx.override_written = true;
    *ctx.override_label = written.label.clone();
    let target = match written.target {
        ForcedTargetKind::PnpmWorkspaceYaml => workspace_path,
        ForcedTargetKind::PackageJson => pkg_path,
    };
    let _ = fs::write(target, written.text);
    *ctx.argv = install_only_for(&file);
    *ctx.fallback = if file == "pnpm-lock.yaml" {
        None
    } else {
        let mut fb = ctx.argv.clone();
        fb.push("--legacy-peer-deps".to_string());
        Some(fb)
    };
    Some(written.label)
}

fn retry_reason(why: &str, retry_on: &Option<regex::Regex>) -> bool {
    match retry_on {
        Some(re) => re.is_match(why),
        None => NPM_ERESOLVE_RE.is_match(why),
    }
}

/// One plan, end to end: clone, update, commit, push, open the PR.
pub async fn apply_plan(deps: &VulnAutofixDeps, plan: &VulnFixPlan, opts: &ApplyOpts) -> ApplyResult {
    let branch = vuln_branch_name(plan);
    let workdir = format!("{TMP_BASE}/_vuln_{}_{}", plan.repo.replace('/', "_"), unit_slug(plan));

    match open_pr_for_branch(&deps.api, &plan.repo, &branch, &opts.token).await {
        PrLookup::None => {
            return failure_result(format!(
                "could not read the existing-PR lookup for {branch} — deferring this plan"
            ));
        }
        PrLookup::Found(n) => {
            return ApplyResult {
                ok: true,
                pr_url: None,
                detail: format!("already open as PR #{n}"),
                manual: false,
                already_patched: false,
                blocked_upstream: false,
                already_open: true,
            };
        }
        PrLookup::NoPr => {}
    }

    let _ = fs::remove_dir_all(&workdir);
    let _ = fs::create_dir_all(&workdir);

    // clone default branch, then create/reset the fix branch locally
    let token_url = crate::worker::git::credential_url(&opts.token, &plan.repo);
    let args = vec![
        "clone".to_string(),
        token_url,
        workdir.clone(),
        "--branch".to_string(),
        opts.default_branch.clone(),
        "--depth".to_string(),
        CLONE_DEPTH.to_string(),
    ];
    let cloned = run_git(&args, None, Some(60));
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

    let cwd = if plan.directory == "/" {
        workdir.clone()
    } else {
        format!("{workdir}{}", plan.directory)
    };
    let lock_path = format!("{cwd}/{}", basename(&plan.manifest_path));
    let lock_baseline = lock_package_count(&lock_path);

    let yarn_berry = is_yarn_berry(&workdir, &cwd);
    let command = fix_command_for(plan, yarn_berry);
    let (mut argv, mut fallback, retry_on) = match command {
        FixCommand::Command {
            argv,
            fallback,
            retry_on,
        } => (argv, fallback, retry_on),
        FixCommand::Manual { detail } => {
            let _ = fs::remove_dir_all(&workdir);
            return manual_result(detail);
        }
    };
    let file = basename(&plan.manifest_path).to_lowercase();
    let pkg_path = format!("{cwd}/package.json");
    let is_npm_lock = file == "package-lock.json" || file == "npm-shrinkwrap.json";
    let mut override_written = false;
    let mut override_label = String::new();
    let workspace_path = format!("{workdir}/pnpm-workspace.yaml");
    let mut ctx = ForceCtx {
        override_written: &mut override_written,
        override_label: &mut override_label,
        argv: &mut argv,
        fallback: &mut fallback,
    };

    if is_npm_lock {
        let dir_prefix = if plan.directory == "/" {
            ""
        } else {
            &plan.directory[1..]
        };
        let (_raw, manifest) = match fs::read_to_string(&pkg_path) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(manifest) => (raw, manifest),
                Err(_) => {
                    let _ = fs::remove_dir_all(&workdir);
                    return failure_result(format!(
                        "could not read {dir_prefix}package.json as JSON — the npm update needs it"
                    ));
                }
            },
            Err(_) => {
                let _ = fs::remove_dir_all(&workdir);
                return failure_result(format!(
                    "could not read {dir_prefix}package.json as JSON — the npm update needs it"
                ));
            }
        };
        let direct_range = npm_direct_range(&manifest, &plan.package_name);
        if direct_range.is_some() {
            let locked = npm_locked_version(&lock_path, &plan.package_name);
            let Some(locked) = locked else {
                let _ = fs::remove_dir_all(&workdir);
                return manual_result(format!(
                    "{} is a direct dependency but its installed version could not be read from {} — refusing to move it blind, because npm would rewrite the declared range and could downgrade the package the app imports",
                    plan.package_name,
                    basename(&plan.manifest_path)
                ));
            };
            if compare_versions(&plan.patched_version, &locked) <= 0 {
                let forced = force_version(plan, &pkg_path, &workspace_path, &mut ctx);
                let Some(_forced) = forced else {
                    if let Some(versions) = locked_versions_of(&lock_path, &plan.package_name)
                        && !versions.is_empty()
                        && versions.iter().all(|v| compare_versions(v, &plan.patched_version) >= 0)
                    {
                        let uniq: Vec<String> = dedup_vec(versions);
                        let _ = fs::remove_dir_all(&workdir);
                        return already_patched_result(format!(
                            "{} resolves only {}, all at or above {} — the advisory is stale",
                            basename(&plan.manifest_path),
                            uniq.join(", "),
                            plan.patched_version
                        ));
                    }
                    let _ = fs::remove_dir_all(&workdir);
                    return manual_result(format!(
                        "{} is a direct dependency already at {locked}; the vulnerable copy is nested under another package, and this manifest has no override field to force it with",
                        plan.package_name
                    ));
                };
            }
        } else if force_version(plan, &pkg_path, &workspace_path, &mut ctx).is_none() {
            if let Some(versions) = locked_versions_of(&lock_path, &plan.package_name)
                && !versions.is_empty()
                && versions.iter().all(|v| compare_versions(v, &plan.patched_version) >= 0)
            {
                let uniq: Vec<String> = dedup_vec(versions);
                let _ = fs::remove_dir_all(&workdir);
                return already_patched_result(format!(
                    "{} resolves only {}, all at or above {} — the advisory is stale",
                    basename(&plan.manifest_path),
                    uniq.join(", "),
                    plan.patched_version
                ));
            }
            let _ = fs::remove_dir_all(&workdir);
            return manual_result(format!(
                "could not write an overrides entry for {} into {}",
                plan.package_name,
                basename(&pkg_path)
            ));
        }
    }

    let (program, rest_args) = ctx
        .argv
        .split_first()
        .map(|(p, r)| (p.clone(), r.to_vec()))
        .unwrap_or_default();
    let mut cmd: Vec<String> = vec![program.clone()];
    cmd.extend(rest_args.iter().cloned());
    let mut updated = run_proc(&cmd, Some(&cwd), UPDATE_TIMEOUT_SEC);
    let mut used_fallback = false;
    if updated.code != 0 {
        let why = format!("{}{}", updated.stderr, updated.stdout);
        // 124 is run_proc's timeout sentinel.
        if updated.code == 124 {
            let _ = fs::remove_dir_all(&workdir);
            return failure_result(format!(
                "{program} timed out after {UPDATE_TIMEOUT_SEC}s — left for the next run"
            ));
        }
        // 127 is not a lockfile problem: the ecosystem's tool is not installed
        // on the host running the worker.
        if updated.code == 127 || why.contains("ENOENT") {
            let _ = fs::remove_dir_all(&workdir);
            return failure_result(format!(
                "{program} is not installed on this host — the {} fix needs that tool",
                plan.ecosystem
            ));
        }
        // PNPM will not pin a transitive dependency; its own answer is
        // pnpm.overrides.
        if why.contains("ERR_PNPM_UPDATE_VERSION_ON_INDIRECT_DEP") && !*ctx.override_written {
            let forced = force_version(plan, &pkg_path, &workspace_path, &mut ctx);
            let Some(forced) = forced else {
                let _ = fs::remove_dir_all(&workdir);
                return manual_result(format!(
                    "{} is a TRANSITIVE dependency — pnpm will not pin it, and {} could not take a pnpm.overrides entry",
                    plan.package_name,
                    basename(&pkg_path)
                ));
            };
            let (fprogram, fargs) = ctx
                .argv
                .split_first()
                .map(|(p, r)| (p.clone(), r.to_vec()))
                .unwrap_or_default();
            let mut fcmd: Vec<String> = vec![fprogram.clone()];
            fcmd.extend(fargs.iter().cloned());
            updated = run_proc(&fcmd, Some(&cwd), UPDATE_TIMEOUT_SEC);
            if updated.code != 0 {
                let _ = fs::remove_dir_all(&workdir);
                let fail_why = redact_credentials(&format!("{}{}", updated.stderr, updated.stdout).trim());
                return failure_result(format!(
                    "{fprogram} exited {} after writing {forced}: {}",
                    updated.code,
                    head(&fail_why, 300)
                ));
            }
        } else if why.contains("ERR_PNPM_UPDATE_VERSION_ON_INDIRECT_DEP") {
            let _ = fs::remove_dir_all(&workdir);
            return failure_result(format!(
                "{} is still refused by pnpm as an indirect dependency after {}",
                plan.package_name, &*ctx.override_label
            ));
        }
        // Cargo: the patch can sit outside the parent's requirement.
        if file == "cargo.lock" && why.contains("failed to select a version for the requirement") {
            let parent = CARGO_PARENT_RE
                .captures(&why)
                .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()));
            if let Some(parent) = parent.as_deref().filter(|p| *p != plan.package_name) {
                updated = move_cargo_parent(&run_proc, &parent, &cwd, UPDATE_TIMEOUT_SEC);
                if updated.code != 0 {
                    let _ = fs::remove_dir_all(&workdir);
                    let fail_why = redact_credentials(&format!("{}{}", updated.stderr, updated.stdout).trim());
                    return failure_result(format!(
                        "{} is pinned by {parent}, and moving {parent} failed: {}",
                        plan.package_name,
                        head(&fail_why, 300)
                    ));
                }
            }
        }
        // Cargo: the package name matched more than one locked copy.
        if file == "cargo.lock" && CARGO_AMBIGUOUS.is_match(&why) {
            let candidates = cargo_vulnerable_specs(&why, &plan.package_name, &plan.patched_version);
            let spec = cargo_vulnerable_spec(&why, &plan.package_name, &plan.patched_version);
            if spec.is_none() && candidates.len() > 1 {
                let _ = fs::remove_dir_all(&workdir);
                return manual_result(format!(
                    "{} resolves {} — more than one copy below {}, and the advisory does not say which line it is about, so none was bumped",
                    basename(&plan.manifest_path),
                    candidates.join(", "),
                    plan.patched_version
                ));
            }
            if spec.is_none() {
                let versions = locked_versions_of(&lock_path, &plan.package_name);
                let vulnerable: Vec<String> = versions
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .filter(|v| compare_versions(v, &plan.patched_version) < 0)
                    .cloned()
                    .collect();
                if let Some(versions) = &versions {
                    if vulnerable.is_empty() {
                        let _ = fs::remove_dir_all(&workdir);
                        let detail = if versions.is_empty() {
                            format!(
                                "{} resolves no copy of {} at all — the advisory is stale",
                                basename(&plan.manifest_path),
                                plan.package_name
                            )
                        } else {
                            let uniq: Vec<String> = dedup_vec(versions.iter().cloned());
                            format!(
                                "{} resolves only {}, all at or above {} — the advisory is stale",
                                basename(&plan.manifest_path),
                                uniq.join(", "),
                                plan.patched_version
                            )
                        };
                        return already_patched_result(detail);
                    }
                }
            }
            if let Some(spec) = &spec {
                updated = run_proc(
                    &[
                        "cargo".to_string(),
                        "update".to_string(),
                        "-p".to_string(),
                        spec.clone(),
                        "--precise".to_string(),
                        plan.patched_version.clone(),
                    ],
                    Some(&cwd),
                    UPDATE_TIMEOUT_SEC,
                );
                let retry_why = format!("{}{}", updated.stderr, updated.stdout);
                if updated.code != 0 && retry_why.contains("failed to select a version for the requirement") {
                    let parent = CARGO_PARENT_RE
                        .captures(&retry_why)
                        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()));
                    if let Some(parent) = parent.as_deref().filter(|p| *p != plan.package_name) {
                        updated = move_cargo_parent(&run_proc, &parent, &cwd, UPDATE_TIMEOUT_SEC);
                        if updated.code != 0 {
                            let _ = fs::remove_dir_all(&workdir);
                            let fail_why = redact_credentials(&format!("{}{}", updated.stderr, updated.stdout).trim());
                            return blocked_upstream_result(format!(
                                "{} resolves {spec} and {parent} pins that line — moving {parent} failed: {}",
                                basename(&plan.manifest_path),
                                head(&fail_why, 300)
                            ));
                        }
                    }
                }
            }
        }
        // One retry, only for the reason this command declares.
        if updated.code != 0 {
            if let Some(fb) = ctx.fallback.as_ref().filter(|_| retry_reason(&why, &retry_on)) {
                let mut fcmd: Vec<String> = vec![fb[0].clone()];
                fcmd.extend(fb[1..].iter().cloned());
                updated = run_proc(&fcmd, Some(&cwd), UPDATE_TIMEOUT_SEC);
                used_fallback = updated.code == 0;
                if updated.code != 0 {
                    let _ = fs::remove_dir_all(&workdir);
                    let blockers = if fb[0] == "composer" {
                        composer_blockers(&format!("{}{}", updated.stderr, updated.stdout), &plan.package_name)
                    } else {
                        Vec::new()
                    };
                    if !blockers.is_empty() {
                        let mut tcmd = vec!["composer".to_string(), "update".to_string(), plan.package_name.clone()];
                        tcmd.extend(blockers.iter().cloned());
                        tcmd.extend([
                            "--with-all-dependencies".to_string(),
                            "--no-interaction".to_string(),
                            "--no-scripts".to_string(),
                            "--ignore-platform-req=php".to_string(),
                        ]);
                        updated = run_proc(&tcmd, Some(&cwd), UPDATE_TIMEOUT_SEC);
                    }
                    if updated.code != 0 {
                        let _ = fs::remove_dir_all(&workdir);
                        let fail_why = redact_credentials(&format!("{}{}", updated.stderr, updated.stdout).trim());
                        let extra = if !blockers.is_empty() {
                            format!(" with {}", blockers.join(", "))
                        } else {
                            String::new()
                        };
                        return manual_result(format!(
                            "{} still cannot resolve {} {}{}: {}",
                            fb[0],
                            plan.package_name,
                            plan.patched_version,
                            extra,
                            head(&fail_why, 300)
                        ));
                    }
                }
            } else if updated.code != 0 {
                let _ = fs::remove_dir_all(&workdir);
                let fail_why = redact_credentials(&format!("{}{}", updated.stderr, updated.stdout).trim());
                return failure_result(format!("{program} exited {}: {}", updated.code, head(&fail_why, 300)));
            }
        }
    }

    // A fix with no diff is not a fix: exact path match, not substring.
    let moved = || {
        let status = run_git(
            &["status".to_string(), "--porcelain".to_string()],
            Some(&workdir),
            Some(60),
        );
        status.code == 0 && porcelain_touches(&status.stdout, &plan.manifest_path)
    };

    // Attempt 2: force it.
    let mut forced_now = false;
    if !moved() && !*ctx.override_written {
        let label = force_version(plan, &pkg_path, &workspace_path, &mut ctx);
        if let Some(label) = label {
            let (fprogram, fargs) = ctx
                .argv
                .split_first()
                .map(|(p, r)| (p.clone(), r.to_vec()))
                .unwrap_or_default();
            let mut fcmd: Vec<String> = vec![fprogram.clone()];
            fcmd.extend(fargs.iter().cloned());
            let forced = run_proc(&fcmd, Some(&cwd), UPDATE_TIMEOUT_SEC);
            forced_now = forced.code == 0;
            if forced.code != 0 {
                let _ = fs::remove_dir_all(&workdir);
                let fail_why = redact_credentials(&format!("{}{}", forced.stderr, forced.stdout).trim());
                return failure_result(format!(
                    "{fprogram} exited {} after writing {label}: {}",
                    forced.code,
                    head(&fail_why, 300)
                ));
            }
        }
    }

    if !moved() {
        let versions = locked_versions_of(&lock_path, &plan.package_name);
        let vulnerable: Vec<String> = versions
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|v| compare_versions(v, &plan.patched_version) < 0)
            .cloned()
            .collect();
        let _ = fs::remove_dir_all(&workdir);
        if let Some(versions) = &versions {
            if vulnerable.is_empty() {
                let detail = if versions.is_empty() {
                    format!(
                        "{} resolves no copy of {} at all — the advisory is stale",
                        basename(&plan.manifest_path),
                        plan.package_name
                    )
                } else {
                    let uniq: Vec<String> = dedup_vec(versions.iter().cloned());
                    format!(
                        "{} resolves only {}, all at or above {} — the advisory is stale",
                        basename(&plan.manifest_path),
                        uniq.join(", "),
                        plan.patched_version
                    )
                };
                return already_patched_result(detail);
            }
        }
        if !vulnerable.is_empty() {
            let uniq: Vec<String> = dedup_vec(vulnerable);
            return blocked_upstream_result(format!(
                "{} still resolves {} — {} is not reachable from this manifest yet",
                basename(&plan.manifest_path),
                uniq.join(", "),
                plan.patched_version
            ));
        }
        return manual_result(format!(
            "the package manager resolved nothing ({program} exited 0){}, and the lockfile could not be read to tell whether anything is still vulnerable",
            if forced_now {
                format!(" even with {override_label}")
            } else {
                String::new()
            }
        ));
    }

    // A moved lockfile is not a fix if the vulnerable version is still in it.
    let still_there: Vec<String> = locked_versions_of(&lock_path, &plan.package_name)
        .unwrap_or_default()
        .iter()
        .filter(|v| compare_versions(v, &plan.patched_version) < 0)
        .cloned()
        .collect();
    if !still_there.is_empty() {
        let _ = fs::remove_dir_all(&workdir);
        let uniq: Vec<String> = dedup_vec(still_there);
        return blocked_upstream_result(format!(
            "{} still resolves {} after the update — {} is outside what this manifest can reach",
            basename(&plan.manifest_path),
            uniq.join(", "),
            plan.patched_version
        ));
    }

    // A lockfile that lost packages is not a fix, and must not reach a PR.
    let lock_after = lock_package_count(&lock_path);
    if let (Some(after), Some(before)) = (lock_after, lock_baseline) {
        if after < before {
            let _ = fs::remove_dir_all(&workdir);
            return failure_result(format!(
                "{} SHRANK from {before} to {after} package(s) — the package manager destroyed the lockfile instead of updating it, so nothing is opened",
                basename(&plan.manifest_path)
            ));
        }
    }

    let ghsa = if plan.ghsa_ids.is_empty() {
        "security advisory"
    } else {
        &plan.ghsa_ids.join(", ")
    };
    let message = format!(
        "fix(deps): bump {} to {} for {ghsa}",
        plan.package_name, plan.patched_version
    );
    let _add = run_git(&["add".to_string(), "-A".to_string()], Some(&workdir), Some(120));
    let committed = run_git(
        &["commit".to_string(), "-m".to_string(), message.clone()],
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

    // PAT first, then the App token: push_urls prefers the PAT.
    let remote_head = existing_branch_head(&deps.api, &plan.repo, &branch, &opts.token).await;
    let mut push_args = vec!["push".to_string()];
    if let Some(sha) = &remote_head {
        push_args.push(format!("--force-with-lease=refs/heads/{branch}:{sha}"));
    }
    push_args.push(crate::worker::git::credential_url(&opts.token, &plan.repo));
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
                serde_json::json!({
                    "title": format!("fix(deps): bump {} to {} (security)", plan.package_name, plan.patched_version),
                    "head": branch,
                    "base": opts.default_branch,
                    "body": build_vuln_pr_body(plan, &PrBodyOpts { legacy_peer_deps: used_fallback, overrides: *ctx.override_written, yarn_berry }),
                }),
            ),
        )
        .await;
    let _ = fs::remove_dir_all(&workdir);
    if created.status == 200 || created.status == 201 {
        let number = created.data.get("number").and_then(|v| v.as_i64()).unwrap_or(0);
        ApplyResult {
            ok: true,
            pr_url: Some(format!("https://github.com/{}/pull/{number}", plan.repo)),
            detail: "PR opened".to_string(),
            manual: false,
            already_patched: false,
            blocked_upstream: false,
            already_open: false,
        }
    } else if created.status == 422 {
        ApplyResult {
            ok: true,
            pr_url: None,
            detail: "PR already exists".to_string(),
            manual: false,
            already_patched: false,
            blocked_upstream: false,
            already_open: true,
        }
    } else {
        failure_result(format!("PR create failed (HTTP {})", created.status))
    }
}

/// True when the repo pins a Yarn 2+ ("Berry") release in packageManager.
fn is_yarn_berry(workdir: &str, cwd: &str) -> bool {
    for path in [format!("{workdir}/package.json"), format!("{cwd}/package.json")] {
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(manifest) = serde_json::from_str::<Value>(&raw) {
                if let Some(declared) = manifest.get("packageManager").and_then(|v| v.as_str()) {
                    let major = YARN_PACKAGE_MANAGER_RE
                        .captures(declared)
                        .and_then(|caps| caps.get(1).map(|m| m.as_str().parse::<u32>().unwrap_or(0)))
                        .unwrap_or(0);
                    if major >= 2 {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Close the alerts whose advisory no longer describes the repo.
pub async fn dismiss_stale_alerts(
    api: &GitHubApi,
    repo: &str,
    token: &str,
    alert_numbers: &[i64],
    comment: &str,
) -> DismissalResult {
    let mut dismissed = 0;
    let mut blocked = 0;
    for number in alert_numbers {
        let res = api
            .request(
                "PATCH",
                &format!("/repos/{repo}/dependabot/alerts/{number}"),
                token_opts_json(
                    token,
                    serde_json::json!({
                        "state": "dismissed",
                        "dismissed_reason": "inaccurate",
                        "dismissed_comment": comment,
                    }),
                ),
            )
            .await;
        if res.status == 200 {
            dismissed += 1;
        } else {
            blocked += 1;
        }
    }
    DismissalResult { dismissed, blocked }
}

pub struct DismissalResult {
    pub dismissed: usize,
    pub blocked: usize,
}

/// Run the fixer over a list of repos.
pub async fn run_vuln_autofix(deps: VulnAutofixDeps, token: &str, repos: &[String]) -> VulnAutofixSummary {
    let mut opened: usize = 0;
    let mut already_patched: usize = 0;
    let mut blocked_upstream: usize = 0;
    let mut manual: usize = 0;
    let mut failed: usize = 0;
    let mut per_repo: Vec<RepoFixSummary> = Vec::new();

    let say = |line: String| {
        (deps.report)(line);
    };

    const MAX_PER_REPO: usize = 5;

    for repo in repos {
        let alerts_result = fetch_open_dependabot_alerts_result(&deps.api, repo, token).await;
        if !alerts_result.ok && alerts_result.alerts.is_empty() {
            failed += 1;
            per_repo.push(RepoFixSummary {
                repo: repo.clone(),
                open_alerts: 0,
                fixable: 0,
                unreadable: true,
            });
            say(format!(
                "   ⚠️  {repo}: alerts unreadable (HTTP {}) — nothing fixed here",
                alerts_result.status
            ));
            continue;
        }
        if !alerts_result.ok {
            say(format!(
                "   ⚠️  {repo}: alert list partially read (HTTP {}) — fixing what was read",
                alerts_result.status
            ));
        }

        let plans = plan_vuln_fixes(repo, &alerts_result.alerts);
        let fixable: usize = plans.iter().map(|p| p.alert_numbers.len()).sum();
        per_repo.push(RepoFixSummary {
            repo: repo.clone(),
            open_alerts: alerts_result.alerts.len(),
            fixable,
            unreadable: false,
        });
        if plans.is_empty() {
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

        let mut taken = 0;
        for plan in &plans {
            let command = fix_command_for(plan, false);
            if let FixCommand::Manual { detail } = &command {
                manual += 1;
                say(format!(
                    "   ℹ️  {repo}: {} on {} needs a human — {detail}",
                    plan.package_name, plan.manifest_path
                ));
                continue;
            }
            if taken >= MAX_PER_REPO {
                say(format!(
                    "   ⏭️  {repo}: {} more fix(es) left for the next run (cap {MAX_PER_REPO}/repo)",
                    plans.len() - taken
                ));
                break;
            }
            if deps.dry {
                taken += 1;
                say(format!(
                    "   🧪 dry run: would bump {} -> {} on {} ({} alert(s))",
                    plan.package_name,
                    plan.patched_version,
                    plan.manifest_path,
                    plan.alert_numbers.len()
                ));
                continue;
            }
            let res = apply_plan(
                &deps,
                plan,
                &ApplyOpts {
                    token: token.to_string(),
                    default_branch: default_branch.clone(),
                },
            )
            .await;
            if !res.already_open {
                taken += 1;
            }
            if res.ok {
                opened += 1;
                say(format!(
                    "   ✅ {repo}: {} -> {} ({} alert(s)) {}",
                    plan.package_name,
                    plan.patched_version,
                    plan.alert_numbers.len(),
                    res.pr_url.as_deref().unwrap_or(&res.detail)
                ));
            } else if res.blocked_upstream {
                blocked_upstream += 1;
                say(format!(
                    "   ⛔ {repo}: {} -> {} blocked upstream — {}",
                    plan.package_name, plan.patched_version, res.detail
                ));
            } else if res.already_patched {
                already_patched += 1;
                let mut note = String::new();
                if !deps.dry && !plan.alert_numbers.is_empty() {
                    let comment = format!(
                        "pr-agent-server: {} resolves no version below {} for {} (checked after running the package manager), so this advisory no longer applies. Verified automatically, not by assumption.",
                        plan.manifest_path, plan.patched_version, plan.package_name
                    );
                    let dismissal = dismiss_stale_alerts(&deps.api, repo, token, &plan.alert_numbers, &comment).await;
                    if dismissal.dismissed > 0 {
                        note = format!(" — {} alert(s) dismissed as inaccurate", dismissal.dismissed);
                    }
                    if dismissal.blocked > 0 {
                        note.push_str(&format!(
                            " — {} could not be dismissed (the App needs `dependabot_alerts: write`)",
                            dismissal.blocked
                        ));
                    }
                }
                say(format!(
                    "   ✔️ {repo}: {} {} — nothing vulnerable left, advisory stale ({} alert(s)){note}",
                    plan.package_name,
                    plan.patched_version,
                    plan.alert_numbers.len()
                ));
            } else if res.manual {
                manual += 1;
                say(format!(
                    "   ℹ️  {repo}: {} -> {} needs a human — {}",
                    plan.package_name, plan.patched_version, res.detail
                ));
            } else {
                failed += 1;
                say(format!(
                    "   ⚠️  {repo}: {} -> {} failed — {}",
                    plan.package_name, plan.patched_version, res.detail
                ));
            }
        }
    }

    VulnAutofixSummary {
        opened,
        already_patched,
        blocked_upstream,
        manual,
        failed,
        per_repo,
    }
}
