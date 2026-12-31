// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * Per-PR decision pipeline + tick runner — port of `scripts/pr-queue-worker.py`
 * lines 1833-2186 (`main`). This file is ONLY the orchestrator: the step bodies,
 * the conflict resolver and the shared vocabulary moved to siblings.
 *
 *   ./context — `Ctx`, the `WorkerDeps` injection surface, the constants and
 *               every small helper.
 *   ./steps   — STEP A0 (pin guard), A (review), A2 (lockfile pre-fix),
 *               B (AI fix). Runs before any gate.
 *   ./gates   — the conflict resolver, STEP C/D (safety + CI) and STEP E
 *               (approve + merge). Every arm ends the PR's turn.
 *
 * THE ORDER IS THE PRODUCT: pin guard → review/trigger → permanent skip → AI
 * fix → safety → CI → mergeable → approve+merge, and each gate ends the PR's
 * turn.
 *
 * EVERY REPORT STRING IS A LITERAL — the emoji, the two spaces after
 * `⏭️`/`⚠️` and the 3-space indent are the Python's.
 */

use std::collections::HashSet;
use std::sync::Arc;

use futures::stream::{self, StreamExt};
use serde_json::Value;

use crate::worker::pr::context::{self, ctime, head_ci_cached, notify_skip_once};
use crate::worker::pr::gates::{resolve_conflict, step_merge, step_safety_and_ci};
use crate::worker::pr::safety;
use crate::worker::pr::scan;
use crate::worker::pr::steps::{step_ai_fix, step_bump_guard, step_noop_pr, step_pin_guard, step_review};
use crate::worker::report::Report;
use crate::worker::state::{self, already_fixed};

pub use crate::worker::deps::WorkerDeps;
pub use crate::worker::pr::context::{Ctx, PrResult};

pub const DEFAULT_PR_CONCURRENCY: usize = 4;

fn pr_concurrency() -> usize {
    std::env::var("PR_AGENT_PR_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_PR_CONCURRENCY)
}

/** Python's four counters (1859-1862), summed across the tick's PRs. */
#[derive(Default)]
pub struct PrCounts {
    pub merged: i64,
    pub triggered: i64,
    pub fixed: i64,
    pub skipped: i64,
}

struct DependabotCiStatus {
    state: String,
    message: Option<String>,
}

async fn dependabot_ci_status(deps: &WorkerDeps, c: &mut context::Ctx) -> DependabotCiStatus {
    if c.author != "dependabot[bot]" {
        return DependabotCiStatus {
            state: "not-dependabot".to_string(),
            message: None,
        };
    }
    let ci = head_ci_cached(deps, c).await;
    if ci.ok {
        return DependabotCiStatus {
            state: "green".to_string(),
            message: Some(ci.msg),
        };
    }
    if ci.pending {
        return DependabotCiStatus {
            state: "pending".to_string(),
            message: Some(ci.msg),
        };
    }
    DependabotCiStatus {
        state: if ci.unknown { "unknown" } else { "red" }.to_string(),
        message: Some(ci.msg),
    }
}

/** One PR, start to finish, in the Python's order. */
pub async fn process_pr(deps: &WorkerDeps, open: &scan::OpenPr) -> PrResult {
    let token = open.token.clone();
    let repo = open.repo.clone();
    let pr = open.pr.as_ref();

    let pr_num = pr.and_then(|p| p.get("number").and_then(|n| n.as_i64())).unwrap_or(0);
    let title = context::title_of(pr.unwrap_or(&Value::Null));
    let head_sha = context::str_of(
        pr.and_then(|p| p.get("head").and_then(|h| h.get("sha")))
            .unwrap_or(&Value::Null),
    );
    let head_ref = context::str_of(
        pr.and_then(|p| p.get("head").and_then(|h| h.get("ref")))
            .unwrap_or(&Value::Null),
    );
    let base_ref = context::str_of(
        pr.and_then(|p| p.get("base").and_then(|b| b.get("ref")))
            .unwrap_or(&Value::Null),
    );
    let author = context::str_of(
        pr.and_then(|p| p.get("user").and_then(|u| u.get("login")))
            .unwrap_or(&Value::Null),
    );
    let is_fork_pr = pr
        .and_then(|p| {
            p.get("head")
                .and_then(|h| h.get("repo").and_then(|r| r.get("full_name").and_then(|r| r.as_str())))
        })
        .map_or(false, |full| full != repo);
    let mergeable = pr.and_then(|p| p.get("mergeable").and_then(|v| v.as_bool()));
    let created_at = pr.and_then(|p| p.get("created_at").cloned());

    let mut c = context::Ctx {
        token,
        repo: repo.clone(),
        pr_num,
        title,
        head_sha,
        head_ref,
        base_ref,
        author,
        is_fork_pr,
        mergeable,
        created_at,
        fix_state: deps.load_fix_state(),
        closed: false,
        no_code_review: false,
        score: Value::from(""),
        out: PrResult::default(),
        ci_cache: None,
        ci_passed_cache: None,
        review_cache: None,
    };

    deps.report.push(format!("{}", "─".repeat(40)));
    deps.report.push(format!("🔀 {repo} #{} — {}", c.pr_num, c.title));
    deps.report
        .push(format!("   👤 {} | branch: {} → {}", c.author, c.head_ref, c.base_ref));

    if !crate::support::owner_scope::repo_allowed(&repo) {
        deps.report.push(format!(
            "   ⏭️  {repo}: owner is not in PR_AGENT_ALLOWED_OWNERS — not processing"
        ));
        c.out.skipped = true;
        return c.out;
    }

    if pr.map_or(false, |p| {
        p.get("merged") == Some(&Value::Bool(true)) || p.get("state").and_then(|v| v.as_str()) != Some("open")
    }) {
        deps.report.push("   ⏭️  PR is already merged or closed");
        c.out.skipped = true; // Python lines 1877-1879
        return c.out;
    }
    // A DRAFT IS NOT READY, AND THE WORKER MUST NOT DO ITS WORK FOR IT.
    if pr.map_or(false, |p| p.get("draft") == Some(&Value::Bool(true))) {
        deps.report
            .push("   ⏭️  Draft PR — waiting for the author to mark it ready for review");
        c.out.skipped = true;
        return c.out;
    }
    if step_pin_guard(deps, &mut c).await {
        return c.out;
    }
    // BEFORE the review: a bump that cannot install does not need a review, an
    // AI fix, or a CI wait.
    if step_bump_guard(deps, &mut c).await {
        return c.out;
    }

    let early_skip_reason = state::get_skip_reason(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    if let Some(reason) = early_skip_reason {
        deps.report
            .push(format!("   ⏭️  Permanently skipped: {reason} (until head SHA changes)"));
        // Python line 1947 calls notify_skip_once as a BARE statement — notify
        // silently, no `🔔 Skip notified` line.
        notify_skip_once(deps, &mut c, &reason).await;
        c.out.skipped = true;
        return c.out;
    }

    let dependabot_status = dependabot_ci_status(deps, &mut c).await;
    let existing_review = if dependabot_status.state == "green" {
        context::review_comment_cached(deps, &mut c).await
    } else {
        None
    };
    if dependabot_status.state == "green"
        && dependabot_status.message.as_deref().map_or(false, |m| {
            !m.contains("No CI configured") && !m.contains("No test CI configured")
        })
        && (!existing_review.is_some() || safety::analyze_review_safety(existing_review.as_deref().unwrap_or("")).safe)
        && !(c
            .fix_state
            .get(&c.repo)
            .and_then(|v| v.as_object())
            .and_then(|o| o.get(&c.pr_num.to_string()))
            .map_or(false, |e| {
                e.get("sha").and_then(|v| v.as_str()) == Some(&c.head_sha)
                    && e.get("fix_commits").and_then(|v| v.as_i64()).unwrap_or(0) > 0
            }))
    {
        deps.report.push(format!(
            "   🤖 Dependabot CI green ({}) — merging without AI review",
            dependabot_status.message.as_deref().unwrap_or("")
        ));
        c.score = Value::from("N/A");
        c.out.merged = step_merge(deps, &mut c).await;
        if !c.out.merged {
            c.out.skipped = true;
        }
        return c.out;
    }

    let mut review = step_review(deps, &mut c, true).await;
    if review.is_none() {
        // Triggered review: NOT a skip (line 1934).
        return c.out;
    }
    let mut review_str = review.unwrap();
    if step_noop_pr(deps, &mut c, &review_str).await {
        return c.out;
    }

    let mut already = already_fixed(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    if dependabot_status.state == "red" {
        already = false;
        deps.report
            .push("   🔧 Dependabot CI failed — checking AI repair options");
    }
    let skip_reason = state::get_skip_reason(&mut c.fix_state, &c.repo, &c.pr_num.to_string(), &c.head_sha);
    if let Some(reason) = skip_reason {
        // Respect the recorded reason until the head changes. This site
        // notifies silently (no `🔔 Skip notified` line).
        deps.report
            .push(format!("   ⏭️  Permanently skipped: {reason} (until head SHA changes)"));
        notify_skip_once(deps, &mut c, &reason).await;
        c.out.skipped = true;
        return c.out;
    }

    let reviewed_head = c.head_sha.clone();
    step_ai_fix(deps, &mut c, already, &review_str).await;
    if c.closed {
        return c.out;
    }
    if c.head_sha != reviewed_head {
        // A pushed fix (or concurrent author push) invalidates the old verdict.
        c.no_code_review = false;
        review = step_review(deps, &mut c, false).await;
        if review.is_none() {
            return c.out;
        }
        review_str = review.unwrap();
    }
    if step_safety_and_ci(deps, &mut c, &review_str).await {
        return c.out;
    }

    // `Some(false)`, NOT falsy: GitHub's `mergeable` is null while it computes.
    if c.mergeable == Some(false) {
        deps.report.push("   🔴 Merge conflicts");
        resolve_conflict(
            deps,
            &mut c,
            "   🔄 Branch updated to a new commit (conflict fix pushed)",
            true,
        )
        .await;
        c.out.skipped = true;
        return c.out;
    }
    c.out.merged = step_merge(deps, &mut c).await;
    // Python: every non-merged arm falls into skipped_count.
    if !c.out.merged {
        c.out.skipped = true;
    }
    return c.out;
}

/** One cron tick: lock → upstream sync → PR fan-out → summary → flush, with the
 * lock released on every exit including a throw. */
pub async fn run_tick(deps: &WorkerDeps) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let start = deps.now_secs();
    let mut sweep_notice = String::new();

    let lock = match deps.acquire_lock() {
        Ok(Some(lock)) => lock,
        _ => return lines, // Python lines 1837-1838
    };
    struct LockGuard(Option<crate::worker::lock::WorkerLock>);
    impl Drop for LockGuard {
        fn drop(&mut self) {
            if let Some(lock) = self.0.take() {
                lock.release();
            }
        }
    }
    let _guard = LockGuard(Some(lock));

    let sync_lines = crate::worker::sync::run::run_upstream_sync(
        deps,
        crate::worker::sync::run::UpstreamSyncOptions {
            only: None,
            dry: deps.dry,
        },
    )
    .await;
    let all_prs = scan::gather_open_prs(deps).await;

    // Sweep BEFORE the empty-queue early return.
    if !deps.dry {
        let open_keys: HashSet<String> = all_prs
            .iter()
            .filter_map(|o| {
                o.pr.as_ref()
                    .and_then(|p| p.get("number").and_then(|n| n.as_i64()))
                    .map(|n| format!("{}/{n}", o.repo))
            })
            .collect();
        let swept = deps.workdirs().sweep_stale(&open_keys);
        if swept > 0 {
            sweep_notice = format!("   🧹 Swept {swept} stale clone workdir(s) / prompt audit(s) for closed PRs");
        }
    }
    if all_prs.is_empty() && sync_lines.is_empty() {
        if !sweep_notice.is_empty() {
            lines.push(sweep_notice);
        }
        return lines; // Python lines 1847-1848
    }

    // The tick buffer pushes to both `lines` and `deps.report` (Discord).
    struct TickReport<'a> {
        lines: &'a mut Vec<String>,
        deps: &'a WorkerDeps,
    }
    impl<'a> TickReport<'a> {
        fn push(&mut self, line: &str) {
            self.lines.push(line.to_string());
            self.deps.report.push(line);
        }
    }
    let mut report = TickReport {
        lines: &mut lines,
        deps,
    };

    report.push(&format!("🔍 PR Queue Worker — {}", ctime(start)));
    report.push(&"=".repeat(50));
    if !sweep_notice.is_empty() {
        report.push(&sweep_notice);
    }
    for line in &sync_lines {
        report.push(line);
    }
    let concurrency = pr_concurrency();
    if !all_prs.is_empty() {
        report.push(&format!("📋 Found {} open PR(s) to process", all_prs.len()));
        if context::AI_FIX_ENABLED {
            report.push("   ✨ AI repair enabled");
        }
    }

    let outcomes: Vec<(PrResult, Vec<String>)> = stream::iter(all_prs.iter().cloned())
        .map(|open| {
            let pr_report = Arc::new(Report::new());
            let pr_deps = deps.with_report(pr_report.clone());
            async move {
                let res = process_pr(&pr_deps, &open).await;
                (res, pr_report.take_lines())
            }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let mut counts = PrCounts::default();
    for (r, pr_lines) in outcomes {
        for line in pr_lines {
            report.push(&line);
        }
        if r.merged {
            counts.merged += 1;
        }
        if r.triggered {
            counts.triggered += 1;
        }
        if r.fixed {
            counts.fixed += 1;
        }
        if r.skipped {
            counts.skipped += 1;
        }
    }

    // Prune AFTER the PRs are processed, so this tick's own entries survive.
    if !deps.dry {
        let open_keys: HashSet<String> = all_prs
            .iter()
            .filter_map(|o| {
                o.pr.as_ref()
                    .and_then(|p| p.get("number").and_then(|n| n.as_i64()))
                    .map(|n| format!("{}/{n}", o.repo))
            })
            .collect();
        let removed = state::prune_closed_fix_state_file(&deps.fix_state_file, &open_keys, None);
        if removed > 0 {
            report.push(&format!(
                "   🧹 Pruned {removed} fix-state entr(ies) for closed/merged PRs"
            ));
        }
        let swept = deps.workdirs().sweep_stale(&open_keys);
        if swept > 0 {
            report.push(&format!("   🧹 Swept {swept} stale clone workdir(s) for closed PRs"));
        }
    }

    report.push(&format!("{}", "=".repeat(50)));
    report.push(&format!("📊 Summary ({:.1}s)", deps.now_secs() - start)); // Python line 2175
    if context::AI_FIX_ENABLED {
        report.push(&format!("   ✨ AI fixes applied: {}", counts.fixed));
    }
    report.push(&format!("   ✅ Merged: {}", counts.merged));
    report.push(&format!("   📡 Reviews triggered: {}", counts.triggered));
    report.push(&format!("   ⏭️  Skipped: {}", counts.skipped));
    report.push(&"=".repeat(50));

    // `flush_log` (2183). On a non-TTY the flush posts to the ops channel,
    // which is one of the four effects `--dry` suppresses.
    if !deps.dry {
        deps.flush_report().await;
    }
    drop(report);
    lines
}
