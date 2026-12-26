use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use app::models::User;
use app::services::agent_history::{self, AgentProgress, FinishAgentRun, NewAgentStep, StartAgentRun};
use app::worker::agent::{
    AgentClient, AgentClientOptions, AgentTraceSink, PostOptions, TerminalOutput, TraceFinish, TraceProgress,
    TraceStart, TraceStep,
};
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn create_admin() -> laravel::Result<User> {
    create!(User {
        name: "Admin",
        email: "admin@example.com",
        password: "password",
        role: "admin",
    })
    .await
}

async fn create_user() -> laravel::Result<User> {
    create!(User {
        name: "User",
        email: "admin@example.com",
        password: "password",
        role: "user",
    })
    .await
}

#[laravel::test]
async fn agent_run_routes_require_admin(app: Application) -> laravel::Result<()> {
    app.get("/agent").await.assert_redirect_to("/login");
    app.get("/api/v1/agent/runs").await.assert_redirect_to("/login");

    let user = create_user().await?;
    assert_eq!(app.get("/agent").acting_as(&user).await.status(), 403);
    assert_eq!(app.get("/api/v1/agent/runs").acting_as(&user).await.status(), 403);
    assert_eq!(
        app.get("/api/v1/agent/runs/counts").acting_as(&user).await.status(),
        403
    );
    Ok(())
}

#[laravel::test]
async fn agent_runs_api_and_pages_expose_redacted_trace(app: Application) -> laravel::Result<()> {
    let admin = create_admin().await?;
    let run_id = agent_history::start_run(StartAgentRun {
        label: "agent_pr_42",
        kind: agent_history::kind_from_label("agent_pr_42"),
        repo: Some("acme/widgets"),
        pr: Some(42),
        model: "claude-sonnet-5-5",
        tool_name: "terminal",
        max_turns: 100,
        prompt: "Fix https://x-access-token:ghp_secret@github.com/acme/widgets.git",
    })
    .await
    .expect("start_run id");

    agent_history::append_step(NewAgentStep {
        run_id,
        seq: 1,
        turn: 1,
        step_type: "assistant",
        tool_call_id: None,
        tool_name: None,
        command: None,
        content: Some("Inspecting repo state"),
        exit_code: None,
        timed_out: false,
        truncated_bytes: 0,
        duration_ms: None,
        prompt_tokens: Some(120),
        completion_tokens: Some(30),
    })
    .await;

    agent_history::append_step(NewAgentStep {
        run_id,
        seq: 2,
        turn: 1,
        step_type: "tool",
        tool_call_id: Some("call_1"),
        tool_name: Some("terminal"),
        command: Some("git clone https://x-access-token:ghp_secret@github.com/acme/widgets.git"),
        content: Some("exit_code: 0\ntimed_out: false\nstdout:\ncloned"),
        exit_code: Some(0),
        timed_out: false,
        truncated_bytes: 0,
        duration_ms: Some(42),
        prompt_tokens: None,
        completion_tokens: None,
    })
    .await;

    agent_history::update_progress(AgentProgress {
        run_id,
        turns_used: 1,
        tool_calls_count: 1,
        served_model: Some("claude-sonnet-5-5"),
        prompt_tokens: 120,
        completion_tokens: 30,
        total_tokens: 150,
    })
    .await;

    let running_list: Value = app
        .get("/api/v1/agent/runs?status=running")
        .acting_as(&admin)
        .await
        .json();
    assert_eq!(running_list["total"], 1);
    assert_eq!(running_list["rows"][0]["turns_used"], 1);
    assert_eq!(running_list["rows"][0]["tool_calls_count"], 1);
    assert!(
        !running_list["rows"][0]["prompt"]
            .as_str()
            .unwrap()
            .contains("ghp_secret")
    );

    agent_history::finish_run(FinishAgentRun {
        run_id,
        status: "success",
        turns_used: 2,
        tool_calls_count: 1,
        served_model: Some("claude-sonnet-5-5"),
        prompt_tokens: 200,
        completion_tokens: 60,
        total_tokens: 260,
        final_response: Some("All checks pass."),
        error: None,
    })
    .await;

    let counts: Value = app.get("/api/v1/agent/runs/counts").acting_as(&admin).await.json();
    assert_eq!(counts["success"], 1);
    assert_eq!(counts["running"], 0);

    let detail: Value = app
        .get(format!("/api/v1/agent/runs/{run_id}"))
        .acting_as(&admin)
        .await
        .json();
    assert_eq!(detail["run"]["status"], "success");
    assert_eq!(detail["run"]["tool_name"], "terminal");
    assert_eq!(detail["steps"].as_array().unwrap().len(), 2);
    assert!(
        detail["steps"][1]["command"]
            .as_str()
            .unwrap()
            .contains("[REDACTED]@github.com")
    );
    assert!(!detail["steps"][1]["command"].as_str().unwrap().contains("ghp_secret"));

    assert_eq!(
        app.get("/api/v1/agent/runs?status=nope")
            .acting_as(&admin)
            .await
            .status(),
        400
    );
    assert_eq!(
        app.get("/api/v1/agent/runs/999999").acting_as(&admin).await.status(),
        404
    );

    let index_res = app.get("/agent").acting_as(&admin).await;
    assert_eq!(index_res.status(), 200);
    let show_res = app.get(format!("/agent/{run_id}")).acting_as(&admin).await;
    assert_eq!(show_res.status(), 200);
    Ok(())
}

#[derive(Default)]
struct RecordingSink {
    starts: Mutex<Vec<TraceStart>>,
    steps: Mutex<Vec<TraceStep>>,
    progress: Mutex<Vec<TraceProgress>>,
    finishes: Mutex<Vec<TraceFinish>>,
}

impl AgentTraceSink for RecordingSink {
    fn start(&self, info: TraceStart) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<i64>> + Send + '_>> {
        self.starts.lock().unwrap().push(info);
        Box::pin(async { Some(77) })
    }

    fn record_step(
        &self,
        _run_id: i64,
        step: TraceStep,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.steps.lock().unwrap().push(step);
        Box::pin(async {})
    }

    fn update_progress(
        &self,
        _run_id: i64,
        progress: TraceProgress,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.progress.lock().unwrap().push(progress);
        Box::pin(async {})
    }

    fn finish(
        &self,
        _run_id: i64,
        finish: TraceFinish,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.finishes.lock().unwrap().push(finish);
        Box::pin(async {})
    }
}

#[laravel::test]
async fn agent_client_emits_live_trace_events(_app: Application) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from(vec![
        json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": "Checking files",
                    "tool_calls": [{
                        "id": "c1",
                        "type": "function",
                        "function": { "name": "terminal", "arguments": "{\"command\":\"ls\"}" }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
        }),
        json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": "Done" }
            }],
            "usage": { "prompt_tokens": 20, "completion_tokens": 4, "total_tokens": 24 }
        }),
    ])));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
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
                    line.to_ascii_lowercase()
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
            let payload = replies.lock().unwrap().pop_front().unwrap().to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        base_url: Some(format!("http://{addr}")),
        api_key: Some("k".to_string()),
        terminal: Some(Arc::new(|_req| {
            Box::pin(async {
                TerminalOutput {
                    exit_code: 0,
                    stdout: "README.md\n".to_string(),
                    ..Default::default()
                }
            })
        })),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        ..Default::default()
    });

    let res = client
        .post(
            "inspect",
            PostOptions {
                label: Some("agent_pr_9".to_string()),
                repo: Some("acme/widgets".to_string()),
                pr: Some(9),
                ..Default::default()
            },
        )
        .await;
    assert!(res.ok);

    assert_eq!(sink.starts.lock().unwrap().len(), 1);
    assert_eq!(sink.starts.lock().unwrap()[0].repo.as_deref(), Some("acme/widgets"));
    assert_eq!(sink.starts.lock().unwrap()[0].pr, Some(9));

    let steps = sink.steps.lock().unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0].step_type, "assistant");
    assert_eq!(steps[1].step_type, "tool");
    assert_eq!(steps[1].command.as_deref(), Some("ls"));
    assert_eq!(steps[1].exit_code, Some(0));
    assert_eq!(steps[2].step_type, "assistant");

    let finishes = sink.finishes.lock().unwrap();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].status, "success");
    assert_eq!(finishes[0].turns_used, 2);
    assert_eq!(finishes[0].tool_calls_count, 1);
    assert_eq!(finishes[0].total_tokens, 39);
}

#[laravel::test]
async fn agent_client_records_retry_step_when_reconnecting_after_timeout(_app: Application) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from(vec![
        (408, json!({ "error": { "message": "request timed out" } })),
        (
            200,
            json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "role": "assistant", "content": "recovered after reconnect" }
                }]
            }),
        ),
    ])));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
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
                    line.to_ascii_lowercase()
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
            let (status, body) = replies.lock().unwrap().pop_front().unwrap();
            let payload = body.to_string();
            let reason = if status == 200 { "OK" } else { "ERR" };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        base_url: Some(format!("http://{addr}")),
        api_key: Some("k".to_string()),
        is_root: Some(Arc::new(|| false)),
        request_retries: Some(3),
        retry_backoff_base_ms: Some(10),
        trace: Some(sink.clone()),
        ..Default::default()
    });

    let res = client.post("retry test", PostOptions::default()).await;
    assert!(res.ok, "unexpected failure: {}", res.snippet);
    assert_eq!(res.snippet, "recovered after reconnect");

    let steps = sink.steps.lock().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].step_type, "retry");
    assert!(steps[0].timed_out);
    assert!(steps[0].content.as_deref().unwrap_or("").contains("Reconnecting (1/3)"));
    assert_eq!(steps[1].step_type, "assistant");
}

#[laravel::test]
async fn agent_client_switches_to_fallback_model_after_503_and_stays_sticky(_app: Application) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_models = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_models_srv = seen_models.clone();
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from(vec![
        (503, json!({ "message": "Server Error" })),
        (503, json!({ "message": "Server Error" })),
        (
            200,
            json!({
                "model": "claude-opus-5-5",
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": { "name": "terminal", "arguments": "{\"command\":\"echo hi\"}" }
                        }]
                    }
                }]
            }),
        ),
        (
            200,
            json!({
                "model": "claude-opus-5-5",
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "role": "assistant", "content": "done on fallback" }
                }]
            }),
        ),
    ])));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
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
                    line.to_ascii_lowercase()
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
            let req_body: serde_json::Value = serde_json::from_slice(&raw[header_end..header_end + len]).unwrap();
            seen_models_srv
                .lock()
                .unwrap()
                .push(req_body["model"].as_str().unwrap_or("").to_string());
            let (status, body) = replies.lock().unwrap().pop_front().unwrap();
            let payload = body.to_string();
            let reason = if status == 200 { "OK" } else { "ERR" };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        base_url: Some(format!("http://{addr}")),
        api_key: Some("k".to_string()),
        model: Some("claude-sonnet-5-5".to_string()),
        fallback_models: Some(vec!["claude-opus-5-5".to_string()]),
        terminal: Some(Arc::new(|_| {
            Box::pin(async {
                app::worker::agent::TerminalOutput {
                    exit_code: 0,
                    stdout: "hi".to_string(),
                    ..Default::default()
                }
            })
        })),
        is_root: Some(Arc::new(|| false)),
        request_retries: Some(1),
        retry_backoff_base_ms: Some(1),
        trace: Some(sink.clone()),
        ..Default::default()
    });

    let res = client.post("fallback test", PostOptions::default()).await;
    assert!(res.ok, "unexpected failure: {}", res.snippet);
    assert_eq!(res.snippet, "done on fallback");
    assert_eq!(
        *seen_models.lock().unwrap(),
        vec![
            "claude-sonnet-5-5",
            "claude-sonnet-5-5",
            "claude-opus-5-5",
            "claude-opus-5-5",
        ]
    );

    let steps = sink.steps.lock().unwrap();
    assert!(steps.iter().any(|s| {
        s.step_type == "retry"
            && s.content
                .as_deref()
                .unwrap_or("")
                .contains("Switching to fallback model claude-opus-5-5")
    }));
}
