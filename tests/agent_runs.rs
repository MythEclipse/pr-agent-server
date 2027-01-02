use std::future::Future;
use std::io::Write;
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::models::User;
use app::services::agent_history::{self, AgentProgress, FinishAgentRun, NewAgentStep, StartAgentRun};
use app::worker::agent::{
    AgentClient, AgentClientOptions, AgentTraceSink, PostOptions, TraceFinish, TraceProgress, TraceStart, TraceStep,
};
use app::worker::proc::ProcResult;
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

#[laravel::test]
async fn agent_trace_redacts_url_credentials_in_command_and_content(app: Application) -> laravel::Result<()> {
    let admin = create_admin().await?;
    let run_id = agent_history::start_run(StartAgentRun {
        label: "agent_pr_78",
        kind: agent_history::kind_from_label("agent_pr_78"),
        repo: Some("acme/private"),
        pr: Some(78),
        model: "claude-sonnet-5-5",
        tool_name: "terminal",
        max_turns: 100,
        prompt: "Run https://user:pass@github.com/acme/private.git",
    })
    .await
    .expect("start_run id");

    agent_history::append_step(NewAgentStep {
        run_id,
        seq: 1,
        turn: 1,
        step_type: "tool",
        tool_call_id: Some("call_1"),
        tool_name: Some("terminal"),
        command: Some("git clone https://user:pass@github.com/acme/private.git"),
        content: Some("fetch failed for https://user:pass@github.com/acme/private.git"),
        exit_code: Some(1),
        timed_out: false,
        truncated_bytes: 0,
        duration_ms: None,
        prompt_tokens: None,
        completion_tokens: None,
    })
    .await;

    let detail: Value = app
        .get(format!("/api/v1/agent/runs/{run_id}"))
        .acting_as(&admin)
        .await
        .json();
    for field in ["command", "content"] {
        let value = detail["steps"][0][field].as_str().expect("step field");
        assert!(!value.contains("user:pass"), "{field} leaked credentials: {value}");
        assert!(
            value.contains("https://[REDACTED]@github.com"),
            "{field} not redacted: {value}"
        );
    }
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

struct DelayedFirstStepSink {
    inner: RecordingSink,
    delay: Duration,
    first_step: AtomicBool,
}

impl DelayedFirstStepSink {
    fn new(delay: Duration) -> Self {
        Self {
            inner: RecordingSink::default(),
            delay,
            first_step: AtomicBool::new(false),
        }
    }
}

impl AgentTraceSink for DelayedFirstStepSink {
    fn start(&self, info: TraceStart) -> Pin<Box<dyn Future<Output = Option<i64>> + Send + '_>> {
        self.inner.start(info)
    }

    fn record_step(&self, _run_id: i64, step: TraceStep) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let first = !self.first_step.swap(true, Ordering::SeqCst);
        let delay = self.delay;
        self.inner.steps.lock().unwrap().push(step);
        Box::pin(async move {
            if first {
                tokio::time::sleep(delay).await;
            }
        })
    }

    fn update_progress(&self, run_id: i64, progress: TraceProgress) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.inner.update_progress(run_id, progress)
    }

    fn finish(&self, run_id: i64, finish: TraceFinish) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.inner.finish(run_id, finish)
    }
}

#[laravel::test]
async fn agent_client_emits_trace_on_hermes_success(_app: Application) {
    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            let result_file = spec["resultFile"].as_str().unwrap();
            let _ = std::fs::write(
                result_file,
                json!({
                    "ok": true,
                    "completed": true,
                    "apiCalls": 3,
                    "finalResponse": "Done via Hermes"
                })
                .to_string(),
            );
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        })),
        ..Default::default()
    });

    let res = client
        .post(
            "inspect",
            PostOptions {
                label: Some("hermes_pr_9".to_string()),
                repo: Some("acme/widgets".to_string()),
                pr: Some(9),
                ..Default::default()
            },
        )
        .await;
    assert!(res.ok, "unexpected error: {}", res.snippet);
    assert_eq!(res.snippet, "Done via Hermes");

    let starts = sink.starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].repo.as_deref(), Some("acme/widgets"));
    assert_eq!(starts[0].pr, Some(9));

    let finishes = sink.finishes.lock().unwrap();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].status, "success");
    assert_eq!(finishes[0].turns_used, 3);
    assert_eq!(finishes[0].final_response.as_deref(), Some("Done via Hermes"));
}

#[laravel::test]
async fn agent_client_emits_budget_exhausted_on_max_iterations(_app: Application) {
    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        max_turns: Some(12),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            let result_file = spec["resultFile"].as_str().unwrap();
            let _ = std::fs::write(
                result_file,
                json!({
                    "ok": true,
                    "completed": false,
                    "apiCalls": 12,
                    "turnExitReason": "max_iterations_reached(12/12)",
                    "finalResponse": "stopped at cap"
                })
                .to_string(),
            );
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        })),
        ..Default::default()
    });

    let res = client.post("budget test", PostOptions::default()).await;
    assert!(!res.ok);
    assert!(res.snippet.contains("12-turn budget"));

    let finishes = sink.finishes.lock().unwrap();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].status, "budget_exhausted");
    assert_eq!(finishes[0].turns_used, 12);
}

#[laravel::test]
async fn agent_client_tails_events_file_into_steps_and_counters(_app: Application) {
    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            let result_file = spec["resultFile"].as_str().unwrap();
            let events_file = spec["eventsFile"].as_str().unwrap();
            let events = [
                json!({"t": 1, "seq": 1, "turn": 1, "type": "progress", "turns_used": 1, "tool_calls_count": 0, "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15, "served_model": "served-model"}),
                json!({"t": 2, "seq": 2, "turn": 1, "type": "tool", "phase": "start", "tool_call_id": "c1", "tool_name": "terminal", "command": "ls"}),
                json!({"t": 3, "seq": 3, "turn": 1, "type": "tool", "phase": "result", "tool_call_id": "c1", "tool_name": "terminal", "command": "ls", "content": "ok", "exit_code": 0, "timed_out": false, "truncated_bytes": 0, "duration_ms": 42}),
                json!({"t": 4, "seq": 4, "turn": 2, "type": "assistant", "content": "Done"}),
                json!({"t": 5, "seq": 5, "turn": 2, "type": "final", "ok": true, "completed": true, "apiCalls": 2}),
            ];
            let body: String = events.iter().map(|e| format!("{e}\n")).collect();
            let _ = std::fs::write(events_file, body);
            let _ = std::fs::write(
                result_file,
                json!({"ok": true, "completed": true, "apiCalls": 2, "finalResponse": "Done"}).to_string(),
            );
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        })),
        ..Default::default()
    });

    let res = client.post("trace test", PostOptions::default()).await;
    assert!(res.ok, "unexpected error: {}", res.snippet);

    let steps = sink.steps.lock().unwrap();
    assert_eq!(steps.len(), 3, "expected tool start, tool result and assistant steps");
    assert_eq!(steps[0].step_type, "tool");
    assert_eq!(steps[0].command.as_deref(), Some("ls"));
    assert_eq!(steps[1].exit_code, Some(0));
    assert_eq!(steps[1].duration_ms, Some(42));
    assert_eq!(steps[2].step_type, "assistant");
    assert_eq!(steps[2].content.as_deref(), Some("Done"));

    let progress = sink.progress.lock().unwrap();
    assert!(!progress.is_empty());
    assert_eq!(progress.last().unwrap().served_model.as_deref(), Some("served-model"));

    let finishes = sink.finishes.lock().unwrap();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].turns_used, 2);
    assert_eq!(finishes[0].tool_calls_count, 1);
    assert_eq!(finishes[0].prompt_tokens, 10);
    assert_eq!(finishes[0].completion_tokens, 5);
    assert_eq!(finishes[0].total_tokens, 15);
    assert_eq!(finishes[0].served_model.as_deref(), Some("served-model"));
}

#[laravel::test]
async fn agent_client_flushes_steps_before_finishing_timed_out_run(_app: Application) {
    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        timeout_sec: Some(5),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            let events_file = spec["eventsFile"].as_str().unwrap();
            let body = [
                json!({"t": 1, "seq": 1, "turn": 1, "type": "tool", "phase": "result", "tool_call_id": "c1", "tool_name": "terminal", "command": "sleep 999", "content": "", "exit_code": 124, "timed_out": true, "truncated_bytes": 0, "duration_ms": 5000}),
                json!({"t": 2, "seq": 2, "turn": 1, "type": "progress", "turns_used": 1, "tool_calls_count": 1, "prompt_tokens": 40, "completion_tokens": 8, "total_tokens": 48}),
            ]
            .iter()
            .map(|e| format!("{e}\n"))
            .collect::<String>();
            let _ = std::fs::write(events_file, body);
            ProcResult {
                code: 124,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: true,
            }
        })),
        ..Default::default()
    });

    let res = client.post("timeout trace", PostOptions::default()).await;
    assert!(!res.ok);

    let steps = sink.steps.lock().unwrap();
    assert_eq!(steps.len(), 1, "tool step must be recorded before the run finishes");
    assert!(steps[0].timed_out);
    assert_eq!(steps[0].exit_code, Some(124));

    let finishes = sink.finishes.lock().unwrap();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].status, "timed_out");
    assert_eq!(finishes[0].tool_calls_count, 1);
    assert_eq!(finishes[0].turns_used, 1);
    assert_eq!(finishes[0].total_tokens, 48);
}

#[laravel::test]
async fn agent_client_tailer_dedupes_sequences_and_ignores_unknown_or_malformed_events(_app: Application) {
    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            let result_file = spec["resultFile"].as_str().unwrap();
            let events_file = spec["eventsFile"].as_str().unwrap();
            let events = [
                json!({"t": 1, "seq": 1, "turn": 1, "type": "tool", "phase": "start", "tool_call_id": "c1", "tool_name": "terminal", "command": "first"})
                    .to_string(),
                json!({"t": 2, "seq": 1, "turn": 1, "type": "tool", "phase": "start", "tool_call_id": "c1", "tool_name": "terminal", "command": "duplicate"})
                    .to_string(),
                "{not json".to_string(),
                json!({"t": 3, "seq": 2, "turn": 1, "type": "mystery", "command": "ignored"})
                    .to_string(),
                json!({"t": 4, "seq": 3, "turn": 1, "type": "assistant", "content": "after unknown"})
                    .to_string(),
            ];
            let body = format!("{}\n", events.join("\n"));
            let _ = std::fs::write(events_file, body);
            let _ = std::fs::write(
                result_file,
                json!({"ok": true, "completed": true, "apiCalls": 3, "finalResponse": "Done"}).to_string(),
            );
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        })),
        ..Default::default()
    });

    let res = client.post("dedupe test", PostOptions::default()).await;
    assert!(res.ok, "unexpected error: {}", res.snippet);

    let steps = sink.steps.lock().unwrap();
    assert_eq!(
        steps.len(),
        2,
        "duplicate, malformed and unknown events must be skipped"
    );
    assert_eq!(steps[0].command.as_deref(), Some("first"));
    assert_eq!(steps[0].seq, 1);
    assert_eq!(steps[1].step_type, "assistant");
    assert_eq!(steps[1].content.as_deref(), Some("after unknown"));
    assert_eq!(steps[1].seq, 3);
}

#[laravel::test]
async fn agent_client_tailer_buffers_split_utf8_and_flushes_trailing_partial_line(_app: Application) {
    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            let result_file = spec["resultFile"].as_str().unwrap();
            let events_file = spec["eventsFile"].as_str().unwrap();
            let content = "café 世界 — split safely";
            let line = json!({"t": 1, "seq": 1, "turn": 1, "type": "assistant", "content": content}).to_string();
            let bytes = line.as_bytes();
            let split_at = bytes.iter().position(|b| *b >= 0x80).unwrap() + 1;
            std::fs::write(events_file, &bytes[..split_at]).unwrap();
            std::thread::sleep(Duration::from_millis(800));
            let mut file = std::fs::OpenOptions::new().append(true).open(events_file).unwrap();
            file.write_all(&bytes[split_at..]).unwrap();
            file.write_all(b"\n").unwrap();
            let trailing = json!({"t": 2, "seq": 2, "turn": 1, "type": "assistant", "content": "tail without newline"})
                .to_string();
            file.write_all(trailing.as_bytes()).unwrap();
            file.flush().unwrap();
            let _ = std::fs::write(
                result_file,
                json!({"ok": true, "completed": true, "apiCalls": 2, "finalResponse": "Done"}).to_string(),
            );
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        })),
        ..Default::default()
    });

    let res = client.post("split utf8 test", PostOptions::default()).await;
    assert!(res.ok, "unexpected error: {}", res.snippet);

    let steps = sink.steps.lock().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].content.as_deref(), Some("café 世界 — split safely"));
    assert!(!steps[0].content.as_deref().unwrap().contains('\u{fffd}'));
    assert_eq!(steps[1].content.as_deref(), Some("tail without newline"));
}

#[laravel::test]
async fn agent_client_tailer_drains_events_written_just_before_stop(_app: Application) {
    let sink = Arc::new(DelayedFirstStepSink::new(Duration::from_millis(900)));
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            let result_file = spec["resultFile"].as_str().unwrap();
            let events_file = spec["eventsFile"].as_str().unwrap();
            let early = json!({"t": 1, "seq": 1, "turn": 1, "type": "tool", "phase": "start", "tool_call_id": "c1", "tool_name": "terminal", "command": "early"});
            std::fs::write(events_file, format!("{early}\n")).unwrap();
            std::thread::sleep(Duration::from_millis(550));
            let tail = json!({"t": 2, "seq": 2, "turn": 1, "type": "tool", "phase": "result", "tool_call_id": "c1", "tool_name": "terminal", "command": "tail", "content": "after", "exit_code": 0, "timed_out": false, "truncated_bytes": 0, "duration_ms": 7});
            let progress = json!({"t": 3, "seq": 3, "turn": 4, "type": "progress", "turns_used": 4, "tool_calls_count": 1, "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120, "served_model": "drained-model"});
            let mut file = std::fs::OpenOptions::new().append(true).open(events_file).unwrap();
            file.write_all(format!("{tail}\n{progress}\n").as_bytes()).unwrap();
            file.flush().unwrap();
            let _ = std::fs::write(
                result_file,
                json!({"ok": true, "completed": true, "apiCalls": 4, "finalResponse": "Done"}).to_string(),
            );
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        })),
        ..Default::default()
    });

    let res = client.post("drain test", PostOptions::default()).await;
    assert!(res.ok, "unexpected error: {}", res.snippet);

    let steps = sink.inner.steps.lock().unwrap();
    assert_eq!(
        steps.len(),
        2,
        "events appended during the last tailer read must still flush"
    );
    assert_eq!(steps[0].command.as_deref(), Some("early"));
    assert_eq!(steps[1].command.as_deref(), Some("tail"));
    assert_eq!(steps[1].content.as_deref(), Some("after"));

    let progress = sink.inner.progress.lock().unwrap();
    assert_eq!(progress.last().unwrap().served_model.as_deref(), Some("drained-model"));
    assert_eq!(progress.last().unwrap().total_tokens, 120);

    let finishes = sink.inner.finishes.lock().unwrap();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].status, "success");
    assert_eq!(finishes[0].total_tokens, 120);
    assert_eq!(finishes[0].served_model.as_deref(), Some("drained-model"));
}

#[laravel::test]
async fn agent_client_records_trace_when_driver_missing_result_or_crashes(_app: Application) {
    for (code, stderr, expected) in [
        (0, "", "wrote no result"),
        (1, "Traceback: RuntimeError: driver crashed", "exited 1"),
    ] {
        let sink = Arc::new(RecordingSink::default());
        let stderr_text = stderr.to_string();
        let client = AgentClient::new(AgentClientOptions {
            python: Some("/bin/fake-python".to_string()),
            root: Some("/fake/hermes".to_string()),
            driver: Some("/fake/driver.py".to_string()),
            api_key: Some("k".to_string()),
            is_root: Some(Arc::new(|| false)),
            trace: Some(sink.clone()),
            spawn: Some(Arc::new(move |argv, _opts| {
                let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
                let events_file = spec["eventsFile"].as_str().unwrap();
                let events = [
                    json!({"t": 1, "seq": 1, "turn": 1, "type": "tool", "phase": "result", "tool_call_id": "c1", "tool_name": "terminal", "command": "failing-cmd", "content": "partial output", "exit_code": 1, "timed_out": false, "truncated_bytes": 0, "duration_ms": 15}),
                    json!({"t": 2, "seq": 2, "turn": 1, "type": "progress", "turns_used": 1, "tool_calls_count": 1, "prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}),
                ];
                let body: String = events.iter().map(|e| format!("{e}\n")).collect();
                std::fs::write(events_file, body).unwrap();
                ProcResult {
                    code,
                    stdout: String::new(),
                    stderr: stderr_text.clone(),
                    exited_due_to_timeout: false,
                }
            })),
            ..Default::default()
        });

        let res = client.post("failure trace test", PostOptions::default()).await;
        assert!(!res.ok);
        assert!(res.snippet.contains(expected), "unexpected snippet: {}", res.snippet);
        if code == 1 {
            assert!(res.snippet.contains("Traceback"));
        }

        let steps = sink.steps.lock().unwrap();
        assert_eq!(steps.len(), 1, "trace steps must flush on failure paths");
        assert_eq!(steps[0].command.as_deref(), Some("failing-cmd"));
        assert_eq!(steps[0].content.as_deref(), Some("partial output"));

        let finishes = sink.finishes.lock().unwrap();
        assert_eq!(finishes.len(), 1);
        assert_eq!(finishes[0].status, "failed");
        assert_eq!(finishes[0].total_tokens, 30);
    }
}

#[laravel::test]
async fn agent_client_emits_timed_out_when_driver_times_out(_app: Application) {
    let sink = Arc::new(RecordingSink::default());
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        timeout_sec: Some(5),
        is_root: Some(Arc::new(|| false)),
        trace: Some(sink.clone()),
        spawn: Some(Arc::new(|_argv, _opts| ProcResult {
            code: 124,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: true,
        })),
        ..Default::default()
    });

    let res = client.post("timeout test", PostOptions::default()).await;
    assert!(!res.ok);
    assert!(res.snippet.contains("timed out after 5s"));

    let finishes = sink.finishes.lock().unwrap();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].status, "timed_out");
}

fn run_hermes_driver_case(
    base: &std::path::Path,
    name: &str,
    install_script: Option<&str>,
    api_key: Option<&str>,
) -> (Value, Vec<Value>) {
    let driver = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/worker/hermes-driver.py");
    let case_dir = base.join(name);
    let workdir = case_dir.join("wd");
    let install_root = case_dir.join("install");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::create_dir_all(&install_root).unwrap();
    if let Some(script) = install_script {
        std::fs::write(install_root.join("run_agent.py"), script).unwrap();
    }
    let result_file = case_dir.join("result.json");
    let events_file = case_dir.join("events.jsonl");
    let spec_file = case_dir.join("spec.json");
    let spec = json!({
        "workdir": workdir.to_string_lossy(),
        "prompt": "do it",
        "systemMessage": "system",
        "maxTurns": 5,
        "model": "test-model",
        "baseUrl": "https://example.test/v1",
        "resultFile": result_file.to_string_lossy(),
        "eventsFile": events_file.to_string_lossy(),
        "toolsets": ["all"],
        "installRoot": install_root.to_string_lossy(),
    });
    std::fs::write(&spec_file, spec.to_string()).unwrap();
    let mut command = Command::new("python3");
    command.arg(&driver).arg(&spec_file);
    match api_key {
        Some(key) => {
            command.env("PR_AGENT_HERMES_API_KEY", key);
        }
        None => {
            command.env_remove("PR_AGENT_HERMES_API_KEY");
        }
    }
    let output = command.output().expect("run hermes-driver.py");
    assert!(
        output.status.success(),
        "driver failed for {name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_str(&std::fs::read_to_string(&result_file).unwrap()).unwrap();
    let events: Vec<Value> = std::fs::read_to_string(&events_file)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (result, events)
}

#[test]
fn hermes_driver_failure_paths_emit_progress_and_final_events() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("pr-agent-hermes-driver-{}-{stamp}", std::process::id()));
    let crash_script = "class AIAgent:\n    def __init__(self, **kwargs):\n        raise RuntimeError('boom https://user:pass@example.com/x')\n";

    for (name, script, key, result_expected, final_expected) in [
        (
            "no-key",
            None,
            None,
            "no PR_AGENT_HERMES_API_KEY in the environment",
            "no PR_AGENT_HERMES_API_KEY in the environment",
        ),
        (
            "import-failure",
            Some("raise ImportError('simulated deploy fault')\n"),
            Some("k"),
            "cannot import AIAgent",
            "cannot import AIAgent",
        ),
        (
            "run-exception",
            Some(crash_script),
            Some("k"),
            "RuntimeError: boom",
            "RuntimeError: boom https://[REDACTED]@example.com/x",
        ),
    ] {
        let (result, events) = run_hermes_driver_case(&base, name, script, key);
        assert_eq!(result["ok"], false, "{name}: result should be a failure");
        let result_error = result["error"].as_str().unwrap();
        assert!(result_error.contains(result_expected), "{name}: {result_error}");

        let progress = events.iter().find(|e| e["type"] == "progress").expect("progress event");
        assert_eq!(progress["served_model"], "test-model");
        assert_eq!(progress["turns_used"], 0);
        assert_eq!(progress["tool_calls_count"], 0);
        assert_eq!(progress["prompt_tokens"], 0);
        assert_eq!(progress["completion_tokens"], 0);
        assert_eq!(progress["total_tokens"], 0);

        let final_index = events.iter().position(|e| e["type"] == "final").expect("final event");
        let progress_index = events.iter().position(|e| e["type"] == "progress").unwrap();
        assert!(progress_index < final_index, "{name}: progress must precede final");
        let final_event = &events[final_index];
        assert_eq!(final_event["ok"], false);
        assert_eq!(final_event["completed"], false);
        let final_error = final_event["error"].as_str().unwrap();
        assert!(
            final_error.contains(final_expected),
            "{name}: final error {final_error}"
        );
        assert!(
            !final_error.contains("user:pass"),
            "{name}: final error leaked credentials"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn hermes_driver_enables_full_hermes_toolsets_and_features_by_default() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("pr-agent-hermes-driver-full-{}-{stamp}", std::process::id()));
    let capture = base.join("kwargs.json");
    let script = format!(
        r#"
import json
class AIAgent:
    def __init__(self, **kwargs):
        safe = {{
            k: kwargs.get(k)
            for k in (
                "enabled_toolsets",
                "disabled_toolsets",
                "skip_context_files",
                "skip_memory",
                "load_soul_identity",
                "skip_background_review",
            )
        }}
        with open({:?}, "w", encoding="utf-8") as fh:
            json.dump(safe, fh)
    def run_conversation(self, prompt, system_message=None):
        return {{"completed": True, "api_calls": 1, "final_response": "ok"}}
"#,
        capture.to_string_lossy()
    );
    let (result, _events) = run_hermes_driver_case(&base, "full-features", Some(&script), Some("k"));
    assert_eq!(result["ok"], true);
    let kwargs: Value = serde_json::from_str(&std::fs::read_to_string(&capture).unwrap()).unwrap();
    assert_eq!(kwargs["enabled_toolsets"], json!(["all"]));
    assert_eq!(kwargs["disabled_toolsets"], json!(["clarify"]));
    assert_eq!(kwargs["skip_context_files"], json!(false));
    assert_eq!(kwargs["skip_memory"], json!(false));
    assert_eq!(kwargs["load_soul_identity"], json!(true));
    assert_eq!(kwargs["skip_background_review"], json!(false));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn hermes_driver_preserves_command_without_tool_call_id() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("pr-agent-hermes-driver-noid-{}-{stamp}", std::process::id()));
    let script = r#"
class AIAgent:
    def __init__(self, **kwargs):
        self.tool_progress_callback = kwargs["tool_progress_callback"]
    def run_conversation(self, prompt, system_message=None):
        self.tool_progress_callback(
            "tool.started",
            tool_name="read_file",
            display_args={"path": "./diff/000-package.json.patch"},
        )
        self.tool_progress_callback(
            "tool.completed",
            tool_name="read_file",
            result="file contents",
            duration=0.05,
        )
        return {"completed": True, "api_calls": 1, "final_response": "ok"}
"#;
    let (result, events) = run_hermes_driver_case(&base, "no-call-id", Some(script), Some("k"));
    assert_eq!(result["ok"], true);
    let completed = events
        .iter()
        .find(|e| e["type"] == "tool" && e["phase"] == "result")
        .expect("tool result event");
    assert_eq!(completed["tool_name"], "read_file");
    assert_eq!(completed["command"], "./diff/000-package.json.patch");
    assert_eq!(completed["duration_ms"], 50);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn hermes_driver_redacts_credentials_in_trace_events() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("pr-agent-hermes-driver-redact-{}-{stamp}", std::process::id()));
    let script = r#"
class AIAgent:
    def __init__(self, **kwargs):
        self.tool_progress_callback = kwargs["tool_progress_callback"]
        self.step_callback = kwargs["step_callback"]
        self.interim_assistant_callback = kwargs["interim_assistant_callback"]
        self.session_prompt_tokens = 10
        self.session_completion_tokens = 5
        self.session_total_tokens = 15
        self.last_served_model = "served-model"
        self.model = "test-model"

    def run_conversation(self, prompt, system_message=None):
        self.tool_progress_callback(
            "tool.started",
            tool_name="terminal",
            display_args={"command": "git clone https://user:pass@github.com/acme/private.git"},
            tool_call_id="c1",
        )
        self.tool_progress_callback(
            "tool.completed",
            tool_name="terminal",
            result="fetch https://user:pass@github.com/acme/private.git",
            tool_call_id="c1",
            duration=0.5,
        )
        self.interim_assistant_callback("working on https://user:pass@github.com/acme/private.git")
        return {
            "completed": True,
            "api_calls": 1,
            "final_response": "done https://user:pass@github.com/acme/private.git",
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_tokens": 15,
            "served_model": "served-model",
        }
"#;
    let (result, events) = run_hermes_driver_case(&base, "redaction", Some(script), Some("k"));
    assert_eq!(result["ok"], true);
    assert_eq!(events.last().unwrap()["type"], "final");
    let body = events
        .iter()
        .map(|event| event.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!body.contains("user:pass"), "trace events leaked credentials: {body}");
    assert!(body.contains("https://[REDACTED]@github.com"));
    for expected in ["tool", "assistant", "progress", "final"] {
        assert!(
            events.iter().any(|event| event["type"] == expected),
            "missing {expected} event in {body}"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[laravel::test]
async fn agent_runs_api_accepts_review_kind_filter(app: Application) -> laravel::Result<()> {
    let admin = create_admin().await?;
    agent_history::start_run(StartAgentRun {
        label: "pr-agent-review-o-r-1",
        kind: agent_history::kind_from_label("pr-agent-review-o-r-1"),
        repo: Some("o/r"),
        pr: Some(1),
        model: "claude-sonnet-5-5",
        tool_name: "all",
        max_turns: 100,
        prompt: "Review PR",
    })
    .await
    .expect("review run");
    agent_history::start_run(StartAgentRun {
        label: "agent_pr_2",
        kind: agent_history::kind_from_label("agent_pr_2"),
        repo: Some("o/r"),
        pr: Some(2),
        model: "claude-sonnet-5-5",
        tool_name: "all",
        max_turns: 100,
        prompt: "Fix PR",
    })
    .await
    .expect("autofix run");

    let resp = app.get("/api/v1/agent/runs?kind=review").acting_as(&admin).await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json();
    assert_eq!(body["total"], 1);
    assert_eq!(body["rows"][0]["kind"], "review");
    Ok(())
}

#[laravel::test]
async fn agent_history_mark_interrupted_only_heals_matching_kinds(_app: Application) -> laravel::Result<()> {
    let review_id = agent_history::start_run(StartAgentRun {
        label: "pr-agent-review-o-r-10",
        kind: "review",
        repo: Some("o/r"),
        pr: Some(10),
        model: "claude-sonnet-5-5",
        tool_name: "all",
        max_turns: 100,
        prompt: "Review PR",
    })
    .await
    .expect("review run");
    let autofix_id = agent_history::start_run(StartAgentRun {
        label: "agent_pr_11",
        kind: "autofix",
        repo: Some("o/r"),
        pr: Some(11),
        model: "claude-sonnet-5-5",
        tool_name: "all",
        max_turns: 100,
        prompt: "Fix PR",
    })
    .await
    .expect("autofix run");

    let healed = agent_history::mark_interrupted(
        chrono::Utc::now() + chrono::Duration::seconds(5),
        "interrupted",
        &["review"],
    )
    .await;
    assert_eq!(healed, 1);

    let review_run = agent_history::get_run(review_id).await?.expect("review run");
    assert_eq!(review_run.status, "failed");
    assert_eq!(review_run.error.as_deref(), Some("interrupted"));

    let autofix_run = agent_history::get_run(autofix_id).await?.expect("autofix run");
    assert_eq!(autofix_run.status, "running");
    assert!(autofix_run.finished_at.is_none());
    Ok(())
}

#[laravel::test]
async fn agent_runs_api_accepts_code_scanning_kind_filter(app: Application) -> laravel::Result<()> {
    assert_eq!(
        agent_history::kind_from_label("code_scanning_o_r_abc12345"),
        "code_scanning"
    );
    let admin = create_admin().await?;
    agent_history::start_run(StartAgentRun {
        label: "code_scanning_o_r_abc12345",
        kind: agent_history::kind_from_label("code_scanning_o_r_abc12345"),
        repo: Some("o/r"),
        pr: None,
        model: "claude-sonnet-5-5",
        tool_name: "all",
        max_turns: 100,
        prompt: "Fix code scanning alert",
    })
    .await
    .expect("code_scanning run");

    let resp = app.get("/api/v1/agent/runs?kind=code_scanning").acting_as(&admin).await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json();
    assert_eq!(body["total"], 1);
    assert_eq!(body["rows"][0]["kind"], "code_scanning");
    Ok(())
}
