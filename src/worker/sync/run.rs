//! `run_upstream_sync` — the upstream-sync tick.
//!
//! Public entry point: `crate::worker::sync::run::run_upstream_sync`.
//! Re-exports `sync_fork_repo`, `open_sync_pr` and `skip_repo_overrides`
//! (mirroring the TS `run.ts` barrel).

use crate::worker::deps::WorkerDeps;
use crate::worker::state::SyncState;
use crate::worker::sync::config::{
    num, skip_repo_overrides, sync_config, upstream_sync_enabled,
};
use crate::worker::sync::fork::sync_fork_repo;
use crate::worker::sync::openpr::open_sync_pr;
use crate::worker::sync::repos::list_fork_repos;
use crate::worker::sync::sweep::{sweep_forks, SweepOptions};
use crate::worker::sync::types::ForkRepo;
use crate::worker::sync::verify::verify_pending_syncs;
use serde_json::Map;

// Re-exported, mirroring the TS `run.ts` barrel.
pub use crate::worker::sync::config::skip_repo_overrides;
pub use crate::worker::sync::fork::sync_fork_repo;
pub use crate::worker::sync::openpr::open_sync_pr;

/// Python `run_upstream_sync(only=None, dry=False)`'s keyword arguments.
#[derive(Debug, Clone, Default)]
pub struct UpstreamSyncOptions {
    pub only: Option<String>,
    pub dry: bool,
}

/// `run_upstream_sync(only=None, dry=False)` — sync every fork in the
/// installation (bounded per tick), verify merges we pushed earlier, and
/// return the report lines. Never raises.
pub async fn run_upstream_sync(deps: &WorkerDeps, opts: UpstreamSyncOptions) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let only = opts.only.clone();
    let dry = opts.dry;
    let enabled = upstream_sync_enabled();

    // Disabled means disabled, except for an explicit `only`.
    if !enabled && only.is_none() {
        return lines;
    }

    let repo_overrides = skip_repo_overrides();
    let mut state: SyncState = if dry {
        Map::new()
    } else {
        deps.load_sync_state()
    };

    let forks = list_fork_repos(&deps.api).await;
    let forks: Vec<ForkRepo> = match &only {
        Some(only) => forks.into_iter().filter(|f| f.fork == *only).collect(),
        None => forks,
    };

    let mut token_by_repo: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for frepo in &forks {
        token_by_repo.insert(frepo.fork.clone(), frepo.token.clone());
    }

    // Verification first (Python line 1742).
    lines.extend(
        verify_pending_syncs(deps, enabled, &repo_overrides, &mut state, &token_by_repo, dry)
            .await,
    );

    let now = deps.now_secs();
    // Stale-sort first so the per-tick budget rotates fairly across forks.
    let mut ordered = forks.clone();
    ordered.sort_by(|a, b| {
        let ta = num(state.get(a.fork.as_str()).and_then(|v| v.get("last_sync_ts")));
        let tb = num(state.get(b.fork.as_str()).and_then(|v| v.get("last_sync_ts")));
        ta.partial_cmp(&tb).unwrap_or(std::cmp::Ordering::Equal)
    });

    // Worker-wide budget (not per-repo): `UPSTREAM_SYNC["max_per_tick"]`.
    let base_cfg = sync_config("", &repo_overrides, enabled);
    let budget = base_cfg.max_per_tick;

    match sweep_forks(
        deps,
        &ordered,
        &mut state,
        &mut lines,
        SweepOptions {
            only,
            dry,
            enabled,
            now,
            budget,
            repo_overrides: &repo_overrides,
        },
    )
    .await
    {
        Ok(_) => {}
        Err(e) => {
            lines.push(format!("⚠️  Upstream sync error: {e}"));
            return lines;
        }
    }

    if !dry {
        deps.save_sync_state(&state);
    }
    lines
}
