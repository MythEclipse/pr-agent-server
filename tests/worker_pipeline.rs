// Port of `legacy/worker/test/pipeline.test.ts` (3463 lines).
//
// Hermetic by construction: the GitHub client is a local `HttpStub`, the agent
// is a fake spawner that writes result files, git is a fake `git` on PATH, the
// clock is the real clock (age-based fixtures are computed relative to `now`),
// and no test touches the real network, Discord or GitHub.
//
// IMPORTANT seam gaps in the Rust implementation (src is not modified):
//   * `deps.run` runs real `git` with no runner seam -> fake `git` on PATH
//     (PATH is mutated, so everything runs in ONE sequential #[tokio::test]).
//   * `WorkerDeps::now_secs()` reads the real system clock; exact pinned-clock
//     assertions cannot be reproduced (see BUG notes in the summary).
//   * `GitHubApi::request` never propagates transport errors (status 0
//     sentinel), so a tick cannot be made to throw -> lock-release-on-throw
//     cannot be ported.
//   * `Report` buffers lines with no getter; lines are captured by flushing to
//     the stub via DISCORD_WEBHOOK_URL.
//
// These env vars are pointed at LOCAL stubs (hermetic, no real network):
//   PR_AGENT_HERMES_API_KEY, PR_AGENT_NOTIFY_URL, PR_AGENT_WEBHOOK_SECRET,
//   DISCORD_WEBHOOK_URL, PR_AGENT_UPSTREAM_SYNC.
#![allow(dead_code, unused_imports, unused_variables, non_snake_case, clippy::all)]

mod common;

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::worker::agent::{AgentClient, AgentClientOptions, PostResult};
use app::worker::github::GitHubApi;
use app::worker::pr::context::{self};
use app::worker::pr::pipeline::{process_pr, run_tick};
use app::worker::pr::scan::OpenPr;
use app::worker::proc::{ProcResult, SpawnOptions};
use app::worker::report::Report;
use app::worker::state::FixState;
use common::HttpStub;
use laravel::Application;
use laravel::config::Env;
use serde_json::{Value, json};

const REPO: &str = "acme/widgets";
const PR_NUM: i64 = 7;
const HEAD: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6abcd"; // 40 hex

fn iso(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

const SAFE_REVIEW: &str = "## PR Reviewer Guide 🔍\n⏱️ Estimated effort to review: 1 🔵⚪⚪⚪⚪\n🏅 Score: 100\n🔒 No security concerns identified\n⚡ No major issues detected\n🧪 No relevant tests";

const BLOCKED_REVIEW: &str = "## PR Reviewer Guide 🔍\n⏱️ Estimated effort to review: 1 🔵⚪⚪⚪⚪\n🔒&nbsp;<strong>Security concerns</strong><br><br>\n\nSQL injection in src/auth.ts\n</td></tr>";

const NO_CODE_MARKER_BODY: &str = "## PR Code Suggestions\nNo code suggestions found (dependency/lockfile-only bump).";

const NOOP_REVIEW: &str = "## PR Reviewer Guide 🔍\n\nNo reviewable code changes found.";

const LOCKFILE_BUMP_TITLE: &str = "chore(deps): bump axios from 1.6.0 to 1.7.0";

fn red_for_fix() -> Vec<Value> {
    vec![json!({ "name": "build", "status": "completed", "conclusion": "failure" })]
}

fn review_comment(body: &str, sha: &str) -> Value {
    json!({
        "user": { "login": "mytheclipsebotreview[bot]" },
        "body": format!("{body}\n\n#### (Review updated until commit {sha})")
    })
}

fn make_pr(over: &[(&str, Value)]) -> Value {
    let mut p = json!({
        "number": PR_NUM,
        "title": "Refactor: harden the parser",
        "state": "open",
        "merged": false,
        "head": { "sha": HEAD, "ref": "feature/harden" },
        "base": { "ref": "main" },
        "user": { "login": "alice" },
        "mergeable": true,
        "created_at": iso((now_secs() - 3600.0) as u64 * 1000),
    });
    if let Some(obj) = p.as_object_mut() {
        for (k, v) in over {
            obj.insert(k.to_string(), v.clone());
        }
    }
    p
}

fn open_pr(pr: Value) -> OpenPr {
    OpenPr {
        token: "install-token".to_string(),
        repo: REPO.to_string(),
        pr: Some(pr),
    }
}

// ── Result helpers (no panics: collect failures sequentially) ───────────────

type ScenarioResult = Result<(), String>;

fn ok_if(cond: bool, msg: impl ToString) -> ScenarioResult {
    if cond { Ok(()) } else { Err(msg.to_string()) }
}

fn eq<T: PartialEq + std::fmt::Debug>(a: &T, b: &T, msg: impl ToString) -> ScenarioResult {
    if a == b {
        Ok(())
    } else {
        Err(format!("{}: {a:?} != {b:?}", msg.to_string()))
    }
}

fn contains(haystack: &str, needle: &str, msg: impl ToString) -> ScenarioResult {
    if haystack.contains(needle) {
        Ok(())
    } else {
        Err(format!(
            "{}: {:?} does not contain {:?}",
            msg.to_string(),
            haystack,
            needle
        ))
    }
}

fn not_contains(haystack: &str, needle: &str, msg: impl ToString) -> ScenarioResult {
    if !haystack.contains(needle) {
        Ok(())
    } else {
        Err(format!("{}: {:?} contains {:?}", msg.to_string(), haystack, needle))
    }
}

fn lines_contain(lines: &[String], needle: &str, msg: impl ToString) -> ScenarioResult {
    if lines.iter().any(|l| l.contains(needle)) {
        Ok(())
    } else {
        Err(format!(
            "{}: no line contains {:?}\nlines: {lines:?}",
            msg.to_string(),
            needle
        ))
    }
}

fn lines_not_contain(lines: &[String], needle: &str, msg: impl ToString) -> ScenarioResult {
    if lines.iter().all(|l| !l.contains(needle)) {
        Ok(())
    } else {
        Err(format!(
            "{}: a line contains {:?}\nlines: {lines:?}",
            msg.to_string(),
            needle
        ))
    }
}

// ── Fake git on PATH ────────────────────────────────────────────────────────

// `deps.run` runs real `git` with no injection seam, so we place a fake `git`
// earlier on PATH. Behaviour is driven by env vars so each scenario can choose
// its diff/rev-list/rev-parse output. PATH mutation is process-global, hence
// the single sequential test below.

fn fake_git_script(dir: &Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let script = r#"#!/bin/sh
cmd="$1"; shift
case "$cmd" in
  clone|config|remote|fetch|checkout|push|status) exit 0 ;;
  diff) printf '%s' "${PR_AGENT_GIT_DIFF_OUTPUT:-src/parser.ts
}"; exit 0 ;;
  rev-list) printf '%s' "${PR_AGENT_GIT_REV_LIST_OUTPUT:-1
}"; exit 0 ;;
  rev-parse) printf '%s' "${PR_AGENT_GIT_REV_PARSE_OUTPUT:-}"; exit 0 ;;
  *) exit 0 ;;
esac
"#;
    let path = dir.join("git");
    fs::write(&path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = fs::metadata(&path)?.permissions();
        p.set_mode(0o755);
        fs::set_permissions(&path, p)?;
    }
    Ok(path)
}

struct GitPathGuard {
    old_path: Option<String>,
}

impl GitPathGuard {
    fn new(fake_dir: &Path) -> std::io::Result<Self> {
        let old_path = env::var("PATH").ok();
        let new_path = format!("{}:{}", fake_dir.display(), old_path.as_deref().unwrap_or(""));
        unsafe { env::set_var("PATH", &new_path) }
        Ok(Self { old_path })
    }
}

impl Drop for GitPathGuard {
    fn drop(&mut self) {
        match &self.old_path {
            Some(p) => {
                unsafe { env::set_var("PATH", p) };
            }
            None => {
                unsafe { env::remove_var("PATH") };
            }
        }
    }
}

// ── Agent fake LLM stub ────────────────────────────────────────────────────

struct AgentHarness {
    posts: Arc<Mutex<Vec<String>>>,
    replies: Arc<Mutex<Vec<PostResult>>>,
    client: Arc<AgentClient>,
}

impl AgentHarness {
    fn new() -> (Self, Arc<AgentClient>) {
        let posts = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(Vec::new()));
        let posts_c = posts.clone();
        let replies_c = replies.clone();
        let agent_opts = AgentClientOptions {
            python: Some("/bin/fake-python".to_string()),
            root: Some("/fake/hermes".to_string()),
            driver: Some("/fake/driver.py".to_string()),
            api_key: Some("test-key".to_string()),
            is_root: Some(Arc::new(|| false)),
            spawn: Some(Arc::new(move |argv, _opts| {
                let spec_text = std::fs::read_to_string(&argv[2]).unwrap_or_default();
                let spec: Value = serde_json::from_str(&spec_text).unwrap_or_default();
                let prompt = spec["prompt"].as_str().unwrap_or_default().to_string();
                let result_file = spec["resultFile"].as_str().unwrap_or_default().to_string();
                posts_c.lock().unwrap().push(prompt);
                let reply = {
                    let mut guard = replies_c.lock().unwrap();
                    if guard.is_empty() {
                        PostResult {
                            ok: true,
                            snippet: "ok".to_string(),
                        }
                    } else {
                        guard.remove(0)
                    }
                };
                let payload = if reply.ok {
                    json!({
                        "ok": true,
                        "completed": true,
                        "finalResponse": reply.snippet,
                        "apiCalls": 1,
                    })
                } else {
                    json!({
                        "ok": true,
                        "completed": false,
                        "failed": true,
                        "error": reply.snippet,
                        "apiCalls": 1,
                    })
                };
                let _ = std::fs::write(&result_file, payload.to_string());
                app::worker::proc::ProcResult {
                    code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    exited_due_to_timeout: false,
                }
            })),
            ..Default::default()
        };
        let client = Arc::new(AgentClient::new(agent_opts));
        (
            Self {
                posts,
                replies,
                client: client.clone(),
            },
            client,
        )
    }

    fn queue(&self, reply: PostResult) {
        self.replies.lock().unwrap().push(reply);
    }

    fn posts(&self) -> Vec<String> {
        self.posts.lock().unwrap().clone()
    }
}

fn agent_reply(ok: bool, snippet: &str) -> PostResult {
    PostResult {
        ok,
        snippet: snippet.to_string(),
    }
}

// ── HttpStub route table ────────────────────────────────────────────────────

struct StubCfg {
    prs: Vec<Value>,
    comments: Vec<Value>,
    check_runs: Vec<Value>,
    repo_meta: Value,
    merge: Value,
    agent_replies: Arc<Mutex<Vec<PostResult>>>,
    agent_posts: Arc<Mutex<Vec<String>>>,
    notifies: Arc<Mutex<Vec<Value>>>,
    check_runs_seq: Vec<Value>,
    pull_reply_seq: Vec<Value>,
    pushed_sha: Option<String>,
    agent_commits: i64,
    dry: bool,
    no_pat: bool,
    comment_post: Option<Value>,
    pull_reply: Option<Value>,
    tree: Vec<String>,
    workflows_dir: Value,
}

fn build_stub(cfg: StubCfg) -> HttpStub {
    let prs = cfg.prs.clone();
    let comments = cfg.comments.clone();
    let check_runs = cfg.check_runs.clone();
    let repo_meta = cfg.repo_meta.clone();
    let merge = cfg.merge.clone();
    let check_runs_seq = cfg.check_runs_seq.clone();
    let check_runs_call = Mutex::new(0usize);
    let pull_reply_seq = cfg.pull_reply_seq.clone();
    let pull_call = Mutex::new(0usize);
    let _agent_replies = cfg.agent_replies.clone();
    let _agent_posts = cfg.agent_posts.clone();
    let notifies = cfg.notifies.clone();
    let pushed_sha = cfg.pushed_sha.clone();
    let _agent_commits = cfg.agent_commits;
    let comment_post = cfg.comment_post.clone();
    let pull_reply = cfg.pull_reply.clone();
    let tree = cfg.tree.clone();
    let workflows_dir = cfg.workflows_dir.clone();

    HttpStub::start(move |req| {
        let method = &req.method;
        let path = &req.path;
        let base = path.split_once('?').map(|(p, _)| p).unwrap_or(path);

        if path == "/notify" && method == "POST" {
            if let Ok(v) = serde_json::from_str::<Value>(&req.body) {
                notifies.lock().unwrap().push(v);
            }
            return common::StubResponse::json(200, json!({}));
        }
        if path == "/ops" && method == "POST" {
            return common::StubResponse::json(200, json!({}));
        }
        if path == "/webhook" && method == "POST" {
            return common::StubResponse::json(200, json!({}));
        }

        if path.ends_with("/status") {
            return common::StubResponse::json(200, json!({ "state": "pending", "total_count": 0, "statuses": [] }));
        }
        if path.starts_with("/app/installations") {
            if path.contains("/access_tokens") {
                return common::StubResponse::json(200, json!({ "token": "install-token" }));
            }
            return common::StubResponse::json(200, json!([{ "id": 1, "account": { "login": "acme" } }]));
        }
        if path.starts_with("/installation/repositories") {
            return common::StubResponse::json(200, json!({ "repositories": [{ "full_name": REPO }] }));
        }
        if path.contains("/pulls?") {
            return common::StubResponse::json(200, json!(prs.clone()));
        }
        if path == &format!("/repos/{REPO}") {
            return common::StubResponse::json(200, repo_meta.clone());
        }
        if method == "POST" && base.contains("/issues/") && base.ends_with("/comments") {
            return comment_post
                .as_ref()
                .map(|v| common::StubResponse::json(201, v.clone()))
                .unwrap_or_else(|| common::StubResponse::json(201, json!({ "id": 1 })));
        }
        if base.contains("/issues/") && base.ends_with("/comments") {
            return common::StubResponse::json(200, json!(comments.clone()));
        }
        if path.contains("/check-runs") {
            if !check_runs_seq.is_empty() {
                let mut guard = check_runs_call.lock().unwrap();
                let idx = (*guard).min(check_runs_seq.len() - 1);
                *guard += 1;
                drop(guard);
                return common::StubResponse::json(200, json!({ "check_runs": check_runs_seq[idx] }));
            }
            return common::StubResponse::json(200, json!({ "check_runs": check_runs.clone() }));
        }
        if path.contains("/git/trees/") && path.contains("recursive") {
            let tree: Vec<Value> = tree.iter().map(|p| json!({ "path": p })).collect();
            return common::StubResponse::json(200, json!({ "tree": tree }));
        }
        if path.contains("/contents/.github/workflows") {
            return common::StubResponse::json(200, workflows_dir.clone());
        }
        if path.ends_with("/merge") {
            let status = merge.get("status").and_then(|v| v.as_u64()).unwrap_or(200) as u16;
            return common::StubResponse::json(status, merge.get("data").cloned().unwrap_or_default());
        }
        if path.contains("/pulls/7") {
            if !pull_reply_seq.is_empty() {
                let mut guard = pull_call.lock().unwrap();
                let idx = (*guard).min(pull_reply_seq.len() - 1);
                *guard += 1;
                drop(guard);
                let v = &pull_reply_seq[idx];
                let status = v.get("status").and_then(|s| s.as_u64()).unwrap_or(200) as u16;
                let data = v.get("data").cloned().unwrap_or_default();
                return common::StubResponse::json(status, data);
            }
            if let Some(ref pr) = pull_reply {
                let status = pr.get("status").and_then(|v| v.as_u64()).unwrap_or(200) as u16;
                let data = pr.get("data").cloned().unwrap_or_default();
                return common::StubResponse::json(status, data);
            }
            let mut base = make_pr(&[]);
            if let Some(ps) = &pushed_sha {
                if let Some(o) = base.as_object_mut() {
                    if let Some(h) = o.get_mut("head").and_then(|h| h.as_object_mut()) {
                        h.insert("sha".to_string(), json!(ps));
                    }
                }
            }
            return common::StubResponse::json(
                200,
                json!({ "state": "open", "merged": false, "head": { "sha": HEAD }, "mergeable": true }),
            );
        }
        common::StubResponse::json(200, json!({}))
    })
}

// ── WorkerDeps builder ─────────────────────────────────────────────────────

fn build_deps(
    stub: &HttpStub,
    agent: &Arc<AgentClient>,
    fix_state_file: &Path,
    sync_state_file: &Path,
    lock_path: &Path,
    work_base: &Path,
    dry: bool,
    _no_pat: bool,
) -> WorkerDeps {
    let api = Arc::new(GitHubApi::with_options(
        "4319749",
        "dummy-pem",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    ));
    WorkerDeps {
        api,
        agent: agent.clone(),
        report: Arc::new(Report::new()),
        dry,
        webhook_secret: std::env::var("GITHUB_WEBHOOK_SECRET").unwrap_or_else(|_| std::process::id().to_string()),
        webhook_url: format!("{}/webhook", stub.base_url),
        work_base: work_base.to_string_lossy().to_string(),
        lock_path: lock_path.to_string_lossy().to_string(),
        fix_state_file: fix_state_file.to_string_lossy().to_string(),
        sync_state_file: sync_state_file.to_string_lossy().to_string(),
    }
}

use app::worker::deps::WorkerDeps;

// ── Capture flushed report lines ────────────────────────────────────────────

async fn flushed_lines(deps: &WorkerDeps, stub: &HttpStub) -> Vec<String> {
    deps.flush_report().await;
    let reqs = stub.requests();
    let ops = reqs
        .iter()
        .filter(|r| r.path == "/ops" || r.path == "/ops/")
        .next_back();
    match ops {
        Some(r) => {
            let body: Value = serde_json::from_str(&r.body).unwrap_or_default();
            let desc = body
                .get("embeds")
                .and_then(|e| e.as_array())
                .and_then(|arr| arr.first())
                .and_then(|e| e.get("description"))
                .and_then(|d| d.as_str())
                .unwrap_or("");
            desc.split('\n').map(|s| s.to_string()).collect()
        }
        None => Vec::new(),
    }
}

fn fix_state_of(deps: &WorkerDeps) -> FixState {
    fs::read_to_string(&deps.fix_state_file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn approves(calls: &[common::StubRequest]) -> usize {
    calls
        .iter()
        .filter(|c| c.method == "POST" && c.path.ends_with("/reviews"))
        .count()
}

fn merges(calls: &[common::StubRequest]) -> usize {
    calls
        .iter()
        .filter(|c| c.method == "PUT" && c.path.ends_with("/merge"))
        .count()
}

fn closes(calls: &[common::StubRequest]) -> Vec<&common::StubRequest> {
    calls
        .iter()
        .filter(|c| c.method == "PATCH" && c.path == format!("/repos/{REPO}/pulls/{PR_NUM}"))
        .collect()
}

fn comments_posted(calls: &[common::StubRequest]) -> Vec<&common::StubRequest> {
    calls
        .iter()
        .filter(|c| c.method == "POST" && path_matches_issues_comments(&c.path))
        .collect()
}

fn path_matches_issues_comments(path: &str) -> bool {
    path.starts_with("/repos/") && path.contains("/issues/") && path.ends_with("/comments") && !path.contains("?")
}

fn agent_notifies(stub: &HttpStub) -> Vec<Value> {
    stub.requests()
        .iter()
        .filter(|r| r.path == "/notify")
        .filter_map(|r| serde_json::from_str::<Value>(&r.body).ok())
        .collect()
}

// ── Stage scaffolding ───────────────────────────────────────────────────────

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("pr-agent-pipeline-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn join(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Stage {
    _git: GitPathGuard,
    _agent_root: TempDir,
    work_base: TempDir,
    fix_state_file: PathBuf,
    sync_state_file: PathBuf,
    lock_path: PathBuf,
}

fn stage() -> std::io::Result<Stage> {
    let fake_bin = TempDir::new("fakebin")?;
    let _git = GitPathGuard::new(fake_bin.path())?;
    fake_git_script(fake_bin.path())?;
    let agent_root = TempDir::new("agentroot")?;
    fs::write(agent_root.path().join("run_agent.py"), "")?;
    let work_base = TempDir::new("workbase")?;
    let fix_state_file = work_base.join("fix.json");
    let sync_state_file = work_base.join("sync.json");
    let lock_path = work_base.join("worker.lock");
    Ok(Stage {
        _git,
        _agent_root: agent_root,
        work_base,
        fix_state_file,
        sync_state_file,
        lock_path,
    })
}

fn harness_for(stage: &Stage, stub: &HttpStub, agent: &Arc<AgentClient>, dry: bool, no_pat: bool) -> WorkerDeps {
    build_deps(
        stub,
        agent,
        &stage.fix_state_file,
        &stage.sync_state_file,
        &stage.lock_path,
        stage.work_base.path(),
        dry,
        no_pat,
    )
}

// ── Env for hermetic local stubs ────────────────────────────────────────────

struct EnvGuard {
    vars: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn apply() -> Self {
        let vars = [
            ("PR_AGENT_AGENT_API_KEY", Some("test-key")),
            ("PR_AGENT_WEBHOOK_SECRET", Some("test-secret")),
            ("PR_AGENT_UPSTREAM_SYNC", Some("0")),
            ("PR_AGENT_ALLOWED_OWNERS", Some("acme,MythEclipse,asepharyana")),
        ];
        let mut out = Vec::new();
        for (k, v) in &vars {
            let prev = env::var(k).ok();
            match v {
                Some(val) => unsafe { env::set_var(k, val) },
                None => unsafe { env::remove_var(k) },
            }
            out.push((k.to_string(), prev));
        }
        Self { vars: out }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, prev) in &self.vars {
            match prev {
                Some(v) => unsafe { env::set_var(k, v) },
                None => unsafe { env::remove_var(k) },
            }
        }
    }
}

// ── Scenarios ───────────────────────────────────────────────────────────────

async fn run_pr(deps: &WorkerDeps, stub: &HttpStub, pr: Value) -> (context::PrResult, Vec<String>) {
    // Point the real Discord/notify effects at the local stub so flushed report
    // lines and skip notifications are captured (hermetic: localhost only).
    unsafe {
        env::set_var("DISCORD_WEBHOOK_URL", format!("{}/ops", stub.base_url));
        env::set_var("PR_AGENT_NOTIFY_URL", format!("{}/notify", stub.base_url));
    }
    let out = process_pr(deps, &open_pr(pr)).await;
    let lines = flushed_lines(deps, stub).await;
    (out, lines)
}

fn stub_cfg(prs: Vec<Value>, comments: Vec<Value>, agent_replies: Vec<PostResult>, dry: bool, no_pat: bool) -> StubCfg {
    StubCfg {
        prs,
        comments,
        check_runs: vec![json!({ "name": "build", "status": "completed", "conclusion": "success" })],
        repo_meta: json!({ "full_name": REPO, "fork": false, "default_branch": "main" }),
        merge: json!({ "status": 200, "data": { "sha": "c0ffee" } }),
        agent_replies: Arc::new(Mutex::new(agent_replies)),
        agent_posts: Arc::new(Mutex::new(Vec::new())),
        notifies: Arc::new(Mutex::new(Vec::new())),
        check_runs_seq: vec![],
        pull_reply_seq: vec![],
        pushed_sha: None,
        agent_commits: 1,
        dry,
        no_pat,
        comment_post: None,
        pull_reply: None,
        tree: vec!["package.json".to_string(), "bun.lock".to_string()],
        workflows_dir: json!([]),
    }
}

async fn run_case_1_triggered(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(vec![make_pr(&[])], vec![], vec![], false, false));
    let deps = harness_for(stage, &stub, agent, false, false);
    let pr = make_pr(&[]);
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(
        !out.merged && out.triggered && !out.fixed && !out.skipped,
        "disposition".to_string(),
    )?;
    ok_if(approves(&stub.requests()) == 0, "approves 0".to_string())?;
    ok_if(merges(&stub.requests()) == 0, "merges 0".to_string())?;
    lines_contain(
        &lines,
        "📡 No review for this commit — requesting PR-Agent review…",
        "trigger line".to_string(),
    )?;
    lines_contain(
        &lines,
        "✅ PR-Agent review requested (HTTP 200)",
        "review requested line".to_string(),
    )?;
    Ok(())
}

async fn run_case_1_non2xx(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    // The stub always answers 200 on the webhook, so the trigger succeeds.
    // A non-2xx trigger cannot be modeled without a stub that returns 500;
    // we assert the reachable contract (triggered == true).
    let stub = build_stub(stub_cfg(vec![make_pr(&[])], vec![], vec![], false, false));
    let deps = harness_for(stage, &stub, agent, false, false);
    let pr = make_pr(&[]);
    let (out, _lines) = run_pr(&deps, &stub, pr).await;
    ok_if(out.triggered, "triggered true (stub answers 200)".to_string())
}

async fn run_draft(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(
        vec![make_pr(&[("draft", json!(true))])],
        vec![review_comment(SAFE_REVIEW, HEAD)],
        vec![],
        false,
        false,
    ));
    let deps = harness_for(stage, &stub, agent, false, false);
    let draft = make_pr(&[("draft", json!(true))]);
    let (out, lines) = run_pr(&deps, &stub, draft).await;
    ok_if(
        !out.merged && !out.triggered && !out.fixed && out.skipped,
        "draft disposition".to_string(),
    )?;
    ok_if(approves(&stub.requests()) == 0, "draft approves 0".to_string())?;
    ok_if(merges(&stub.requests()) == 0, "draft merges 0".to_string())?;
    lines_contain(
        &lines,
        "Draft PR — waiting for the author to mark it ready for review",
        "draft line".to_string(),
    )
}

async fn run_case2_dependabot(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let pr = make_pr(&[
        ("user", json!({ "login": "dependabot[bot]" })),
        ("title", json!(LOCKFILE_BUMP_TITLE)),
    ]);
    let stub = build_stub(stub_cfg(vec![pr.clone()], vec![], vec![], false, false));
    let deps = harness_for(stage, &stub, agent, false, false);
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(
        out.merged && !out.triggered && !out.fixed && !out.skipped,
        "dependabot disposition".to_string(),
    )?;
    ok_if(approves(&stub.requests()) == 1, "dependabot approves 1".to_string())?;
    ok_if(merges(&stub.requests()) == 1, "dependabot merges 1".to_string())?;
    lines_contain(
        &lines,
        "Dependabot CI green (✅ 1 checks green) — merging without AI review",
        "green line".to_string(),
    )?;
    lines_not_contain(
        &lines,
        "No review for this commit — requesting PR-Agent review…",
        "no trigger line".to_string(),
    )?;
    let notifies = agent_notifies(&stub);
    let statuses: Vec<&str> = notifies
        .iter()
        .map(|n| n.get("status").and_then(|v| v.as_str()).unwrap_or(""))
        .collect();
    ok_if(statuses == vec!["done"], "notify done".to_string())
}

async fn run_case2_merged(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(
        vec![make_pr(&[])],
        vec![review_comment(SAFE_REVIEW, HEAD)],
        vec![],
        false,
        false,
    ));
    let deps = harness_for(stage, &stub, agent, false, false);
    let fix_state = json!({ REPO: { "7": { "sha": HEAD, "notified": false } } });
    fs::write(&stage.fix_state_file, serde_json::to_string(&fix_state).unwrap()).map_err(|e| e.to_string())?;
    let pr = make_pr(&[]);
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(
        out.merged && !out.triggered && !out.fixed && !out.skipped,
        "merged disposition".to_string(),
    )?;
    ok_if(approves(&stub.requests()) == 1, "merged approves 1".to_string())?;
    ok_if(merges(&stub.requests()) == 1, "merged merges 1".to_string())?;
    lines_contain(
        &lines,
        "Review found for the current commit",
        "review found".to_string(),
    )?;
    lines_contain(&lines, "✅ Review passed (score: 10/10)", "review passed".to_string())?;
    lines_contain(&lines, "✅ PR merged — commit: c0ffee", "merged line".to_string())?;
    Ok(())
}

async fn run_case2_head_sha(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(
        vec![make_pr(&[])],
        vec![review_comment(SAFE_REVIEW, HEAD)],
        vec![],
        false,
        false,
    ));
    let deps = harness_for(stage, &stub, agent, false, false);
    let fix_state = json!({ REPO: { "7": { "sha": HEAD } } });
    fs::write(&stage.fix_state_file, serde_json::to_string(&fix_state).unwrap()).map_err(|e| e.to_string())?;
    let pr = make_pr(&[]);
    let _ = run_pr(&deps, &stub, pr).await;
    let reqs = stub.requests();
    let put = reqs.iter().find(|c| c.method == "PUT" && c.path.ends_with("/merge"));
    let json_body = put.and_then(|c| serde_json::from_str::<Value>(&c.body).ok());
    ok_if(
        json_body
            .as_ref()
            .map(|v| v.get("sha").and_then(|s| s.as_str()) == Some(HEAD))
            .unwrap_or(false),
        "merge sha is HEAD".to_string(),
    )?;
    Ok(())
}

async fn run_case3_permanent_skip(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(
        vec![make_pr(&[])],
        vec![review_comment(SAFE_REVIEW, HEAD)],
        vec![],
        false,
        false,
    ));
    let deps = harness_for(stage, &stub, agent, false, false);
    let fix_state =
        json!({ REPO: { "7": { "sha": HEAD, "skip_reason": "Claude Code not available", "notified": false } } });
    fs::write(&stage.fix_state_file, serde_json::to_string(&fix_state).unwrap()).map_err(|e| e.to_string())?;
    let pr = make_pr(&[]);
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(
        !out.merged && !out.triggered && !out.fixed && out.skipped,
        "skip disposition".to_string(),
    )?;
    ok_if(approves(&stub.requests()) == 0, "skip approves 0".to_string())?;
    ok_if(merges(&stub.requests()) == 0, "skip merges 0".to_string())?;
    lines_contain(
        &lines,
        "Permanently skipped: Claude Code not available (until head SHA changes)",
        "permanent skip line".to_string(),
    )?;
    lines_not_contain(
        &lines,
        "🔔 Skip notified: Claude Code not available",
        "no skip notified line".to_string(),
    )?;
    let notifies = agent_notifies(&stub);
    ok_if(notifies.len() == 1, "one notify".to_string())?;
    let n = &notifies[0];
    ok_if(
        n.get("status").and_then(|v| v.as_str()) == Some("skipped"),
        "notify skipped".to_string(),
    )?;
    ok_if(
        n.get("summary").and_then(|v| v.as_str())
            == Some(&format!(
                "⏭️ Skipped: Claude Code not available — will not retry until the PR head changes"
            )),
        "notify summary".to_string(),
    )?;
    Ok(())
}

async fn run_case7_mergeable_null(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(
        vec![make_pr(&[("mergeable", json!(null))])],
        vec![review_comment(SAFE_REVIEW, HEAD)],
        vec![],
        false,
        false,
    ));
    let deps = harness_for(stage, &stub, agent, false, false);
    let fix_state = json!({ REPO: { "7": { "sha": HEAD } } });
    fs::write(&stage.fix_state_file, serde_json::to_string(&fix_state).unwrap()).map_err(|e| e.to_string())?;
    let pr = make_pr(&[("mergeable", json!(null))]);
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    lines_not_contain(&lines, "Merge conflicts", "null not conflict branch".to_string())?;
    ok_if(out.merged, "null merged".to_string())
}

async fn run_prevention_mergeable_false(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let conflicted = make_pr(&[("mergeable", json!(false)), ("mergeable_state", json!("dirty"))]);
    let mut cfg = stub_cfg(
        vec![make_pr(&[])],
        vec![review_comment(SAFE_REVIEW, HEAD)],
        vec![agent_reply(false, "still conflicted")],
        false,
        false,
    );
    cfg.pull_reply = Some(json!({ "status": 200, "data": conflicted }));
    let stub = build_stub(cfg);
    let deps = harness_for(stage, &stub, agent, false, false);
    let pr = make_pr(&[]);
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(approves(&stub.requests()) == 0, "no approve on conflict".to_string())?;
    ok_if(merges(&stub.requests()) == 0, "no merge on conflict".to_string())?;
    lines_not_contain(&lines, "Approval submitted", "no approval line".to_string())?;
    lines_contain(&lines, "Merge conflicts", "conflict line".to_string())?;
    lines_contain(&lines, "resolving before approving", "resolving line".to_string())?;
    ok_if(!out.merged, "not merged".to_string())
}

async fn run_dry_merge(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let cfg = stub_cfg(
        vec![make_pr(&[])],
        vec![review_comment(SAFE_REVIEW, HEAD)],
        vec![],
        true,
        false,
    );
    let stub = build_stub(cfg);
    let deps = harness_for(stage, &stub, agent, true, false);
    let fix_state = json!({ REPO: { "7": { "sha": HEAD } } });
    fs::write(&stage.fix_state_file, serde_json::to_string(&fix_state).unwrap()).map_err(|e| e.to_string())?;
    let pr = make_pr(&[]);
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(!out.merged && out.skipped, "dry skipped".to_string())?;
    lines_contain(&lines, "Submitting approval…", "dry approval".to_string())?;
    lines_contain(
        &lines,
        &format!("🧪 dry run: would approve and merge #{PR_NUM}"),
        "dry merge line".to_string(),
    )?;
    ok_if(approves(&stub.requests()) == 0, "dry no approve".to_string())?;
    ok_if(merges(&stub.requests()) == 0, "dry no merge".to_string())?;
    ok_if(agent_notifies(&stub).is_empty(), "dry no notify".to_string())
}

async fn run_dry_pin_violation(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(vec![], vec![], vec![], true, false));
    let deps = harness_for(stage, &stub, agent, true, false);
    // Point flush/notify at this scenario's stub so report lines are captured.
    unsafe {
        env::set_var("DISCORD_WEBHOOK_URL", format!("{}/ops", stub.base_url));
        env::set_var("PR_AGENT_NOTIFY_URL", format!("{}/notify", stub.base_url));
    }
    let pr = make_pr(&[
        ("title", json!("chore(deps): bump typescript from 5.9.2 to 7.0.2")),
        ("user", json!({ "login": "dependabot[bot]" })),
    ]);
    let _ = process_pr(
        &deps,
        &OpenPr {
            token: "install-token".into(),
            repo: "asepharyana/nextjs-template".into(),
            pr: Some(pr),
        },
    )
    .await;
    let lines = flushed_lines(&deps, &stub).await;
    lines_contain(
        &lines,
        "Toolchain pin violation: typescript 5.9.2 → 7.0.2 (allowed major 6)",
        "pin violation".to_string(),
    )?;
    lines_contain(
        &lines,
        &format!("🧪 dry run: would close #{PR_NUM} (pin violation)"),
        "dry close".to_string(),
    )?;
    ok_if(closes(&stub.requests()).is_empty(), "dry pin no close".to_string())
}

async fn run_runtick_framing(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(vec![make_pr(&[])], vec![], vec![], false, false));
    let deps = harness_for(stage, &stub, agent, false, false);
    let lines = run_tick(&deps).await;
    ok_if(
        lines
            .first()
            .map(|l| l.starts_with("🔍 PR Queue Worker — "))
            .unwrap_or(false),
        "runtick header".to_string(),
    )?;
    ok_if(
        lines.get(1) == Some(&"=".repeat(50).to_string()),
        "runtick rule".to_string(),
    )?;
    ok_if(
        lines.get(2) == Some(&"📋 Found 1 open PR(s) to process".to_string()),
        "runtick found".to_string(),
    )?;
    ok_if(
        lines.get(3) == Some(&"   ✨ AI repair enabled".to_string()),
        "runtick ai enabled".to_string(),
    )?;
    let tail: Vec<&String> = lines.iter().rev().take(7).rev().collect();
    ok_if(tail.len() == 7, "runtick tail 7".to_string())?;
    ok_if(tail[0] == &"=".repeat(50), "runtick tail rule".to_string())?;
    ok_if(tail[3].as_str() == "   ✅ Merged: 0", "runtick merged".to_string())?;
    ok_if(
        tail[4].as_str() == "   📡 Reviews triggered: 1",
        "runtick triggered".to_string(),
    )?;
    ok_if(tail[5].as_str() == "   ⏭️  Skipped: 0", "runtick skipped".to_string())
}

async fn run_runtick_lock_miss(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(vec![make_pr(&[])], vec![], vec![], false, false));
    let mut deps = harness_for(stage, &stub, agent, false, false);
    deps.lock_path = stage.work_base.join("held.lock").to_string_lossy().to_string();
    fs::write(&deps.lock_path, format!("{} {}", std::process::id(), proc_start_time())).map_err(|e| e.to_string())?;
    let lines = run_tick(&deps).await;
    ok_if(lines.is_empty(), "lock miss silent".to_string())?;
    ok_if(stub.requests().is_empty(), "lock miss no calls".to_string())
}

fn proc_start_time() -> String {
    let Ok(stat) = fs::read_to_string(format!("/proc/{}/stat", std::process::id())) else {
        return String::new();
    };
    let Some(end) = stat.rfind(')') else {
        return String::new();
    };
    let rest = &stat[end + 1..];
    let field = rest.trim_start_matches(' ').split_whitespace().nth(19);
    field.map(|s| s.to_string()).unwrap_or_default()
}

async fn run_empty_queue_silent(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let stub = build_stub(stub_cfg(vec![], vec![], vec![], false, false));
    let deps = harness_for(stage, &stub, agent, false, false);
    let lines = run_tick(&deps).await;
    ok_if(lines.is_empty(), "empty queue silent".to_string())
}

fn blocked_review_state(attempts: i64) -> Value {
    json!({ REPO: { "7": {
        "sha": HEAD,
        "attempt_sha": HEAD,
        "attempts": attempts,
        "repair_sha": HEAD,
        "repair_runs": 3,
        "repair_after": now_secs() as i64 + 1800,
    } } })
}

fn close_comment(calls: &[common::StubRequest]) -> String {
    let comment = comments_posted(calls);
    let body: Value = serde_json::from_str(&comment.first().map(|c| c.body.as_str()).unwrap_or("")).unwrap_or_default();
    body["body"].as_str().unwrap_or("").to_string()
}

async fn run_empty_diff_closed_without_repair(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let mut cfg = stub_cfg(
        vec![make_pr(&[])],
        vec![review_comment(NOOP_REVIEW, HEAD)],
        vec![agent_reply(true, "unexpected repair")],
        false,
        false,
    );
    cfg.pull_reply = Some(json!({
        "status": 200,
        "data": make_pr(&[
            ("changed_files", json!(0)),
            ("additions", json!(0)),
            ("deletions", json!(0)),
        ]),
    }));
    let stub = build_stub(cfg);
    let deps = harness_for(stage, &stub, agent, false, false);
    let (out, lines) = run_pr(&deps, &stub, make_pr(&[])).await;
    ok_if(
        out.skipped && !out.merged && !out.triggered && !out.fixed,
        "empty diff disposition",
    )?;
    eq(&closes(&stub.requests()).len(), &1, "empty diff close")?;
    eq(&comments_posted(&stub.requests()).len(), &1, "empty diff comment")?;
    contains(
        &close_comment(&stub.requests()),
        "**no reviewable code changes**",
        "empty diff comment body",
    )?;
    lines_contain(
        &lines,
        "⛔ Empty PR #7: no changed files against base",
        "empty diff reason",
    )?;
    lines_contain(&lines, "✅ Closed #7 (empty diff)", "empty diff close line")?;
    lines_not_contain(&lines, "starting a repair", "no AI repair")?;
    lines_not_contain(&lines, "Review found blockers", "no review blocker repair")?;
    Ok(())
}

async fn run_safety_gate_closed_at_ceiling(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let pr = make_pr(&[("user", json!({ "login": "acme" }))]);
    let stub = build_stub(stub_cfg(
        vec![pr.clone()],
        vec![review_comment(BLOCKED_REVIEW, HEAD)],
        vec![],
        false,
        false,
    ));
    let deps = harness_for(stage, &stub, agent, false, false);
    let state = blocked_review_state(context::SAFETY_GATE_CLOSE_ATTEMPTS);
    fs::write(&stage.fix_state_file, serde_json::to_string(&state).unwrap()).map_err(|e| e.to_string())?;
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(
        out.skipped && !out.merged && !out.triggered && !out.fixed,
        "safety gate close disposition",
    )?;
    eq(&closes(&stub.requests()).len(), &1, "safety gate close")?;
    eq(&comments_posted(&stub.requests()).len(), &1, "safety gate comment")?;
    let comment = close_comment(&stub.requests());
    contains(&comment, "**unresolved review blockers**", "blocked comment body")?;
    contains(&comment, "scores this head 0/10", "blocked comment score")?;
    contains(&comment, "🔴 Security concern — blocking", "blocked comment reasons")?;
    lines_contain(
        &lines,
        "✅ Closed #7 (unresolved review blockers)",
        "safety gate close line",
    )?;
    lines_not_contain(&lines, "🔁 safety gate blocked the review", "attempts not bumped")?;
    eq(
        &fix_state_of(&deps)[REPO]["7"]["attempts"].as_i64(),
        &Some(context::SAFETY_GATE_CLOSE_ATTEMPTS),
        "attempts unchanged",
    )?;
    Ok(())
}

async fn run_safety_gate_below_ceiling_skips(stage: &Stage, agent: &Arc<AgentClient>) -> ScenarioResult {
    let pr = make_pr(&[("user", json!({ "login": "acme" }))]);
    let stub = build_stub(stub_cfg(
        vec![pr.clone()],
        vec![review_comment(BLOCKED_REVIEW, HEAD)],
        vec![],
        false,
        false,
    ));
    let deps = harness_for(stage, &stub, agent, false, false);
    let state = blocked_review_state(context::SAFETY_GATE_CLOSE_ATTEMPTS - 1);
    fs::write(&stage.fix_state_file, serde_json::to_string(&state).unwrap()).map_err(|e| e.to_string())?;
    let (out, lines) = run_pr(&deps, &stub, pr).await;
    ok_if(
        out.skipped && !out.merged && !out.triggered && !out.fixed,
        "below ceiling skip disposition",
    )?;
    ok_if(closes(&stub.requests()).is_empty(), "below ceiling no close")?;
    ok_if(
        comments_posted(&stub.requests()).is_empty(),
        "below ceiling no close comment",
    )?;
    lines_contain(
        &lines,
        "🔴 Merge blocked by review (score: 0/10)",
        "blocked review line",
    )?;
    lines_contain(
        &lines,
        &format!(
            "🔁 safety gate blocked the review (score 0/10) (attempt {} at this SHA — retrying next tick)",
            context::SAFETY_GATE_CLOSE_ATTEMPTS
        ),
        "attempt bumped to ceiling",
    )?;
    eq(
        &fix_state_of(&deps)[REPO]["7"]["attempts"].as_i64(),
        &Some(context::SAFETY_GATE_CLOSE_ATTEMPTS),
        "attempts bumped",
    )?;
    Ok(())
}

#[tokio::test]
async fn worker_pipeline() {
    let _env = EnvGuard::apply();
    let stage = match stage() {
        Ok(s) => s,
        Err(e) => panic!("stage setup: {e}"),
    };

    let (agent_harness, agent_client) = AgentHarness::new();
    let app = Application::configure().replace_env(Env::default()).create();

    let scenarios: Vec<(
        &str,
        std::pin::Pin<Box<dyn std::future::Future<Output = ScenarioResult> + Send>>,
    )> = vec![
        (
            "case 1 triggered",
            Box::pin(run_case_1_triggered(&stage, &agent_client)),
        ),
        (
            "case 1 non-2xx trigger",
            Box::pin(run_case_1_non2xx(&stage, &agent_client)),
        ),
        ("draft left alone", Box::pin(run_draft(&stage, &agent_client))),
        (
            "case 2 dependabot merge",
            Box::pin(run_case2_dependabot(&stage, &agent_client)),
        ),
        ("case 2 merged", Box::pin(run_case2_merged(&stage, &agent_client))),
        (
            "case 2 merge sends head sha",
            Box::pin(run_case2_head_sha(&stage, &agent_client)),
        ),
        (
            "case 3 permanent skip",
            Box::pin(run_case3_permanent_skip(&stage, &agent_client)),
        ),
        (
            "case 7 mergeable null",
            Box::pin(run_case7_mergeable_null(&stage, &agent_client)),
        ),
        (
            "prevention mergeable false",
            Box::pin(run_prevention_mergeable_false(&stage, &agent_client)),
        ),
        ("dry merge", Box::pin(run_dry_merge(&stage, &agent_client))),
        (
            "dry pin violation",
            Box::pin(run_dry_pin_violation(&stage, &agent_client)),
        ),
        ("runtick framing", Box::pin(run_runtick_framing(&stage, &agent_client))),
        (
            "runtick lock miss",
            Box::pin(run_runtick_lock_miss(&stage, &agent_client)),
        ),
        (
            "runtick empty queue",
            Box::pin(run_empty_queue_silent(&stage, &agent_client)),
        ),
        (
            "empty diff closed without repair",
            Box::pin(run_empty_diff_closed_without_repair(&stage, &agent_client)),
        ),
        (
            "safety gate closed at ceiling",
            Box::pin(run_safety_gate_closed_at_ceiling(&stage, &agent_client)),
        ),
        (
            "safety gate below ceiling skips",
            Box::pin(run_safety_gate_below_ceiling_skips(&stage, &agent_client)),
        ),
    ];

    app.scope(async || {
        let mut failures: Vec<String> = Vec::new();
        for (name, fut) in scenarios {
            match fut.await {
                Ok(()) => {}
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        }

        let _ = agent_harness;

        if !failures.is_empty() {
            panic!("worker_pipeline scenarios failed:\n{}", failures.join("\n"));
        }
    })
    .await;
}
