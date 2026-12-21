use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::proc::{ProcResult, SpawnOptions, spawn_sync_compat};

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

/// Where the Hermes install root is expected, in priority order.
pub const HERMES_ROOT_CANDIDATES: [&str; 3] = [
    "/opt/hermes/hermes-agent",
    "/home/code/.hermes/hermes-agent",
    "/usr/local/lib/hermes-agent",
];

pub const DRIVER_FILE: &str = "hermes-driver.py";
pub const DEFAULT_HERMES_BASE_URL: &str = "https://9router.asepharyana.my.id/v1";
pub const DEFAULT_HERMES_MODEL: &str = "claude-sonnet-5-5";
pub const AI_FIX_MAX_TURNS: u64 = 100;
pub const SYNC_AGENT_TIMEOUT: u64 = 3600;
pub const AI_FIX_TIMEOUT: u64 = 1800;
pub const DEFAULT_HERMES_CONCURRENCY: usize = 4;
pub const SNIPPET_TAIL: usize = 400;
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
    pub timeout_sec: Option<u64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PostResult {
    pub ok: bool,
    pub snippet: String,
}

impl PostResult {
    fn err(snippet: impl Into<String>) -> Self {
        Self {
            ok: false,
            snippet: snippet.into(),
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
    pub spawn: Option<std::sync::Arc<Spawner>>,
    pub timeout_sec: Option<u64>,
    pub max_turns: Option<u64>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub is_root: Option<std::sync::Arc<RootCheck>>,
    pub max_concurrency: Option<usize>,
}

pub struct AgentClient {
    python: Option<String>,
    root: Option<String>,
    driver: Option<String>,
    spawn: Option<std::sync::Arc<Spawner>>,
    timeout_sec: u64,
    max_turns: u64,
    model: String,
    base_url: String,
    is_root: std::sync::Arc<RootCheck>,
    semaphore: std::sync::Arc<Semaphore>,
}

impl Default for AgentClient {
    fn default() -> Self {
        Self::new(AgentClientOptions::default())
    }
}

fn env_concurrency(var: &str, default: usize) -> usize {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

impl AgentClient {
    pub fn new(opts: AgentClientOptions) -> Self {
        let max_concurrency = opts
            .max_concurrency
            .filter(|&n| n > 0)
            .unwrap_or_else(|| env_concurrency("PR_AGENT_HERMES_CONCURRENCY", DEFAULT_HERMES_CONCURRENCY));
        Self {
            python: opts.python,
            root: opts.root,
            driver: opts.driver,
            spawn: opts.spawn,
            timeout_sec: opts.timeout_sec.unwrap_or(SYNC_AGENT_TIMEOUT),
            max_turns: opts.max_turns.unwrap_or(AI_FIX_MAX_TURNS),
            model: opts
                .model
                .or_else(|| std::env::var("PR_AGENT_HERMES_MODEL").ok().filter(|v| !v.is_empty()))
                .unwrap_or_else(|| DEFAULT_HERMES_MODEL.to_string()),
            base_url: opts
                .base_url
                .or_else(|| std::env::var("PR_AGENT_HERMES_BASE_URL").ok().filter(|v| !v.is_empty()))
                .unwrap_or_else(|| DEFAULT_HERMES_BASE_URL.to_string()),
            is_root: opts.is_root.unwrap_or_else(|| std::sync::Arc::new(default_is_root)),
            semaphore: std::sync::Arc::new(Semaphore::new(max_concurrency)),
        }
    }

    /// Upstream-sync entry point: the same driver run with the sync budget.
    pub async fn run_sync(&self, workdir: &str, prompt: &str, label: &str, _fork: &str, _dry: bool) -> PostResult {
        self.post(
            prompt,
            PostOptions {
                workdir: Some(workdir.to_string()),
                label: Some(label.to_string()),
                timeout_sec: Some(SYNC_AGENT_TIMEOUT),
                session_id: None,
            },
        )
        .await
    }

    /// Run one agent turn to completion. Never throws: every caller branches on `ok`.
    pub async fn post(&self, prompt: &str, opts: PostOptions) -> PostResult {
        let workdir = opts.workdir.clone().unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        });
        let timeout = opts.timeout_sec.unwrap_or(self.timeout_sec);

        if opts.workdir.is_some()
            && let Some(label) = &opts.label
        {
            let parent = Path::new(&workdir)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let _ = fs::write(format!("{parent}/{label}.prompt.txt"), prompt);
        }

        if (self.is_root)() {
            return PostResult::err(
                "[INFRA] Hermes Agent must not run as root: the turn is unattended with no approval prompts. Run the worker as a non-root user (the unit is User=pr-agent); do not work around this by running the driver as root.",
            );
        }

        let root = match &self.root {
            Some(root) => root.clone(),
            None => match resolve_root() {
                Ok(root) => root,
                Err(error) => return PostResult::err(error),
            },
        };

        let python = match &self.python {
            Some(python) => python.clone(),
            None => match first_existing_python(&root) {
                Some(python) => python,
                None => {
                    return PostResult::err(format!(
                        "[INFRA] No Python interpreter for the Hermes install at {root}. Expected the install's own venv interpreter or a system python3 that can import run_agent."
                    ));
                }
            },
        };

        let api_key = std::env::var("PR_AGENT_HERMES_API_KEY").unwrap_or_default();
        if api_key.is_empty() {
            return PostResult::err(
                "[INFRA] no Hermes credential in the worker environment. Expected PR_AGENT_HERMES_API_KEY from Bitwarden (pr_agent_hermes_api_key).",
            );
        }

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let stem = format!(
            "{}-{}-{}-{}",
            opts.label.as_deref().unwrap_or("agent"),
            std::process::id(),
            stamp,
            seq
        );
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
                    return PostResult::err(format!("[INFRA] cannot write the agent driver: {err}"));
                }
                staged.to_string_lossy().to_string()
            }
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
            cleanup(&[
                spec_path.clone(),
                result_path.clone(),
                hermes_home.clone(),
                PathBuf::from(&driver_path),
            ]);
            return PostResult::err(format!("[INFRA] cannot write the agent spec: {err}"));
        }

        let _permit = match self.semaphore.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                cleanup(&[spec_path, result_path, hermes_home, PathBuf::from(&driver_path)]);
                return PostResult::err("[INFRA] Hermes Agent concurrency limiter closed");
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
                cleanup(&[
                    spec_path.clone(),
                    result_path.clone(),
                    hermes_home.clone(),
                    PathBuf::from(&driver_path),
                ]);
                return PostResult::err(format!("[INFRA] failed to launch {python}: {err}"));
            }
            Err(err) => {
                cleanup(&[
                    spec_path.clone(),
                    result_path.clone(),
                    hermes_home.clone(),
                    PathBuf::from(&driver_path),
                ]);
                return PostResult::err(format!("[INFRA] failed to join {python} task: {err}"));
            }
        };

        let output = format!("{}{}", result.stdout, result.stderr).trim().to_string();
        if result.exited_due_to_timeout {
            cleanup(&[spec_path, result_path, hermes_home, PathBuf::from(&driver_path)]);
            return PostResult::err(format!("[INFRA] Hermes Agent timed out after {timeout}s"));
        }

        let driver_result = read_result(&result_path);
        cleanup(&[spec_path, result_path, hermes_home, PathBuf::from(&driver_path)]);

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
            return PostResult::err(format!("[INFRA] Hermes Agent driver {why}: {shown}"));
        };

        if !driver_result.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            let raw = driver_result
                .get("error")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or(output);
            let detail: String = raw.replace('\n', " ").chars().take(DETAIL_HEAD).collect();
            return PostResult::err(format!("[INFRA] Hermes Agent could not run: {detail}"));
        }

        let error_text = driver_result.get("error").and_then(|v| v.as_str()).unwrap_or("");
        if driver_result.get("failureReason").and_then(|v| v.as_str()) == Some("auth")
            || Regex::new(r"rejected your API key|API key required")
                .unwrap()
                .is_match(error_text)
        {
            return PostResult::err(
                "[INFRA] Hermes Agent is not authenticated (the provider rejected PR_AGENT_HERMES_API_KEY). Set pr_agent_hermes_api_key in Bitwarden.",
            );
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
            return PostResult::err(format!(
                "[INFRA] Hermes Agent reached its {}-turn budget: {detail}",
                self.max_turns
            ));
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
            return PostResult::err(format!("[INFRA] Hermes Agent turn failed: {detail}"));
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
            return PostResult::err(format!("[INFRA] Hermes Agent turn did not complete: {shown}"));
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
        PostResult {
            ok: true,
            snippet: collapse_ws(&tail),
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
    Regex::new(r"\s+").unwrap().replace_all(text, " ").to_string()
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
