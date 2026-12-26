use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use laravel::ai::{
    self, Agent, ContentPart, InsufficientCredits, Message, Overloaded, ProviderError, RateLimited, Role, Stop, Tool,
    ToolChoice, ToolOutput, Tools,
};
use laravel::config::ai::OpenAiCompatible;
use laravel::process::{OutputKind, Process, ProcessTimedOut};
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::config::pr_agent::{DEFAULT_FALLBACK_MODELS, parse_fallback_models};
use crate::services::llm::{ToolChatError, no_temperature_model, warn_on_model_substitution};
use crate::worker::git::redact_credentials;

pub const DEFAULT_AGENT_BASE_URL: &str = "https://9router.asepharyana.my.id/v1";
pub const DEFAULT_AGENT_MODEL: &str = "claude-sonnet-5-5";
pub const AI_FIX_MAX_TURNS: u64 = 100;
pub const SYNC_AGENT_TIMEOUT: u64 = 3600;
pub const AI_FIX_TIMEOUT: u64 = 1800;
pub const DEFAULT_AGENT_CONCURRENCY: usize = 4;
pub const DEFAULT_CMD_TIMEOUT_SEC: u64 = 180;
pub const MAX_CMD_TIMEOUT_SEC: u64 = 600;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 20 * 1024;
pub const DEFAULT_MAX_CONTEXT_BYTES: usize = 120 * 1024;
pub const DEFAULT_REQUEST_RETRIES: usize = 5;
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 1000;
pub const MAX_RETRY_BACKOFF_MS: u64 = 30_000;
pub const DEFAULT_PER_REQUEST_TIMEOUT_SEC: u64 = 300;
pub const SNIPPET_TAIL: usize = 400;
pub const TOOL_NAME: &str = "terminal";

const DETAIL_HEAD: usize = 300;
const CMD_PREVIEW_CHARS: usize = 160;
const MIN_RECENT_TOOL_MESSAGES: usize = 2;

pub const NOTIFY_ENV_VARS: [&str; 3] = [
    "DISCORD_WEBHOOK_URL",
    "DISCORD_ALERT_WEBHOOK_URL",
    "PR_AGENT_NOTIFY_URL",
];

const SECRET_ENV_VARS: [&str; 12] = [
    "PR_AGENT_AGENT_API_KEY",
    "PR_AGENT_HERMES_API_KEY",
    "OMNIROUTE_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITHUB_WEBHOOK_SECRET",
    "PR_AGENT_WEBHOOK_SECRET",
    "PR_AGENT_KEY_PATH",
    "PRIVATE_KEY_PATH",
    "DATABASE_URL",
];

/// System boundary telling the agent it only has a stateless `terminal` tool and must not push.
pub const AGENT_SYSTEM_PROMPT: &str = "You are an autonomous coding agent inside a git worktree. You have only one tool: terminal (a stateless /bin/sh -c command starting in the worktree root on every call). Use it to inspect files, make minimal edits (e.g. heredocs), run git commands and checks, and commit your work. Work ONLY inside the current working directory. Do NOT push.";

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

impl PostResult {
    fn err(snippet: impl Into<String>) -> Self {
        Self {
            ok: false,
            snippet: snippet.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TerminalRequest {
    pub command: String,
    pub workdir: String,
    pub env: HashMap<String, String>,
    pub timeout_sec: u64,
    pub max_output_bytes: usize,
}

#[derive(Debug, Clone, Default)]
pub struct TerminalOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated_bytes: usize,
}

pub type TerminalRunner = dyn Fn(TerminalRequest) -> Pin<Box<dyn Future<Output = TerminalOutput> + Send>> + Send + Sync;
pub type RootCheck = dyn Fn() -> bool + Send + Sync;

#[derive(Default)]
pub struct AgentClientOptions {
    pub terminal: Option<Arc<TerminalRunner>>,
    pub timeout_sec: Option<u64>,
    pub cmd_timeout_sec: Option<u64>,
    pub max_output_bytes: Option<usize>,
    pub max_context_bytes: Option<usize>,
    pub max_turns: Option<u64>,
    pub model: Option<String>,
    pub fallback_models: Option<Vec<String>>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub is_root: Option<Arc<RootCheck>>,
    pub max_concurrency: Option<usize>,
    pub request_retries: Option<usize>,
    pub per_request_timeout_sec: Option<u64>,
    pub retry_backoff_base_ms: Option<u64>,
    pub trace: Option<Arc<dyn AgentTraceSink>>,
}

pub struct AgentClient {
    terminal: Option<Arc<TerminalRunner>>,
    timeout_sec: u64,
    cmd_timeout_sec: u64,
    per_request_timeout_sec: u64,
    max_output_bytes: usize,
    max_context_bytes: usize,
    max_turns: u64,
    model: String,
    fallback_models: Vec<String>,
    base_url: String,
    api_key: Option<String>,
    is_root: Arc<RootCheck>,
    semaphore: Arc<Semaphore>,
    request_retries: usize,
    retry_backoff_base_ms: u64,
    trace: Option<Arc<dyn AgentTraceSink>>,
}

impl Default for AgentClient {
    fn default() -> Self {
        Self::new(AgentClientOptions::default())
    }
}

pub fn terminal_tool_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": TOOL_NAME,
            "description": "Execute a shell command in the repository worktree using POSIX /bin/sh -c (NOT bash — no PIPESTATUS, [[ ]], or source). Stdin is closed. Each call starts fresh in the worktree root (cd does not persist). Chain related commands with && or ; to minimize turns.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command to execute via /bin/sh -c."
                    },
                    "timeout_sec": {
                        "type": "integer",
                        "description": "Optional timeout in seconds for this command (clamped to server limit and remaining turn budget)."
                    }
                },
                "required": ["command"]
            }
        }
    })
}

fn env_nonempty(keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
}

fn env_usize(keys: &[&str], default: usize) -> usize {
    keys.iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|&n| n > 0)
        })
        .unwrap_or(default)
}

fn env_u64(keys: &[&str], default: u64) -> u64 {
    keys.iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|&n| n > 0)
        })
        .unwrap_or(default)
}

pub fn runtime_summary() -> AgentRuntimeSummary {
    let base_url = env_nonempty(&["PR_AGENT_AGENT_BASE_URL", "PR_AGENT_HERMES_BASE_URL", "OPENAI_API_BASE"])
        .unwrap_or_else(|| DEFAULT_AGENT_BASE_URL.to_string());
    let model = env_nonempty(&["PR_AGENT_AGENT_MODEL", "PR_AGENT_HERMES_MODEL", "PR_AGENT_MODEL"])
        .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string());
    let max_concurrency = env_usize(
        &["PR_AGENT_AGENT_CONCURRENCY", "PR_AGENT_HERMES_CONCURRENCY"],
        DEFAULT_AGENT_CONCURRENCY,
    );
    let cmd_timeout_sec =
        env_u64(&["PR_AGENT_AGENT_CMD_TIMEOUT_SEC"], DEFAULT_CMD_TIMEOUT_SEC).min(MAX_CMD_TIMEOUT_SEC);
    let request_retries = env_usize(&["PR_AGENT_AGENT_REQUEST_RETRIES"], DEFAULT_REQUEST_RETRIES);
    let per_request_timeout_sec = env_u64(&["PR_AGENT_AGENT_REQUEST_TIMEOUT_SEC"], DEFAULT_PER_REQUEST_TIMEOUT_SEC);
    let max_output_bytes = env_usize(&["PR_AGENT_AGENT_MAX_OUTPUT_BYTES"], DEFAULT_MAX_OUTPUT_BYTES);
    let max_context_bytes = env_usize(&["PR_AGENT_AGENT_MAX_CONTEXT_BYTES"], DEFAULT_MAX_CONTEXT_BYTES);
    AgentRuntimeSummary {
        mode: "internal",
        tools: vec![TOOL_NAME],
        model,
        base_url: redact_credentials(&base_url),
        max_turns: AI_FIX_MAX_TURNS,
        ai_fix_timeout_sec: AI_FIX_TIMEOUT,
        sync_timeout_sec: SYNC_AGENT_TIMEOUT,
        cmd_timeout_sec,
        max_output_bytes,
        max_context_bytes,
        max_concurrency,
        request_retries,
        per_request_timeout_sec,
        credential_configured: env_nonempty(&["PR_AGENT_AGENT_API_KEY", "PR_AGENT_HERMES_API_KEY"]).is_some(),
    }
}

impl AgentClient {
    pub fn new(opts: AgentClientOptions) -> Self {
        let max_concurrency = opts.max_concurrency.filter(|&n| n > 0).unwrap_or_else(|| {
            env_usize(
                &["PR_AGENT_AGENT_CONCURRENCY", "PR_AGENT_HERMES_CONCURRENCY"],
                DEFAULT_AGENT_CONCURRENCY,
            )
        });
        let cmd_timeout_sec = opts
            .cmd_timeout_sec
            .filter(|&n| n > 0)
            .unwrap_or_else(|| env_u64(&["PR_AGENT_AGENT_CMD_TIMEOUT_SEC"], DEFAULT_CMD_TIMEOUT_SEC))
            .min(MAX_CMD_TIMEOUT_SEC);
        let per_request_timeout_sec = opts
            .per_request_timeout_sec
            .filter(|&n| n > 0)
            .unwrap_or_else(|| env_u64(&["PR_AGENT_AGENT_REQUEST_TIMEOUT_SEC"], DEFAULT_PER_REQUEST_TIMEOUT_SEC));
        let request_retries = opts
            .request_retries
            .unwrap_or_else(|| env_usize(&["PR_AGENT_AGENT_REQUEST_RETRIES"], DEFAULT_REQUEST_RETRIES));
        Self {
            terminal: opts.terminal,
            timeout_sec: opts.timeout_sec.unwrap_or(SYNC_AGENT_TIMEOUT),
            cmd_timeout_sec,
            per_request_timeout_sec,
            max_output_bytes: opts
                .max_output_bytes
                .filter(|&n| n > 0)
                .unwrap_or_else(|| env_usize(&["PR_AGENT_AGENT_MAX_OUTPUT_BYTES"], DEFAULT_MAX_OUTPUT_BYTES)),
            max_context_bytes: opts
                .max_context_bytes
                .filter(|&n| n > 0)
                .unwrap_or_else(|| env_usize(&["PR_AGENT_AGENT_MAX_CONTEXT_BYTES"], DEFAULT_MAX_CONTEXT_BYTES)),
            max_turns: opts.max_turns.unwrap_or(AI_FIX_MAX_TURNS),
            model: opts
                .model
                .or_else(|| env_nonempty(&["PR_AGENT_AGENT_MODEL", "PR_AGENT_HERMES_MODEL", "PR_AGENT_MODEL"]))
                .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string()),
            fallback_models: opts.fallback_models.unwrap_or_else(|| {
                match env_nonempty(&["PR_AGENT_AGENT_FALLBACK_MODELS", "PR_AGENT_FALLBACK_MODELS"]) {
                    Some(raw) => parse_fallback_models(&raw),
                    None => DEFAULT_FALLBACK_MODELS.iter().map(|m| (*m).to_string()).collect(),
                }
            }),
            base_url: opts
                .base_url
                .or_else(|| env_nonempty(&["PR_AGENT_AGENT_BASE_URL", "PR_AGENT_HERMES_BASE_URL", "OPENAI_API_BASE"]))
                .unwrap_or_else(|| DEFAULT_AGENT_BASE_URL.to_string()),
            api_key: opts.api_key,
            is_root: opts.is_root.unwrap_or_else(|| Arc::new(default_is_root)),
            semaphore: Arc::new(Semaphore::new(max_concurrency)),
            request_retries,
            retry_backoff_base_ms: opts.retry_backoff_base_ms.unwrap_or(DEFAULT_RETRY_BACKOFF_MS),
            trace: opts.trace,
        }
    }

    /// Upstream-sync entry point: the same agent loop run with the sync budget.
    pub async fn run_sync(&self, workdir: &str, prompt: &str, label: &str, fork: &str, _dry: bool) -> PostResult {
        self.post(
            prompt,
            PostOptions {
                workdir: Some(workdir.to_string()),
                label: Some(label.to_string()),
                repo: (!fork.is_empty()).then(|| fork.to_string()),
                pr: None,
                timeout_sec: Some(SYNC_AGENT_TIMEOUT),
                session_id: None,
            },
        )
        .await
    }

    /// Run one autonomous agent turn to completion. Never throws: every caller branches on `ok`.
    pub async fn post(&self, prompt: &str, opts: PostOptions) -> PostResult {
        let workdir = opts.workdir.clone().unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        });
        let timeout_sec = opts.timeout_sec.unwrap_or(self.timeout_sec);
        let label = opts.label.as_deref().unwrap_or("agent");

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
                "[INFRA] Internal agent must not run as root: the turn is unattended with no approval prompts. Run the worker as a non-root user (the unit is User=pr-agent); do not work around this by running as root.",
            );
        }

        let api_key = self
            .api_key
            .clone()
            .filter(|k| !k.trim().is_empty())
            .or_else(|| env_nonempty(&["PR_AGENT_AGENT_API_KEY", "PR_AGENT_HERMES_API_KEY"]))
            .unwrap_or_default();
        if api_key.is_empty() {
            return PostResult::err(
                "[INFRA] no agent credential in the worker environment. Expected PR_AGENT_AGENT_API_KEY or PR_AGENT_HERMES_API_KEY from Bitwarden (pr_agent_hermes_api_key).",
            );
        }

        let _permit = match self.semaphore.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => return PostResult::err("[INFRA] Internal agent concurrency limiter closed"),
        };

        let deadline = Instant::now() + Duration::from_secs(timeout_sec);
        let mut messages = vec![Message::user(prompt.to_string())];
        let mut last_text = String::new();
        let mut active_model = self.model.clone();
        let mut trace_seq: i32 = 0;
        let mut turns_used: i32 = 0;
        let mut tool_calls_count: i32 = 0;
        let mut prompt_tokens_total: i64 = 0;
        let mut completion_tokens_total: i64 = 0;
        let mut total_tokens_total: i64 = 0;
        let mut served_model_last: Option<String> = None;

        let run_id = match &self.trace {
            Some(sink) => {
                sink.start(TraceStart {
                    label: label.to_string(),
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

        for turn in 1..=self.max_turns {
            if Instant::now() >= deadline {
                let msg = format!("[INFRA] Internal agent timed out after {timeout_sec}s");
                self.trace_finish(
                    run_id,
                    "timed_out",
                    turns_used,
                    tool_calls_count,
                    served_model_last.as_deref(),
                    prompt_tokens_total,
                    completion_tokens_total,
                    total_tokens_total,
                    None,
                    Some(&msg),
                )
                .await;
                return PostResult::err(msg);
            }

            trim_context_messages(&mut messages, self.max_context_bytes);
            let tool_executions: Arc<Mutex<Vec<(String, ToolExecution)>>> = Arc::new(Mutex::new(Vec::new()));
            let deadline_hit = Arc::new(AtomicBool::new(false));

            let response = match self
                .request_turn(
                    &api_key,
                    &mut active_model,
                    &messages,
                    &workdir,
                    label,
                    turn,
                    deadline,
                    run_id,
                    &mut trace_seq,
                    Arc::clone(&tool_executions),
                    Arc::clone(&deadline_hit),
                )
                .await
            {
                Ok(Some(res)) => res,
                Ok(None) | Err(_) if deadline_hit.load(Ordering::Relaxed) => {
                    let msg = format!("[INFRA] Internal agent timed out after {timeout_sec}s");
                    self.trace_finish(
                        run_id,
                        "timed_out",
                        turns_used,
                        tool_calls_count,
                        served_model_last.as_deref(),
                        prompt_tokens_total,
                        completion_tokens_total,
                        total_tokens_total,
                        None,
                        Some(&msg),
                    )
                    .await;
                    return PostResult::err(msg);
                }
                Ok(None) => {
                    let msg = format!("[INFRA] Internal agent timed out after {timeout_sec}s");
                    self.trace_finish(
                        run_id,
                        "timed_out",
                        turns_used,
                        tool_calls_count,
                        served_model_last.as_deref(),
                        prompt_tokens_total,
                        completion_tokens_total,
                        total_tokens_total,
                        None,
                        Some(&msg),
                    )
                    .await;
                    return PostResult::err(msg);
                }
                Err(err) if err.is_auth() => {
                    let msg = "[INFRA] Internal agent is not authenticated (the provider rejected PR_AGENT_AGENT_API_KEY / PR_AGENT_HERMES_API_KEY). Set pr_agent_hermes_api_key in Bitwarden.";
                    self.trace_finish(
                        run_id,
                        "failed",
                        turns_used,
                        tool_calls_count,
                        served_model_last.as_deref(),
                        prompt_tokens_total,
                        completion_tokens_total,
                        total_tokens_total,
                        None,
                        Some(msg),
                    )
                    .await;
                    return PostResult::err(msg);
                }
                Err(err) => {
                    let detail = truncate_chars(&collapse_ws(&redact_credentials(&err.message)), DETAIL_HEAD);
                    let msg = format!("[INFRA] Internal agent turn failed: {detail}");
                    self.trace_finish(
                        run_id,
                        "failed",
                        turns_used,
                        tool_calls_count,
                        served_model_last.as_deref(),
                        prompt_tokens_total,
                        completion_tokens_total,
                        total_tokens_total,
                        None,
                        Some(&msg),
                    )
                    .await;
                    return PostResult::err(msg);
                }
            };

            turns_used = turn as i32;
            let step = response.steps.first();
            let step_usage = step.map(|s| s.usage.clone()).unwrap_or_default();
            let step_tool_calls = step.map(|s| s.tool_calls.as_slice()).unwrap_or(&[]);
            let finish_reason = step
                .map(|s| s.raw_finish_reason.as_deref().unwrap_or_default())
                .unwrap_or_default();
            prompt_tokens_total += step_usage.input_tokens as i64;
            completion_tokens_total += step_usage.output_tokens as i64;
            total_tokens_total += step_usage.total_tokens() as i64;
            if !response.model.is_empty() {
                served_model_last = Some(response.model.clone());
            }

            tracing::debug!(
                label,
                turn,
                model = %self.model,
                served_model = response.model,
                tool_calls = step_tool_calls.len(),
                finish_reason = %finish_reason,
                prompt_tokens = step_usage.input_tokens,
                completion_tokens = step_usage.output_tokens,
                "agent turn completed"
            );

            if !response.text.is_empty() {
                last_text = response.text.clone();
            }

            if let Some(sink) = &self.trace
                && let Some(id) = run_id
            {
                if !response.text.trim().is_empty() || !step_tool_calls.is_empty() {
                    trace_seq += 1;
                    let note = if response.text.trim().is_empty() {
                        Some(format!("Requested {} tool call(s).", step_tool_calls.len()))
                    } else {
                        Some(response.text.clone())
                    };
                    sink.record_step(
                        id,
                        TraceStep {
                            seq: trace_seq,
                            turn: turns_used,
                            step_type: "assistant".to_string(),
                            tool_call_id: None,
                            tool_name: None,
                            command: None,
                            content: note,
                            exit_code: None,
                            timed_out: false,
                            truncated_bytes: 0,
                            duration_ms: None,
                            prompt_tokens: Some(step_usage.input_tokens as i32),
                            completion_tokens: Some(step_usage.output_tokens as i32),
                        },
                    )
                    .await;
                }
            }

            let executions = std::mem::take(&mut *tool_executions.lock().unwrap_or_else(|e| e.into_inner()));
            for (call_id, exec) in executions {
                tool_calls_count += 1;
                if let Some(sink) = &self.trace
                    && let Some(id) = run_id
                {
                    trace_seq += 1;
                    sink.record_step(
                        id,
                        TraceStep {
                            seq: trace_seq,
                            turn: turns_used,
                            step_type: exec.step_type.to_string(),
                            tool_call_id: Some(call_id),
                            tool_name: Some(TOOL_NAME.to_string()),
                            command: exec.command.clone(),
                            content: Some(exec.content.clone()),
                            exit_code: exec.exit_code,
                            timed_out: exec.timed_out,
                            truncated_bytes: exec.truncated_bytes as i32,
                            duration_ms: exec.duration_ms.map(|ms| ms as i32),
                            prompt_tokens: None,
                            completion_tokens: None,
                        },
                    )
                    .await;
                }
            }

            if let Some(sink) = &self.trace
                && let Some(id) = run_id
            {
                sink.update_progress(
                    id,
                    TraceProgress {
                        turns_used,
                        tool_calls_count,
                        served_model: served_model_last.clone(),
                        prompt_tokens: prompt_tokens_total,
                        completion_tokens: completion_tokens_total,
                        total_tokens: total_tokens_total,
                    },
                )
                .await;
            }

            if step_tool_calls.is_empty() {
                if finish_reason == "length" && response.text.trim().is_empty() {
                    let msg = "[INFRA] Internal agent turn failed: truncated response";
                    self.trace_finish(
                        run_id,
                        "failed",
                        turns_used,
                        tool_calls_count,
                        served_model_last.as_deref(),
                        prompt_tokens_total,
                        completion_tokens_total,
                        total_tokens_total,
                        None,
                        Some(msg),
                    )
                    .await;
                    return PostResult::err(msg);
                }
                let tail = tail_chars(&response.text, SNIPPET_TAIL);
                self.trace_finish(
                    run_id,
                    "success",
                    turns_used,
                    tool_calls_count,
                    served_model_last.as_deref(),
                    prompt_tokens_total,
                    completion_tokens_total,
                    total_tokens_total,
                    Some(&response.text),
                    None,
                )
                .await;
                return PostResult {
                    ok: true,
                    snippet: collapse_ws(&tail),
                };
            }

            messages = response.messages;
            expand_unknown_tool_errors(&mut messages);
        }

        let detail = truncate_chars(&collapse_ws(&last_text), DETAIL_HEAD);
        let msg = format!(
            "[INFRA] Internal agent reached its {}-turn budget: {detail}",
            self.max_turns
        );
        self.trace_finish(
            run_id,
            "budget_exhausted",
            turns_used,
            tool_calls_count,
            served_model_last.as_deref(),
            prompt_tokens_total,
            completion_tokens_total,
            total_tokens_total,
            (!last_text.is_empty()).then_some(last_text.as_str()),
            Some(&msg),
        )
        .await;
        PostResult::err(msg)
    }

    async fn trace_finish(
        &self,
        run_id: Option<i64>,
        status: &str,
        turns_used: i32,
        tool_calls_count: i32,
        served_model: Option<&str>,
        prompt_tokens: i64,
        completion_tokens: i64,
        total_tokens: i64,
        final_response: Option<&str>,
        error: Option<&str>,
    ) {
        if let Some(sink) = &self.trace
            && let Some(id) = run_id
        {
            sink.finish(
                id,
                TraceFinish {
                    status: status.to_string(),
                    turns_used,
                    tool_calls_count,
                    served_model: served_model.map(str::to_string),
                    prompt_tokens,
                    completion_tokens,
                    total_tokens,
                    final_response: final_response.map(str::to_string),
                    error: error.map(str::to_string),
                },
            )
            .await;
        }
    }

    fn model_candidates(&self, active_model: &str) -> Vec<String> {
        let mut models = Vec::with_capacity(1 + self.fallback_models.len());
        let mut push_unique = |candidate: &str| {
            let trimmed = candidate.trim();
            if !trimmed.is_empty() && !models.iter().any(|m| m == trimmed) {
                models.push(trimmed.to_string());
            }
        };
        push_unique(active_model);
        push_unique(&self.model);
        for fb in &self.fallback_models {
            push_unique(fb);
        }
        models
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_turn(
        &self,
        api_key: &str,
        active_model: &mut String,
        messages: &[Message],
        workdir: &str,
        label: &str,
        turn: u64,
        deadline: Instant,
        run_id: Option<i64>,
        trace_seq: &mut i32,
        tool_executions: Arc<Mutex<Vec<(String, ToolExecution)>>>,
        deadline_hit: Arc<AtomicBool>,
    ) -> Result<Option<ai::Response>, ToolChatError> {
        let candidates = self.model_candidates(active_model);
        let mut last_err = ToolChatError {
            status: None,
            message: "unknown".to_string(),
        };
        let sdk_provider = OpenAiCompatible::new(&self.base_url).api_key(api_key);
        let per_request = Duration::from_secs(self.per_request_timeout_sec.max(1));

        for (model_idx, model) in candidates.iter().enumerate() {
            for attempt in 0..=self.request_retries {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Ok(None);
                };
                if remaining.is_zero() {
                    return Ok(None);
                }

                let agent = InternalCodingAgent {
                    workdir: workdir.to_string(),
                    terminal: self.terminal.clone(),
                    cmd_timeout_sec: self.cmd_timeout_sec,
                    max_output_bytes: self.max_output_bytes,
                    deadline,
                    label: label.to_string(),
                    turn,
                    tool_executions: Arc::clone(&tool_executions),
                    deadline_hit: Arc::clone(&deadline_hit),
                };
                let mut prompt = agent
                    .with_messages(messages.to_vec())
                    .provider(sdk_provider.clone())
                    .model(model.as_str())
                    .max_steps(2)
                    .stop_when(Stop::after_steps(1))
                    .tool_choice(ToolChoice::Auto)
                    .tool_call_concurrency(1)
                    .repair_unknown_tools(true)
                    .timeout(remaining)
                    .prepare_step(move |mut step| async move {
                        step.remaining_timeout = Some(step.remaining_timeout.unwrap_or(remaining).min(per_request));
                        Ok(step)
                    });
                if !no_temperature_model(model) {
                    prompt = prompt.temperature(0.2);
                }

                let call = async { prompt.await };
                match tokio::time::timeout(remaining, call).await {
                    Err(_) => return Ok(None),
                    Ok(Ok(res)) => {
                        if active_model.as_str() != model.as_str() {
                            *active_model = model.clone();
                        }
                        warn_on_model_substitution(model, Some(&res.model));
                        return Ok(Some(res));
                    }
                    Ok(Err(raw_err)) => {
                        let err = sdk_error(&raw_err);
                        if deadline_hit.load(Ordering::Relaxed) {
                            return Err(err);
                        }
                        if !sdk_is_transient(&raw_err, &err) {
                            return Err(err);
                        }
                        let detail = truncate_chars(&collapse_ws(&redact_credentials(&err.message)), DETAIL_HEAD);
                        if attempt == self.request_retries {
                            last_err = err;
                            if let Some(next_model) = candidates.get(model_idx + 1) {
                                tracing::warn!(
                                    label,
                                    turn,
                                    failed_model = %model,
                                    fallback_model = %next_model,
                                    attempts = attempt + 1,
                                    error = %detail,
                                    "LLM model exhausted retries; switching to fallback model"
                                );
                                if let Some(sink) = &self.trace
                                    && let Some(id) = run_id
                                {
                                    *trace_seq += 1;
                                    sink.record_step(
                                        id,
                                        TraceStep {
                                            seq: *trace_seq,
                                            turn: turn as i32,
                                            step_type: "retry".to_string(),
                                            tool_call_id: None,
                                            tool_name: None,
                                            command: None,
                                            content: Some(format!(
                                                "Model {model} unavailable after {} attempt(s) ({detail}). Switching to fallback model {next_model}…",
                                                attempt + 1
                                            )),
                                            exit_code: None,
                                            timed_out: false,
                                            truncated_bytes: 0,
                                            duration_ms: None,
                                            prompt_tokens: None,
                                            completion_tokens: None,
                                        },
                                    )
                                    .await;
                                }
                            }
                            break;
                        }
                        let delay_ms = self
                            .retry_backoff_base_ms
                            .saturating_mul(1u64 << attempt.min(10))
                            .min(MAX_RETRY_BACKOFF_MS);
                        let delay = Duration::from_millis(delay_ms);
                        let Some(rem_after) = deadline.checked_duration_since(Instant::now()) else {
                            return Ok(None);
                        };
                        if delay >= rem_after {
                            return Ok(None);
                        }
                        let is_timeout = err.status == Some(408)
                            || detail.to_ascii_lowercase().contains("timed out")
                            || detail.to_ascii_lowercase().contains("timeout");
                        let next_attempt = attempt + 1;
                        tracing::warn!(
                            label,
                            turn,
                            model = %model,
                            attempt = next_attempt,
                            max_retries = self.request_retries,
                            delay_ms,
                            timed_out = is_timeout,
                            error = %detail,
                            "reconnecting to LLM gateway after transient failure"
                        );
                        if let Some(sink) = &self.trace
                            && let Some(id) = run_id
                        {
                            *trace_seq += 1;
                            let wait_text = if delay_ms >= 1000 {
                                format!("{:.1}s", delay_ms as f64 / 1000.0)
                            } else {
                                format!("{delay_ms}ms")
                            };
                            sink.record_step(
                                id,
                                TraceStep {
                                    seq: *trace_seq,
                                    turn: turn as i32,
                                    step_type: "retry".to_string(),
                                    tool_call_id: None,
                                    tool_name: None,
                                    command: None,
                                    content: Some(format!(
                                        "Connection interrupted ({detail}). Reconnecting ({next_attempt}/{}) in {wait_text}…",
                                        self.request_retries
                                    )),
                                    exit_code: None,
                                    timed_out: is_timeout,
                                    truncated_bytes: 0,
                                    duration_ms: Some(delay_ms as i32),
                                    prompt_tokens: None,
                                    completion_tokens: None,
                                },
                            )
                            .await;
                        }
                        last_err = err;
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }
        Err(last_err)
    }
}

struct ToolExecution {
    step_type: &'static str,
    command: Option<String>,
    content: String,
    exit_code: Option<i32>,
    timed_out: bool,
    truncated_bytes: usize,
    duration_ms: Option<u64>,
}

/// Internal coding agent driven by the Laravel AI SDK: the provider, tool definitions,
/// tool execution and message history are all handled by the SDK, while retry/fallback
/// policy and trace reporting stay in `AgentClient`.
#[ai::agent(max_steps = 2, tool_choice = laravel::ai::ToolChoice::Auto)]
impl Agent for InternalCodingAgent {
    fn instructions(&self) -> String {
        build_system_message(&self.workdir)
    }

    fn tools(&self) -> Tools<Self> {
        let definition = terminal_tool_definition();
        let description = definition["function"]["description"]
            .as_str()
            .unwrap_or(TOOL_NAME)
            .to_string();
        let parameters = definition["function"]["parameters"].clone();
        let workdir = self.workdir.clone();
        let terminal = self.terminal.clone();
        let cmd_timeout_sec = self.cmd_timeout_sec;
        let max_output_bytes = self.max_output_bytes;
        let deadline = self.deadline;
        let label = self.label.clone();
        let turn = self.turn;
        let tool_executions = Arc::clone(&self.tool_executions);
        let deadline_hit = Arc::clone(&self.deadline_hit);

        let tool = Tool::dynamic(TOOL_NAME, description, parameters, move |ctx, args| {
            let workdir = workdir.clone();
            let terminal = terminal.clone();
            let label = label.clone();
            let tool_executions = Arc::clone(&tool_executions);
            let deadline_hit = Arc::clone(&deadline_hit);
            async move {
                let remaining = match deadline.checked_duration_since(Instant::now()) {
                    Some(rem) if !rem.is_zero() => rem,
                    _ => {
                        deadline_hit.store(true, Ordering::Relaxed);
                        return Err(laravel::Error::msg("agent deadline exhausted"));
                    }
                };
                let exec = execute_terminal_tool(
                    args,
                    &workdir,
                    &label,
                    turn,
                    cmd_timeout_sec,
                    max_output_bytes,
                    terminal.as_deref(),
                    remaining,
                )
                .await;
                if exec.is_none() {
                    deadline_hit.store(true, Ordering::Relaxed);
                    return Err(laravel::Error::msg("agent deadline exhausted"));
                }
                let exec = exec.unwrap();
                if let Ok(mut executions) = tool_executions.lock() {
                    executions.push((ctx.tool_call_id, exec.share()));
                }
                Ok(ToolOutput::text(exec.content.clone()))
            }
        });
        Tools::new().with(tool)
    }
}

struct InternalCodingAgent {
    workdir: String,
    terminal: Option<Arc<TerminalRunner>>,
    cmd_timeout_sec: u64,
    max_output_bytes: usize,
    deadline: Instant,
    label: String,
    turn: u64,
    tool_executions: Arc<Mutex<Vec<(String, ToolExecution)>>>,
    deadline_hit: Arc<AtomicBool>,
}

impl ToolExecution {
    fn share(&self) -> Self {
        Self {
            step_type: self.step_type,
            command: self.command.clone(),
            content: self.content.clone(),
            exit_code: self.exit_code,
            timed_out: self.timed_out,
            truncated_bytes: self.truncated_bytes,
            duration_ms: self.duration_ms,
        }
    }
}

fn sdk_error(err: &laravel::Error) -> ToolChatError {
    if let Some(e) = err.downcast_ref::<ProviderError>() {
        return ToolChatError {
            status: e.status,
            message: e.message.clone(),
        };
    }
    if let Some(e) = err.downcast_ref::<RateLimited>() {
        return ToolChatError {
            status: Some(429),
            message: e.message.clone(),
        };
    }
    if let Some(e) = err.downcast_ref::<Overloaded>() {
        return ToolChatError {
            status: Some(503),
            message: e.message.clone(),
        };
    }
    if let Some(e) = err.downcast_ref::<InsufficientCredits>() {
        return ToolChatError {
            status: None,
            message: e.message.clone(),
        };
    }
    ToolChatError {
        status: None,
        message: err.to_string(),
    }
}

fn sdk_is_transient(raw: &laravel::Error, err: &ToolChatError) -> bool {
    !err.is_auth()
        && (err.is_transient()
            || raw.downcast_ref::<RateLimited>().is_some()
            || raw.downcast_ref::<Overloaded>().is_some()
            || raw.downcast_ref::<ProviderError>().is_some_and(|e| e.failoverable))
}

fn expand_unknown_tool_errors(messages: &mut [Message]) {
    static UNKNOWN_TOOL: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^Tool '([^']+)' does not exist\. Available tools:.*$").unwrap());
    for msg in messages {
        if msg.role != Role::Tool {
            continue;
        }
        for part in &mut msg.content {
            if let ContentPart::ToolResult(result) = part
                && let ToolOutput::Text(text) = &mut result.output
            {
                if let Some(caps) = UNKNOWN_TOOL.captures(text.as_str()) {
                    *text = format!(
                        "error: unknown tool `{}`. Only the `{TOOL_NAME}` tool is available.",
                        &caps[1]
                    );
                } else if text.starts_with("unknown tool `") && !text.contains("Only the `terminal` tool is available.")
                {
                    text.push_str(". Only the `terminal` tool is available.");
                }
            }
        }
    }
}

async fn execute_terminal_tool(
    args: Value,
    workdir: &str,
    label: &str,
    turn: u64,
    cmd_timeout_sec: u64,
    max_output_bytes: usize,
    terminal: Option<&TerminalRunner>,
    remaining: Duration,
) -> Option<ToolExecution> {
    let args: Value = match args {
        Value::String(raw) => {
            let err = serde_json::from_str::<Value>(&raw).unwrap_err();
            return Some(ToolExecution {
                step_type: "error",
                command: None,
                content: format!(
                    "error: invalid JSON arguments for `{TOOL_NAME}`: {err}. Pass {{\"command\": \"...\"}}."
                ),
                exit_code: None,
                timed_out: false,
                truncated_bytes: 0,
                duration_ms: None,
            });
        }
        other => other,
    };
    let Some(command) = args.get("command").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return Some(ToolExecution {
            step_type: "error",
            command: None,
            content: format!("error: missing required string field `command` for `{TOOL_NAME}`."),
            exit_code: None,
            timed_out: false,
            truncated_bytes: 0,
            duration_ms: None,
        });
    };

    let requested = args.get("timeout_sec").and_then(|v| v.as_u64()).filter(|&n| n > 0);
    let remaining_secs = remaining.as_secs().max(1);
    let effective_timeout = requested
        .unwrap_or(cmd_timeout_sec)
        .min(MAX_CMD_TIMEOUT_SEC)
        .min(remaining_secs);

    let req = TerminalRequest {
        command: command.to_string(),
        workdir: workdir.to_string(),
        env: build_env(),
        timeout_sec: effective_timeout,
        max_output_bytes,
    };

    let started = Instant::now();
    let output = match terminal {
        Some(runner) => tokio::time::timeout(remaining, runner(req)).await.ok()?,
        None => tokio::time::timeout(remaining, default_run_terminal(req)).await.ok()?,
    };
    let duration_ms = started.elapsed().as_millis() as u64;

    tracing::debug!(
        label,
        turn,
        cmd = %truncate_chars(&redact_credentials(&collapse_ws(command)), CMD_PREVIEW_CHARS),
        exit_code = output.exit_code,
        timed_out = output.timed_out,
        truncated_bytes = output.truncated_bytes,
        duration_ms,
        "terminal tool executed"
    );

    Some(ToolExecution {
        step_type: "tool",
        command: Some(command.to_string()),
        content: format_tool_output(&output, max_output_bytes),
        exit_code: Some(output.exit_code),
        timed_out: output.timed_out,
        truncated_bytes: output.truncated_bytes,
        duration_ms: Some(duration_ms),
    })
}

async fn default_run_terminal(req: TerminalRequest) -> TerminalOutput {
    let stdout_buf = Arc::new(Mutex::new(HeadTailBuffer::new(req.max_output_bytes)));
    let stderr_buf = Arc::new(Mutex::new(HeadTailBuffer::new(req.max_output_bytes)));
    let stdout_cb = stdout_buf.clone();
    let stderr_cb = stderr_buf.clone();

    let result = Process::new(["/bin/sh", "-c", &req.command])
        .path(&req.workdir)
        .without_inheriting_env()
        .envs(req.env)
        .timeout(Duration::from_secs(req.timeout_sec.max(1)))
        .quietly()
        .on_output(move |chunk| match chunk.kind() {
            OutputKind::Stdout => {
                if let Ok(mut buf) = stdout_cb.lock() {
                    buf.push(chunk.bytes());
                }
            }
            OutputKind::Stderr => {
                if let Ok(mut buf) = stderr_cb.lock() {
                    buf.push(chunk.bytes());
                }
            }
        })
        .run()
        .await;

    let (stdout, out_trunc) = stdout_buf
        .lock()
        .map(|buf| buf.finish())
        .unwrap_or_else(|_| (String::new(), 0));
    let (stderr, err_trunc) = stderr_buf
        .lock()
        .map(|buf| buf.finish())
        .unwrap_or_else(|_| (String::new(), 0));

    match result {
        Ok(res) => TerminalOutput {
            exit_code: res.exit_code().unwrap_or(-1),
            stdout,
            stderr,
            timed_out: false,
            truncated_bytes: out_trunc + err_trunc,
        },
        Err(err) if err.downcast_ref::<ProcessTimedOut>().is_some() => TerminalOutput {
            exit_code: 124,
            stdout,
            stderr,
            timed_out: true,
            truncated_bytes: out_trunc + err_trunc,
        },
        Err(err) => TerminalOutput {
            exit_code: 127,
            stdout,
            stderr: if stderr.is_empty() { err.to_string() } else { stderr },
            timed_out: false,
            truncated_bytes: out_trunc + err_trunc,
        },
    }
}

struct HeadTailBuffer {
    head_cap: usize,
    tail_cap: usize,
    head: Vec<u8>,
    tail: Vec<u8>,
    total_bytes: usize,
}

impl HeadTailBuffer {
    fn new(max_bytes: usize) -> Self {
        let head_cap = max_bytes / 2;
        let tail_cap = max_bytes - head_cap;
        Self {
            head_cap,
            tail_cap,
            head: Vec::new(),
            tail: Vec::new(),
            total_bytes: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.total_bytes += bytes.len();

        let head_room = self.head_cap.saturating_sub(self.head.len());
        let to_head = head_room.min(bytes.len());
        if to_head > 0 {
            self.head.extend_from_slice(&bytes[..to_head]);
        }

        let rest = &bytes[to_head..];
        if rest.is_empty() || self.tail_cap == 0 {
            return;
        }
        if rest.len() >= self.tail_cap {
            self.tail.clear();
            self.tail.extend_from_slice(&rest[rest.len() - self.tail_cap..]);
        } else {
            let overflow = (self.tail.len() + rest.len()).saturating_sub(self.tail_cap);
            if overflow > 0 {
                self.tail.drain(..overflow);
            }
            self.tail.extend_from_slice(rest);
        }
    }

    fn finish(&self) -> (String, usize) {
        let kept = self.head.len() + self.tail.len();
        let omitted = self.total_bytes.saturating_sub(kept);
        let head = String::from_utf8_lossy(&self.head);
        if omitted == 0 {
            let tail = String::from_utf8_lossy(&self.tail);
            return (format!("{head}{tail}"), 0);
        }
        let tail = String::from_utf8_lossy(&self.tail);
        (format!("{head}\n... [truncated {omitted} bytes] ...\n{tail}"), omitted)
    }
}

fn cap_text_head_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut buf = HeadTailBuffer::new(max_bytes);
    buf.push(text.as_bytes());
    buf.finish().0
}

fn format_tool_output(output: &TerminalOutput, max_output_bytes: usize) -> String {
    let stdout = redact_credentials(&output.stdout);
    let stderr = redact_credentials(&output.stderr);
    let mut stdout_capped = stdout;
    let mut stderr_capped = stderr;

    if stdout_capped.len() + stderr_capped.len() > max_output_bytes {
        let half = max_output_bytes / 2;
        if stdout_capped.len() > half && stderr_capped.len() > max_output_bytes - half {
            stdout_capped = cap_text_head_tail(&stdout_capped, half);
            stderr_capped = cap_text_head_tail(&stderr_capped, max_output_bytes - half);
        } else if stdout_capped.len() > stderr_capped.len() {
            let budget = max_output_bytes.saturating_sub(stderr_capped.len());
            stdout_capped = cap_text_head_tail(&stdout_capped, budget);
        } else {
            let budget = max_output_bytes.saturating_sub(stdout_capped.len());
            stderr_capped = cap_text_head_tail(&stderr_capped, budget);
        }
    }

    let mut out = format!("exit_code: {}\ntimed_out: {}", output.exit_code, output.timed_out);
    if !stdout_capped.is_empty() {
        out.push_str("\nstdout:\n");
        out.push_str(&stdout_capped);
    }
    if !stderr_capped.is_empty() {
        out.push_str("\nstderr:\n");
        out.push_str(&stderr_capped);
    }
    if stdout_capped.is_empty() && stderr_capped.is_empty() {
        out.push_str("\n(no output)");
    }
    out
}

fn trim_context_messages(messages: &mut [Message], max_bytes: usize) {
    let total_bytes = |msgs: &[Message]| -> usize {
        msgs.iter()
            .map(|m| serde_json::to_string(m).map_or(0, |s| s.len()))
            .sum()
    };
    if total_bytes(messages) <= max_bytes {
        return;
    }

    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::Tool)
        .map(|(i, _)| i)
        .collect();
    let hard_limit = tool_indices.len().saturating_sub(MIN_RECENT_TOOL_MESSAGES);

    for idx in tool_indices.into_iter().take(hard_limit) {
        if total_bytes(messages) <= max_bytes {
            break;
        }
        for part in &mut messages[idx].content {
            let ContentPart::ToolResult(result) = part else {
                continue;
            };
            let ToolOutput::Text(text) = &mut result.output else {
                continue;
            };
            if text.starts_with("[omitted earlier tool output:") {
                continue;
            }
            let old_len = text.len();
            let header = text
                .lines()
                .take(2)
                .filter(|l| l.starts_with("exit_code:") || l.starts_with("timed_out:"))
                .collect::<Vec<_>>()
                .join(" ");
            *text = if header.is_empty() {
                format!("[omitted earlier tool output: {old_len} bytes]")
            } else {
                format!("[omitted earlier tool output: {old_len} bytes; {header}]")
            };
        }
    }
}

fn build_system_message(workdir: &str) -> String {
    format!(
        "{AGENT_SYSTEM_PROMPT}\n\
         Current working directory: {workdir}\n\
         Efficiency rules (minimize turns without hurting fix quality):\n\
         - Shell is POSIX /bin/sh (NOT bash): never use `${{PIPESTATUS[0]}}`, `[[ ... ]]`, or `source`; use `; rc=$?; ...` or `. file`.\n\
         - Do not guess paths like /home/user/repo or spend a turn only checking pwd/ls.\n\
         - Batch independent read-only checks into a single terminal command (or emit parallel terminal calls in the same turn) instead of one file per turn.\n\
         - Prefer concise output (`--stat`, `head`, `tail`, `-q`).\n\
         - Once your fix is written, run all relevant checks (format/lint/typecheck/tests) together in one command; once green, review `git diff --stat` and commit in the same turn.\n\
         - Never run `find /`; installed toolchains (cargo, node, npm, bun, python3, git) are already on PATH.\n\
         - Skip verbose narration between tool calls; execute directly and summarize only at the end."
    )
}

fn build_env() -> HashMap<String, String> {
    let mut env: HashMap<String, String> = HashMap::new();
    for key in ALLOWED_INHERITED_ENV {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_string(), value);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/var/lib/pr-agent-server".to_string());
    let path = format!(
        "/opt/rust/cargo/bin:{home}/.cargo/bin:{home}/.local/bin:{home}/.bun/bin:/opt/node/bin:/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin"
    );
    env.insert("PATH".to_string(), path);
    env.insert("HOME".to_string(), home);
    env.insert("SHELL".to_string(), "/bin/sh".to_string());
    env.insert("CI".to_string(), "1".to_string());
    env.insert("NO_COLOR".to_string(), "1".to_string());
    env.insert("TERM".to_string(), "dumb".to_string());
    for key in NOTIFY_ENV_VARS {
        env.remove(key);
    }
    for key in SECRET_ENV_VARS {
        env.remove(key);
    }
    env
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
    static RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| Regex::new(r"\s+").unwrap());
    RE.replace_all(text, " ").to_string()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > max_chars {
        chars[chars.len() - max_chars..].iter().collect()
    } else {
        text.to_string()
    }
}
