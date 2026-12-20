use std::fs;

use app::worker::env::bootstrap_env;
use app::worker::lock::{
    TIMER_LOCK_BUDGET_MS, WorkerLock, acquire_with_wait, lock_deferred_line, process_start_time, start_time_from_stat,
};
use app::worker::proc::{SpawnOptions, spawn_sync_compat};

fn tmp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pr-agent-wcore-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sh(script: &str, timeout_ms: Option<u64>) -> app::worker::proc::ProcResult {
    let options = SpawnOptions {
        timeout_ms,
        ..Default::default()
    };
    spawn_sync_compat(&["/bin/sh".to_string(), "-c".to_string(), script.to_string()], &options).unwrap()
}

#[test]
fn spawn_preserves_a_signalled_death() {
    let r = sh("kill -TERM $$", None);
    assert_eq!(r.code, 143);
    assert!(!r.exited_due_to_timeout);
    assert!(r.stderr.contains("killed by SIGTERM"));

    let r = sh("kill -KILL $$", None);
    assert_eq!(r.code, 137);
}

#[test]
fn spawn_ordinary_exit_success_and_timeout_unchanged() {
    let r = sh("exit 3", None);
    assert_eq!(r.code, 3);
    assert!(!r.exited_due_to_timeout);

    let r = sh("echo hi", None);
    assert_eq!(r.code, 0);
    assert_eq!(r.stdout.trim(), "hi");

    let r = sh("sleep 5", Some(200));
    assert!(r.exited_due_to_timeout);
    assert_eq!(r.code, 124);
}

#[test]
fn lock_records_pid_and_start_time_and_does_not_steal_live_lock() {
    let dir = tmp_dir("lock-liveness");
    let path = dir.join("l.lock");
    let p = path.to_string_lossy().to_string();
    let lock = WorkerLock::acquire(&p).unwrap().unwrap();
    let content = fs::read_to_string(&path).unwrap();
    let fields: Vec<&str> = content.trim().split_whitespace().collect();
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0], std::process::id().to_string());
    assert_eq!(fields[1], process_start_time(std::process::id()).unwrap());
    assert!(WorkerLock::acquire(&p).unwrap().is_none());
    lock.release();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lock_recycles_non_numeric_and_empty_and_release_is_idempotent() {
    let dir = tmp_dir("lock-recycle");
    let path = dir.join("l.lock");
    let p = path.to_string_lossy().to_string();
    for content in ["not-a-pid", ""] {
        fs::write(&path, content).unwrap();
        let lock = WorkerLock::acquire(&p).unwrap().unwrap();
        lock.release();
        assert!(!path.exists());
    }
    let lock = WorkerLock::acquire(&p).unwrap().unwrap();
    lock.release();
    lock.release();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lock_stale_dead_pid_recycled_and_recycled_live_pid_recycled() {
    let dir = tmp_dir("lock-stale");
    let path = dir.join("stale.lock");
    let p = path.to_string_lossy().to_string();
    fs::write(&path, "999999").unwrap();
    let lock = WorkerLock::acquire(&p).unwrap().unwrap();
    lock.release();

    let mine = process_start_time(std::process::id()).unwrap();
    fs::write(&path, format!("{} 0", std::process::id())).unwrap();
    let lock = WorkerLock::acquire(&p).unwrap().unwrap();
    lock.release();

    fs::write(&path, format!("{} {}", std::process::id(), mine)).unwrap();
    assert!(WorkerLock::acquire(&p).unwrap().is_none());
    let _ = fs::remove_file(&path);

    fs::write(&path, std::process::id().to_string()).unwrap();
    assert!(WorkerLock::acquire(&p).unwrap().is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lock_written_format_start_time_parsing_and_deferred_line() {
    let dir = tmp_dir("lock-format");
    let path = dir.join("written.lock");
    let p = path.to_string_lossy().to_string();
    let lock = WorkerLock::acquire(&p).unwrap().unwrap();
    let mine = process_start_time(std::process::id()).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap().trim(),
        format!("{} {}", std::process::id(), mine)
    );
    lock.release();

    assert_eq!(
        start_time_from_stat("1234 (my worker (x)) S 1 1234 1234 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 987654 0 0"),
        Some("987654".to_string())
    );
    assert_eq!(start_time_from_stat("garbage"), None);
    assert_eq!(TIMER_LOCK_BUDGET_MS, 600_000);

    let held = dir.join("held.lock");
    fs::write(&held, "12345 99").unwrap();
    let hp = held.to_string_lossy().to_string();
    assert_eq!(
        lock_deferred_line("maintenance", &hp, 600_000),
        "maintenance: deferred — lock held by pid 12345 (waited 600000ms); the next timer fire will do this work"
    );
    let _ = fs::remove_file(&held);
    assert!(lock_deferred_line("vuln-fix", &hp, 1).contains("lock file unreadable"));
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn acquire_with_wait_takes_free_waits_and_gives_up() {
    let dir = tmp_dir("lock-wait");
    let path = dir.join("free.lock");
    let p = path.to_string_lossy().to_string();
    let lock = acquire_with_wait(&p, 500, 10).await.unwrap().unwrap();
    lock.release();
    assert!(!path.exists());

    let held = dir.join("held.lock");
    let hp = held.to_string_lossy().to_string();
    fs::write(&held, std::process::id().to_string()).unwrap();
    let held_for_release = held.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let _ = fs::remove_file(held_for_release);
    });
    let lock = acquire_with_wait(&hp, 2_000, 10).await.unwrap().unwrap();
    lock.release();

    let stuck = dir.join("stuck.lock");
    let sp = stuck.to_string_lossy().to_string();
    fs::write(&stuck, std::process::id().to_string()).unwrap();
    let started = std::time::Instant::now();
    assert!(acquire_with_wait(&sp, 120, 10).await.unwrap().is_none());
    assert!(started.elapsed().as_millis() < 1_000);
    let _ = fs::remove_file(&stuck);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bootstrap_env_prepends_path_hydrates_pr_agent_and_is_idempotent() {
    let saved_path = std::env::var("PATH").ok();
    let saved_hermes = std::env::var("HERMES_HOME").ok();
    let saved_home = std::env::var("HOME").ok();
    let saved_token = std::env::var("PR_AGENT_TEST_TOKEN").ok();
    let saved_path_key = std::env::var("PR_AGENT_TEST_PATH").ok();
    let saved_unrelated = std::env::var("UNRELATED_KEY").ok();
    for key in ["PR_AGENT_TEST_TOKEN", "PR_AGENT_TEST_PATH", "UNRELATED_KEY"] {
        unsafe { std::env::remove_var(key) };
    }

    unsafe { std::env::set_var("PATH", "/usr/bin") };
    bootstrap_env();
    let dirs: Vec<String> = std::env::var("PATH").unwrap().split(':').map(str::to_string).collect();
    assert_eq!(
        &dirs[..4],
        &[
            "/home/code/.bun/bin".to_string(),
            "/home/code/.local/bin".to_string(),
            "/home/code/.hermes/bin".to_string(),
            "/usr/local/bin".to_string(),
        ]
    );
    assert_eq!(dirs[4], "/usr/bin");

    unsafe { std::env::set_var("PATH", "") };
    bootstrap_env();
    assert!(std::env::var("PATH").unwrap().ends_with(':'));

    unsafe { std::env::set_var("PATH", "/usr/bin") };
    bootstrap_env();
    let once = std::env::var("PATH").unwrap();
    bootstrap_env();
    assert_eq!(std::env::var("PATH").unwrap(), once);

    let home = tmp_dir("env-home");
    fs::write(
        home.join(".env"),
        [
            "# a comment",
            "",
            "no-equals-here",
            "PR_AGENT_TEST_TOKEN=\"quoted-value\"",
            "PR_AGENT_TEST_PATH='single-quoted'",
            "UNRELATED_KEY=nope",
        ]
        .join("\n"),
    )
    .unwrap();
    // Isolate HOME so a real ~/.env cannot contribute.
    let isolated_home = tmp_dir("env-isolated-home");
    unsafe {
        std::env::set_var("HERMES_HOME", home.to_string_lossy().to_string());
        std::env::set_var("HOME", isolated_home.to_string_lossy().to_string());
    }
    bootstrap_env();
    assert_eq!(std::env::var("PR_AGENT_TEST_TOKEN").unwrap(), "quoted-value");
    assert_eq!(std::env::var("PR_AGENT_TEST_PATH").unwrap(), "single-quoted");
    assert!(std::env::var("UNRELATED_KEY").is_err());

    unsafe { std::env::set_var("PR_AGENT_TEST_TOKEN", "from-env") };
    bootstrap_env();
    assert_eq!(std::env::var("PR_AGENT_TEST_TOKEN").unwrap(), "from-env");

    unsafe { std::env::set_var("HERMES_HOME", isolated_home.join("nope").to_string_lossy().to_string()) };
    bootstrap_env();
    unsafe { std::env::remove_var("HERMES_HOME") };
    bootstrap_env();

    // Restore.
    unsafe {
        if let Some(v) = saved_path {
            std::env::set_var("PATH", v);
        }
        if let Some(v) = saved_hermes {
            std::env::set_var("HERMES_HOME", v);
        } else {
            std::env::remove_var("HERMES_HOME");
        }
        if let Some(v) = saved_home {
            std::env::set_var("HOME", v);
        }
        for (key, val) in [
            ("PR_AGENT_TEST_TOKEN", saved_token),
            ("PR_AGENT_TEST_PATH", saved_path_key),
            ("UNRELATED_KEY", saved_unrelated),
        ] {
            if let Some(v) = val {
                std::env::set_var(key, v);
            } else {
                std::env::remove_var(key);
            }
        }
    }
    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&isolated_home);
}
