use std::process::Command;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_pr-agent-server")
}

fn run(args: &[&str]) -> String {
    let out = Command::new(binary()).args(args).output().expect("binary runs");
    assert!(
        out.status.success(),
        "command {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn single_binary_exposes_server_worker_admin_and_review_commands() {
    let help = run(&["--help"]);
    for command in ["serve", "worker", "review", "migrate", "admin:create", "route:list"] {
        assert!(help.contains(command), "missing command {command} in:\n{help}");
    }
}

#[test]
fn worker_command_exposes_every_legacy_mode_flag() {
    let help = run(&["worker", "--help"]);
    for flag in [
        "--sync-status",
        "--sync-only",
        "--sync-hooks",
        "--fix-vulns",
        "--scan-vulns",
        "--fix-code-scanning",
        "--scan-code-scanning",
        "--maintain",
        "--enforce-settings",
        "--hygiene",
        "--triage",
        "--lanes-only",
        "--dry",
    ] {
        assert!(help.contains(flag), "missing worker flag {flag} in:\n{help}");
    }
}

#[test]
fn review_command_exposes_legacy_flags() {
    let help = run(&["review", "--help"]);
    for flag in ["--repo", "--pr", "--tool", "--private-key", "--no-publish"] {
        assert!(help.contains(flag), "missing review flag {flag} in:\n{help}");
    }
}

#[test]
fn admin_create_exposes_email_password_and_name() {
    let help = run(&["admin:create", "--help"]);
    for flag in ["--email", "--password", "--name"] {
        assert!(help.contains(flag), "missing admin:create flag {flag} in:\n{help}");
    }
}
