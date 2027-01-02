//! Worker CLI modes — port of `legacy/worker/src/index.ts` and `cli/*.ts`.
//!
//! `bootstrap_env()` must stay the first statement of every entry: PATH and the
//! `PR_AGENT_*` secrets have to be in place before anything reads config.
//! The SIGTERM handler releases the lock held by a timer mode and exits 143.

use std::collections::BTreeMap;
use std::env;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::worker::deps::{TMP_BASE, WorkerDeps};
use crate::worker::env::bootstrap_env;
use crate::worker::lock::{LOCK_FILE, TIMER_LOCK_BUDGET_MS, WorkerLock, acquire_with_wait, lock_deferred_line};
use crate::worker::ops::ci_triage::run_triage;
use crate::worker::ops::code_scanning_autofix::{CodeScanningAutofixDeps, run_code_scanning_autofix};
use crate::worker::ops::disk_guard::{DiskGuardOptions, guard_disk, node_disk_deps};
use crate::worker::ops::hygiene::run_hygiene;
use crate::worker::ops::repo_list::list_all_owned_repos;
use crate::worker::ops::repo_settings::enforce_repo_settings;
use crate::worker::ops::security::{code_scanning_url, fetch_open_code_scanning_alerts_result};
use crate::worker::ops::sync_hooks::{SyncHooksDeps, dependabot_template_body, run_sync_hooks};
use crate::worker::ops::vuln_autofix::{VulnAutofixDeps, run_vuln_autofix};
use crate::worker::ops::vuln_fixer::{
    dependabot_url, derivable_lanes, has_patch, missing_lanes, repo_lanes, scan_vulns, summarize_vulns,
};
use crate::worker::pr::pipeline::run_tick;
use crate::worker::report::Report;
use crate::worker::state::load_sync_state;
use crate::worker::sync::run::{UpstreamSyncOptions, run_upstream_sync};

static RELEASE_HELD: OnceLock<Mutex<Option<WorkerLock>>> = OnceLock::new();

fn release_slot() -> &'static Mutex<Option<WorkerLock>> {
    RELEASE_HELD.get_or_init(|| Mutex::new(None))
}

fn set_release_held(lock: Option<WorkerLock>) {
    if let Ok(mut slot) = release_slot().lock() {
        *slot = lock;
    }
}

/// Called by the console `worker` command's SIGTERM handler: release the held
/// lock (if any), then exit `128 + 15`.
pub fn release_held_on_term() {
    if let Ok(mut slot) = release_slot().lock() {
        if let Some(lock) = slot.take() {
            lock.release();
        }
    }
}

fn work_base() -> String {
    env::var("PR_AGENT_WORK_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| TMP_BASE.to_string())
}

fn sync_hooks_gate_enabled() -> bool {
    env::var("PR_AGENT_SYNC_HOOKS").ok().as_deref() == Some("1")
}

/// Exit 1 means "something failed", not "nothing changed": only a line the
/// module emitted with the ⚠️ prefix is a failure signal.
pub fn sync_hooks_exit_code(lines: &[String]) -> i32 {
    if lines.iter().any(|line| line.starts_with("⚠️")) {
        1
    } else {
        0
    }
}

fn has_flag(argv: &[String], flag: &str) -> bool {
    argv.iter().any(|a| a == flag)
}

/// Entry point for `pr-agent-server worker [flags...]`.
pub async fn run_cli(argv: &[String]) -> i32 {
    bootstrap_env();

    if has_flag(argv, "--sync-status") {
        let state = load_sync_state(None);
        println!(
            "{}",
            serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".to_string())
        );
        return 0;
    }
    if has_flag(argv, "--sync-only") {
        return sync_only(argv).await;
    }
    if has_flag(argv, "--sync-hooks") {
        if !sync_hooks_gate_enabled() {
            eprintln!(
                "pr-queue-worker: --sync-hooks is gated. Set PR_AGENT_SYNC_HOOKS=1 after \
                 reviewing src/worker/templates/ — it rewrites Dependabot config \
                 across every repo this token can see."
            );
            return 1;
        }
        return sync_hooks(argv).await;
    }
    if has_flag(argv, "--fix-vulns") {
        return fix_vulns(argv).await;
    }
    if has_flag(argv, "--scan-vulns") {
        return audit_vulns(argv).await;
    }
    if has_flag(argv, "--fix-code-scanning") {
        return fix_code_scanning(argv).await;
    }
    if has_flag(argv, "--scan-code-scanning") {
        return audit_code_scanning(argv).await;
    }
    if has_flag(argv, "--maintain")
        || has_flag(argv, "--enforce-settings")
        || has_flag(argv, "--hygiene")
        || has_flag(argv, "--triage")
    {
        return maintain(argv).await;
    }

    // THE DISK GUARD RUNS ON EVERY TICK, and it is cheap: one statfs, and the
    // reaper only wakes above the threshold.
    let tick_disk = guard_disk(
        &node_disk_deps(
            Arc::new(|args: &[String], _cwd: Option<&str>, timeout: u64| {
                crate::worker::deps::run_proc(args, None, timeout.max(600))
            }),
            Arc::new(|line| println!("{line}")),
        ),
        &DiskGuardOptions {
            base: work_base(),
            reap_at_pct: None,
            system_path: None,
        },
    );
    if tick_disk.removed > 0 {
        println!(
            "pr-queue-worker: disk {}% → {}% ({} workdir(s) reaped)",
            tick_disk.used_pct_before, tick_disk.used_pct_after, tick_disk.removed
        );
    }
    if tick_disk.refuse {
        eprintln!("pr-queue-worker: skipping this tick — disk is too full to clone");
        return 1;
    }

    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(has_flag(argv, "--dry"), report.clone()) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            return 1;
        }
    };
    let lines = run_tick(&deps).await;
    for line in lines {
        println!("{line}");
    }
    0
}

async fn sync_only(argv: &[String]) -> i32 {
    let i = argv.iter().position(|a| a == "--sync-only");
    let target = i
        .and_then(|i| argv.get(i + 1))
        .filter(|next| !next.starts_with('-'))
        .cloned();
    let dry = has_flag(argv, "--dry");

    let lock = match WorkerLock::acquire(LOCK_FILE) {
        Ok(Some(lock)) => lock,
        _ => {
            println!("another pr-queue-worker run holds the lock — try again shortly");
            return 1;
        }
    };
    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(dry, report) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            lock.release();
            return 1;
        }
    };
    let lines = run_upstream_sync(&deps, UpstreamSyncOptions { only: target, dry }).await;
    if lines.is_empty() {
        println!("(nothing to sync)");
    } else {
        println!("{}", lines.join("\n"));
    }
    lock.release();
    0
}

async fn sync_hooks(argv: &[String]) -> i32 {
    let lock_path = LOCK_FILE;
    let waited_from = Instant::now();
    let lock = match acquire_with_wait(lock_path, TIMER_LOCK_BUDGET_MS, 250).await {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            println!(
                "{}",
                lock_deferred_line("sync-hooks", lock_path, waited_from.elapsed().as_millis() as u64)
            );
            return 0;
        }
        Err(err) => {
            eprintln!("pr-queue-worker: lock error: {err}");
            return 1;
        }
    };
    let dry = has_flag(argv, "--dry");
    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(dry, report) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            lock.release();
            return 1;
        }
    };
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: deps.fetch_gh_token(),
        webhook_secret: env::var("GITHUB_WEBHOOK_SECRET").unwrap_or_default(),
        sync_security: true,
        derive_vuln_lanes: false,
        dry,
    })
    .await;
    for line in &res.lines {
        println!("{line}");
    }
    if dry {
        println!(
            "sync-hooks: DRY RUN — {} would change, {} already correct (nothing written)",
            res.ok, res.skip
        );
    } else {
        println!("sync-hooks: {} updated, {} skipped", res.ok, res.skip);
    }
    let code = sync_hooks_exit_code(&res.lines);
    if code != 0 {
        let errors = res.lines.iter().filter(|l| l.starts_with("⚠️")).count();
        eprintln!("sync-hooks: {errors} step(s) reported an error");
    }
    lock.release();
    code
}

async fn fix_vulns(argv: &[String]) -> i32 {
    if !sync_hooks_gate_enabled() {
        eprintln!(
            "pr-queue-worker: --fix-vulns is gated. Set PR_AGENT_SYNC_HOOKS=1 after \
             reviewing src/worker/templates/ — it rewrites Dependabot config \
             across every repo this token can see."
        );
        return 1;
    }
    let dry = has_flag(argv, "--dry");
    let lock_path = LOCK_FILE;
    let waited_from = Instant::now();
    let lock = match acquire_with_wait(lock_path, TIMER_LOCK_BUDGET_MS, 250).await {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            println!(
                "{}",
                lock_deferred_line("vuln-fix", lock_path, waited_from.elapsed().as_millis() as u64)
            );
            return 0;
        }
        Err(err) => {
            eprintln!("pr-queue-worker: lock error: {err}");
            return 1;
        }
    };
    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(dry, report) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            lock.release();
            return 1;
        }
    };
    let disk = guard_disk(
        &node_disk_deps(
            Arc::new(|args: &[String], _cwd: Option<&str>, timeout: u64| {
                crate::worker::deps::run_proc(args, None, timeout.max(600))
            }),
            Arc::new(|line| println!("{line}")),
        ),
        &DiskGuardOptions {
            base: work_base(),
            reap_at_pct: if dry { Some(101) } else { None },
            system_path: None,
        },
    );
    if disk.removed > 0 || !disk.pruned.is_empty() {
        println!(
            "vuln-fix: disk {}% → {}% ({} workdir(s) reaped)",
            disk.used_pct_before, disk.used_pct_after, disk.removed
        );
    }
    if disk.refuse && !dry {
        eprintln!("vuln-fix: refusing to start — disk is too full for another clone");
        lock.release();
        return 1;
    }
    let res = run_sync_hooks(SyncHooksDeps {
        api: deps.api.clone(),
        gh_token: deps.fetch_gh_token(),
        webhook_secret: env::var("GITHUB_WEBHOOK_SECRET").unwrap_or_default(),
        sync_security: true,
        derive_vuln_lanes: true,
        dry,
    })
    .await;
    let coverage = res.lanes.clone().unwrap_or_default();
    let unreachable: usize = coverage.iter().map(|c| c.unreachable).sum();
    let unfixable: usize = coverage.iter().map(|c| c.unfixable).sum();
    let total_alerts: usize = coverage.iter().map(|c| c.alerts).sum();
    let added_lanes: usize = coverage.iter().map(|c| c.added.len()).sum();

    for line in &res.lines {
        if line.starts_with("⚠️") {
            println!("{line}");
        }
    }
    for c in &coverage {
        if c.unreachable == 0 {
            continue;
        }
        println!(
            "{}{}: {} open alert(s), {} fixable and unreachable -> {} lane(s)",
            if dry { "DRY " } else { "" },
            c.repo,
            c.alerts,
            c.unreachable,
            c.added.len()
        );
        for lane in &c.added {
            println!(
                "      + {} {} ({} fixable)",
                lane.ecosystem, lane.directory, lane.fixable
            );
        }
    }
    if dry {
        println!(
            "vuln-fix: DRY RUN — {total_alerts} alert(s) across {} repo(s); {unreachable} fixable alert(s) would become reachable via {added_lanes} lane(s). Nothing written.",
            coverage.len()
        );
    } else {
        println!(
            "vuln-fix: {total_alerts} alert(s) across {} repo(s); {unreachable} fixable alert(s) made reachable via {added_lanes} lane(s).",
            coverage.len()
        );
    }
    if unfixable > 0 {
        println!(
            "vuln-fix: {unfixable} alert(s) skipped — no patched version published, so there is nothing to upgrade to. They are re-checked every run and a lane appears automatically once upstream ships a fix."
        );
    }
    if unreachable == 0 {
        println!("vuln-fix: every fixable alert already sits on a watched manifest — Dependabot owns the rest.");
    }
    if has_flag(argv, "--lanes-only") {
        println!("vuln-fix: --lanes-only — lanes synced, no PRs opened.");
        lock.release();
        return sync_hooks_exit_code(&res.lines);
    }

    let token = deps.fetch_gh_token();
    if token.is_empty() {
        eprintln!("vuln-fix: no GitHub token available — no PRs opened");
        lock.release();
        return 1;
    }
    let list = list_all_owned_repos(&deps.api, &token).await;
    if list.repos.is_empty() {
        eprintln!(
            "vuln-fix: could not list any repo (HTTP {})",
            if list.ok { 200 } else { list.status }
        );
        lock.release();
        return 1;
    }
    if !list.ok {
        println!(
            "⚠️  vuln-fix: repo listing incomplete (HTTP {}) — {} repo(s) read, the rest were NOT touched",
            list.status,
            list.repos.len()
        );
    }
    let repos: Vec<String> = list.repos.iter().map(|r| r.full_name.clone()).collect();
    let fixes = run_vuln_autofix(
        VulnAutofixDeps {
            api: deps.api.clone(),
            dry,
            report: Arc::new(|line| println!("{line}")),
        },
        &token,
        &repos,
    )
    .await;
    if dry {
        let fixable_repos = fixes.per_repo.iter().filter(|r| r.fixable > 0).count();
        println!(
            "vuln-fix: DRY RUN — {fixable_repos} repo(s) have fixable alerts; {} need a human. Nothing pushed.",
            fixes.manual
        );
    } else {
        println!(
            "vuln-fix: {} PR(s) opened, {} already fixed (stale advisory), {} blocked upstream, {} left for a human, {} failed, across {} repo(s).",
            fixes.opened,
            fixes.already_patched,
            fixes.blocked_upstream,
            fixes.manual,
            fixes.failed,
            list.repos.len()
        );
    }
    let mut still_open: Vec<_> = fixes
        .per_repo
        .iter()
        .filter(|r| r.open_alerts > 0 && !r.unreadable)
        .collect();
    still_open.sort_by_key(|r| std::cmp::Reverse(r.open_alerts));
    if !still_open.is_empty() {
        println!("vuln-fix: Dependabot pages still carrying open alerts:");
        for r in still_open {
            println!("   {}  ({} open)", dependabot_url(&r.repo), r.open_alerts);
        }
    }

    let cs_fixes = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: deps.api.clone(),
            agent: deps.agent.clone(),
            dry,
            report: Arc::new(|line| println!("{line}")),
            max_per_repo: None,
            max_total_plans: None,
            clone_url_override: None,
        },
        &token,
        &repos,
    )
    .await;
    if dry {
        let cs_fixable_repos = cs_fixes.per_repo.iter().filter(|r| r.fixable > 0).count();
        println!(
            "code-scanning-fix: DRY RUN — {cs_fixable_repos} repo(s) have fixable code-scanning alerts. Nothing pushed."
        );
    } else {
        println!(
            "code-scanning-fix: {} PR(s) opened, {} already open, {} left for a human, {} failed, across {} repo(s).",
            cs_fixes.opened,
            cs_fixes.already_open,
            cs_fixes.manual,
            cs_fixes.failed,
            list.repos.len()
        );
    }
    let mut cs_still_open: Vec<_> = cs_fixes
        .per_repo
        .iter()
        .filter(|r| r.open_alerts > 0 && !r.unreadable && !r.unavailable)
        .collect();
    cs_still_open.sort_by_key(|r| std::cmp::Reverse(r.open_alerts));
    if !cs_still_open.is_empty() {
        println!("code-scanning-fix: Code Scanning pages still carrying open alerts:");
        for r in cs_still_open {
            println!("   {}  ({} open)", code_scanning_url(&r.repo), r.open_alerts);
        }
    }

    lock.release();
    if fixes.failed > 0 || cs_fixes.failed > 0 {
        1
    } else {
        sync_hooks_exit_code(&res.lines)
    }
}

async fn fix_code_scanning(argv: &[String]) -> i32 {
    if !sync_hooks_gate_enabled() {
        eprintln!(
            "pr-queue-worker: --fix-code-scanning is gated. Set PR_AGENT_SYNC_HOOKS=1 to open autofix PRs across owned repos."
        );
        return 1;
    }
    let dry = has_flag(argv, "--dry");
    let lock_path = LOCK_FILE;
    let waited_from = Instant::now();
    let lock = match acquire_with_wait(lock_path, TIMER_LOCK_BUDGET_MS, 250).await {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            println!(
                "{}",
                lock_deferred_line("code-scanning-fix", lock_path, waited_from.elapsed().as_millis() as u64)
            );
            return 0;
        }
        Err(err) => {
            eprintln!("pr-queue-worker: lock error: {err}");
            return 1;
        }
    };
    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(dry, report) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            lock.release();
            return 1;
        }
    };
    let disk = guard_disk(
        &node_disk_deps(
            Arc::new(|args: &[String], _cwd: Option<&str>, timeout: u64| {
                crate::worker::deps::run_proc(args, None, timeout.max(600))
            }),
            Arc::new(|line| println!("{line}")),
        ),
        &DiskGuardOptions {
            base: work_base(),
            reap_at_pct: if dry { Some(101) } else { None },
            system_path: None,
        },
    );
    if disk.refuse && !dry {
        eprintln!("code-scanning-fix: refusing to start — disk is too full for another clone");
        lock.release();
        return 1;
    }
    let token = deps.fetch_gh_token();
    if token.is_empty() {
        eprintln!("code-scanning-fix: no GitHub token available — no PRs opened");
        lock.release();
        return 1;
    }
    let list = list_all_owned_repos(&deps.api, &token).await;
    if list.repos.is_empty() {
        eprintln!(
            "code-scanning-fix: could not list any repo (HTTP {})",
            if list.ok { 200 } else { list.status }
        );
        lock.release();
        return 1;
    }
    let repos: Vec<String> = list.repos.iter().map(|r| r.full_name.clone()).collect();
    let fixes = run_code_scanning_autofix(
        CodeScanningAutofixDeps {
            api: deps.api.clone(),
            agent: deps.agent.clone(),
            dry,
            report: Arc::new(|line| println!("{line}")),
            max_per_repo: None,
            max_total_plans: None,
            clone_url_override: None,
        },
        &token,
        &repos,
    )
    .await;
    if dry {
        let fixable_repos = fixes.per_repo.iter().filter(|r| r.fixable > 0).count();
        println!(
            "code-scanning-fix: DRY RUN — {fixable_repos} repo(s) have fixable code-scanning alerts. Nothing pushed."
        );
    } else {
        println!(
            "code-scanning-fix: {} PR(s) opened, {} already open, {} left for a human, {} failed, across {} repo(s).",
            fixes.opened,
            fixes.already_open,
            fixes.manual,
            fixes.failed,
            list.repos.len()
        );
    }
    let mut still_open: Vec<_> = fixes
        .per_repo
        .iter()
        .filter(|r| r.open_alerts > 0 && !r.unreadable && !r.unavailable)
        .collect();
    still_open.sort_by_key(|r| std::cmp::Reverse(r.open_alerts));
    if !still_open.is_empty() {
        println!("code-scanning-fix: Code Scanning pages still carrying open alerts:");
        for r in still_open {
            println!("   {}  ({} open)", code_scanning_url(&r.repo), r.open_alerts);
        }
    }
    lock.release();
    if fixes.failed > 0 { 1 } else { 0 }
}

async fn audit_code_scanning(argv: &[String]) -> i32 {
    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(has_flag(argv, "--dry"), report) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            return 1;
        }
    };
    let token = deps.fetch_gh_token();
    if token.is_empty() {
        eprintln!("code-scanning-scan: no GitHub token available");
        return 1;
    }
    let listed = list_all_owned_repos(&deps.api, &token).await;
    if listed.repos.is_empty() {
        eprintln!(
            "code-scanning-scan: failed to list repos (HTTP {})",
            if listed.ok { 200 } else { listed.status }
        );
        return 1;
    }
    let repos: Vec<String> = listed.repos.iter().map(|r| r.full_name.clone()).collect();
    println!(
        "🔍 Scanning GitHub Code Scanning alerts across {} repositories...",
        repos.len()
    );
    let mut total_alerts = 0usize;
    let mut unreadable = 0usize;
    for repo in &repos {
        let res = fetch_open_code_scanning_alerts_result(&deps.api, repo, &token).await;
        if res.unavailable {
            continue;
        }
        if !res.ok {
            unreadable += 1;
            println!(
                "   ⚠️  {repo}: code-scanning alerts unreadable (HTTP {}) — NOT counted as clean",
                res.status
            );
            continue;
        }
        if !res.alerts.is_empty() {
            total_alerts += res.alerts.len();
            println!("   📄 {}  ({} open)", code_scanning_url(repo), res.alerts.len());
            for alert in &res.alerts {
                let loc = &alert.most_recent_instance.location;
                let sev = crate::worker::ops::code_scanning_autofix::effective_severity(&alert.rule);
                println!(
                    "      #{} [{sev}] {} @ {}:{}",
                    alert.number, alert.rule.id, loc.path, loc.start_line
                );
            }
        }
    }
    if total_alerts == 0 && unreadable == 0 {
        println!("✅ No open GitHub Code Scanning alerts found across any repository!");
    } else if total_alerts > 0 {
        println!("⚠️ Total {total_alerts} open GitHub Code Scanning alert(s) found.");
    }
    if unreadable == repos.len() && !repos.is_empty() {
        1
    } else {
        0
    }
}

async fn audit_vulns(argv: &[String]) -> i32 {
    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(has_flag(argv, "--dry"), report) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            return 1;
        }
    };
    let token = deps.fetch_gh_token();
    if token.is_empty() {
        eprintln!("vuln-scan: no GitHub token available");
        return 1;
    }
    let listed = list_all_owned_repos(&deps.api, &token).await;
    if listed.repos.is_empty() {
        eprintln!(
            "vuln-scan: failed to list repos (HTTP {})",
            if listed.ok { 200 } else { listed.status }
        );
        return 1;
    }
    if !listed.ok {
        println!(
            "⚠️  vuln-scan: repo listing incomplete (HTTP {}) — auditing {} repo(s) only",
            listed.status,
            listed.repos.len()
        );
    }
    let repos: Vec<String> = listed.repos.iter().map(|r| r.full_name.clone()).collect();
    println!(
        "🔍 Scanning Dependabot security alerts across {} repositories...",
        repos.len()
    );
    let results = scan_vulns(&deps.api, &repos, &token).await;
    let template = dependabot_template_body();
    let mut total_vulns = 0usize;
    let mut unreachable = 0usize;
    let mut unfixable = 0usize;
    let mut unreadable = 0usize;
    let mut unreadable_by_status: BTreeMap<u16, usize> = BTreeMap::new();
    for result in &results {
        if !result.ok {
            unreadable += 1;
            *unreadable_by_status.entry(result.status).or_insert(0) += 1;
            println!(
                "   ⚠️  {}: alerts unreadable (HTTP {}) — NOT counted as clean",
                result.repo, result.status
            );
            continue;
        }
        if !result.alerts.is_empty() {
            total_vulns += result.alerts.len();
            unfixable += result.alerts.iter().filter(|a| !has_patch(a)).count();
            println!("   📄 {}  ({} open)", dependabot_url(&result.repo), result.alerts.len());
            for line in summarize_vulns(&result.repo, &result.alerts) {
                println!("{line}");
            }
            let lanes = repo_lanes(&deps.api, &result.repo, &token, &template).await;
            let missing = missing_lanes(&derivable_lanes(&result.alerts), &lanes);
            let dead: usize = missing.iter().map(|l| l.fixable).sum();
            if dead > 0 {
                unreachable += dead;
                let names = missing
                    .iter()
                    .map(|l| format!("{} {}", l.ecosystem, l.directory))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!(
                    "   ⚠️  {dead} of {} unreachable — no lane covers: {names}",
                    result.alerts.len()
                );
            }
        }
    }
    if total_vulns == 0 && unreadable == 0 {
        println!("✅ No open Dependabot vulnerabilities found across any repository!");
    } else if total_vulns == 0 {
        let noun = if results.len() == 1 {
            "repository"
        } else {
            "repositories"
        };
        println!(
            "❌ Could not read alerts for {unreadable}/{} {noun} — the audit is INCOMPLETE, not clean.",
            results.len()
        );
    } else {
        println!("⚠️ Total {total_vulns} open Dependabot vulnerabilities found.");
        let actionable = total_vulns - unfixable;
        println!(
            "   {actionable} have a published fix; {unfixable} have none — no patched version exists, so nothing can be upgraded and they are skipped."
        );
        if unreachable > 0 {
            println!(
                "⚠️ {unreachable} fixable alert(s) sit on manifests no Dependabot lane names — Dependabot cannot open a PR for those. Run --fix-vulns to add the lanes."
            );
        } else {
            println!("✅ Every fixable alert sits on a watched manifest — Dependabot owns the rest.");
        }
    }
    if unreadable > 0 {
        let detail = unreadable_by_status
            .iter()
            .map(|(status, count)| format!("HTTP {status} x{count}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "⚠️ {unreadable}/{} repositor(ies) could not be read ({detail}).",
            results.len()
        );
        println!(
            "   A 403 here means the GitHub App lacks the `dependabot_alerts: read` permission — the audit cannot see advisories it is not granted, and will under-report until that is fixed."
        );
    }
    if unreadable == results.len() && !results.is_empty() {
        1
    } else {
        0
    }
}

async fn maintain(argv: &[String]) -> i32 {
    let dry = has_flag(argv, "--dry");
    let only = |flag: &str| has_flag(argv, "--maintain") || has_flag(argv, flag);
    let lock_path = LOCK_FILE;
    let waited_from = Instant::now();
    let lock = match acquire_with_wait(lock_path, TIMER_LOCK_BUDGET_MS, 250).await {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            println!(
                "{}",
                lock_deferred_line("maintenance", lock_path, waited_from.elapsed().as_millis() as u64)
            );
            return 0;
        }
        Err(err) => {
            eprintln!("pr-queue-worker: lock error: {err}");
            return 1;
        }
    };
    let report = Arc::new(Report::new());
    let deps = match WorkerDeps::from_env(dry, report) {
        Ok(deps) => deps,
        Err(message) => {
            eprintln!("pr-queue-worker: {message}");
            lock.release();
            return 1;
        }
    };
    let mut failures = 0usize;
    let say = |line: String| println!("{line}");

    let disk = guard_disk(
        &node_disk_deps(
            Arc::new(|args: &[String], _cwd: Option<&str>, timeout: u64| {
                crate::worker::deps::run_proc(args, None, timeout.max(600))
            }),
            Arc::new(|line| println!("{line}")),
        ),
        &DiskGuardOptions {
            base: work_base(),
            reap_at_pct: if dry { Some(101) } else { None },
            system_path: None,
        },
    );
    say(format!(
        "maintenance: disk {}% → {}% ({} workdir(s) removed{})",
        disk.used_pct_before,
        disk.used_pct_after,
        disk.removed,
        if disk.pruned.is_empty() {
            String::new()
        } else {
            format!(", pruned {}", disk.pruned.join(", "))
        }
    ));
    if disk.refuse && !dry {
        eprintln!("maintenance: refusing to run — disk is too full for new work");
        lock.release();
        return 1;
    }

    let token = deps.fetch_gh_token();
    let listed = list_all_owned_repos(&deps.api, &token).await;
    if !listed.ok && listed.repos.is_empty() {
        eprintln!(
            "maintenance: repo listing failed (HTTP {}) — nothing done",
            listed.status
        );
        lock.release();
        return 1;
    }
    if !listed.ok {
        say(format!(
            "⚠️  maintenance: repo listing incomplete (HTTP {}) — {} repo(s) only",
            listed.status,
            listed.repos.len()
        ));
    }
    let repos: Vec<String> = listed.repos.iter().map(|r| r.full_name.clone()).collect();
    say(format!("maintenance: {} repo(s)", repos.len()));

    if only("--enforce-settings") {
        let enforced = enforce_repo_settings(&deps.api, &repos, &token, dry, &|line| println!("{line}")).await;
        let mut line = if enforced.converged {
            "settings: every repo in the desired state".to_string()
        } else {
            format!("settings: {} repo(s) could not be converged", enforced.blocked.len())
        };
        if !enforced.unavailable.is_empty() {
            line.push_str(&format!(
                ", {} repo(s) do not offer secret scanning",
                enforced.unavailable.len()
            ));
        }
        say(line);
        for line in &enforced.blocked {
            say(format!("⚠️  settings: {line}"));
        }
        if !enforced.converged && !dry {
            failures += 1;
        }
    }

    if only("--hygiene") {
        let hygiene = run_hygiene(&deps.api, &token, &repos, dry, &|line| println!("{line}")).await;
        for line in &hygiene.lines {
            say(line.clone());
        }
        say(format!(
            "hygiene: {} PR(s) closed, {} branch(es) deleted",
            hygiene.closed, hygiene.deleted
        ));
    }

    if only("--triage") {
        let triage = run_triage(&deps.api, &token, &repos, dry, &|line| println!("{line}")).await;
        for line in &triage.lines {
            say(line.clone());
        }
        say(format!(
            "triage: {} run(s) re-run, {} PR(s) commented",
            triage.rerun, triage.commented
        ));
    }

    lock.release();
    if failures > 0 { 1 } else { 0 }
}

#[allow(dead_code)]
fn _keep_release_held_live(lock: Option<WorkerLock>) {
    set_release_held(lock);
}
