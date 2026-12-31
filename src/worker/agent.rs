use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::proc::{ProcResult, SpawnOptions, spawn_sync_compat};

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);
static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static AUTH_ERR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"rejected your API key|API key required").unwrap());

/// Where the Hermes install root is expected, in priority order.
pub const HERMES_ROOT_CANDIDATES: [&str; 3] = [
    "/opt/hermes/hermes-agent",
    "/home/code/.hermes/hermes-agent",
    "/usr/local/lib/hermes-agent",
];

pub const DRIVER_FILE: &str = "hermes-driver.py";
pub const DEFAULT_HERMES_BASE_URL: &str = "https://9router.asepharyana.my.id/v1";
pub const DEFAULT_HERMES_MODEL: &str = "claude-sonnet-5-5";
pub const DEFAULT_AGENT_BASE_URL: &str = DEFAULT_HERMES_BASE_URL;
pub const DEFAULT_AGENT_MODEL: &str = DEFAULT_HERMES_MODEL;
pub const AI_FIX_MAX_TURNS: u64 = 100;
pub const SYNC_AGENT_TIMEOUT: u64 = 3600;
pub const AI_FIX_TIMEOUT: u64 = 1800;
pub const DEFAULT_HERMES_CONCURRENCY: usize = 4;
pub const DEFAULT_AGENT_CONCURRENCY: usize = DEFAULT_HERMES_CONCURRENCY;
pub const SNIPPET_TAIL: usize = 400;
pub const TOOL_NAME: &str = "terminal,file";
const DETAIL_HEAD: usize = 300;

pub const HERMES_TOOLSETS: [&str; 2] = ["terminal", "file"];

pub const NOTIFY_ENV_VARS: [&str; 3] = [
    "DISCORD_WEBHOOK_URL",
    "DISCORD_ALERT_WEBHOOK_URL",
    "PR_AGENT_NOTIFY_URL",
];

/// Byte-exact: tells the agent it is in a PR worktree and must not push.
pub const AGENT_SYSTEM_PROMPT: &str = "You are an autonomous coding agent inside a git worktree. Use your terminal and file tools to complete the task. Work ONLY inside the current working directory. Do NOT push.";

const ALLOWED_INHERITED_ENV: [&str; 16] = [
    "USER",
    "LANG",
    "LC_ALL",
    "TZ",
    "TMPDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "NVM_DIR",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
];

const DRIVER_SOURCE: &str = include_str!("hermes-driver.py");

#[derive(Debug, Clone, Default)]
pub struct PostOptions {
    pub workdir: Option<String>,
    pub label: Option<String>,
    pub repo: Option<String>,
    pub pr: Option<i32>,
    pub timeout_sec: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentRuntimeSummary {
    pub mode: &'static str,
    pub tools: Vec<&'static str>,
    pub model: String,
    pub base_url: String,
    pub max_turns: u64,
    pub ai_fix_timeout_sec: u64,
    pub sync_timeout_sec: u64,
    pub cmd_timeout_sec: u64,
    pub max_output_bytes: usize,
    pub max_context_bytes: usize,
    pub max_concurrency: usize,
    pub request_retries: usize,
    pub per_request_timeout_sec: u64,
    pub credential_configured: bool,
}

#[derive(Debug, Clone)]
pub struct TraceStart {
    pub label: String,
    pub repo: Option<String>,
    pub pr: Option<i32>,
    pub model: String,
    pub max_turns: u64,
    pub prompt: String,
}

#[derive(Debug, Clone)]
pub struct TraceStep {
    pub seq: i32,
    pub turn: i32,
    pub step_type: String,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub command: Option<String>,
    pub content: Option<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub truncated_bytes: i32,
    pub duration_ms: Option<i32>,
    pub prompt_tokens: Option<i32>,
    pub completion_tokens: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct TraceProgress {
    pub turns_used: i32,
    pub tool_calls_count: i32,
    pub served_model: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Debug, Clone)]
pub struct TraceFinish {
    pub status: String,
    pub turns_used: i32,
    pub tool_calls_count: i32,
    pub served_model: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub final_response: Option<String>,
    pub error: Option<String>,
}

pub trait AgentTraceSink: Send + Sync {
    fn start(&self, info: TraceStart) -> Pin<Box<dyn Future<Output = Option<i64>> + Send + '_>>;
    fn record_step(&self, run_id: i64, step: TraceStep) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
    fn update_progress(&self, run_id: i64, progress: TraceProgress) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
    fn finish(&self, run_id: i64, finish: TraceFinish) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

#[derive(Debug, Clone)]
pub struct PostResult {
    pub ok: bool,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct AgentPostResult {
    pub ok: bool,
    pub snippet: String,
    pub final_response: String,
}

impl AgentPostResult {
    fn err(snippet: impl Into<String>) -> Self {
        Self {
            ok: false,
            snippet: snippet.into(),
            final_response: String::new(),
        }
    }
}

pub type Spawner = dyn Fn(&[String], &SpawnOptions) -> ProcResult + Send + Sync;
pub type RootCheck = dyn Fn() -> bool + Send + Sync;

#[derive(Default)]
pub struct AgentClientOptions {
    pub python: Option<String>,
    pub root: Option<String>,
    pub driver: Option<String>,
    pub spawn: Option<Arc<Spawner>>,
    pub timeout_sec: Option<u64>,
    pub max_turns: Option<u64>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub is_root: Option<Arc<RootCheck>>,
    pub max_concurrency: Option<usize>,
    pub trace: Option<Arc<dyn AgentTraceSink>>,
}

pub struct AgentClient {
    python: Option<String>,
    root: Option<String>,
    driver: Option<String>,
    spawn: Option<Arc<Spawner>>,
    timeout_sec: u64,
    max_turns: u64,
    model: String,
    base_url: String,
    api_key: Option<String>,
    is_root: Arc<RootCheck>,
    semaphore: Arc<Semaphore>,
    trace: Option<Arc<dyn AgentTraceSink>>,
}

impl Default for AgentClient {
    fn default() -> Self {
        Self::new(AgentClientOptions::default())
    }
}

fn env_nonempty(keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
}

fn env_concurrency(keys: &[&str], default: usize) -> usize {
    keys.iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|&n| n > 0)
        })
        .unwrap_or(default)
}

fn redact_credentials(raw: &str) -> String {
    if let Ok(mut parsed) = url::Url::parse(raw)
        && (!parsed.username().is_empty() || parsed.password().is_some())
    {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.to_string();
    }
    raw.to_string()
}

pub fn runtime_summary() -> AgentRuntimeSummary {
    let base_url = env_nonempty(&["PR_AGENT_HERMES_BASE_URL", "PR_AGENT_AGENT_BASE_URL", "OPENAI_API_BASE"])
        .unwrap_or_else(|| DEFAULT_HERMES_BASE_URL.to_string());
    let model = env_nonempty(&["PR_AGENT_HERMES_MODEL", "PR_AGENT_AGENT_MODEL", "PR_AGENT_MODEL"])
        .unwrap_or_else(|| DEFAULT_HERMES_MODEL.to_string());
    let max_concurrency = env_concurrency(
        &["PR_AGENT_HERMES_CONCURRENCY", "PR_AGENT_AGENT_CONCURRENCY"],
        DEFAULT_HERMES_CONCURRENCY,
    );
    AgentRuntimeSummary {
        mode: "hermes",
        tools: HERMES_TOOLSETS.to_vec(),
        model,
        base_url: redact_credentials(&base_url),
        max_turns: AI_FIX_MAX_TURNS,
        ai_fix_timeout_sec: AI_FIX_TIMEOUT,
        sync_timeout_sec: SYNC_AGENT_TIMEOUT,
        cmd_timeout_sec: 0,
        max_output_bytes: 0,
        max_context_bytes: 0,
        max_concurrency,
        request_retries: 0,
        per_request_timeout_sec: 0,
        credential_configured: env_nonempty(&["PR_AGENT_HERMES_API_KEY", "PR_AGENT_AGENT_API_KEY"]).is_some(),
    }
}

impl AgentClient {
    pub fn new(opts: AgentClientOptions) -> Self {
        let max_concurrency = opts.max_concurrency.filter(|&n| n > 0).unwrap_or_else(|| {
            env_concurrency(
                &["PR_AGENT_HERMES_CONCURRENCY", "PR_AGENT_AGENT_CONCURRENCY"],
                DEFAULT_HERMES_CONCURRENCY,
            )
        });
        Self {
            python: opts.python,
            root: opts.root,
            driver: opts.driver,
            spawn: opts.spawn,
            timeout_sec: opts.timeout_sec.unwrap_or(SYNC_AGENT_TIMEOUT),
            max_turns: opts.max_turns.unwrap_or(AI_FIX_MAX_TURNS),
            model: opts
                .model
                .or_else(|| env_nonempty(&["PR_AGENT_HERMES_MODEL", "PR_AGENT_AGENT_MODEL", "PR_AGENT_MODEL"]))
                .unwrap_or_else(|| DEFAULT_HERMES_MODEL.to_string()),
            base_url: opts
                .base_url
                .or_else(|| env_nonempty(&["PR_AGENT_HERMES_BASE_URL", "PR_AGENT_AGENT_BASE_URL"]))
                .unwrap_or_else(|| DEFAULT_HERMES_BASE_URL.to_string()),
            api_key: opts.api_key,
            is_root: opts.is_root.unwrap_or_else(|| Arc::new(default_is_root)),
            semaphore: Arc::new(Semaphore::new(max_concurrency)),
            trace: opts.trace,
        }
    }

    /// Upstream-sync entry point: the same driver run with the sync budget.
    pub async fn run_sync(&self, workdir: &str, prompt: &str, label: &str, fork: &str, _dry: bool) -> PostResult {
        self.post(
            prompt,
            PostOptions {
                workdir: Some(workdir.to_string()),
                label: Some(label.to_string()),
                repo: if fork.is_empty() { None } else { Some(fork.to_string()) },
                pr: None,
                timeout_sec: Some(SYNC_AGENT_TIMEOUT),
                session_id: None,
            },
        )
        .await
    }

    async fn trace_finish(&self, run_id: Option<i64>, finish: TraceFinish) {
        if let (Some(trace), Some(id)) = (&self.trace, run_id) {
            trace.finish(id, finish).await;
        }
    }

    /// Run one Hermes Agent turn to completion. Never throws: every caller branches on `ok`.
    pub async fn post(&self, prompt: &str, opts: PostOptions) -> PostResult {
        let full = self.post_full(prompt, opts).await;
        PostResult {
            ok: full.ok,
            snippet: full.snippet,
        }
    }

    /// Same turn as `post`, keeping the complete `finalResponse` instead of only
    /// its tail snippet. Used by callers that parse structured agent output.
    pub async fn post_full(&self, prompt: &str, opts: PostOptions) -> AgentPostResult {
        let workdir = opts.workdir.clone().unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        });
        let timeout = opts.timeout_sec.unwrap_or(self.timeout_sec);
        let label = opts.label.clone().unwrap_or_else(|| "agent".to_string());

        if opts.workdir.is_some()
            && let Some(label) = &opts.label
        {
            let parent = Path::new(&workdir)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let _ = fs::write(format!("{parent}/{label}.prompt.txt"), prompt);
        }

        let run_id = match &self.trace {
            Some(trace) => {
                trace
                    .start(TraceStart {
                        label: label.clone(),
                        repo: opts.repo.clone(),
                        pr: opts.pr,
                        model: self.model.clone(),
                        max_turns: self.max_turns,
                        prompt: prompt.to_string(),
                    })
                    .await
            }
            None => None,
        };

        let finish_err = |status: &str, msg: String, turns_used: i32| {
            let trace_finish = TraceFinish {
                status: status.to_string(),
                turns_used,
                tool_calls_count: 0,
                served_model: Some(self.model.clone()),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                final_response: None,
                error: Some(msg.clone()),
            };
            (AgentPostResult::err(msg), trace_finish)
        };

        if (self.is_root)() {
            let (res, tf) = finish_err(
                "failed",
                "[INFRA] Hermes Agent must not run as root: the turn is unattended with no approval prompts. Run the worker as a non-root user (the unit is User=pr-agent); do not work around this by running the driver as root.".to_string(),
                0,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let root = match &self.root {
            Some(root) => root.clone(),
            None => match resolve_root() {
                Ok(root) => root,
                Err(error) => {
                    let (res, tf) = finish_err("failed", error, 0);
                    self.trace_finish(run_id, tf).await;
                    return res;
                }
            },
        };

        let python = match &self.python {
            Some(python) => python.clone(),
            None => match first_existing_python(&root) {
                Some(python) => python,
                None => {
                    let (res, tf) = finish_err(
                        "failed",
                        format!(
                            "[INFRA] No Python interpreter for the Hermes install at {root}. Expected the install's own venv interpreter or a system python3 that can import run_agent."
                        ),
                        0,
                    );
                    self.trace_finish(run_id, tf).await;
                    return res;
                }
            },
        };

        let api_key = self
            .api_key
            .clone()
            .or_else(|| env_nonempty(&["PR_AGENT_HERMES_API_KEY", "PR_AGENT_AGENT_API_KEY"]))
            .unwrap_or_default();
        if api_key.is_empty() {
            let (res, tf) = finish_err(
                "failed",
                "[INFRA] no Hermes credential in the worker environment. Expected PR_AGENT_HERMES_API_KEY from Bitwarden (pr_agent_hermes_api_key).".to_string(),
                0,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let stem = format!("{}-{}-{}-{}", label, std::process::id(), stamp, seq);
        let scratch = Path::new(&workdir)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let spec_path = scratch.join(format!("{stem}.spec.json"));
        let result_path = scratch.join(format!("{stem}.result.json"));
        let hermes_home = scratch.join(format!("{stem}.hermes"));

        // The driver is embedded in the binary; stage it beside the run so the
        // deployment never has to install a loose Python file.
        let driver_path = match &self.driver {
            Some(driver) => driver.clone(),
            None => {
                let staged = scratch.join(format!("{stem}.{DRIVER_FILE}"));
                if let Err(err) = fs::write(&staged, DRIVER_SOURCE) {
                    let (res, tf) = finish_err("failed", format!("[INFRA] cannot write the agent driver: {err}"), 0);
                    self.trace_finish(run_id, tf).await;
                    return res;
                }
                staged.to_string_lossy().to_string()
            }
        };
        let cleanup_paths = {
            let mut paths = vec![spec_path.clone(), result_path.clone(), hermes_home.clone()];
            if self.driver.is_none() {
                paths.push(PathBuf::from(&driver_path));
            }
            paths
        };

        let spec = json!({
            "workdir": workdir,
            "prompt": prompt,
            "systemMessage": AGENT_SYSTEM_PROMPT,
            "maxTurns": self.max_turns,
            "model": self.model,
            "baseUrl": self.base_url,
            "resultFile": result_path.to_string_lossy(),
            "toolsets": HERMES_TOOLSETS,
            "installRoot": root,
        });
        if let Err(err) = fs::write(&spec_path, spec.to_string()) {
            cleanup(&cleanup_paths);
            let (res, tf) = finish_err("failed", format!("[INFRA] cannot write the agent spec: {err}"), 0);
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let _permit = match self.semaphore.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                cleanup(&cleanup_paths);
                let (res, tf) = finish_err(
                    "failed",
                    "[INFRA] Hermes Agent concurrency limiter closed".to_string(),
                    0,
                );
                self.trace_finish(run_id, tf).await;
                return res;
            }
        };

        let argv = vec![
            python.clone(),
            driver_path.clone(),
            spec_path.to_string_lossy().to_string(),
        ];
        let env = build_env(&hermes_home.to_string_lossy(), &api_key);
        let spawn_options = SpawnOptions {
            cwd: Some(workdir.clone()),
            timeout_ms: Some(timeout * 1000),
            env: Some(env),
        };
        let spawner = self.spawn.clone();
        let spawn_outcome = tokio::task::spawn_blocking(move || match spawner {
            Some(spawn) => Ok(spawn(&argv, &spawn_options)),
            None => spawn_sync_compat(&argv, &spawn_options),
        })
        .await;
        let result = match spawn_outcome {
            Ok(Ok(result)) => result,
            Ok(Err(err)) => {
                cleanup(&cleanup_paths);
                let (res, tf) = finish_err("failed", format!("[INFRA] failed to launch {python}: {err}"), 0);
                self.trace_finish(run_id, tf).await;
                return res;
            }
            Err(err) => {
                cleanup(&cleanup_paths);
                let (res, tf) = finish_err("failed", format!("[INFRA] failed to join {python} task: {err}"), 0);
                self.trace_finish(run_id, tf).await;
                return res;
            }
        };

        let output = format!("{}{}", result.stdout, result.stderr).trim().to_string();
        if result.exited_due_to_timeout {
            cleanup(&cleanup_paths);
            let (res, tf) = finish_err(
                "timed_out",
                format!("[INFRA] Hermes Agent timed out after {timeout}s"),
                0,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let driver_result = read_result(&result_path);
        cleanup(&cleanup_paths);

        let Some(driver_result) = driver_result else {
            let detail: String = output.replace('\n', " ").chars().take(DETAIL_HEAD).collect();
            let why = if result.code == 0 {
                "wrote no result".to_string()
            } else {
                format!("exited {}", result.code)
            };
            let shown = if detail.is_empty() {
                "(no output)".to_string()
            } else {
                detail
            };
            let (res, tf) = finish_err("failed", format!("[INFRA] Hermes Agent driver {why}: {shown}"), 0);
            self.trace_finish(run_id, tf).await;
            return res;
        };

        let turns_used = driver_result.get("apiCalls").and_then(|v| v.as_i64()).unwrap_or(0) as i32;

        if !driver_result.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            let raw = driver_result
                .get("error")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or(output);
            let detail: String = raw.replace('\n', " ").chars().take(DETAIL_HEAD).collect();
            let (res, tf) = finish_err(
                "failed",
                format!("[INFRA] Hermes Agent could not run: {detail}"),
                turns_used,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let error_text = driver_result.get("error").and_then(|v| v.as_str()).unwrap_or("");
        if driver_result.get("failureReason").and_then(|v| v.as_str()) == Some("auth")
            || AUTH_ERR_RE.is_match(error_text)
        {
            let (res, tf) = finish_err(
                "failed",
                "[INFRA] Hermes Agent is not authenticated (the provider rejected PR_AGENT_HERMES_API_KEY). Set pr_agent_hermes_api_key in Bitwarden.".to_string(),
                turns_used,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let turn_exit = driver_result
            .get("turnExitReason")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if turn_exit.starts_with("max_iterations_reached") {
            let raw = driver_result
                .get("finalResponse")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let detail: String = collapse_ws(raw).chars().take(DETAIL_HEAD).collect();
            let (res, tf) = finish_err(
                "budget_exhausted",
                format!(
                    "[INFRA] Hermes Agent reached its {}-turn budget: {detail}",
                    self.max_turns
                ),
                turns_used,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let failed = driver_result.get("failed").and_then(|v| v.as_bool()).unwrap_or(false);
        let interrupted = driver_result
            .get("interrupted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let partial = driver_result.get("partial").and_then(|v| v.as_bool()).unwrap_or(false);
        if failed || interrupted || partial {
            let why = driver_result
                .get("error")
                .and_then(|v| v.as_str())
                .or_else(|| driver_result.get("failureReason").and_then(|v| v.as_str()))
                .or_else(|| driver_result.get("turnExitReason").and_then(|v| v.as_str()))
                .unwrap_or("turn failed");
            let detail: String = why.replace('\n', " ").chars().take(DETAIL_HEAD).collect();
            let (res, tf) = finish_err(
                "failed",
                format!("[INFRA] Hermes Agent turn failed: {detail}"),
                turns_used,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        if !driver_result
            .get("completed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let raw = driver_result
                .get("finalResponse")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or(output);
            let detail: String = collapse_ws(&raw).chars().take(DETAIL_HEAD).collect();
            let shown = if detail.is_empty() {
                "(no output)".to_string()
            } else {
                detail
            };
            let (res, tf) = finish_err(
                "failed",
                format!("[INFRA] Hermes Agent turn did not complete: {shown}"),
                turns_used,
            );
            self.trace_finish(run_id, tf).await;
            return res;
        }

        let said = driver_result
            .get("finalResponse")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let chars: Vec<char> = said.chars().collect();
        let tail: String = if chars.len() > SNIPPET_TAIL {
            chars[chars.len() - SNIPPET_TAIL..].iter().collect()
        } else {
            said.to_string()
        };
        self.trace_finish(
            run_id,
            TraceFinish {
                status: "success".to_string(),
                turns_used,
                tool_calls_count: 0,
                served_model: Some(self.model.clone()),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                final_response: if said.is_empty() { None } else { Some(said.to_string()) },
                error: None,
            },
        )
        .await;
        AgentPostResult {
            ok: true,
            snippet: collapse_ws(&tail),
            final_response: said.to_string(),
        }
    }
}

fn default_is_root() -> bool {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("Uid:")
                    .and_then(|rest| rest.split_whitespace().next())
                    .map(|uid| uid == "0")
            })
        })
        .unwrap_or(false)
}

fn collapse_ws(text: &str) -> String {
    WS_RE.replace_all(text, " ").to_string()
}

fn build_env(hermes_home: &str, api_key: &str) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = HashMap::new();
    for key in ALLOWED_INHERITED_ENV {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_string(), value);
        }
    }
    env.insert(
        "PATH".to_string(),
        "/opt/node/bin:/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin".to_string(),
    );
    env.insert(
        "HOME".to_string(),
        std::env::var("HOME").unwrap_or_else(|_| "/var/lib/pr-agent-server".to_string()),
    );
    env.insert("SHELL".to_string(), "/bin/sh".to_string());
    env.insert("CI".to_string(), "1".to_string());
    env.insert("NO_COLOR".to_string(), "1".to_string());
    env.insert("TERM".to_string(), "dumb".to_string());
    env.insert("PR_AGENT_HERMES_API_KEY".to_string(), api_key.to_string());
    env.insert("HERMES_HOME".to_string(), hermes_home.to_string());
    for key in NOTIFY_ENV_VARS {
        env.remove(key);
    }
    env.remove("PR_AGENT_KEY_PATH");
    env
}

fn resolve_root() -> Result<String, String> {
    if let Ok(explicit) = std::env::var("PR_AGENT_HERMES_ROOT")
        && !explicit.is_empty()
    {
        if is_readable_file(&Path::new(&explicit).join("run_agent.py")) {
            return Ok(explicit);
        }
        return Err(format!(
            "[INFRA] PR_AGENT_HERMES_ROOT is set to {explicit}, but it does not contain a readable run_agent.py. It must point at the Hermes install root (the checkout holding run_agent.py), not the launcher script."
        ));
    }
    for candidate in HERMES_ROOT_CANDIDATES {
        if is_readable_file(&Path::new(candidate).join("run_agent.py")) {
            return Ok(candidate.to_string());
        }
    }
    Err(format!(
        "[INFRA] Hermes Agent install not found (looked in {}). The worker runs as a user that cannot read /home/code, so the install must be readable by it (set PR_AGENT_HERMES_ROOT to point elsewhere).",
        HERMES_ROOT_CANDIDATES.join(", ")
    ))
}

fn is_readable_file(path: &Path) -> bool {
    fs::File::open(path).is_ok()
}

fn first_existing_python(root: &str) -> Option<String> {
    let candidates = [
        Path::new(root).join(".venv/bin/python"),
        Path::new(root).join(".venv/bin/python3"),
        Path::new(root).join("venv/bin/python3"),
        PathBuf::from("/usr/bin/python3"),
    ];
    for candidate in candidates {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&candidate)
            && meta.permissions().mode() & 0o111 != 0
        {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

fn read_result(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    if parsed.is_object() { Some(parsed) } else { None }
}

fn cleanup(paths: &[PathBuf]) {
    for path in paths {
        if path.is_dir() {
            let _ = fs::remove_dir_all(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}
