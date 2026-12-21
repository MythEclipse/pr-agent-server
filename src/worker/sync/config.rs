//! Sync configuration + the sync-state accessors — port of
//! `legacy/worker/src/sync/config.ts`.

use crate::worker::state::SyncState;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// One fork's resolved sync config. Every field has the Python's default from
/// lines 994-1003; a per-repo override may replace any of them.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncConfig {
    /// `cfg.get("enabled", True)` — a per-repo opt-out.
    pub enabled: bool,
    /// Hours between upstream comparisons for this fork.
    pub interval_h: f64,
    /// Forks attempted per 5-minute tick (worker-wide budget).
    pub max_per_tick: i64,
    /// Hand a conflicted merge to the agent.
    pub resolve_conflicts: bool,
    /// Quality pass on a clean merge.
    pub ai_fix_after_merge: bool,
    /// Revert our own merge commit if fork CI fails.
    pub verify_ci: bool,
    /// Stop watching (KEEPING the merge) after this many hours.
    pub verify_ci_max_age_h: f64,
    /// Wait this long before concluding "this repo has no CI".
    pub no_ci_grace_s: f64,
    /// Pin the local/upstream branch pair instead of deriving it.
    pub branches: Option<Branches>,
}

/// `Pin the local/upstream branch pair instead of deriving it`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Branches {
    pub local: Option<String>,
    pub upstream: Option<String>,
}

/// A per-repo override. `repos` cannot appear here, and `max_per_tick` is
/// worker-wide (excluded to keep a single budget per tick).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RepoOverride {
    pub enabled: Option<bool>,
    pub interval_h: Option<f64>,
    pub resolve_conflicts: Option<bool>,
    pub ai_fix_after_merge: Option<bool>,
    pub verify_ci: Option<bool>,
    pub verify_ci_max_age_h: Option<f64>,
    pub no_ci_grace_s: Option<f64>,
    pub branches: Option<Branches>,
}

/// Per-repo overrides, keyed by `owner/fork`.
pub type RepoOverrides = HashMap<String, RepoOverride>;

/// The worker-wide defaults, transcribed from Python lines 994-1003.
///
/// `enabled` is present here as `true`; the real call-time read of
/// `PR_AGENT_UPSTREAM_SYNC != "0"` happens in `upstream_sync_enabled`.
pub const UPSTREAM_SYNC_DEFAULTS: SyncConfig = SyncConfig {
    enabled: true,
    interval_h: 1.0,
    max_per_tick: 2,
    resolve_conflicts: true,
    ai_fix_after_merge: true,
    verify_ci: true,
    verify_ci_max_age_h: 6.0,
    no_ci_grace_s: 600.0,
    branches: None,
};

/// `pending_verify` as written by a successful push (Python lines 1647-1650).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingVerify {
    /// The merge commit we pushed.
    pub sha: String,
    /// The fork's tip before the merge — the revert target.
    pub pre_merge_sha: String,
    pub branch: String,
    /// Unix seconds, from `time.time()`.
    pub pushed_at: f64,
}

/// Python `_sync_entry(state, repo_full)` (line 1026) — `setdefault`, so the
/// entry is CREATED if absent.
pub fn sync_entry<'a>(state: &'a mut SyncState, repo: &str) -> &'a mut Map<String, Value> {
    state
        .entry(repo.to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("sync entry is an object")
}

/// The `pending_verify` block, or `None` when there is no watch.
///
/// A null, a missing key, or a `{}` all read as "no watch"; the caller guards
/// on `sha` being present.
pub fn pending_verify(entry: &Map<String, Value>) -> Option<PendingVerify> {
    let pending = match entry.get("pending_verify") {
        Some(Value::Object(o)) => o,
        _ => return None,
    };
    Some(PendingVerify {
        sha: pending.get("sha").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        pre_merge_sha: pending
            .get("pre_merge_sha")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        branch: pending.get("branch").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        pushed_at: pending.get("pushed_at").and_then(|v| v.as_f64()).unwrap_or(0.0),
    })
}

/// `float(entry.get("last_sync_ts") or 0)`.
pub fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Null) | None => 0.0,
        _ => 0.0,
    }
}

/// Python `sync_config(repo_full)` (lines 1029-1033): worker-wide defaults
/// merged with the per-repo override.
///
/// `enabled` is a parameter so the `PR_AGENT_UPSTREAM_SYNC` read stays at call
/// time (see `upstream_sync_enabled`).
pub fn sync_config(repo: &str, overrides: &RepoOverrides, enabled: bool) -> SyncConfig {
    let override_ = overrides.get(repo).cloned().unwrap_or_default();
    let mut cfg = UPSTREAM_SYNC_DEFAULTS.clone();
    if let Some(interval_h) = override_.interval_h {
        cfg.interval_h = interval_h;
    }
    if let Some(resolve_conflicts) = override_.resolve_conflicts {
        cfg.resolve_conflicts = resolve_conflicts;
    }
    if let Some(ai_fix_after_merge) = override_.ai_fix_after_merge {
        cfg.ai_fix_after_merge = ai_fix_after_merge;
    }
    if let Some(verify_ci) = override_.verify_ci {
        cfg.verify_ci = verify_ci;
    }
    if let Some(verify_ci_max_age_h) = override_.verify_ci_max_age_h {
        cfg.verify_ci_max_age_h = verify_ci_max_age_h;
    }
    if let Some(no_ci_grace_s) = override_.no_ci_grace_s {
        cfg.no_ci_grace_s = no_ci_grace_s;
    }
    if let Some(branches) = override_.branches {
        cfg.branches = Some(branches);
    }
    cfg.enabled = override_.enabled.unwrap_or(enabled);
    cfg
}

/// Python line 993: `os.environ.get("PR_AGENT_UPSTREAM_SYNC", "1") != "0"`.
///
/// Read at call time from the real environment, never at module scope.
pub fn upstream_sync_enabled() -> bool {
    std::env::var("PR_AGENT_UPSTREAM_SYNC")
        .map(|v| v != "0")
        .unwrap_or(true)
}

/// Resolves per-repo overrides from `PR_AGENT_SYNC_SKIP_REPOS`.
///
/// Comma-separated list of `owner/repo` forks that upstream auto-sync must not
/// touch. Each entry resolves to `{ enabled: false }`.
pub fn skip_repo_overrides() -> RepoOverrides {
    let mut out: RepoOverrides = HashMap::new();
    let Ok(raw) = std::env::var("PR_AGENT_SYNC_SKIP_REPOS") else {
        return out;
    };
    for item in raw.split(',') {
        let repo = item.trim();
        if !repo.is_empty() {
            out.insert(
                repo.to_string(),
                RepoOverride {
                    enabled: Some(false),
                    ..Default::default()
                },
            );
        }
    }
    out
}
