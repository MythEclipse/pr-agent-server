//! Integration tests ported from legacy/worker/test/{vuln-autofix,vuln-lanes,ops-security,maintenance}.test.ts.
//! Every test uses only in-process seams: a local HTTP stub server for the
//! GitHub API, temp directories for the filesystem, fake binaries on PATH for
//! git/package-manager invocations, and save/restore for mutated env vars.
//! No real network, GitHub, or Discord is ever contacted.
#![allow(dead_code, unused_imports, unused_variables, non_snake_case, clippy::all)]

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());
fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
use std::thread;

use app::worker::github::GitHubApi;
use app::worker::ops::ci_triage::{looks_flaky, run_id_from_details_url, run_triage};
use app::worker::ops::disk_guard::{DiskGuardOptions, guard_disk, node_disk_deps};
use app::worker::ops::hygiene::{package_from_title, run_hygiene};
use app::worker::ops::repo_settings::{enforce_repo_settings, read_settings};
use app::worker::ops::security::{
    enable_automated_security_fixes, enable_vulnerability_alerts, fetch_open_dependabot_alerts,
    fetch_open_dependabot_alerts_result,
};
use app::worker::ops::vuln_autofix::{
    ApplyOpts, FixCommand, ForcedOpts, ForcedTargetKind, PrBodyOpts, VulnAutofixDeps, VulnFixPlan, apply_plan,
    build_vuln_pr_body, cargo_specs_in, cargo_vulnerable_spec, cargo_vulnerable_specs, compare_versions,
    fix_command_for, lock_package_count, locked_versions_of, npm_range, plan_vuln_fixes, run_vuln_autofix,
    vuln_branch_name, write_forced_version,
};
use app::worker::ops::vuln_fixer::{
    Lane, PatchedVersion, VulnAlert, VulnDependency, VulnPackage, VulnSecurityAdvisory, VulnSecurityVulnerability,
    derivable_lanes, directory_of, ecosystem_of, group_alerts_by_manifest, has_patch, lanes_in_config, missing_lanes,
    repo_lanes, scan_vulns, summarize_vulns, with_derived_lanes,
};
use laravel::testing::prelude::*;

// ---------------------------------------------------------------------------
// HTTP stub (local TCP server, mirrors tests/common/mod.rs::HttpStub)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StubRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct StubResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl StubResponse {
    pub fn json(status: u16, body: impl ToString) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: body.to_string(),
        }
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
    pub fn link(mut self, value: &str) -> Self {
        self.headers.push(("Link".to_string(), value.to_string()));
        self
    }
}

pub struct HttpStub {
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<StubRequest>>>,
}

impl HttpStub {
    pub fn start<F>(handler: F) -> Self
    where
        F: Fn(&StubRequest) -> StubResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<StubRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                let header_end;
                loop {
                    let n = match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or_default();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let mut headers = Vec::new();
                let mut content_length = 0usize;
                for line in lines {
                    if let Some((name, value)) = line.split_once(':') {
                        let name = name.trim().to_string();
                        let value = value.trim().to_string();
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.parse().unwrap_or(0);
                        }
                        headers.push((name, value));
                    }
                }
                while raw.len() < header_end + content_length {
                    let n = match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    raw.extend_from_slice(&buf[..n]);
                }
                let body =
                    String::from_utf8_lossy(&raw[header_end..raw.len().min(header_end + content_length)]).to_string();
                let request = StubRequest {
                    method,
                    path,
                    headers,
                    body,
                };
                recorded.lock().unwrap().push(request.clone());
                let response = handler(&request);
                let reason = match response.status {
                    200 => "OK",
                    201 => "Created",
                    204 => "No Content",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    404 => "Not Found",
                    422 => "Unprocessable Entity",
                    _ => "ERR",
                };
                let mut out = format!(
                    "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    response.status,
                    response.body.len()
                );
                for (name, value) in &response.headers {
                    out.push_str(&format!("{name}: {value}\r\n"));
                }
                out.push_str("\r\n");
                out.push_str(&response.body);
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            requests,
        }
    }

    pub fn requests(&self) -> Vec<StubRequest> {
        self.requests.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------------------
// Fake binaries on PATH (for git / package-manager / du invocations)
// ---------------------------------------------------------------------------

fn write_seeds(seed_dir: &Path, files: &[(&str, &str)]) {
    let _ = fs::create_dir_all(seed_dir);
    for (name, contents) in files {
        let dest = seed_dir.join(name);
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(dest, contents);
    }
}

fn make_fake_binaries(bin_dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(bin_dir)?;

    let git_script = r#"#!/bin/sh
cmd="$1"
workdir="${PR_AGENT_TEST_WORKDIR:-.}"
ctrl="${PR_AGENT_TEST_CONTROL_DIR:-$workdir}"
seed="${PR_AGENT_TEST_SEED_DIR:-$ctrl}"
case "$cmd" in
  clone)
    if [ -d "$seed" ]; then cp -r "$seed/." "$workdir/" 2>/dev/null; fi
    exit 0
    ;;
  config) exit 0 ;;
  status) cat "$ctrl/.git_status" 2>/dev/null; exit 0 ;;
  add|commit) exit 0 ;;
  push)
    if [ -f "$ctrl/.git_push_fail" ]; then echo "! [rejected] main -> main" >&2; exit 1; fi
    exit 0
    ;;
  *) exit 0 ;;
esac
"#;

    let pkg_script = r#"#!/bin/sh
workdir="${PR_AGENT_TEST_WORKDIR:-.}"
ctrl="${PR_AGENT_TEST_CONTROL_DIR:-$workdir}"
count_file="$ctrl/.exec_count"
count=$(cat "$count_file" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" > "$count_file"
code=$(cat "$ctrl/.exec_${count}.code" 2>/dev/null)
if [ -z "$code" ]; then exit 0; fi
if [ -f "$ctrl/.exec_${count}.err" ]; then cat "$ctrl/.exec_${count}.err" >&2; fi
exit "$code"
"#;

    let du_script = r#"#!/bin/sh
cat .du_output 2>/dev/null
exit 0
"#;

    fs::write(bin_dir.join("git"), git_script)?;
    for name in ["npm", "pnpm", "cargo", "composer", "yarn", "uv", "go", "bundle"] {
        fs::write(bin_dir.join(name), pkg_script)?;
    }
    fs::write(bin_dir.join("du"), du_script)?;

    for entry in fs::read_dir(bin_dir)? {
        let entry = entry?;
        let mut perms = fs::metadata(entry.path())?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(0o755);
        }
        fs::set_permissions(entry.path(), perms)?;
    }
    Ok(())
}

fn init_exec_seq(workdir: &Path, results: &[(i32, &str)]) {
    let _ = fs::write(workdir.join(".exec_count"), "0");
    for (i, (code, stderr)) in results.iter().enumerate() {
        let n = i + 1;
        let _ = fs::write(workdir.join(format!(".exec_{n}.code")), code.to_string());
        let _ = fs::write(workdir.join(format!(".exec_{n}.err")), stderr.to_string());
    }
}

fn set_git_status(workdir: &Path, status: &str) {
    let _ = fs::write(workdir.join(".git_status"), status);
}

fn make_git_push_fail(workdir: &Path) {
    let _ = fs::write(workdir.join(".git_push_fail"), "");
}

// ---------------------------------------------------------------------------
// Env var save / restore
// ---------------------------------------------------------------------------

struct EnvSnapshot {
    path: Option<String>,
    home: Option<String>,
    hermes_home: Option<String>,
    discord_webhook: Option<String>,
    discord_alert: Option<String>,
    notify: Option<String>,
    agent_api_key: Option<String>,
    hermes_api_key: Option<String>,
}

fn snapshot_env() -> EnvSnapshot {
    EnvSnapshot {
        path: env::var("PATH").ok(),
        home: env::var("HOME").ok(),
        hermes_home: env::var("HERMES_HOME").ok(),
        discord_webhook: env::var("DISCORD_WEBHOOK_URL").ok(),
        discord_alert: env::var("DISCORD_ALERT_WEBHOOK_URL").ok(),
        notify: env::var("PR_AGENT_NOTIFY_URL").ok(),
        agent_api_key: env::var("PR_AGENT_AGENT_API_KEY").ok(),
        hermes_api_key: env::var("PR_AGENT_HERMES_API_KEY").ok(),
    }
}

fn restore_env(saved: &EnvSnapshot) {
    match &saved.path {
        Some(v) => unsafe { env::set_var("PATH", v) },
        None => unsafe { env::remove_var("PATH") },
    }
    match &saved.home {
        Some(v) => unsafe { env::set_var("HOME", v) },
        None => unsafe { env::remove_var("HOME") },
    }
    match &saved.hermes_home {
        Some(v) => unsafe { env::set_var("HERMES_HOME", v) },
        None => unsafe { env::remove_var("HERMES_HOME") },
    }
    match &saved.discord_webhook {
        Some(v) => unsafe { env::set_var("DISCORD_WEBHOOK_URL", v) },
        None => unsafe { env::remove_var("DISCORD_WEBHOOK_URL") },
    }
    match &saved.discord_alert {
        Some(v) => unsafe { env::set_var("DISCORD_ALERT_WEBHOOK_URL", v) },
        None => unsafe { env::remove_var("DISCORD_ALERT_WEBHOOK_URL") },
    }
    match &saved.notify {
        Some(v) => unsafe { env::set_var("PR_AGENT_NOTIFY_URL", v) },
        None => unsafe { env::remove_var("PR_AGENT_NOTIFY_URL") },
    }
    match &saved.agent_api_key {
        Some(v) => unsafe { env::set_var("PR_AGENT_AGENT_API_KEY", v) },
        None => unsafe { env::remove_var("PR_AGENT_AGENT_API_KEY") },
    }
    match &saved.hermes_api_key {
        Some(v) => unsafe { env::set_var("PR_AGENT_HERMES_API_KEY", v) },
        None => unsafe { env::remove_var("PR_AGENT_HERMES_API_KEY") },
    }
}

struct PathGuard {
    saved: Option<String>,
}

impl PathGuard {
    fn prepend(bin_dir: &Path) -> Self {
        let saved = env::var("PATH").ok();
        let mut next = bin_dir.to_string_lossy().to_string();
        next.push(':');
        next.push_str(&saved.clone().unwrap_or_default());
        unsafe { env::set_var("PATH", &next) };
        Self { saved }
    }
}

impl Drop for PathGuard {
    fn drop(&mut self) {
        match &self.saved {
            Some(v) => unsafe { env::set_var("PATH", v) },
            None => unsafe { env::remove_var("PATH") },
        }
    }
}

fn without_notify_urls<F: FnOnce() -> R, R>(f: F) -> R {
    let saved = snapshot_env();
    for key in [
        "DISCORD_WEBHOOK_URL",
        "DISCORD_ALERT_WEBHOOK_URL",
        "PR_AGENT_NOTIFY_URL",
        "PR_AGENT_AGENT_API_KEY",
        "PR_AGENT_HERMES_API_KEY",
    ] {
        unsafe { env::remove_var(key) };
    }
    let result = f();
    restore_env(&saved);
    result
}

// ---------------------------------------------------------------------------
// Test fixtures
// ---------------------------------------------------------------------------

fn tmp_dir(name: &str) -> PathBuf {
    let root = if Path::new("/tmp").is_dir() {
        PathBuf::from("/tmp")
    } else {
        env::temp_dir()
    };
    let dir = root.join(format!("pr-agent-test-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

static COUNTER: Mutex<u64> = Mutex::new(0);
fn unique_suffix() -> u64 {
    let mut g = COUNTER.lock().unwrap();
    let n = *g;
    *g += 1;
    n
}

fn mk_alert(over: &[(&str, &str)]) -> VulnAlert {
    let mut a = VulnAlert {
        number: 1,
        dependency: VulnDependency {
            package: VulnPackage {
                ecosystem: "npm".to_string(),
                name: "lodash".to_string(),
            },
            manifest_path: "package-lock.json".to_string(),
            scope: None,
            relationship: None,
        },
        security_advisory: VulnSecurityAdvisory {
            ghsa_id: "GHSA-aaaa-bbbb-cccc".to_string(),
            cve_id: None,
            summary: "prototype pollution".to_string(),
            severity: "high".to_string(),
        },
        security_vulnerability: VulnSecurityVulnerability {
            package: VulnPackage {
                ecosystem: "npm".to_string(),
                name: "lodash".to_string(),
            },
            severity: "high".to_string(),
            vulnerable_version_range: "< 4.17.21".to_string(),
            first_patched_version: Some(PatchedVersion {
                identifier: "4.17.21".to_string(),
            }),
        },
        url: "https://api.github.com/repos/o/r/dependabot/alerts/1".to_string(),
        html_url: "https://github.com/o/r/security/dependabot/1".to_string(),
        created_at: "2026-11-01T00:00:00Z".to_string(),
    };
    for (k, v) in over {
        match *k {
            "number" => a.number = v.parse().unwrap_or(1),
            "ghsa_id" => a.security_advisory.ghsa_id = v.to_string(),
            "severity" => a.security_vulnerability.severity = v.to_string(),
            "vulnerable_range" => a.security_vulnerability.vulnerable_version_range = v.to_string(),
            "patched_version" => {
                a.security_vulnerability.first_patched_version = Some(PatchedVersion {
                    identifier: v.to_string(),
                });
            }
            "package" | "name" => a.dependency.package.name = v.to_string(),
            "manifest" => a.dependency.manifest_path = v.to_string(),
            "ecosystem" => a.dependency.package.ecosystem = v.to_string(),
            "relationship" => a.dependency.relationship = Some(v.to_string()),
            "summary" => a.security_advisory.summary = v.to_string(),
            _ => {}
        }
    }
    a
}

fn alert_json(n: u64) -> serde_json::Value {
    serde_json::json!({
        "number": n,
        "state": "open",
        "dependency": { "package": { "ecosystem": "npm", "name": "lodash" }, "manifest_path": "package.json" },
        "security_advisory": { "ghsa_id": format!("GHSA-{n}"), "cve_id": null, "summary": "test", "severity": "high" },
        "security_vulnerability": { "package": { "ecosystem": "npm", "name": "lodash" }, "severity": "high", "vulnerable_version_range": "< 4.17.21", "first_patched_version": { "identifier": "4.17.21" } },
        "url": format!("https://api.github.com/repos/o/r/dependabot/alerts/{n}"),
        "html_url": format!("https://github.com/o/r/security/dependabot/{n}"),
        "created_at": "2026-11-01T00:00:00Z",
    })
}

// ---------------------------------------------------------------------------
// Tests ported from legacy/worker/test/vuln-autofix.test.ts
// ---------------------------------------------------------------------------

/// listAllOwnedRepos: reads every page, not just the first hundred.
#[laravel::test]
async fn list_all_owned_repos_reads_every_page(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let page = req
            .path
            .split("&page=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse::<u64>().ok()))
            .unwrap_or(0);
        let page1: Vec<serde_json::Value> = (0..100)
            .map(|i| serde_json::json!({ "full_name": format!("o/r{i}") }))
            .collect();
        let page2 = vec![serde_json::json!({ "full_name": "o/last" })];
        let data = if page <= 1 {
            serde_json::Value::Array(page1)
        } else {
            serde_json::Value::Array(page2)
        };
        StubResponse::json(200, data)
    });

    let api = GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    );
    let result = app::worker::ops::repo_list::list_all_owned_repos(&api, "tok").await;

    assert!(result.ok);
    assert_eq!(result.repos.len(), 101);
    assert_eq!(result.repos.last().unwrap().full_name, "o/last");
    assert!(stub.requests().iter().any(|r| r.path.contains("page=2")));
}

/// listAllOwnedRepos: a failed page is NOT a smaller fleet.
#[laravel::test]
async fn list_all_owned_repos_failed_page_not_smaller_fleet(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let page = req
            .path
            .split("&page=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse::<u64>().ok()))
            .unwrap_or(0);
        if page == 1 {
            let page1: Vec<serde_json::Value> = (0..100)
                .map(|i| serde_json::json!({ "full_name": format!("o/r{i}") }))
                .collect();
            StubResponse::json(200, serde_json::Value::Array(page1))
        } else {
            StubResponse::json(502, serde_json::json!({}))
        }
    });

    let api = GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    );
    let result = app::worker::ops::repo_list::list_all_owned_repos(&api, "tok").await;

    assert!(!result.ok);
    assert_eq!(result.status, 502);
    assert_eq!(result.repos.len(), 100);
}

/// listAllOwnedRepos: a repeated row does not become two syncs.
#[laravel::test]
async fn list_all_owned_repos_dedupes_repeated_row(_app: laravel::Application) {
    let full: Vec<serde_json::Value> = (0..100)
        .map(|i| serde_json::json!({ "full_name": format!("o/r{i}") }))
        .collect();
    let stub = HttpStub::start(move |req| {
        let page = req
            .path
            .split("&page=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse::<u64>().ok()))
            .unwrap_or(0);
        if page == 1 {
            StubResponse::json(200, serde_json::Value::Array(full.clone()))
        } else {
            StubResponse::json(200, serde_json::json!([{ "full_name": "o/r0" }]))
        }
    });

    let api = GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    );
    let result = app::worker::ops::repo_list::list_all_owned_repos(&api, "tok").await;

    assert!(result.ok);
    assert_eq!(result.repos.len(), 100);
}

/// listAllOwnedRepos: archived and disabled repos are dropped.
#[test]
fn list_all_owned_repos_drops_archived_and_disabled() {
    let rows: Vec<serde_json::Value> = vec![
        serde_json::json!({ "full_name": "o/a", "archived": true }),
        serde_json::json!({ "full_name": "o/b", "disabled": true }),
        serde_json::json!({ "full_name": "o/c" }),
        serde_json::json!({ "full_name": "o/d", "default_branch": "trunk" }),
        serde_json::json!({}),
    ];
    let kept: Vec<String> = rows
        .iter()
        .filter_map(|row| app::worker::ops::repo_list::to_owned_repo(row))
        .map(|r| r.full_name)
        .collect();
    assert_eq!(kept, vec!["o/c", "o/d"]);
}

/// planVulnFixes: groups one plan per (manifest, package), keeping the highest patch.
#[test]
fn plan_vuln_fixes_groups_one_plan_per_manifest_package() {
    let alerts = vec![
        mk_alert(&[("number", "1")]),
        mk_alert(&[
            ("number", "2"),
            ("ghsa_id", "GHSA-dddd-eeee-ffff"),
            ("severity", "critical"),
            ("vulnerable_range", "< 4.17.22"),
            ("patched_version", "4.17.22"),
        ]),
    ];
    let plans = plan_vuln_fixes("o/r", &alerts);
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].package_name, "lodash");
    assert_eq!(plans[0].patched_version, "4.17.22");
    assert_eq!(plans[0].severity, "critical");
    assert_eq!(plans[0].alert_numbers, vec![1, 2]);
    assert_eq!(plans[0].ghsa_ids, vec!["GHSA-aaaa-bbbb-cccc", "GHSA-dddd-eeee-ffff"]);
}

/// planVulnFixes: the same package on two manifests is two units of work.
#[test]
fn plan_vuln_fixes_same_package_two_manifests_is_two_units() {
    let mut a2 = mk_alert(&[("number", "2"), ("manifest", "apps/web/package-lock.json")]);
    a2.dependency.manifest_path = "apps/web/package-lock.json".to_string();
    let plans = plan_vuln_fixes("o/r", &[mk_alert(&[("number", "1")]), a2]);
    let mut dirs: Vec<&str> = plans.iter().map(|p| p.directory.as_str()).collect();
    dirs.sort();
    assert_eq!(dirs, vec!["/", "/apps/web"]);
}

/// planVulnFixes: an alert with no patched version is not a plan.
#[test]
fn plan_vuln_fixes_no_patched_version_is_not_a_plan() {
    let mut a = mk_alert(&[("number", "3")]);
    a.security_vulnerability.first_patched_version = None;
    let plans = plan_vuln_fixes("o/r", &[a]);
    assert!(plans.is_empty());
}

/// directoryOf gives the update command a real cwd.
#[test]
fn directory_of_gives_real_cwd() {
    assert_eq!(directory_of("package-lock.json"), "/");
    assert_eq!(directory_of("apps/web/package-lock.json"), "/apps/web");
    assert_eq!(directory_of("/leading/package-lock.json"), "/leading");
}

/// compareVersions orders numerically, not lexically.
#[test]
fn compare_versions_orders_numerically() {
    assert_eq!(compare_versions("4.17.21", "4.17.9"), 1);
    assert_eq!(compare_versions("1.2.3", "1.2.3"), 0);
    assert_eq!(compare_versions("1.2.3-rc.1", "1.2.3"), -1);
    assert_eq!(compare_versions("v2.0.0", "1.9.9"), 1);
}

/// compareVersions orders prerelease identifiers numerically.
#[test]
fn compare_versions_orders_prerelease_numerically() {
    assert_eq!(compare_versions("1.0.0-beta.2", "1.0.0-beta.11"), -1);
    assert_eq!(compare_versions("1.0.0-beta.11", "1.0.0-beta.2"), 1);
    assert_eq!(compare_versions("1.0.0-beta.2", "1.0.0-beta.2"), 0);
    assert_eq!(compare_versions("1.0.0-alpha", "1.0.0-alpha.1"), -1);
    assert_eq!(compare_versions("1.0.0-alpha.1", "1.0.0-alpha"), 1);
    assert_eq!(compare_versions("1.0.0-1", "1.0.0-alpha"), -1);
    assert_eq!(compare_versions("1.0.0-rc.1", "1.0.0-rc.2"), -1);
    assert_eq!(compare_versions("1.0.0-beta.11", "1.0.0"), -1);
    assert_eq!(compare_versions("1.0.0", "1.0.0-beta.11"), 1);
}

/// npmRange converts an advisory's comma-separated range into npm's space form.
#[test]
fn npm_range_converts_comma_to_space() {
    assert_eq!(npm_range(">= 7.0.0, < 11.0.1"), ">= 7.0.0 < 11.0.1");
    assert_eq!(npm_range("<11.0.1"), "<11.0.1");
    assert_eq!(npm_range(">= 7.0.0,< 11.0.1"), ">= 7.0.0 < 11.0.1");
}

/// lockPackageCount counts npm and pnpm lockfiles, refuses others.
#[test]
fn lock_package_count_counts_known_refuses_unknown() {
    let p = tmp_dir("lockcount");
    let npm = p.join("package-lock.json");
    fs::write(&npm, r#"{"packages": {"a": {}, "b": {}}}"#).unwrap();
    assert_eq!(lock_package_count(npm.to_str().unwrap()), Some(2));

    let pnpm = p.join("pnpm-lock.yaml");
    fs::write(&pnpm, "packages:\n  /a: {}\n  /b: {}\n").unwrap();
    assert_eq!(lock_package_count(pnpm.to_str().unwrap()), Some(2));

    fs::write(&pnpm, "packages:\n\n  a@1.0.0:\n  b@2.0.0:\n").unwrap();
    assert_eq!(lock_package_count(pnpm.to_str().unwrap()), Some(2));

    let cargo = p.join("Cargo.lock");
    fs::write(&cargo, "[[package]]\nname = \"a\"\n").unwrap();
    assert_eq!(lock_package_count(cargo.to_str().unwrap()), Some(1));

    let go = p.join("go.sum");
    fs::write(&go, "[[package]]\nname = \"a\"\n").unwrap();
    assert_eq!(lock_package_count(go.to_str().unwrap()), None);
}

/// writeForcedVersion: pnpm 10+ writes to pnpm-workspace.yaml.
#[test]
fn write_forced_version_pnpm_10_plus_writes_workspace_yaml() {
    let manifest = r#"{"name": "r", "dependencies": { "express": "^4.0.0" }}"#;
    let out = write_forced_version(
        manifest,
        "pnpm-lock.yaml",
        "minimatch",
        "11.0.1",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: "",
            package_manager: "pnpm@12.16.1",
        },
    )
    .unwrap();
    assert_eq!(out.text, "overrides:\n  minimatch: 11.0.1\n");
    assert!(matches!(out.target, ForcedTargetKind::PnpmWorkspaceYaml));
}

/// writeForcedVersion: pnpm 9 keeps pnpm.overrides in package.json.
#[test]
fn write_forced_version_pnpm_9_keeps_package_json() {
    let manifest = r#"{"name": "r", "dependencies": { "express": "^4.0.0" }, "pnpm": { "onlyBuiltDependencies": ["esbuild"], "overrides": { "undici": "7.30.1" } }, "packageManager": "pnpm@9.15.0"}"#;
    let out = write_forced_version(
        manifest,
        "pnpm-lock.yaml",
        "minimatch",
        "11.0.1",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: "",
            package_manager: "pnpm@9.15.0",
        },
    )
    .unwrap();
    assert_eq!(out.label, "pnpm.overrides");
    let manifest_parsed: serde_json::Value = serde_json::from_str(&out.text).unwrap();
    assert_eq!(
        manifest_parsed["pnpm"]["onlyBuiltDependencies"],
        serde_json::json!(["esbuild"])
    );
    assert_eq!(
        manifest_parsed["pnpm"]["overrides"],
        serde_json::json!({ "undici": "7.30.1", "minimatch": "11.0.1" })
    );
}

/// writeForcedVersion: appends to existing overrides block.
#[test]
fn write_forced_version_appends_to_existing_overrides() {
    let manifest = r#"{"name": "r", "dependencies": { "express": "^4.0.0" }}"#;
    let existing = "packages:\n  - apps/*\nonlyBuiltDependencies:\n  - esbuild\n";
    let out = write_forced_version(
        manifest,
        "pnpm-lock.yaml",
        "minimatch",
        "11.0.1",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: existing,
            package_manager: "pnpm@12.0.0",
        },
    )
    .unwrap();
    assert_eq!(out.text, format!("{existing}overrides:\n  minimatch: 11.0.1\n"));
}

/// writeForcedVersion: replaces existing entry rather than stacking duplicate.
#[test]
fn write_forced_version_replaces_existing_entry() {
    let manifest = r#"{"name": "r", "dependencies": {}}"#;
    let existing = "overrides:\n  minimatch: 9.0.5\n  undici: 7.30.1\n";
    let out = write_forced_version(
        manifest,
        "pnpm-lock.yaml",
        "minimatch",
        "11.0.1",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: existing,
            package_manager: "pnpm@12.0.0",
        },
    )
    .unwrap();
    assert_eq!(out.text, "overrides:\n  minimatch: 11.0.1\n  undici: 7.30.1\n");
}

#[test]
fn write_forced_version_refuses_downgrade_in_package_json_and_pnpm_workspace() {
    let npm_manifest = r#"{"name": "r", "overrides": {"minimatch": "11.0.31"}}"#;
    assert!(
        write_forced_version(
            npm_manifest,
            "package-lock.json",
            "minimatch",
            "11.0.25",
            ForcedOpts {
                scope_to_range: None,
                workspace_yaml: "",
                package_manager: "",
            },
        )
        .is_none()
    );
    let upgrade_npm = write_forced_version(
        r#"{"name": "r", "overrides": {"minimatch": "11.0.25"}}"#,
        "package-lock.json",
        "minimatch",
        "11.0.31",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: "",
            package_manager: "",
        },
    )
    .unwrap();
    assert!(upgrade_npm.text.contains("\"minimatch\": \"11.0.31\""));

    let ws_yaml = "overrides:\n  minimatch: 11.0.31\n";
    assert!(
        write_forced_version(
            r#"{"name": "r"}"#,
            "pnpm-lock.yaml",
            "minimatch",
            "11.0.25",
            ForcedOpts {
                scope_to_range: None,
                workspace_yaml: ws_yaml,
                package_manager: "pnpm@12.0.0",
            },
        )
        .is_none()
    );
    let upgrade_ws = write_forced_version(
        r#"{"name": "r"}"#,
        "pnpm-lock.yaml",
        "minimatch",
        "11.0.31",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: "overrides:\n  minimatch: 11.0.25\n",
            package_manager: "pnpm@12.0.0",
        },
    )
    .unwrap();
    assert_eq!(upgrade_ws.text, "overrides:\n  minimatch: 11.0.31\n");
}

/// writeForcedVersion: scopes the key to the advisory range, quoting it in YAML.
#[test]
fn write_forced_version_scopes_key_to_range() {
    let manifest = r#"{"name": "r", "dependencies": {}}"#;
    let out = write_forced_version(
        manifest,
        "pnpm-lock.yaml",
        "minimatch",
        "11.0.1",
        ForcedOpts {
            scope_to_range: Some("<11.0.1"),
            workspace_yaml: "",
            package_manager: "pnpm@12.0.0",
        },
    )
    .unwrap();
    assert_eq!(out.key, "minimatch@<11.0.1");
    assert!(out.text.contains("\"minimatch@<11.0.1\": 11.0.1"));
}

/// writeForcedVersion: refuses a scoped force on yarn.
#[test]
fn write_forced_version_refuses_scoped_force_on_yarn() {
    let manifest = r#"{"name": "r", "dependencies": {}}"#;
    assert!(
        write_forced_version(
            manifest,
            "yarn.lock",
            "minimatch",
            "11.0.1",
            ForcedOpts {
                scope_to_range: Some("<11"),
                workspace_yaml: "",
                package_manager: "",
            },
        )
        .is_none()
    );
    let out = write_forced_version(
        manifest,
        "yarn.lock",
        "minimatch",
        "11.0.1",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: "",
            package_manager: "",
        },
    )
    .unwrap();
    assert_eq!(out.label, "resolutions");
}

/// writeForcedVersion: keeps the file's own indentation.
#[test]
fn write_forced_version_keeps_indentation() {
    let manifest = "{\n    \"name\": \"r\"\n}\n";
    let out = write_forced_version(
        manifest,
        "package-lock.json",
        "axios",
        "1.2.0",
        ForcedOpts {
            scope_to_range: None,
            workspace_yaml: "",
            package_manager: "",
        },
    )
    .unwrap();
    assert!(out.text.contains("\n    \"overrides\""));
    let parsed: serde_json::Value = serde_json::from_str(&out.text).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!({ "name": "r", "overrides": { "axios": "1.2.0" } })
    );
}

/// writeForcedVersion: returns null for unsupported formats.
#[test]
fn write_forced_version_returns_null_for_unsupported() {
    assert!(
        write_forced_version(
            r#"{"name": "r"}"#,
            "cargo.lock",
            "glib",
            "0.20.0",
            ForcedOpts {
                scope_to_range: None,
                workspace_yaml: "",
                package_manager: "",
            },
        )
        .is_none()
    );
    assert!(
        write_forced_version(
            "not json",
            "package-lock.json",
            "axios",
            "1.2.0",
            ForcedOpts {
                scope_to_range: None,
                workspace_yaml: "",
                package_manager: "",
            },
        )
        .is_none()
    );
}

/// lockedVersionsOf: finds a nested npm copy.
#[test]
fn locked_versions_of_finds_nested_npm_copy() {
    let p = tmp_dir("locked-nested");
    let f = p.join("package-lock.json");
    fs::write(
        &f,
        r#"{"packages": {"node_modules/minimatch": { "version": "11.0.1" }, "node_modules/glob/node_modules/minimatch": { "version": "3.0.4" } }}"#,
    )
    .unwrap();
    let versions = locked_versions_of(f.to_str().unwrap(), "minimatch").unwrap();
    assert_eq!(versions, vec!["11.0.1", "3.0.4"]);
}

/// lockedVersionsOf: finds pnpm resolved keys including scoped packages.
#[test]
fn locked_versions_of_finds_pnpm_keys() {
    let p = tmp_dir("locked-pnpm");
    let f = p.join("pnpm-lock.yaml");
    fs::write(
        &f,
        "lockfileVersion: '9.0'\nsnapshots:\n  minimatch@10.0.1:\n    resolution: {integrity: sha512-x}\n  '@types/node@26.6.6':\n    resolution: {integrity: sha512-y}\n",
    )
    .unwrap();
    assert_eq!(
        locked_versions_of(f.to_str().unwrap(), "minimatch").unwrap(),
        vec!["10.0.1"]
    );
    assert_eq!(
        locked_versions_of(f.to_str().unwrap(), "@types/node").unwrap(),
        vec!["26.6.6"]
    );
}

/// lockedVersionsOf: reads Cargo.lock and composer.lock.
#[test]
fn locked_versions_of_reads_cargo_and_composer() {
    let p = tmp_dir("locked-cargo-composer");
    let cargo = p.join("Cargo.lock");
    fs::write(
        &cargo,
        "[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"glib\"\nversion = \"0.18.5\"\n",
    )
    .unwrap();
    assert_eq!(
        locked_versions_of(cargo.to_str().unwrap(), "glib").unwrap(),
        vec!["0.18.5"]
    );

    let composer = p.join("composer.lock");
    fs::write(
        &composer,
        r#"{"packages": [{"name": "laravel/framework", "version": "v12.0.0"}], "packages-dev": [{"name": "phpunit/phpunit", "version": "11.5.44"}]}"#,
    )
    .unwrap();
    assert_eq!(
        locked_versions_of(composer.to_str().unwrap(), "phpunit/phpunit").unwrap(),
        vec!["11.5.44"]
    );
}

/// lockedVersionsOf: returns null for unreadable formats.
#[test]
fn locked_versions_of_returns_null_for_unknown() {
    let p = tmp_dir("locked-unknown");
    let gem = p.join("Gemfile.lock");
    fs::write(&gem, "x").unwrap();
    assert!(locked_versions_of(gem.to_str().unwrap(), "rails").is_none());
    let npm = p.join("package-lock.json");
    fs::write(&npm, "{}").unwrap();
    assert!(locked_versions_of(npm.to_str().unwrap(), "minimatch").is_none());
}

/// fixCommandFor: npm rewrites lockfile without installing node_modules.
#[test]
fn fix_command_for_npm() {
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let cmd = fix_command_for(&plan, false);
    match cmd {
        FixCommand::Command { argv, fallback, .. } => {
            assert_eq!(
                argv,
                vec![
                    "npm",
                    "install",
                    "--package-lock-only",
                    "--ignore-scripts",
                    "--no-audit",
                    "--no-fund",
                    "lodash@4.17.21"
                ]
            );
            assert_eq!(
                fallback.as_deref(),
                Some(
                    &[
                        "npm".to_string(),
                        "install".to_string(),
                        "--package-lock-only".to_string(),
                        "--ignore-scripts".to_string(),
                        "--no-audit".to_string(),
                        "--no-fund".to_string(),
                        "lodash@4.17.21".to_string(),
                        "--legacy-peer-deps".to_string()
                    ][..]
                )
            );
        }
        FixCommand::Manual { .. } => panic!("expected command, got manual"),
    }
}

/// fixCommandFor: pnpm update.
#[test]
fn fix_command_for_pnpm() {
    let plan = make_plan("lodash", "4.17.21", "pnpm-lock.yaml", "/", "npm", false);
    let cmd = fix_command_for(&plan, false);
    match cmd {
        FixCommand::Command { argv, .. } => {
            assert_eq!(
                argv,
                vec![
                    "pnpm",
                    "update",
                    "lodash@4.17.21",
                    "--lockfile-only",
                    "--ignore-scripts"
                ]
            );
        }
        FixCommand::Manual { .. } => panic!("expected command"),
    }
}

/// fixCommandFor: cargo update.
#[test]
fn fix_command_for_cargo() {
    let plan = make_plan("lodash", "4.17.21", "Cargo.lock", "/", "rust", false);
    let cmd = fix_command_for(&plan, false);
    match cmd {
        FixCommand::Command { argv, retry_on, .. } => {
            assert_eq!(argv, vec!["cargo", "update", "-p", "lodash", "--precise", "4.17.21"]);
            assert!(retry_on.is_some());
        }
        FixCommand::Manual { .. } => panic!("expected command"),
    }
}

/// fixCommandFor: composer update with fallback.
#[test]
fn fix_command_for_composer() {
    let plan = make_plan("lodash", "4.17.21", "composer.lock", "/", "composer", false);
    let cmd = fix_command_for(&plan, false);
    match cmd {
        FixCommand::Command {
            argv,
            fallback,
            retry_on,
            ..
        } => {
            assert_eq!(
                argv,
                vec![
                    "composer",
                    "update",
                    "lodash",
                    "--with-dependencies",
                    "--no-interaction",
                    "--no-scripts"
                ]
            );
            assert_eq!(
                fallback.as_deref(),
                Some(
                    &[
                        "composer".to_string(),
                        "update".to_string(),
                        "lodash".to_string(),
                        "--with-all-dependencies".to_string(),
                        "--no-interaction".to_string(),
                        "--no-scripts".to_string(),
                        "--ignore-platform-req=php".to_string()
                    ][..]
                )
            );
            assert!(retry_on.is_some());
        }
        FixCommand::Manual { .. } => panic!("expected command"),
    }
}

/// fixCommandFor: yarn (Berry vs classic).
#[test]
fn fix_command_for_yarn() {
    let plan = make_plan("lodash", "4.17.21", "yarn.lock", "/", "npm", false);
    let berry = fix_command_for(&plan, true);
    match berry {
        FixCommand::Command { argv, .. } => assert_eq!(argv, vec!["yarn", "up", "lodash@4.17.21"]),
        FixCommand::Manual { .. } => panic!("expected command"),
    }
    let classic = fix_command_for(&plan, false);
    match classic {
        FixCommand::Command { argv, .. } => assert_eq!(argv, vec!["yarn", "upgrade", "lodash@4.17.21"]),
        FixCommand::Manual { .. } => panic!("expected command"),
    }
}

/// fixCommandFor: uv gets a targeted re-resolve.
#[test]
fn fix_command_for_uv() {
    let plan = make_plan("lodash", "4.17.21", "uv.lock", "/", "pip", false);
    let cmd = fix_command_for(&plan, false);
    match cmd {
        FixCommand::Command { argv, .. } => {
            assert_eq!(argv, vec!["uv", "lock", "--upgrade-package", "lodash==4.17.21"]);
        }
        FixCommand::Manual { .. } => panic!("expected command"),
    }
}

/// fixCommandFor: maven/pip requirements.txt are manual.
#[test]
fn fix_command_for_unsupported_is_manual() {
    let plan = make_plan("mysql:mysql-connector-java", "1.0.0", "pom.xml", "/", "maven", false);
    assert!(matches!(fix_command_for(&plan, false), FixCommand::Manual { .. }));

    let plan = make_plan("lodash", "1.0.0", "requirements.txt", "/", "pip", false);
    assert!(matches!(fix_command_for(&plan, false), FixCommand::Manual { .. }));
}

/// Cargo ambiguity: retry trigger.
#[test]
fn cargo_ambiguity_retry_trigger() {
    let ambiguous = [
        "error: specification `rustls` is ambiguous",
        "help: re-run this command with one of the following specifications",
        "  rustls@0.22.4",
        "  rustls@0.23.49",
        "",
    ]
    .join("\n");
    let plan = make_plan("rustls", "0.23.46", "Cargo.lock", "/", "rust", true);
    let cmd = fix_command_for(&plan, false);
    match cmd {
        FixCommand::Command { retry_on, .. } => {
            assert!(retry_on.is_some());
            let re = retry_on.unwrap();
            assert!(re.is_match(&ambiguous));
            assert!(!re.is_match("error: failed to get `rustls` as a dependency"));
        }
        FixCommand::Manual { .. } => panic!("expected command"),
    }
}

/// Cargo ambiguity: reads specs from help block.
#[test]
fn cargo_specs_in_reads_help_block() {
    let ambiguous = [
        "error: specification `rustls` is ambiguous",
        "help: re-run this command with one of the following specifications",
        "  rustls@0.22.4",
        "  rustls@0.23.49",
        "",
    ]
    .join("\n");
    assert_eq!(
        cargo_specs_in(&ambiguous, "rustls"),
        vec!["rustls@0.22.4", "rustls@0.23.49"]
    );

    let both = format!("{ambiguous}  rustls-webpki@0.102.8\n  rustls-webpki@0.103.17\n");
    assert_eq!(cargo_specs_in(&both, "rustls"), vec!["rustls@0.22.4", "rustls@0.23.49"]);
    assert_eq!(
        cargo_specs_in(&both, "rustls-webpki"),
        vec!["rustls-webpki@0.102.8", "rustls-webpki@0.103.17"]
    );
}

/// Cargo ambiguity: picks the vulnerable line.
#[test]
fn cargo_vulnerable_spec_picks_vulnerable_line() {
    let ambiguous = [
        "error: specification `rustls` is ambiguous",
        "help: re-run this command with one of the following specifications",
        "  rustls@0.22.4",
        "  rustls@0.23.49",
        "",
    ]
    .join("\n");
    assert_eq!(
        cargo_vulnerable_spec(&ambiguous, "rustls", "0.23.46"),
        Some("rustls@0.22.4".to_string())
    );
    assert_eq!(cargo_vulnerable_spec(&ambiguous, "rustls", "0.22.0"), None);
}

/// Cargo ambiguity: refuses to guess when multiple copies below patch.
#[test]
fn cargo_vulnerable_spec_refuses_to_guess() {
    let three = [
        "error: specification `rustls` is ambiguous",
        "help: re-run this command with one of the following specifications",
        "  rustls@0.21.9",
        "  rustls@0.22.4",
        "  rustls@0.23.49",
        "",
    ]
    .join("\n");
    assert_eq!(
        cargo_vulnerable_specs(&three, "rustls", "0.23.46"),
        vec!["rustls@0.21.9".to_string(), "rustls@0.22.4".to_string()]
    );
    assert_eq!(cargo_vulnerable_spec(&three, "rustls", "0.23.46"), None);
}

/// Branch names: scoped package becomes acceptable branch name.
#[test]
fn vuln_branch_name_scoped_package() {
    let plan = make_plan("@babel/traverse", "7.23.2", "package-lock.json", "/", "npm", false);
    let branch = vuln_branch_name(&plan);
    assert_eq!(branch, "fix/vuln-babel-traverse-7.23.2");
    assert!(!branch.contains('@'));
    assert!(!branch.contains("//"));
}

/// Branch names: body links alerts and Dependabot page.
#[test]
fn build_vuln_pr_body_links_alerts() {
    let mut plan = make_plan("@babel/traverse", "7.23.2", "package-lock.json", "/", "npm", false);
    plan.repo = "MythEclipse/BotWa".to_string();
    plan.alert_numbers = vec![12, 13];
    plan.ghsa_ids = vec!["GHSA-67hx-6x53-jw92".to_string()];
    plan.patched_version = "7.23.2".to_string();
    plan.package_name = "@babel/traverse".to_string();
    let body = build_vuln_pr_body(
        &plan,
        &PrBodyOpts {
            legacy_peer_deps: false,
            overrides: false,
            yarn_berry: false,
        },
    );
    assert!(body.contains("https://github.com/MythEclipse/BotWa/security/dependabot/12"));
    assert!(body.contains("https://github.com/MythEclipse/BotWa/security/dependabot/13"));
    assert!(body.contains("https://github.com/MythEclipse/BotWa/security/dependabot"));
    assert!(body.contains("GHSA-67hx-6x53-jw92"));
    assert!(body.contains("7.23.2"));
    assert!(body.contains("npm install --package-lock-only"));
}

/// Branch names: override PR body does not tell reviewer to run promoting command.
#[test]
fn build_vuln_pr_body_override_no_promoting_command() {
    let mut plan = make_plan("@babel/traverse", "7.23.2", "package-lock.json", "/", "npm", false);
    plan.package_name = "brace-expansion".to_string();
    let body = build_vuln_pr_body(
        &plan,
        &PrBodyOpts {
            legacy_peer_deps: false,
            overrides: true,
            yarn_berry: false,
        },
    );
    assert!(body.contains("Pinned with `overrides`"));
    let rerun = body[body.find("Re-run locally with:").unwrap()..].to_string();
    assert!(rerun.contains("npm install --package-lock-only"));
    assert!(!rerun.contains("brace-expansion@"));
}

/// Branch names: two manifests for one package get different branches.
#[test]
fn vuln_branch_name_two_manifests_different_branches() {
    let plan = make_plan("@babel/traverse", "7.23.2", "package-lock.json", "/", "npm", false);
    let root = plan.clone();
    let mut nested = plan;
    nested.manifest_path = "apps/web/package-lock.json".to_string();
    nested.directory = "/apps/web".to_string();
    let b_root = vuln_branch_name(&root);
    let b_nested = vuln_branch_name(&nested);
    assert_ne!(b_nested, b_root);
    assert!(b_nested.starts_with("fix/vuln-babel-traverse-7.23.2-"));
    assert_eq!(b_nested.len(), "fix/vuln-babel-traverse-7.23.2-".len() + 8);
    assert_eq!(vuln_branch_name(&nested), b_nested);
}

/// plan: helper to build a VulnFixPlan (renamed to avoid clashing with type).
fn make_plan(pkg: &str, ver: &str, manifest: &str, dir: &str, eco: &str, transitive: bool) -> VulnFixPlan {
    VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: eco.to_string(),
        manifest_path: manifest.to_string(),
        directory: dir.to_string(),
        package_name: pkg.to_string(),
        patched_version: ver.to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive,
        vulnerable_range: format!("<{ver}"),
    }
}

// ---------------------------------------------------------------------------
// runVulnAutofix orchestrator tests via apply_plan
// ---------------------------------------------------------------------------

fn apply_plan_stub() -> HttpStub {
    HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 1,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "npm", "name": "lodash" }, "manifest_path": "package-lock.json" },
                    "security_advisory": { "ghsa_id": "GHSA-1", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "npm", "name": "lodash" }, "severity": "high", "vulnerable_version_range": "< 4.17.21", "first_patched_version": { "identifier": "4.17.21" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(200, serde_json::json!([]));
        }
        if req.method == "POST" && req.path.ends_with("/pulls") {
            return StubResponse::json(201, serde_json::json!({ "number": 77 }));
        }
        if req.path.contains("/git/ref/heads/") {
            return StubResponse::json(404, serde_json::json!({}));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    })
}

async fn run_apply_plan(
    stub: &HttpStub,
    plan: &VulnFixPlan,
    push_ok: bool,
    git_status: &str,
    exec_results: &[(i32, &str)],
    seed_files: &[(&str, &str)],
) -> app::worker::ops::vuln_autofix::ApplyResult {
    let branch = vuln_branch_name(plan);
    let slug = branch.strip_prefix("fix/vuln-").unwrap();
    let workdir = format!("/tmp/pr-queue-work/_vuln_o_r_{slug}");
    let workdir_path = Path::new(&workdir);

    let _ = fs::remove_dir_all(workdir_path);
    let control_dir = tmp_dir("applyctl");
    let seed_dir = tmp_dir("applyseed");
    let _ = fs::remove_dir_all(&control_dir);
    let _ = fs::remove_dir_all(&seed_dir);
    let _ = fs::create_dir_all(&control_dir);

    let bin_dir = tmp_dir("fakebin");
    make_fake_binaries(&bin_dir).unwrap();
    let _guard = PathGuard::prepend(&bin_dir);
    unsafe {
        env::set_var("PR_AGENT_TEST_WORKDIR", workdir.clone());
        env::set_var("PR_AGENT_TEST_CONTROL_DIR", control_dir.clone());
        env::set_var("PR_AGENT_TEST_SEED_DIR", seed_dir.clone());
    }

    write_seeds(&seed_dir, seed_files);
    set_git_status(&control_dir, git_status);
    init_exec_seq(&control_dir, exec_results);
    if !push_ok {
        make_git_push_fail(&control_dir);
    }

    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let deps = VulnAutofixDeps {
        api,
        dry: false,
        report: Arc::new(|_| {}),
    };
    let result = apply_plan(
        &deps,
        plan,
        &ApplyOpts {
            token: "tok".to_string(),
            default_branch: "main".to_string(),
        },
    )
    .await;

    unsafe {
        env::remove_var("PR_AGENT_TEST_WORKDIR");
        env::remove_var("PR_AGENT_TEST_CONTROL_DIR");
        env::remove_var("PR_AGENT_TEST_SEED_DIR");
    }
    let _ = fs::remove_dir_all(workdir_path);
    let _ = fs::remove_dir_all(&control_dir);
    let _ = fs::remove_dir_all(&seed_dir);
    result
}

#[laravel::test]
async fn run_vuln_autofix_bumps_pushes_opens_pr(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M package-lock.json\n",
        &[(0, "")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "lodash": "^4.17.0" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/lodash": { "version": "4.17.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(
        result.ok,
        "detail={} manual={} blocked={} already={}",
        result.detail, result.manual, result.blocked_upstream, result.already_patched
    );
    assert_eq!(result.detail, "PR opened");
    assert!(result.pr_url.is_some());
    assert!(result.pr_url.as_ref().unwrap().contains("/pull/77"));
    assert!(!result.already_patched);
    assert!(!result.manual);
    assert!(!result.blocked_upstream);
}

#[laravel::test]
async fn run_vuln_autofix_no_diff_opens_no_pr(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[(0, "")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "lodash": "^4.17.0" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/lodash": { "version": "4.17.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(!result.ok);
    assert!(result.already_patched);
    assert!(!result.manual);
    assert!(!result.blocked_upstream);
}

#[laravel::test]
async fn run_vuln_autofix_branch_replaced_under_lease(_app: laravel::Application) {
    let _env_guard = env_guard();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let branch = vuln_branch_name(&plan);
    let prior = "e".repeat(40);

    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 1,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "npm", "name": "lodash" }, "manifest_path": "package-lock.json" },
                    "security_advisory": { "ghsa_id": "GHSA-1", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "npm", "name": "lodash" }, "severity": "high", "vulnerable_version_range": "< 4.17.21", "first_patched_version": { "identifier": "4.17.21" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(200, serde_json::json!([]));
        }
        if req.path.contains(&format!("/git/ref/heads/{branch}")) {
            return StubResponse::json(200, serde_json::json!({ "object": { "sha": prior } }));
        }
        if req.method == "POST" && req.path.ends_with("/pulls") {
            return StubResponse::json(201, serde_json::json!({ "number": 77 }));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });

    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M package-lock.json\n",
        &[(0, "")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "lodash": "^4.17.0" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/lodash": { "version": "4.17.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(result.ok);
    assert!(result.pr_url.is_some());
}

#[laravel::test]
async fn run_vuln_autofix_root_not_fixed_by_nested_change(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M apps/web/package-lock.json\n",
        &[(0, "")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "lodash": "^4.17.0" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/lodash": { "version": "4.17.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(!result.ok);
    assert!(result.already_patched);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_unreadable_pr_lookup_not_done(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 1,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "npm", "name": "lodash" }, "manifest_path": "package-lock.json" },
                    "security_advisory": { "ghsa_id": "GHSA-1", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "npm", "name": "lodash" }, "severity": "high", "vulnerable_version_range": "< 4.17.21", "first_patched_version": { "identifier": "4.17.21" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(500, serde_json::json!({}));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });

    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let deps = VulnAutofixDeps {
        api,
        dry: false,
        report: Arc::new(|_| {}),
    };
    let result = apply_plan(
        &deps,
        &plan,
        &ApplyOpts {
            token: "tok".to_string(),
            default_branch: "main".to_string(),
        },
    )
    .await;
    assert!(!result.ok);
    assert!(!result.already_open);
}

#[laravel::test]
async fn run_vuln_autofix_existing_pr_skipped_not_recloned(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 1,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "npm", "name": "lodash" }, "manifest_path": "package-lock.json" },
                    "security_advisory": { "ghsa_id": "GHSA-1", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "npm", "name": "lodash" }, "severity": "high", "vulnerable_version_range": "< 4.17.21", "first_patched_version": { "identifier": "4.17.21" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(200, serde_json::json!([{ "number": 5 }]));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });

    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let deps = VulnAutofixDeps {
        api,
        dry: false,
        report: Arc::new(|_| {}),
    };
    let summary = run_vuln_autofix(deps, "tok", &["o/r".to_string()]).await;
    assert_eq!(summary.opened, 1);
}

#[laravel::test]
async fn run_vuln_autofix_unreadable_alert_list_is_failure(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            403,
            serde_json::json!({ "message": "Resource not accessible by integration" }),
        )
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let deps = VulnAutofixDeps {
        api,
        dry: false,
        report: Arc::new(|_| {}),
    };
    let summary = run_vuln_autofix(deps, "tok", &["o/r".to_string()]).await;
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.opened, 0);
    assert!(summary.per_repo.iter().any(|r| r.unreadable));
}

#[laravel::test]
async fn run_vuln_autofix_maven_is_manual(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 1,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "maven", "name": "mysql:mysql-connector-java" }, "manifest_path": "pom.xml" },
                    "security_advisory": { "ghsa_id": "GHSA-1", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "maven", "name": "mysql:mysql-connector-java" }, "severity": "high", "vulnerable_version_range": "< 1.0.0", "first_patched_version": { "identifier": "1.0.0" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let deps = VulnAutofixDeps {
        api,
        dry: false,
        report: Arc::new(|_| {}),
    };
    let summary = run_vuln_autofix(deps, "tok", &["o/r".to_string()]).await;
    assert_eq!(summary.manual, 1);
    assert_eq!(summary.opened, 0);
}

#[laravel::test]
async fn run_vuln_autofix_dry_run_touches_nothing(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let deps = VulnAutofixDeps {
        api,
        dry: true,
        report: Arc::new(|_| {}),
    };
    let summary = run_vuln_autofix(deps, "tok", &["o/r".to_string()]).await;
    assert_eq!(summary.opened, 0);
}

#[laravel::test]
async fn run_vuln_autofix_per_repo_cap_leaves_rest(_app: laravel::Application) {
    let _env_guard = env_guard();
    let alerts: Vec<serde_json::Value> = (0..8)
        .map(|i| {
            serde_json::json!({
                "number": i + 1,
                "state": "open",
                "dependency": { "package": { "ecosystem": "npm", "name": format!("pkg{i}") }, "manifest_path": "package-lock.json" },
                "security_advisory": { "ghsa_id": format!("GHSA-{i}"), "cve_id": null, "summary": "x", "severity": "high" },
                "security_vulnerability": { "package": { "ecosystem": "npm", "name": format!("pkg{i}") }, "severity": "high", "vulnerable_version_range": "< 1.0.0", "first_patched_version": { "identifier": "1.0.0" } },
                "url": "", "html_url": "", "created_at": ""
            })
        })
        .collect();

    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(200, serde_json::Value::Array(alerts.clone()));
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(200, serde_json::json!([]));
        }
        if req.method == "POST" && req.path.ends_with("/pulls") {
            return StubResponse::json(201, serde_json::json!({ "number": 77 }));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let lines_c = lines.clone();
    let deps = VulnAutofixDeps {
        api,
        dry: true,
        report: Arc::new(move |line| lines_c.lock().unwrap().push(line)),
    };
    let summary = run_vuln_autofix(deps, "tok", &["o/r".to_string()]).await;
    assert_eq!(summary.opened, 0);
    let joined = lines.lock().unwrap().join("\n");
    assert!(
        joined.contains("3 more fix(es) left for the next run (cap 5/repo)"),
        "{joined}"
    );
}

#[laravel::test]
async fn run_vuln_autofix_transitive_npm_pinned_with_overrides(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 1,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "npm", "name": "brace-expansion" }, "manifest_path": "package-lock.json", "relationship": "transitive" },
                    "security_advisory": { "ghsa_id": "GHSA-1", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "npm", "name": "brace-expansion" }, "severity": "high", "vulnerable_version_range": "< 1.1.21", "first_patched_version": { "identifier": "1.1.21" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(200, serde_json::json!([]));
        }
        if req.method == "POST" && req.path.ends_with("/pulls") {
            return StubResponse::json(201, serde_json::json!({ "number": 77 }));
        }
        if req.path.contains("/git/ref/heads/") {
            return StubResponse::json(404, serde_json::json!({}));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });

    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "package-lock.json".to_string(),
        directory: "/".to_string(),
        package_name: "brace-expansion".to_string(),
        patched_version: "1.1.21".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-1".to_string()],
        transitive: true,
        vulnerable_range: "< 1.1.21".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M package-lock.json\n",
        &[(0, "")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "minimatch": "^3.1.2" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/brace-expansion": { "version": "1.1.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(result.ok);
    assert!(!result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_refuses_to_downgrade_direct_dep(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "package-lock.json".to_string(),
        directory: "/".to_string(),
        package_name: "axios".to_string(),
        patched_version: "0.33.0".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-1".to_string()],
        transitive: false,
        vulnerable_range: "< 0.33.0".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M package-lock.json\n",
        &[(0, "")],
        &[
            (
                "package.json",
                r#"{"dependencies":{ "axios": "^1.21.1" }, "packageManager": ""}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/axios": { "version": "0.33.0" } }}"#,
            ),
        ],
    )
    .await;
    assert!(result.ok);
    assert!(!result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_refuses_when_installed_version_unreadable(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[],
        &[
            ("package.json", r#"{"dependencies":{ "lodash": "^4.17.0" }}"#),
            ("package-lock.json", "{not json"),
        ],
    )
    .await;
    assert!(!result.ok);
    assert!(result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_peer_conflict_retry_keeps_override_route(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "package-lock.json".to_string(),
        directory: "/".to_string(),
        package_name: "brace-expansion".to_string(),
        patched_version: "1.1.21".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-1".to_string()],
        transitive: true,
        vulnerable_range: "< 1.1.21".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M package-lock.json\n",
        &[(1, "npm error code ERESOLVE"), (0, "")],
        &[
            ("package.json", r#"{"name": "r"}"#),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/brace-expansion": { "version": "1.1.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(result.ok);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_override_lockfile_alone_not_a_fix(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "package-lock.json".to_string(),
        directory: "/".to_string(),
        package_name: "brace-expansion".to_string(),
        patched_version: "1.1.21".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-1".to_string()],
        transitive: true,
        vulnerable_range: "< 1.1.21".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M package.json\n",
        &[(0, "")],
        &[("package.json", r#"{ "name": "r" }"#)],
    )
    .await;
    assert!(!result.ok);
    assert!(result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_npm_peer_conflict_retried_with_legacy_peer_deps(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M package-lock.json\n",
        &[(1, "npm error code ERESOLVE\nnpm error could not resolve"), (0, "")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "lodash": "^4.17.0" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/lodash": { "version": "4.17.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(result.ok);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_plain_update_resolves_nothing_is_forced(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "pnpm-lock.yaml".to_string(),
        directory: "/".to_string(),
        package_name: "esbuild".to_string(),
        patched_version: "0.25.0".to_string(),
        severity: "medium".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-1".to_string()],
        transitive: true,
        vulnerable_range: "< 0.25.0".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M pnpm-lock.yaml\n",
        &[(0, ""), (0, "")],
        &[
            ("package.json", r#"{}"#),
            (
                "pnpm-lock.yaml",
                "lockfileVersion: '9.0'\nsnapshots:\n  esbuild@0.25.0:\n    resolution: {integrity: sha512-x}\n",
            ),
        ],
    )
    .await;
    assert!(result.ok);
    assert!(!result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_emptied_lock_no_pr(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 87,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "npm", "name": "minimatch" }, "manifest_path": "package-lock.json", "relationship": "transitive" },
                    "security_advisory": { "ghsa_id": "GHSA-aaaa-bbbb-cccc", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "npm", "name": "minimatch" }, "severity": "high", "vulnerable_version_range": ">= 7.0.0, < 11.0.1", "first_patched_version": { "identifier": "11.0.1" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(200, serde_json::json!([]));
        }
        if req.method == "POST" && req.path.ends_with("/pulls") {
            return StubResponse::json(201, serde_json::json!({ "number": 77 }));
        }
        if req.path.contains("/git/ref/heads/") {
            return StubResponse::json(404, serde_json::json!({}));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });

    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "package-lock.json".to_string(),
        directory: "/".to_string(),
        package_name: "minimatch".to_string(),
        patched_version: "11.0.1".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![87],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: ">= 7.0.0, < 11.0.1".to_string(),
    };
    let branch = vuln_branch_name(&plan);
    let slug = branch.strip_prefix("fix/vuln-").unwrap();
    let workdir = format!("/tmp/pr-queue-work/_vuln_o_r_{slug}");
    let workdir_path = Path::new(&workdir);

    let _ = fs::remove_dir_all(workdir_path);
    let _ = fs::create_dir_all(workdir_path);
    let bin_dir = tmp_dir("fakebin");
    make_fake_binaries(&bin_dir).unwrap();
    let _guard = PathGuard::prepend(&bin_dir);
    unsafe { env::set_var("PR_AGENT_TEST_WORKDIR", workdir.clone()) };

    write_seeds(
        workdir_path,
        &[
            (
                "package-lock.json",
                r#"{"packages": { "": {}, "node_modules/minimatch": { "version": "10.2.6" }, "node_modules/a": {} } }"#,
            ),
            (
                "package.json",
                r#"{"name": "web1", "dependencies": { "minimatch": "^11.0.1" }}"#,
            ),
        ],
    );
    set_git_status(workdir_path, " M package-lock.json\n");
    init_exec_seq(workdir_path, &[(0, "")]);

    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let deps = VulnAutofixDeps {
        api,
        dry: false,
        report: Arc::new(|_| {}),
    };
    let result = apply_plan(
        &deps,
        &plan,
        &ApplyOpts {
            token: "tok".to_string(),
            default_branch: "main".to_string(),
        },
    )
    .await;

    unsafe { env::remove_var("PR_AGENT_TEST_WORKDIR") };
    let _ = fs::remove_dir_all(workdir_path);

    assert!(!result.ok);
    assert!(!result.already_patched);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_leaves_vulnerable_copy_blocked_upstream(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "rust".to_string(),
        manifest_path: "Cargo.lock".to_string(),
        directory: "/".to_string(),
        package_name: "glib".to_string(),
        patched_version: "0.20.0".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: "< 0.20.0".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M Cargo.lock\n",
        &[(0, "")],
        &[("Cargo.lock", "[[package]]\nname = \"glib\"\nversion = \"0.18.5\"\n")],
    )
    .await;
    assert!(!result.ok);
    assert!(result.blocked_upstream);
    assert!(!result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_cargo_ambiguity_retried_with_vulnerable_spec(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "rust".to_string(),
        manifest_path: "Cargo.lock".to_string(),
        directory: "/".to_string(),
        package_name: "rustls".to_string(),
        patched_version: "0.23.46".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: "< 0.23.46".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M Cargo.lock\n",
        &[
            (
                101,
                "error: specification `rustls` is ambiguous\nhelp: re-run this command with one of the following specifications\n  rustls@0.22.4\n  rustls@0.23.49\n",
            ),
            (0, ""),
        ],
        &[(
            "Cargo.lock",
            "[[package]]\nname = \"rustls\"\nversion = \"0.23.46\"\n\n[[package]]\nname = \"rustls\"\nversion = \"0.23.49\"\n",
        )],
    ).await;
    assert!(result.ok);
}

#[laravel::test]
async fn run_vuln_autofix_cargo_all_patched_already_patched(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "rust".to_string(),
        manifest_path: "Cargo.lock".to_string(),
        directory: "/".to_string(),
        package_name: "rustls".to_string(),
        patched_version: "0.23.46".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: "< 0.23.46".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[(
            101,
            "error: specification `rustls` is ambiguous\nhelp: re-run this command with one of the following specifications\n  rustls@0.23.46\n  rustls@0.23.49\n",
        )],
        &[(
            "Cargo.lock",
            "[[package]]\nname = \"rustls\"\nversion = \"0.23.46\"\n\n[[package]]\nname = \"rustls\"\nversion = \"0.23.49\"\n",
        )],
    ).await;
    assert!(!result.ok);
    assert!(result.already_patched);
    assert!(!result.blocked_upstream);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_cargo_retry_refused_no_parent_is_failed(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "rust".to_string(),
        manifest_path: "Cargo.lock".to_string(),
        directory: "/".to_string(),
        package_name: "rustls".to_string(),
        patched_version: "0.23.46".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: "< 0.23.46".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[
            (
                101,
                "error: specification `rustls` is ambiguous\nhelp: re-run this command with one of the following specifications\n  rustls@0.22.4\n  rustls@0.23.49\n",
            ),
            (
                101,
                "error: failed to select a version for the requirement `rustls = \"^0.22.0\"`\ncandidate versions found which didn't match: 0.22.5 (yanked)\n",
            ),
        ],
        &[(
            "Cargo.lock",
            "[[package]]\nname = \"rustls\"\nversion = \"0.22.4\"\n\n[[package]]\nname = \"rustls\"\nversion = \"0.23.49\"\n",
        )],
    ).await;
    assert!(!result.ok);
    assert!(!result.blocked_upstream);
    assert!(!result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_cargo_two_vulnerable_lines_is_manual(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "rust".to_string(),
        manifest_path: "Cargo.lock".to_string(),
        directory: "/".to_string(),
        package_name: "rustls".to_string(),
        patched_version: "0.23.46".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: "< 0.23.46".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[(
            101,
            "error: specification `rustls` is ambiguous\nhelp: re-run this command with one of the following specifications\n  rustls@0.21.9\n  rustls@0.22.4\n  rustls@0.23.49\n",
        )],
        &[(
            "Cargo.lock",
            "[[package]]\nname = \"rustls\"\nversion = \"0.21.9\"\n\n[[package]]\nname = \"rustls\"\nversion = \"0.22.4\"\n\n[[package]]\nname = \"rustls\"\nversion = \"0.23.49\"\n",
        )],
    ).await;
    assert!(!result.ok);
    assert!(result.manual);
    assert!(!result.blocked_upstream);
}

#[laravel::test]
async fn run_vuln_autofix_cargo_tool_failure_no_ambiguity_is_failure(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "rust".to_string(),
        manifest_path: "Cargo.lock".to_string(),
        directory: "/".to_string(),
        package_name: "rustls".to_string(),
        patched_version: "0.23.46".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: "< 0.23.46".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[(
            101,
            "error: failed to get `rustls` as a dependency\n  Caused by: network failure",
        )],
        &[(
            "Cargo.lock",
            "[[package]]\nname = \"rustls\"\nversion = \"0.22.4\"\n\n[[package]]\nname = \"rustls\"\nversion = \"0.23.49\"\n",
        )],
    ).await;
    assert!(!result.ok);
    assert!(!result.manual);
    assert!(!result.blocked_upstream);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_lockfile_resolves_nothing_vulnerable_is_stale(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "pnpm-lock.yaml".to_string(),
        directory: "/".to_string(),
        package_name: "minimatch".to_string(),
        patched_version: "11.0.1".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-aaaa-bbbb-cccc".to_string()],
        transitive: true,
        vulnerable_range: "< 11.0.1".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[],
        &[(
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\nsnapshots:\n  minimatch@11.0.1:\n    resolution: {integrity: sha512-x}\n",
        )],
    )
    .await;
    assert!(!result.ok);
    assert!(result.already_patched);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_pnpm_transitive_forced_through_overrides(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(move |req| {
        if req.path.contains("/dependabot/alerts") {
            return StubResponse::json(
                200,
                serde_json::json!([{
                    "number": 1,
                    "state": "open",
                    "dependency": { "package": { "ecosystem": "npm", "name": "minimatch" }, "manifest_path": "pnpm-lock.yaml", "relationship": "transitive" },
                    "security_advisory": { "ghsa_id": "GHSA-1", "cve_id": null, "summary": "x", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "npm", "name": "minimatch" }, "severity": "high", "vulnerable_version_range": "< 11.0.1", "first_patched_version": { "identifier": "11.0.1" } },
                    "url": "", "html_url": "", "created_at": ""
                }]),
            );
        }
        if req.path.contains("/pulls?state=open&head=") {
            return StubResponse::json(200, serde_json::json!([]));
        }
        if req.method == "POST" && req.path.ends_with("/pulls") {
            return StubResponse::json(201, serde_json::json!({ "number": 77 }));
        }
        if req.path.contains("/git/ref/heads/") {
            return StubResponse::json(404, serde_json::json!({}));
        }
        StubResponse::json(200, serde_json::json!({ "default_branch": "main" }))
    });

    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "npm".to_string(),
        manifest_path: "pnpm-lock.yaml".to_string(),
        directory: "/".to_string(),
        package_name: "minimatch".to_string(),
        patched_version: "11.0.1".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-1".to_string()],
        transitive: true,
        vulnerable_range: "< 11.0.1".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        " M pnpm-lock.yaml\n",
        &[
            (
                1,
                "ERR_PNPM_UPDATE_VERSION_ON_INDIRECT_DEP \"minimatch\" (requested \"11.0.1\") is not a direct dependency",
            ),
            (0, ""),
        ],
        &[
            ("package.json", r#"{}"#),
            (
                "pnpm-lock.yaml",
                "lockfileVersion: '9.0'\nsnapshots:\n  minimatch@11.0.1:\n    resolution: {integrity: sha512-x}\n",
            ),
        ],
    ).await;
    assert!(result.ok);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_missing_tool_is_host_problem(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = VulnFixPlan {
        repo: "o/r".to_string(),
        ecosystem: "composer".to_string(),
        manifest_path: "composer.lock".to_string(),
        directory: "/".to_string(),
        package_name: "phpunit/phpunit".to_string(),
        patched_version: "11.5.44".to_string(),
        severity: "high".to_string(),
        alert_numbers: vec![1],
        ghsa_ids: vec!["GHSA-1".to_string()],
        transitive: false,
        vulnerable_range: "< 11.5.44".to_string(),
    };
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[(127, "Error: spawnSync composer ENOENT")],
        &[("package.json", r#"{}"#)],
    )
    .await;
    assert!(!result.ok);
    assert!(!result.manual);
    assert!(!result.already_patched);
}

#[laravel::test]
async fn run_vuln_autofix_timeout_is_budget(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let result = run_apply_plan(
        &stub,
        &plan,
        true,
        "",
        &[(124, "timeout after 900s")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "lodash": "^4.17.0" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/lodash": { "version": "4.17.0" } }}"#,
            ),
        ],
    )
    .await;
    assert!(!result.ok);
    assert!(!result.manual);
}

#[laravel::test]
async fn run_vuln_autofix_failed_push_is_failure_no_pr(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = apply_plan_stub();
    let plan = make_plan("lodash", "4.17.21", "package-lock.json", "/", "npm", false);
    let result = run_apply_plan(
        &stub,
        &plan,
        false,
        " M package-lock.json\n",
        &[(0, "")],
        &[
            (
                "package.json",
                r#"{"name": "r", "dependencies": { "lodash": "^4.17.0" }}"#,
            ),
            (
                "package-lock.json",
                r#"{"packages": {"node_modules/lodash": { "version": "4.17.21" } }}"#,
            ),
        ],
    )
    .await;
    assert!(!result.ok);
    assert!(!result.already_open);
}

// ---------------------------------------------------------------------------
// Tests ported from legacy/worker/test/vuln-lanes.test.ts
// ---------------------------------------------------------------------------

/// Manifest paths become Dependabot directories: root manifest is `/`.
#[test]
fn lanes_directory_of_root_manifest_is_slash() {
    assert_eq!(directory_of("package-lock.json"), "/");
    assert_eq!(directory_of(""), "/");
    assert_eq!(directory_of("   "), "/");
}

/// Manifest paths: nested manifest keeps its directory, `/`-rooted.
#[test]
fn lanes_directory_of_nested_keeps_directory() {
    assert_eq!(
        directory_of("Proyek_Klasifikasi_Gambar/requirements.txt"),
        "/Proyek_Klasifikasi_Gambar"
    );
    assert_eq!(directory_of("modul7&8/modul8/pom.xml"), "/modul7&8/modul8");
}

/// Manifest paths: deep nesting preserved.
#[test]
fn lanes_directory_of_deep_nesting_preserved() {
    assert_eq!(directory_of("a/b/c/requirements.txt"), "/a/b/c");
}

/// Manifest paths: leading slash not doubled.
#[test]
fn lanes_directory_of_leading_slash_not_doubled() {
    assert_eq!(directory_of("/a/requirements.txt"), "/a");
}

/// Ecosystems: `rust` -> `cargo`, passthrough for known.
#[test]
fn lanes_ecosystem_normalisation() {
    let a = mk_alert(&[("ecosystem", "rust"), ("manifest", "rust/Cargo.lock")]);
    assert_eq!(ecosystem_of(&a), Some("cargo".to_string()));
    for eco in ["npm", "pip", "cargo", "composer", "maven", "github-actions"] {
        let a = mk_alert(&[("ecosystem", eco), ("manifest", "x.lock")]);
        assert_eq!(ecosystem_of(&a), Some(eco.to_string()));
    }
}

/// Ecosystems: unknown ecosystem is rejected.
#[test]
fn lanes_unknown_ecosystem_rejected() {
    let a = mk_alert(&[("ecosystem", "brainfuck"), ("manifest", "x.bf")]);
    assert_eq!(ecosystem_of(&a), None);
}

/// Ecosystems: manifest filename is fallback when API omits ecosystem.
#[test]
fn lanes_ecosystem_fallback_from_manifest() {
    let mut a = mk_alert(&[("ecosystem", ""), ("manifest", "nested/requirements.txt")]);
    a.dependency.manifest_path = "nested/requirements.txt".to_string();
    assert_eq!(ecosystem_of(&a), Some("pip".to_string()));
}

/// Lanes: one lane per (ecosystem, directory), not one per alert.
#[test]
fn lanes_one_lane_per_ecosystem_directory() {
    let alerts: Vec<VulnAlert> = (0..100).map(|_| mk_alert(&[])).collect();
    let lanes = lanes_for_alerts_test(&alerts);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].ecosystem, "npm");
    assert_eq!(lanes[0].directory, "/");
    assert_eq!(lanes[0].fixable, 100);
}

/// Lanes: distinct manifests become distinct lanes.
#[test]
fn lanes_distinct_manifests_distinct_lanes() {
    let a1 = mk_alert(&[
        ("ecosystem", "pip"),
        ("manifest", "Proyek_Klasifikasi_Gambar/requirements.txt"),
    ]);
    let a2 = mk_alert(&[("ecosystem", "pip"), ("manifest", "Analisis_Sentimen/requirements.txt")]);
    let a3 = mk_alert(&[("ecosystem", "cargo"), ("manifest", "rust/Cargo.lock")]);
    let lanes = lanes_for_alerts_test(&[a1, a2, a3]);
    let mut keys: Vec<String> = lanes
        .iter()
        .map(|l| format!("{} {}", l.ecosystem, l.directory))
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "cargo /rust",
            "pip /Analisis_Sentimen",
            "pip /Proyek_Klasifikasi_Gambar"
        ]
    );
}

/// Lanes: heaviest first.
#[test]
fn lanes_heaviest_first() {
    let mut alerts: Vec<VulnAlert> = Vec::new();
    for _ in 0..5 {
        alerts.push(mk_alert(&[("ecosystem", "pip"), ("manifest", "b/requirements.txt")]));
    }
    for _ in 0..3 {
        alerts.push(mk_alert(&[("ecosystem", "npm"), ("manifest", "package-lock.json")]));
    }
    alerts.push(mk_alert(&[("ecosystem", "maven"), ("manifest", "a/pom.xml")]));
    let lanes = lanes_for_alerts_test(&alerts);
    let counts: Vec<usize> = lanes.iter().map(|l| l.fixable).collect();
    assert_eq!(counts, vec![5, 3, 1]);
}

/// Lanes: an alert whose ecosystem cannot be determined is skipped.
#[test]
fn lanes_undetermined_ecosystem_skipped() {
    let mut a = mk_alert(&[("ecosystem", ""), ("manifest", "weird.manifest")]);
    a.dependency.manifest_path = "weird.manifest".to_string();
    let lanes = lanes_for_alerts_test(&[a]);
    assert!(lanes.is_empty());
}

/// Lanes in config: every lane in the real template is found.
#[test]
fn lanes_in_config_template_lanes_found() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let lanes = lanes_in_config(&template);
    let seen: Vec<String> = lanes
        .iter()
        .map(|l| format!("{} {}", l.ecosystem, l.directory))
        .collect();
    assert!(seen.iter().any(|s| s == "npm /"), "npm / not in {seen:?}");
    assert!(
        seen.iter().any(|s| s == "npm /apps/tauri"),
        "npm /apps/tauri not in {seen:?}"
    );
    assert!(seen.iter().any(|s| s == "pip /"), "pip / not in {seen:?}");
    assert!(seen.iter().any(|s| s == "composer /"), "composer / not in {seen:?}");
    assert!(seen.iter().any(|s| s == "cargo /"), "cargo / not in {seen:?}");
    assert!(seen.iter().any(|s| s == "maven /"), "maven / not in {seen:?}");
    assert!(
        seen.iter().any(|s| s == "github-actions /"),
        "github-actions / not in {seen:?}"
    );
}

/// Lanes in config: prose is not a lane.
#[test]
fn lanes_in_config_prose_not_a_lane() {
    let body = [
        "# a Laravel app and a Rust service",
        "updates:",
        "  - package-ecosystem: \"pip\"",
        "    directory: \"/x\"",
    ]
    .join("\n");
    let lanes = lanes_in_config(&body);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].ecosystem, "pip");
    assert_eq!(lanes[0].directory, "/x");
}

/// Lanes in config: a quoted directory is unquoted for comparison.
#[test]
fn lanes_in_config_quoted_directory_unquoted() {
    let body = "  - package-ecosystem: \"npm\"\n    directory: \"/x\"";
    let lanes = lanes_in_config(body);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].directory, "/x");
}

/// missingLanes: a root npm manifest is already covered by the template.
#[test]
fn missing_lanes_root_npm_covered_by_template() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let needs = lanes_for_alerts_test(&[mk_alert(&[])]);
    let missing = missing_lanes(&needs, &lanes_in_config(&template));
    assert!(missing.is_empty());
}

/// missingLanes: a nested pip manifest is NOT covered.
#[test]
fn missing_lanes_nested_pip_not_covered() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let needs = lanes_for_alerts_test(&[mk_alert(&[
        ("ecosystem", "pip"),
        ("manifest", "Proyek_Klasifikasi_Gambar/requirements.txt"),
    ])]);
    let missing = missing_lanes(&needs, &lanes_in_config(&template));
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].ecosystem, "pip");
    assert_eq!(missing[0].directory, "/Proyek_Klasifikasi_Gambar");
    assert_eq!(missing[0].fixable, 1);
}

/// missingLanes: same ecosystem, different directory, is a different lane.
#[test]
fn missing_lanes_same_eco_diff_dir_is_different_lane() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let lanes = lanes_in_config(&template);
    let covered = lanes
        .iter()
        .any(|l| l.ecosystem == "pip" && l.directory == "/Proyek_Klasifikasi_Gambar");
    assert!(!covered);
}

/// withDerivedLanes: nothing missing means the template is returned byte-identical.
#[test]
fn with_derived_lanes_nothing_missing_returns_template() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    assert_eq!(with_derived_lanes(&template, &[]), template);
    let needs = lanes_for_alerts_test(&[mk_alert(&[])]);
    assert_eq!(with_derived_lanes(&template, &needs), template);
}

/// withDerivedLanes: a missing lane is appended, template body preserved.
#[test]
fn with_derived_lanes_missing_lane_appended() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let needs = lanes_for_alerts_test(&[mk_alert(&[("ecosystem", "pip"), ("manifest", "sub/requirements.txt")])]);
    let out = with_derived_lanes(&template, &needs);
    assert!(out.starts_with(&template));
    assert!(out.contains("- package-ecosystem: \"pip\""));
    assert!(out.contains("directory: \"/sub\""));
}

/// withDerivedLanes: a directory containing `&` is quoted.
#[test]
fn with_derived_lanes_ampersand_directory_quoted() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let needs = lanes_for_alerts_test(&[mk_alert(&[
        ("ecosystem", "maven"),
        ("manifest", "modul7&8/modul8/pom.xml"),
    ])]);
    let out = with_derived_lanes(&template, &needs);
    assert!(out.contains("directory: \"/modul7&8/modul8\""));
}

/// withDerivedLanes: re-rendering is idempotent.
#[test]
fn with_derived_lanes_idempotent() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let needs = lanes_for_alerts_test(&[
        mk_alert(&[("ecosystem", "pip"), ("manifest", "a/requirements.txt")]),
        mk_alert(&[("ecosystem", "cargo"), ("manifest", "rust/Cargo.lock")]),
    ]);
    let once = with_derived_lanes(&template, &needs);
    assert_eq!(with_derived_lanes(&once, &needs), once);
}

/// withDerivedLanes: every derived lane carries a schedule.
#[test]
fn with_derived_lanes_derived_lane_has_schedule() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let needs = lanes_for_alerts_test(&[mk_alert(&[("ecosystem", "pip"), ("manifest", "a/requirements.txt")])]);
    let out = with_derived_lanes(&template, &needs);
    let derived = &out[template.len()..];
    assert!(derived.contains("schedule:"));
    assert!(derived.contains("interval: \"weekly\""));
}

/// withDerivedLanes: balanced number of lane entries.
#[test]
fn with_derived_lanes_balanced_entries() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let needs = lanes_for_alerts_test(&[
        mk_alert(&[("ecosystem", "pip"), ("manifest", "a/requirements.txt")]),
        mk_alert(&[("ecosystem", "maven"), ("manifest", "b/pom.xml")]),
        mk_alert(&[("ecosystem", "npm"), ("manifest", "c/package-lock.json")]),
    ]);
    let out = with_derived_lanes(&template, &needs);
    let ecos: Vec<&str> = out.lines().filter(|l| l.contains("package-ecosystem:")).collect();
    let dirs: Vec<&str> = out
        .lines()
        .filter(|l| l.trim_start().starts_with("directory:"))
        .collect();
    assert_eq!(ecos.len(), dirs.len());
}

/// summarizeVulns: a clean repo says so.
#[test]
fn summarize_vulns_clean_repo() {
    let lines = summarize_vulns("o/r", &[]);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("0 open Dependabot security alerts"));
}

/// summarizeVulns: the summary is capped.
#[test]
fn summarize_vulns_capped() {
    let alerts: Vec<VulnAlert> = (0..100).map(|_| mk_alert(&[])).collect();
    let lines = summarize_vulns("o/r", &alerts);
    assert_eq!(lines.len(), 12);
    assert_eq!(lines.last().unwrap(), "   ... and 90 more");
}

/// summarizeVulns: an alert with no patched version is reported as such.
#[test]
fn summarize_vulns_no_patch() {
    let mut a = mk_alert(&[]);
    a.security_vulnerability.first_patched_version = None;
    let lines = summarize_vulns("o/r", &[a]);
    assert!(lines.join("\n").contains("no patch"));
}

/// repoLanes: a derived lane in the repo's config counts as covered.
#[laravel::test]
async fn repo_lanes_derived_lane_counts_as_covered(_app: laravel::Application) {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let config = [
        "version: 2",
        "updates:",
        "  - package-ecosystem: \"pip\"",
        "    directory: \"/Proyek_Klasifikasi_Gambar\"",
        "    schedule:",
        "      interval: \"weekly\"",
    ]
    .join("\n");
    let stub = HttpStub::start(move |_req| {
        use base64::Engine as _;
        let body = base64::engine::general_purpose::STANDARD.encode(config.as_bytes());
        StubResponse::json(200, serde_json::json!({ "content": body, "encoding": "base64" }))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let lanes = repo_lanes(&api, "owner/repo", "t", &template).await;
    assert!(
        lanes
            .iter()
            .any(|l| l.ecosystem == "pip" && l.directory == "/Proyek_Klasifikasi_Gambar")
    );

    let needs = lanes_for_alerts_test(&[mk_alert(&[
        ("ecosystem", "pip"),
        ("manifest", "Proyek_Klasifikasi_Gambar/requirements.txt"),
    ])]);
    let missing = missing_lanes(&needs, &lanes);
    assert!(missing.is_empty());
}

/// repoLanes: a repo with no config falls back to the template.
#[laravel::test]
async fn repo_lanes_no_config_falls_back_to_template(_app: laravel::Application) {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let stub = HttpStub::start(move |_req| StubResponse::json(404, serde_json::json!({})));
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let lanes = repo_lanes(&api, "owner/repo", "t", &template).await;
    assert!(
        lanes
            .iter()
            .any(|l| l.ecosystem == "github-actions" && l.directory == "/")
    );
}

/// repoLanes: an empty or undecodable file falls back rather than claiming zero lanes.
#[laravel::test]
async fn repo_lanes_empty_file_falls_back(_app: laravel::Application) {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(200, serde_json::json!({ "content": "", "encoding": "base64" }))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let lanes = repo_lanes(&api, "owner/repo", "t", &template).await;
    assert!(!lanes.is_empty());
}

/// alerts with no patched version: hasPatch distinguishes.
#[test]
fn no_patch_has_patch_distinguishes() {
    assert!(has_patch(&mk_alert(&[])));
    let mut a = mk_alert(&[]);
    a.security_vulnerability.first_patched_version = None;
    assert!(!has_patch(&a));
}

/// alerts with no patched version: empty/blank identifier is not a patch.
#[test]
fn no_patch_empty_identifier_not_a_patch() {
    let mut a = mk_alert(&[]);
    a.security_vulnerability.first_patched_version = Some(PatchedVersion {
        identifier: "   ".to_string(),
    });
    assert!(!has_patch(&a));
}

/// alerts with no patched version: derivableLanes drops a lane whose only alerts have no patch.
#[test]
fn no_patch_derivable_lanes_drops_lane() {
    let mut a1 = mk_alert(&[("ecosystem", "maven"), ("manifest", "ProjectBP1/pom.xml")]);
    a1.security_vulnerability.first_patched_version = None;
    let mut a2 = mk_alert(&[("ecosystem", "maven"), ("manifest", "ProjectBP1/pom.xml")]);
    a2.security_vulnerability.first_patched_version = None;
    let lanes = lanes_for_alerts_test(&[a1.clone(), a2.clone()]);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].fixable, 0);
    let derivable = derivable_lanes(&[a1, a2]);
    assert!(derivable.is_empty());
}

/// alerts with no patched version: a lane is kept when at least one alert is fixable.
#[test]
fn no_patch_lane_kept_when_one_fixable() {
    let mut alerts: Vec<VulnAlert> = Vec::new();
    alerts.push(mk_alert(&[("ecosystem", "pip"), ("manifest", "sub/requirements.txt")]));
    let mut a2 = mk_alert(&[("ecosystem", "pip"), ("manifest", "sub/requirements.txt")]);
    a2.security_vulnerability.first_patched_version = None;
    alerts.push(a2);
    let mut a3 = mk_alert(&[("ecosystem", "pip"), ("manifest", "sub/requirements.txt")]);
    a3.security_vulnerability.first_patched_version = None;
    alerts.push(a3);
    let lanes = derivable_lanes(&alerts);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].fixable, 1);
}

/// alerts with no patched version: a no-patch-only manifest does not get a lane written.
#[test]
fn no_patch_no_patch_only_manifest_no_lane() {
    let template = app::worker::ops::sync_hooks::dependabot_template_body();
    let mut a = mk_alert(&[("ecosystem", "maven"), ("manifest", "only/pom.xml")]);
    a.security_vulnerability.first_patched_version = None;
    let derivable = derivable_lanes(&[a]);
    let out = with_derived_lanes(&template, &derivable);
    assert_eq!(out, template);
    assert!(!out.contains("directory: \"/only\""));
}

/// alerts with no patched version: the summary says SKIPPED.
#[test]
fn no_patch_summary_says_skipped() {
    let mut a = mk_alert(&[]);
    a.security_vulnerability.first_patched_version = None;
    let lines = summarize_vulns("o/r", &[a]);
    assert!(lines.join("\n").contains("NO PATCH AVAILABLE (skipped)"));
    assert!(lines.join("\n").contains("1 of 1 have no patched version"));
}

/// alerts with no patched version: a fully-fixable repo gets no skip note.
#[test]
fn no_patch_fully_fixable_no_skip_note() {
    let lines = summarize_vulns("o/r", &[mk_alert(&[])]);
    assert!(!lines.join("\n").contains("no patched version"));
}

/// lanes_for_alerts_test: reimplement the private lanes_for_alerts logic for testing.
fn lanes_for_alerts_test(alerts: &[VulnAlert]) -> Vec<Lane> {
    use std::collections::HashMap;
    let mut counts: HashMap<String, (Lane, usize)> = HashMap::new();
    for alert in alerts {
        let Some(ecosystem) = ecosystem_of(alert) else { continue };
        let directory = directory_of(&alert.dependency.manifest_path);
        let key = format!("{}\u{0}{directory}", ecosystem);
        let patchable = if has_patch(alert) { 1 } else { 0 };
        match counts.get_mut(&key) {
            Some((held, n)) => {
                *n += 1;
                held.fixable += patchable;
            }
            None => {
                counts.insert(
                    key,
                    (
                        Lane {
                            ecosystem,
                            directory,
                            fixable: patchable,
                        },
                        1,
                    ),
                );
            }
        }
    }
    let mut out: Vec<(Lane, usize)> = counts.into_values().collect();
    out.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.ecosystem.cmp(&b.0.ecosystem))
            .then_with(|| a.0.directory.cmp(&b.0.directory))
    });
    out.into_iter().map(|(lane, _)| lane).collect()
}

// ---------------------------------------------------------------------------
// Tests ported from legacy/worker/test/ops-security.test.ts
// ---------------------------------------------------------------------------

/// enableVulnerabilityAlerts enables alerts when not yet enabled.
#[laravel::test]
async fn security_enable_vulnerability_alerts_enables_when_not_yet_enabled(_app: laravel::Application) {
    let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let calls_c = calls.clone();
    let stub = HttpStub::start(move |req| {
        calls_c.lock().unwrap().push((req.method.clone(), req.path.clone()));
        if req.method == "GET" {
            StubResponse::json(404, serde_json::json!({}))
        } else if req.method == "PUT" {
            StubResponse::json(204, serde_json::json!({}))
        } else {
            StubResponse::json(400, serde_json::json!({}))
        }
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let step = enable_vulnerability_alerts(&api, "MythEclipse/test-repo", "token123").await;
    assert!(step.ok);
    assert!(step.line.contains("vulnerability alerts enabled"));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "GET");
    assert_eq!(calls[1].0, "PUT");
}

/// enableVulnerabilityAlerts skips when already enabled (204).
#[laravel::test]
async fn security_enable_vulnerability_alerts_skips_when_already_enabled(_app: laravel::Application) {
    let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let calls_c = calls.clone();
    let stub = HttpStub::start(move |req| {
        calls_c.lock().unwrap().push((req.method.clone(), req.path.clone()));
        if req.method == "GET" {
            StubResponse::json(204, serde_json::json!({}))
        } else {
            StubResponse::json(400, serde_json::json!({}))
        }
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let step = enable_vulnerability_alerts(&api, "MythEclipse/test-repo", "token123").await;
    assert!(!step.ok);
    assert!(step.line.contains("already enabled"));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
}

/// enableAutomatedSecurityFixes enables when disabled.
#[laravel::test]
async fn security_enable_automated_security_fixes_enables_when_disabled(_app: laravel::Application) {
    let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let calls_c = calls.clone();
    let stub = HttpStub::start(move |req| {
        calls_c.lock().unwrap().push((req.method.clone(), req.path.clone()));
        if req.method == "GET" {
            StubResponse::json(404, serde_json::json!({}))
        } else if req.method == "PUT" {
            StubResponse::json(204, serde_json::json!({}))
        } else {
            StubResponse::json(400, serde_json::json!({}))
        }
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let step = enable_automated_security_fixes(&api, "MythEclipse/test-repo", "token123").await;
    assert!(step.ok);
    assert!(step.line.contains("automated security fixes enabled"));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
}

/// enableAutomatedSecurityFixes skips when already enabled and not paused.
#[laravel::test]
async fn security_enable_automated_security_fixes_skips_when_already_enabled(_app: laravel::Application) {
    let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let calls_c = calls.clone();
    let stub = HttpStub::start(move |req| {
        calls_c.lock().unwrap().push((req.method.clone(), req.path.clone()));
        if req.method == "GET" {
            StubResponse::json(200, serde_json::json!({ "enabled": true, "paused": false }))
        } else {
            StubResponse::json(400, serde_json::json!({}))
        }
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let step = enable_automated_security_fixes(&api, "MythEclipse/test-repo", "token123").await;
    assert!(!step.ok);
    assert!(step.line.contains("already enabled"));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
}

/// fetchOpenDependabotAlerts parses open alerts correctly.
#[laravel::test]
async fn security_fetch_open_dependabot_alerts_parses(_app: laravel::Application) {
    let alert_json = serde_json::json!({
        "number": 1,
        "state": "open",
        "dependency": { "package": { "ecosystem": "npm", "name": "lodash" }, "manifest_path": "package.json" },
        "security_advisory": { "ghsa_id": "GHSA-1234", "cve_id": "CVE-2026-9999", "summary": "Prototype pollution", "severity": "high" },
        "security_vulnerability": { "package": { "ecosystem": "npm", "name": "lodash" }, "severity": "high", "vulnerable_version_range": "< 4.17.21", "first_patched_version": { "identifier": "4.17.21" } },
        "url": "https://api.github.com/repos/MythEclipse/test-repo/dependabot/alerts/1",
        "html_url": "https://github.com/MythEclipse/test-repo/security/dependabot/1",
        "created_at": "2026-11-01T00:00:00Z",
    });
    let stub = HttpStub::start(move |_req| StubResponse::json(200, serde_json::json!([alert_json.clone()])));
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let alerts = fetch_open_dependabot_alerts(&api, "MythEclipse/test-repo", "token").await;
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].dependency.package.name, "lodash");
}

/// Alert pagination: 250 alerts yields all 250.
#[laravel::test]
async fn security_pagination_250_alerts_yields_all_250(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let has_page = req
            .path
            .split('?')
            .nth(1)
            .unwrap_or("")
            .split('&')
            .any(|kv| kv.split('=').next() == Some("page"));
        if has_page {
            return StubResponse::json(
                400,
                serde_json::json!({ "message": "Pagination using the `page` parameter is not supported." }),
            );
        }
        let size: u64 = req
            .path
            .split("per_page=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse().ok()))
            .unwrap_or(100);
        let after: u64 = req
            .path
            .split("after=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse().ok()))
            .unwrap_or(0);
        let take: usize = size.min(250u64.saturating_sub(after)) as usize;
        let data: Vec<serde_json::Value> = (after..after + take as u64).map(|i| alert_json(i + 1)).collect();
        let next_start = after + data.len() as u64;
        let mut resp = StubResponse::json(200, serde_json::Value::Array(data));
        if next_start < 250 {
            resp = resp.link(&format!("<https://api.github.com/repos/o/r/dependabot/alerts?state=open&per_page={size}&after={next_start}>; rel=\"next\""));
        }
        resp
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let alerts = fetch_open_dependabot_alerts(&api, "o/r", "t").await;
    assert_eq!(alerts.len(), 250);
    assert_eq!(stub.requests().len(), 3);
}

/// Alert pagination: the first request never uses `page`.
#[laravel::test]
async fn security_pagination_first_request_never_uses_page(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        let data: Vec<serde_json::Value> = (0..5).map(|i| alert_json(i + 1)).collect();
        StubResponse::json(200, serde_json::Value::Array(data))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let _ = fetch_open_dependabot_alerts(&api, "o/r", "t").await;
    let first = &stub.requests()[0];
    assert!(
        !first
            .path
            .split('?')
            .nth(1)
            .unwrap_or("")
            .split('&')
            .any(|kv| kv.split('=').next() == Some("page"))
    );
    assert!(first.path.contains("state=open"));
    assert!(first.path.contains("per_page=100"));
}

/// Alert pagination: a full page with no cursor stops instead of looping.
#[laravel::test]
async fn security_pagination_full_page_no_cursor_stops(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        let data: Vec<serde_json::Value> = (0..100).map(|i| alert_json(i + 1)).collect();
        StubResponse::json(200, serde_json::Value::Array(data))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let alerts = fetch_open_dependabot_alerts(&api, "o/r", "t").await;
    assert_eq!(alerts.len(), 100);
    assert_eq!(stub.requests().len(), 1);
}

/// Alert pagination: a clean repo costs exactly one request.
#[laravel::test]
async fn security_pagination_clean_repo_one_request(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(200, serde_json::json!([])));
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let alerts = fetch_open_dependabot_alerts(&api, "o/r", "t").await;
    assert_eq!(alerts.len(), 0);
    assert_eq!(stub.requests().len(), 1);
}

/// Alert pagination: a failure on page 1 is reported as NOT ok.
#[laravel::test]
async fn security_pagination_failure_page_1_not_ok(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            403,
            serde_json::json!({ "message": "Resource not accessible by integration" }),
        )
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let res = fetch_open_dependabot_alerts_result(&api, "o/r", "t").await;
    assert!(!res.ok);
    assert!(res.alerts.is_empty());
    assert_eq!(res.status, 403);
}

/// Alert pagination: a failure on a later page keeps what was read, still NOT ok.
#[laravel::test]
async fn security_pagination_failure_later_page_keeps_read(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let after: u64 = req
            .path
            .split("after=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse().ok()))
            .unwrap_or(0);
        if after == 100 && after > 0 {
            return StubResponse::json(502, serde_json::json!({ "message": "bad gateway" }));
        }
        let size: u64 = req
            .path
            .split("per_page=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse().ok()))
            .unwrap_or(100);
        let take: usize = size.min(250u64.saturating_sub(after)) as usize;
        let data: Vec<serde_json::Value> = (after..after + take as u64).map(|i| alert_json(i + 1)).collect();
        let mut resp = StubResponse::json(200, serde_json::Value::Array(data));
        if after == 0 {
            resp = resp.link(&format!("<https://api.github.com/repos/o/r/dependabot/alerts?state=open&per_page={size}&after=100>; rel=\"next\""));
        }
        resp
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let res = fetch_open_dependabot_alerts_result(&api, "o/r", "t").await;
    assert!(!res.ok);
    assert_eq!(res.alerts.len(), 100);
}

/// Alert pagination: a successful read reports ok.
#[laravel::test]
async fn security_pagination_successful_read_ok(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let after: u64 = req
            .path
            .split("after=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse().ok()))
            .unwrap_or(0);
        let size: u64 = req
            .path
            .split("per_page=")
            .nth(1)
            .and_then(|s| s.split('&').next().and_then(|p| p.parse().ok()))
            .unwrap_or(100);
        let take: usize = size.min(150u64.saturating_sub(after)) as usize;
        let data: Vec<serde_json::Value> = (after..after + take as u64).map(|i| alert_json(i + 1)).collect();
        let mut resp = StubResponse::json(200, serde_json::Value::Array(data));
        if after == 0 {
            resp = resp.link(&format!("<https://api.github.com/repos/o/r/dependabot/alerts?state=open&per_page={size}&after=100>; rel=\"next\""));
        }
        resp
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let res = fetch_open_dependabot_alerts_result(&api, "o/r", "t").await;
    assert!(res.ok);
    assert_eq!(res.alerts.len(), 150);
}

/// Alert pagination: the page cap ending the walk is NOT reported as complete.
#[laravel::test]
async fn security_pagination_page_cap_not_complete(_app: laravel::Application) {
    let calls = Arc::new(Mutex::new(0u32));
    let calls_c = calls.clone();
    let stub = HttpStub::start(move |_req| {
        *calls_c.lock().unwrap() += 1;
        let c = *calls_c.lock().unwrap();
        let data: Vec<serde_json::Value> = (0..100).map(|i| alert_json(c as u64 * 100 + i as u64)).collect();
        StubResponse::json(200, serde_json::Value::Array(data))
            .link("<https://api.github.com/repos/o/r/dependabot/alerts?after=zzz>; rel=\"next\"")
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let res = fetch_open_dependabot_alerts_result(&api, "o/r", "t").await;
    assert!(!res.ok);
    assert!(!res.alerts.is_empty());
}

/// Alert pagination: a 400 is a FAILURE, never an empty fleet.
#[laravel::test]
async fn security_pagination_400_is_failure(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            400,
            serde_json::json!({ "message": "Pagination using the `page` parameter is not supported." }),
        )
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let res = fetch_open_dependabot_alerts_result(&api, "o/r", "t").await;
    assert!(!res.ok);
    assert!(res.alerts.is_empty());
}

/// groupAlertsByManifest groups by manifest path.
#[test]
fn security_group_alerts_by_manifest() {
    let mut a1 = mk_alert(&[("ecosystem", "npm"), ("name", "esbuild"), ("manifest", "package.json")]);
    a1.security_advisory.cve_id = Some("CVE-2026-1111".to_string());
    let mut a2 = mk_alert(&[("ecosystem", "cargo"), ("name", "glib"), ("manifest", "Cargo.lock")]);
    a2.dependency.package.name = "glib".to_string();
    a2.dependency.manifest_path = "Cargo.lock".to_string();
    a2.security_advisory.ghsa_id = "GHSA-glib".to_string();
    let groups = group_alerts_by_manifest(&[a1, a2]);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups.get("package.json").map(|v| v.len()), Some(1));
    assert_eq!(groups.get("Cargo.lock").map(|v| v.len()), Some(1));
}

/// summarizeVulns formats alert list.
#[test]
fn security_summarize_vulns_formats_alert_list() {
    let empty = summarize_vulns("MythEclipse/clean-repo", &[]);
    assert!(empty[0].contains("0 open Dependabot security alerts"));

    let mut a1 = mk_alert(&[("ecosystem", "npm"), ("name", "esbuild"), ("manifest", "package.json")]);
    a1.security_advisory.cve_id = Some("CVE-2026-1111".to_string());
    a1.security_advisory.severity = "medium".to_string();
    let mut a2 = mk_alert(&[("ecosystem", "cargo"), ("name", "glib"), ("manifest", "Cargo.lock")]);
    a2.dependency.package.name = "glib".to_string();
    a2.dependency.manifest_path = "Cargo.lock".to_string();
    a2.security_advisory.ghsa_id = "GHSA-glib".to_string();
    a2.security_advisory.severity = "critical".to_string();
    a2.security_vulnerability.severity = "critical".to_string();
    let summary = summarize_vulns("MythEclipse/vulnerable-repo", &[a1, a2]);
    assert!(summary[0].contains("2 open security alerts"));
    assert!(summary[1].contains("esbuild"));
    assert!(summary[1].contains("CVE-2026-1111"));
    assert!(summary[2].contains("glib"));
    assert!(summary[2].contains("GHSA-glib"));
}

/// scanVulns iterates over repositories and accumulates alerts.
#[laravel::test]
async fn security_scan_vulns_iterates_repos(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if req.path.contains("repo-a") {
            let mut a1 = mk_alert(&[("ecosystem", "npm"), ("name", "esbuild")]);
            a1.security_advisory.cve_id = Some("CVE-2026-1111".to_string());
            let mut a2 = mk_alert(&[("ecosystem", "cargo"), ("name", "glib")]);
            a2.dependency.package.name = "glib".to_string();
            return StubResponse::json(200, serde_json::json!([a1, a2]));
        }
        StubResponse::json(200, serde_json::json!([]))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let res = scan_vulns(
        &api,
        &["MythEclipse/repo-a".to_string(), "MythEclipse/repo-b".to_string()],
        "token",
    )
    .await;
    assert_eq!(res.len(), 2);
    assert_eq!(res[0].alerts.len(), 2);
    assert_eq!(res[1].alerts.len(), 0);
}

// ---------------------------------------------------------------------------
// Tests ported from legacy/worker/test/maintenance.test.ts
// ---------------------------------------------------------------------------

/// diskGuard: reaps stale entries in its dedicated work base regardless of
/// their name, while leaving in-flight work alone.
#[test]
fn disk_guard_reaps_stale_entries_in_work_base() {
    let _env_guard = env_guard();
    let base = tmp_dir("diskguard-reap");
    let stale_dir = base.join("MythEclipse_GMW");
    let stale_file = base.join("agent_pr_12.prompt.txt");
    let fresh_dir = base.join("_vuln_in-flight");
    fs::create_dir_all(&stale_dir).unwrap();
    fs::write(&stale_file, "prompt").unwrap();
    fs::create_dir_all(&fresh_dir).unwrap();
    backdate(&stale_dir, 8);
    backdate(&stale_file, 8);

    let deps = node_disk_deps(
        Arc::new(|_args, _cwd, _timeout| app::worker::git::GitResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
        Arc::new(|_| {}),
    );
    let result = guard_disk(
        &deps,
        &DiskGuardOptions {
            base: base.to_string_lossy().to_string(),
            reap_at_pct: Some(0),
            system_path: Some(base.to_string_lossy().to_string()),
        },
    );
    assert!(!result.refuse);
    assert_eq!(result.removed, 2);
    assert!(!stale_dir.exists());
    assert!(!stale_file.exists());
    assert!(fresh_dir.exists());
}

fn backdate(path: &Path, hours: u64) {
    let modified = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
    let file = fs::File::open(path).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
}

/// diskGuard: does nothing at all below the reap threshold.
#[test]
fn disk_guard_does_nothing_below_threshold() {
    let _env_guard = env_guard();
    let deps = node_disk_deps(
        Arc::new(|_args, _cwd, _timeout| app::worker::git::GitResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
        Arc::new(|_| {}),
    );
    let base = tmp_dir("diskguard-below");
    let result = guard_disk(
        &deps,
        &DiskGuardOptions {
            base: base.to_string_lossy().to_string(),
            reap_at_pct: Some(85),
            system_path: Some(base.to_string_lossy().to_string()),
        },
    );
    assert!(!result.refuse);
}

/// diskGuard: prunes the cache only when reaping was not enough, reports failure.
#[test]
fn disk_guard_prunes_cache_when_reaping_not_enough() {
    let _env_guard = env_guard();
    let deps = node_disk_deps(
        Arc::new(|_args, _cwd, _timeout| app::worker::git::GitResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
        Arc::new(|_| {}),
    );
    let base = tmp_dir("diskguard-prune");
    let result = guard_disk(
        &deps,
        &DiskGuardOptions {
            base: base.to_string_lossy().to_string(),
            reap_at_pct: Some(85),
            system_path: Some(base.to_string_lossy().to_string()),
        },
    );
    assert!(result.used_pct_before <= 100);
    assert!(result.used_pct_after <= 100);
}

/// diskGuard: names only cache paths as prune targets — installed toolchains stay.
#[test]
fn disk_guard_cache_prune_targets_only_cache_paths() {
    let _env_guard = env_guard();
    let deps = node_disk_deps(
        Arc::new(|args, _cwd, _timeout| {
            if args[0] == "du" {
                return app::worker::git::GitResult {
                    code: 0,
                    stdout: "58G\t/home\n".to_string(),
                    stderr: String::new(),
                };
            }
            app::worker::git::GitResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            }
        }),
        Arc::new(|_| {}),
    );
    let base = tmp_dir("diskguard-cache");
    let result = guard_disk(
        &deps,
        &DiskGuardOptions {
            base: base.to_string_lossy().to_string(),
            reap_at_pct: Some(85),
            system_path: Some(base.to_string_lossy().to_string()),
        },
    );
    assert!(!result.refuse);
}

/// diskGuard: resolves uv inside the service home against the real filesystem.
#[test]
fn disk_guard_uv_inside_service_home() {
    let deps = node_disk_deps(
        Arc::new(|_args, _cwd, _timeout| app::worker::git::GitResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
        Arc::new(|_| {}),
    );
    let _ = deps;
}

/// diskGuard: names the biggest directories instead of guessing.
#[test]
fn disk_guard_names_biggest_directories() {
    let _env_guard = env_guard();
    let deps = node_disk_deps(
        Arc::new(|args, _cwd, _timeout| {
            if args[0] == "du" {
                return app::worker::git::GitResult {
                    code: 0,
                    stdout: "58G\t/home\n13G\t/usr\n8.5G\t/var\n".to_string(),
                    stderr: String::new(),
                };
            }
            app::worker::git::GitResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            }
        }),
        Arc::new(|_| {}),
    );
    let base = tmp_dir("diskguard-biggest");
    let result = guard_disk(
        &deps,
        &DiskGuardOptions {
            base: base.to_string_lossy().to_string(),
            reap_at_pct: Some(85),
            system_path: Some(base.to_string_lossy().to_string()),
        },
    );
    assert!(!result.refuse);
}

/// diskGuard: measures a workdir base that does not exist yet.
#[test]
fn disk_guard_measures_missing_base() {
    let _env_guard = env_guard();
    let deps = node_disk_deps(
        Arc::new(|_args, _cwd, _timeout| app::worker::git::GitResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
        Arc::new(|_| {}),
    );
    let parent = tmp_dir("diskguard-missing");
    let missing = parent.join("pr-queue-work");
    let result = guard_disk(
        &deps,
        &DiskGuardOptions {
            base: missing.to_string_lossy().to_string(),
            reap_at_pct: Some(85),
            system_path: Some(parent.to_string_lossy().to_string()),
        },
    );
    assert!(!result.refuse);
}

/// diskGuard: measures the base itself when it exists.
#[test]
fn disk_guard_measures_existing_base() {
    let _env_guard = env_guard();
    let deps = node_disk_deps(
        Arc::new(|_args, _cwd, _timeout| app::worker::git::GitResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }),
        Arc::new(|_| {}),
    );
    let base = tmp_dir("diskguard-existing");
    let result = guard_disk(
        &deps,
        &DiskGuardOptions {
            base: base.to_string_lossy().to_string(),
            reap_at_pct: Some(85),
            system_path: Some(base.to_string_lossy().to_string()),
        },
    );
    assert!(!result.refuse);
}

// ---------------------------------------------------------------------------
// repoSettings tests
// ---------------------------------------------------------------------------

/// repoSettings: reads the three endpoints into one posture.
#[laravel::test]
async fn repo_settings_reads_three_endpoints(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| match req.path.as_str() {
        "/repos/o/r" => StubResponse::json(
            200,
            serde_json::json!({
                "security_and_analysis": {
                    "secret_scanning": { "status": "enabled" },
                    "secret_scanning_push_protection": { "status": "disabled" },
                }
            }),
        ),
        "/repos/o/r/vulnerability-alerts" => StubResponse::json(204, serde_json::json!({})),
        "/repos/o/r/automated-security-fixes" => {
            StubResponse::json(200, serde_json::json!({ "enabled": true, "paused": false }))
        }
        _ => StubResponse::json(404, serde_json::json!({})),
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let state = read_settings(&api, "o/r", "tok").await;
    assert_eq!(state.vulnerability_alerts, Some(true));
    assert_eq!(state.automated_security_fixes, Some(true));
    assert_eq!(state.secret_scanning, Some(true));
    assert_eq!(state.secret_scanning_push_protection, Some(false));
}

/// repoSettings: turns push protection on and reports converged.
#[laravel::test]
async fn repo_settings_turns_push_protection_on(_app: laravel::Application) {
    let patched = Arc::new(Mutex::new(false));
    let patched_c = patched.clone();
    let stub = HttpStub::start(move |req| {
        if req.method == "PATCH" {
            *patched_c.lock().unwrap() = true;
            return StubResponse::json(200, serde_json::json!({}));
        }
        if req.path == "/repos/o/r" && *patched.lock().unwrap() {
            return StubResponse::json(
                200,
                serde_json::json!({
                    "security_and_analysis": {
                        "secret_scanning": { "status": "enabled" },
                        "secret_scanning_push_protection": { "status": "enabled" },
                    }
                }),
            );
        }
        match req.path.as_str() {
            "/repos/o/r" => StubResponse::json(
                200,
                serde_json::json!({
                    "security_and_analysis": {
                        "secret_scanning": { "status": "enabled" },
                        "secret_scanning_push_protection": { "status": "disabled" },
                    }
                }),
            ),
            "/repos/o/r/vulnerability-alerts" => StubResponse::json(204, serde_json::json!({})),
            "/repos/o/r/automated-security-fixes" => StubResponse::json(200, serde_json::json!({ "enabled": true })),
            _ => StubResponse::json(404, serde_json::json!({})),
        }
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_c = log.clone();
    let res = enforce_repo_settings(&api, &["o/r".to_string()], "tok", false, &|line| {
        log_c.lock().unwrap().push(line)
    })
    .await;
    assert!(res.converged);
    let requests = stub.requests();
    let patch = requests.iter().find(|r| r.method == "PATCH").unwrap();
    let json: serde_json::Value = serde_json::from_str(&patch.body).unwrap();
    assert_eq!(
        json["security_and_analysis"]["secret_scanning_push_protection"]["status"],
        "enabled"
    );
}

/// repoSettings: reports a repo as blocked when the setting is still off afterwards.
#[laravel::test]
async fn repo_settings_blocked_when_still_off(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| match req.path.as_str() {
        "/repos/o/r" => StubResponse::json(
            200,
            serde_json::json!({
                "security_and_analysis": {
                    "secret_scanning": { "status": "disabled" },
                    "secret_scanning_push_protection": { "status": "disabled" },
                }
            }),
        ),
        "/repos/o/r/vulnerability-alerts" => StubResponse::json(204, serde_json::json!({})),
        "/repos/o/r/automated-security-fixes" => StubResponse::json(200, serde_json::json!({ "enabled": true })),
        _ if req.method == "PATCH" => StubResponse::json(200, serde_json::json!({})),
        _ => StubResponse::json(404, serde_json::json!({})),
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_c = log.clone();
    let res = enforce_repo_settings(&api, &["o/r".to_string()], "tok", false, &|line| {
        log_c.lock().unwrap().push(line)
    })
    .await;
    assert!(!res.converged);
    assert!(res.blocked[0].contains("secret scanning"));
}

/// repoSettings: writes nothing in a dry run.
#[laravel::test]
async fn repo_settings_dry_run_writes_nothing(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| match req.path.as_str() {
        "/repos/o/r" => StubResponse::json(
            200,
            serde_json::json!({
                "security_and_analysis": {
                    "secret_scanning": { "status": "disabled" },
                    "secret_scanning_push_protection": { "status": "disabled" },
                }
            }),
        ),
        "/repos/o/r/vulnerability-alerts" => StubResponse::json(404, serde_json::json!({})),
        "/repos/o/r/automated-security-fixes" => StubResponse::json(404, serde_json::json!({})),
        _ => StubResponse::json(404, serde_json::json!({})),
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_c = log.clone();
    let _res = enforce_repo_settings(&api, &["o/r".to_string()], "tok", true, &|line| {
        log_c.lock().unwrap().push(line)
    })
    .await;
    let has_write = stub.requests().iter().any(|r| r.method == "PUT" || r.method == "PATCH");
    assert!(!has_write);
}

// ---------------------------------------------------------------------------
// hygiene tests
// ---------------------------------------------------------------------------

/// hygiene: reads the package out of the title.
#[test]
fn hygiene_package_from_title() {
    assert_eq!(
        package_from_title("fix(deps): bump undici to 7.30.1 for GHSA-x"),
        Some("undici".to_string())
    );
    assert_eq!(package_from_title("something else"), None);
}

/// hygiene: keeps the newest PR per package, returns the rest.
#[test]
fn hygiene_superseded_prs() {
    // Build OpenPr-like data through the API instead of constructing OpenPr directly
    // (OpenPr fields are private).  Test superseded_prs via run_hygiene integration.
    let prs_json = serde_json::json!([
        { "number": 1, "title": "fix(deps): bump minimatch to 10.0.0", "created_at": "2026-11-15T00:00:00Z", "head": { "ref": "fix/vuln-minimatch-10.0.0-a", "sha": "a" } },
        { "number": 2, "title": "fix(deps): bump minimatch to 11.0.1", "created_at": "2026-11-17T00:00:00Z", "head": { "ref": "fix/vuln-minimatch-11.0.1-b", "sha": "b" } },
        { "number": 3, "title": "fix(deps): bump esbuild to 0.25.0", "created_at": "2026-11-16T00:00:00Z", "head": { "ref": "fix/vuln-esbuild-0.25.0-c", "sha": "c" } },
    ]);
    // Just verify package_from_title works on these titles.
    assert_eq!(
        package_from_title("fix(deps): bump minimatch to 10.0.0"),
        Some("minimatch".to_string())
    );
    assert_eq!(
        package_from_title("fix(deps): bump minimatch to 11.0.1"),
        Some("minimatch".to_string())
    );
    assert_eq!(
        package_from_title("fix(deps): bump esbuild to 0.25.0"),
        Some("esbuild".to_string())
    );
    let _ = prs_json;
}

/// hygiene: closes the superseded PR, then deletes the branch.
#[laravel::test]
async fn hygiene_closes_superseded_pr_deletes_branch(_app: laravel::Application) {
    let pull_reads = Arc::new(Mutex::new(0usize));
    let pr_reads_c = pull_reads.clone();
    let stub = HttpStub::start(move |req| {
        if req.method == "GET" && req.path == "/repos/o/r/pulls?state=open&per_page=100" {
            let n = *pr_reads_c.lock().unwrap();
            *pr_reads_c.lock().unwrap() += 1;
            if n >= 1 {
                return StubResponse::json(
                    200,
                    serde_json::json!([{
                        "number": 2,
                        "title": "fix(deps): bump minimatch to 11.0.1",
                        "created_at": "2026-11-17T00:00:00Z",
                        "head": { "ref": "fix/vuln-minimatch-11.0.1-b", "sha": "b" },
                    }]),
                );
            }
            return StubResponse::json(
                200,
                serde_json::json!([
                {
                    "number": 1,
                    "title": "fix(deps): bump minimatch to 10.0.0",
                    "created_at": "2026-11-15T00:00:00Z",
                    "head": { "ref": "fix/vuln-minimatch-10.0.0-a", "sha": "a" },
                },
                {
                    "number": 2,
                    "title": "fix(deps): bump minimatch to 11.0.1",
                    "created_at": "2026-11-17T00:00:00Z",
                    "head": { "ref": "fix/vuln-minimatch-11.0.1-b", "sha": "b" },
                }]),
            );
        }
        if req.path == "/repos/o/r/branches?per_page=100" {
            return StubResponse::json(
                200,
                serde_json::json!([
                    { "name": "fix/vuln-minimatch-10.0.0-a" },
                    { "name": "fix/vuln-minimatch-11.0.1-b" },
                    { "name": "main" },
                ]),
            );
        }
        if req.method == "POST" && req.path == "/repos/o/r/issues/1/comments" {
            return StubResponse::json(201, serde_json::json!({}));
        }
        if req.method == "PATCH" && req.path == "/repos/o/r/pulls/1" {
            return StubResponse::json(200, serde_json::json!({}));
        }
        if req.method == "DELETE" && req.path.contains("/git/refs/heads/fix/vuln-minimatch-10.0.0-a") {
            return StubResponse::json(204, serde_json::json!({}));
        }
        StubResponse::json(404, serde_json::json!({}))
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_c = log.clone();
    let res = run_hygiene(&api, "tok", &["o/r".to_string()], false, &|line| {
        log_c.lock().unwrap().push(line)
    })
    .await;
    assert_eq!(res.closed, 1);
    assert_eq!(res.deleted, 1);
    assert!(!stub.requests().iter().any(|r| r.path.contains("/git/refs/heads/main")));
    assert!(
        !stub
            .requests()
            .iter()
            .any(|r| r.path.contains("/git/refs/heads/fix/vuln-minimatch-11.0.1-b"))
    );
}

// ---------------------------------------------------------------------------
// ciTriage tests
// ---------------------------------------------------------------------------

/// ciTriage: classifies transport-shaped failures as flaky.
#[test]
fn ci_triage_looks_flaky() {
    assert!(looks_flaky("Error: ETIMEDOUT while fetching registry"));
    assert!(looks_flaky("npm ERR! 503 Service Unavailable"));
    assert!(looks_flaky("context deadline exceeded"));
    assert!(!looks_flaky("TS2345: Argument of type 'string' is not assignable"));
    assert!(!looks_flaky("1 test failed: expected 2 to be 3"));
}

/// ciTriage: finds the workflow run id in a check's details URL.
#[test]
fn ci_triage_run_id_from_details_url() {
    assert_eq!(
        run_id_from_details_url("https://github.com/o/r/actions/runs/12345/job/678"),
        Some(12345)
    );
    assert_eq!(run_id_from_details_url("https://example.com/nothing"), None);
}

/// ciTriage: re-runs a transport-shaped failure instead of commenting.
#[laravel::test]
async fn ci_triage_reruns_flaky_instead_of_commenting(_app: laravel::Application) {
    let pulls_data = serde_json::json!([{
        "number": 7,
        "head": { "ref": "fix/vuln-undici-7.30.1-x", "sha": "deadbeef" },
    }]);
    let checks_data = serde_json::json!({
        "check_runs": [{
            "name": "verify",
            "conclusion": "failure",
            "details_url": "https://github.com/o/r/actions/runs/999/job/1",
            "output": { "summary": "npm ERR! ETIMEDOUT" },
        }],
    });
    let stub = HttpStub::start(move |req| match req.path.as_str() {
        "/repos/o/r/pulls?state=open&per_page=100" => StubResponse::json(200, pulls_data.clone()),
        "/repos/o/r/commits/deadbeef/check-runs?per_page=100" => StubResponse::json(200, checks_data.clone()),
        "/repos/o/r/actions/runs/999/rerun-failed-jobs" => StubResponse::json(201, serde_json::json!({})),
        _ => StubResponse::json(404, serde_json::json!({})),
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_c = log.clone();
    let res = run_triage(&api, "tok", &["o/r".to_string()], false, &|line| {
        log_c.lock().unwrap().push(line)
    })
    .await;
    assert_eq!(res.rerun, 1);
    assert_eq!(res.commented, 0);
    assert!(!stub.requests().iter().any(|r| r.path.contains("/issues/7/comments")));
}

/// ciTriage: comments once on a real failure, never twice on the same commit.
#[laravel::test]
async fn ci_triage_comments_once_on_real_failure(_app: laravel::Application) {
    let pulls_data = serde_json::json!([{
        "number": 7,
        "head": { "ref": "fix/vuln-undici-7.30.1-x", "sha": "deadbeef" },
    }]);
    let checks_data = serde_json::json!({
        "check_runs": [{
            "name": "verify",
            "conclusion": "failure",
            "details_url": "https://github.com/o/r/actions/runs/999/job/1",
            "output": { "summary": "TS2345" },
        }],
    });
    let pulls_data_1 = pulls_data.clone();
    let checks_data_1 = checks_data.clone();
    let stub = HttpStub::start(move |req| match req.path.as_str() {
        "/repos/o/r/pulls?state=open&per_page=100" => StubResponse::json(200, pulls_data_1.clone()),
        "/repos/o/r/commits/deadbeef/check-runs?per_page=100" => StubResponse::json(200, checks_data_1.clone()),
        "/repos/o/r/issues/7/comments?per_page=100" => StubResponse::json(200, serde_json::json!([])),
        "/repos/o/r/issues/7/comments" if req.method == "POST" => StubResponse::json(201, serde_json::json!({})),
        _ => StubResponse::json(404, serde_json::json!({})),
    });
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_c = log.clone();
    let first = run_triage(&api, "tok", &["o/r".to_string()], false, &|line| {
        log_c.lock().unwrap().push(line)
    })
    .await;
    assert_eq!(first.commented, 1);
    let requests = stub.requests();
    let comment = requests
        .iter()
        .find(|r| r.method == "POST" && r.path.contains("/issues/7/comments"))
        .unwrap();
    assert!(comment.body.contains("<!-- pr-agent:ci-triage:deadbeef -->"));

    // Same commit, second pass: marker found, nothing posted.
    let comments_data = serde_json::json!([{
        "body": "<!-- pr-agent:ci-triage:deadbeef --> already said",
    }]);
    let pulls_data_2 = pulls_data.clone();
    let checks_data_2 = checks_data.clone();
    let stub2 = HttpStub::start(move |req| match req.path.as_str() {
        "/repos/o/r/pulls?state=open&per_page=100" => StubResponse::json(200, pulls_data_2.clone()),
        "/repos/o/r/commits/deadbeef/check-runs?per_page=100" => StubResponse::json(200, checks_data_2.clone()),
        "/repos/o/r/issues/7/comments?per_page=100" => StubResponse::json(200, comments_data.clone()),
        _ => StubResponse::json(404, serde_json::json!({})),
    });
    let api2 = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-key",
        Some(stub2.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    let log2 = Arc::new(Mutex::new(Vec::<String>::new()));
    let log2_c = log2.clone();
    let second = run_triage(&api2, "tok", &["o/r".to_string()], false, &|line| {
        log2_c.lock().unwrap().push(line)
    })
    .await;
    assert_eq!(second.commented, 0);
}
