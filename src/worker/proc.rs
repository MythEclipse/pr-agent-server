use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Result of a synchronous child process, matching the shape the TypeScript
/// worker consumed from Bun.spawnSync.
#[derive(Debug, Clone)]
pub struct ProcResult {
    /// Exit code, or the Python-parity sentinel 124 when the timeout fires.
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    /// True when the child was killed for exceeding its timeout budget.
    pub exited_due_to_timeout: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    pub cwd: Option<String>,
    /// Milliseconds before the child is killed.
    pub timeout_ms: Option<u64>,
    /// Full replacement environment, when set.
    pub env: Option<HashMap<String, String>>,
}

fn signal_number(name: &str) -> i32 {
    match name {
        "SIGHUP" => 1,
        "SIGINT" => 2,
        "SIGQUIT" => 3,
        "SIGILL" => 4,
        "SIGTRAP" => 5,
        "SIGABRT" => 6,
        "SIGBUS" => 7,
        "SIGFPE" => 8,
        "SIGKILL" => 9,
        "SIGUSR1" => 10,
        "SIGSEGV" => 11,
        "SIGUSR2" => 12,
        "SIGPIPE" => 13,
        "SIGALRM" => 14,
        "SIGTERM" => 15,
        _ => 0,
    }
}

fn signal_name(signum: i32) -> &'static str {
    match signum {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        10 => "SIGUSR1",
        11 => "SIGSEGV",
        12 => "SIGUSR2",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => "",
    }
}

/// Spawn a command synchronously. Returns `Err` when the binary does not exist
/// (ENOENT propagates, matching Bun.spawnSync); a timeout returns code 124.
pub fn spawn_sync_compat(cmd: &[String], options: &SpawnOptions) -> std::io::Result<ProcResult> {
    let Some((file, args)) = cmd.split_first() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "spawnSyncCompat requires at least a command",
        ));
    };

    let mut command = Command::new(file);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &options.cwd {
        command.current_dir(cwd);
    }
    if let Some(env) = &options.env {
        command.env_clear();
        for (k, v) in env {
            command.env(k, v);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = command.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (tx, rx) = mpsc::channel::<(bool, Vec<u8>)>();
    let mut readers = Vec::new();
    if let Some(stdout) = stdout {
        let tx = tx.clone();
        readers.push(thread::spawn(move || {
            let mut buf = Vec::new();
            let mut stdout = stdout;
            let _ = stdout.read_to_end(&mut buf);
            let _ = tx.send((true, buf));
        }));
    }
    if let Some(stderr) = stderr {
        let tx = tx.clone();
        readers.push(thread::spawn(move || {
            let mut buf = Vec::new();
            let mut stderr = stderr;
            let _ = stderr.read_to_end(&mut buf);
            let _ = tx.send((false, buf));
        }));
    }
    drop(tx);

    let deadline = options.timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    #[cfg(unix)]
                    unsafe {
                        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    for reader in readers {
                        let _ = reader.join();
                    }
                    return Ok(ProcResult {
                        code: 124,
                        stdout: String::new(),
                        stderr: String::new(),
                        exited_due_to_timeout: true,
                    });
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                let _ = child.kill();
                for reader in readers {
                    let _ = reader.join();
                }
                return Err(err);
            }
        }
    };

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    for _ in 0..2 {
        if let Ok((is_stdout, buf)) = rx.recv() {
            if is_stdout {
                stdout_buf = buf;
            } else {
                stderr_buf = buf;
            }
        }
    }
    for reader in readers {
        let _ = reader.join();
    }

    #[cfg(unix)]
    let (code, signum) = {
        use std::os::unix::process::ExitStatusExt;
        match status.code() {
            Some(code) => (code, 0),
            None => {
                let sig = status.signal().unwrap_or(0);
                if sig > 0 {
                    (128 + signal_number(signal_name(sig)), sig)
                } else {
                    (1, 0)
                }
            }
        }
    };
    #[cfg(not(unix))]
    let (code, signum) = (status.code().unwrap_or(1), 0);

    let mut stderr = String::from_utf8_lossy(&stderr_buf).to_string();
    if signum > 0 {
        let name = signal_name(signum);
        if !name.is_empty() {
            stderr.push_str(&format!("[killed by {name}]"));
        }
    }
    Ok(ProcResult {
        code,
        stdout: String::from_utf8_lossy(&stdout_buf).to_string(),
        stderr,
        exited_due_to_timeout: false,
    })
}

/// Convenience wrapper accepting string slices.
pub fn spawn_sync(cmd: &[&str], options: &SpawnOptions) -> std::io::Result<ProcResult> {
    let owned: Vec<String> = cmd.iter().map(|s| s.to_string()).collect();
    spawn_sync_compat(&owned, options)
}
