// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * STEPS A0 / A / A2 / B — the walk from "a PR arrived" to "the AI fix has run or
 * declined to", extracted verbatim from `./pipeline` for the 400-line cap. THIS
 * IS A MOVE, NOT A REWRITE.
 *
 * The ORDER here is the product and it is unchanged: the pin guard runs BEFORE
 * the review and its end-of-turn is unconditional, a triggered review is NOT a
 * skip, and the trivial-PR lockfile pre-fix runs before the agent. Every report
 * string, the emoji, the two spaces after `⏭️`/`⚠️` and the 3-space indent are
 * the Python's.
 */

use serde_json::{Map, Value};

use crate::worker::deps::WorkerDeps;
use crate::worker::pr::autofix;
use crate::worker::pr::bump_guard;
use crate::worker::pr::ci;
use crate::worker::pr::close;
use crate::worker::pr::context::{self, AI_FIX_BUDGET_CEILING, AI_FIX_ENABLED, AI_FIX_RETRY_CEILING, NO_CODE_REVIEW};
use crate::worker::pr::fix_loop;
use crate::worker::pr::lockfix;
use crate::worker::pr::managers;
use crate::worker::pr::pins;
use crate::worker::pr::relock;
use crate::worker::pr::review;
use crate::worker::pr::safety;
use crate::worker::state::{self, mark_bad_bump, mark_fixed};

// ── STEP A0 — toolchain pin guard (1882-1899) ───────────────────────────────

/** True when the PR's turn is over. Closes dependabot bumps of a pinned major. */
pub async fn step_pin_guard(deps: &WorkerDeps, c: &mut context::Ctx) -> bool {
    if c.author != "dependabot[bot]" {
        return false;
    }
    let violation = pins::toolchain_pin_violation(&c.repo, &c.title);
    let Some((pkg, old_ver, new_ver)) = violation else {
        return false;
    };
    // Allowed major for this package in this repo's pin table.
    let allowed_major = pins::TOOLCHAIN_PINS
        .iter()
        .find(|(r, _)| *r == c.repo)
        .and_then(|(_, p)| p.iter().find(|(k, _)| *k == pkg).map(|(_, v)| *v))
        .unwrap_or(0);
    deps.report.push(format!(
        "   ⛔ Toolchain pin violation: {pkg} {old_ver} → {new_ver} (allowed major {allowed_major})"
    ));
    if deps.dry {
        deps.report
            .push(format!("   🧪 dry run: would close #{} (pin violation)", c.pr_num));
        c.out.skipped = true;
        return true;
    }
    let closed =
        pins::close_toolchain_pr(deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &pkg, &old_ver, &new_ver).await;
    if closed.status == 200 {
        deps.report.push(format!("   ✅ Closed #{} (pin violation)", c.pr_num));
        c.out.skipped = true; // Python counts a skip ONLY on a 200 close.
    } else {
        deps.report.push(format!(
            "   ⚠️  Could not close PR (HTTP {}) — PR remains open",
            closed.status
        ));
    }
    true
}

// ── STEP A — review (1901-1936) ─────────────────────────────────────────────

/**
 * Returns the review body, or None when the PR STOPS for this tick — a review
 * was just triggered and needs a cycle.
 */
pub async fn step_review(deps: &WorkerDeps, c: &mut context::Ctx, allow_no_code_marker: bool) -> Option<String> {
    // THE HEAD SHA IS PART OF THE QUESTION. A guide published for an earlier
    // commit is not a review of this one.
    let found = context::review_comment_cached(deps, c).await;
    if let Some(found) = found {
        deps.report
            .push("   📝 Review found for the current commit".to_string());
        return Some(found);
    }
    // The trivial-PR branch is a fix, not an optimisation.
    if allow_no_code_marker
        && lockfix::is_trivial_pr(&c.title, &c.author)
        && review::find_trivial_no_review_marker(deps.api.as_ref(), &c.token, &c.repo, c.pr_num).await
    {
        deps.report
            .push("   📝 PR-Agent found no code to review; checking CI before merge".to_string());
        c.no_code_review = true;
        return Some(NO_CODE_REVIEW.to_string());
    }
    deps.report
        .push("   📡 No review for this commit — requesting PR-Agent review…".to_string());
    if deps.dry {
        deps.report.push("   [dry] Would trigger PR-Agent review".to_string());
        return None;
    }
    let result = review::trigger_review(deps, &c.repo, c.pr_num, &c.title, &c.head_sha, &c.head_ref, &c.base_ref).await;
    if context_review_status_ok(&result) {
        deps.report.push(format!(
            "   ✅ PR-Agent review requested (HTTP {})",
            trigger_result_number(&result)
        ));
        c.out.triggered = true;
    } else {
        deps.report.push(format!(
            "   ⚠️  Review request failed: {}",
            trigger_result_string(&result)
        ));
    }
    None
}

fn trigger_result_string(r: &review::TriggerResult) -> String {
    match r {
        review::TriggerResult::Status(s) => s.to_string(),
        review::TriggerResult::Error(e) => e.clone(),
    }
}

fn trigger_result_number(r: &review::TriggerResult) -> u16 {
    match r {
        review::TriggerResult::Status(s) => *s,
        review::TriggerResult::Error(_) => 0,
    }
}

fn context_review_status_ok(r: &review::TriggerResult) -> bool {
    matches!(r, review::TriggerResult::Status(s) if (200..300).contains(s))
}

// ── STEP A3 — empty-diff PR close ─────────────────────────────────────────

/** True when the PR's turn is over. Closes a PR with no diff against its base. */
pub async fn step_noop_pr(deps: &WorkerDeps, c: &mut context::Ctx, review: &str) -> bool {
    if !review.to_lowercase().contains("no reviewable code changes found") {
        return false;
    }
    let Some(pr) = context::refetch_head(deps, c).await else {
        return false;
    };
    let empty = pr.get("changed_files").and_then(|v| v.as_i64()) == Some(0)
        || (pr.get("additions").and_then(|v| v.as_i64()) == Some(0)
            && pr.get("deletions").and_then(|v| v.as_i64()) == Some(0));
    if !empty {
        return false;
    }
    deps.report.push(format!(
        "   ⛔ Empty PR #{}: no changed files against base — nothing to review or repair",
        c.pr_num
    ));
    if deps.dry {
        deps.report
            .push(format!("   🧪 dry run: would close #{} (empty diff)", c.pr_num));
        c.out.skipped = true;
        return true;
    }
    let closed = close::close_empty_pr(deps.api.as_ref(), &c.token, &c.repo, c.pr_num).await;
    if (200..300).contains(&closed.status) {
        deps.report.push(format!("   ✅ Closed #{} (empty diff)", c.pr_num));
        c.closed = true;
        c.out.skipped = true;
    } else {
        deps.report.push(format!(
            "   ⚠️  Could not close PR (HTTP {}) — PR remains open",
            closed.status
        ));
    }
    true
}

// ── STEP A2 — lockfile pre-fix for trivial PRs (1953-1986) ─────────────────

/**
 * For a lockfile-only PR whose CI is red, re-resolve and push the stale
 * lockfile BEFORE the AI agent runs — deterministically, for EVERY toolchain
 * the repo actually uses.
 */
pub async fn step_lock_prefix(deps: &WorkerDeps, c: &mut context::Ctx) {
    if c.is_fork_pr {
        deps.report
            .push("   ⏭️  Fork PR — skipping lockfile repair".to_string());
        return;
    }
    let early = context::ci_passed_cached(deps, c).await;
    // A RUNNING SUITE IS NOT A RED ONE.
    if early.ok || early.pending || early.unknown {
        return;
    }
    let candidates = managers::detect_package_managers(deps.api.as_ref(), &c.token, &c.repo, &c.head_sha)
        .await
        .into_iter()
        .filter(|pm| !managers::mentions_lockfile(&early.msg, pm))
        .collect::<Vec<_>>();
    for pm in candidates {
        deps.report.push(format!(
            "   🔧 CI failed — checking whether {} needs repair…",
            managers::primary_lockfile(&pm)
        ));
        if deps.dry {
            deps.report
                .push("   🧪 dry run: would re-resolve and push the lockfile".to_string());
            return;
        }
        let lockfix_result = relock::fix_lockfile(deps, &pm, &c.repo, c.pr_num, &c.head_ref, &c.base_ref).await;
        if !lockfix_result.ok {
            continue;
        }
        deps.report.push(format!("   ✅ {}", lockfix_result.summary));
        if let Some(fresh) = context::refetch_head(deps, c).await {
            if let Some(sha) = context::moved_sha(&fresh, &c.head_sha) {
                deps.report.push("   🔄 Branch updated to a new commit".to_string());
                c.head_sha = sha;
            }
        }
        return;
    }
}

// ── STEP A1 — unshippable-bump guard ────────────────────────────────────────

/**
 * Refuse a Dependabot bump that cannot install, BEFORE any agent run.
 *
 * It returns true when the PR's turn is over. The PR is NOT closed: closing a
 * Dependabot bump is a silent loss, so the evidence is commented and a human
 * decides. The cached reason makes later ticks free.
 */
pub async fn step_bump_guard(deps: &WorkerDeps, c: &mut context::Ctx) -> bool {
    if c.author != "dependabot[bot]" {
        return false;
    }
    let cached = state::bad_bump_reason(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    if let Some(cached) = cached {
        deps.report
            .push(format!("   ⛔ Unshippable bump (cached at this SHA): {cached}"));
        c.out.skipped = true;
        return true;
    }
    let bad = bump_guard::find_bad_bump(deps, &c.title).await;
    let Some(bad) = bad else {
        return false;
    };
    deps.report.push(format!("   ⛔ Unshippable bump: {}", bad.reason));
    mark_bad_bump(
        &mut c.fix_state,
        &c.repo,
        &c.pr_num.to_string(),
        &c.head_sha,
        &bad.reason,
        None,
    );
    context::persist_pr(deps, c);
    if deps.dry {
        deps.report
            .push(format!("   🧪 dry run: would comment the evidence on #{}", c.pr_num));
        c.out.skipped = true;
        return true;
    }
    let status = bump_guard::comment_bad_bump(deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &bad).await;
    deps.report.push(if status >= 200 && status < 300 {
        "   💬 Evidence posted — PR left open for manual review; AI repair skipped".to_string()
    } else {
        format!("   ⚠️  Could not comment the evidence (HTTP {status})")
    });
    c.out.skipped = true;
    true
}

// ── STEP B — AI fix (1951-2029) ─────────────────────────────────────────────

/**
 * Runs the agent on the PR branch, or skips because this SHA was handled
 * already. `check_pr_still_valid` runs FIRST so a PR closed under us is not
 * paid for, and its NEW head is adopted so the merge path re-reads reality.
 */
pub async fn step_ai_fix(deps: &WorkerDeps, c: &mut context::Ctx, already: bool, review: &str) {
    // Repair lockfiles first, then decide from current CI and review evidence.
    let before_lock_repair = c.head_sha.clone();
    if lockfix::is_trivial_pr(&c.title, &c.author) && !already {
        step_lock_prefix(deps, c).await;
    }
    // The old review no longer describes a lockfile repair that just landed.
    if c.head_sha != before_lock_repair {
        return;
    }
    if !AI_FIX_ENABLED {
        return;
    }

    // THE BUDGET CEILING.
    let budget_runs = state::budget_run_count(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    if budget_runs >= AI_FIX_BUDGET_CEILING {
        deps.report.push(format!(
            "   ⏭️  Agent budget spent {budget_runs}× at this SHA — leaving it to the CI gate (not a skip)"
        ));
        return;
    }
    if deps.dry {
        deps.report.push("   🧪 dry run: would run AI repair".to_string());
        return;
    }
    if c.is_fork_pr {
        deps.report.push("   ⏭️  Fork PR — skipping AI repair".to_string());
        return;
    }

    // ── NO AGENT RUN WHEN CI IS ALREADY GREEN ─────────────────────────────
    let ci_now = context::ci_passed_cached(deps, c).await;
    let review_blocked = !review.is_empty() && !safety::analyze_review_safety(review).safe;
    if ci_now.ok && !review_blocked {
        deps.report.push(format!(
            "   ✅ CI passed ({}) — no repair needed; checking merge readiness",
            ci_now.msg
        ));
        return;
    }
    if ci_now.unknown {
        deps.report.push(format!(
            "   ⏳ Cannot read CI ({}) — waiting before attempting repair",
            ci_now.msg
        ));
        return;
    }
    // PENDING is not RED.
    if ci_now.pending {
        deps.report.push(format!(
            "   ⏳ {} — waiting for results before attempting repair",
            ci_now.msg
        ));
        return;
    }

    let entry = c
        .fix_state
        .get(&c.repo)
        .and_then(|v| v.as_object())
        .and_then(|o| o.get(&c.pr_num.to_string()));
    let repair_runs = entry.map_or(0, |e| {
        if e.get("repair_sha").and_then(|v| v.as_str()) == Some(&c.head_sha)
            && deps.now_secs() < e.get("repair_after").and_then(|v| v.as_i64()).unwrap_or(0) as f64
        {
            e.get("repair_runs").and_then(|v| v.as_i64()).unwrap_or(0)
        } else {
            0
        }
    });
    if repair_runs >= AI_FIX_RETRY_CEILING {
        deps.report.push(format!(
            "   ⏭️  Repair attempts spent {repair_runs}× at this SHA — cooling down before retrying"
        ));
        return;
    }
    deps.report.push(if review_blocked {
        "   🔧 Review found blockers — starting a repair from the findings".to_string()
    } else {
        format!("   🔧 CI failed ({}) — starting AI repair", ci_now.msg)
    });

    // ── FIX UNTIL CI IS GREEN ─────────────────────────────────────────────
    let max_iterations = fix_loop::MAX_FIX_ITERATIONS;
    for iteration in 1..=max_iterations {
        let (valid, new_sha, new_mergeable, reason) =
            autofix::check_pr_still_valid(deps.api.as_ref(), &c.token, &c.repo, c.pr_num, &c.head_sha).await;
        if !valid {
            deps.report.push(format!("   ⏭️  Repair paused: {reason}"));
            if reason == "PR was closed/merged" {
                c.closed = true;
                c.out.skipped = true;
                return;
            }
            if !new_sha.is_empty() {
                c.head_sha = new_sha;
                c.mergeable = new_mergeable.and_then(|v| v.as_bool());
            }
            return;
        }

        c.fix_state
            .entry(c.repo.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let pr_key = c.pr_num.to_string();
        {
            let repo_map = c.fix_state.get_mut(&c.repo).unwrap().as_object_mut().unwrap();
            repo_map
                .entry(pr_key.clone())
                .or_insert_with(|| Value::Object(Map::new()));
        }
        let repair_entry = c
            .fix_state
            .get(&c.repo)
            .and_then(|v| v.as_object())
            .and_then(|o| o.get(&pr_key))
            .unwrap();
        let prior_runs = if repair_entry.get("repair_sha").and_then(|v| v.as_str()) == Some(&c.head_sha)
            && deps.now_secs() < repair_entry.get("repair_after").and_then(|v| v.as_i64()).unwrap_or(0) as f64
        {
            repair_entry.get("repair_runs").and_then(|v| v.as_i64()).unwrap_or(0)
        } else {
            0
        };
        if prior_runs >= AI_FIX_RETRY_CEILING {
            return;
        }
        {
            let repo_map = c.fix_state.get_mut(&c.repo).unwrap().as_object_mut().unwrap();
            let pr_map = repo_map.get_mut(&pr_key).unwrap().as_object_mut().unwrap();
            pr_map.insert("repair_sha".to_string(), Value::String(c.head_sha.clone()));
            pr_map.insert("repair_runs".to_string(), Value::from(prior_runs + 1));
            pr_map.insert(
                "repair_after".to_string(),
                Value::from((deps.now_secs() + 30.0 * 60.0) as i64),
            );
        }
        context::persist_pr(deps, c);
        autofix::kill_orphaned_agent(deps, &c.repo, c.pr_num);
        let result = autofix::run_ai_fix(
            deps,
            &c.repo,
            c.pr_num,
            &c.title,
            &c.head_sha,
            &c.head_ref,
            &c.base_ref,
            &c.token,
            if review_blocked { review } else { "" },
        )
        .await;

        if !result.ok {
            if result.summary == autofix::PR_CLOSED_OR_MERGED_BEFORE_PUSH {
                deps.report
                    .push("   ⏭️  PR was closed/merged before push — stopping repair".to_string());
                c.closed = true;
                c.out.skipped = true;
                return;
            }
            report_ai_fix_failure(deps, c, &result.summary).await;
            return;
        }

        deps.report.push(format!("   ✨ {}", result.summary));
        let tip_sha = if result.tip_sha.is_empty() {
            c.head_sha.clone()
        } else {
            result.tip_sha.clone()
        };
        mark_fixed(
            &mut c.fix_state,
            &c.repo,
            &c.pr_num.to_string(),
            &tip_sha,
            result.commits,
            None,
        );
        context::persist_pr(deps, c);
        if result.commits > 0 {
            c.out.fixed = true;
        }

        if result.commits == 0 {
            // Nothing was pushed. Read the CURRENT failure and say it.
            deps.report
                .push("   ⏭️  Agent made no commit — checking CI on the current head".to_string());
            let fresh = context::refetch_head(deps, c).await;
            if let Some(fresh) = &fresh {
                if autofix::is_pr_closed_or_merged(fresh) {
                    deps.report
                        .push("   ⏭️  PR was closed/merged — stopping repair".to_string());
                    c.closed = true;
                    c.out.skipped = true;
                    return;
                }
                if let Some(sha) = context::moved_sha(fresh, &c.head_sha) {
                    c.head_sha = sha;
                }
            }
            let current = ci::check_ci_passed(
                deps.api.as_ref(),
                &c.token,
                &c.repo,
                &c.head_sha,
                &deps.fetch_gh_token(),
            )
            .await;
            if !current.ok && !current.unknown && !current.pending {
                deps.report.push(format!(
                    "   ⚠️  CI is red and the agent could not fix it: {}",
                    current.msg
                ));
                deps.report
                    .push("   ⏭️  No repair landed; manual review may be needed".to_string());
            }
            return;
        }

        // New commit on the branch: adopt the head and WAIT for CI on it.
        let fresh = context::refetch_head(deps, c).await;
        if let Some(fresh) = &fresh
            && autofix::is_pr_closed_or_merged(fresh)
        {
            deps.report
                .push("   ⏭️  PR was closed/merged — stopping repair".to_string());
            c.closed = true;
            c.out.skipped = true;
            return;
        }
        let sha = fresh
            .as_ref()
            .and_then(|f| context::moved_sha(f, &c.head_sha))
            .or_else(|| {
                if result.tip_sha.is_empty() || result.tip_sha == c.head_sha {
                    None
                } else {
                    Some(result.tip_sha.clone())
                }
            });
        if let Some(sha) = &sha {
            deps.report
                .push("   🔄 Branch updated — checking the new commit before merge".to_string());
            c.head_sha = sha.clone();
            c.mergeable = fresh
                .as_ref()
                .and_then(|f| f.get("mergeable").and_then(|v| v.as_bool()));
        }

        let verdict = fix_loop::wait_for_ci_settled(
            deps.api.as_ref(),
            &c.token,
            &c.repo,
            &c.head_sha,
            fix_loop::PollOpts {
                sleep: Box::new(|ms| {
                    Box::pin(tokio::time::sleep(std::time::Duration::from_millis(ms)))
                        as Pin<Box<dyn std::future::Future<Output = ()> + Send>>
                }),
                now: Some(Box::new(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0)
                })),
                interval_ms: None,
                timeout_ms: None,
                expected_checks: Some(vec!["verify".to_string()]),
                pat: Some(deps.fetch_gh_token()),
                startup_grace_ms: Some(60_000),
            },
        )
        .await;
        if review_blocked {
            return; // A new review must judge the repaired head before another repair.
        }
        if verdict.ci.ok {
            deps.report.push(format!(
                "   ✅ CI green after iteration {iteration} — {}",
                verdict.ci.msg
            ));
            return;
        }
        if verdict.timed_out {
            deps.report.push(format!(
                "   ⏳ CI still pending after {}s — leaving it to the CI gate",
                fix_loop::CI_WAIT_TIMEOUT_MS / 1000
            ));
            return;
        }
        if verdict.ci.unknown {
            deps.report
                .push(format!("   ⚠️  {} — cannot verify, not iterating", verdict.ci.msg));
            return;
        }
        if !fix_loop::should_iterate_again(&verdict, iteration, Some(max_iterations)) {
            deps.report.push(format!(
                "   ⚠️  CI still red after {max_iterations} fix iteration(s) — {}",
                verdict.ci.msg
            ));
            deps.report
                .push("   ⏭️  Repair paused — the next tick checks CI on the new head".to_string());
            return;
        }
        deps.report
            .push(fix_loop::iteration_line(iteration, max_iterations, &verdict.ci));
    }
}

/**
 * Report a fix attempt that FAILED (as opposed to one that completed with no
 * commit). Extracted so the iteration loop can call it without duplicating the
 * transient/permanent split.
 */
async fn report_ai_fix_failure(deps: &WorkerDeps, c: &mut context::Ctx, summary: &str) {
    deps.report
        .push(format!("   ⚠️  AI repair did not complete: {summary}"));
    // A run cut off by its own turn/time allowance is counted FIRST.
    if context::is_budget_exhaustion(summary) {
        let runs = state::bump_budget_run(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
        context::persist_pr(deps, c);
        let left = AI_FIX_BUDGET_CEILING - runs;
        deps.report.push(if left > 0 {
            format!(
                "   🔁 Agent exhausted its budget ({runs}/{AI_FIX_BUDGET_CEILING} at this SHA — retrying next tick)"
            )
        } else {
            format!(
                "   ⏭️  Agent budget spent ({runs}/{AI_FIX_BUDGET_CEILING}) — leaving it to the CI gate, not a skip"
            )
        });
        return;
    }
    if context::is_infra(summary) && !context::is_transient_infra(summary) {
        // Infra-level failure: permanently skip at this SHA.
        let why = context::strip_infra(summary);
        state::mark_skip(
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
    if context::is_transient_infra(summary) {
        // A TRANSIENT infra failure — deliberately NOT recorded as a skip.
        let attempts = state::bump_attempt(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
        context::persist_pr(deps, c);
        deps.report.push(format!(
            "   🔁 Transient infra failure — will retry next tick (attempt {attempts})"
        ));
    }
}

use std::pin::Pin;
