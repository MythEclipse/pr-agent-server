use std::sync::{Arc, Mutex};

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
