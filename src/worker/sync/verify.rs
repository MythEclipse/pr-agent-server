//! CI verification and auto-revert — port of `legacy/worker/src/sync/verify.ts`.

use crate::worker::deps::WorkerDeps;
use crate::worker::git::GitRunner;
use crate::worker::github::RequestOpts;
use crate::worker::state::SyncState;
use crate::worker::sync::config::RepoOverrides;
use crate::worker::sync::config::{pending_verify, sync_config, sync_entry};
use crate::worker::sync::merge::{encode_uri_component, sha8, sync_revert_merge};
use crate::worker::sync::types::RevertArgs;
use serde_json::Value;
use std::collections::HashMap;

/// `failed[:3]` — a cap on a report, not a filter.
const NAME_CAP: usize = 3;
/// Red for a CI-revert Discord post.
const REVERT_COLOR: u32 = 0xe74c3c;

/// `listCheckRuns(api, token, fork, sha)` — `GET /repos/{fork}/commits/{sha}/check-runs`.
pub struct CheckRuns {
    pub status: u16,
    pub runs: Vec<Value>,
    pub complete: bool,
}

pub async fn list_check_runs(api: &crate::worker::github::GitHubApi, token: &str, fork: &str, sha: &str) -> CheckRuns {
    let result = api
        .request(
            "GET",
            &format!("/repos/{fork}/commits/{sha}/check-runs"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    let runs = result
        .data
        .get("check_runs")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    CheckRuns {
        status: result.status,
        runs,
        complete: result.status == 200,
    }
}

/// `verify_pending_syncs(...)` — CI-verify merges we pushed directly; returns
/// report lines. Never throws.
pub async fn verify_pending_syncs(
    deps: &WorkerDeps,
    enabled: bool,
    repo_overrides: &RepoOverrides,
    state: &mut SyncState,
    token_by_repo: &HashMap<String, String>,
    dry: bool,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let deps_for_run = deps.clone();
    let run_closure =
        move |args: &[String], cwd: Option<&str>, timeout: Option<u64>| deps_for_run.run(args, cwd, timeout);
    let git_runner: &GitRunner = &run_closure;
    let workdirs = deps.workdirs();

    let forks: Vec<String> = state.keys().cloned().collect();
    for fork in forks {
        let pending = {
            let e = state.get(&fork).and_then(|v| v.as_object());
            match e {
                Some(o) => pending_verify(o),
                None => None,
            }
        };
        let Some(pending) = pending else {
            continue;
        };
        if pending.sha.is_empty() {
            continue;
        }
        let token = token_by_repo.get(&fork).cloned().unwrap_or_default();
        if token.is_empty() {
            continue;
        }
        let cfg = sync_config(&fork, repo_overrides, enabled);
        let branch = if pending.branch.is_empty() {
            "main"
        } else {
            &pending.branch
        };

        // (a) — clears in memory, does not save or report.
        if !cfg.verify_ci || dry {
            {
                let e = sync_entry(state, &fork);
                e.insert("pending_verify".to_string(), Value::Null);
            }
            continue;
        }

        let age = deps.now_secs() - pending.pushed_at;

        // (b) — the merge is kept; only the watch stops.
        if age > cfg.verify_ci_max_age_h * 3600.0 {
            lines.push(format!(
                "   ⌛ {fork}: merge {} unverified for {:.1}h — keeping the merge and stopping CI monitoring",
                sha8(&pending.sha),
                age / 3600.0
            ));
            {
                let e = sync_entry(state, &fork);
                e.insert("pending_verify".to_string(), Value::Null);
            }
            deps.save_sync_state(state);
            continue;
        }

        let tip_result = deps
            .api
            .request(
                "GET",
                &format!("/repos/{fork}/commits/{}", encode_uri_component(branch)),
                RequestOpts {
                    token: Some(token.clone()),
                    ..Default::default()
                },
            )
            .await;
        let tip = tip_result
            .data
            .get("sha")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if tip_result.status != 200 || tip.is_empty() {
            lines.push(format!(
                "   ⏳ {fork}: could not read the branch tip; CI monitoring continues"
            ));
            continue;
        }

        // (c) — someone pushed on top of our merge. Not ours to revert.
        if !tip.is_empty() && tip != pending.sha {
            lines.push(format!(
                "   ✓ {fork}: {branch} moved past our merge ({} → {}) — nothing to verify",
                sha8(&pending.sha),
                sha8(&tip)
            ));
            {
                let e = sync_entry(state, &fork);
                e.insert("pending_verify".to_string(), Value::Null);
            }
            deps.save_sync_state(state);
            continue;
        }

        let checks = list_check_runs(&deps.api, &token, &fork, &pending.sha).await;
        if checks.status != 200 || !checks.complete {
            lines.push(format!(
                "   ⏳ {fork}: could not read the complete CI list; CI monitoring continues"
            ));
            continue;
        }
        let failed: Vec<&Value> = checks
            .runs
            .iter()
            .filter(|c| {
                c.get("status").and_then(|v| v.as_str()) == Some("completed")
                    && !["success", "neutral", "skipped"]
                        .contains(&c.get("conclusion").and_then(|v| v.as_str()).unwrap_or(""))
            })
            .collect();
        let running: Vec<&Value> = checks
            .runs
            .iter()
            .filter(|c| c.get("status").and_then(|v| v.as_str()) != Some("completed"))
            .collect();

        // (d) — the only path that touches the branch.
        if !failed.is_empty() {
            let names: Vec<String> = failed
                .iter()
                .take(NAME_CAP)
                .map(|c| c.get("name").and_then(|v| v.as_str()).unwrap_or("?").to_string())
                .collect();
            let deps_for_token = deps.clone();
            let reverted = sync_revert_merge(
                git_runner,
                &workdirs,
                RevertArgs {
                    app_token: token.clone(),
                    fork: fork.clone(),
                    branch: branch.to_string(),
                    pre_merge_sha: pending.pre_merge_sha.clone(),
                    expected_head_sha: pending.sha.clone(),
                    reason: format!("CI failed: {}", names.join(", ")),
                    fetch_gh_token: Some(Box::new(move || deps_for_token.fetch_gh_token())),
                },
            );
            if !reverted.ok {
                lines.push(format!(
                    "   ⚠️ {fork}: rollback failed: {} — keeping the CI watch",
                    reverted.detail
                ));
                continue;
            }
            lines.push(format!("   ↩️  {fork}: {}", reverted.detail));
            deps.post_discord(
                &format!("↩️ Fork sync reverted: {fork}"),
                &[
                    format!(
                        "CI failed at our merge commit \\`{}\\` ({}).",
                        sha8(&pending.sha),
                        names.join(", ")
                    ),
                    reverted.detail.clone(),
                    format!("https://github.com/{fork}/commits/{branch}"),
                ],
                REVERT_COLOR,
            )
            .await;
            {
                let e = sync_entry(state, &fork);
                e.insert("pending_verify".to_string(), Value::Null);
            }
            {
                let e = sync_entry(state, &fork);
                e.insert("last_merged_upstream_sha".to_string(), Value::from(""));
            }
            deps.save_sync_state(state);
            continue;
        }

        // (e) — no checks and still young.
        if checks.runs.is_empty() {
            if age < cfg.no_ci_grace_s {
                continue;
            }
            {
                let e = sync_entry(state, &fork);
                e.insert("pending_verify".to_string(), Value::Null);
            }
            deps.save_sync_state(state);
            continue;
        }

        // (g) — still running; verify on a later tick.
        if !running.is_empty() {
            continue;
        }

        // (h) — green.
        lines.push(format!(
            "   ✅ {fork}: merge {} verified green ({} check(s))",
            sha8(&pending.sha),
            checks.runs.len()
        ));
        {
            let e = sync_entry(state, &fork);
            e.insert("pending_verify".to_string(), Value::Null);
        }
        deps.save_sync_state(state);
    }

    lines
}
