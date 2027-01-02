mod common;

use std::collections::HashMap;
use std::fs;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::worker::agent::{AgentClient, AgentClientOptions, Spawner};
use app::worker::github::GitHubApi;
use app::worker::ops::code_scanning_autofix::{
    CodeScanningAutofixDeps, build_code_scanning_prompt, code_scanning_branch_name, plan_code_scanning_fixes,
    run_code_scanning_autofix,
};
use app::worker::ops::security::{
    CodeScanningAlert, code_scanning_alert_from_value, fetch_open_code_scanning_alerts_result,
};
use app::worker::proc::ProcResult;
use common::{HttpStub, StubResponse};
use serde_json::{Value, json};

fn sample_alert_json(number: i64, rule_id: &str, severity: &str, git_ref: &str, path: &str) -> Value {
    json!({
        "number": number,
        "state": "open",
        "url": format!("https://api.github.com/repos/o/r/code-scanning/alerts/{number}"),
        "html_url": format!("https://github.com/o/r/security/code-scanning/{number}"),
        "created_at": "2026-12-27T10:00:53Z",
        "rule": {
            "id": rule_id,
            "name": rule_id,
            "severity": "warning",
            "security_severity_level": severity,
            "description": format!("Description for {rule_id}"),
            "full_description": format!("Full description for {rule_id}"),
            "help": format!("# Help for {rule_id}\nFix the root cause.")
        },
        "tool": { "name": "CodeQL", "version": "2.27.7" },
        "most_recent_instance": {
            "ref": git_ref,
            "commit_sha": "deadbeef",
            "state": "open",
            "message": { "text": format!("Finding message for #{number}") },
            "location": {
                "path": path,
                "start_line": 12,
                "end_line": 15,
                "start_column": 1,
                "end_column": 20
            }
        }
    })
}

fn sample_alert(number: i64, rule_id: &str, severity: &str, git_ref: &str, path: &str) -> CodeScanningAlert {
    code_scanning_alert_from_value(&sample_alert_json(number, rule_id, severity, git_ref, path)).expect("valid alert")
}

fn run_git_ok(cwd: Option<&str>, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = cmd.args(args).output().expect("git runs");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn make_temp_dir(prefix: &str) -> String {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("{prefix}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&path).expect("mkdir temp");
    path.to_string_lossy().to_string()
}

fn setup_bare_repo() -> (String, String) {
    let base = make_temp_dir("cs-git-test");
    let bare = format!("{base}/repo.git");
    let seed = format!("{base}/seed");
    run_git_ok(None, &["init", "--bare", "-b", "main", &bare]);
    run_git_ok(None, &["clone", &bare, &seed]);
    run_git_ok(Some(&seed), &["config", "user.name", "Test"]);
    run_git_ok(Some(&seed), &["config", "user.email", "test@example.com"]);
    fs::write(format!("{seed}/app.js"), "const x = 1;\n").unwrap();
    run_git_ok(Some(&seed), &["add", "."]);
    run_git_ok(Some(&seed), &["commit", "-m", "init"]);
    run_git_ok(Some(&seed), &["push", "origin", "main"]);
    (base, bare)
}

fn stub_agent(mode: &'static str) -> Arc<AgentClient> {
    let spawner: Arc<Spawner> = Arc::new(move |argv, opts| {
        let spec_path = &argv[2];
        let spec: Value = serde_json::from_str(&fs::read_to_string(spec_path).unwrap()).unwrap();
        let result_file = spec["resultFile"].as_str().unwrap();
        let workdir = opts.cwd.as_deref().unwrap_or(spec["workdir"].as_str().unwrap());
        match mode {
            "edit_and_commit" => {
                fs::write(format!("{workdir}/app.js"), "const x = 2;\n").unwrap();
                run_git_ok(Some(workdir), &["add", "app.js"]);
                run_git_ok(Some(workdir), &["commit", "-m", "fix(security): fix finding"]);
            }
            "edit_only" => {
                fs::write(format!("{workdir}/app.js"), "const x = 3;\n").unwrap();
            }
            _ => {}
        }
        let payload = json!({
            "ok": true,
            "completed": true,
            "failed": false,
            "partial": false,
            "interrupted": false,
            "apiCalls": 1,
            "finalResponse": format!("stubbed mode={mode}")
        });
        fs::write(result_file, payload.to_string()).unwrap();
        ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    Arc::new(AgentClient::new(AgentClientOptions {
        python: Some("python3".to_string()),
        root: Some("/tmp".to_string()),
        driver: Some("/tmp/driver.py".to_string()),
        spawn: Some(spawner),
        api_key: Some("test-key".to_string()),
        is_root: Some(Arc::new(|| false)),
        ..Default::default()
    }))
}

#[test]
fn code_scanning_alert_from_value_parses_real_payload() {
    let alert = sample_alert(
        17,
        "rust/hard-coded-cryptographic-value",
        "critical",
        "refs/heads/main",
        "src/proxy/vpn/openvpn/crypto.rs",
    );
    assert_eq!(alert.number, 17);
    assert_eq!(alert.rule.id, "rust/hard-coded-cryptographic-value");
    assert_eq!(alert.rule.security_severity_level.as_deref(), Some("critical"));
    assert_eq!(alert.tool_name, "CodeQL");
    assert_eq!(alert.most_recent_instance.location.start_line, 12);
    assert_eq!(alert.most_recent_instance.location.end_line, 15);
    assert!(code_scanning_alert_from_value(&json!({ "number": 0, "rule": { "id": "x" } })).is_none());
}

#[test]
fn plan_code_scanning_fixes_groups_by_rule_and_sorts_by_severity() {
    let alerts = vec![
        sample_alert(1, "js/identity-replacement", "medium", "refs/heads/main", "a.ts"),
        sample_alert(2, "js/xss-through-dom", "high", "refs/heads/main", "b.tsx"),
        sample_alert(3, "js/xss-through-dom", "critical", "refs/heads/main", "c.tsx"),
        sample_alert(2, "js/xss-through-dom", "high", "refs/heads/main", "b.tsx"),
    ];
    let plans = plan_code_scanning_fixes("o/r", "main", &alerts);
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0].rule_id, "js/xss-through-dom");
    assert_eq!(plans[0].severity, "critical");
    assert_eq!(plans[0].alerts.len(), 2);
    assert_eq!(plans[1].rule_id, "js/identity-replacement");
}

#[test]
fn plan_code_scanning_fixes_filters_non_default_branch_alerts() {
    let alerts = vec![
        sample_alert(1, "js/xss-through-dom", "high", "refs/heads/feature", "a.tsx"),
        sample_alert(2, "js/xss-through-dom", "high", "refs/heads/main", "b.tsx"),
        sample_alert(3, "js/xss-through-dom", "high", "refs/heads/main", ""),
    ];
    let plans = plan_code_scanning_fixes("o/r", "main", &alerts);
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].alerts.len(), 1);
    assert_eq!(plans[0].alerts[0].number, 2);
}

#[test]
fn code_scanning_branch_name_is_deterministic_and_git_safe() {
    let plans = plan_code_scanning_fixes(
        "o/r",
        "main",
        &[sample_alert(
            1,
            "rust/hard-coded-cryptographic-value",
            "critical",
            "refs/heads/main",
            "src/a.rs",
        )],
    );
    let b1 = code_scanning_branch_name(&plans[0]);
    let b2 = code_scanning_branch_name(&plans[0]);
    assert_eq!(b1, b2);
    assert!(b1.starts_with("fix/code-scanning-rust-hard-coded-cryptographic-value-"));
    assert!(!b1.contains(' '));
}

#[test]
fn build_code_scanning_prompt_includes_rule_help_and_locations() {
    let plans = plan_code_scanning_fixes(
        "o/r",
        "main",
        &[sample_alert(
            4,
            "rust/weak-sensitive-data-hashing",
            "high",
            "refs/heads/main",
            "src/proxy/auth.rs",
        )],
    );
    let prompt = build_code_scanning_prompt(&plans[0], "main");
    assert!(prompt.contains("rust/weak-sensitive-data-hashing"));
    assert!(prompt.contains("src/proxy/auth.rs:12-15"));
    assert!(prompt.contains("Fix the root cause."));
    assert!(prompt.contains("Do NOT push"));
}

fn test_api(base_url: &str) -> GitHubApi {
    GitHubApi::with_options(
        "1",
        "",
        Some(base_url.to_string()),
        Some(1),
        Some(5_000),
        HashMap::new(),
    )
}

#[laravel::test]
async fn fetch_open_code_scanning_alerts_treats_disabled_as_unavailable_ok(_app: laravel::Application) {
    let stub = HttpStub::start(|req| {
        if req.path.contains("/code-scanning/alerts") {
            return StubResponse::json(
                403,
                json!({ "message": "Code scanning is not enabled for this repository." }),
            );
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let api = test_api(&stub.base_url);
    let res = fetch_open_code_scanning_alerts_result(&api, "o/r", "tok").await;
    assert!(res.ok);
    assert!(res.unavailable);
    assert!(res.alerts.is_empty());
}

#[laravel::test]
async fn fetch_open_code_scanning_alerts_paginates_link_header(_app: laravel::Application) {
    let stub = HttpStub::start(|req| {
        if req.path.contains("after=page2") {
            return StubResponse::json(
                200,
                json!([sample_alert_json(101, "js/xss", "high", "refs/heads/main", "a.ts")]),
            );
        }
        if req.path.contains("/code-scanning/alerts") {
            let items: Vec<Value> = (1..=100)
                .map(|i| sample_alert_json(i, "js/xss", "high", "refs/heads/main", "a.ts"))
                .collect();
            let mut resp = StubResponse::json(200, Value::Array(items));
            resp.headers.push((
                "Link".to_string(),
                "<https://api.github.com/repos/o/r/code-scanning/alerts?state=open&per_page=100&after=page2>; rel=\"next\""
                    .to_string(),
            ));
            return resp;
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let api = test_api(&stub.base_url);
    let res = fetch_open_code_scanning_alerts_result(&api, "o/r", "tok").await;
    assert!(res.ok);
    assert!(!res.unavailable);
    assert_eq!(res.alerts.len(), 101);
}

#[laravel::test]
async fn run_code_scanning_autofix_clones_invokes_agent_pushes_and_opens_pr(_app: laravel::Application) {
    let (base, bare) = setup_bare_repo();
    let created_pr: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let created_in = created_pr.clone();
    let stub = HttpStub::start(move |req| {
        if req.method == "GET" && req.path.contains("/code-scanning/alerts") {
            return StubResponse::json(
                200,
                json!([sample_alert_json(
                    1,
                    "js/xss-through-dom",
                    "high",
                    "refs/heads/main",
                    "app.js"
                )]),
            );
        }
        if req.method == "GET" && req.path == "/repos/o/r" {
            return StubResponse::json(200, json!({ "default_branch": "main" }));
        }
        if req.method == "GET" && req.path.starts_with("/repos/o/r/pulls") {
            return StubResponse::json(200, json!([]));
        }
        if req.method == "POST" && req.path == "/repos/o/r/pulls" {
            *created_in.lock().unwrap() = serde_json::from_str(&req.body).ok();
            return StubResponse::json(201, json!({ "number": 42 }));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let bare_url = bare.clone();
    let summary = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: Arc::new(test_api(&stub.base_url)),
            agent: stub_agent("edit_and_commit"),
            dry: false,
            report: Arc::new(|_| {}),
            max_per_repo: Some(3),
            max_total_plans: Some(5),
            clone_url_override: Some(Arc::new(move |_, _| bare_url.clone())),
        },
        "tok",
        &["o/r".to_string()],
    )
    .await;
    assert_eq!(summary.opened, 1);
    assert_eq!(summary.failed, 0);
    let body = created_pr.lock().unwrap().clone().expect("PR created");
    assert!(body["title"].as_str().unwrap().contains("js/xss-through-dom"));
    let _ = fs::remove_dir_all(&base);
}

#[laravel::test]
async fn run_code_scanning_autofix_auto_commits_uncommitted_agent_edits(_app: laravel::Application) {
    let (base, bare) = setup_bare_repo();
    let stub = HttpStub::start(move |req| {
        if req.method == "GET" && req.path.contains("/code-scanning/alerts") {
            return StubResponse::json(
                200,
                json!([sample_alert_json(
                    1,
                    "js/identity-replacement",
                    "medium",
                    "refs/heads/main",
                    "app.js"
                )]),
            );
        }
        if req.method == "GET" && req.path == "/repos/o/r" {
            return StubResponse::json(200, json!({ "default_branch": "main" }));
        }
        if req.method == "GET" && req.path.starts_with("/repos/o/r/pulls") {
            return StubResponse::json(200, json!([]));
        }
        if req.method == "POST" && req.path == "/repos/o/r/pulls" {
            return StubResponse::json(201, json!({ "number": 43 }));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let bare_url = bare.clone();
    let summary = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: Arc::new(test_api(&stub.base_url)),
            agent: stub_agent("edit_only"),
            dry: false,
            report: Arc::new(|_| {}),
            max_per_repo: Some(3),
            max_total_plans: Some(5),
            clone_url_override: Some(Arc::new(move |_, _| bare_url.clone())),
        },
        "tok",
        &["o/r".to_string()],
    )
    .await;
    assert_eq!(summary.opened, 1);
    assert_eq!(summary.manual, 0);
    let _ = fs::remove_dir_all(&base);
}

#[laravel::test]
async fn run_code_scanning_autofix_skips_existing_open_pr_without_cloning(_app: laravel::Application) {
    let stub = HttpStub::start(|req| {
        if req.method == "GET" && req.path.contains("/code-scanning/alerts") {
            return StubResponse::json(
                200,
                json!([sample_alert_json(1, "js/xss", "high", "refs/heads/main", "app.js")]),
            );
        }
        if req.method == "GET" && req.path == "/repos/o/r" {
            return StubResponse::json(200, json!({ "default_branch": "main" }));
        }
        if req.method == "GET" && req.path.starts_with("/repos/o/r/pulls") {
            return StubResponse::json(200, json!([{ "number": 99 }]));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let summary = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: Arc::new(test_api(&stub.base_url)),
            agent: stub_agent("noop"),
            dry: false,
            report: Arc::new(|_| {}),
            max_per_repo: Some(1),
            max_total_plans: Some(1),
            clone_url_override: Some(Arc::new(|_, _| "/does/not/exist".to_string())),
        },
        "tok",
        &["o/r".to_string()],
    )
    .await;
    assert_eq!(summary.already_open, 1);
    assert_eq!(summary.opened, 0);
    assert_eq!(summary.failed, 0);
}

#[laravel::test]
async fn run_code_scanning_autofix_no_diff_opens_no_pr(_app: laravel::Application) {
    let (base, bare) = setup_bare_repo();
    let stub = HttpStub::start(|req| {
        if req.method == "GET" && req.path.contains("/code-scanning/alerts") {
            return StubResponse::json(
                200,
                json!([sample_alert_json(1, "js/xss", "high", "refs/heads/main", "app.js")]),
            );
        }
        if req.method == "GET" && req.path == "/repos/o/r" {
            return StubResponse::json(200, json!({ "default_branch": "main" }));
        }
        if req.method == "GET" && req.path.starts_with("/repos/o/r/pulls") {
            return StubResponse::json(200, json!([]));
        }
        StubResponse::json(500, json!({ "message": "must not open PR" }))
    });
    let bare_url = bare.clone();
    let summary = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: Arc::new(test_api(&stub.base_url)),
            agent: stub_agent("noop"),
            dry: false,
            report: Arc::new(|_| {}),
            max_per_repo: Some(3),
            max_total_plans: Some(5),
            clone_url_override: Some(Arc::new(move |_, _| bare_url.clone())),
        },
        "tok",
        &["o/r".to_string()],
    )
    .await;
    assert_eq!(summary.opened, 0);
    assert_eq!(summary.manual, 1);
    assert_eq!(summary.failed, 0);
    let _ = fs::remove_dir_all(&base);
}

#[laravel::test]
async fn run_code_scanning_autofix_dry_run_touches_nothing(_app: laravel::Application) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let lines_in = lines.clone();
    let stub = HttpStub::start(|req| {
        if req.method == "GET" && req.path.contains("/code-scanning/alerts") {
            return StubResponse::json(
                200,
                json!([sample_alert_json(1, "js/xss", "high", "refs/heads/main", "app.js")]),
            );
        }
        if req.method == "GET" && req.path == "/repos/o/r" {
            return StubResponse::json(200, json!({ "default_branch": "main" }));
        }
        StubResponse::json(500, json!({ "message": "must not mutate in dry run" }))
    });
    let summary = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: Arc::new(test_api(&stub.base_url)),
            agent: stub_agent("noop"),
            dry: true,
            report: Arc::new(move |line| lines_in.lock().unwrap().push(line)),
            max_per_repo: Some(3),
            max_total_plans: Some(5),
            clone_url_override: Some(Arc::new(|_, _| "/does/not/exist".to_string())),
        },
        "tok",
        &["o/r".to_string()],
    )
    .await;
    assert_eq!(summary.opened, 0);
    assert_eq!(summary.failed, 0);
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("dry run: would open Hermes autofix PR"))
    );
}

#[laravel::test]
async fn run_code_scanning_autofix_per_repo_cap_leaves_rest(_app: laravel::Application) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let lines_in = lines.clone();
    let stub = HttpStub::start(|req| {
        if req.method == "GET" && req.path.contains("/code-scanning/alerts") {
            return StubResponse::json(
                200,
                json!([
                    sample_alert_json(1, "rule/a", "critical", "refs/heads/main", "a.rs"),
                    sample_alert_json(2, "rule/b", "high", "refs/heads/main", "b.rs"),
                    sample_alert_json(3, "rule/c", "medium", "refs/heads/main", "c.rs")
                ]),
            );
        }
        if req.method == "GET" && req.path == "/repos/o/r" {
            return StubResponse::json(200, json!({ "default_branch": "main" }));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let summary = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: Arc::new(test_api(&stub.base_url)),
            agent: stub_agent("noop"),
            dry: true,
            report: Arc::new(move |line| lines_in.lock().unwrap().push(line)),
            max_per_repo: Some(1),
            max_total_plans: Some(5),
            clone_url_override: None,
        },
        "tok",
        &["o/r".to_string()],
    )
    .await;
    assert_eq!(summary.per_repo[0].fixable, 3);
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("left for the next run"))
    );
}
