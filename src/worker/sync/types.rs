//! The sync flow's type surface: what a sync can report, what it needs, and the
//! injection points that keep every external effect out of module scope.
//!
//! Port of `legacy/worker/src/sync/types.ts` (moved from run.ts).

use crate::worker::state::SyncState;

/// Python's `return "synced", ""` pairs. Every value is a REPORTED outcome —
/// `run_upstream_sync` switches on it to pick the report line, the Discord post
/// and whether the budget is spent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    Synced,
    PrOpened,
    ConflictFailed,
    PushFailed,
    Error,
    Dry,
    PrPath,
}

impl SyncStatus {
    pub fn as_str(&self) -> &str {
        match self {
            SyncStatus::Synced => "synced",
            SyncStatus::PrOpened => "pr-opened",
            SyncStatus::ConflictFailed => "conflict-failed",
            SyncStatus::PushFailed => "push-failed",
            SyncStatus::Error => "error",
            SyncStatus::Dry => "dry",
            SyncStatus::PrPath => "pr-path",
        }
    }
}

/// Python's `(status, detail)`.
pub type SyncResult = (SyncStatus, String);

/// Python's `_sync_finish_merge`'s `(ok, detail)`.
#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub ok: bool,
    pub detail: String,
}

/// Python's `_sync_revert_merge`'s `(ok, detail)`.
#[derive(Debug, Clone)]
pub struct RevertOutcome {
    pub ok: bool,
    pub detail: String,
}

/// One fork's sync inputs — the Python's seven positional parameters.
#[derive(Debug, Clone)]
pub struct SyncRequest {
    pub fork: String,
    /// The installation token: clones, pushes and API calls for the FORK.
    pub token: String,
    /// The upstream's `owner/repo`.
    pub parent: String,
    pub local_branch: String,
    pub upstream_branch: String,
    /// The upstream tip sha being merged.
    pub upstream_sha: String,
    /// Upstream commits the fork lacks (compare `ahead_by`).
    pub merge_count: i64,
    /// Fork-only commits (compare `behind_by`) — reported, never discarded.
    pub divergence: i64,
}

#[derive(Debug, Clone)]
pub struct ResolveCtx {
    pub fork: String,
    pub parent: String,
    pub upstream_branch: String,
    pub local_branch: String,
    pub pre_merge_sha: String,
}

#[derive(Debug, Clone)]
pub enum ResolveOutcome {
    Resolved { resolution: String },
    ConflictFailed { detail: String },
}

/// `[installation_token, fork_full_name, parent_full_name, default_branch]` for
/// every fork in the installation — the Python's 4-tuple.
#[derive(Debug, Clone)]
pub struct ForkRepo {
    pub token: String,
    pub fork: String,
    pub parent: String,
    pub default_branch: String,
}

/// What `upstream_status` returns: `(merge_count, divergence, upstream_tip)`.
pub type UpstreamInfo = (i64, i64, String);

/// What `upstream_status` needs beyond the request itself.
#[derive(Clone)]
pub struct UpstreamStatusOpts {
    /// `_fetch_gh_token()` — `None` means no PAT is available.
    pub fetch_gh_token: Option<std::sync::Arc<dyn Fn() -> String + Send + Sync>>,
}

/// `openSyncPr`'s injected extras, so the timestamp and the PAT are testable.
#[derive(Debug, Clone)]
pub struct OpenPrOpts {
    pub now: f64,
    pub fetch_gh_token: String,
}

/// Python `_sync_revert_merge`'s arguments.
#[derive(Clone)]
pub struct RevertArgs {
    /// The installation token, used for the clone and as the push fallback.
    pub app_token: String,
    pub fork: String,
    pub branch: String,
    /// The fork's tip BEFORE our merge — the sha to force back to.
    pub pre_merge_sha: String,
    /// Only replace this exact remote head; never discard a subsequent push.
    pub expected_head_sha: String,
    /// Reported in the success detail; never used to decide anything.
    pub reason: String,
    /// `_fetch_gh_token()` — the PAT the push tries first.
    pub fetch_gh_token: Option<std::sync::Arc<dyn Fn() -> String + Send + Sync>>,
}

/// The per-fork entry, typed. `SyncState` entries are `Map<String, Value>`.
pub type SyncEntry = SyncState;
