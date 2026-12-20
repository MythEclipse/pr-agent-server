use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::{Duration, Instant};

use rand::RngExt;

/// Canonical lock path the run loop must claim.
pub const LOCK_FILE: &str = "/tmp/pr-queue-worker.lock";

/// How long a timer-driven mode waits for the lock before deferring.
pub const TIMER_LOCK_BUDGET_MS: u64 = 600_000;

/// Field 22 (`starttime`) of one `/proc/<pid>/stat` line. Splits on the LAST
/// `)` because field 2 (`comm`) can contain spaces and parentheses.
pub fn start_time_from_stat(stat: &str) -> Option<String> {
    let end = stat.rfind(')')?;
    let rest = stat.get(end + 1..)?;
    let rest = rest.trim_start_matches(' ');
    rest.split_whitespace().nth(19).map(str::to_string)
}

/// Start time of a live process, or None when it does not exist.
pub fn process_start_time(pid: u32) -> Option<String> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    start_time_from_stat(&raw)
}

/// Recorded holder of `path` as `<pid> <starttime>`, or None when unreadable.
pub fn lock_holder(path: &str) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?.trim().to_string();
    if raw.is_empty() { None } else { Some(raw) }
}

pub fn lock_deferred_line(prefix: &str, path: &str, waited_ms: u64) -> String {
    let who = match lock_holder(path) {
        None => "lock file unreadable when reporting".to_string(),
        Some(holder) => {
            let pid = holder.split_whitespace().next().unwrap_or(&holder);
            format!("lock held by pid {pid}")
        }
    };
    format!("{prefix}: deferred — {who} (waited {waited_ms}ms); the next timer fire will do this work")
}

pub struct WorkerLock {
    path: String,
    ino: Option<u64>,
}

impl WorkerLock {
    /// Try to claim `path`. Returns Ok(None) when another live worker holds it.
    pub fn acquire(path: &str) -> std::io::Result<Option<WorkerLock>> {
        if let Some(ino) = WorkerLock::claim(path)? {
            return Ok(Some(WorkerLock {
                path: path.to_string(),
                ino: Some(ino),
            }));
        }

        let mut stale_ino: Option<u64> = None;
        let read_result: std::io::Result<bool> = (|| {
            stale_ino = fs::metadata(path).ok().map(|m| m.ino());
            let raw = fs::read_to_string(path)?;
            let raw = raw.trim();
            let mut fields = raw.split_whitespace();
            let pid_field = fields.next().unwrap_or("");
            let start_field = fields.next();
            let pid: u32 = match pid_field.parse::<i64>() {
                Ok(pid) if pid >= 0 => pid as u32,
                _ => {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "non-numeric PID"));
                }
            };
            let start = process_start_time(pid);
            match start {
                None => Ok(false),
                Some(_) if start_field.is_none() => Ok(true),
                Some(start) => Ok(Some(start.as_str()) == start_field),
            }
        })();
        let alive = read_result.unwrap_or_default();
        if alive {
            return Ok(None);
        }

        // Stale lock: steal it, retrying exactly once.
        let ino_matches = match stale_ino {
            Some(ino) => fs::metadata(path).ok().map(|m| m.ino() == ino).unwrap_or(false),
            None => true,
        };
        if ino_matches {
            let _ = fs::remove_file(path);
        }
        match WorkerLock::claim(path)? {
            Some(ino) => Ok(Some(WorkerLock {
                path: path.to_string(),
                ino: Some(ino),
            })),
            None => Ok(None),
        }
    }

    /// Release the lock. Safe to call more than once.
    pub fn release(&self) {
        let matches = match self.ino {
            Some(ino) => fs::metadata(&self.path).ok().map(|m| m.ino() == ino).unwrap_or(false),
            None => true,
        };
        if matches {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn claim(path: &str) -> std::io::Result<Option<u64>> {
        let pid = std::process::id();
        let nonce: String = {
            let mut rng = rand::rng();
            (0..8)
                .map(|_| {
                    let n: u8 = rng.random_range(0..36);
                    if n < 10 {
                        (b'0' + n) as char
                    } else {
                        (b'a' + n - 10) as char
                    }
                })
                .collect()
        };
        let tmp = format!("{path}.{pid}.{nonce}.tmp");
        let result: std::io::Result<Option<u64>> = (|| {
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)?;
            let start = process_start_time(pid);
            let content = match start {
                Some(start) => format!("{pid} {start}"),
                None => format!("{pid}"),
            };
            file.write_all(content.as_bytes())?;
            drop(file);
            match fs::hard_link(&tmp, path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
                Err(err) => return Err(err),
            }
            let ino = fs::metadata(path)?.ino();
            Ok(Some(ino))
        })();
        let _ = fs::remove_file(&tmp);
        result
    }
}

/// Wait up to `budget_ms` for the worker lock, then give up.
pub async fn acquire_with_wait(path: &str, budget_ms: u64, poll_ms: u64) -> std::io::Result<Option<WorkerLock>> {
    let deadline = Instant::now() + Duration::from_millis(budget_ms);
    loop {
        if let Some(lock) = WorkerLock::acquire(path)? {
            return Ok(Some(lock));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
    }
}
