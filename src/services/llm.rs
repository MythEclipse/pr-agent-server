use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::config::PrAgentConfig;

#[derive(Debug, Clone, Default)]
pub struct ChatUsage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub total_tokens: usize,
    pub cached_tokens: usize,
}

#[derive(Debug, Clone)]
pub struct ChatResult {
    pub content: String,
    pub finish_reason: String,
    pub served_model: Option<String>,
    pub usage: ChatUsage,
}

#[derive(Debug, Clone)]
pub struct FallbackResult {
    pub content: String,
    pub model: String,
    pub served_model: Option<String>,
    pub usage: ChatUsage,
}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone)]
pub struct ToolChatResult {
    /// Assistant message object preserved verbatim so `content`, `tool_calls`,
    /// and optional provider fields (e.g. `reasoning_content`) survive replay.
    pub message: Value,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
    pub served_model: Option<String>,
    pub usage: ChatUsage,
}

#[derive(Debug, Clone)]
pub struct ToolChatError {
    pub status: Option<u16>,
    pub message: String,
}

impl ToolChatError {
    pub(crate) fn is_auth(&self) -> bool {
        static AUTH_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)rejected your API key|API key required|invalid.?api.?key|incorrect api key").unwrap()
        });
        self.status == Some(401) || AUTH_RE.is_match(&self.message)
    }

    pub fn is_transient(&self) -> bool {
        !self.is_auth() && is_transient(&self.message)
    }
}

impl std::fmt::Display for ToolChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub struct ToolChatRequest<'a> {
    pub base_url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    pub messages: &'a [Value],
    pub tools: &'a [Value],
    pub temperature: Option<f64>,
    pub max_tokens: Option<usize>,
    pub timeout: Duration,
}

pub(crate) fn warn_on_model_substitution(requested: &str, served: Option<&str>) {
    if let Some(served) = served
        && served != requested
    {
        tracing::warn!(
            requested,
            served,
            "model substituted: the gateway is answering with a different model than configured"
        );
    }
}

/// Whether a transport/validation error text is worth retrying on the same
/// model. Exposed so the transport tests can lock the exact upstream texts.
pub fn is_transient_error(message: &str) -> bool {
    is_transient(message)
}

fn is_transient(message: &str) -> bool {
    static EMPTY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)Empty content in model response|Invalid JSON in model response").unwrap());
    static TRANSIENT_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)LLM request failed \((?:408|429|5\d\d)\)|fetch failed|aborted|timeout|timed out|Unable to connect|ECONN|ECONNREFUSED|ECONNRESET|ETIMEDOUT|EPIPE|socket|connection reset|connection refused|connection closed|broken pipe|unexpected eof|incomplete message|error sending request|channel closed|network unreachable|os error (?:32|104|110|111)")
            .unwrap()
    });
    if EMPTY_RE.is_match(message) {
        return true;
    }
    TRANSIENT_RE.is_match(message)
}

pub(crate) fn no_temperature_model(model: &str) -> bool {
    matches!(
        model,
        "claude-opus-4-7"
            | "claude-opus-4-8"
            | "claude-sonnet-5-5"
            | "anthropic/claude-sonnet-5-5"
            | "claude-opus-5-5"
            | "anthropic/claude-opus-5-5"
            | "claude-opus-5"
            | "anthropic/claude-opus-5"
            | "claude-sonnet-4-6"
            | "claude-sonnet-5"
            | "anthropic/claude-sonnet-5"
            | "claude-haiku-4-5-20251001"
            | "anthropic/claude-haiku-4-5-20251001"
            | "o1"
            | "o1-mini"
            | "o1-preview"
            | "o3"
            | "o3-mini"
            | "o4-mini"
            | "gpt-5.1-codex"
            | "gpt-5.2-codex"
            | "gpt-5-mini"
            | "deepseek/deepseek-reasoner"
    )
}

pub type Validator<'a> = dyn Fn(&str, &str) -> Option<String> + Send + Sync + 'a;

/// LLM call with per-model retry and fallback models. A body rejected by
/// `validate` counts as a failed attempt for that model.
pub async fn call_with_fallback(
    models: &[String],
    system: &str,
    user: &str,
    temperature: Option<f64>,
    cfg: &PrAgentConfig,
    retries: usize,
    validate: Option<&Validator<'_>>,
) -> Result<FallbackResult, String> {
    let mut last: String = "unknown".to_string();
    let mut rejected: Vec<String> = Vec::new();
    for model in models {
        let mut retry_hint: Option<String> = None;
        for attempt in 0..=retries {
            let effective_user = match &retry_hint {
                Some(complaint) if attempt > 0 => format!(
                    "{user}\n\nIMPORTANT: Your previous response was rejected ({complaint}). \
Do NOT emit tool calls or inspect any workspace. Output ONLY the required YAML object directly."
                ),
                _ => user.to_string(),
            };
            match chat_completion(model, system, &effective_user, temperature, None, cfg).await {
                Ok(response) => {
                    if let Some(validator) = validate {
                        let complaint = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            validator(&response.content, model)
                        }))
                        .unwrap_or_else(|_| Some("validator panicked".to_string()));
                        if let Some(complaint) = complaint {
                            let preview: String = response
                                .content
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .chars()
                                .take(300)
                                .collect();
                            tracing::warn!(
                                model = %model,
                                served_model = ?response.served_model,
                                attempt,
                                complaint = %complaint,
                                preview = %preview,
                                "LLM response rejected by validator"
                            );
                            rejected.push(format!("{model}: {complaint}"));
                            retry_hint = Some(complaint.clone());
                            last = complaint;
                            if attempt == retries {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(1000 * (1u64 << attempt))).await;
                            continue;
                        }
                    }
                    warn_on_model_substitution(model, response.served_model.as_deref());
                    return Ok(FallbackResult {
                        content: response.content,
                        model: model.clone(),
                        served_model: response.served_model,
                        usage: ChatUsage {
                            prompt_tokens: response.usage.prompt_tokens,
                            completion_tokens: response.usage.completion_tokens,
                            total_tokens: response.usage.total_tokens,
                            cached_tokens: response.usage.cached_tokens,
                        },
                    });
                }
                Err(err) => {
                    last = err.clone();
                    if !is_transient(&err) || attempt == retries {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1000 * (1u64 << attempt))).await;
                }
            }
        }
    }
    let suffix = if rejected.len() > 1 {
        format!(" (rejected: {})", rejected.join("; "))
    } else {
        String::new()
    };
    Err(format!("All models failed: {last}{suffix}"))
}

pub async fn chat_completion(
    model: &str,
    system: &str,
    user: &str,
    temperature: Option<f64>,
    max_tokens: Option<usize>,
    cfg: &PrAgentConfig,
) -> Result<ChatResult, String> {
    let mut messages: Vec<Value> = Vec::new();
    if !system.is_empty() {
        messages.push(json!({ "role": "system", "content": system }));
    }
    messages.push(json!({ "role": "user", "content": user }));

    let mut body = Map::new();
    body.insert("model".to_string(), json!(model));
    body.insert("messages".to_string(), Value::Array(messages));
    body.insert("stream".to_string(), json!(false));
    body.insert("tool_choice".to_string(), json!("none"));
    if let Some(temp) = temperature
        && !no_temperature_model(model)
    {
        body.insert("temperature".to_string(), json!(temp));
    }
    if let Some(max_tokens) = max_tokens {
        body.insert("max_tokens".to_string(), json!(max_tokens));
    }

    let url = format!("{}/chat/completions", cfg.llm_base_url.trim_end_matches('/'));
    let timeout = Duration::from_millis(cfg.ai_timeout_ms.max(1));
    let response = laravel::http::client::post(&url)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", cfg.llm_api_key))
        .timeout(timeout)
        .json(Value::Object(body))
        .await
        .map_err(|err| format!("fetch failed: {err}"))?;

    if !response.successful() {
        let status = response.status().as_u16();
        let detail = parse_error_detail(
            response.text().as_ref(),
            response.status().canonical_reason().unwrap_or(""),
        );
        return Err(format!("LLM request failed ({status}): {detail}"));
    }

    let data: Value = response
        .json()
        .map_err(|err| format!("Invalid JSON in model response: {err}"))?;
    let choice = data.get("choices").and_then(|c| c.get(0));
    let content = choice
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");
    if content.is_empty() {
        let finish = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(|f| f.as_str())
            .unwrap_or("?");
        return Err(format!("Empty content in model response (finish_reason: {finish})"));
    }
    let usage = parse_usage(data.get("usage"));
    Ok(ChatResult {
        content: content.to_string(),
        finish_reason: choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(|f| f.as_str())
            .unwrap_or("stop")
            .to_string(),
        served_model: data.get("model").and_then(|m| m.as_str()).map(str::to_string),
        usage,
    })
}

/// OpenAI-compatible chat completion with function tools enabled (`tool_choice: "auto"`).
/// Uses a dedicated `laravel::http::client::Client` when supplied so callers can pool
/// connections across agent turns and still run outside an `Application` handle.
pub async fn chat_completion_with_tools(
    client: &laravel::http::client::Client,
    req: ToolChatRequest<'_>,
) -> Result<ToolChatResult, ToolChatError> {
    let mut body = Map::new();
    body.insert("model".to_string(), json!(req.model));
    body.insert("messages".to_string(), Value::Array(req.messages.to_vec()));
    body.insert("tools".to_string(), Value::Array(req.tools.to_vec()));
    body.insert("tool_choice".to_string(), json!("auto"));
    body.insert("stream".to_string(), json!(false));
    if let Some(temp) = req.temperature
        && !no_temperature_model(req.model)
    {
        body.insert("temperature".to_string(), json!(temp));
    }
    if let Some(max_tokens) = req.max_tokens {
        body.insert("max_tokens".to_string(), json!(max_tokens));
    }

    let url = format!("{}/chat/completions", req.base_url.trim_end_matches('/'));
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", req.api_key))
        .timeout(req.timeout.max(Duration::from_millis(1)))
        .json(Value::Object(body))
        .await
        .map_err(|err| ToolChatError {
            status: None,
            message: format!("fetch failed: {err}"),
        })?;

    if !response.successful() {
        let status = response.status().as_u16();
        let detail = parse_error_detail(
            response.text().as_ref(),
            response.status().canonical_reason().unwrap_or(""),
        );
        return Err(ToolChatError {
            status: Some(status),
            message: format!("LLM request failed ({status}): {detail}"),
        });
    }

    let data: Value = response.json().map_err(|err| ToolChatError {
        status: Some(200),
        message: format!("Invalid JSON in model response: {err}"),
    })?;
    let Some(choice) = data.get("choices").and_then(|c| c.get(0)) else {
        return Err(ToolChatError {
            status: Some(200),
            message: "Empty content in model response (no choices)".to_string(),
        });
    };
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("stop")
        .to_string();
    let mut message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    if let Some(obj) = message.as_object_mut() {
        obj.entry("role".to_string()).or_insert_with(|| json!("assistant"));
    } else {
        message = json!({ "role": "assistant", "content": "" });
    }
    let content = message
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let tool_calls = parse_tool_calls(message.get("tool_calls"));
    if tool_calls.is_empty() && content.is_empty() && finish_reason != "length" {
        return Err(ToolChatError {
            status: Some(200),
            message: format!("Empty content in model response (finish_reason: {finish_reason})"),
        });
    }

    let served_model = data.get("model").and_then(|m| m.as_str()).map(str::to_string);
    warn_on_model_substitution(req.model, served_model.as_deref());

    Ok(ToolChatResult {
        message,
        content,
        tool_calls,
        finish_reason,
        served_model,
        usage: parse_usage(data.get("usage")),
    })
}

fn parse_error_detail(raw: &str, canonical_reason: &str) -> String {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .filter(|s| !s.is_empty())
        .or_else(|| (!raw.is_empty()).then(|| raw.to_string()))
        .unwrap_or_else(|| canonical_reason.to_string())
}

fn parse_usage(usage: Option<&Value>) -> ChatUsage {
    ChatUsage {
        prompt_tokens: usage
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        completion_tokens: usage
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        total_tokens: usage
            .and_then(|u| u.get("total_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        cached_tokens: usage
            .and_then(|u| u.get("prompt_tokens_details"))
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
    }
}

fn parse_tool_calls(raw: Option<&Value>) -> Vec<ToolCall> {
    let Some(items) = raw.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let id = item
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{idx}"));
            let func = item.get("function");
            let name = func
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let arguments = match func.and_then(|f| f.get("arguments")) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => "{}".to_string(),
            };
            ToolCall { id, name, arguments }
        })
        .collect()
}
