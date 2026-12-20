//! Merge-conflict resolution and the post-merge quality pass for one fork.
//! Port of `legacy/worker/src/sync/resolve.ts` (moved from run.ts).

use crate::worker::deps::WorkerDeps;
use crate::worker::git::{self, GitRunner, redact_credentials as reportable};
use crate::worker::state::SyncState;
use crate::worker::sync::config::sync_entry;
use crate::worker::sync::merge::{
    conflict_prompt, quality_line, quality_prompt, resolving_line, salvage_line, sync_commit_if_dirty,
    sync_finish_merge, head, SALVAGE_LINE,
};
use crate::worker::sync::types::{ResolveCtx, ResolveOutcome};
use serde_json::Value;

const MERGE_DIFF_TIMEOUT_SEC: u64 = 120;
const ABORT_TIMEOUT_SEC: u64 = 60;
const SNIPPET: usize = 200;
const SHORT_SNIPPET: usize = 120;
const SALVAGE_SNIPPET: usize = 80;

/// `skipNote` — record a skip and return its note. Mutates the entry and saves
/// state once (unless dry).
fn skip_note(
    deps: &WorkerDeps,
    state: &mut SyncState,
    fork: &str,
    now: f64,
    upstream_sha: &str,
    dry: bool,
    note: &str,
) -> String {
    if dry {
        return note.to_string();
    }
    {
        let e = sync_entry(state, fork);
        e.insert("last_sync_ts".to_string(), Value::from(now));
        e.insert("last_attempt_sha".to_string(), Value::from(upstream_sha));
        e.insert("skip_reason".to_string(), Value::from(note));
        e.insert("notified".to_string(), Value::from(false));
    }
    deps.save_sync_state(state);
    note.to_string()
}

/// `resolveMerge(...)` — the agent-driven conflict pass plus the optional
/// quality pass on a clean merge.
pub async fn resolve_merge(
    deps: &WorkerDeps,
    state: &mut SyncState,
    fork: &str,
    upstream_sha: &str,
    cfg: &crate::worker::sync::config::SyncConfig,
    dry: bool,
    run: &dyn GitRunner,
    workdir: &str,
    conflicted: &[String],
    ctx: &ResolveCtx,
) -> ResolveOutcome {
    let report = &deps.report;
    let agent = &deps.agent;
    let resolution = if !conflicted.is_empty() {
        if !cfg.resolve_conflicts {
            run(
                &vec!["merge".to_string(), "--abort".to_string()],
                Some(workdir),
                Some(ABORT_TIMEOUT_SEC),
            );
            let note = format!(
                "{} conflicting file(s) and conflict resolution is disabled: {}",
                conflicted.len(),
                conflicted
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            return ResolveOutcome::ConflictFailed {
                detail: skip_note(deps, state, fork, deps.now_secs(), upstream_sha, dry, &note),
            };
        }
        report.push(resolving_line(conflicted.len()));
        let agent_run = agent
            .run_sync(
                workdir,
                &conflict_prompt(
                    &ctx.fork,
                    &ctx.parent,
                    &ctx.upstream_branch,
                    &ctx.local_branch,
                    conflicted,
                ),
                "hermes_sync_conflicts",
                fork,
                dry,
            )
            .await;
        if !agent_run.ok {
            let salvaged = sync_finish_merge(run, workdir);
            if salvaged.ok {
                report.push(SALVAGE_LINE.to_string());
                format!(
                    "Hermes resolved {} conflict(s); agent call ended early ({}) — merge salvaged",
                    conflicted.len(),
                    head(reportable(&agent_run.snippet), SALVAGE_SNIPPET),
                )
            } else {
                run(
                    &vec!["merge".to_string(), "--abort".to_string()],
                    Some(workdir),
                    Some(ABORT_TIMEOUT_SEC),
                );
                return ResolveOutcome::ConflictFailed {
                    detail: skip_note(
                        deps,
                        state,
                        fork,
                        deps.now_secs(),
                        upstream_sha,
                        dry,
                        &format!(
                            "conflict resolution failed — {}",
                            head(reportable(&agent_run.snippet), SNIPPET)
                        ),
                    ),
                };
            }
        } else {
            let done = sync_finish_merge(run, workdir);
            if !done.ok {
                run(
                    &vec!["merge".to_string(), "--abort".to_string()],
                    Some(workdir),
                    Some(ABORT_TIMEOUT_SEC),
                );
                return ResolveOutcome::ConflictFailed {
                    detail: skip_note(
                        deps,
                        state,
                        fork,
                        deps.now_secs(),
                        upstream_sha,
                        dry,
                        &format!("conflict resolution incomplete — {}", done.detail),
                    ),
                };
            }
            format!("Hermes resolved {} conflict(s)", conflicted.len())
        }
    } else {
        let mut resolution = "clean merge".to_string();
        if cfg.ai_fix_after_merge {
            let diff = run(
                &vec![
                    "diff".to_string(),
                    "--name-only".to_string(),
                    format!("{}..HEAD", ctx.pre_merge_sha),
                ],
                Some(workdir),
                Some(MERGE_DIFF_TIMEOUT_SEC),
            );
            let merged_files: Vec<String> = diff
                .stdout
                .split('\n')
                .map(|f| f.trim().to_string())
                .filter(|f| !f.is_empty())
                .collect();
            if !merged_files.is_empty() {
                report.push(quality_line(merged_files.len()));
                let quality = agent
                    .run_sync(
                        workdir,
                        &quality_prompt(
                            &ctx.fork,
                            &ctx.parent,
                            &ctx.upstream_branch,
                            &merged_files,
                        ),
                        "hermes_sync_quality",
                        fork,
                        dry,
                    )
                    .await;
                if quality.ok {
                    let committed =
                        sync_commit_if_dirty(run, workdir, "fix: auto-fix code quality [skip ci]");
                    resolution.push_str(if committed {
                        " + Hermes quality pass committed"
                    } else {
                        " + quality pass made no changes"
                    });
                } else {
                    resolution.push_str(&format!(
                        " (quality pass skipped: {})",
                        head(reportable(&quality.snippet), SHORT_SNIPPET)
                    ));
                }
            }
        }
        resolution
    };
    ResolveOutcome::Resolved { resolution }
}
