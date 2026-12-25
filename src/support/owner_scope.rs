//! Which GitHub accounts this installation is allowed to act on.
//!
//! The fleet keeps a primary account (`MythEclipse`) and a mirror account
//! (`asepharyana`) that is rewritten from the primary every 30 minutes. The
//! mirror must never be reviewed, synced, scanned or configured: work done
//! there is erased by the next mirror run, and every worker tick spent on it is
//! a tick not spent on the primary. The GitHub App is still installed on both
//! accounts, so the scope has to be enforced here rather than by installation.
//!
//! `PR_AGENT_ALLOWED_OWNERS` is a comma-separated list of logins, matched
//! case-insensitively. An unset or empty value means the default,
//! `MythEclipse` — never "allow everything".

/// Comma-separated GitHub account logins this installation may act on.
pub const ALLOWED_OWNERS_ENV: &str = "PR_AGENT_ALLOWED_OWNERS";

/// The account the fleet acts on when `PR_AGENT_ALLOWED_OWNERS` is unset.
pub const ALLOWED_OWNERS_DEFAULT: &str = "MythEclipse";

/// The allowed logins, lowercased. Read at call time so a test or a console
/// run can override it with the environment.
pub fn allowed_owners() -> Vec<String> {
    let parsed: Vec<String> = std::env::var(ALLOWED_OWNERS_ENV)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if parsed.is_empty() {
        vec![ALLOWED_OWNERS_DEFAULT.to_lowercase()]
    } else {
        parsed
    }
}

/// True when `owner_or_repo` (a login, or `owner/repo`) belongs to an allowed
/// account.
pub fn owner_allowed(owner_or_repo: &str) -> bool {
    let owner = owner_or_repo.split('/').next().unwrap_or("").trim().to_lowercase();
    if owner.is_empty() {
        return false;
    }
    allowed_owners().iter().any(|allowed| *allowed == owner)
}

/// True when a `full_name` (`owner/repo`) belongs to an allowed account.
pub fn repo_allowed(full_name: &str) -> bool {
    owner_allowed(full_name)
}

/// True when a GitHub App installation object belongs to an allowed account
/// (`installation.account.login`).
pub fn installation_allowed(installation: &serde_json::Value) -> bool {
    installation
        .get("account")
        .and_then(|account| account.get("login"))
        .and_then(|login| login.as_str())
        .map(owner_allowed)
        .unwrap_or(false)
}
