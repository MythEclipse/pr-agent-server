//! Upstream sync cluster — port of `legacy/worker/src/sync/*.ts`.
//!
//! Public entry point: `crate::worker::sync::run::run_upstream_sync`.

pub mod config;
pub mod fork;
pub mod merge;
pub mod openpr;
pub mod prompts;
pub mod repos;
pub mod resolve;
pub mod run;
pub mod sweep;
pub mod types;
pub mod verify;

// Re-export the public surface mirrored from the TS `run.ts` barrel.
pub use config::skip_repo_overrides;
pub use fork::sync_fork_repo;
pub use merge::{
    SALVAGE_LINE, SYNC_PR_PREFIX, SYNC_TMP_BASE, head, resolving_line, set_sync_identity, sha8, sync_fetch_url,
    sync_unmerged_files,
};
pub use openpr::open_sync_pr;
pub use prompts::{conflict_prompt, quality_prompt};
pub use repos::{list_fork_repos, sync_open_pr, upstream_status};
pub use resolve::resolve_merge;
pub use run::{UpstreamSyncOptions, run_upstream_sync};
pub use sweep::{report_outcome, sweep_forks};
pub use verify::{list_check_runs, verify_pending_syncs};
