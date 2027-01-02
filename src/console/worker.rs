use laravel::console::{Console, command};

use crate::worker::cli;

/// Run one worker mode: the PR tick (no flag), a maintenance pass, the sync or
/// vulnerability jobs, or a one-repo upstream sync.
#[command("worker")]
#[allow(clippy::too_many_arguments)]
async fn worker(
    _console: &mut Console,
    #[arg(long)] sync_status: bool,
    #[arg(long, num_args = 0..=1, default_missing_value = "")] sync_only: Option<String>,
    #[arg(long)] sync_hooks: bool,
    #[arg(long)] fix_vulns: bool,
    #[arg(long)] scan_vulns: bool,
    #[arg(long)] fix_code_scanning: bool,
    #[arg(long)] scan_code_scanning: bool,
    #[arg(long)] maintain: bool,
    #[arg(long)] enforce_settings: bool,
    #[arg(long)] hygiene: bool,
    #[arg(long)] triage: bool,
    #[arg(long)] lanes_only: bool,
    #[arg(long)] dry: bool,
) -> laravel::Result<()> {
    // SIGTERM releases the lock a timer mode is holding, then exits 143 —
    // mirroring the Node entry point's handler.
    if let Ok(mut sigterm) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::spawn(async move {
            if sigterm.recv().await.is_some() {
                cli::release_held_on_term();
                std::process::exit(143);
            }
        });
    }

    let mut argv: Vec<String> = Vec::new();
    if sync_status {
        argv.push("--sync-status".to_string());
    }
    if let Some(target) = &sync_only {
        argv.push("--sync-only".to_string());
        if !target.is_empty() {
            argv.push(target.clone());
        }
    }
    if sync_hooks {
        argv.push("--sync-hooks".to_string());
    }
    if fix_vulns {
        argv.push("--fix-vulns".to_string());
    }
    if scan_vulns {
        argv.push("--scan-vulns".to_string());
    }
    if fix_code_scanning {
        argv.push("--fix-code-scanning".to_string());
    }
    if scan_code_scanning {
        argv.push("--scan-code-scanning".to_string());
    }
    if maintain {
        argv.push("--maintain".to_string());
    }
    if enforce_settings {
        argv.push("--enforce-settings".to_string());
    }
    if hygiene {
        argv.push("--hygiene".to_string());
    }
    if triage {
        argv.push("--triage".to_string());
    }
    if lanes_only {
        argv.push("--lanes-only".to_string());
    }
    if dry {
        argv.push("--dry".to_string());
    }

    let code = cli::run_cli(&argv).await;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}
