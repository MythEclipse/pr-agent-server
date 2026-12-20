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

fn warn_on_model_substitution(requested: &str, served: Option<&str>) {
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
    if Regex::new(r"(?i)Empty content in model response|Invalid JSON in model response")
        .unwrap()
        .is_match(message)
    {
        return true;
    }
    Regex::new(r"LLM request failed \((?:408|429|5\d\d)\)|fetch failed|aborted|timeout|timed out|Unable to connect|ECONN|ECONNREFUSED|socket")
        .unwrap()
        .is_match(message)
}

fn no_temperature_model(model: &str) -> bool {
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
        for attempt in 0..=retries {
            match chat_completion(model, system, user, temperature, None, cfg).await {
                Ok(response) => {
                    if let Some(validator) = validate {
                        let complaint = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            validator(&response.content, model)
                        }))
                        .unwrap_or_else(|_| Some("validator panicked".to_string()));
                        if let Some(complaint) = complaint {
                            rejected.push(format!("{model}: {complaint}"));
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
        let raw = response.text().to_string();
        let detail = serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| raw.clone());
        return Err(format!(
            "LLM request failed ({status}): {}",
            if detail.is_empty() {
                response.status().canonical_reason().unwrap_or("").to_string()
            } else {
                detail
            }
        ));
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
    let usage = data.get("usage");
    let usage = ChatUsage {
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
    };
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
