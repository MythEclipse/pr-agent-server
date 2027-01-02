//! Ported worker operation clusters: CI triage, disk guard, hygiene, repo
//! list, repo settings, security, sync hooks, vulnerability autofix and
//! vulnerability fixer (one module per legacy `worker/src/ops/*.ts` file).

pub mod ci_triage;
pub mod code_scanning_autofix;
pub mod disk_guard;
pub mod hygiene;
pub mod repo_list;
pub mod repo_settings;
pub mod security;
pub mod sync_hooks;
pub mod vuln_autofix;
pub mod vuln_fixer;
