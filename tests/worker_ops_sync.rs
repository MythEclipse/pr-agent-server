//! Port of legacy/worker/test/{ops,sync,sync-verification,fork-pagination,merge-token,merge-404-gone}.test.ts
//!
//! One integration test file. Every external effect is faked:
//!   * a local HttpStub (127.0.0.1) stands in for GitHub,
//!   * temp dirs stand in for workdir / state files,
//!   * a fake GitRunner stands in for git,
//!   * env vars are saved/restored around each mutating test.
//! No real network, GitHub, Discord or Hermes is contacted.
#![allow(dead_code, unused_imports, unused_variables, non_snake_case, clippy::all)]

mod common;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());
fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
use common::{HttpStub, StubResponse};

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use app::worker::agent::{AgentClient, AgentClientOptions};
use app::worker::cli::{run_cli, sync_hooks_exit_code};
use app::worker::deps::{DEFAULT_WEBHOOK_URL, Workdirs, WorkerDeps};
use app::worker::git::{GitResult, GitRunner, is_protected_push_error, is_workflow_push_error};
use app::worker::github::{GitHubApi, RequestOpts};
use app::worker::ops::repo_list::to_owned_repo;
use app::worker::ops::sync_hooks::{
    AUTO_MERGE_FILE, AUTO_MERGE_OPTOUT_LABEL, AUTO_MERGE_POLICY_NAME, CODEQL_FILE, DEPENDABOT_FILE,
    GMW_DEPENDABOT_FILE, OWNER_DEFAULT, PR_AGENT_WEBHOOK_URL, SyncHooksDeps, SyncSummary, WEBHOOK_EVENTS,
    dependabot_lanes_for, dependabot_template_body, filter_dependabot_template, run_sync_hooks,
};
use app::worker::ops::vuln_fixer::{
    Lane as VulnLane, PatchedVersion, VulnAlert, VulnDependency, VulnPackage, VulnSecurityAdvisory,
    VulnSecurityVulnerability, derivable_lanes, has_patch, lanes_in_config, missing_lanes, with_derived_lanes,
};
use app::worker::pr::ci::SELF_CHECK_NAMES;
use app::worker::pr::context::{Ctx, PrResult};
use app::worker::pr::gates::{step_merge, step_safety_and_ci};
use app::worker::pr::merge::{MergeDeps, MergeResult, merge_pr};
use app::worker::report::Report;
use app::worker::state::SyncState;
use app::worker::sync::config::{
    Branches, RepoOverride, SyncConfig, UPSTREAM_SYNC_DEFAULTS, num, pending_verify, skip_repo_overrides, sync_config,
    sync_entry, upstream_sync_enabled,
};
use app::worker::sync::merge::{
    SALVAGE_LINE, SYNC_PR_PREFIX, SYNC_TMP_BASE, quality_line, resolving_line, sync_commit_if_dirty, sync_fetch_url,
    sync_finish_merge, sync_has_conflict_markers, sync_revert_merge, sync_unmerged_files,
};
use app::worker::sync::openpr::open_sync_pr;
use app::worker::sync::prompts::{conflict_prompt, quality_prompt};
use app::worker::sync::repos::{list_fork_repos, sync_open_pr, upstream_status};
use app::worker::sync::sweep::{SweepOptions, sweep_forks};
use app::worker::sync::types::{ForkRepo, RevertArgs, SyncRequest, SyncStatus};
use app::worker::sync::verify::verify_pending_syncs;
use app::worker::templates::template_body;

use base64::Engine as _;
use serde_json::{Map, Value, json};

const PR_AGENT_URL: &str = PR_AGENT_WEBHOOK_URL;
const DEPENDABOT_PATH: &str = ".github/dependabot.yml";
const GMW_DEPENDABOT_PATH: &str = ".github/dependabot-gmw.yml";
const AUTO_MERGE_PATH: &str = ".github/workflows/dependabot-auto-merge.yml";
const CODEQL_PATH: &str = ".github/workflows/codeql.yml";
const LEGACY_AUTO_MERGE_PATH: &str = ".github/dependabot-auto-merge.yml";

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}
fn unb64(s: &str) -> String {
    String::from_utf8(base64::engine::general_purpose::STANDARD.decode(s).unwrap()).unwrap()
}

struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => unsafe { env::set_var(self.key, v) },
            None => unsafe { env::remove_var(self.key) },
        }
    }
}

/// Set an env var for the duration of a test, restoring on drop.
fn with_env(key: &'static str, value: &str) -> EnvGuard {
    let prev = env::var(key).ok();
    unsafe { env::set_var(key, value) };
    EnvGuard { key, prev }
}

/// Remove an env var for the duration of a test, restoring on drop.
fn without_env(key: &'static str) -> EnvGuard {
    let prev = env::var(key).ok();
    unsafe { env::remove_var(key) };
    EnvGuard { key, prev }
}

struct HermeticNotifyEnvGuard {
    saved: HashMap<&'static str, Option<String>>,
}

impl Drop for HermeticNotifyEnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            match v {
                Some(s) => unsafe { env::set_var(k, s) },
                None => unsafe { env::remove_var(k) },
            }
        }
    }
}

/// Unset the four notifying/credential env vars for the duration of the test.
fn hermetic_notify_env() -> HermeticNotifyEnvGuard {
    let keys = [
        "DISCORD_WEBHOOK_URL",
        "DISCORD_ALERT_WEBHOOK_URL",
        "PR_AGENT_NOTIFY_URL",
        "PR_AGENT_AGENT_API_KEY",
        "PR_AGENT_HERMES_API_KEY",
    ];
    let saved: HashMap<&'static str, Option<String>> = keys.iter().map(|k| (*k, env::var(k).ok())).collect();
    for k in &keys {
        unsafe { env::remove_var(k) };
    }
    HermeticNotifyEnvGuard { saved }
}

fn tmp_dir(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("pr-agent-ops-sync-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().to_string()
}

fn api_pointing_at(stub: &HttpStub, gh_token: Option<&str>) -> GitHubApi {
    let mut env = HashMap::new();
    if let Some(t) = gh_token {
        env.insert("GH_TOKEN".to_string(), t.to_string());
    }
    GitHubApi::with_options(
        "app-id",
        "private-key-pem",
        Some(stub.base_url.clone()),
        None,
        None,
        env,
    )
}

fn deps_with(api: Arc<GitHubApi>, dir: &str) -> WorkerDeps {
    WorkerDeps {
        api,
        agent: Arc::new(AgentClient::new(AgentClientOptions::default())),
        report: Arc::new(Report::new()),
        dry: false,
        webhook_secret: String::new(),
        webhook_url: DEFAULT_WEBHOOK_URL.to_string(),
        work_base: dir.to_string(),
        lock_path: format!("{dir}/worker.lock"),
        fix_state_file: format!("{dir}/fix-state.json"),
        sync_state_file: format!("{dir}/sync-state.json"),
    }
}

/// Fake git runner: canned results per verb, records pushes/commits/aborts.
#[derive(Clone, Default)]
struct FakeGitState {
    head: String,
    aborts: i32,
    pushes: Vec<String>,
    commits: Vec<Vec<String>>,
}

struct FakeGit {
    state: Mutex<FakeGitState>,
    merge_code: i32,
    unmerged: Vec<String>,
    markers: Vec<String>,
    grep_code: Option<i32>,
    merged_files: String,
    dirty: String,
    push: Option<Box<dyn Fn(&str) -> Option<GitResult> + Send + Sync>>,
    commit_result: Option<GitResult>,
    clone_result: GitResult,
    fetch_result: GitResult,
}

impl FakeGit {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeGitState {
                head: "pre".to_string() + &"0".repeat(37),
                ..Default::default()
            }),
            merge_code: 0,
            unmerged: Vec::new(),
            markers: Vec::new(),
            grep_code: None,
            merged_files: "src/a.ts\nsrc/b.ts\n".to_string(),
            dirty: String::new(),
            push: None,
            commit_result: None,
            clone_result: GitResult::default(),
            fetch_result: GitResult::default(),
        })
    }

    fn run(&self, args: &[String], _cwd: Option<&str>, _timeout: Option<u64>) -> GitResult {
        let mut state = self.state.lock().unwrap();
        let verb = args.first().cloned().unwrap_or_default();
        match verb.as_str() {
            "clone" => self.clone_result.clone(),
            "fetch" => self.fetch_result.clone(),
            "rev-parse" => GitResult {
                code: 0,
                stdout: format!("{}\n", state.head),
                stderr: String::new(),
            },
            "merge" => {
                if args.iter().any(|a| a == "--abort") {
                    state.aborts += 1;
                    GitResult::default()
                } else if self.merge_code == 0 {
                    state.head = "merge".to_string() + &"1".repeat(36);
                    GitResult::default()
                } else {
                    GitResult {
                        code: self.merge_code,
                        stdout: String::new(),
                        stderr: "CONFLICT".to_string(),
                    }
                }
            }
            "diff" => {
                if args.iter().any(|a| a == "--diff-filter=U") {
                    GitResult {
                        code: 0,
                        stdout: format!("{}\n", self.unmerged.join("\n")),
                        stderr: String::new(),
                    }
                } else {
                    GitResult {
                        code: 0,
                        stdout: format!("{}\n", self.merged_files),
                        stderr: String::new(),
                    }
                }
            }
            "grep" => {
                let code = self.grep_code.unwrap_or(if self.markers.is_empty() { 1 } else { 0 });
                GitResult {
                    code,
                    stdout: format!("{}\n", self.markers.join("\n")),
                    stderr: String::new(),
                }
            }
            "status" => GitResult {
                code: 0,
                stdout: format!("{}\n", self.dirty),
                stderr: String::new(),
            },
            "commit" => {
                state.commits.push(args.to_vec());
                let c = self.commit_result.clone().unwrap_or_default();
                GitResult {
                    code: c.code,
                    stdout: c.stdout,
                    stderr: c.stderr,
                }
            }
            "push" => {
                let refspec = args.last().cloned().unwrap_or_default();
                state.pushes.push(refspec.clone());
                match &self.push {
                    Some(f) => f(&refspec).unwrap_or_default(),
                    None => GitResult::default(),
                }
            }
            _ => GitResult::default(),
        }
    }
}

/// Run `f` with a `&GitRunner` backed by `git` (closure owns an `Arc<FakeGit>` so it is `'static`).
fn with_git_runner<F, R>(git: &Arc<FakeGit>, f: F) -> R
where
    F: FnOnce(&GitRunner) -> R,
{
    let git = Arc::clone(git);
    let runner = move |args: &[String], cwd: Option<&str>, timeout: Option<u64>| git.run(args, cwd, timeout);
    let runner: &GitRunner = &runner;
    f(runner)
}

/// ---- Hooks sync fake (HTTP handler for `run_sync_hooks`) ----

#[derive(Clone, Default, Debug)]
struct HooksFixture {
    hooks: Option<Vec<Value>>,
    files: Option<Map<String, Value>>,
    labels: Option<Vec<String>>,
    policies: Option<Vec<Value>>,
    alerts: Option<Vec<Value>>,
    private: Option<bool>,
    root: Option<Vec<String>>,
    tree: Option<Vec<String>>,
}

struct HooksState {
    repos: Vec<String>,
    fixtures: HashMap<String, HooksFixture>,
    calls: Vec<(String, String, Option<String>, Option<Value>)>,
}

fn hooks_stub(repos: Vec<String>, fixtures: HashMap<String, HooksFixture>) -> HttpStub {
    let state = Arc::new(Mutex::new(HooksState {
        repos,
        fixtures,
        calls: Vec::new(),
    }));
    let s = state.clone();
    HttpStub::start(move |req| {
        let mut st = state.lock().unwrap();
        let method = req.method.clone();
        let path = req.path.clone();
        let token = req
            .header("authorization")
            .and_then(|v| v.strip_prefix("token ").map(|s| s.to_string()));
        let json: Option<Value> = serde_json::from_str(&req.body).ok();
        st.calls
            .push((method.clone(), path.clone(), token.clone(), json.clone()));

        let full = format!("{method} {path}");

        // 1. Paged owned-repo listing: /user/repos?affiliation=owner&per_page=100
        if method == "GET" && path.starts_with("/user/repos?affiliation=owner&per_page=100") {
            let page = common::query_param(&path, "page").unwrap_or_else(|| "1".to_string());
            let page: usize = page.parse().unwrap_or(1);
            let data: Vec<Value> = if page == 1 {
                st.repos.iter().map(|r| json!({ "full_name": r })).collect()
            } else {
                Vec::new()
            };
            return StubResponse::json(200, json!(data));
        }

        // 2. Cursor-paginated Dependabot alerts: refuse `?page=`.
        if let Some(repo) = alert_repo(&full) {
            if path.contains("?page=") || path.contains("&page=") {
                return StubResponse::json(
                    400,
                    json!({ "message": "Pagination using the `page` parameter is not supported." }),
                );
            }
            let held = st
                .fixtures
                .get(&repo)
                .and_then(|f| f.alerts.as_ref())
                .cloned()
                .unwrap_or_default();
            let size: usize = common::query_param(&path, "per_page")
                .and_then(|v| v.parse().ok())
                .unwrap_or(100);
            let after: usize = common::query_param(&path, "after")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let end = (after + size).min(held.len());
            let data: Vec<Value> = held[after..end].to_vec();
            let next = after + data.len();
            let mut resp = StubResponse::json(200, json!(data));
            if next < held.len() {
                resp = resp.header(
                    "link",
                    &format!(
                        "<http://stub/repos/{repo}/dependabot/alerts?state=open&per_page={size}&after={next}>; rel=\"next\""
                    ),
                );
            }
            return resp;
        }

        // 3. Hooks listing.
        if let Some(repo) = hooks_repo(&full) {
            return StubResponse::json(
                200,
                json!(
                    st.fixtures
                        .get(&repo)
                        .and_then(|f| f.hooks.as_ref())
                        .cloned()
                        .unwrap_or_default()
                ),
            );
        }
        // 4. Create hook.
        if method == "POST" && path.ends_with("/hooks") {
            return StubResponse::json(201, json!({ "id": 1 }));
        }

        // 5. Labels.
        if let Some((method2, repo, name)) = labels_route(&full) {
            let held = st
                .fixtures
                .get(&repo)
                .and_then(|f| f.labels.as_ref())
                .cloned()
                .unwrap_or_default();
            if method2 == "GET" {
                let target = name.as_deref().unwrap_or("");
                if held.iter().any(|l| l == target) {
                    return StubResponse::json(200, json!({ "name": target }));
                }
                return StubResponse::json(404, json!({ "message": "Not Found" }));
            }
            let label_name: Option<String> = json
                .as_ref()
                .and_then(|v| v.get("name"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if held.iter().any(|l| label_name.as_deref() == Some(l.as_str())) {
                return StubResponse::json(422, json!({ "message": "already_exists" }));
            }
            return StubResponse::json(201, json!({ "name": label_name }));
        }

        // 6. Repo metadata (routed only when `private` is set).
        if let Some(repo) = meta_repo(&full) {
            if let Some(f) = st.fixtures.get(&repo) {
                if f.private.is_some() {
                    return StubResponse::json(
                        200,
                        json!({
                            "name": repo.split('/').nth(1),
                            "full_name": repo,
                            "private": f.private,
                            "security_and_analysis": {},
                        }),
                    );
                }
            }
        }

        // 7. Repo root listing (bare `/repos/{repo}/contents/`).
        if let Some(repo) = root_repo(&full) {
            if let Some(f) = st.fixtures.get(&repo) {
                if f.root.is_some() {
                    let root = f
                        .root
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|n| json!({ "name": n, "type": "file" }))
                        .collect::<Vec<_>>();
                    return StubResponse::json(200, json!(root));
                }
            }
        }

        // 7b. Recursive git tree (nested-manifest probe).
        if let Some(repo) = tree_repo(&full) {
            if let Some(paths) = st.fixtures.get(&repo).and_then(|f| f.tree.as_ref()) {
                let entries: Vec<Value> = paths.iter().map(|p| json!({ "path": p })).collect();
                return StubResponse::json(200, json!({ "tree": entries, "truncated": false }));
            }
        }

        // 8. Content: (GET|PUT|DELETE) /repos/{repo}/contents/{path}
        if let Some((method3, repo, fpath)) = content_route(&full) {
            let files = st
                .fixtures
                .get(&repo)
                .and_then(|f| f.files.as_ref())
                .cloned()
                .unwrap_or_default();
            if method3 == "GET" {
                match files.get(&fpath) {
                    Some(held) => {
                        return StubResponse::json(
                            200,
                            json!({
                                "sha": format!("sha-of-{fpath}"),
                                "encoding": "base64",
                                "content": b64(held.as_str().unwrap_or("")),
                            }),
                        );
                    }
                    None => {
                        return StubResponse::json(404, json!({ "message": "Not Found" }));
                    }
                }
            }
            if method3 == "DELETE" {
                if files.contains_key(&fpath) {
                    return StubResponse::text(204, "");
                }
                return StubResponse::json(404, json!({}));
            }
            // PUT (create or update).
            return StubResponse::json(200, json!({ "content": { "sha": "new-sha" } }));
        }

        // 9. Actions policies: GET list / POST create.
        if let Some((method4, repo)) = policies_route(&full) {
            let held = st
                .fixtures
                .get(&repo)
                .and_then(|f| f.policies.as_ref())
                .cloned()
                .unwrap_or_default();
            if method4 == "GET" {
                return StubResponse::json(200, json!({ "total_count": held.len(), "policies": held }));
            }
            if method4 == "POST" {
                return StubResponse::json(201, json!({ "id": 1 }));
            }
        }

        // 10. Unrouted.
        StubResponse::json(404, json!({ "message": format!("unrouted {method} {path}") }))
    })
}

/// Extract (method, repo) from `/repos/{repo}/actions/policies`.
fn policies_route(full: &str) -> Option<(&str, String)> {
    let (method, path) = full.split_once(' ')?;
    let rest = path.strip_prefix("/repos/")?;
    let (repo, tail) = rest.split_once("/actions/policies")?;
    if tail.is_empty() {
        Some((method, repo.to_string()))
    } else {
        None
    }
}

/// Extract `owner/repo` from `GET /repos/{repo}/dependabot/alerts?...`.
fn alert_repo(full: &str) -> Option<String> {
    let (_, path) = full.split_once(' ')?;
    let (_, rest) = path.split_once("/repos/")?;
    let (repo, _) = rest.split_once("/dependabot/alerts")?;
    Some(repo.trim_end_matches('/').to_string())
}

/// Extract repo from `GET /repos/{repo}/hooks`.
fn hooks_repo(full: &str) -> Option<String> {
    let (_, path) = full.split_once(' ')?;
    let (_, rest) = path.split_once("/repos/")?;
    let (repo, _) = rest.split_once("/hooks")?;
    Some(repo.trim_end_matches('/').to_string())
}

/// Extract (method, repo, label-name?) from a labels route.
fn labels_route(full: &str) -> Option<(&str, String, Option<String>)> {
    let (method, path) = full.split_once(' ')?;
    let (_, rest) = path.split_once("/repos/")?;
    let (_owner, rest) = rest.split_once('/')?; // "repo/labels" or "repo/labels/name"
    let (repo, rest) = rest.split_once('/')?; // repo, "labels" or "labels/name"
    let tail = rest.strip_prefix("labels")?; // "" or "/name"
    let name = tail.strip_prefix('/').map(|s| s.to_string());
    Some((method, format!("{_owner}/{repo}"), name))
}

/// Extract repo from `GET /repos/{repo}` (metadata): exactly `owner/repo`, nothing after.
fn meta_repo(full: &str) -> Option<String> {
    let (_, path) = full.split_once(' ')?;
    let rest = path.strip_prefix("/repos/")?;
    if rest.starts_with("contents/") {
        return None;
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.len() == 2 {
        Some(rest.to_string())
    } else {
        None
    }
}

/// Extract repo from `GET /repos/{repo}/contents/` (bare root listing).
fn root_repo(full: &str) -> Option<String> {
    let (_, path) = full.split_once(' ')?;
    let (_, rest) = path.split_once("/repos/")?;
    let (_owner, rest) = rest.split_once('/')?;
    let (repo, rest) = rest.split_once('/')?;
    if rest == "contents/" {
        Some(format!("{_owner}/{repo}"))
    } else {
        None
    }
}

/// Extract repo from `GET /repos/{repo}/git/trees/HEAD?recursive=1`.
fn tree_repo(full: &str) -> Option<String> {
    let (_, path) = full.split_once(' ')?;
    let (_, rest) = path.split_once("/repos/")?;
    let (repo, tail) = rest.split_once("/git/trees/")?;
    if tail.starts_with("HEAD") {
        Some(repo.to_string())
    } else {
        None
    }
}

/// Extract (method, repo, file-path) from a contents route.
fn content_route(full: &str) -> Option<(&str, String, String)> {
    let (method, path) = full.split_once(' ')?;
    let (_, rest) = path.split_once("/repos/")?;
    let (_owner, rest) = rest.split_once('/')?; // "repo/contents/X"
    let (repo, rest) = rest.split_once('/')?; // repo, "contents/X"
    let fpath = rest.strip_prefix("contents/")?;
    Some((method, format!("{_owner}/{repo}"), fpath.to_string()))
}

type Call = (String, String, Option<String>, Option<Value>);

fn hook_posts(calls: &[Call]) -> Vec<&Call> {
    calls
        .iter()
        .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/hooks"))
        .collect()
}

fn content_puts(calls: &[Call]) -> Vec<&Call> {
    calls
        .iter()
        .filter(|(m, p, _, _)| m == "PUT" && p.contains("/contents/"))
        .collect()
}

fn of<'a>(calls: &'a [Call], method: &str, path: &str) -> Vec<&'a Call> {
    calls.iter().filter(|(m, p, _, _)| m == method && p == path).collect()
}

fn call_token(call: &Call) -> Option<&str> {
    call.2.as_deref()
}

fn call_json(call: &Call) -> Option<&Value> {
    call.3.as_ref()
}

impl HttpStub {
    fn requests_calls(&self) -> Vec<Call> {
        self.requests()
            .iter()
            .map(|r| {
                let token = r
                    .header("authorization")
                    .and_then(|v| v.strip_prefix("token ").map(|s| s.to_string()));
                let json = serde_json::from_str(&r.body).ok();
                (r.method.clone(), r.path.clone(), token, json)
            })
            .collect()
    }
}

// ======================================================================
// merge-token.test.ts -> merge_pr (token choice)
// ======================================================================

#[laravel::test]
async fn merge_pr_uses_pat_first_so_push_fires_deploy(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!({ "sha": "merged" })));
    let api = api_pointing_at(&stub, None);
    let deps = MergeDeps {
        fetch_gh_token: Box::new(|| "pat-token".to_string()),
    };
    let res = merge_pr(&deps, &api, "app-token", "o/r", 7, "abc").await;
    assert_eq!(res.status, 200);
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(call_token(&calls[0]).unwrap(), "pat-token");
}

#[laravel::test]
async fn merge_pr_falls_back_to_app_token_when_pat_unauthorised(_app: laravel::Application) {
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    let stub = HttpStub::start(move |_req| {
        let mut n = c.lock().unwrap();
        *n += 1;
        let status = if *n == 1 { 403 } else { 200 };
        StubResponse::json(status, json!({ "sha": "merged" }))
    });
    let api = api_pointing_at(&stub, None);
    let deps = MergeDeps {
        fetch_gh_token: Box::new(|| "weak-pat".to_string()),
    };
    let res = merge_pr(&deps, &api, "app-token", "o/r", 7, "abc").await;
    assert_eq!(res.status, 200);
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(call_token(&calls[0]).unwrap(), "weak-pat");
    assert_eq!(call_token(&calls[1]).unwrap(), "app-token");
}

#[laravel::test]
async fn merge_pr_treats_401_like_403(_app: laravel::Application) {
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    let stub = HttpStub::start(move |_req| {
        let mut n = c.lock().unwrap();
        *n += 1;
        let status = if *n == 1 { 401 } else { 200 };
        StubResponse::json(status, json!({ "sha": "merged" }))
    });
    let api = api_pointing_at(&stub, None);
    let deps = MergeDeps {
        fetch_gh_token: Box::new(|| "expired-pat".to_string()),
    };
    let res = merge_pr(&deps, &api, "app-token", "o/r", 7, "abc").await;
    assert_eq!(res.status, 200);
    let calls = stub.requests_calls();
    assert_eq!(call_token(&calls[0]).unwrap(), "expired-pat");
    assert_eq!(call_token(&calls[1]).unwrap(), "app-token");
}

#[laravel::test]
async fn merge_pr_does_not_retry_pat_when_app_also_403(_app: laravel::Application) {
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    let stub = HttpStub::start(move |_req| {
        let mut n = c.lock().unwrap();
        *n += 1;
        StubResponse::json(403, json!({}))
    });
    let api = api_pointing_at(&stub, None);
    let deps = MergeDeps {
        fetch_gh_token: Box::new(|| "weak-pat".to_string()),
    };
    let res = merge_pr(&deps, &api, "app-token", "o/r", 7, "abc").await;
    assert_eq!(res.status, 403);
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(call_token(&calls[0]).unwrap(), "weak-pat");
    assert_eq!(call_token(&calls[1]).unwrap(), "app-token");
}

#[laravel::test]
async fn merge_pr_definitive_answer_from_pat_without_app(_app: laravel::Application) {
    for status in [405u16, 409u16] {
        let stub = HttpStub::start(move |_req| StubResponse::json(status, json!({})));
        let api = api_pointing_at(&stub, None);
        let deps = MergeDeps {
            fetch_gh_token: Box::new(|| "pat".to_string()),
        };
        let res = merge_pr(&deps, &api, "app-token", "o/r", 7, "abc").await;
        assert_eq!(res.status, status);
        let calls = stub.requests_calls();
        assert_eq!(calls.len(), 1);
    }
}

#[laravel::test]
async fn merge_pr_uses_app_token_when_no_pat(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!({ "sha": "merged" })));
    let api = api_pointing_at(&stub, None);
    let deps = MergeDeps {
        fetch_gh_token: Box::new(|| "".to_string()),
    };
    let res = merge_pr(&deps, &api, "app-token", "o/r", 7, "abc").await;
    assert_eq!(res.status, 200);
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(call_token(&calls[0]).unwrap(), "app-token");
}

#[laravel::test]
async fn merge_pr_sends_head_sha_as_pre_merge_condition(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!({ "sha": "merged" })));
    let api = api_pointing_at(&stub, None);
    let deps = MergeDeps {
        fetch_gh_token: Box::new(|| "pat".to_string()),
    };
    merge_pr(&deps, &api, "app-token", "o/r", 7, "deadbeef").await;
    let calls = stub.requests_calls();
    let body = call_json(&calls[0]).unwrap();
    assert_eq!(body.get("merge_method").and_then(|v| v.as_str()), Some("merge"));
    assert_eq!(body.get("sha").and_then(|v| v.as_str()), Some("deadbeef"));
}

// ======================================================================
// merge-404-gone.test.ts -> step_merge (404 = gone)
// ======================================================================

const M404_REPO: &str = "asepharyana/discord-forum-bridge";
const M404_PR: i64 = 1;
const M404_HEAD: &str = "fcb6eeae66214d5ff21b1c459338c16e3893fb42";

fn m404_stub(merge_status: u16, message: &str) -> HttpStub {
    let message = message.to_string();
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    HttpStub::start(move |req| {
        let mut n = c.lock().unwrap();
        let _first = n.clone();
        *n += 1;
        let (method, path) = (req.method.clone(), req.path.clone());
        if method == "GET" && path == format!("/repos/{M404_REPO}/pulls/{M404_PR}") {
            // mergeable_gate re-read: mergeable: true so the merge is attempted.
            return StubResponse::json(
                200,
                json!({
                    "state": "open",
                    "head": { "sha": M404_HEAD },
                    "mergeable": true,
                    "mergeable_state": "clean",
                }),
            );
        }
        if method == "POST" && path == format!("/repos/{M404_REPO}/pulls/{M404_PR}/reviews") {
            return StubResponse::json(200, json!({}));
        }
        if method == "PUT" && path == format!("/repos/{M404_REPO}/pulls/{M404_PR}/merge") {
            return StubResponse::json(merge_status, json!({ "message": &message }));
        }
        StubResponse::json(404, json!({ "message": format!("unrouted {method} {path}") }))
    })
}

fn m404_ctx(fix_state: Map<String, Value>) -> Ctx {
    Ctx {
        token: "tok".into(),
        repo: M404_REPO.into(),
        pr_num: M404_PR,
        title: "bump".into(),
        head_sha: M404_HEAD.into(),
        head_ref: "HEAD".into(),
        base_ref: "main".into(),
        author: "dependabot[bot]".into(),
        is_fork_pr: false,
        mergeable: Some(true),
        created_at: None,
        fix_state,
        closed: false,
        no_code_review: false,
        score: Value::Null,
        out: PrResult::default(),
        ci_cache: None,
        ci_passed_cache: None,
        review_cache: None,
    }
}

fn m404_deps(dir: &str, stub: &HttpStub) -> WorkerDeps {
    let _guard = with_env("GH_TOKEN", "pat");
    let _ = _guard;
    let api = api_pointing_at(stub, Some("pat"));
    deps_with(Arc::new(api), dir)
}

#[laravel::test]
async fn step_merge_404_untracks_pr_instead_of_counting_attempt(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _guard = hermetic_notify_env();
    let dir = tmp_dir("m404-untrack");
    let fix_state: Map<String, Value> = Map::new();
    let mut c = m404_ctx(fix_state);
    let stub = m404_stub(404, "Not Found");
    let api = api_pointing_at(&stub, Some("pat"));
    let deps = deps_with(Arc::new(api), &dir);

    assert!(!step_merge(&deps, &mut c).await);

    let entry = c
        .fix_state
        .get(M404_REPO)
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("1"));
    let skip_reason = entry
        .and_then(|e| e.get("skip_reason").and_then(|v| v.as_str()))
        .unwrap_or("");
    assert!(skip_reason.contains("gone"), "skip_reason={skip_reason:?}");
    assert!(skip_reason.contains("404"), "skip_reason={skip_reason:?}");
    assert!(
        entry.and_then(|e| e.get("attempts")).is_none(),
        "attempts should be absent"
    );
    assert!(
        entry.and_then(|e| e.get("attempt_sha")).is_none(),
        "attempt_sha should be absent"
    );
    // persisted immediately
    let saved = fs::read_to_string(format!("{dir}/fix-state.json")).unwrap_or_default();
    assert!(!saved.is_empty(), "fix state should be persisted");
}

#[laravel::test]
async fn step_merge_404_never_says_retrying_next_tick(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _guard = hermetic_notify_env();
    let dir = tmp_dir("m404-notretry");
    let fix_state: Map<String, Value> = Map::new();
    let mut c = m404_ctx(fix_state);
    let stub = m404_stub(404, "Not Found");
    let api = api_pointing_at(&stub, Some("pat"));
    let deps = deps_with(Arc::new(api), &dir);

    let _ = step_merge(&deps, &mut c).await;
    let entry = c
        .fix_state
        .get(M404_REPO)
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("1"));
    assert!(entry.and_then(|e| e.get("attempts")).is_none());
}

#[laravel::test]
async fn step_merge_422_refusal_still_counts_and_retries(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _guard = hermetic_notify_env();
    let dir = tmp_dir("m404-422");
    let fix_state: Map<String, Value> = Map::new();
    let mut c = m404_ctx(fix_state);
    let stub = m404_stub(422, "Validation Failed");
    let api = api_pointing_at(&stub, Some("pat"));
    let deps = deps_with(Arc::new(api), &dir);

    assert!(!step_merge(&deps, &mut c).await);

    let entry = c
        .fix_state
        .get(M404_REPO)
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("1"));
    assert_eq!(entry.and_then(|e| e.get("attempts").and_then(|v| v.as_i64())), Some(1));
    assert!(entry.and_then(|e| e.get("skip_reason")).is_none());
}

#[laravel::test]
async fn step_merge_500_outage_stays_transient_no_tally(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _guard = hermetic_notify_env();
    let dir = tmp_dir("m404-500");
    let fix_state: Map<String, Value> = Map::new();
    let mut c = m404_ctx(fix_state);
    let stub = m404_stub(500, "boom");
    let api = api_pointing_at(&stub, Some("pat"));
    let deps = deps_with(Arc::new(api), &dir);

    assert!(!step_merge(&deps, &mut c).await);
    assert!(c.fix_state.get(M404_REPO).is_none());
}

// ======================================================================
// fork-pagination.test.ts -> list_fork_repos / sync_open_pr
// ======================================================================

const NEXT_LINK: &str = "<https://api.github.com/resource?page=2>; rel=\"next\"";

fn page_of(path: &str) -> usize {
    common::query_param(path, "page")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

#[laravel::test]
async fn list_fork_repos_finds_fork_on_second_installation(_app: laravel::Application) {
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    let stub = HttpStub::start(move |req| {
        let (method, path) = (req.method.clone(), req.path.clone());
        if method == "POST" && path.starts_with("/app/installations/") && path.ends_with("/access_tokens") {
            let id = path
                .trim_start_matches("/app/installations/")
                .trim_end_matches("/access_tokens");
            return StubResponse::json(201, json!({ "token": format!("token-{id}") }));
        }
        if method == "GET" && path.starts_with("/app/installations") {
            let p = page_of(&path);
            let mut resp = StubResponse::json(200, json!([{ "id": p, "account": { "login": "MythEclipse" } }]));
            if p == 1 {
                resp = resp.header("link", NEXT_LINK);
            }
            return resp;
        }
        if method == "GET" && path.starts_with("/installation/repositories") {
            let token = req.header("authorization").and_then(|v| v.strip_prefix("token "));
            if token == Some("token-1") {
                return StubResponse::json(200, json!({ "total_count": 0, "repositories": [] }));
            }
            let p = page_of(&path);
            let repos: Vec<Value> = if p == 1 {
                (0..100)
                    .map(|i| json!({ "full_name": format!("MythEclipse/plain-{i}"), "fork": false }))
                    .collect()
            } else {
                vec![json!({ "full_name": "MythEclipse/last-fork", "fork": true })]
            };
            let mut resp = StubResponse::json(200, json!({ "total_count": 101, "repositories": repos }));
            if p == 1 {
                resp = resp.header("link", NEXT_LINK);
            }
            return resp;
        }
        if method == "GET" && path.starts_with("/repos/") {
            return StubResponse::json(
                200,
                json!({ "default_branch": "main", "parent": { "full_name": "up/source" } }),
            );
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, None);
    let forks = list_fork_repos(&api).await;
    let names: Vec<String> = forks.iter().map(|f| f.fork.clone()).collect();
    assert_eq!(names, vec!["MythEclipse/last-fork"]);
    let calls: Vec<String> = stub.requests().iter().map(|r| r.path.clone()).collect();
    assert!(
        calls
            .iter()
            .any(|p| p == "/installation/repositories?per_page=100&page=2"),
        "calls={calls:?}"
    );
}

#[laravel::test]
async fn list_fork_repos_follows_next_link_on_short_pages(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let (method, path) = (req.method.clone(), req.path.clone());
        if method == "POST" && path.starts_with("/app/installations/") && path.ends_with("/access_tokens") {
            return StubResponse::json(201, json!({ "token": "token" }));
        }
        if method == "GET" && path.starts_with("/app/installations") {
            return StubResponse::json(200, json!([{ "id": 1, "account": { "login": "MythEclipse" } }]));
        }
        if method == "GET" && path.starts_with("/installation/repositories") {
            let p = page_of(&path);
            let mut resp = StubResponse::json(
                200,
                json!({ "repositories": [{ "full_name": format!("MythEclipse/f{p}"), "fork": true }] }),
            );
            if p == 1 {
                resp = resp.header("link", NEXT_LINK);
            }
            return resp;
        }
        if method == "GET" && path.starts_with("/repos/") {
            return StubResponse::json(200, json!({ "parent": { "full_name": "up/x" } }));
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, None);
    let forks = list_fork_repos(&api).await;
    let names: Vec<String> = forks.iter().map(|f| f.fork.clone()).collect();
    assert_eq!(names, vec!["MythEclipse/f1", "MythEclipse/f2"]);
}

#[laravel::test]
async fn sync_open_pr_finds_matching_sync_pr_after_unrelated(_app: laravel::Application) {
    let unrelated = json!({ "number": 1, "head": { "ref": "feature" }, "base": { "ref": "main" } });
    let stub = HttpStub::start(move |req| {
        let path = req.path.clone();
        if path.starts_with("/app/installations") {
            return StubResponse::json(200, json!([{ "id": 1, "account": { "login": "MythEclipse" } }]));
        }
        if path.starts_with("/installation/repositories") {
            return StubResponse::json(200, json!({ "repositories": [{ "full_name": "o/f", "fork": true }] }));
        }
        if path.starts_with("/repos/o/f/pulls") {
            let p = page_of(&path);
            let data: Vec<Value> = if p == 1 {
                (0..50).map(|_| unrelated.clone()).collect()
            } else {
                vec![json!({
                    "number": 51,
                    "head": { "ref": "upstream-sync-2026" },
                    "base": { "ref": "main" },
                })]
            };
            return StubResponse::json(200, json!(data));
        }
        if path.starts_with("/repos/o/f") {
            return StubResponse::json(
                200,
                json!({ "default_branch": "main", "parent": { "full_name": "up/x" } }),
            );
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, None);
    let n = sync_open_pr(&api, "token", "o/f", "main").await;
    assert_eq!(n, Ok(51));
}

#[laravel::test]
async fn sync_open_pr_short_page_next_link_continues_wrong_base_ignored(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let path = req.path.clone();
        if path.starts_with("/app/installations") {
            return StubResponse::json(200, json!([{ "id": 1, "account": { "login": "MythEclipse" } }]));
        }
        if path.starts_with("/installation/repositories") {
            return StubResponse::json(200, json!({ "repositories": [{ "full_name": "o/f", "fork": true }] }));
        }
        if path.starts_with("/repos/o/f/pulls") {
            let p = page_of(&path);
            let data = vec![json!({
                "number": p,
                "head": { "ref": "upstream-sync-2026" },
                "base": { "ref": if p == 1 { "release" } else { "main" } },
            })];
            let mut resp = StubResponse::json(200, json!(data));
            if p == 1 {
                resp = resp.header("link", NEXT_LINK);
            }
            return resp;
        }
        if path.starts_with("/repos/o/f") {
            return StubResponse::json(
                200,
                json!({ "default_branch": "main", "parent": { "full_name": "up/x" } }),
            );
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, None);
    let n = sync_open_pr(&api, "token", "o/f", "main").await;
    assert_eq!(n, Ok(2));
}

#[laravel::test]
async fn sync_open_pr_unreadable_second_page_cannot_authorize_duplicate(_app: laravel::Application) {
    let unrelated = json!({ "number": 1, "head": { "ref": "feature" }, "base": { "ref": "main" } });
    let stub = HttpStub::start(move |req| {
        let path = req.path.clone();
        if path.starts_with("/app/installations") {
            return StubResponse::json(200, json!([{ "id": 1, "account": { "login": "MythEclipse" } }]));
        }
        if path.starts_with("/installation/repositories") {
            return StubResponse::json(200, json!({ "repositories": [{ "full_name": "o/f", "fork": true }] }));
        }
        if path.starts_with("/repos/o/f/pulls") {
            let p = page_of(&path);
            if p == 1 {
                return StubResponse::json(200, json!((0..50).map(|_| unrelated.clone()).collect::<Vec<Value>>()));
            }
            return StubResponse::json(503, json!({}));
        }
        if path.starts_with("/repos/o/f") {
            return StubResponse::json(
                200,
                json!({ "default_branch": "main", "parent": { "full_name": "up/x" } }),
            );
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, None);
    let res = sync_open_pr(&api, "token", "o/f", "main").await;
    assert!(res.is_err(), "expected Err, got {res:?}");
    let err = res.unwrap_err();
    assert!(err.contains("Cannot confirm"), "err={err}");
}

// ======================================================================
// sync-verification.test.ts -> verify_pending_syncs (portable subset)
// ======================================================================

fn sv_state(pushed_at: f64) -> SyncState {
    let mut state: SyncState = Map::new();
    sync_entry(&mut state, "f/x").insert("last_merged_upstream_sha".to_string(), Value::from("upstream"));
    sync_entry(&mut state, "f/x").insert(
        "pending_verify".to_string(),
        json!({
            "sha": "a".repeat(40),
            "pre_merge_sha": "before",
            "branch": "main",
            "pushed_at": pushed_at,
        }),
    );
    state
}

fn sv_token_map() -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("f/x".to_string(), "token".to_string());
    m
}

fn sv_stub_with_tip(tip: &str) -> HttpStub {
    let tip = tip.to_string();
    HttpStub::start(move |req| {
        if req.path == "/repos/f/x/commits/main" {
            return StubResponse::json(200, json!({ "sha": tip }));
        }
        if req.path.contains("/commits/") && req.path.contains("/check-runs") {
            return StubResponse::json(200, json!({ "check_runs": [], "total_count": 0 }));
        }
        StubResponse::json(200, json!({}))
    })
}

fn sv_stub_check_runs(status: u16, data: Value) -> HttpStub {
    HttpStub::start(move |req| {
        if req.path.contains("/commits/") && req.path.contains("/check-runs") {
            return StubResponse::json(status, data.clone());
        }
        if req.path == "/repos/f/x/commits/main" {
            return StubResponse::json(200, json!({ "sha": "a".repeat(40) }));
        }
        StubResponse::json(200, json!({}))
    })
}

#[laravel::test]
async fn sv_human_tip_stops_watch_without_ci_or_rollback(_app: laravel::Application) {
    let stub = sv_stub_with_tip("human");
    let api = api_pointing_at(&stub, None);
    let dir = tmp_dir("sv-human");
    let deps = deps_with(Arc::new(api), &dir);
    let now = deps.now_secs();
    let mut state = sv_state(now);
    let lines = verify_pending_syncs(&deps, true, &HashMap::new(), &mut state, &sv_token_map(), false).await;
    assert!(lines.iter().all(|l| !l.contains("rollback")), "lines={lines:?}");
    let pv = pending_verify(state.get("f/x").and_then(|v| v.as_object()).unwrap());
    assert!(pv.is_none());
    let calls: Vec<String> = stub.requests().iter().map(|r| r.path.clone()).collect();
    assert_eq!(calls, vec!["/repos/f/x/commits/main"]);
}

#[laravel::test]
async fn sv_unreadable_tip_never_allows_rollback(_app: laravel::Application) {
    for status in [503u16, 200u16] {
        let data = if status == 200 { json!({}) } else { json!({}) };
        let stub = HttpStub::start(move |req| {
            if req.path == "/repos/f/x/commits/main" {
                return StubResponse::json(status, data.clone());
            }
            StubResponse::json(200, json!({}))
        });
        let api = api_pointing_at(&stub, None);
        let dir = tmp_dir("sv-tip");
        let deps = deps_with(Arc::new(api), &dir);
        let now = deps.now_secs();
        let mut state = sv_state(now);
        let _lines = verify_pending_syncs(&deps, true, &HashMap::new(), &mut state, &sv_token_map(), false).await;
        let pv = pending_verify(state.get("f/x").and_then(|v| v.as_object()).unwrap());
        assert!(pv.map(|p| !p.sha.is_empty()).unwrap_or(false));
        let _ = dir;
    }
}

#[laravel::test]
async fn sv_unreadable_ci_keeps_watch_beyond_grace(_app: laravel::Application) {
    for data in [json!({}), json!(null)] {
        let stub = sv_stub_check_runs(200, data);
        let api = api_pointing_at(&stub, None);
        let dir = tmp_dir("sv-ci");
        let deps = deps_with(Arc::new(api), &dir);
        let now = deps.now_secs();
        let mut state = sv_state(now);
        let lines = verify_pending_syncs(&deps, true, &HashMap::new(), &mut state, &sv_token_map(), false).await;
        let pv = pending_verify(state.get("f/x").and_then(|v| v.as_object()).unwrap());
        assert!(pv.map(|p| !p.sha.is_empty()).unwrap_or(false));
        assert!(!lines.iter().any(|l| l.contains("verified green")), "lines={lines:?}");
        let _ = dir;
    }
}

#[laravel::test]
async fn sv_green_ci_verifies_and_clears_watch(_app: laravel::Application) {
    let stub = sv_stub_check_runs(
        200,
        json!({ "check_runs": [{ "name": "build", "status": "completed", "conclusion": "success" }] }),
    );
    let api = api_pointing_at(&stub, None);
    let dir = tmp_dir("sv-green");
    let deps = deps_with(Arc::new(api), &dir);
    let now = deps.now_secs();
    let mut state = sv_state(now);
    let lines = verify_pending_syncs(&deps, true, &HashMap::new(), &mut state, &sv_token_map(), false).await;
    let pv = pending_verify(state.get("f/x").and_then(|v| v.as_object()).unwrap());
    assert!(pv.is_none());
    assert!(lines.iter().any(|l| l.contains("verified green")), "lines={lines:?}");
}

#[laravel::test]
async fn sv_incomplete_second_page_preserves_watch(_app: laravel::Application) {
    // single 503 on check-runs -> "could not read complete CI list", watch continues, no save.
    let stub = sv_stub_check_runs(503, json!({}));
    let api = api_pointing_at(&stub, None);
    let dir = tmp_dir("sv-incomplete");
    let deps = deps_with(Arc::new(api), &dir);
    let now = deps.now_secs();
    let mut state = sv_state(now);
    let _lines = verify_pending_syncs(&deps, true, &HashMap::new(), &mut state, &sv_token_map(), false).await;
    let pv = pending_verify(state.get("f/x").and_then(|v| v.as_object()).unwrap());
    assert!(pv.map(|p| !p.sha.is_empty()).unwrap_or(false));
}

#[laravel::test]
async fn sv_sweep_keeps_retained_watch(_app: laravel::Application) {
    // sweep_forks with a pending_verify fork: "waiting for CI verification", no git, no api calls.
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!({})));
    let api = api_pointing_at(&stub, None);
    let dir = tmp_dir("sv-sweep");
    let deps = deps_with(Arc::new(api), &dir);
    let now = deps.now_secs();
    let mut state = sv_state(now);
    let mut lines: Vec<String> = Vec::new();
    let ordered = vec![ForkRepo {
        token: "token".into(),
        fork: "f/x".into(),
        parent: "up/x".into(),
        default_branch: "main".into(),
    }];
    let budget = sweep_forks(
        &deps,
        &ordered,
        &mut state,
        &mut lines,
        SweepOptions {
            only: None,
            dry: false,
            enabled: true,
            now,
            budget: 1,
            repo_overrides: &HashMap::new(),
        },
    )
    .await;
    assert_eq!(budget, Ok(1));
    assert!(
        lines.iter().any(|l| l.contains("waiting for CI verification")),
        "lines={lines:?}"
    );
    assert!(stub.requests().is_empty());
    assert!(pending_verify(state.get("f/x").and_then(|v| v.as_object()).unwrap()).is_some());
}

// ======================================================================
// sync.test.ts — portable pure-function groups
// ======================================================================

// --- group 1: upstreamStatus ---

#[laravel::test]
async fn sync_upstream_status_parses_compare_single_call(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!({
                "ahead_by": 4, "behind_by": 26,
                "commits": [ { "sha": "aaa" }, { "sha": "bbb" }, { "sha": "ccc" }, { "sha": "4eafc064" } ],
            }),
        )
    });
    let api = api_pointing_at(&stub, None);
    let info = upstream_status(
        &api,
        "tok",
        "asepharyana/shiro-neko",
        "zakirkun/shiro-neko",
        "main",
        "main",
        app::worker::sync::types::UpstreamStatusOpts { fetch_gh_token: None },
    )
    .await;
    assert_eq!(info, Some((4, 26, "4eafc064".to_string())));
    let calls: Vec<String> = stub.requests().iter().map(|r| r.path.clone()).collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0], "/repos/asepharyana/shiro-neko/compare/main...zakirkun:main");
}

#[laravel::test]
async fn sync_upstream_status_falls_back_to_parent_commit(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if req.path.contains("/compare/") {
            return StubResponse::json(200, json!({ "ahead_by": 2, "behind_by": 0, "commits": [] }));
        }
        StubResponse::json(200, json!({ "sha": "tip-from-commits" }))
    });
    let api = api_pointing_at(&stub, None);
    let info = upstream_status(
        &api,
        "tok",
        "f/x",
        "up/x",
        "main",
        "main",
        app::worker::sync::types::UpstreamStatusOpts { fetch_gh_token: None },
    )
    .await;
    assert_eq!(info, Some((2, 0, "tip-from-commits".to_string())));
    let calls: Vec<String> = stub.requests().iter().map(|r| r.path.clone()).collect();
    assert_eq!(calls[1], "/repos/up/x/commits/main");
}

#[laravel::test]
async fn sync_upstream_status_unavailable_compare_is_null(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(404, json!({ "message": "Not Found" })));
    let api = api_pointing_at(&stub, None);
    assert!(
        upstream_status(
            &api,
            "tok",
            "f",
            "p",
            "main",
            "main",
            app::worker::sync::types::UpstreamStatusOpts { fetch_gh_token: None },
        )
        .await
        .is_none()
    );
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 1);
}

#[laravel::test]
async fn sync_upstream_status_retries_compare_with_pat(_app: laravel::Application) {
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    let stub = HttpStub::start(move |_req| {
        let mut n = c.lock().unwrap();
        *n += 1;
        let status = if *n == 1 { 404 } else { 200 };
        let body = if *n == 1 {
            json!({})
        } else {
            json!({ "ahead_by": 1, "behind_by": 0, "commits": [{ "sha": "z" }] })
        };
        StubResponse::json(status, body)
    });
    let api = api_pointing_at(&stub, None);
    let info = upstream_status(
        &api,
        "tok",
        "f",
        "p",
        "main",
        "main",
        app::worker::sync::types::UpstreamStatusOpts {
            fetch_gh_token: Some(Arc::new(|| "pat".to_string())),
        },
    )
    .await;
    assert_eq!(info, Some((1, 0, "z".to_string())));
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 2);
}

#[laravel::test]
async fn sync_upstream_status_second_failure_after_pat_retry_is_null(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(404, json!({})));
    let api = api_pointing_at(&stub, None);
    assert!(
        upstream_status(
            &api,
            "tok",
            "f",
            "p",
            "main",
            "main",
            app::worker::sync::types::UpstreamStatusOpts {
                fetch_gh_token: Some(Arc::new(|| "pat".to_string())),
            },
        )
        .await
        .is_none()
    );
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 2);
}

// --- group 6: conflict-marker guard (pure functions over fake git) ---

#[test]
fn sync_finish_merge_refuses_to_commit_marked_file() {
    let mut git = FakeGit::new();
    Arc::get_mut(&mut git).unwrap().markers = vec!["src/App.tsx".into()];
    let outcome = with_git_runner(&git, |run| sync_finish_merge(run, "/w"));
    assert!(!outcome.ok);
    assert_eq!(outcome.detail, "conflict markers left in: src/App.tsx");
    let state = git.state.lock().unwrap();
    assert!(state.commits.is_empty());
}

#[test]
fn sync_finish_merge_reports_first_five_unmerged() {
    let files = ["a", "b", "c", "d", "e", "f", "g"];
    let mut git = FakeGit::new();
    Arc::get_mut(&mut git).unwrap().unmerged = files.iter().map(|s| s.to_string()).collect();
    let outcome = with_git_runner(&git, |run| sync_finish_merge(run, "/w"));
    assert_eq!(outcome.detail, "7 file(s) still unmerged: a, b, c, d, e");
}

#[test]
fn sync_finish_merge_nothing_to_commit_is_success() {
    let mut git = FakeGit::new();
    {
        let g = Arc::get_mut(&mut git).unwrap();
        g.unmerged = Vec::new();
        g.markers = Vec::new();
        g.commit_result = Some(GitResult {
            code: 1,
            stdout: "nothing to commit, working tree clean".to_string(),
            stderr: String::new(),
        });
    }
    let outcome = with_git_runner(&git, |run| sync_finish_merge(run, "/w"));
    assert!(outcome.ok);
    assert_eq!(outcome.detail, "");
}

#[test]
fn sync_unmerged_files_filters_blank_lines() {
    let mut git = FakeGit::new();
    Arc::get_mut(&mut git).unwrap().unmerged = vec!["src/a.ts".into(), "".into(), "  ".into(), "src/b.ts".into()];
    let result = with_git_runner(&git, |run| sync_unmerged_files(run, "/w"));
    assert_eq!(result, vec!["src/a.ts", "src/b.ts"]);
}

#[test]
fn sync_has_conflict_markers_three_way_branch() {
    // exit 0 with output -> markers found.
    let mut git = FakeGit::new();
    Arc::get_mut(&mut git).unwrap().markers = vec!["a.ts".into()];
    assert_eq!(
        with_git_runner(&git, |run| sync_has_conflict_markers(run, "/w")),
        vec!["a.ts"]
    );
    // exit 1 is healthy "nothing matched".
    let git = FakeGit::new();
    assert_eq!(
        with_git_runner(&git, |run| sync_has_conflict_markers(run, "/w")),
        Vec::<String>::new()
    );
    // exit 2 (git itself failed) -> [].
    let mut git = FakeGit::new();
    Arc::get_mut(&mut git).unwrap().grep_code = Some(2);
    let git = Arc::new(git);
    assert_eq!(
        with_git_runner(&git, |run| sync_has_conflict_markers(run, "/w")),
        Vec::<String>::new()
    );
}

// --- group 10: listForkRepos (non-paginated, parent resolution) ---
// (paginated variants are NOT portable: Rust list_fork_repos does not paginate repos — see BUG below)

#[laravel::test]
async fn list_fork_repos_returns_only_forks_whose_parent_resolves(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let (method, path) = (req.method.clone(), req.path.clone());
        if method == "POST" && path.starts_with("/app/installations/") && path.ends_with("/access_tokens") {
            return StubResponse::json(201, json!({ "token": "tok" }));
        }
        if method == "GET" && path.starts_with("/app/installations") {
            return StubResponse::json(200, json!([{ "id": 1, "account": { "login": "MythEclipse" } }]));
        }
        if method == "GET" && path.starts_with("/installation/repositories") {
            return StubResponse::json(
                200,
                json!({ "repositories": [
                    { "full_name": "MythEclipse/plain-repo", "fork": false },
                    { "full_name": "MythEclipse/fork-a", "fork": true },
                    { "full_name": "MythEclipse/fork-b", "fork": true },
                ] }),
            );
        }
        if path == "/repos/MythEclipse/fork-a" {
            return StubResponse::json(
                200,
                json!({ "fork": true, "default_branch": "main", "parent": { "full_name": "up/a" } }),
            );
        }
        if path == "/repos/MythEclipse/fork-b" {
            return StubResponse::json(200, json!({ "fork": true, "default_branch": "main" })); // parent stripped
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, None);
    let forks = list_fork_repos(&api).await;
    assert_eq!(forks.len(), 1);
    let f = &forks[0];
    assert_eq!(f.token, "tok");
    assert_eq!(f.fork, "MythEclipse/fork-a");
    assert_eq!(f.parent, "up/a");
    assert_eq!(f.default_branch, "main");
}

// --- group 11: push-error classification ---

#[test]
fn sync_push_classification_gh006_and_required_status_are_protected() {
    assert!(is_protected_push_error(
        "remote: error: GH006: Protected branch update failed for refs/heads/main."
    ));
    assert!(is_protected_push_error(
        r#"remote: error: Required status check "ci" is expected."#
    ));
}

#[test]
fn sync_workflow_push_error_classified_and_not_protected() {
    let err = "! [remote rejected] main -> main (refusing to allow a GitHub App to create or update workflow `.github/workflows/ci.yml` without `workflows` permission)";
    assert!(is_workflow_push_error(err));
    assert!(!is_protected_push_error(err));
}

#[test]
fn sync_plain_rejected_push_is_neither() {
    assert!(!is_protected_push_error(
        "fatal: could not read Username for 'https://github.com'"
    ));
    assert!(!is_workflow_push_error(
        "fatal: could not read Username for 'https://github.com'"
    ));
}

// --- group 12: syncConfig ---

#[test]
fn sync_config_per_repo_override_merges_over_defaults() {
    let mut overrides: HashMap<String, RepoOverride> = HashMap::new();
    overrides.insert(
        "o/fork".into(),
        RepoOverride {
            interval_h: Some(6.0),
            verify_ci: Some(false),
            ..Default::default()
        },
    );
    let cfg = sync_config("o/fork", &overrides, true);
    assert_eq!(cfg.interval_h, 6.0);
    assert_eq!(cfg.verify_ci, false);
    assert_eq!(cfg.resolve_conflicts, true);
}

#[test]
fn sync_config_override_can_pin_branch_pair() {
    let mut overrides: HashMap<String, RepoOverride> = HashMap::new();
    overrides.insert(
        "o/fork".into(),
        RepoOverride {
            branches: Some(Branches {
                local: Some("main".into()),
                upstream: Some("dev".into()),
            }),
            ..Default::default()
        },
    );
    let cfg = sync_config("o/fork", &overrides, true);
    assert_eq!(cfg.branches.as_ref().unwrap().local.as_deref(), Some("main"));
    assert_eq!(cfg.branches.as_ref().unwrap().upstream.as_deref(), Some("dev"));
}

#[test]
fn sync_config_repos_map_not_leaked() {
    let mut overrides: HashMap<String, RepoOverride> = HashMap::new();
    overrides.insert(
        "o/fork".into(),
        RepoOverride {
            interval_h: Some(6.0),
            ..Default::default()
        },
    );
    let cfg = sync_config("o/fork", &overrides, true);
    // The per-repo `repos` map must not leak into a resolved config.
    assert_eq!(cfg.interval_h, 6.0);
    assert_eq!(cfg.verify_ci, true);
    assert_eq!(cfg.resolve_conflicts, true);
    assert_eq!(cfg.enabled, true);
    assert_eq!(cfg.max_per_tick, 2);
    assert_eq!(cfg.ai_fix_after_merge, true);
    assert_eq!(cfg.verify_ci_max_age_h, 6.0);
    assert_eq!(cfg.no_ci_grace_s, 600.0);
    assert!(cfg.branches.is_none());
}

#[test]
fn sync_config_unknown_repo_gets_defaults() {
    let mut overrides: HashMap<String, RepoOverride> = HashMap::new();
    overrides.insert(
        "o/fork".into(),
        RepoOverride {
            interval_h: Some(6.0),
            ..Default::default()
        },
    );
    let cfg = sync_config("o/unknown", &overrides, true);
    assert_eq!(cfg.interval_h, UPSTREAM_SYNC_DEFAULTS.interval_h);
    assert_eq!(cfg.verify_ci, UPSTREAM_SYNC_DEFAULTS.verify_ci);
    assert_eq!(cfg.resolve_conflicts, UPSTREAM_SYNC_DEFAULTS.resolve_conflicts);
    assert_eq!(cfg.enabled, UPSTREAM_SYNC_DEFAULTS.enabled);
}

#[test]
fn sync_upstream_sync_enabled_read_at_call_time() {
    let _env_guard = env_guard();
    let _r1 = with_env("PR_AGENT_UPSTREAM_SYNC", "0");
    assert!(!upstream_sync_enabled());
    drop(_r1);
    let _r2 = with_env("PR_AGENT_UPSTREAM_SYNC", "1");
    assert!(upstream_sync_enabled());
    drop(_r2);
    let _r3 = without_env("PR_AGENT_UPSTREAM_SYNC");
    assert!(upstream_sync_enabled());
    drop(_r3);
}

#[test]
fn sync_skip_repo_overrides_parses_comma_list() {
    let _env_guard = env_guard();
    assert!(skip_repo_overrides().is_empty());
    let _r = with_env("PR_AGENT_SYNC_SKIP_REPOS", "");
    assert!(skip_repo_overrides().is_empty());
    drop(_r);
    let _r = with_env("PR_AGENT_SYNC_SKIP_REPOS", "   ");
    assert!(skip_repo_overrides().is_empty());
    drop(_r);
    let _r = with_env("PR_AGENT_SYNC_SKIP_REPOS", "MythEclipse/9router, asepharyana/9router");
    let overrides = skip_repo_overrides();
    let e1 = overrides.get("MythEclipse/9router").cloned().unwrap_or_default();
    let e2 = overrides.get("asepharyana/9router").cloned().unwrap_or_default();
    assert_eq!(e1.enabled, Some(false));
    assert_eq!(e2.enabled, Some(false));
    drop(_r);
}

#[test]
fn sync_skip_repo_overrides_integrates_with_sync_config() {
    let _env_guard = env_guard();
    let _r = with_env("PR_AGENT_SYNC_SKIP_REPOS", "MythEclipse/9router,asepharyana/9router");
    let overrides = skip_repo_overrides();
    let skipped = sync_config("MythEclipse/9router", &overrides, true);
    assert_eq!(skipped.enabled, false);
    let active = sync_config("MythEclipse/other-repo", &overrides, true);
    assert_eq!(active.enabled, true);
    drop(_r);
}

// --- group 13: fetch URL, quality prompt, revert, state file ---

#[test]
fn sync_fetch_url_prefers_pat() {
    assert_eq!(
        sync_fetch_url("up/x", "pat"),
        "https://x-access-token:pat@github.com/up/x.git"
    );
    assert_eq!(sync_fetch_url("up/x", ""), "https://github.com/up/x.git");
}

#[test]
fn sync_quality_prompt_names_files_caps_and_forbids() {
    let files: Vec<String> = (0..33).map(|i| format!("src/f{i}.ts")).collect();
    let prompt = quality_prompt("f/x", "up/x", "main", &files);
    assert!(prompt.contains("src/f0.ts"));
    assert!(prompt.contains("src/f29.ts"));
    assert!(!prompt.contains("src/f30.ts"));
    assert!(prompt.contains("... and 3 more"));
    assert!(prompt.contains("Behavior must stay identical"));
    assert!(prompt.contains("Do NOT push"));
}

#[test]
fn sync_conflict_prompt_forbids_ours_theirs_rebase() {
    let prompt = conflict_prompt("f/x", "up/x", "main", "main", &["src/tools.ts".into()]);
    assert!(prompt.contains("--ours/--theirs"));
    assert!(prompt.contains("rebase"));
    assert!(prompt.contains("src/tools.ts"));
    assert!(prompt.contains("BOM"));
    assert!(prompt.contains("neither side may be dropped"));
}

#[test]
fn sync_revert_merge_force_pushes_pre_merge_sha() {
    let git = FakeGit::new();
    let workdirs = Workdirs::new(&tmp_dir("revert-work"));
    let dir = format!("{SYNC_TMP_BASE}/f_x_revert");
    let _ = fs::create_dir_all(&dir);
    let args = RevertArgs {
        app_token: "tok".into(),
        fork: "f/x".into(),
        branch: "main".into(),
        pre_merge_sha: "abcdef123456".into(),
        expected_head_sha: "bot-merge".into(),
        reason: "CI failed: build".into(),
        fetch_gh_token: None,
    };
    let outcome = with_git_runner(&git, |run| sync_revert_merge(run, &workdirs, args));
    assert!(outcome.ok);
    assert_eq!(outcome.detail, "reverted main to abcdef12 (CI failed: build)");
    let state = git.state.lock().unwrap();
    assert_eq!(state.pushes, vec!["abcdef123456:refs/heads/main"]);
    // No workdir survives: revert guard removes it.
    assert!(!Path::new(&dir).exists());
}

#[test]
fn sync_revert_merge_clone_without_pre_merge_commit_refuses() {
    let run = move |args: &[String], _cwd: Option<&str>, _timeout: Option<u64>| {
        if args[0] == "cat-file" {
            GitResult {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            }
        } else {
            GitResult::default()
        }
    };
    let workdirs = Workdirs::new(&tmp_dir("revert-work2"));
    let args = RevertArgs {
        app_token: "tok".into(),
        fork: "f/x".into(),
        branch: "main".into(),
        pre_merge_sha: "abcdef123456".into(),
        expected_head_sha: "bot-merge".into(),
        reason: "CI failed".into(),
        fetch_gh_token: None,
    };
    let outcome = sync_revert_merge(&run, &workdirs, args);
    assert!(!outcome.ok);
    assert_eq!(outcome.detail, "pre-merge commit abcdef12 not found in clone");
}

#[test]
fn sync_commit_if_dirty_commits_dirty_skips_clean() {
    let mut git = FakeGit::new();
    Arc::get_mut(&mut git).unwrap().dirty = " M src/a.ts\n".into();
    let committed = with_git_runner(&git, |run| {
        sync_commit_if_dirty(run, "/w", "fix: auto-fix code quality [skip ci]")
    });
    assert!(committed);
    let state = git.state.lock().unwrap();
    assert_eq!(
        state.commits,
        vec![vec![
            "commit".to_string(),
            "--message".to_string(),
            "fix: auto-fix code quality [skip ci]".to_string(),
        ]]
    );

    let mut git = FakeGit::new();
    Arc::get_mut(&mut git).unwrap().dirty = String::new();
    let committed = with_git_runner(&git, |run| sync_commit_if_dirty(run, "/w", "msg"));
    assert!(!committed);
    let state = git.state.lock().unwrap();
    assert!(state.commits.is_empty());
}

#[test]
fn sync_save_sync_state_roundtrips_indent1_format() {
    let dir = tmp_dir("svstate");
    let file = format!("{dir}/sync-state.json");
    let mut state: SyncState = Map::new();
    sync_entry(&mut state, "f/x").insert("last_sync_ts".to_string(), Value::from(1));
    sync_entry(&mut state, "f/x").insert("pending_verify".to_string(), Value::Null);
    let deps = WorkerDeps {
        api: Arc::new(api_pointing_at(
            &HttpStub::start(move |_req| StubResponse::json(200, json!({}))),
            None,
        )),
        agent: Arc::new(AgentClient::new(AgentClientOptions::default())),
        report: Arc::new(Report::new()),
        dry: false,
        webhook_secret: String::new(),
        webhook_url: DEFAULT_WEBHOOK_URL.to_string(),
        work_base: dir.clone(),
        lock_path: format!("{dir}/worker.lock"),
        fix_state_file: format!("{dir}/fix.json"),
        sync_state_file: file.clone(),
    };
    deps.save_sync_state(&state);
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("\n \"f/x\""));
    let loaded: SyncState = serde_json::from_str(&text).unwrap();
    assert_eq!(loaded, state);
}

// ======================================================================
// ops.test.ts -> run_sync_hooks (full HTTP-driven suite)
// ======================================================================

fn hooks_deps(
    stub: &HttpStub,
    secret: &str,
    dry: bool,
    sync_security: bool,
    derive_vuln_lanes: bool,
) -> (WorkerDeps, Arc<GitHubApi>) {
    let dir = tmp_dir("hooks");
    let api = api_pointing_at(stub, Some("pat"));
    let arc = Arc::new(api);
    let deps = WorkerDeps {
        api: arc.clone(),
        agent: Arc::new(AgentClient::new(AgentClientOptions::default())),
        report: Arc::new(Report::new()),
        dry,
        webhook_secret: secret.to_string(),
        webhook_url: PR_AGENT_URL.to_string(),
        work_base: dir.clone(),
        lock_path: format!("{dir}/worker.lock"),
        fix_state_file: format!("{dir}/fix.json"),
        sync_state_file: format!("{dir}/sync.json"),
    };
    (deps, arc)
}

fn assert_template_bytes(calls: &[Call], path: &str, template_name: &str) {
    let put = content_puts(calls)
        .into_iter()
        .find(|(_, p, _, _)| p.ends_with(path))
        .expect("PUT not found");
    let body = call_json(put)
        .and_then(|v| v.get("content").and_then(|v| v.as_str()))
        .unwrap();
    assert_eq!(unb64(body), template_body(template_name).unwrap());
}

#[laravel::test]
async fn sync_hooks_posts_hook_with_brief_url_secret_events(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".to_string()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "s3cr3t-value", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s3cr3t-value".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let posts = hook_posts(&calls);
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].1, "/repos/asepharyana/GMW/hooks");
    let json = call_json(posts[0]).unwrap();
    assert_eq!(json.get("name").and_then(|v| v.as_str()), Some("web"));
    assert_eq!(json.get("active").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(json.get("events").and_then(|v| v.as_array()).unwrap().len(), 4);
    let config = json.get("config").unwrap();
    assert_eq!(config.get("url").and_then(|v| v.as_str()), Some(PR_AGENT_URL));
    assert_eq!(config.get("content_type").and_then(|v| v.as_str()), Some("json"));
    assert_eq!(config.get("secret").and_then(|v| v.as_str()), Some("s3cr3t-value"));
    assert_eq!(res.ok, 5);
    assert_eq!(res.skip, 1);
}

#[laravel::test]
async fn sync_hooks_sends_four_events_in_brief_order(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".to_string()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let events = call_json(hook_posts(&calls)[0])
        .and_then(|v| v.get("events").and_then(|v| v.as_array()))
        .unwrap();
    let events: Vec<&str> = events.iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(events, WEBHOOK_EVENTS);
}

#[laravel::test]
async fn sync_hooks_never_puts_secret_or_token_in_report_line(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["asepharyana/GMW".into(), "asepharyana/Other".into()],
        HashMap::new(),
    );
    let (deps, _arc) = hooks_deps(&stub, "s3cr3t-value", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat-do-not-leak".into(),
        webhook_secret: "s3cr3t-value".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let report = res.lines.join("\n");
    assert!(!report.contains("s3cr3t-value"));
    assert!(!report.contains("pat-do-not-leak"));
    assert!(res.lines.len() > 0);
}

#[laravel::test]
async fn sync_hooks_does_not_post_when_repo_already_has_hook(_app: laravel::Application) {
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        "asepharyana/GMW".into(),
        HooksFixture {
            hooks: Some(vec![
                json!({ "id": 7, "config": { "url": PR_AGENT_URL, "content_type": "json" } }),
            ]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert!(hook_posts(&calls).is_empty());
    assert_eq!(of(&calls, "GET", "/repos/asepharyana/GMW/hooks").len(), 1);
    assert_eq!(res.ok, 4);
    assert_eq!(res.skip, 2);
}

#[laravel::test]
async fn sync_hooks_posts_when_only_hook_points_elsewhere(_app: laravel::Application) {
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        "asepharyana/GMW".into(),
        HooksFixture {
            hooks: Some(vec![
                json!({ "id": 7, "config": { "url": "https://example.invalid/hook" } }),
            ]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(hook_posts(&calls).len(), 1);
}

#[laravel::test]
async fn sync_hooks_routes_gmw_to_gmw_template(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["asepharyana/GMW".into(), "asepharyana/Other".into()],
        HashMap::new(),
    );
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let gmw_path = format!("/repos/asepharyana/GMW/contents/{GMW_DEPENDABOT_PATH}");
    let gmw = content_puts(&calls)
        .into_iter()
        .filter(|(_, p, _, _)| p.starts_with("/repos/asepharyana/GMW/"));
    let other_path = format!("/repos/asepharyana/Other/contents/{DEPENDABOT_PATH}");
    let other = content_puts(&calls)
        .into_iter()
        .filter(|(_, p, _, _)| p.starts_with("/repos/asepharyana/Other/"));
    assert_eq!(gmw.clone().filter(|(_, p, _, _)| p == &gmw_path).count(), 1);
    assert_eq!(
        gmw.filter(|(_, p, _, _)| p == &format!("/repos/asepharyana/GMW/contents/{DEPENDABOT_PATH}"))
            .count(),
        0
    );
    assert_eq!(other.clone().filter(|(_, p, _, _)| p == &other_path).count(), 1);
    assert_eq!(
        other
            .filter(|(_, p, _, _)| p == &format!("/repos/asepharyana/Other/contents/{GMW_DEPENDABOT_PATH}"))
            .count(),
        0
    );
}

#[laravel::test]
async fn sync_hooks_installs_auto_merge_workflow_on_every_repo(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["asepharyana/GMW".into(), "asepharyana/Other".into()],
        HashMap::new(),
    );
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let puts = content_puts(&calls);
    let auto: Vec<&Call> = puts
        .iter()
        .filter(|(_, p, _, _)| p.ends_with(&format!("/contents/{AUTO_MERGE_PATH}")))
        .copied()
        .collect();
    let mut paths: Vec<&String> = auto.iter().map(|(_, p, _, _)| p).collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            &format!("/repos/asepharyana/GMW/contents/{AUTO_MERGE_PATH}"),
            &format!("/repos/asepharyana/Other/contents/{AUTO_MERGE_PATH}"),
        ]
    );
}

#[laravel::test]
async fn sync_hooks_never_installs_workflow_at_non_executable_path(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(
        content_puts(&calls)
            .iter()
            .filter(|(_, p, _, _)| p.ends_with(&format!("/contents/{LEGACY_AUTO_MERGE_PATH}")))
            .count(),
        0
    );
}

#[laravel::test]
async fn sync_hooks_creates_opt_out_label_on_every_repo(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["asepharyana/GMW".into(), "asepharyana/Other".into()],
        HashMap::new(),
    );
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let posts: Vec<&Call> = calls
        .iter()
        .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/labels"))
        .collect();
    let mut paths: Vec<&String> = posts.iter().map(|(_, p, _, _)| p).collect();
    paths.sort();
    assert_eq!(
        paths,
        vec!["/repos/asepharyana/GMW/labels", "/repos/asepharyana/Other/labels"]
    );
    assert_eq!(
        call_json(posts[0]).and_then(|v| v.get("name").and_then(|v| v.as_str())),
        Some(AUTO_MERGE_OPTOUT_LABEL)
    );
}

#[laravel::test]
async fn sync_hooks_does_not_recreate_existing_label(_app: laravel::Application) {
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        "asepharyana/Other".into(),
        HooksFixture {
            labels: Some(vec![AUTO_MERGE_OPTOUT_LABEL.to_string()]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/Other".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(
        calls
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/labels"))
            .count(),
        0
    );
    assert!(res.lines.iter().any(|l| l.contains("label already present")));
}

#[laravel::test]
async fn sync_hooks_creates_auto_merge_policy_on_every_repo(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["asepharyana/GMW".into(), "asepharyana/Other".into()],
        HashMap::new(),
    );
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let posts: Vec<&Call> = calls
        .iter()
        .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/actions/policies"))
        .collect();
    let mut paths: Vec<&String> = posts.iter().map(|(_, p, _, _)| p).collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "/repos/asepharyana/GMW/actions/policies",
            "/repos/asepharyana/Other/actions/policies"
        ]
    );
    let body = call_json(posts[0]).unwrap();
    assert_eq!(body.get("name").and_then(|v| v.as_str()), Some(AUTO_MERGE_POLICY_NAME));
    assert_eq!(body.get("enforcement").and_then(|v| v.as_str()), Some("active"));
    assert_eq!(
        body.pointer("/conditions/workflow_path/include")
            .and_then(|v| v.as_array()),
        Some(&vec![json!(".github/workflows/dependabot-auto-merge.yml")])
    );
    assert_eq!(
        body.pointer("/conditions/workflow_path/exclude")
            .and_then(|v| v.as_array()),
        Some(&vec![])
    );
    assert_eq!(
        body.pointer("/rules/0/type").and_then(|v| v.as_str()),
        Some("restrict_action_events")
    );
    assert_eq!(
        body.pointer("/rules/0/parameters/allowed_events")
            .and_then(|v| v.as_array()),
        Some(&vec![json!("pull_request_target")])
    );
}

#[laravel::test]
async fn sync_hooks_does_not_recreate_existing_policy(_app: laravel::Application) {
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        "asepharyana/Other".into(),
        HooksFixture {
            policies: Some(vec![json!({ "id": 7, "name": AUTO_MERGE_POLICY_NAME })]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/Other".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(
        calls
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/actions/policies"))
            .count(),
        0
    );
    assert!(
        res.lines
            .iter()
            .any(|l| l.contains("auto-merge Actions policy already present"))
    );
}

#[laravel::test]
async fn sync_hooks_dry_mode_does_not_create_policy(_app: laravel::Application) {
    let stub = hooks_stub(vec!["owner/repo".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "s", true, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: true,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(
        calls
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/actions/policies"))
            .count(),
        0
    );
    assert!(
        res.lines
            .iter()
            .any(|l| l == "DRY owner/repo: auto-merge Actions policy would be created")
    );
}

#[laravel::test]
async fn sync_hooks_leaves_policy_alone_when_unreadable(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let path = req.path.clone();
        if path.starts_with("/user/repos?affiliation=owner&per_page=100") {
            return StubResponse::json(200, json!([{ "full_name": "asepharyana/Other" }]));
        }
        if path == "/repos/asepharyana/Other/hooks" {
            return StubResponse::json(200, json!([]));
        }
        if path.ends_with("/actions/policies") {
            return StubResponse::json(403, json!({ "message": "Forbidden" }));
        }
        if path == "/repos/asepharyana/Other/labels/dependabot-no-auto-merge" {
            return StubResponse::json(200, json!({ "name": AUTO_MERGE_OPTOUT_LABEL }));
        }
        if path.starts_with("/repos/asepharyana/Other/contents/") {
            return StubResponse::json(404, json!({ "message": "Not Found" }));
        }
        StubResponse::json(404, json!({}))
    });
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(
        calls
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/actions/policies"))
            .count(),
        0
    );
    assert!(
        res.lines
            .iter()
            .any(|l| l.contains("Actions policies unreadable (HTTP 403)"))
    );
}

#[laravel::test]
async fn sync_hooks_deletes_legacy_auto_merge_copy(_app: laravel::Application) {
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        "asepharyana/Other".into(),
        HooksFixture {
            files: Some(Map::from_iter([(
                LEGACY_AUTO_MERGE_PATH.into(),
                json!("name: stale\n"),
            )])),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/Other".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let deletes: Vec<&Call> = calls
        .iter()
        .filter(|(m, p, _, _)| m == "DELETE" && p.ends_with(&format!("/contents/{LEGACY_AUTO_MERGE_PATH}")))
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(
        call_json(deletes[0]).and_then(|v| v.get("sha").and_then(|v| v.as_str())),
        Some(format!("sha-of-{LEGACY_AUTO_MERGE_PATH}").as_str())
    );
    assert!(res.lines.iter().any(|l| l.contains("removed (stale path)")));
}

#[laravel::test]
async fn sync_hooks_does_not_delete_when_legacy_copy_already_gone(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/Other".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(calls.iter().filter(|(m, _, _, _)| m == "DELETE").count(), 0);
    assert!(res.lines.iter().any(|l| l.contains("already absent")));
}

#[test]
fn sync_hooks_filter_dependabot_template_keeps_only_manifest_lanes() {
    let template = template_body("dependabot.yml").unwrap();
    let keep = dependabot_lanes_for(&["README.md".into(), "package.json".into()], false);
    let body = filter_dependabot_template(template, &keep);
    let lanes: Vec<(String, String)> = lanes_in_config(&body)
        .into_iter()
        .map(|l| (l.ecosystem, l.directory))
        .collect();
    assert_eq!(
        lanes,
        vec![
            ("npm".to_string(), "/".to_string()),
            ("github-actions".to_string(), "/".to_string()),
        ]
    );
    // Header comments stay; the dropped lanes' bodies and their comments go.
    assert!(body.contains("# Dependabot v2"));
    assert!(body.contains("open-pull-requests-limit: 5"));
    assert!(!body.contains("directory: \"/apps/tauri\""));
    assert!(body.ends_with('\n'));
    assert_eq!(body.matches("- package-ecosystem:").count(), 2);
    let parsed: serde_yaml::Value = serde_yaml::from_str(&body).expect("filtered template must stay valid YAML");
    assert_eq!(parsed["updates"].as_sequence().unwrap().len(), 2);
}

#[test]
fn sync_hooks_filter_dependabot_template_keeps_all_manifest_lanes() {
    let template = template_body("dependabot.yml").unwrap();
    let roots: Vec<String> = [
        "package.json",
        "composer.json",
        "Cargo.toml",
        "pom.xml",
        "requirements.txt",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let keep = dependabot_lanes_for(&roots, true);
    let body = filter_dependabot_template(template, &keep);
    assert_eq!(lanes_in_config(&body).len(), 7);
    assert_eq!(body.matches("- package-ecosystem:").count(), 7);
}

#[test]
fn sync_hooks_dependabot_lanes_require_present_manifests() {
    let lanes = dependabot_lanes_for(&["README.md".into()], false);
    assert_eq!(lanes, vec![("github-actions".to_string(), "/".to_string())]);
}

#[laravel::test]
async fn sync_hooks_drops_dependabot_lanes_without_manifests(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["MythEclipse/docs-only".into()],
        HashMap::from_iter([(
            "MythEclipse/docs-only".into(),
            HooksFixture {
                files: Some(Map::new()),
                private: Some(false),
                root: Some(vec!["README.md".into(), ".github".into()]),
                ..Default::default()
            },
        )]),
    );
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let put = content_puts(&calls)
        .into_iter()
        .find(|(_, p, _, _)| p.ends_with(&format!("/contents/{DEPENDABOT_PATH}")))
        .expect("dependabot PUT not found");
    let body = unb64(
        call_json(put)
            .and_then(|v| v.get("content").and_then(|v| v.as_str()))
            .unwrap(),
    );
    let lanes: Vec<String> = lanes_in_config(&body).into_iter().map(|l| l.ecosystem).collect();
    assert_eq!(lanes, vec!["github-actions".to_string()]);
}

#[test]
fn sync_hooks_template_excludes_own_check_run() {
    let wf = template_body("dependabot-auto-merge.yml").unwrap();
    assert!(wf.contains("SELF_CHECK_NAME"));
    assert!(wf.contains("select(.name != "));
    assert!(wf.contains("name: Auto-merge dependency PR\n"));
    assert!(wf.contains("SELF_CHECK_NAME: Auto-merge dependency PR"));
}

#[test]
fn sync_hooks_worker_filters_same_self_check_name() {
    let wf = template_body("dependabot-auto-merge.yml").unwrap();
    let job_name = wf
        .lines()
        .find(|l| l.starts_with("    name: "))
        .and_then(|l| l.split_once(':').map(|(_, v)| v.trim()))
        .unwrap_or("");
    assert_eq!(job_name, "Auto-merge dependency PR");
    assert!(SELF_CHECK_NAMES.contains(&job_name));
    let env_name = wf
        .lines()
        .find(|l| l.starts_with("      SELF_CHECK_NAME: "))
        .and_then(|l| l.split_once(':').map(|(_, v)| v.trim()))
        .unwrap_or("");
    assert_eq!(env_name, job_name);
}

#[laravel::test]
async fn sync_hooks_writes_template_bytes_not_paraphrase(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let gmw_put = content_puts(&calls)
        .into_iter()
        .find(|(_, p, _, _)| p.ends_with(&format!("/contents/{GMW_DEPENDABOT_PATH}")));
    assert!(gmw_put.is_some());
    assert_eq!(
        unb64(
            call_json(gmw_put.unwrap())
                .and_then(|v| v.get("content").and_then(|v| v.as_str()))
                .unwrap()
        ),
        template_body("dependabot-gmw.yml").unwrap()
    );
    let auto_put = content_puts(&calls)
        .into_iter()
        .find(|(_, p, _, _)| p.ends_with(&format!("/contents/{AUTO_MERGE_PATH}")));
    assert_eq!(
        unb64(
            call_json(auto_put.unwrap())
                .and_then(|v| v.get("content").and_then(|v| v.as_str()))
                .unwrap()
        ),
        template_body("dependabot-auto-merge.yml").unwrap()
    );
}

#[test]
fn sync_hooks_owner_defaults_to_mytheclipse() {
    assert_eq!(OWNER_DEFAULT, "MythEclipse");
}

#[test]
fn sync_hooks_never_targets_mirror_by_default() {
    assert_ne!(OWNER_DEFAULT, "asepharyana");
}

#[laravel::test]
async fn sync_hooks_no_secret_makes_no_hook_request(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["asepharyana/GMW".into(), "asepharyana/Other".into()],
        HashMap::new(),
    );
    let (deps, _arc) = hooks_deps(&stub, "", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert!(hook_posts(&calls).is_empty());
    assert_eq!(calls.iter().filter(|(_, p, _, _)| p.ends_with("/hooks")).count(), 0);
    assert_eq!(content_puts(&calls).len(), 4);
    assert_eq!(res.ok, 8);
    assert_eq!(res.skip, 2);
}

#[laravel::test]
async fn sync_hooks_empty_secret_same_as_absent(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert!(hook_posts(&calls).is_empty());
}

#[laravel::test]
async fn sync_hooks_reads_secret_at_call_time(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "ignored", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "from-env".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(hook_posts(&calls).len(), 1);
    assert_eq!(
        call_json(hook_posts(&calls)[0])
            .and_then(|v| v.get("config").and_then(|v| v.get("secret").and_then(|v| v.as_str()))),
        Some("from-env")
    );
}

#[laravel::test]
async fn sync_hooks_summary_counts_every_action_once(_app: laravel::Application) {
    let gmw_template = template_body("dependabot.yml").unwrap();
    let auto_template = template_body("dependabot-auto-merge.yml").unwrap();
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert("asepharyana/GMW".into(), HooksFixture::default());
    fixtures.insert(
        "asepharyana/Other".into(),
        HooksFixture {
            hooks: Some(vec![json!({ "id": 3, "config": { "url": PR_AGENT_URL } })]),
            files: Some(Map::from_iter([
                (DEPENDABOT_PATH.into(), json!(gmw_template)),
                (AUTO_MERGE_PATH.into(), json!(auto_template)),
            ])),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/GMW".into(), "asepharyana/Other".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    assert_eq!(res.ok, 7);
    assert_eq!(res.skip, 5);
    assert_eq!(res.lines.len(), 12);
    assert_eq!(res.lines.iter().filter(|l| l.contains("asepharyana/GMW")).count(), 6);
    assert_eq!(res.lines.iter().filter(|l| l.contains("asepharyana/Other")).count(), 6);
}

#[laravel::test]
async fn sync_hooks_skips_file_that_already_matches(_app: laravel::Application) {
    let gmw_template = template_body("dependabot.yml").unwrap();
    let auto_template = template_body("dependabot-auto-merge.yml").unwrap();
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        "asepharyana/Other".into(),
        HooksFixture {
            files: Some(Map::from_iter([
                (DEPENDABOT_PATH.into(), json!(gmw_template)),
                (AUTO_MERGE_PATH.into(), json!(auto_template)),
            ])),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/Other".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(content_puts(&calls).len(), 0);
    assert_eq!(
        of(
            &calls,
            "GET",
            &format!("/repos/asepharyana/Other/contents/{DEPENDABOT_PATH}")
        )
        .len(),
        1
    );
    assert_eq!(res.ok, 2);
    assert_eq!(res.skip, 3);
}

#[laravel::test]
async fn sync_hooks_sends_existing_sha_when_content_differs(_app: laravel::Application) {
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        "asepharyana/Other".into(),
        HooksFixture {
            files: Some(Map::from_iter([(
                DEPENDABOT_PATH.into(),
                json!("version: 2 # stale\n"),
            )])),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec!["asepharyana/Other".into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let put = content_puts(&calls)
        .into_iter()
        .find(|(_, p, _, _)| p.ends_with(&format!("/contents/{DEPENDABOT_PATH}")));
    assert!(put.is_some());
    assert_eq!(
        call_json(put.unwrap()).and_then(|v| v.get("sha").and_then(|v| v.as_str())),
        Some(format!("sha-of-{DEPENDABOT_PATH}").as_str())
    );
    assert_eq!(
        unb64(
            call_json(put.unwrap())
                .and_then(|v| v.get("content").and_then(|v| v.as_str()))
                .unwrap()
        ),
        template_body("dependabot.yml").unwrap()
    );
}

#[laravel::test]
async fn sync_hooks_creates_missing_file_without_sha(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/Other".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    for put in content_puts(&calls) {
        assert!(
            call_json(put).and_then(|v| v.get("sha")).is_none(),
            "create must not carry sha: {:?}",
            put.1
        );
    }
}

#[laravel::test]
async fn sync_hooks_counts_failed_write_as_neither_ok_nor_skip(_app: laravel::Application) {
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    let stub = HttpStub::start(move |req| {
        if req.method == "PUT" {
            return StubResponse::json(405, json!({ "message": "not allowed" }));
        }
        let path = req.path.clone();
        if path.starts_with("/user/repos?affiliation=owner&per_page=100") {
            return StubResponse::json(200, json!([{ "full_name": "asepharyana/Other" }]));
        }
        if path == "/repos/asepharyana/Other/hooks" {
            return StubResponse::json(200, json!([]));
        }
        if path.ends_with("/contents/.github/dependabot-auto-merge.yml") {
            return StubResponse::json(404, json!({ "message": "Not Found" }));
        }
        if path.starts_with("/repos/asepharyana/Other/contents/") {
            return StubResponse::json(
                200,
                json!({ "sha": "sha-of-x", "encoding": "base64", "content": b64("stale") }),
            );
        }
        if path == "/repos/asepharyana/Other/labels/dependabot-no-auto-merge" {
            return StubResponse::json(404, json!({ "message": "Not Found" }));
        }
        if path == "/repos/asepharyana/Other/labels" && req.method == "POST" {
            return StubResponse::json(201, json!({ "name": "dependabot-no-auto-merge" }));
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, Some("pat"));
    let dir = tmp_dir("hooks-fail");
    let deps = WorkerDeps {
        api: Arc::new(api),
        agent: Arc::new(AgentClient::new(AgentClientOptions::default())),
        report: Arc::new(Report::new()),
        dry: false,
        webhook_secret: "".into(),
        webhook_url: PR_AGENT_URL.to_string(),
        work_base: dir,
        lock_path: "x".into(),
        fix_state_file: "x".into(),
        sync_state_file: "x".into(),
    };
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(res.ok, 1);
    assert_eq!(res.skip, 4);
    let report = res.lines.join("\n");
    assert!(report.contains("asepharyana/Other"));
    assert!(report.contains("405"));
}

#[laravel::test]
async fn sync_hooks_leaves_file_alone_when_unreadable(_app: laravel::Application) {
    let counter = Arc::new(Mutex::new(0usize));
    let c = counter.clone();
    let stub = HttpStub::start(move |req| {
        let path = req.path.clone();
        if req.method == "GET" && path.contains("/contents/") {
            return StubResponse::json(403, json!({ "message": "Forbidden" }));
        }
        if path.starts_with("/user/repos?affiliation=owner&per_page=100") {
            return StubResponse::json(200, json!([{ "full_name": "asepharyana/Other" }]));
        }
        if path == "/repos/asepharyana/Other/hooks" {
            return StubResponse::json(200, json!([]));
        }
        if path == "/repos/asepharyana/Other/labels/dependabot-no-auto-merge" {
            return StubResponse::json(404, json!({ "message": "Not Found" }));
        }
        if path == "/repos/asepharyana/Other/labels" && req.method == "POST" {
            return StubResponse::json(201, json!({ "name": "dependabot-no-auto-merge" }));
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, Some("pat"));
    let dir = tmp_dir("hooks-unread");
    let deps = WorkerDeps {
        api: Arc::new(api),
        agent: Arc::new(AgentClient::new(AgentClientOptions::default())),
        report: Arc::new(Report::new()),
        dry: false,
        webhook_secret: "".into(),
        webhook_url: PR_AGENT_URL.to_string(),
        work_base: dir,
        lock_path: "x".into(),
        fix_state_file: "x".into(),
        sync_state_file: "x".into(),
    };
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(content_puts(&calls).len(), 0);
    assert_eq!(res.ok, 1);
    assert_eq!(res.skip, 4);
    let report = res.lines.join("\n");
    assert!(report.contains("403"));
}

#[laravel::test]
async fn sync_hooks_empty_repo_list_reports_nothing(_app: laravel::Application) {
    let stub = hooks_stub(Vec::new(), HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    assert_eq!(res.ok, 0);
    assert_eq!(res.skip, 0);
    assert!(res.lines.is_empty());
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1.starts_with("/user/repos?affiliation=owner"));
}

#[laravel::test]
async fn sync_hooks_no_token_reports_and_issues_no_request(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(calls.len(), 0);
    assert_eq!(res.ok, 0);
    assert_eq!(res.skip, 0);
    assert!(res.lines.join("\n").contains("no GitHub token"));
}

#[laravel::test]
async fn sync_hooks_lists_callers_own_when_no_list_injected(_app: laravel::Application) {
    let stub = hooks_stub(vec!["asepharyana/GMW".into()], HashMap::new());
    let (deps, _arc) = hooks_deps(&stub, "pat", false, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "pat".into(),
        webhook_secret: "".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let listing: Vec<&Call> = calls
        .iter()
        .filter(|(m, p, _, _)| m == "GET" && p.starts_with("/user/repos?affiliation=owner"))
        .collect();
    assert_eq!(listing.len(), 1);
    assert!(listing[0].1.contains("page=1"));
    assert_eq!(res.ok, 4);
}

#[laravel::test]
async fn sync_hooks_dry_mode_writes_nothing(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["owner/repo".into()],
        HashMap::from_iter([(
            "owner/repo".into(),
            HooksFixture {
                hooks: Some(vec![]),
                files: Some(Map::new()),
                labels: Some(vec![]),
                ..Default::default()
            },
        )]),
    );
    let (deps, _arc) = hooks_deps(&stub, "s", true, false, false);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: true,
        derive_vuln_lanes: false,
        dry: true,
    })
    .await;
    let calls = stub.requests_calls();
    let writes: Vec<&Call> = calls.iter().filter(|(m, _, _, _)| *m != "GET").collect();
    assert!(writes.is_empty());
    assert!(hook_posts(&calls).is_empty());
    assert_eq!(content_puts(&calls).len(), 0);
    assert_eq!(
        calls
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/labels"))
            .count(),
        0
    );
    assert_eq!(calls.iter().filter(|(m, _, _, _)| m == "DELETE").count(), 0);
    let dry_lines: Vec<&String> = res.lines.iter().filter(|l| l.starts_with("DRY ")).collect();
    assert!(!dry_lines.is_empty());
    assert!(!res.lines.iter().any(|l| l.starts_with("✅")));
    assert!(!res.lines.iter().any(|l| l.starts_with("⚠️")));
    // same fixture dry off writes
    let stub2 = hooks_stub(
        vec!["owner/repo".into()],
        HashMap::from_iter([(
            "owner/repo".into(),
            HooksFixture {
                hooks: Some(vec![]),
                files: Some(Map::new()),
                labels: Some(vec![]),
                ..Default::default()
            },
        )]),
    );
    let (deps2, _arc2) = hooks_deps(&stub2, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps2.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: true,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls2 = stub2.requests_calls();
    assert!(hook_posts(&calls2).len() > 0);
    assert!(content_puts(&calls2).len() > 0);
    assert!(
        calls2
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/labels"))
            .count()
            > 0
    );
}

// --- sync writes derived Dependabot config (lane derivation) ---

#[laravel::test]
async fn sync_hooks_nested_manifest_gets_lane_written(_app: laravel::Application) {
    let repo = "owner/nested";
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        repo.into(),
        HooksFixture {
            files: Some(Map::new()),
            alerts: Some(vec![json!({
                "number": 1, "state": "open",
                "dependency": { "package": { "ecosystem": "pip", "name": "pillow" }, "manifest_path": "Proyek_A/requirements.txt" },
                "security_advisory": { "ghsa_id": "G", "cve_id": null, "summary": "", "severity": "high" },
                "security_vulnerability": { "package": { "ecosystem": "pip", "name": "pillow" }, "severity": "high", "vulnerable_version_range": "<1", "first_patched_version": { "identifier": "1" } },
                "url": "", "html_url": "", "created_at": ""
            })]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec![repo.into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", false, true, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: true,
        derive_vuln_lanes: true,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let put = of(&calls, "PUT", &format!("/repos/{repo}/contents/{DEPENDABOT_PATH}"));
    assert!(!put.is_empty());
    let body = unb64(
        call_json(put[0])
            .and_then(|v| v.get("content").and_then(|v| v.as_str()))
            .unwrap(),
    );
    assert!(body.contains("- package-ecosystem: \"pip\""));
    assert!(body.contains(r#"directory: "/Proyek_A""#));
    assert!(body.contains("github-actions"));
}

#[laravel::test]
async fn sync_hooks_root_manifest_gets_plain_template(_app: laravel::Application) {
    let repo = "owner/nested";
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        repo.into(),
        HooksFixture {
            files: Some(Map::new()),
            alerts: Some(vec![json!({
                "number": 1, "state": "open",
                "dependency": { "package": { "ecosystem": "npm", "name": "x" }, "manifest_path": "package-lock.json" },
                "security_advisory": { "ghsa_id": "G", "cve_id": null, "summary": "", "severity": "high" },
                "security_vulnerability": { "package": { "ecosystem": "npm", "name": "x" }, "severity": "high", "vulnerable_version_range": "<1", "first_patched_version": { "identifier": "1" } },
                "url": "", "html_url": "", "created_at": ""
            })]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec![repo.into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", false, true, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: true,
        derive_vuln_lanes: true,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let put = of(&calls, "PUT", &format!("/repos/{repo}/contents/{DEPENDABOT_PATH}"));
    assert!(!put.is_empty());
    assert_eq!(
        unb64(
            call_json(put[0])
                .and_then(|v| v.get("content").and_then(|v| v.as_str()))
                .unwrap()
        ),
        template_body("dependabot.yml").unwrap()
    );
}

#[laravel::test]
async fn sync_hooks_failed_alerts_read_leaves_config_alone(_app: laravel::Application) {
    let repo = "owner/nested";
    let stub = HttpStub::start(move |req| {
        let path = req.path.clone();
        if path == format!("/repos/{repo}/dependabot/alerts?state=open&per_page=100") {
            return StubResponse::json(500, json!({ "message": "boom" }));
        }
        if path.starts_with("/user/repos?affiliation=owner&per_page=100") {
            return StubResponse::json(200, json!([{ "full_name": repo }]));
        }
        if path == format!("/repos/{repo}/hooks") {
            return StubResponse::json(200, json!([]));
        }
        if path.starts_with(&format!("/repos/{repo}/contents/")) {
            return StubResponse::json(
                200,
                json!({ "sha": "sha-of-x", "encoding": "base64", "content": b64("x") }),
            );
        }
        if path == format!("/repos/{repo}/labels/dependabot-no-auto-merge") {
            return StubResponse::json(404, json!({ "message": "Not Found" }));
        }
        if path == format!("/repos/{repo}/labels") && req.method == "POST" {
            return StubResponse::json(201, json!({ "name": "dependabot-no-auto-merge" }));
        }
        StubResponse::json(404, json!({}))
    });
    let api = api_pointing_at(&stub, Some("t"));
    let dir = tmp_dir("hooks-alerts");
    let deps = WorkerDeps {
        api: Arc::new(api),
        agent: Arc::new(AgentClient::new(AgentClientOptions::default())),
        report: Arc::new(Report::new()),
        dry: false,
        webhook_secret: "s".into(),
        webhook_url: PR_AGENT_URL.to_string(),
        work_base: dir,
        lock_path: "x".into(),
        fix_state_file: "x".into(),
        sync_state_file: "x".into(),
    };
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: true,
        derive_vuln_lanes: true,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(
        of(&calls, "PUT", &format!("/repos/{repo}/contents/{DEPENDABOT_PATH}")).len(),
        0
    );
    assert!(
        res.lines
            .iter()
            .any(|l| l.starts_with("⚠️") && l.contains("alerts unreadable"))
    );
}

#[laravel::test]
async fn sync_hooks_derivation_off_when_security_sync_off(_app: laravel::Application) {
    let repo = "owner/nested";
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        repo.into(),
        HooksFixture {
            files: Some(Map::new()),
            alerts: Some(vec![json!({
                "number": 1, "state": "open",
                "dependency": { "package": { "ecosystem": "pip", "name": "pillow" }, "manifest_path": "Proyek_A/requirements.txt" },
                "security_advisory": { "ghsa_id": "G", "cve_id": null, "summary": "", "severity": "high" },
                "security_vulnerability": { "package": { "ecosystem": "pip", "name": "pillow" }, "severity": "high", "vulnerable_version_range": "<1", "first_patched_version": { "identifier": "1" } },
                "url": "", "html_url": "", "created_at": ""
            })]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec![repo.into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert!(!calls.iter().any(|(_, p, _, _)| p.contains("/dependabot/alerts")));
    let put = of(&calls, "PUT", &format!("/repos/{repo}/contents/{DEPENDABOT_PATH}"));
    assert!(!put.is_empty());
    assert_eq!(
        unb64(
            call_json(put[0])
                .and_then(|v| v.get("content").and_then(|v| v.as_str()))
                .unwrap()
        ),
        template_body("dependabot.yml").unwrap()
    );
}

#[laravel::test]
async fn sync_hooks_dry_reports_lane_writes_nothing(_app: laravel::Application) {
    let repo = "owner/nested";
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        repo.into(),
        HooksFixture {
            files: Some(Map::new()),
            alerts: Some(vec![json!({
                "number": 1, "state": "open",
                "dependency": { "package": { "ecosystem": "pip", "name": "pillow" }, "manifest_path": "Proyek_A/requirements.txt" },
                "security_advisory": { "ghsa_id": "G", "cve_id": null, "summary": "", "severity": "high" },
                "security_vulnerability": { "package": { "ecosystem": "pip", "name": "pillow" }, "severity": "high", "vulnerable_version_range": "<1", "first_patched_version": { "identifier": "1" } },
                "url": "", "html_url": "", "created_at": ""
            })]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec![repo.into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", true, true, true);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: true,
        derive_vuln_lanes: true,
        dry: true,
    })
    .await;
    let calls = stub.requests_calls();
    let writes: Vec<&Call> = calls.iter().filter(|(m, _, _, _)| *m != "GET").collect();
    assert!(writes.is_empty());
    assert!(
        res.lines
            .iter()
            .any(|l| l.starts_with("DRY") && l.contains("dependabot.yml"))
    );
}

#[laravel::test]
async fn sync_hooks_coverage_summary_counts_unreachable_alerts(_app: laravel::Application) {
    let repo = "owner/nested";
    let mut fixtures: HashMap<String, HooksFixture> = HashMap::new();
    fixtures.insert(
        repo.into(),
        HooksFixture {
            files: Some(Map::new()),
            alerts: Some(vec![
                json!({
                    "number": 1, "state": "open",
                    "dependency": { "package": { "ecosystem": "pip", "name": "pillow" }, "manifest_path": "Proyek_A/requirements.txt" },
                    "security_advisory": { "ghsa_id": "G", "cve_id": null, "summary": "", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "pip", "name": "pillow" }, "severity": "high", "vulnerable_version_range": "<1", "first_patched_version": { "identifier": "1" } },
                    "url": "", "html_url": "", "created_at": ""
                }),
                json!({
                    "number": 2, "state": "open",
                    "dependency": { "package": { "ecosystem": "pip", "name": "pillow" }, "manifest_path": "Proyek_A/requirements.txt" },
                    "security_advisory": { "ghsa_id": "G", "cve_id": null, "summary": "", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "pip", "name": "pillow" }, "severity": "high", "vulnerable_version_range": "<1", "first_patched_version": { "identifier": "1" } },
                    "url": "", "html_url": "", "created_at": ""
                }),
                json!({
                    "number": 3, "state": "open",
                    "dependency": { "package": { "ecosystem": "pip", "name": "pillow" }, "manifest_path": "Proyek_B/requirements.txt" },
                    "security_advisory": { "ghsa_id": "G", "cve_id": null, "summary": "", "severity": "high" },
                    "security_vulnerability": { "package": { "ecosystem": "pip", "name": "pillow" }, "severity": "high", "vulnerable_version_range": "<1", "first_patched_version": { "identifier": "1" } },
                    "url": "", "html_url": "", "created_at": ""
                }),
            ]),
            ..Default::default()
        },
    );
    let stub = hooks_stub(vec![repo.into()], fixtures);
    let (deps, _arc) = hooks_deps(&stub, "s", false, true, true);
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: true,
        derive_vuln_lanes: true,
        dry: false,
    })
    .await;
    let lanes = res.lanes.expect("lanes should be Some when derive_vuln_lanes");
    assert_eq!(lanes.len(), 1);
    let mine = lanes.iter().find(|c| c.repo == repo).expect("coverage for repo");
    assert_eq!(mine.alerts, 3);
    assert_eq!(mine.unreachable, 3);
    let mut dirs: Vec<&str> = mine.added.iter().map(|l| l.directory.as_str()).collect();
    dirs.sort();
    assert_eq!(dirs, vec!["/Proyek_A", "/Proyek_B"]);
}

// --- code scanning guard ---

#[laravel::test]
async fn sync_code_scanning_does_not_install_on_private_repo_without_advanced_security(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["MythEclipse/secret-app".into()],
        HashMap::from_iter([(
            "MythEclipse/secret-app".into(),
            HooksFixture {
                files: Some(Map::new()),
                private: Some(true),
                root: Some(vec!["package.json".into()]),
                ..Default::default()
            },
        )]),
    );
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    // The root listing is read for Dependabot lane selection, but never turned
    // into a CodeQL workflow on this repo.
    assert!(
        !content_puts(&calls)
            .iter()
            .any(|(_, p, _, _)| p.ends_with(&format!("/contents/{CODEQL_PATH}")))
    );
    assert_eq!(calls.iter().filter(|(m, _, _, _)| m == "DELETE").count(), 0);
}

#[laravel::test]
async fn sync_code_scanning_removes_workflow_installed_on_private_repo(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["MythEclipse/secret-app".into()],
        HashMap::from_iter([(
            "MythEclipse/secret-app".into(),
            HooksFixture {
                files: Some(Map::from_iter([(CODEQL_PATH.into(), json!("name: CodeQL\n"))])),
                private: Some(true),
                root: Some(vec!["package.json".into()]),
                ..Default::default()
            },
        )]),
    );
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let deletes: Vec<&Call> = calls
        .iter()
        .filter(|(m, p, _, _)| m == "DELETE" && p.ends_with(&format!("/contents/{CODEQL_PATH}")))
        .collect();
    assert!(!deletes.is_empty());
}

#[laravel::test]
async fn sync_code_scanning_still_installs_on_public_repo(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["MythEclipse/public-app".into()],
        HashMap::from_iter([(
            "MythEclipse/public-app".into(),
            HooksFixture {
                files: Some(Map::new()),
                private: Some(false),
                root: Some(vec!["package.json".into()]),
                ..Default::default()
            },
        )]),
    );
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    let put = content_puts(&calls)
        .into_iter()
        .find(|(_, p, _, _)| p.ends_with(&format!("/contents/{CODEQL_PATH}")));
    assert!(put.is_some());
    let body = unb64(
        call_json(put.unwrap())
            .and_then(|v| v.get("content").and_then(|v| v.as_str()))
            .unwrap(),
    );
    assert!(body.contains("          - language: javascript-typescript\n            build-mode: none\n"));
    assert!(body.contains("          - language: actions\n            build-mode: none\n"));
    assert!(body.contains("build-mode: ${{ matrix.build-mode }}"));
    assert!(body.contains("github/codeql-action/analyze@v4"));
    assert!(!body.contains("language: rust"));
}

/// Runs the sync for one public repo with the given root listing and returns
/// the CodeQL workflow body it wrote, if any.
async fn codeql_body_for_public_repo(root: Vec<&str>) -> Option<String> {
    codeql_body_for_public_repo_with_tree(root, None).await
}

/// Same as [`codeql_body_for_public_repo`], with a recursive git tree fixture
/// for the nested-manifest probe.
async fn codeql_body_for_public_repo_with_tree(root: Vec<&str>, tree: Option<Vec<&str>>) -> Option<String> {
    let stub = hooks_stub(
        vec!["MythEclipse/public-app".into()],
        HashMap::from_iter([(
            "MythEclipse/public-app".into(),
            HooksFixture {
                files: Some(Map::new()),
                private: Some(false),
                root: Some(root.into_iter().map(String::from).collect()),
                tree: tree.map(|t| t.into_iter().map(String::from).collect()),
                ..Default::default()
            },
        )]),
    );
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    content_puts(&calls)
        .into_iter()
        .find(|(_, p, _, _)| p.ends_with(&format!("/contents/{CODEQL_PATH}")))
        .map(|put| {
            unb64(
                call_json(put)
                    .and_then(|v| v.get("content").and_then(|v| v.as_str()))
                    .unwrap(),
            )
        })
}

#[laravel::test]
async fn sync_code_scanning_adds_rust_and_actions_like_9router(_app: laravel::Application) {
    let body = codeql_body_for_public_repo(vec!["package.json", "Cargo.toml"])
        .await
        .expect("codeql workflow written");
    assert!(body.contains(
        "        include:\n          - language: javascript-typescript\n            build-mode: none\n          - language: rust\n            build-mode: none\n          - language: actions\n            build-mode: none\n    steps:\n"
    ));
    assert!(body.contains("actions/checkout@v7"));
    assert!(body.contains("github/codeql-action/init@v4"));
    assert!(body.contains("github/codeql-action/analyze@v4"));
    assert!(body.contains("build-mode: ${{ matrix.build-mode }}"));
    assert!(!body.contains("autobuild"));
    assert!(!body.contains("__LANGUAGES__"));
}

#[laravel::test]
async fn sync_code_scanning_installs_actions_only_for_repo_without_manifest(_app: laravel::Application) {
    let body = codeql_body_for_public_repo(vec!["README.md", "docs"])
        .await
        .expect("codeql workflow written");
    assert!(
        body.contains("        include:\n          - language: actions\n            build-mode: none\n    steps:\n")
    );
    assert!(!body.contains("language: rust"));
    assert!(!body.contains("language: javascript-typescript"));
}

#[laravel::test]
async fn sync_code_scanning_skips_empty_repo(_app: laravel::Application) {
    assert!(codeql_body_for_public_repo(vec![]).await.is_none());
}

#[laravel::test]
async fn sync_code_scanning_adds_rust_for_nested_cargo_manifest(_app: laravel::Application) {
    let body =
        codeql_body_for_public_repo_with_tree(vec!["README.md", "rust"], Some(vec!["README.md", "rust/Cargo.toml"]))
            .await
            .expect("codeql workflow written");
    assert!(body.contains("          - language: rust\n            build-mode: none\n"));
    assert!(body.contains("          - language: actions\n            build-mode: none\n"));
    assert!(!body.contains("language: javascript-typescript"));
}

#[laravel::test]
async fn sync_code_scanning_ignores_tree_without_cargo_manifest(_app: laravel::Application) {
    let body =
        codeql_body_for_public_repo_with_tree(vec!["README.md", "docs"], Some(vec!["README.md", "docs/Cargo.md"]))
            .await
            .expect("codeql workflow written");
    assert!(!body.contains("language: rust"));
    assert!(body.contains("          - language: actions\n            build-mode: none\n"));
}

#[laravel::test]
async fn sync_code_scanning_leaves_alone_when_metadata_unreadable(_app: laravel::Application) {
    let stub = hooks_stub(
        vec!["MythEclipse/flaky".into()],
        HashMap::from_iter([(
            "MythEclipse/flaky".into(),
            HooksFixture {
                files: Some(Map::from_iter([(CODEQL_PATH.into(), json!("name: CodeQL\n"))])),
                root: Some(vec!["package.json".into()]),
                ..Default::default()
            },
        )]),
    );
    let (deps, _arc) = hooks_deps(&stub, "s", false, false, false);
    let _ = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: "t".into(),
        webhook_secret: "s".into(),
        sync_security: false,
        derive_vuln_lanes: false,
        dry: false,
    })
    .await;
    let calls = stub.requests_calls();
    assert_eq!(calls.iter().filter(|(m, _, _, _)| m == "DELETE").count(), 0);
}

// ======================================================================
// --sync-hooks CLI gate + exit code (cli/mod.rs)
// ======================================================================

#[laravel::test]
async fn cli_sync_hooks_refuses_when_gate_unset(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _r = without_env("PR_AGENT_SYNC_HOOKS");
    let code = run_cli(&["--sync-hooks".into()]).await;
    assert_eq!(code, 1);
    drop(_r);
}

#[laravel::test]
async fn cli_sync_hooks_refuses_for_value_not_exactly_1(_app: laravel::Application) {
    let _env_guard = env_guard();
    for v in ["", "0", "true", "yes", "TRUE"] {
        let _r = with_env("PR_AGENT_SYNC_HOOKS", v);
        let code = run_cli(&["--sync-hooks".into()]).await;
        assert_eq!(code, 1, "value={v:?}");
        drop(_r);
    }
}

#[laravel::test]
async fn cli_sync_hooks_refusal_needs_no_credential(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _r = without_env("PR_AGENT_SYNC_HOOKS");
    let old_path = env::var("PATH").ok();
    let old_key = env::var("PR_AGENT_KEY_PATH").ok();
    unsafe { env::set_var("PR_AGENT_KEY_PATH", "/nonexistent/pr-agent-key.pem") };
    let code = run_cli(&["--sync-hooks".into()]).await;
    assert_eq!(code, 1);
    if let Some(v) = old_path {
        unsafe { env::set_var("PATH", v) };
    } else {
        unsafe { env::remove_var("PATH") };
    }
    match old_key {
        Some(v) => unsafe { env::set_var("PR_AGENT_KEY_PATH", v) },
        None => unsafe { env::remove_var("PR_AGENT_KEY_PATH") },
    }
}

#[test]
fn cli_sync_hooks_exit_code_fully_in_sync_is_success() {
    let lines: Vec<String> = (0..7)
        .map(|i| format!("⏭️  owner/repo: check {i} already in sync"))
        .collect();
    assert_eq!(sync_hooks_exit_code(&lines), 0);
}

#[test]
fn cli_sync_hooks_exit_code_changed_is_success() {
    assert_eq!(
        sync_hooks_exit_code(&["✅ owner/repo: pr-agent webhook created".into()]),
        0
    );
}

#[test]
fn cli_sync_hooks_exit_code_no_lines_is_success() {
    assert_eq!(sync_hooks_exit_code(&[]), 0);
}

#[test]
fn cli_sync_hooks_exit_code_warning_is_failure() {
    let lines = ["✅ owner/a: created".into(), "⚠️  sync-hooks: owner/b: HTTP 500".into()];
    assert_eq!(sync_hooks_exit_code(&lines), 1);
}

#[test]
fn cli_sync_hooks_exit_code_module_failures_are_failures() {
    assert_eq!(
        sync_hooks_exit_code(&["⚠️  sync-hooks: no GitHub token available — nothing synced".into()]),
        1
    );
    assert_eq!(
        sync_hooks_exit_code(&["⚠️  sync-hooks: repo listing failed (HTTP 500)".into()]),
        1
    );
}

// ======================================================================
// vuln-fixer lane helpers (pure functions)
// ======================================================================

#[test]
fn vuln_derivable_lanes_filters_unpatchable() {
    let alert = VulnAlert {
        number: 1,
        dependency: VulnDependency {
            package: VulnPackage {
                ecosystem: "pip".into(),
                name: "pillow".into(),
            },
            manifest_path: "Proyek_A/requirements.txt".into(),
            scope: None,
            relationship: None,
        },
        security_advisory: VulnSecurityAdvisory {
            ghsa_id: "G".into(),
            cve_id: None,
            summary: "".into(),
            severity: "high".into(),
        },
        security_vulnerability: VulnSecurityVulnerability {
            package: VulnPackage {
                ecosystem: "pip".into(),
                name: "pillow".into(),
            },
            severity: "high".into(),
            vulnerable_version_range: "<1".into(),
            first_patched_version: Some(PatchedVersion { identifier: "1".into() }),
        },
        url: "".into(),
        html_url: "".into(),
        created_at: "".into(),
    };
    let lanes = derivable_lanes(&[alert]);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].ecosystem, "pip");
    assert_eq!(lanes[0].directory, "/Proyek_A");
}

#[test]
fn vuln_missing_lanes_against_template() {
    let template = template_body("dependabot.yml").unwrap();
    let existing = lanes_in_config(&template);
    let need = vec![VulnLane {
        ecosystem: "pip".into(),
        directory: "/Proyek_A".into(),
        fixable: 1,
    }];
    let missing = missing_lanes(&need, &existing);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].directory, "/Proyek_A");
}

#[test]
fn vuln_with_derived_lanes_appends_missing_lanes() {
    let template = template_body("dependabot.yml").unwrap();
    let need = vec![VulnLane {
        ecosystem: "pip".into(),
        directory: "/Proyek_A".into(),
        fixable: 1,
    }];
    let out = with_derived_lanes(&template, &need);
    assert!(out.contains("- package-ecosystem: \"pip\""));
    assert!(out.contains(r#"directory: "/Proyek_A""#));
    assert!(out.contains("github-actions"));
}

// ======================================================================
// repo_list pure helper
// ======================================================================

#[test]
fn repo_list_to_owned_repo_drops_private_archived_and_disabled() {
    assert!(to_owned_repo(&json!({ "full_name": "o/r", "private": true })).is_none());
    assert!(to_owned_repo(&json!({ "full_name": "o/r", "private": false })).is_some());
    assert!(to_owned_repo(&json!({ "full_name": "o/r", "archived": true })).is_none());
    assert!(to_owned_repo(&json!({ "full_name": "o/r", "disabled": true })).is_none());
    assert!(to_owned_repo(&json!({ "full_name": "o/r" })).is_some());
}

// ======================================================================
// NOT PORTED / IGNORED (unavoidable Rust API limitations)
// ======================================================================
//
// `sync_fork_repo` (and therefore `run_upstream_sync`) call `WorkerDeps::run`,
// which is hard-wired to real `git` against `github.com`. There is no injection
// seam (no modifiable runner field on `WorkerDeps`), and we may not modify
// `src/**`. A `git clone https://x-access-token:...@github.com/<fork>.git`
// requires network, so these tests cannot run hermetically.
//
// Ignored: sync.test.ts groups 2 (runUpstreamSync gating), 3 (clean merge),
// 4 (dry run), 5 (conflict resolution), 7 (salvage), 8 (protected branch ->
// PR) — all exercise `sync_fork_repo` with a fake git runner.
//
// `verify_pending_syncs` reverts via `sync_revert_merge(git_runner, ...)` where
// `git_runner` is `deps.run` (real git). The legacy tests inject a fake
// `revertMerge`; Rust has no such seam. Also `list_check_runs` in Rust does NOT
// paginate (single request), so short-page / missing-tail pagination tests
// cannot be replicated.
//
// `list_fork_repos` calls `list_installation_repos` once per installation and
// does NOT follow the `rel="next"` repository page, so fork-on-page-2 tests
// cannot be replicated.

#[ignore = "BUG: sync_fork_repo runs real git against github.com; no WorkerDeps runner injection seam (src/ not modifiable)"]
#[test]
fn ignored_sync_fork_repo_clean_merge_pushes_and_pending_verify() {}

#[ignore = "BUG: sync_fork_repo runs real git against github.com; no WorkerDeps runner injection seam"]
#[test]
fn ignored_sync_fork_repo_conflict_resolution() {}

#[ignore = "BUG: sync_fork_repo runs real git against github.com; no WorkerDeps runner injection seam"]
#[test]
fn ignored_sync_fork_repo_dry_run_protected_pr_path() {}

#[ignore = "BUG: sync_fork_repo runs real git against github.com; no WorkerDeps runner injection seam"]
#[test]
fn ignored_sync_fork_repo_salvage() {}

#[ignore = "BUG: sync_fork_repo runs real git against github.com; no WorkerDeps runner injection seam"]
#[test]
fn ignored_run_upstream_sync_gating() {}

#[ignore = "BUG: verify_pending_syncs revert path runs real git (no deps.run injection seam); list_check_runs does not paginate in Rust"]
#[test]
fn ignored_verify_short_page_finds_red_on_page2() {}

#[ignore = "BUG: verify_pending_syncs revert path runs real git (no deps.run injection seam)"]
#[test]
fn ignored_verify_failure_on_later_page() {}

#[ignore = "BUG: verify_pending_syncs revert path runs real git (no deps.run injection seam)"]
#[test]
fn ignored_verify_failed_rollback_stays_armed() {}

#[ignore = "BUG: list_check_runs does not paginate in Rust, so 'missing tail is not a completed list' cannot be replicated"]
#[test]
fn ignored_verify_missing_tail_not_completed() {}

#[ignore = "BUG: list_fork_repos does not paginate repository pages in Rust; fork-on-page-2 not replicable"]
#[test]
fn ignored_list_fork_repos_fork_only_on_page2() {}

#[ignore = "BUG: list_fork_repos does not paginate repository pages in Rust"]
#[test]
fn ignored_list_fork_repos_short_page_with_next() {}

// ======================================================================
// external contributors merge on the review verdict, without waiting for CI
// ======================================================================

const CLEAN_REVIEW: &str = "🔒 No security concerns identified\n⚡ No major issues detected\n🧪 No relevant tests\n⏱️ Estimated effort to review [1-5]: 1 🔵⚪⚪⚪⚪";

#[laravel::test]
async fn external_contributor_merges_on_review_without_waiting_for_ci(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _guard = hermetic_notify_env();
    let dir = tmp_dir("external-contributor");
    let stub = HttpStub::start(|_req| StubResponse::json(500, json!({ "message": "must not be called" })));
    let api = api_pointing_at(&stub, Some("pat"));
    let deps = deps_with(Arc::new(api), &dir);
    let mut c = m404_ctx(Map::new());
    c.repo = "MythEclipse/9router".into();
    c.author = "aryareal1".into();
    c.is_fork_pr = true;
    let stop = step_safety_and_ci(&deps, &mut c, CLEAN_REVIEW).await;
    assert!(
        !stop,
        "a clean review from an external contributor must proceed to merge"
    );
    let lines = deps.report.take_lines();
    assert!(
        lines.iter().any(|l| l.contains("External contributor")),
        "report should say why CI was skipped: {lines:?}"
    );
    assert!(
        stub.requests().is_empty(),
        "CI must not be consulted for an external contributor"
    );
}

#[laravel::test]
async fn owner_authored_pr_still_waits_for_ci(_app: laravel::Application) {
    let _env_guard = env_guard();
    let _guard = hermetic_notify_env();
    let dir = tmp_dir("owner-ci-gate");
    let stub = HttpStub::start(|_req| StubResponse::json(404, json!({ "message": "unrouted" })));
    let api = api_pointing_at(&stub, Some("pat"));
    let deps = deps_with(Arc::new(api), &dir);
    let mut c = m404_ctx(Map::new());
    c.repo = "MythEclipse/9router".into();
    c.author = "MythEclipse".into();
    c.is_fork_pr = false;
    let stop = step_safety_and_ci(&deps, &mut c, CLEAN_REVIEW).await;
    assert!(stop, "the owner's own PR still stops at the CI gate");
    let lines = deps.report.take_lines();
    assert!(
        lines.iter().any(|l| l.contains("Cannot verify CI")),
        "report: {lines:?}"
    );
}
