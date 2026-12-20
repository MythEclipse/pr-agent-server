//! The per-fork sweep and the outcome reporter.
//! Port of `legacy/worker/src/sync/sweep.ts`.

use crate::worker::deps::WorkerDeps;
use crate::worker::github::RequestOpts;
use crate::worker::state::SyncState;
use crate::worker::sync::config::{num, pending_verify, sync_config, RepoOverrides, sync_entry};
use crate::worker::sync::merge::sha8;
use crate::worker::sync::repos::{sync_open_pr, upstream_status};
use crate::worker::sync::types::{ForkRepo, SyncRequest, SyncStatus};
use serde_json::Value;

/// `post_sync_discord` default colour (Python line 1036).
const DISCORD_COLOR: u32 = 0x5865f2;
/// Amber for a skipped fork (Python line 1820).
const SKIP_COLOR: u32 = 0xe67e22;

pub struct SweepOptions<'a> {
    pub only: Option<String>,
    pub dry: bool,
    pub enabled: bool,
    pub now: f64,
    pub budget: i64,
    pub repo_overrides: &'a RepoOverrides,
}

pub struct OutcomeCtx<'a> {
    pub fork: &'a str,
    pub parent: &'a str,
    pub local_branch: &'a str,
    pub merge_count: i64,
    pub upstream_sha: String,
    pub dry: bool,
}

/// `sweepForks(...)` — the per-fork loop, stalest-first, inside the per-tick
/// budget. Returns the remaining budget.
pub async fn sweep_forks(
    deps: &WorkerDeps,
    ordered: &[ForkRepo],
    state: &mut SyncState,
    lines: &mut Vec<String>,
    opts: SweepOptions,
) -> Result<i64, String> {
    let mut budget = opts.budget;
    for frepo in ordered {
        let fork = &frepo.fork;
        let parent = &frepo.parent;
        let branch = &frepo.default_branch;
        let token = &frepo.token;
        let cfg = sync_config(fork, opts.repo_overrides, opts.enabled);
        if !cfg.enabled {
            continue;
        }
        if budget <= 0 && opts.only.is_none() {
            break;
        }
        // A watch retained after an outage/failed rollback must not be
        // overwritten by another upstream merge.
        let has_pending = state.get(fork).map(|v| {
            if let Value::Object(o) = v {
                pending_verify(o).map(|p| !p.sha.is_empty()).unwrap_or(false)
            } else {
                false
            }
        });
        if has_pending.unwrap_or(false) {
            lines.push(format!(
                "   ⏳ {fork}: waiting for CI verification of the previous sync"
            ));
            continue;
        }

        let meta = deps
            .api
            .request(
                "GET",
                &format!("/repos/{fork}"),
                RequestOpts {
                    token: Some(token.clone()),
                    ..Default::default()
                },
            )
            .await;
        let parent_meta = meta
            .data
            .get("parent")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let default_branch_from_parent = parent_meta
            .get("default_branch")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let local_branch = cfg
            .branches
            .as_ref()
            .and_then(|b| b.local.as_deref())
            .unwrap_or(branch);
        let upstream_branch = cfg
            .branches
            .as_ref()
            .and_then(|b| b.upstream.as_deref())
            .or(default_branch_from_parent.as_deref())
            .unwrap_or(local_branch);

        let fetch_gh_token = || deps.fetch_gh_token();
        let info = upstream_status(
            &deps.api,
            token,
            fork,
            parent,
            local_branch,
            upstream_branch,
            crate::worker::sync::repos::UpstreamStatusOpts {
                fetch_gh_token: Some(Box::new(fetch_gh_token)),
            },
        )
        .await;
        let Some((merge_count, divergence, upstream_sha)) = info else {
            lines.push(format!(
                "🔁 {fork}: could not compare with upstream; will retry"
            ));
            continue;
        };

        let (skip_reason, last_attempt_sha, last_sync_ts) = {
            let e = sync_entry(state, fork);
            (
                e.get("skip_reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                e.get("last_attempt_sha")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                num(e.get("last_sync_ts")),
            )
        };
        // (1) already in sync — the stale skip note goes away.
        if merge_count <= 0 {
            if skip_reason.is_some() {
                {
                    let e = sync_entry(state, fork);
                    e.insert("skip_reason".to_string(), Value::from(""));
                }
                if !opts.dry {
                    deps.save_sync_state(state);
                }
            }
            continue;
        }
        // (2) this exact upstream tip was already handled.
        if last_attempt_sha == upstream_sha {
            continue;
        }
        // (3) the per-repo interval has not elapsed.
        if opts.now - last_sync_ts < cfg.interval_h * 3600.0 {
            continue;
        }
        // (4) an upstream-sync PR is already open for this branch.
        let open_pr = sync_open_pr(&deps.api, token, fork, local_branch).await?;
        if open_pr != 0 {
            lines.push(format!(
                "🔁 {fork}: upstream-sync PR #{open_pr} already open — waiting"
            ));
            continue;
        }

        lines.push(format!(
            "🔁 {fork}: \\`{parent}\\` has {merge_count} commit(s) the fork lacks (fork divergence {divergence}) — syncing into {local_branch}...",
        ));
        let (res, detail) = crate::worker::sync::fork::sync_fork_repo(
            deps,
            &SyncRequest {
                fork: fork.clone(),
                token: token.clone(),
                parent: parent.clone(),
                local_branch: local_branch.to_string(),
                upstream_branch: upstream_branch.to_string(),
                upstream_sha: upstream_sha.clone(),
                merge_count,
                divergence,
            },
            state,
            &cfg,
            opts.dry,
        )
        .await;
        report_outcome(
            deps,
            lines,
            state,
            res,
            &detail,
            OutcomeCtx {
                fork,
                parent,
                local_branch,
                merge_count,
                upstream_sha,
                dry: opts.dry,
            },
        )
        .await;
        budget -= 1;
    }
    Ok(budget)
}

/// The outcome reporter — the Python's if/elif chain over the sync status.
pub async fn report_outcome(
    deps: &WorkerDeps,
    lines: &mut Vec<String>,
    state: &mut SyncState,
    res: SyncStatus,
    detail: &str,
    ctx: OutcomeCtx,
) {
    let OutcomeCtx {
        fork,
        parent,
        local_branch,
        merge_count,
        upstream_sha,
        dry,
    } = ctx;
    match res {
        SyncStatus::Synced => {
            let merged_sha = sync_entry(state, fork)
                .get("pending_verify")
                .and_then(|v| v.as_object())
                .and_then(|o| o.get("sha").and_then(|v| v.as_str()))
                .unwrap_or("")
                .to_string();
            let merged_sha8 = sha8(&merged_sha);
            lines.push(format!("   ✅ merged + pushed: {detail}"));
            if !dry {
                deps.post_discord(
                    &format!("🔁 Fork synced: {fork}"),
                    &[
                        format!(
                            "⬆️ {merge_count} upstream commit(s) from \\`{parent}\\` merged into \\`{local_branch}\\`."
                        ),
                        format!(
                            "merge head \\`{merged_sha8}\\` (CI-verified on the next ticks; reverted automatically if red)."
                        ),
                        format!("https://github.com/{fork}"),
                    ],
                    DISCORD_COLOR,
                )
                .await;
            }
        }
        SyncStatus::PrOpened => {
            lines.push(format!("   📬 {detail}"));
            if !dry {
                deps.post_discord(
                    &format!("📬 Fork sync PR opened: {fork}"),
                    &[detail.to_string(), format!("https://github.com/{fork}/pulls")],
                    DISCORD_COLOR,
                )
                .await;
            }
        }
        SyncStatus::Dry => {
            lines.push(format!("   🧪 dry run: {detail}"));
        }
        SyncStatus::PrPath => {
            lines.push(format!("   🧪 dry run (protected): {detail}"));
        }
        SyncStatus::ConflictFailed => {
            lines.push(format!("   ⏭️  {detail}"));
            if !dry {
                let notified = sync_entry(state, fork)
                    .get("notified")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !notified {
                    {
                        let e = sync_entry(state, fork);
                        e.insert("notified".to_string(), Value::from(true));
                    }
                    deps.save_sync_state(state);
                    deps.post_discord(
                        &format!("⏭️ Fork sync skipped: {fork}"),
                        &[
                            format!("❗ {detail}"),
                            format!(
                                "upstream \\`{parent}@{}\\` — retried when upstream moves or the state file is cleared.",
                                sha8(&upstream_sha)
                            ),
                            format!("https://github.com/{fork}"),
                        ],
                        SKIP_COLOR,
                    )
                    .await;
                }
            }
        }
        _ => {
            lines.push(format!("   ⚠️  {}: {detail}", res.as_str()));
        }
    }
}
