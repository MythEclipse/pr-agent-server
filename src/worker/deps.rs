use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::sync::LazyLock;

use regex::Regex;

use super::agent::{
    AgentClient, AgentClientOptions, AgentTraceSink, TraceFinish, TraceProgress, TraceStart, TraceStep,
};
use crate::services::agent_history::{self, AgentProgress, FinishAgentRun, NewAgentStep, StartAgentRun};

pub struct PostgresAgentTraceSink;

/// Trace sink for callers that build an `AgentClient` without explicit options
/// (the review agent). `PR_AGENT_AGENT_TRACE=0|false` disables it.
pub fn default_trace_sink() -> Option<Arc<dyn AgentTraceSink>> {
    let disabled = std::env::var("PR_AGENT_AGENT_TRACE")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
        .unwrap_or(false);
    if disabled {
        None
    } else {
        Some(Arc::new(PostgresAgentTraceSink))
    }
}

impl AgentTraceSink for PostgresAgentTraceSink {
    fn start(&self, info: TraceStart) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<i64>> + Send + '_>> {
        Box::pin(async move {
            agent_history::start_run(StartAgentRun {
                label: &info.label,
                kind: agent_history::kind_from_label(&info.label),
                repo: info.repo.as_deref(),
                pr: info.pr,
                model: &info.model,
                tool_name: super::agent::TOOL_NAME,
                max_turns: info.max_turns as i32,
                prompt: &info.prompt,
            })
            .await
        })
    }

    fn record_step(
        &self,
        run_id: i64,
        step: TraceStep,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            agent_history::append_step(NewAgentStep {
                run_id,
                seq: step.seq,
                turn: step.turn,
                step_type: &step.step_type,
                tool_call_id: step.tool_call_id.as_deref(),
                tool_name: step.tool_name.as_deref(),
                command: step.command.as_deref(),
                content: step.content.as_deref(),
                exit_code: step.exit_code,
                timed_out: step.timed_out,
                truncated_bytes: step.truncated_bytes,
                duration_ms: step.duration_ms,
                prompt_tokens: step.prompt_tokens,
                completion_tokens: step.completion_tokens,
            })
            .await;
        })
    }

    fn update_progress(
        &self,
        run_id: i64,
        progress: TraceProgress,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            agent_history::update_progress(AgentProgress {
                run_id,
                turns_used: progress.turns_used,
                tool_calls_count: progress.tool_calls_count,
                served_model: progress.served_model.as_deref(),
                prompt_tokens: progress.prompt_tokens,
                completion_tokens: progress.completion_tokens,
                total_tokens: progress.total_tokens,
            })
            .await;
        })
    }

    fn finish(
        &self,
        run_id: i64,
        finish: TraceFinish,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            agent_history::finish_run(FinishAgentRun {
                run_id,
                status: &finish.status,
                turns_used: finish.turns_used,
                tool_calls_count: finish.tool_calls_count,
                served_model: finish.served_model.as_deref(),
                prompt_tokens: finish.prompt_tokens,
                completion_tokens: finish.completion_tokens,
                total_tokens: finish.total_tokens,
                final_response: finish.final_response.as_deref(),
                error: finish.error.as_deref(),
            })
            .await;
        })
    }
}

use super::discord;
use super::git::{self, GitResult};
use super::github::GitHubApi;
use super::lock::{self, WorkerLock};
use super::proc::{SpawnOptions, spawn_sync_compat};
use super::report::Report;
use super::state::{self, FixState, SyncState};

/// Parent of all three workdirs (Python `TMP_BASE`).
pub const TMP_BASE: &str = "/tmp/pr-queue-work";
pub const SWEEP_MIN_AGE_HOURS: u64 = 6;
pub const PROMPT_AUDIT_KEEP_DAYS: u64 = 7;
pub const DEFAULT_WEBHOOK_URL: &str = "https://pr-agent.asepharyana.my.id/api/v1/github_webhooks";

/// Run a non-git command, never throwing. Timeouts become 124, missing binary 127.
pub fn run_proc(args: &[String], cwd: Option<&str>, timeout_sec: u64) -> GitResult {
    let options = SpawnOptions {
        cwd: cwd.map(str::to_string),
        timeout_ms: Some(timeout_sec * 1000),
        env: None,
    };
    match spawn_sync_compat(args, &options) {
        Ok(result) => {
            if result.exited_due_to_timeout {
                return GitResult {
                    code: 124,
                    stdout: String::new(),
                    stderr: format!("timeout after {timeout_sec}s"),
                };
            }
            GitResult {
                code: result.code,
                stdout: result.stdout,
                stderr: result.stderr,
            }
        }
        Err(err) => {
            let code = if err.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                1
            };
            GitResult {
                code,
                stdout: String::new(),
                stderr: err.to_string(),
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct RegistryResponse {
    pub status: u16,
    pub text: String,
}

/// The workdir + PID-file lifecycle, on the real filesystem.
#[derive(Clone)]
pub struct Workdirs {
    pub base: String,
}

impl Default for Workdirs {
    fn default() -> Self {
        Self {
            base: std::env::var("PR_AGENT_WORK_DIR")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| TMP_BASE.to_string()),
        }
    }
}

impl Workdirs {
    pub fn new(base: impl Into<String>) -> Self {
        Self { base: base.into() }
    }

    pub fn exists(&self, path: &str) -> bool {
        fs::metadata(path).is_ok()
    }

    pub fn mkdir(&self, path: &str) {
        let _ = fs::create_dir_all(path);
    }

    pub fn remove(&self, path: &str) {
        let p = Path::new(path);
        if p.is_dir() {
            let _ = fs::remove_dir_all(p);
        } else {
            let _ = fs::remove_file(p);
        }
    }

    pub fn write_file(&self, path: &str, contents: &str) {
        let _ = fs::write(path, contents);
    }

    pub fn read_file(&self, path: &str) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    pub fn sweep_stale(&self, open_keys: &HashSet<String>) -> usize {
        sweep_stale_workdirs(&self.base, open_keys, None, None) + sweep_prompt_audits(&self.base, None, None)
    }
}

/// The name→PR-key mapping for a workdir under the base, or None.
pub fn workdir_pr_key(name: &str) -> Option<String> {
    static KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+)_(\d+)$").unwrap());
    static FIX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"_[a-z0-9]+fix$").unwrap());
    let caps = KEY_RE.captures(name)?;
    let repo_part = FIX_RE.replace(&caps[1], "").to_string();
    let us = repo_part.find('_')?;
    Some(format!("{}/{}/{}", &repo_part[..us], &repo_part[us + 1..], &caps[2]))
}

fn sweep_aged(
    dir: &str,
    should_remove: &dyn Fn(&str) -> bool,
    recursive: bool,
    min_age_ms: Option<u64>,
    now_ms: Option<u64>,
    default_min_age_ms: u64,
) -> usize {
    let min_age_ms = min_age_ms.unwrap_or(default_min_age_ms);
    let now = now_ms.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    });
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !should_remove(&name) {
            continue;
        }
        let path = format!("{dir}/{name}");
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if now.saturating_sub(mtime_ms) < min_age_ms {
            continue;
        }
        let result = if recursive {
            if meta.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            }
        } else {
            fs::remove_file(&path)
        };
        if result.is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn sweep_stale_workdirs(
    dir: &str,
    open_keys: &HashSet<String>,
    min_age_ms: Option<u64>,
    now_ms: Option<u64>,
) -> usize {
    let should_remove = |name: &str| match workdir_pr_key(name) {
        Some(key) => !open_keys.contains(&key),
        None => false,
    };
    sweep_aged(
        dir,
        &should_remove,
        true,
        min_age_ms,
        now_ms,
        SWEEP_MIN_AGE_HOURS * 3_600_000,
    )
}

pub fn sweep_prompt_audits(dir: &str, min_age_ms: Option<u64>, now_ms: Option<u64>) -> usize {
    sweep_aged(
        dir,
        &|name| name.ends_with(".prompt.txt"),
        false,
        min_age_ms,
        now_ms,
        PROMPT_AUDIT_KEEP_DAYS * 86_400_000,
    )
}

/// Runtime collaborators shared by the worker pipeline, sync and CLI modes.
#[derive(Clone)]
pub struct WorkerDeps {
    pub api: Arc<GitHubApi>,
    pub agent: Arc<AgentClient>,
    pub report: Arc<Report>,
    pub dry: bool,
    pub webhook_secret: String,
    pub webhook_url: String,
    pub work_base: String,
    pub lock_path: String,
    pub fix_state_file: String,
    pub sync_state_file: String,
}

impl WorkerDeps {
    /// Build the real deps from the environment. The private key is read
    /// eagerly with an operator-actionable message, as the Python did.
    pub fn from_env(dry: bool, report: Arc<Report>) -> Result<Self, String> {
        let app_id = std::env::var("PR_AGENT_APP_ID")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "4319749".to_string());
        let key_path = std::env::var("PR_AGENT_KEY_PATH")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/home/code/.hermes/keys/pr-agent-key.pem".to_string());
        let private_key_pem = fs::read_to_string(&key_path).map_err(|_| {
            format!(
                "GitHub App private key not found at {key_path}. Set PR_AGENT_KEY_PATH (and PR_AGENT_APP_ID), or run --sync-status, which needs no credential."
            )
        })?;
        let webhook_secret = std::env::var("PR_AGENT_WEBHOOK_SECRET")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var("GITHUB_WEBHOOK_SECRET").ok().filter(|v| !v.is_empty()))
            .unwrap_or_default();
        let webhook_url = std::env::var("PR_AGENT_WEBHOOK_URL")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_WEBHOOK_URL.to_string());
        let work_base = std::env::var("PR_AGENT_WORK_DIR")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| TMP_BASE.to_string());
        let api = Arc::new(GitHubApi::new(&app_id, &private_key_pem));
        Ok(Self {
            api,
            agent: Arc::new(AgentClient::new(AgentClientOptions {
                trace: Some(Arc::new(PostgresAgentTraceSink)),
                ..Default::default()
            })),
            report,
            dry,
            webhook_secret,
            webhook_url,
            work_base,
            lock_path: lock::LOCK_FILE.to_string(),
            fix_state_file: state::FIX_STATE_FILE.to_string(),
            sync_state_file: state::SYNC_STATE_FILE.to_string(),
        })
    }

    pub fn workdirs(&self) -> Workdirs {
        Workdirs::new(self.work_base.clone())
    }

    pub fn fetch_gh_token(&self) -> String {
        self.api.fetch_gh_token()
    }

    pub fn load_fix_state(&self) -> FixState {
        state::load_fix_state(Some(&self.fix_state_file))
    }

    pub fn save_fix_state(&self, fix_state: &FixState) {
        state::save_fix_state(&self.fix_state_file, fix_state);
    }

    pub fn save_fix_state_entry(&self, repo: &str, pr: &str, entry: Option<&serde_json::Value>) {
        state::save_fix_state_entry(&self.fix_state_file, repo, pr, entry);
    }

    pub fn with_report(&self, report: Arc<Report>) -> Self {
        let mut copy = self.clone();
        copy.report = report;
        copy
    }

    pub fn load_sync_state(&self) -> SyncState {
        state::load_sync_state(Some(&self.sync_state_file))
    }

    pub fn save_sync_state(&self, sync_state: &SyncState) {
        state::save_sync_state(&self.sync_state_file, sync_state);
    }

    /// Python `time.time()`, in seconds.
    pub fn now_secs(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    pub fn run(&self, args: &[String], cwd: Option<&str>, timeout_sec: Option<u64>) -> GitResult {
        git::run_git(args, cwd, timeout_sec)
    }

    pub fn exec(&self, args: &[String], cwd: Option<&str>, timeout_sec: u64) -> GitResult {
        run_proc(args, cwd, timeout_sec)
    }

    pub fn acquire_lock(&self) -> std::io::Result<Option<WorkerLock>> {
        WorkerLock::acquire(&self.lock_path)
    }

    pub fn sleep_ms(ms: u64) -> impl std::future::Future<Output = ()> {
        tokio::time::sleep(Duration::from_millis(ms))
    }

    pub async fn notify(&self, repo: &str, pr: i64, status: &str, summary: &str, score: &str, url: &str) {
        discord::notify_review(repo, pr, status, summary, score, url).await;
    }

    pub async fn post_discord(&self, title: &str, lines: &[String], color: u32) -> bool {
        discord::post_discord_ops(title, lines, color).await
    }

    pub async fn flush_report(&self) {
        self.report.flush().await;
    }

    /// Registry read for the unshippable-bump guard (5s budget).
    pub async fn fetch_registry(&self, url: &str) -> RegistryResponse {
        match laravel::http::client::get(url)
            .header("accept", "application/json")
            .timeout(Duration::from_millis(5000))
            .await
        {
            Ok(response) => RegistryResponse {
                status: response.status().as_u16(),
                text: response.text().to_string(),
            },
            Err(err) => RegistryResponse {
                status: 0,
                text: err.to_string(),
            },
        }
    }

    #[allow(dead_code)]
    pub fn env_map(&self) -> HashMap<String, String> {
        std::env::vars().collect()
    }
}
