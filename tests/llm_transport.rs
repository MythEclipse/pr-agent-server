use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use app::config::PrAgentConfig;
use app::services::llm::{call_with_fallback, chat_completion, is_transient_error};
use laravel::config::Env;
use laravel::testing::prelude::*;
use serde_json::Value;

struct Stub {
    base_url: String,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    fn start(responses: Vec<(u16, String)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let bodies_for_thread = bodies.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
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
                let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
                let len = headers
                    .lines()
                    .find_map(|line| {
                        let lower = line.to_ascii_lowercase();
                        lower
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + len {
                    let n = match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    raw.extend_from_slice(&buf[..n]);
                }
                let body = String::from_utf8_lossy(&raw[header_end..raw.len().min(header_end + len)]).to_string();
                bodies_for_thread.lock().unwrap().push(body);
                let (status, payload) = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| (500, "no more stub responses".to_string()));
                let reason = if status == 200 { "OK" } else { "ERR" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            bodies,
        }
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }
}

fn cfg_for(base_url: &str) -> PrAgentConfig {
    let mut cfg = PrAgentConfig::load(&Env::default());
    cfg.llm_base_url = base_url.to_string();
    cfg.llm_api_key = "test-key".to_string();
    cfg.ai_timeout_ms = 5_000;
    cfg
}

fn ok_json(content: &str, model: Option<&str>) -> String {
    let mut value = serde_json::json!({
        "choices": [{ "message": { "content": content }, "finish_reason": "stop" }]
    });
    if let Some(model) = model {
        value["model"] = serde_json::json!(model);
    }
    value.to_string()
}

#[laravel::test]
async fn retries_a_plain_text_gateway_503_on_the_same_model(_app: Application) {
    let stub = Stub::start(vec![
        (503, "gateway unavailable".to_string()),
        (200, ok_json("ok", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["test".to_string()];
    let result = call_with_fallback(&models, "s", "u", None, &cfg, 1, None)
        .await
        .unwrap();
    assert_eq!(result.content, "ok");
    assert_eq!(stub.bodies().len(), 2);
}

#[laravel::test]
async fn preserves_plain_text_http_errors(_app: Application) {
    let stub = Stub::start(vec![(400, "bad request".to_string())]);
    let cfg = cfg_for(&stub.base_url);
    let err = chat_completion("test", "s", "u", None, None, &cfg).await.unwrap_err();
    assert_eq!(err, "LLM request failed (400): bad request");
}

#[laravel::test]
async fn does_not_retry_a_4xx_client_error(_app: Application) {
    let stub = Stub::start(vec![(400, "bad model".to_string())]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string()];
    let err = call_with_fallback(&models, "s", "u", None, &cfg, 3, None)
        .await
        .unwrap_err();
    assert!(err.contains("All models failed"));
    assert_eq!(stub.bodies().len(), 1);
}

#[test]
fn transient_error_texts_are_classified() {
    for msg in [
        "Unable to connect. Is the computer able to access the url?",
        "The operation timed out.",
        "The operation was aborted.",
        "fetch failed",
        "LLM request failed (503): upstream busy",
        "Empty content in model response (finish_reason: tool_calls)",
        "Invalid JSON in model response: bad",
        "fetch failed: connection reset by peer",
        "fetch failed: broken pipe",
        "fetch failed: unexpected EOF",
        "fetch failed: error sending request for url",
    ] {
        assert!(is_transient_error(msg), "must be transient: {msg}");
    }
    assert!(!is_transient_error("LLM request failed (400): bad model"));
    assert!(!is_transient_error("LLM request failed (403): forbidden"));
}

#[laravel::test]
async fn propagates_the_served_model_when_the_endpoint_substitutes(_app: Application) {
    let stub = Stub::start(vec![(200, ok_json("review:\n  score: 90\n", Some("cat-jam-free")))]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["claude-sonnet-5".to_string()];
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 0, None)
        .await
        .unwrap();
    assert_eq!(r.model, "claude-sonnet-5");
    assert_eq!(r.served_model.as_deref(), Some("cat-jam-free"));
}

#[laravel::test]
async fn served_model_equals_requested_when_honoured_and_none_when_omitted(_app: Application) {
    let stub = Stub::start(vec![
        (200, ok_json("ok", Some("claude-sonnet-5"))),
        (200, ok_json("ok", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["claude-sonnet-5".to_string()];
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 0, None)
        .await
        .unwrap();
    assert_eq!(r.served_model.as_deref(), Some("claude-sonnet-5"));
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 0, None)
        .await
        .unwrap();
    assert!(r.served_model.is_none());
    assert_eq!(r.model, "claude-sonnet-5");
}

#[laravel::test]
async fn substituted_model_on_a_fallback_is_reported(_app: Application) {
    let stub = Stub::start(vec![
        (200, ok_json("review:\n  score: 90\n", Some("cat-jam-free"))),
        (200, ok_json("review:\n  score: 90\n", Some("big-pickle"))),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["primary".to_string(), "fallback".to_string()];
    let validate = |_content: &str, model: &str| {
        if model == "primary" {
            Some("unusable".to_string())
        } else {
            None
        }
    };
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 0, Some(&validate))
        .await
        .unwrap();
    assert_eq!(r.model, "fallback");
    assert_eq!(r.served_model.as_deref(), Some("big-pickle"));
}

#[laravel::test]
async fn moves_to_the_next_model_when_the_first_keeps_failing(_app: Application) {
    let stub = Stub::start(vec![(500, "boom".to_string()), (200, ok_json("ok2", None))]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string(), "m2".to_string()];
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 0, None)
        .await
        .unwrap();
    assert_eq!(r.model, "m2");
    let bodies = stub.bodies();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].contains("\"m1\""));
    assert!(bodies[1].contains("\"m2\""));
}

#[laravel::test]
async fn unusable_body_advances_to_next_model(_app: Application) {
    let stub = Stub::start(vec![
        (200, ok_json("```yaml\nreview:\n  bad", None)),
        (200, ok_json("review:\n  score: 1\n", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string(), "m2".to_string()];
    let validate = |content: &str, _model: &str| {
        if content.contains("bad") {
            Some("unparseable".to_string())
        } else {
            None
        }
    };
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 0, Some(&validate))
        .await
        .unwrap();
    assert_eq!(r.model, "m2");
    let bodies = stub.bodies();
    assert!(bodies[0].contains("\"m1\""));
    assert!(bodies[1].contains("\"m2\""));
}

#[laravel::test]
async fn throwing_validator_rejects_the_response_rather_than_crashing(_app: Application) {
    let stub = Stub::start(vec![(200, ok_json("x", None)), (200, ok_json("x", None))]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string(), "m2".to_string()];
    let validate = |_content: &str, model: &str| {
        if model == "m1" {
            panic!("assertion blew up");
        }
        None
    };
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 0, Some(&validate))
        .await
        .unwrap();
    assert_eq!(r.model, "m2");
}

#[laravel::test]
async fn rejected_body_keeps_its_retries_before_moving_on(_app: Application) {
    let stub = Stub::start(vec![
        (200, ok_json("```yaml\nreview:\n  bad", None)),
        (200, ok_json("```yaml\nreview:\n  bad", None)),
        (200, ok_json("review:\n  score: 1\n", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string()];
    let validate = |content: &str, _model: &str| {
        if content.contains("bad") {
            Some("unparseable".to_string())
        } else {
            None
        }
    };
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 2, Some(&validate))
        .await
        .unwrap();
    assert_eq!(r.model, "m1");
    assert_eq!(stub.bodies().len(), 3);
}

#[laravel::test]
async fn when_every_model_is_rejected_the_error_names_each_reason(_app: Application) {
    let stub = Stub::start(vec![
        (200, ok_json("```yaml\nreview:\n  bad", None)),
        (200, ok_json("```yaml\nreview:\n  bad", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string(), "m2".to_string()];
    let validate = |_content: &str, _model: &str| Some("failed to parse review response into markdown".to_string());
    let err = call_with_fallback(&models, "s", "u", None, &cfg, 0, Some(&validate))
        .await
        .unwrap_err();
    assert!(err.contains("rejected: m1"), "err: {err}");
    assert!(err.contains("m2"), "err: {err}");
    assert!(err.contains("failed to parse"), "err: {err}");
}

#[laravel::test]
async fn retries_an_empty_response_on_the_same_model(_app: Application) {
    let empty = serde_json::json!({
        "choices": [{ "message": { "content": "" }, "finish_reason": "tool_calls" }]
    })
    .to_string();
    let stub = Stub::start(vec![
        (200, empty.clone()),
        (200, empty),
        (200, ok_json("review: ok", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string()];
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 2, None)
        .await
        .unwrap();
    assert_eq!(r.content, "review: ok");
    assert_eq!(r.model, "m1");
    assert_eq!(stub.bodies().len(), 3);
}

#[laravel::test]
async fn empty_response_is_bounded_and_moves_to_fallback(_app: Application) {
    let empty = serde_json::json!({
        "choices": [{ "message": { "content": "" }, "finish_reason": "tool_calls" }]
    })
    .to_string();
    let stub = Stub::start(vec![
        (200, empty.clone()),
        (200, empty),
        (200, ok_json("review: ok", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string(), "m2".to_string()];
    let r = call_with_fallback(&models, "s", "u", None, &cfg, 1, None)
        .await
        .unwrap();
    assert_eq!(r.model, "m2");
    let bodies = stub.bodies();
    assert_eq!(bodies.len(), 3);
    assert!(bodies[0].contains("\"m1\""));
    assert!(bodies[1].contains("\"m1\""));
    assert!(bodies[2].contains("\"m2\""));
}

#[laravel::test]
async fn tool_choice_none_is_sent_and_no_tools_are_offered(_app: Application) {
    let stub = Stub::start(vec![(200, ok_json("review: ok", None))]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string()];
    call_with_fallback(&models, "s", "u", None, &cfg, 0, None)
        .await
        .unwrap();
    let bodies = stub.bodies();
    let seen: Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(seen["tool_choice"], "none");
    assert_eq!(seen["stream"], false);
    assert!(seen.get("tools").is_none());
}

#[laravel::test]
async fn chat_completion_with_tools_sends_single_tool_and_parses_tool_calls(_app: Application) {
    let reply = serde_json::json!({
        "model": "claude-sonnet-5-5",
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": null,
                "reasoning_content": "checking repo",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "terminal",
                        "arguments": "{\"command\":\"git status\"}"
                    }
                }]
            }
        }],
        "usage": { "prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20 }
    })
    .to_string();
    let stub = Stub::start(vec![(200, reply)]);
    let client = laravel::http::client::Client::new();
    let tools = [serde_json::json!({
        "type": "function",
        "function": {
            "name": "terminal",
            "description": "Execute a shell command in the repository worktree using POSIX /bin/sh -c.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout_sec": { "type": "integer" }
                },
                "required": ["command"]
            }
        }
    })];
    let messages = [serde_json::json!({ "role": "user", "content": "hi" })];
    let res = app::services::llm::chat_completion_with_tools(
        &client,
        app::services::llm::ToolChatRequest {
            base_url: &stub.base_url,
            api_key: "test-key",
            model: "claude-sonnet-5-5",
            messages: &messages,
            tools: &tools,
            temperature: Some(0.2),
            max_tokens: None,
            timeout: std::time::Duration::from_secs(5),
        },
    )
    .await
    .unwrap();
    assert_eq!(res.finish_reason, "tool_calls");
    assert_eq!(res.tool_calls.len(), 1);
    assert_eq!(res.tool_calls[0].id, "call_1");
    assert_eq!(res.tool_calls[0].name, "terminal");
    assert_eq!(res.tool_calls[0].arguments, "{\"command\":\"git status\"}");
    assert_eq!(res.message["reasoning_content"], "checking repo");
    assert_eq!(res.usage.total_tokens, 20);

    let seen: Value = serde_json::from_str(&stub.bodies()[0]).unwrap();
    assert_eq!(seen["tool_choice"], "auto");
    assert_eq!(seen["stream"], false);
    assert_eq!(seen["tools"].as_array().unwrap().len(), 1);
    assert_eq!(seen["tools"][0]["function"]["name"], "terminal");
    assert!(seen.get("temperature").is_none());
}

#[laravel::test]
async fn rejected_body_appends_corrective_reminder_on_retry(_app: Application) {
    let stub = Stub::start(vec![
        (200, ok_json("bad", None)),
        (200, ok_json("review:\n  score: 1\n", None)),
    ]);
    let cfg = cfg_for(&stub.base_url);
    let models = vec!["m1".to_string()];
    let validate = |content: &str, _model: &str| {
        if content == "bad" {
            Some("model emitted a tool call instead of review YAML".to_string())
        } else {
            None
        }
    };
    let r = call_with_fallback(&models, "s", "orig-user", None, &cfg, 1, Some(&validate))
        .await
        .unwrap();
    assert_eq!(r.model, "m1");
    let bodies = stub.bodies();
    assert_eq!(bodies.len(), 2);
    let first: Value = serde_json::from_str(&bodies[0]).unwrap();
    let second: Value = serde_json::from_str(&bodies[1]).unwrap();
    assert_eq!(first["messages"][1]["content"], "orig-user");
    let retry_content = second["messages"][1]["content"].as_str().unwrap();
    assert!(retry_content.contains("orig-user"));
    assert!(retry_content.contains("model emitted a tool call instead of review YAML"));
    assert!(retry_content.contains("Do NOT emit tool calls"));
}
