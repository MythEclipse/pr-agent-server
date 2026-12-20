use std::fs;
use std::path::PathBuf;

const EXTRA_BIN_DIRS: [&str; 4] = [
    "/home/code/.bun/bin",
    "/home/code/.local/bin",
    "/home/code/.hermes/bin",
    "/usr/local/bin",
];

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/home/code"))
}

fn hermes_home() -> PathBuf {
    std::env::var("HERMES_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home_dir().join(".hermes"))
}

/// Restore the PATH entries and `PR_AGENT_*` variables that cron scrubs.
/// Must be called before any other worker code reads configuration. Pre-existing
/// environment values always win; running it twice is a no-op.
pub fn bootstrap_env() {
    let prefix = EXTRA_BIN_DIRS.join(":");
    let current = std::env::var("PATH").unwrap_or_default();
    if !current.starts_with(&prefix) {
        let next = if current.is_empty() {
            prefix
        } else {
            format!("{prefix}:{current}")
        };
        // Safe at startup: bootstrap_env runs before any worker threads exist.
        unsafe { std::env::set_var("PATH", next) };
    }

    let dotenv_paths = [hermes_home().join(".env"), home_dir().join(".env")];
    for path in dotenv_paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for raw in text.split('\n') {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || !line.contains('=') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
            if key.starts_with("PR_AGENT_") && std::env::var(key).map(|v| v.is_empty()).unwrap_or(true) {
                // Safe at startup: no worker threads exist yet.
                unsafe { std::env::set_var(key, value) };
            }
        }
    }
}
