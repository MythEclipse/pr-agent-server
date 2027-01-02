//! Embedded periodic scheduler that runs `pr-agent-server worker [mode]` child
//! processes from inside the single `pr-agent-server.service` daemon so production
//! only needs one systemd unit.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy)]
pub struct ScheduledTask {
    pub name: &'static str,
    pub args: &'static [&'static str],
    pub interval_secs: u64,
    pub timeout_secs: u64,
    pub boot_delay_secs: u64,
}

pub const SCHEDULED_TASKS: &[ScheduledTask] = &[
    ScheduledTask {
        name: "worker",
        args: &[],
        interval_secs: 5 * 60,
        timeout_secs: 35 * 60,
        boot_delay_secs: 120,
    },
    ScheduledTask {
        name: "maintenance",
        args: &["--maintain"],
        interval_secs: 6 * 3600,
        timeout_secs: 30 * 60,
        boot_delay_secs: 300,
    },
    ScheduledTask {
        name: "vuln-fix",
        args: &["--fix-vulns"],
        interval_secs: 12 * 3600,
        timeout_secs: 90 * 60,
        boot_delay_secs: 600,
    },
    ScheduledTask {
        name: "sync-hooks",
        args: &["--sync-hooks"],
        interval_secs: 24 * 3600,
        timeout_secs: 30 * 60,
        boot_delay_secs: 900,
    },
];

static BOOT_AT: OnceLock<Instant> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);

pub fn mark_boot() {
    let _ = BOOT_AT.set(Instant::now());
}

fn boot_uptime_secs() -> u64 {
    BOOT_AT.get_or_init(Instant::now).elapsed().as_secs()
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn enabled() -> bool {
    if std::env::var("APP_ENV").ok().as_deref() == Some("testing") {
        return false;
    }
    if let Ok(raw) = std::env::var("PR_AGENT_EMBEDDED_WORKER") {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "0" | "false" | "no" | "off") {
            return false;
        }
    }
    true
}

pub fn state_path_for(app_dir: &str) -> PathBuf {
    let trimmed = app_dir.trim();
    if !trimmed.is_empty() {
        Path::new(trimmed).join("scheduler-state.json")
    } else {
        PathBuf::from("/tmp/pr-agent-scheduler-state.json")
    }
}

pub fn load_state(path: &Path) -> HashMap<String, u64> {
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_state(path: &Path, state: &HashMap<String, u64>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(state) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, json).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

pub fn next_due_task<'a>(
    tasks: &'a [ScheduledTask],
    state: &HashMap<String, u64>,
    now_secs: u64,
    uptime_secs: u64,
) -> Option<&'a ScheduledTask> {
    tasks.iter().find(|task| {
        if uptime_secs < task.boot_delay_secs {
            return false;
        }
        let last_run = state.get(task.name).copied().unwrap_or(0);
        now_secs.saturating_sub(last_run) >= task.interval_secs
    })
}

struct RunningGuard;
impl Drop for RunningGuard {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Run at most one due worker task as a managed child process.
pub async fn run_due_task(app_dir: &str) {
    if RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let _guard = RunningGuard;

    let path = state_path_for(app_dir);
    let mut state = load_state(&path);
    let now = now_epoch_secs();
    let uptime = boot_uptime_secs();
    let Some(task) = next_due_task(SCHEDULED_TASKS, &state, now, uptime) else {
        return;
    };

    let Ok(exe) = std::env::current_exe() else {
        tracing::error!("embedded-worker: could not resolve current_exe()");
        return;
    };

    tracing::info!(
        task = task.name,
        args = ?task.args,
        timeout_secs = task.timeout_secs,
        "embedded-worker: starting scheduled task"
    );

    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg("worker").args(task.args).kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            tracing::error!(task = task.name, %err, "embedded-worker: failed to spawn task");
            state.insert(task.name.to_string(), now_epoch_secs());
            save_state(&path, &state);
            return;
        }
    };

    let timeout = Duration::from_secs(task.timeout_secs);
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) if status.success() => {
            tracing::info!(task = task.name, "embedded-worker: task completed cleanly");
        }
        Ok(Ok(status)) => {
            tracing::error!(
                task = task.name,
                code = ?status.code(),
                "embedded-worker: task exited non-zero"
            );
        }
        Ok(Err(err)) => {
            tracing::error!(task = task.name, %err, "embedded-worker: error waiting for task");
        }
        Err(_) => {
            tracing::error!(
                task = task.name,
                timeout_secs = task.timeout_secs,
                "embedded-worker: task timed out; killing child"
            );
            let _ = child.kill().await;
        }
    }

    state.insert(task.name.to_string(), now_epoch_secs());
    save_state(&path, &state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_due_task_respects_boot_delay_and_interval() {
        let state = HashMap::new();
        assert!(next_due_task(SCHEDULED_TASKS, &state, 10_000, 30).is_none());
        let due = next_due_task(SCHEDULED_TASKS, &state, 10_000, 120).expect("worker due");
        assert_eq!(due.name, "worker");
    }

    #[test]
    fn next_due_task_prioritizes_first_due_and_skips_recent() {
        let now = 100_000;
        let mut state = HashMap::new();
        state.insert("worker".to_string(), now - 100);
        state.insert("maintenance".to_string(), 0);
        state.insert("vuln-fix".to_string(), now - 100);
        state.insert("sync-hooks".to_string(), now - 100);
        let due = next_due_task(SCHEDULED_TASKS, &state, now, 1_000).expect("maintenance due");
        assert_eq!(due.name, "maintenance");

        state.insert("maintenance".to_string(), now - 100);
        assert!(next_due_task(SCHEDULED_TASKS, &state, now, 1_000).is_none());
    }

    #[test]
    fn state_round_trip_persists_last_run_timestamps() {
        let dir = std::env::temp_dir().join(format!("pr-agent-sched-test-{}", std::process::id()));
        let path = dir.join("scheduler-state.json");
        let mut state = HashMap::new();
        state.insert("worker".to_string(), 12345);
        state.insert("vuln-fix".to_string(), 67890);
        save_state(&path, &state);

        let loaded = load_state(&path);
        assert_eq!(loaded.get("worker").copied(), Some(12345));
        assert_eq!(loaded.get("vuln-fix").copied(), Some(67890));
        let _ = fs::remove_dir_all(&dir);
    }
}
