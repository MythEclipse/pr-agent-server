use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::worker::hermes_agent::{AgentClient, AgentClientOptions, PostOptions};
use app::worker::proc::{ProcResult, SpawnOptions};
use app::worker::report::Report;
use app::worker::state::{load_fix_state, save_fix_state_entry};
use serde_json::{Value, json};

fn unique_temp_dir(name: &str) -> std::path::PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("pr-agent-parallel-{}-{name}-{stamp}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[tokio::test]
async fn fix_state_entry_merges_concurrent_prs_without_lost_updates() {
    let dir = unique_temp_dir("state");
    let file = dir.join("fix-state.json").to_string_lossy().to_string();

    let mut handles = Vec::new();
    for pr in 1..=16 {
        let file = file.clone();
        handles.push(tokio::spawn(async move {
            let entry = json!({
                "sha": format!("sha-{pr}"),
                "fix_commits": pr,
            });
            save_fix_state_entry(&file, "acme/widgets", &pr.to_string(), Some(&entry));
        }));
    }
    for handle in handles {
        handle.await.expect("join state writer");
    }

    let state = load_fix_state(Some(&file));
    let repo_map = state
        .get("acme/widgets")
        .and_then(|v| v.as_object())
        .expect("repo map exists");
    assert_eq!(repo_map.len(), 16, "all 16 concurrent PR entries must survive");
    for pr in 1..=16 {
        let sha = repo_map
            .get(&pr.to_string())
            .and_then(|e| e.get("sha"))
            .and_then(|v| v.as_str());
        assert_eq!(sha, Some(format!("sha-{pr}").as_str()));
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn hermes_client_runs_concurrently_and_enforces_max_concurrency() {
    // Only set if absent so we don't fight other tests in this binary.
    if std::env::var("PR_AGENT_HERMES_API_KEY").unwrap_or_default().is_empty() {
        unsafe { std::env::set_var("PR_AGENT_HERMES_API_KEY", "test-key") };
    }

    let dir = unique_temp_dir("hermes");
    let workdir = dir.join("work");
    fs::create_dir_all(&workdir).expect("create workdir");
    let workdir_str = workdir.to_string_lossy().to_string();

    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let in_flight_c = in_flight.clone();
    let peak_c = peak.clone();

    let spawn: Arc<dyn Fn(&[String], &SpawnOptions) -> ProcResult + Send + Sync> =
        Arc::new(move |argv: &[String], _opts: &SpawnOptions| {
            let now = in_flight_c.fetch_add(1, Ordering::SeqCst) + 1;
            peak_c.fetch_max(now, Ordering::SeqCst);

            let spec_path = Path::new(argv.get(2).map(String::as_str).unwrap_or(""));
            let result_path = fs::read_to_string(spec_path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .and_then(|v| v.get("resultFile").and_then(|r| r.as_str()).map(str::to_string))
                .expect("resultFile in spec");

            std::thread::sleep(Duration::from_millis(80));

            let body = json!({
                "ok": true,
                "completed": true,
                "finalResponse": "ok"
            });
            fs::write(&result_path, body.to_string()).expect("write result file");

            in_flight_c.fetch_sub(1, Ordering::SeqCst);
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        });

    let client = Arc::new(AgentClient::new(AgentClientOptions {
        python: Some("/bin/true".to_string()),
        root: Some(dir.to_string_lossy().to_string()),
        spawn: Some(spawn),
        is_root: Some(Arc::new(|| false)),
        max_concurrency: Some(2),
        ..Default::default()
    }));

    let mut handles = Vec::new();
    for _ in 0..4 {
        let client = client.clone();
        let workdir_str = workdir_str.clone();
        handles.push(tokio::spawn(async move {
            client
                .post(
                    "fix it",
                    PostOptions {
                        workdir: Some(workdir_str),
                        label: Some("same_label".to_string()),
                        timeout_sec: Some(10),
                        session_id: None,
                    },
                )
                .await
        }));
    }

    for handle in handles {
        let res = handle.await.expect("join hermes call");
        assert!(res.ok, "unexpected failure: {}", res.snippet);
    }

    let observed_peak = peak.load(Ordering::SeqCst);
    assert_eq!(observed_peak, 2, "must run 2 Hermes calls concurrently and cap at 2");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn report_take_lines_drains_in_order() {
    let report = Report::new();
    report.push("a");
    report.push("b");
    assert_eq!(report.take_lines(), vec!["a", "b"]);
    assert!(report.take_lines().is_empty());
}
