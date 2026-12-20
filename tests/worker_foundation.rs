use std::collections::HashSet;
use std::fs;

use app::worker::deps::Workdirs;
use app::worker::git::{
    GitResult, is_protected_push_error, is_workflow_push_error, push_ref, push_urls, redact_credentials, tail,
};
use app::worker::lock::{WorkerLock, start_time_from_stat};
use app::worker::proc::{SpawnOptions, spawn_sync};
use app::worker::state::{
    FixState, already_fixed, attempt_count, bad_bump_reason, budget_run_count, bump_attempt, bump_budget_run,
    bump_conflict_run, conflict_run_count, get_skip_reason, load_fix_state, mark_bad_bump, mark_fixed,
    mark_rebase_step, mark_skip, mark_skip_notified, prune_closed_fix_state, rebase_requested_at, rebase_step_at,
    save_fix_state, should_retry_ai_fix, was_skip_notified,
};
use app::worker::templates::template_body;

fn tmp(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("pr-agent-test-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().to_string()
}

#[test]
fn proc_runs_commands_reports_exit_codes_and_timeouts() {
    let ok = spawn_sync(&["sh", "-c", "echo hi; echo err >&2"], &SpawnOptions::default()).unwrap();
    assert_eq!(ok.code, 0);
    assert_eq!(ok.stdout.trim(), "hi");
    assert_eq!(ok.stderr.trim(), "err");

    let failed = spawn_sync(&["sh", "-c", "exit 3"], &SpawnOptions::default()).unwrap();
    assert_eq!(failed.code, 3);

    let timed = spawn_sync(
        &["sh", "-c", "sleep 5"],
        &SpawnOptions {
            timeout_ms: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(timed.code, 124);
    assert!(timed.exited_due_to_timeout);
    assert!(timed.stdout.is_empty());
    assert!(timed.stderr.is_empty());

    let missing = spawn_sync(&["definitely-not-a-real-binary-xyz"], &SpawnOptions::default());
    assert!(missing.is_err());
}

#[test]
fn git_helpers_redact_and_tail_and_classify_push_errors() {
    let redacted =
        redact_credentials("fatal: unable to access 'https://x-access-token:secretvalue@github.com/a/b.git/'");
    assert!(!redacted.contains("secretvalue"));
    assert!(redacted.contains("[REDACTED]@github.com"));
    assert_eq!(tail("abcdef", 3), "def");
    assert_eq!(tail("ab", 3), "ab");

    let urls = push_urls("fork/repo", "apptoken", "pattoken");
    assert_eq!(urls.len(), 2);
    assert_eq!(urls[0].kind.as_str(), "pat");
    assert!(urls[0].url.contains("pattoken"));
    assert_eq!(urls[1].kind.as_str(), "app");
    let app_only = push_urls("fork/repo", "apptoken", "");
    assert_eq!(app_only.len(), 1);
    assert_eq!(app_only[0].kind.as_str(), "app");

    assert!(is_protected_push_error(
        "remote: error: GH006: Protected branch update failed"
    ));
    assert!(!is_protected_push_error("remote: Permission to repo denied"));
    assert!(is_workflow_push_error(
        "refusing to allow a GitHub App to create or update workflow"
    ));
}

#[test]
fn push_ref_falls_back_from_pat_to_app_and_stops_on_protected() {
    let workdir = tmp("pushref");
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let calls_runner = calls.clone();
    let runner = move |args: &[String], _cwd: Option<&str>, _timeout: Option<u64>| {
        let url = args
            .iter()
            .find(|a| a.contains("x-access-"))
            .cloned()
            .unwrap_or_default();
        calls_runner.lock().unwrap().push(url.clone());
        if url.contains("pattoken") {
            GitResult {
                code: 1,
                stdout: String::new(),
                stderr: "fatal: workflows permission is missing".to_string(),
            }
        } else {
            GitResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    };
    let result = push_ref(
        &workdir,
        "fork/repo",
        "HEAD:refs/heads/x",
        "refs/heads/x",
        "apptoken",
        false,
        None,
        "pattoken",
        Some(&runner),
    );
    // Workflow-permission refusal stops immediately: the App token cannot help.
    assert!(!result.ok);
    assert!(result.detail.contains("workflows"));
    assert_eq!(calls.lock().unwrap().len(), 1);

    let calls2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let calls2_runner = calls2.clone();
    let runner2 = move |args: &[String], _cwd: Option<&str>, _timeout: Option<u64>| {
        let url = args
            .iter()
            .find(|a| a.contains("x-access-"))
            .cloned()
            .unwrap_or_default();
        calls2_runner.lock().unwrap().push(url.clone());
        if url.contains("pattoken") {
            GitResult {
                code: 1,
                stdout: String::new(),
                stderr: "transient network failure".to_string(),
            }
        } else {
            GitResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    };
    let result = push_ref(
        &workdir,
        "fork/repo",
        "HEAD:refs/heads/x",
        "refs/heads/x",
        "apptoken",
        true,
        Some("deadbeef"),
        "pattoken",
        Some(&runner2),
    );
    assert!(result.ok);
    assert_eq!(result.detail, "app push ok");
    assert_eq!(calls2.lock().unwrap().len(), 2);

    let protected = |_args: &[String], _cwd: Option<&str>, _timeout: Option<u64>| GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "GH006: protected branch hook declined".to_string(),
    };
    let result = push_ref(
        &workdir,
        "fork/repo",
        "HEAD:refs/heads/x",
        "refs/heads/x",
        "apptoken",
        false,
        None,
        "pattoken",
        Some(&protected),
    );
    assert!(!result.ok);
    assert!(result.protected);
}

#[test]
fn state_tracks_attempts_budgets_conflicts_and_skips_per_head_sha() {
    let mut state: FixState = serde_json::Map::new();
    let repo = "acme/widget";
    let pr = "7";

    assert_eq!(bump_attempt(&mut state, repo, pr, "sha1"), 1);
    assert_eq!(bump_attempt(&mut state, repo, pr, "sha1"), 2);
    assert_eq!(attempt_count(&mut state, repo, pr, "sha1"), 2);
    assert_eq!(attempt_count(&mut state, repo, pr, "sha2"), 0);
    assert_eq!(bump_attempt(&mut state, repo, pr, "sha2"), 1);

    assert_eq!(bump_budget_run(&mut state, repo, pr, "sha1"), 1);
    assert_eq!(budget_run_count(&mut state, repo, pr, "sha1"), 1);
    assert_eq!(bump_conflict_run(&mut state, repo, pr, "sha1"), 1);
    assert_eq!(conflict_run_count(&mut state, repo, pr, "sha1"), 1);

    mark_bad_bump(&mut state, repo, pr, "sha1", "bump breaks build", None);
    assert_eq!(
        bad_bump_reason(&mut state, repo, pr, "sha1").as_deref(),
        Some("bump breaks build")
    );
    assert_eq!(bad_bump_reason(&mut state, repo, pr, "sha2"), None);

    assert!(!already_fixed(&mut state, repo, pr, "sha1"));
    mark_fixed(&mut state, repo, pr, "sha1", 2, None);
    assert!(already_fixed(&mut state, repo, pr, "sha1"));
    assert!(!should_retry_ai_fix(&mut state, repo, pr, "sha1", "dependabot[bot]"));
    assert!(!should_retry_ai_fix(&mut state, repo, pr, "sha1", "someone"));
    mark_fixed(&mut state, repo, pr, "sha2", 0, None);
    assert!(should_retry_ai_fix(&mut state, repo, pr, "sha2", "dependabot[bot]"));

    assert_eq!(get_skip_reason(&mut state, repo, pr, "sha3"), None);
    mark_skip(&mut state, repo, pr, "sha3", "needs manual fix", None);
    assert_eq!(
        get_skip_reason(&mut state, repo, pr, "sha3").as_deref(),
        Some("needs manual fix")
    );
    assert!(!was_skip_notified(&mut state, repo, pr, "sha3"));
    mark_skip_notified(&mut state, repo, pr, None);
    assert!(was_skip_notified(&mut state, repo, pr, "sha3"));

    mark_rebase_step(&mut state, repo, pr, "sha4", "push", None, Some(1000));
    assert_eq!(rebase_step_at(&mut state, repo, pr, "sha4").as_deref(), Some("push"));
    assert_eq!(rebase_requested_at(&mut state, repo, pr, "sha4"), Some(1000));
    assert_eq!(rebase_step_at(&mut state, repo, pr, "sha5"), None);

    // Legacy bare-string entries migrate to the dict shape on access.
    let mut legacy: FixState = serde_json::from_str(r#"{"acme/widget":{"9":"oldsha"}}"#).unwrap();
    assert!(already_fixed(&mut legacy, repo, "9", "oldsha"));
    assert_eq!(legacy["acme/widget"]["9"]["sha"], "oldsha");
}

#[test]
fn state_persists_and_prunes_closed_prs() {
    let dir = tmp("state");
    let file = format!("{dir}/fix.json");
    let mut state = load_fix_state(Some(&file));
    mark_fixed(&mut state, "acme/widget", "1", "sha", 1, Some(&file));
    mark_fixed(&mut state, "acme/widget", "2", "sha", 1, Some(&file));
    mark_fixed(&mut state, "acme/other", "3", "sha", 1, Some(&file));

    let reloaded = load_fix_state(Some(&file));
    assert!(already_fixed(&mut reloaded.clone(), "acme/widget", "1", "sha"));

    let open: HashSet<String> = ["acme/widget/1".to_string()].into_iter().collect();
    // With only 1 open PR the prune threshold (5) short-circuits.
    assert_eq!(prune_closed_fix_state(&mut state, &open, None), 0);
    let removed = prune_closed_fix_state(&mut state, &open, Some(0));
    assert_eq!(removed, 2);
    assert!(state.contains_key("acme/widget"));
    assert!(!state.contains_key("acme/other"));
    save_fix_state(&file, &state);
    assert!(fs::read_to_string(&file).unwrap().starts_with('{'));
}

#[test]
fn lock_claims_releases_and_steals_stale_files() {
    let dir = tmp("lock");
    let path = format!("{dir}/worker.lock");

    let lock = WorkerLock::acquire(&path).unwrap().expect("first claim succeeds");
    assert!(WorkerLock::acquire(&path).unwrap().is_none(), "live holder blocks");
    let content = fs::read_to_string(&path).unwrap();
    assert!(content.starts_with(&std::process::id().to_string()));
    lock.release();
    assert!(!std::path::Path::new(&path).exists());

    // A dead PID is a stale lock and gets stolen.
    fs::write(&path, "999999999 12345").unwrap();
    let stolen = WorkerLock::acquire(&path).unwrap().expect("stale lock is stolen");
    stolen.release();
}

#[test]
fn start_time_parser_handles_parens_in_comm() {
    let stat = "123 (weird)name) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20";
    // fields after comm: S(3) 1(4) ... 987654 is field 22
    assert_eq!(start_time_from_stat(stat).as_deref(), Some("987654"));
    assert_eq!(start_time_from_stat("garbage"), None);
}

#[test]
fn workdir_sweep_removes_closed_prs_and_old_prompt_audits() {
    let base = tmp("workdirs");
    let w = Workdirs::new(base.clone());
    let open_dir = format!("{base}/acme_widget_1");
    let closed_dir = format!("{base}/acme_widget_2");
    let prompt = format!("{base}/label-1.prompt.txt");
    fs::create_dir_all(&open_dir).unwrap();
    fs::create_dir_all(&closed_dir).unwrap();
    fs::write(&prompt, "x").unwrap();

    let open: HashSet<String> = ["acme/widget/1".to_string()].into_iter().collect();
    // Fresh directories are kept: the sweep only reclaims entries older than
    // the grace window, so an in-flight tick is never robbed of its workdir.
    assert_eq!(w.sweep_stale(&open), 0);
    assert!(w.exists(&closed_dir));
    let removed = app::worker::deps::sweep_stale_workdirs(&base, &open, Some(0), None)
        + app::worker::deps::sweep_prompt_audits(&base, Some(0), None);
    assert_eq!(removed, 2);
    assert!(w.exists(&open_dir));
    assert!(!w.exists(&closed_dir));
    assert!(!w.exists(&prompt));
}

#[test]
fn templates_are_embedded() {
    assert!(template_body("dependabot.yml").unwrap().contains("updates"));
    assert!(template_body("codeql.yml").is_some());
    assert!(template_body("nope.yml").is_none());
}

#[tokio::test]
async fn hermes_agent_refuses_to_run_as_root_before_doing_anything() {
    use app::worker::hermes_agent::{AgentClient, AgentClientOptions, PostOptions};
    let client = AgentClient::new(AgentClientOptions {
        is_root: Some(std::sync::Arc::new(|| true)),
        ..Default::default()
    });
    let result = client
        .post(
            "do something",
            PostOptions {
                workdir: Some(tmp("agent-root")),
                ..Default::default()
            },
        )
        .await;
    assert!(!result.ok);
    assert!(result.snippet.contains("must not run as root"));
}
