// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * The terminal gates and the shared conflict resolver — extracted verbatim from
 * `./pipeline` for the 400-line cap. THIS IS A MOVE, NOT A REWRITE.
 *
 * `resolve_conflict` is the block the Python wrote TWICE (byte-identical except
 * for the report line and whether the head is re-fetched), so it is one
 * function here with those two differences as parameters. It is exported
 * because its two call sites are in different files: `step_merge` below, and
 * `process_pr` in `./pipeline`.
 *
 * NOTE: the resolver no longer takes an `already` argument. The Python's
 * `!already` gate conflated "the AI fix already ran here" with "this conflict
 * was already attempted", which deadlocked the queue.
 *
 * `step_safety_and_ci` and `step_merge` are here because every one of their
 * arms ENDS the PR's turn.
 */

use crate::worker::deps::WorkerDeps;
use crate::worker::pr::autofix;
use crate::worker::pr::ci::{STALE_CI_CLOSE_DAYS, close_stale_ci_pr};
use crate::worker::pr::close;
use crate::worker::pr::context::{
    self, AI_FIX_BUDGET_CEILING, AI_FIX_ENABLED, CONFLICT_ATTEMPT_CEILING, SAFETY_GATE_CLOSE_ATTEMPTS,
    UNRESOLVABLE_CONFLICT,
};
use crate::worker::pr::merge;
use crate::worker::pr::rebase;
use crate::worker::pr::safety;
use crate::worker::state::{
    self, budget_run_count, bump_attempt, bump_budget_run, bump_conflict_run, bump_rebase_failure, conflict_run_count,
    mark_fixed, mark_rebase_step, mark_skip, rebase_requested_at, rebase_step_at,
};

const GIVE_UP: &str = "   ⏭️  Conflict resolution is disabled (AI_FIX_ENABLED=false) — leaving this to a human";

pub const REBASE_WAIT_SECONDS: i64 = rebase::REBASE_WAIT_SECONDS;
pub const REBASE_MAX_FAILURES: i64 = rebase::REBASE_MAX_FAILURES;

fn rebase_ladder_index(step: rebase::RebaseStep) -> usize {
    rebase::REBASE_LADDER.iter().position(|s| *s == step).unwrap_or(0)
}

fn rebase_comment_name(step: rebase::RebaseStep) -> &'static str {
    match step {
        rebase::RebaseStep::Rebase => "@dependabot rebase",
        rebase::RebaseStep::Recreate => "@dependabot recreate",
        rebase::RebaseStep::Close => "",
    }
}

/**
 * The "resolve this conflict with the agent, once per head SHA" block. Always
 * ends the PR's turn — success, failure and give-up all return — so it returns
 * nothing and the caller counts the outcomes.
 *
 * `recheck` is the `process_pr` site (re-fetch the head after a push), and the
 * `step_merge` 409 site does NOT re-fetch.
 */
pub async fn resolve_conflict(deps: &WorkerDeps, c: &mut context::Ctx, on_fixed: &str, recheck: bool) {
    let give_up = GIVE_UP;

    // ── DEPENDABOT FIRST: ask Dependabot to rebase, do NOT spend the agent ──
    let fix_entry = c
        .fix_state
        .get(&c.repo)
        .and_then(|v| v.as_object())
        .and_then(|o| o.get(&c.pr_num.to_string()));
    let edited_by_agent = fix_entry.map_or(false, |e| {
        e.get("sha").and_then(|v| v.as_str()) == Some(&c.head_sha)
            && e.get("fix_commits").and_then(|v| v.as_i64()).unwrap_or(0) > 0
    });
    let conflict_runs = conflict_run_count(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    let budget_runs = budget_run_count(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);

    if c.author == "dependabot[bot]"
        && !(edited_by_agent
            && AI_FIX_ENABLED
            && !c.is_fork_pr
            && conflict_runs < CONFLICT_ATTEMPT_CEILING
            && budget_runs < AI_FIX_BUDGET_CEILING)
    {
        let reached = rebase_step_at(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
        if let Some(r) = &reached {
            if r != "close" {
                if let Some(requested_at) =
                    rebase_requested_at(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha)
                {
                    let elapsed = deps.now_secs() - requested_at as f64;
                    if elapsed >= 0.0 && elapsed < REBASE_WAIT_SECONDS as f64 {
                        let mins_left = ((REBASE_WAIT_SECONDS as f64 - elapsed) / 60.0).ceil().max(1.0) as u64;
                        deps.report.push(format!(
                            "   ⏳ Waiting for Dependabot to finish `{}` (~{mins_left}m before escalating)",
                            rebase_comment_name(match r.as_str() {
                                "rebase" => rebase::RebaseStep::Rebase,
                                "recreate" => rebase::RebaseStep::Recreate,
                                _ => rebase::RebaseStep::Close,
                            })
                        ));
                        return;
                    }
                }
            }
        }
        let next_idx = reached
            .as_ref()
            .map(|r| {
                rebase_ladder_index(match r.as_str() {
                    "rebase" => rebase::RebaseStep::Rebase,
                    "recreate" => rebase::RebaseStep::Recreate,
                    _ => rebase::RebaseStep::Close,
                }) + 1
            })
            .unwrap_or_else(|| {
                if edited_by_agent {
                    rebase_ladder_index(rebase::RebaseStep::Recreate)
                } else {
                    0
                }
            });
        if next_idx >= rebase::REBASE_LADDER.len() {
            deps.report
                .push("   ⏭️  Dependabot recovery exhausted at this commit — manual review needed");
            return;
        }
        let step = rebase::REBASE_LADDER[next_idx];
        if deps.dry {
            deps.report.push(if step == rebase::RebaseStep::Close {
                "   🧪 dry run: would close this unrebasable bump so Dependabot can re-open it".to_string()
            } else {
                format!("   🧪 dry run: would comment `{}`", rebase_comment_name(step))
            });
            return;
        }
        let gh_token_for_rebase = deps.fetch_gh_token();
        let rebase_deps = rebase::RebaseDeps {
            fetch_gh_token: Box::new(move || gh_token_for_rebase.clone()),
        };
        if step == rebase::RebaseStep::Close {
            deps.report.push(
                "   🧹 Rebase and recreate both failed to move this branch — closing so Dependabot can re-open it..."
                    .to_string(),
            );
            let (status, _) =
                rebase::close_unrebasable_bump(&rebase_deps, deps.api.as_ref(), &c.token, &c.repo, c.pr_num).await;
            if status >= 200 && status < 300 {
                mark_rebase_step(
                    &mut c.fix_state,
                    &c.repo,
                    &c.pr_num.to_string(),
                    &c.head_sha,
                    "close",
                    None,
                    Some(deps.now_secs() as i64),
                );
                context::persist_pr(deps, c);
                deps.report
                    .push("   ✅ Closed — Dependabot will open a fresh bump from the current config");
                return;
            }
            deps.report
                .push(format!("   ⚠️  Could not close the bump (HTTP {status})"));
            let failures = bump_rebase_failure(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha, "close");
            context::note_failure(deps, c, &format!("dependabot close failed (HTTP {status})")).await;
            if failures >= REBASE_MAX_FAILURES {
                mark_rebase_step(
                    &mut c.fix_state,
                    &c.repo,
                    &c.pr_num.to_string(),
                    &c.head_sha,
                    "close",
                    None,
                    Some((deps.now_secs() - REBASE_WAIT_SECONDS as f64) as i64),
                );
                context::persist_pr(deps, c);
                deps.report.push(format!(
                    "   ⏭️  Close refused {failures}× at this SHA — manual review needed"
                ));
            }
            return;
        }
        deps.report.push(if step == rebase::RebaseStep::Rebase {
            "   🔧 Conflicted dependency bump — asking Dependabot to rebase...".to_string()
        } else {
            "   🔧 Rebase was a no-op — asking Dependabot to recreate the branch...".to_string()
        });
        let (status, via) =
            rebase::request_dependabot_rebase(&rebase_deps, deps.api.as_ref(), &c.token, &c.repo, c.pr_num, step).await;
        if status >= 200 && status < 300 {
            mark_rebase_step(
                &mut c.fix_state,
                &c.repo,
                &c.pr_num.to_string(),
                &c.head_sha,
                step.as_str(),
                None,
                Some(deps.now_secs() as i64),
            );
            context::persist_pr(deps, c);
            deps.report.push(
                if via == rebase::RebaseVia::Pat {
                    if step == rebase::RebaseStep::Rebase {
                        "   ⏳ Rebase requested — Dependabot will re-create the bump on the current base"
                    } else {
                        "   ⏳ Recreate requested — Dependabot will rebuild the branch from scratch"
                    }
                } else {
                    "   ⏳ Comment posted as the App — Dependabot may refuse it (no push access)"
                }
                .to_string(),
            );
            return;
        }
        deps.report
            .push(format!("   ⚠️  Could not comment the rebase request (HTTP {status})"));
        let failures = bump_rebase_failure(
            &mut c.fix_state,
            &c.repo,
            &c.pr_num.to_string(),
            &c.head_sha,
            step.as_str(),
        );
        context::note_failure(deps, c, &format!("dependabot rebase request failed (HTTP {status})")).await;
        if failures >= REBASE_MAX_FAILURES {
            mark_rebase_step(
                &mut c.fix_state,
                &c.repo,
                &c.pr_num.to_string(),
                &c.head_sha,
                step.as_str(),
                None,
                Some((deps.now_secs() - REBASE_WAIT_SECONDS as f64) as i64),
            );
            context::persist_pr(deps, c);
            deps.report.push(if step == rebase::RebaseStep::Rebase {
                format!("   ⏭️  Rebase request refused {failures}× at this SHA — escalating to recreate next tick")
            } else {
                format!("   ⏭️  Recreate request refused {failures}× at this SHA — escalating to close next tick")
            });
        }
        return;
    }

    // THE CEILING, READ BEFORE THE AGENT IS OFFERED.
    if conflict_runs >= CONFLICT_ATTEMPT_CEILING {
        deps.report.push(format!(
            "   ⏭️  Conflict unresolved after {conflict_runs} agent run(s) at this SHA — needs a human"
        ));
        return;
    }

    if AI_FIX_ENABLED {
        if c.is_fork_pr {
            deps.report.push("   ⏭️  Fork PR — skipping agent conflict resolution");
            return;
        }
        if budget_runs >= AI_FIX_BUDGET_CEILING {
            deps.report.push(format!(
                "   ⏭️  Conflict repair budget spent {budget_runs}× at this SHA — needs a human"
            ));
            return;
        }
        if deps.dry {
            deps.report
                .push("   🧪 dry run: would ask the agent to resolve the merge conflict");
            return;
        }
        let (valid, new_sha, new_mergeable, reason) =
            autofix::check_pr_still_valid(deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &c.head_sha).await;
        if !valid {
            if reason == "PR was closed/merged" {
                deps.report
                    .push("   ⏭️  PR was closed/merged — stopping conflict repair".to_string());
                c.closed = true;
                c.out.skipped = true;
                return;
            }
            deps.report.push(format!(
                "   ⏭️  PR changed before conflict repair — checking again next tick"
            ));
            if !new_sha.is_empty() {
                c.head_sha = new_sha;
                c.mergeable = new_mergeable.and_then(|v| v.as_bool());
            }
            return;
        }
        deps.report.push("   🤖 Running AI repair to resolve merge conflicts…");
        autofix::kill_orphaned_agent(deps, &c.repo, c.pr_num);
        let result = autofix::run_ai_fix_for_conflict(
            deps,
            &c.repo,
            c.pr_num,
            &c.title,
            &c.head_sha,
            &c.head_ref,
            &c.base_ref,
            &c.token,
        )
        .await;
        if result.ok && result.commits > 0 {
            deps.report.push(format!("   ✨ Conflict resolved: {}", result.summary));
            let prev_conflict_runs = {
                let entry = c
                    .fix_state
                    .get(&c.repo)
                    .and_then(|v| v.as_object())
                    .and_then(|o| o.get(&c.pr_num.to_string()));
                if entry.and_then(|e| e.get("conflict_sha")).and_then(|v| v.as_str()) == Some(c.head_sha.as_str()) {
                    entry
                        .and_then(|e| e.get("conflict_runs"))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                } else {
                    0
                }
            };
            let tip = if result.tip_sha.is_empty() {
                c.head_sha.clone()
            } else {
                result.tip_sha.clone()
            };
            mark_fixed(
                &mut c.fix_state,
                &c.repo,
                &c.pr_num.to_string(),
                &tip,
                result.commits,
                None,
            );
            context::persist_pr(deps, c);
            c.out.fixed = true;
            if recheck {
                if let Some(fresh) = context::refetch_head(deps, c).await {
                    if let Some(_sha) = context::moved_sha(&fresh, &c.head_sha) {
                        deps.report.push(on_fixed.to_string());
                    }
                    if fresh.get("mergeable") == Some(&serde_json::Value::Bool(false)) {
                        deps.report.push(
                            "   ⚠️  Branch still conflicts after the push — the next tick re-examines it".to_string(),
                        );
                        c.fix_state
                            .entry(c.repo.clone())
                            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                        let repo_map = c.fix_state.get_mut(&c.repo).unwrap().as_object_mut().unwrap();
                        let pr_map = repo_map
                            .entry(c.pr_num.to_string())
                            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                            .as_object_mut()
                            .unwrap();
                        pr_map.insert(
                            "conflict_sha".to_string(),
                            serde_json::Value::String(
                                context::moved_sha(&fresh, &c.head_sha).unwrap_or(c.head_sha.clone()),
                            ),
                        );
                        pr_map.insert(
                            "conflict_runs".to_string(),
                            serde_json::Value::from(prev_conflict_runs + 1),
                        );
                        context::persist_pr(deps, c);
                    }
                }
            } else {
                deps.report.push(on_fixed.to_string());
            }
            return;
        }
        if result.ok {
            let runs = bump_conflict_run(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
            context::persist_pr(deps, c);
            deps.report
                .push(format!("   ⏭️  No conflict repair was pushed: {}", result.summary));
            let left = CONFLICT_ATTEMPT_CEILING - runs;
            deps.report.push(if left > 0 {
                    format!(
                        "   🔁 Conflict still unresolved ({runs}/{CONFLICT_ATTEMPT_CEILING} at this SHA — retrying next tick)"
                    )
                } else {
                    format!(
                        "   ⏭️  Conflict still unresolved after {runs} run(s) — needs a human, not another identical run"
                    )
                });
            return;
        }
        if !result.ok && result.summary == autofix::PR_CLOSED_OR_MERGED_BEFORE_PUSH {
            deps.report
                .push("   ⏭️  PR was closed/merged before push — stopping conflict repair".to_string());
            c.closed = true;
            c.out.skipped = true;
            return;
        }
        deps.report
            .push(format!("   ⚠️  Conflict repair failed: {}", result.summary));
        if context::is_budget_exhaustion(&result.summary) {
            let runs = bump_budget_run(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
            context::persist_pr(deps, c);
            deps.report.push(if runs < AI_FIX_BUDGET_CEILING {
                format!(
                    "   🔁 Agent exhausted its budget ({runs}/{AI_FIX_BUDGET_CEILING} at this SHA — retrying next tick)"
                )
            } else {
                format!("   ⏭️  Conflict repair budget spent ({runs}/{AI_FIX_BUDGET_CEILING}) — needs a human")
            });
            return;
        }
        if context::is_transient_infra(&result.summary) {
            let attempts = bump_attempt(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
            context::persist_pr(deps, c);
            deps.report.push(format!(
                "   🔁 Transient infra failure — will retry next tick (attempt {attempts})"
            ));
            return;
        }
        if c.author == "dependabot[bot]" && !context::is_infra(&result.summary) {
            let mut runs = conflict_run_count(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
            while runs < CONFLICT_ATTEMPT_CEILING {
                runs = bump_conflict_run(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
            }
            context::persist_pr(deps, c);
            deps.report.push(
                "   🔁 Conflict repair failed on Dependabot PR — escalating to @dependabot recreate next tick"
                    .to_string(),
            );
            return;
        }
        let why = if context::is_infra(&result.summary) {
            context::strip_infra(&result.summary)
        } else {
            UNRESOLVABLE_CONFLICT.to_string()
        };
        mark_skip(
            &mut c.fix_state,
            &c.repo,
            &c.pr_num.to_string(),
            &c.head_sha,
            &why,
            None,
        );
        context::persist_pr(deps, c);
        context::report_skip_notice(deps, c, &why).await;
        return;
    }
    deps.report.push(give_up);
}

// ── STEP C/D — safety + CI gate (2031-2064) ─────────────────────────────────

/// True when the PR comes from someone other than the repository's own account
/// (a fork contributor or an outside collaborator), excluding Dependabot.
fn is_external_contributor(c: &context::Ctx) -> bool {
    let owner = c.repo.split('/').next().unwrap_or("");
    !c.author.eq_ignore_ascii_case(owner) && c.author != "dependabot[bot]"
}

/** True when the PR stops here. */
pub async fn step_safety_and_ci(deps: &WorkerDeps, c: &mut context::Ctx, review: &str) -> bool {
    if c.closed {
        return true;
    }
    let safety = safety::analyze_review_safety(review);
    for reason in &safety.reasons {
        deps.report.push(format!("   {reason}"));
    }
    if !safety.safe {
        deps.report
            .push(format!("   🔴 Merge blocked by review (score: {}/10)", safety.score));
        let attempts = state::attempt_count(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
        if attempts >= SAFETY_GATE_CLOSE_ATTEMPTS && !c.is_fork_pr && !is_external_contributor(c) {
            if deps.dry {
                deps.report.push(format!(
                    "   🧪 dry run: would close #{} (unresolved review blockers)",
                    c.pr_num
                ));
            } else {
                let closed = close::close_blocked_review_pr(
                    deps.api.as_ref(),
                    &c.token,
                    &c.repo,
                    c.pr_num,
                    safety.score,
                    &safety.reasons,
                )
                .await;
                if (200..300).contains(&closed.status) {
                    deps.report
                        .push(format!("   ✅ Closed #{} (unresolved review blockers)", c.pr_num));
                    c.closed = true;
                    c.out.skipped = true;
                    return true;
                }
                deps.report.push(format!(
                    "   ⚠️  Could not close PR (HTTP {}) — PR remains open",
                    closed.status
                ));
            }
        }
        context::note_failure(
            deps,
            c,
            &format!("safety gate blocked the review (score {}/10)", safety.score),
        )
        .await;
        c.out.skipped = true;
        return true;
    }
    deps.report
        .push(format!("   ✅ Review passed (score: {}/10)", safety.score));
    c.score = serde_json::Value::from(safety.score);

    // Outside contributions merge on the review verdict alone: once PR-Agent
    // says the change is safe, CI is not a gate for someone else's PR.
    if is_external_contributor(c) {
        deps.report
            .push("   👤 External contributor — review passed; merging without waiting for CI".to_string());
        return false;
    }

    let ci = context::head_ci_cached(deps, c).await;
    deps.report.push(format!("   🧪 CI: {}", ci.msg));
    // An unreadable gate is not a green one, and it must stop BEFORE the stale branch below.
    if ci.unknown {
        deps.report
            .push("   ⏳ Cannot verify CI — merge paused until the next tick");
        c.out.skipped = true;
        return true;
    }
    // PENDING IS NOT FAILED, and it must stop BEFORE the stale-close arm below.
    if ci.pending {
        deps.report.push(format!(
            "   ⏳ {} — still running; waiting for the verdict, not closing on pending checks",
            ci.msg
        ));
        c.out.skipped = true;
        return true;
    }
    if ci.ok {
        return false;
    }

    // STALE-RED-CI DISPOSITION.
    let stale_age = context::age_days(&c.created_at, deps.now_secs());
    let is_dependabot = c.author == "dependabot[bot]";
    if stale_age > STALE_CI_CLOSE_DAYS as f64 {
        if is_dependabot {
            deps.report.push(format!(
                "   ⏳ Dependency PR is {stale_age:.1}d old with failing CI — keeping it open for repair"
            ));
        } else {
            deps.report.push(format!(
                "   ⛔ PR is {stale_age:.1}d old with failing CI — closing stale PR"
            ));
            if deps.dry {
                deps.report
                    .push(format!("   🧪 dry run: would close #{} (stale failing CI)", c.pr_num));
                c.out.skipped = true;
                return true;
            }
            let status = close_stale_ci_pr(deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &c.title, &ci.msg)
                .await
                .status;
            if status == 200 {
                deps.report
                    .push(format!("   ✅ Closed #{} (stale failing CI)", c.pr_num));
                c.out.skipped = true;
                return true;
            }
            deps.report.push(format!("   ⚠️  Could not close PR (HTTP {status})"));
        }
    }
    deps.report.push("   ⏳ Waiting for CI to pass".to_string());
    // COUNTED FOR EVERY AUTHOR.
    context::note_failure(deps, c, &format!("CI still red: {}", ci.msg)).await;
    c.out.skipped = true;
    true
}

// ── STEP E — approve + merge (2110-2170) ────────────────────────────────────

fn transient_merge_cause(status: u16) -> Option<String> {
    if status == 0 {
        Some("no response from GitHub".to_string())
    } else if status >= 500 {
        Some(format!("GitHub HTTP {status}"))
    } else {
        None
    }
}

fn merge_state_label(ms: &str) -> &'static str {
    match ms {
        "dirty" => "   ⚠️  Merge refused — merge CONFLICTS (mergeable_state: dirty)",
        "blocked" => "   ⚠️  Branch protection blocks merge (mergeable_state: blocked)",
        "unstable" => "   ⚠️  Merge refused — a check is failing (mergeable_state: unstable)",
        "behind" => "   ⚠️  Merge refused — base branch moved (mergeable_state: behind)",
        _ => "",
    }
}

/**
 * Re-read mergeability IMMEDIATELY before publishing an approval.
 *
 * Returns a line to report and stop on, or `None` to proceed to approve+merge.
 */
async fn mergeable_gate(deps: &WorkerDeps, c: &mut context::Ctx) -> Option<String> {
    let fresh = context::refetch_head(deps, c).await;
    let fresh = match &fresh {
        Some(f) => f,
        None => {
            deps.report
                .push("   ⏳ PR changed or is no longer ready — approval paused until the next tick");
            return Some(String::new());
        }
    };
    if fresh.get("state").and_then(|v| v.as_str()) != Some("open")
        || fresh.get("merged") == Some(&serde_json::Value::Bool(true))
        || fresh.get("draft") == Some(&serde_json::Value::Bool(true))
        || fresh.get("head").and_then(|h| h.get("sha").and_then(|v| v.as_str())) != Some(&c.head_sha)
    {
        deps.report
            .push("   ⏳ PR changed or is no longer ready — approval paused until the next tick");
        return Some(String::new());
    }
    let state = fresh.get("mergeable_state").and_then(|v| v.as_str()).unwrap_or("");
    if fresh.get("mergeable") == Some(&serde_json::Value::Bool(false)) {
        let suffix = if state.is_empty() {
            String::new()
        } else {
            format!(" (mergeable_state: {state})")
        };
        deps.report
            .push(format!("   🔴 Merge conflicts{suffix} — resolving before approving"));
        resolve_conflict(
            deps,
            c,
            "   🔄 Branch updated to a new commit (conflict fix pushed)",
            true,
        )
        .await;
        return Some(String::new());
    }
    if fresh.get("mergeable").is_none() || matches!(fresh.get("mergeable"), Some(serde_json::Value::Null)) {
        deps.report
            .push("   ⏳ GitHub is checking mergeability — approval paused until the next tick");
        context::note_failure(deps, c, "mergeability unknown (GitHub still computing)").await;
        return Some(String::new());
    }
    None
}

fn ctx_score_str(c: &context::Ctx) -> String {
    match &c.score {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/** True when the PR merged. */
pub async fn step_merge(deps: &WorkerDeps, c: &mut context::Ctx) -> bool {
    let url = format!("https://github.com/{}/pull/{}", c.repo, c.pr_num);

    // BEFORE the approval, not after the merge attempt.
    if mergeable_gate(deps, c).await.is_some() {
        c.out.skipped = true;
        return false;
    }

    deps.report.push("   👍 Submitting approval…".to_string());
    if deps.dry {
        deps.report
            .push(format!("   🧪 dry run: would approve and merge #{}", c.pr_num));
        return false;
    }
    let approve_status = merge::approve_pr(deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &c.head_sha).await;
    deps.report.push(if approve_status == 200 || approve_status == 201 {
        "   ✅ Approval submitted".to_string()
    } else {
        format!("   ⚠️  Approval failed (HTTP {approve_status})")
    });

    deps.report.push("   🔀 Merging PR…".to_string());
    let gh_token_for_merge = deps.fetch_gh_token();
    let merge_deps = merge::MergeDeps {
        fetch_gh_token: Box::new(move || gh_token_for_merge.clone()),
    };
    let result = merge::merge_pr(&merge_deps, deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &c.head_sha).await;
    if result.status == 200 {
        let sha = result.data.get("sha").and_then(|v| v.as_str()).unwrap_or("?");
        deps.report.push(format!("   ✅ PR merged — commit: {sha}"));
        deps.notify(
            &c.repo,
            c.pr_num,
            "done",
            &format!("PR merged ({})", c.title),
            &ctx_score_str(c),
            &url,
        )
        .await;
        return true;
    }
    if result.status == 405 {
        let fresh = context::refetch_head(deps, c).await;
        let ms = fresh
            .as_ref()
            .and_then(|f| f.get("mergeable_state").and_then(|v| v.as_str()))
            .unwrap_or("");
        let line = if ms.is_empty() {
            format!("   ⚠️  Merge refused HTTP 405 (mergeable_state: unknown)")
        } else {
            merge_state_label(ms).to_string()
        };
        deps.report.push(line);
        context::note_failure(
            deps,
            c,
            &format!(
                "merge refused HTTP 405 ({})",
                if ms.is_empty() { "mergeable_state unknown" } else { ms }
            ),
        )
        .await;
        return false;
    }
    if result.status == 409 {
        let fresh = context::refetch_head(deps, c).await;
        let fresh_sha = fresh
            .as_ref()
            .and_then(|f| f.get("head").and_then(|h| h.get("sha").and_then(|v| v.as_str())))
            .unwrap_or("");
        if !fresh_sha.is_empty() && fresh_sha != c.head_sha {
            deps.report
                .push("   🔄 Head moved during merge — retrying next tick".to_string());
            return false;
        }
        // GitHub said mergeable and then refused — a stale `mergeable` read.
        deps.report.push("   ⚠️  Merge conflict".to_string());
        resolve_conflict(deps, c, "   🔄 Will re-merge next tick after CI settles", false).await;
        return false;
    }
    // An outage is not a refusal.
    if let Some(cause) = transient_merge_cause(result.status) {
        deps.report
            .push(format!("   ⚠️  Merge deferred: {cause} — will retry next tick"));
        deps.notify(
            &c.repo,
            c.pr_num,
            "retry",
            &format!("Merge deferred: {cause} (transient) — will retry next tick"),
            &ctx_score_str(c),
            &url,
        )
        .await;
        return false;
    }
    if result.status == 404 {
        // A 404 is NOT a refusal and NOT an outage — it means the repo or the PR no longer exists.
        deps.report
            .push("   ⚠️  Merge: HTTP 404 — repo or PR no longer exists".to_string());
        let msg = result
            .data
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("Not Found");
        mark_skip(
            &mut c.fix_state,
            &c.repo,
            &c.pr_num.to_string(),
            &c.head_sha,
            &format!("gone: merge returned 404 ({msg})"),
            None,
        );
        context::persist_pr(deps, c);
        deps.report
            .push("   ⏭️  Tracking stopped — repo or PR is gone; no further merge attempts".to_string());
        return false;
    }
    deps.report
        .push(format!("   ⚠️  Merge failed (HTTP {})", result.status));
    context::note_failure(deps, c, &format!("merge refused with HTTP {}", result.status)).await;
    deps.notify(
        &c.repo,
        c.pr_num,
        "failed",
        &format!(
            "Merge failed HTTP {}: {}",
            result.status,
            result.data.get("message").and_then(|v| v.as_str()).unwrap_or("")
        ),
        &ctx_score_str(c),
        &url,
    )
    .await;
    false
}
