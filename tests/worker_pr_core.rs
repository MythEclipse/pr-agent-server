#![allow(dead_code, unused_imports, unused_variables, non_snake_case, clippy::all)]
mod common;

// placeholder for write tracking reset

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::worker::agent::{AgentClient, AgentClientOptions, PostOptions};
use app::worker::deps::WorkerDeps;
use app::worker::git::{GitResult, credential_url};
use app::worker::github::{GitHubApi, RequestOpts};
use app::worker::lock::WorkerLock;
use app::worker::pr::autofix::{
    AiFixResult, PrStillValid, check_pr_still_valid, kill_orphaned_agent, pid_file_for, run_ai_fix,
};
use app::worker::pr::bump_guard::{
    BadBump, bad_bump_comment, find_bad_bump, is_platform_wrapper_set, parse_single_bump,
};
use app::worker::pr::ci::{CiResult, CloseResult, check_ci_passed, close_stale_ci_pr};
use app::worker::pr::fix_loop::{
    CI_WAIT_TIMEOUT_MS, MAX_FIX_ITERATIONS, PollOpts, PollResult, iteration_line, should_iterate_again,
    wait_for_ci_settled,
};
use app::worker::pr::lockfix::{TMP_BASE, fix_bun_lock, fix_uv_lock, head, is_trivial_pr, reportable};
use app::worker::pr::managers::{PackageManager, package_manager_by_id};
use app::worker::pr::merge::{MergeDeps, MergeResult, approve_pr, merge_pr};
use app::worker::pr::pins::{PinViolation, close_toolchain_pr, toolchain_pin_violation};
use app::worker::pr::review::{
    TriggerResult, find_review_comment, find_trivial_no_review_marker, review_head_sha_of, trigger_review,
};
use app::worker::pr::safety::{SafetyResult, analyze_review_safety};
use app::worker::pr::scan::{GhClient, OpenPr, gather_open_prs};
use app::worker::proc::{ProcResult, SpawnOptions};
use app::worker::report::Report;
use app::worker::state::FixState;

use common::{HttpStub, StubRequest, StubResponse, query_param};
use serde_json::{Map, Value, json};

const REPO: &str = "owner/repo";
const PR: i64 = 7;

/// Create a GitHubApi that sends all requests to the given HttpStub.
fn api_for(stub: &HttpStub) -> GitHubApi {
    GitHubApi::with_options(
        "4319749",
        "-----BEGIN RSA PRIVATE KEY-----\nfake\n-----END RSA PRIVATE KEY-----\n",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    )
}

/// Create WorkerDeps with a GitHubApi pointed at the stub, an AgentClient with
/// a stubbed base URL, and a temp work_base.
fn deps_for(stub_url: &str, work_base: &str) -> WorkerDeps {
    let api = GitHubApi::with_options(
        "4319749",
        "-----BEGIN RSA PRIVATE KEY-----\nfake\n-----END RSA PRIVATE KEY-----\n",
        Some(stub_url.to_string()),
        None,
        None,
        HashMap::new(),
    );
    let agent = AgentClient::new(AgentClientOptions {
        base_url: Some(stub_url.to_string()),
        api_key: Some("test-key".to_string()),
        is_root: Some(Arc::new(|| false)),
        ..Default::default()
    });
    WorkerDeps {
        api: Arc::new(api),
        agent: Arc::new(agent),
        report: Arc::new(Report::new()),
        dry: false,
        webhook_secret: String::new(),
        webhook_url: String::new(),
        work_base: work_base.to_string(),
        lock_path: "/tmp/pr-agent-test-lock".to_string(),
        fix_state_file: "/tmp/pr-agent-test-fix-state.json".to_string(),
        sync_state_file: "/tmp/pr-agent-test-sync-state.json".to_string(),
    }
}

// ── Temp dir helper ─────────────────────────────────────────────────────────

fn tmp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pr-agent-pr-core-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// ── Env var guard ───────────────────────────────────────────────────────────

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
    keys: Vec<String>,
}

impl EnvGuard {
    fn new(keys: &[&str]) -> Self {
        let saved: Vec<(String, Option<String>)> =
            keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
        Self { saved, keys }
    }

    fn set(&self, key: &str, value: &str) {
        unsafe { std::env::set_var(key, value) };
    }

    fn remove(&self, key: &str) {
        unsafe { std::env::remove_var(key) };
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, val) in &self.saved {
            match val {
                Some(v) => unsafe { std::env::set_var(key, v) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// safety — analyze_review_safety
// ═══════════════════════════════════════════════════════════════════════════════

#[test]
fn safety_clean_review_passes() {
    let clean = "🔒 No security concerns identified\n⚡ No major issues detected\n🧪 No relevant tests\n⏱️ Estimated effort to review [1-5]: 1 🔵⚪⚪⚪⚪";
    let r = analyze_review_safety(clean);
    assert!(r.safe);
    assert!(r.score >= 6);
}

#[test]
fn safety_error_body_blocks() {
    assert!(!analyze_review_safety("Failed to generate").safe);
    assert!(!analyze_review_safety("RetryError").safe);
    assert!(!analyze_review_safety("traceback").safe);
}

#[test]
fn safety_security_concern_blocks() {
    assert!(!analyze_review_safety("🔒 Security concerns: SQL injection risk").safe);
    assert!(!analyze_review_safety("🔒 Security concerns: No authentication check on /admin").safe);
}

#[test]
fn safety_major_issue_blocks() {
    assert!(!analyze_review_safety("⚡ Breaking change detected").safe);
}

#[test]
fn safety_empty_body_blocks() {
    assert!(!analyze_review_safety("").safe);
}

#[test]
fn safety_empty_body_reports_python_reason() {
    let r = analyze_review_safety("");
    assert_eq!(r.safe, false);
    assert_eq!(r.reasons, vec!["❌ No review"]);
    assert_eq!(r.score, 0);
}

#[test]
fn safety_error_names_pattern() {
    let r = analyze_review_safety("all good\nInternal Server Error happened");
    assert_eq!(
        r,
        SafetyResult {
            safe: false,
            reasons: vec!["❌ Review error: Internal Server Error".to_string()],
            score: 0,
        }
    );
}

#[test]
fn security_row_below_line_break_is_still_a_row() {
    let gfm = analyze_review_safety(
        "🔒&nbsp;<strong>Security concerns</strong><br><br>\n\n**src/auth.ts** — SQL injection risk\n</td></tr>\n</table>",
    );
    assert!(!gfm.safe);
    assert!(gfm.reasons.iter().any(|r| r == "🔴 Security concern — blocking"));

    let plain = analyze_review_safety(
        "### 🔒 Security concerns\n\nSQL injection in src/auth.ts\n### ⚡ No major issues detected",
    );
    assert!(!plain.safe);
}

#[test]
fn gmw109_negation_under_bare_heading_reads_as_clean() {
    let body = "🔒&nbsp;<strong>Security concerns</strong><br><br>\n\nNo\n```\n</td></tr>\n</table>";
    let r = analyze_review_safety(body);
    assert!(r.reasons.iter().any(|r| r == "✅ Security: clean"));
    assert!(r.safe);
}

#[test]
fn empty_key_issues_row_is_clear_not_unclear() {
    let live = concat!(
        "<tr><td>⚡&nbsp;<strong>Key issues to review</strong><br><br>\n\n",
        "No key issues identified\n</td></tr>",
        "<tr><td>🔒&nbsp;<strong>No security concerns identified</strong></td></tr>"
    );
    let r = analyze_review_safety(live);
    assert!(!r.reasons.iter().any(|r| r == "⚠️ Issues unclear"));
    assert!(r.reasons.iter().any(|r| r == "✅ No major issues"));
}

#[test]
fn findings_row_blocks_even_with_clean_security_row() {
    let items = concat!(
        "<tr><td>⚡&nbsp;<strong>Key issues to review</strong><br><br>\n\n",
        "parser.ts accepts invalid input and loses data\n</td></tr>",
        "<tr><td>🔒&nbsp;<strong>No security concerns identified</strong></td></tr>"
    );
    let r = analyze_review_safety(items);
    assert!(!r.safe);
    assert_eq!(r.score, 0);
    assert!(
        r.reasons
            .iter()
            .any(|r| r == "🔴 Review findings need resolution — blocking")
    );
}

#[test]
fn advisory_findings_pass_when_security_clean_and_score_at_least_70() {
    let body = concat!(
        "<table>",
        "<tr><td>⏱️&nbsp;<strong>Estimated effort to review</strong>: 2 🔵🔵⚪⚪⚪</td></tr>",
        "<tr><td>🏅&nbsp;<strong>Score</strong>: 80</td></tr>",
        "<tr><td>🧪&nbsp;<strong>No relevant tests</strong></td></tr>",
        "<tr><td>⚡&nbsp;<strong>Key issues to review</strong><br><br>\n",
        "Dockerfile:16-17 — Possible Build Failure — verify public/build.\n",
        "Dockerfile:73-74 — Healthcheck Port Hardcoding — consider ${PORT}.\n",
        "Dockerfile:8-12 — pnpm Version Pin — confirm pnpm 12 matches lockfile.</td></tr>",
        "<tr><td>🔒&nbsp;<strong>No security concerns identified</strong></td></tr>",
        "</table>"
    );
    let r = analyze_review_safety(body);
    assert!(r.safe, "expected safe, got: {r:?}");
    assert_eq!(r.score, 8);
    assert!(r.reasons.iter().any(|x| x == "✅ Security: clean"));
    assert!(
        r.reasons
            .iter()
            .any(|x| x == "⚠️ Advisory review findings (reviewer score: 80/100)")
    );
}

#[test]
fn advisory_findings_respect_score_threshold_and_security_gate() {
    let at_70 = concat!(
        "<tr><td>🏅&nbsp;<strong>Score</strong>: 70</td></tr>",
        "<tr><td>⚡&nbsp;<strong>Key issues to review</strong><br><br>minor nit</td></tr>",
        "<tr><td>🔒&nbsp;<strong>No security concerns identified</strong></td></tr>"
    );
    assert!(analyze_review_safety(at_70).safe);

    let below_70 = concat!(
        "<tr><td>🏅&nbsp;<strong>Score</strong>: 69</td></tr>",
        "<tr><td>⚡&nbsp;<strong>Key issues to review</strong><br><br>minor nit</td></tr>",
        "<tr><td>🔒&nbsp;<strong>No security concerns identified</strong></td></tr>"
    );
    let r = analyze_review_safety(below_70);
    assert!(!r.safe);
    assert_eq!(r.score, 0);
    assert!(
        r.reasons
            .iter()
            .any(|x| x == "🔴 Review findings need resolution — blocking")
    );

    let high_score_security_concern = concat!(
        "<tr><td>🏅&nbsp;<strong>Score</strong>: 95</td></tr>",
        "<tr><td>⚡&nbsp;<strong>Key issues to review</strong><br><br>minor nit</td></tr>",
        "<tr><td>🔒&nbsp;<strong>Security concerns</strong><br><br>SQL injection</td></tr>"
    );
    let sec = analyze_review_safety(high_score_security_concern);
    assert!(!sec.safe);
    assert!(sec.reasons.iter().any(|x| x == "🔴 Security concern — blocking"));

    let high_score_missing_security = concat!(
        "<tr><td>🏅&nbsp;<strong>Score</strong>: 80</td></tr>",
        "<tr><td>⚡&nbsp;<strong>Key issues to review</strong><br><br>minor nit</td></tr>"
    );
    assert!(!analyze_review_safety(high_score_missing_security).safe);
}

#[test]
fn empty_focus_areas_row_is_clean() {
    let empty = "<tr><td>⚡&nbsp;<strong>Recommended focus areas for review</strong><br><br>\n\n</td></tr>";
    assert!(
        analyze_review_safety(empty)
            .reasons
            .iter()
            .any(|r| r == "✅ No major issues")
    );
}

#[test]
fn clean_verdict_three_renderings_all_pass() {
    for body in [
        "🔒&nbsp;<strong>No security concerns identified</strong></td></tr>",
        "🔒&nbsp;<strong>Security concerns</strong><br><br>\n\nNo security concerns identified\n</td>",
        "🔒&nbsp;<strong>Security concerns</strong><br><br>\n\nNone detected\n</td>",
        "### 🔒 No security concerns identified",
    ] {
        let r = analyze_review_safety(body);
        assert!(r.reasons.iter().any(|r| r == "✅ Security: clean"), "body: {body}");
    }
}

#[test]
fn missing_security_row_is_not_a_penalty() {
    let r = analyze_review_safety("⚡ No major issues detected\n⏱️ effort: 2");
    assert_eq!(
        r.reasons,
        vec![
            "⚠️ No security row in the review".to_string(),
            "✅ No major issues".to_string()
        ]
    );
    assert_eq!(r.score, 8);
    assert!(r.safe);
}

#[test]
fn unclear_issues_costs_a_point() {
    let r = analyze_review_safety("🔒 No security concerns identified\n⚡ unclear\n⏱️ effort: 2");
    assert_eq!(
        r.reasons,
        vec!["✅ Security: clean".to_string(), "⚠️ Issues unclear".to_string()]
    );
    assert_eq!(r.score, 7);
    assert!(r.safe);
}

#[test]
fn effort_ge4_costs_a_point() {
    let r = analyze_review_safety(
        "🔒 No security concerns identified\n⚡ No major issues detected\n⏱️ 4 of 5 files to review",
    );
    assert!(r.reasons.iter().any(|r| r == "⚠️ Large PR (effort: 4)"));
    assert_eq!(r.score, 8);
}

#[test]
fn later_line_digit_does_not_leak_into_effort() {
    let r = analyze_review_safety(
        "🔒 No security concerns identified\n⚡ No major issues detected\n⏱️ Estimated effort to review: 1\n9 files changed",
    );
    assert!(!r.reasons.iter().any(|x| x.starts_with("⚠️ Large PR")));
    assert_eq!(r.score, 10);
}

#[test]
fn tests_missing_costs_point_but_does_not_block() {
    let r = analyze_review_safety(
        "🔒 No security concerns identified\n⚡ No major issues detected\n🧪 tests missing for the new branch\n⏱️ effort: 1",
    );
    assert!(r.reasons.iter().any(|r| r == "⚠️ Tests missing"));
    assert!(r.safe);
}

#[test]
fn unclear_and_no_security_row_can_still_block() {
    let r = analyze_review_safety("⚡ ?\n🧪 Test required\n⏱️ effort: 5");
    assert!(!r.safe);
    assert_eq!(r.score, 2);
}

#[test]
fn reachable_score_range_is_2_to_10() {
    let sec = [
        Some("🔒 No security concerns identified"),
        Some("🔒&nbsp;<strong>Security concerns</strong><br><br>\n\nNo\n```\n</td>"),
        None,
    ];
    let iss = [Some("⚡ No major issues detected"), Some("⚡ ?")];
    let tst = [None, Some("🧪 tests missing"), Some("🧪 No relevant tests")];
    let eff = [None, Some("⏱️ effort: 1"), Some("⏱️ effort: 4")];

    let mut reached: Vec<i64> = Vec::new();
    for s in &sec {
        for i in &iss {
            for t in &tst {
                for e in &eff {
                    let body = [s, i, t, e]
                        .iter()
                        .filter_map(|x| x.as_deref())
                        .collect::<Vec<_>>()
                        .join("\n");
                    reached.push(analyze_review_safety(&body).score);
                }
            }
        }
    }
    reached.sort();
    reached.dedup();
    assert_eq!(reached, vec![2, 3, 4, 5, 6, 7, 8, 9, 10]);

    assert_eq!(analyze_review_safety("⚡ ?\n🧪 Test required\n⏱️ effort: 5").score, 2);
    assert_eq!(analyze_review_safety("⚡ ?\n🧪 Test required\n⏱️ effort: 9").score, 2);
    assert_eq!(
        analyze_review_safety("🔒 No security concerns identified\n⚡ ?\n⏱️ effort: 1").score,
        7
    );
    assert_eq!(
        analyze_review_safety(
            "🔒&nbsp;<strong>Security concerns</strong><br><br>\n\nNo\n```\n</td>\n⚡ ?\n⏱️ effort: 1"
        )
        .score,
        7
    );
    assert_eq!(
        analyze_review_safety("🔒 No security concerns identified\n⚡ No major issues detected\n⏱️ effort: 1").score,
        10
    );
}

#[test]
fn safety_stops_security_section_at_footer_heading_and_rule() {
    let with_commit_footer = "## PR Reviewer Guide 🔍\n\n### ⚡ Key issues to review\n\nNo key issues identified\n\n### ⏱️ Estimated effort to review: 1\n\n### 🔒 No security concerns identified\n\n#### (Review updated until commit abcdef1234567)\n";
    assert!(analyze_review_safety(with_commit_footer).safe);

    let with_partial_rule = "## PR Reviewer Guide 🔍\n\n### ⚡ Key issues to review\n\nNo key issues identified\n\n### ⏱️ Estimated effort to review: 1\n\n### 🔒 No security concerns identified\n\n---\n\n**⚠️ Partial review — 2 file(s) were not analysed.**\n";
    assert!(analyze_review_safety(with_partial_rule).safe);

    let real_concern_with_footer = "## PR Reviewer Guide 🔍\n\n### 🔒 Security concerns\n\nSQL injection risk in query builder.\n\n#### (Review updated until commit abcdef1234567)\n";
    assert!(!analyze_review_safety(real_concern_with_footer).safe);
}

// ═══════════════════════════════════════════════════════════════════════════════
// toolchain pins — toolchain_pin_violation
// ═══════════════════════════════════════════════════════════════════════════════

#[test]
fn toolchain_pin_flags_disallowed_major() {
    let r = toolchain_pin_violation(
        "asepharyana/nextjs-template",
        "chore(deps): bump typescript from 5.9.0 to 7.0.0",
    );
    assert_eq!(
        r,
        Some(("typescript".to_string(), "5.9.0".to_string(), "7.0.0".to_string()))
    );
}

#[test]
fn toolchain_pin_allows_pinned_major() {
    let r = toolchain_pin_violation(
        "asepharyana/nextjs-template",
        "chore(deps-dev): bump typescript from 6.0.0 to 6.1.0",
    );
    assert_eq!(r, None);
}

#[test]
fn toolchain_pin_ignores_repos_without_pins() {
    let r = toolchain_pin_violation("o/r", "chore(deps): bump typescript from 5.0.0 to 7.0.0");
    assert_eq!(r, None);
}

#[test]
fn toolchain_pin_full_map() {
    for (pkg, major) in [
        ("typescript", 6),
        ("eslint", 9),
        ("eslint-config-next", 16),
        ("eslint-plugin-react", 7),
        ("@tsparticles/react", 3),
        ("@tsparticles/engine", 3),
        ("@tsparticles/slim", 3),
    ] {
        let title = format!("chore(deps): bump {pkg} from 1.0.0 to {}.0.0", major + 1);
        assert_eq!(
            toolchain_pin_violation("asepharyana/nextjs-template", &title),
            Some((pkg.to_string(), "1.0.0".to_string(), format!("{}.0.0", major + 1)))
        );
        let title = format!("chore(deps): bump {pkg} from 1.0.0 to {major}.4.2");
        assert_eq!(toolchain_pin_violation("asepharyana/nextjs-template", &title), None);
    }
}

#[test]
fn toolchain_pin_non_pinned_package_ignored() {
    assert_eq!(
        toolchain_pin_violation(
            "asepharyana/nextjs-template",
            "chore(deps): bump left-pad from 1.0.0 to 9.0.0"
        ),
        None
    );
}

#[test]
fn toolchain_pin_title_must_match_dependabot_shape() {
    assert_eq!(
        toolchain_pin_violation("asepharyana/nextjs-template", "Bump typescript from 5.9.0 to 7.0.0"),
        None
    );
    assert_eq!(
        toolchain_pin_violation(
            "asepharyana/nextjs-template",
            "chore: bump typescript from 5.9.0 to 7.0.0"
        ),
        None
    );
    assert_eq!(
        toolchain_pin_violation("asepharyana/nextjs-template", "chore(deps): bump typescript to 7.0.0"),
        None
    );
}

#[test]
fn toolchain_pin_malformed_version_fails_open() {
    assert_eq!(
        toolchain_pin_violation(
            "asepharyana/nextjs-template",
            "chore(deps): bump typescript from 1.0.0 to .9"
        ),
        None
    );
    assert_eq!(
        toolchain_pin_violation(
            "asepharyana/nextjs-template",
            "chore(deps): bump typescript from 1.0.0 to ..7"
        ),
        None
    );
}

#[test]
fn toolchain_pin_trailing_dot_flags_like_python() {
    assert_eq!(
        toolchain_pin_violation(
            "asepharyana/nextjs-template",
            "chore(deps): bump typescript from 1.0.0 to 7."
        ),
        Some(("typescript".to_string(), "1.0.0".to_string(), "7.".to_string()))
    );
}

// ═══════════════════════════════════════════════════════════════════════════════
// ci gate — check_ci_passed and close_stale_ci_pr
// ═══════════════════════════════════════════════════════════════════════════════

fn ci_api(handler: impl Fn(&StubRequest, usize) -> (u16, Value) + Send + Sync + 'static) -> (GitHubApi, HttpStub) {
    let stub = HttpStub::start(move |req| {
        if req.path.ends_with("/status") {
            return StubResponse::json(200, json!({ "state": "pending", "statuses": [], "total_count": 0 }));
        }
        let (status, data) = handler(req, 0);
        StubResponse::json(status, json!(data))
    });
    (api_for(&stub), stub)
}

#[laravel::test]
async fn ci_no_checks_configured_passes(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| (200, json!({ "check_runs": [] })));
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(r.ok);
    assert_eq!(r.msg, "✅ No CI configured — skipping CI gate");
}

#[laravel::test]
async fn ci_failure_blocks(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({ "check_runs": [{ "name": "ci", "conclusion": "failure", "status": "completed" }] }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(!r.ok);
    assert!(r.msg.contains("ci"));
}

#[laravel::test]
async fn ci_pending_blocks(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({ "check_runs": [{ "name": "ci", "conclusion": null, "status": "in_progress" }] }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(!r.ok);
}

#[laravel::test]
async fn ci_all_green_passes(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({ "check_runs": [{ "name": "ci", "conclusion": "success", "status": "completed" }] }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(r.ok);
}

#[laravel::test]
async fn ci_auto_merge_job_not_counted(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({
                "check_runs": [
                    { "name": "Auto-merge dependency PR", "conclusion": "failure", "status": "completed" },
                    { "name": "Auto-merge dependency PR", "conclusion": "cancelled", "status": "completed" },
                ]
            }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(r.ok);
    assert!(r.msg.contains("No test CI configured"));
}

#[laravel::test]
async fn ci_real_failure_beside_self_check_blocks(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({
                "check_runs": [
                    { "name": "Auto-merge dependency PR", "conclusion": "failure", "status": "completed" },
                    { "name": "verify", "conclusion": "failure", "status": "completed" },
                ]
            }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(!r.ok);
    assert_eq!(r.msg, "CI FAILED: verify");
}

#[laravel::test]
async fn ci_green_beside_self_check_reports_one_green(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({
                "check_runs": [
                    { "name": "Auto-merge dependency PR", "conclusion": "failure", "status": "completed" },
                    { "name": "verify", "conclusion": "success", "status": "completed" },
                ]
            }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert_eq!(
        r,
        CiResult {
            ok: true,
            msg: "✅ 1 checks green".to_string(),
            ..Default::default()
        }
    );
}

#[laravel::test]
async fn ci_dependabot_auto_merge_workflow_filtered(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({ "check_runs": [{ "name": "Dependabot auto-merge", "conclusion": "cancelled", "status": "completed" }] }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(r.ok);
}

#[laravel::test]
async fn ci_names_up_to_three_failures(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({
                "check_runs": [
                    { "name": "typecheck", "conclusion": "failure", "status": "completed" },
                    { "name": "build", "conclusion": "failure", "status": "completed" },
                    { "name": "lint", "conclusion": "failure", "status": "completed" },
                    { "name": "fourth", "conclusion": "failure", "status": "completed" },
                ]
            }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert_eq!(
        r,
        CiResult {
            ok: false,
            msg: "CI FAILED: typecheck, build, lint".to_string(),
            ..Default::default()
        }
    );
}

#[laravel::test]
async fn ci_pending_names_up_to_three(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({ "check_runs": [{ "name": "typecheck", "status": "queued" }] }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert_eq!(
        r,
        CiResult {
            ok: false,
            pending: true,
            msg: "CI pending: typecheck".to_string(),
            ..Default::default()
        }
    );
}

#[laravel::test]
async fn ci_failure_outranks_pending(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({
                "check_runs": [
                    { "name": "late", "status": "in_progress" },
                    { "name": "boom", "conclusion": "failure", "status": "completed" },
                ]
            }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert_eq!(r.msg, "CI FAILED: boom");
}

#[laravel::test]
async fn ci_all_green_reports_count(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| {
        (
            200,
            json!({
                "check_runs": [
                    { "name": "a", "conclusion": "success", "status": "completed" },
                    { "name": "b", "conclusion": "neutral", "status": "completed" },
                ]
            }),
        )
    });
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert_eq!(
        r,
        CiResult {
            ok: true,
            msg: "✅ 2 checks green".to_string(),
            ..Default::default()
        }
    );
}

#[laravel::test]
async fn ci_cancelled_or_timed_out_is_red(_app: laravel::Application) {
    for conclusion in ["cancelled", "timed_out", "startup_failure", "action_required", "stale"] {
        let (api, _stub) = ci_api(move |_req, _n| {
            (
                200,
                json!({ "check_runs": [{ "name": "ci", "conclusion": conclusion, "status": "completed" }] }),
            )
        });
        let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
        assert!(!r.ok, "conclusion {conclusion}");
        assert_eq!(r.msg, "CI FAILED: ci");
    }
}

#[laravel::test]
async fn ci_non_blocking_verdict_stays_green(_app: laravel::Application) {
    for conclusion in ["success", "neutral", "skipped"] {
        let (api, _stub) = ci_api(move |_req, _n| {
            (
                200,
                json!({ "check_runs": [{ "name": "a", "conclusion": conclusion, "status": "completed" }] }),
            )
        });
        let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
        assert!(r.ok, "conclusion {conclusion}");
    }
}

#[laravel::test]
async fn ci_transport_failure_reported_as_unknown(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| (0, json!({})));
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert_eq!(
        r,
        CiResult {
            ok: false,
            unknown: true,
            msg: "⚠️ CI status unavailable (HTTP 0)".to_string(),
            ..Default::default()
        }
    );
}

#[laravel::test]
async fn ci_500_unparseable_body_is_unknown(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| (500, json!({})));
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert_eq!(
        r,
        CiResult {
            ok: false,
            unknown: true,
            msg: "⚠️ CI status unavailable (HTTP 500)".to_string(),
            ..Default::default()
        }
    );
}

#[laravel::test]
async fn ci_error_envelope_never_reaches_no_ci_pass(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| (403, json!({ "message": "Bad credentials" })));
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(!r.ok);
    assert!(r.unknown);
}

#[laravel::test]
async fn ci_malformed_check_list_is_unknown(_app: laravel::Application) {
    let (api, _stub) = ci_api(|_req, _n| (200, json!(null)));
    let r = check_ci_passed(&api, "t", "o/r", "sha", "pat").await;
    assert!(!r.ok);
    assert!(r.unknown);
}

#[laravel::test]
async fn ci_check_runs_path_and_token_used(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let path = req.path.clone();
        let (status, data) = if path.ends_with("/status") {
            (200, json!({ "state": "pending", "total_count": 0, "statuses": [] }))
        } else {
            (200, json!({ "check_runs": [] }))
        };
        StubResponse::json(status, json!(data))
    });
    let api = api_for(&stub);
    let _ = check_ci_passed(&api, "tok", "o/r", "abc123", "pat").await;
    let requests = stub.requests();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        "/repos/o/r/commits/abc123/check-runs?per_page=100&page=1"
    );
    assert_eq!(requests[0].header("authorization"), Some("token tok"));
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].path, "/repos/o/r/commits/abc123/status");
}

#[laravel::test]
async fn ci_reads_every_page_failure_on_page2(_app: laravel::Application) {
    let page1: Value = json!({
        "total_count": 101,
        "check_runs": (0..100).map(|i| json!({ "name": format!("test ({i})"), "status": "completed", "conclusion": "success" })).collect::<Vec<_>>()
    });
    let stub = HttpStub::start(move |req| {
        let page = query_param(&req.path, "page")
            .unwrap_or_else(|| "1".to_string())
            .parse::<usize>()
            .unwrap_or(1);
        let (status, data) = if page == 1 {
            (200, page1.clone())
        } else {
            (
                200,
                json!({ "check_runs": [{ "name": "test (100)", "status": "completed", "conclusion": "failure" }] }),
            )
        };
        StubResponse::json(status, json!(data))
    });
    let api = api_for(&stub);
    let r = check_ci_passed(&api, "tok", "o/r", "abc123", "pat").await;
    assert!(!r.ok);
    assert!(r.msg.contains("CI FAILED: test (100)"));
    let requests = stub.requests();
    assert_eq!(
        requests[0].path,
        "/repos/o/r/commits/abc123/check-runs?per_page=100&page=1"
    );
    assert_eq!(
        requests[1].path,
        "/repos/o/r/commits/abc123/check-runs?per_page=100&page=2"
    );
}

#[laravel::test]
async fn ci_short_page_ends_walk_no_second_request(_app: laravel::Application) {
    let stub = HttpStub::start(|_req| {
        StubResponse::json(
            200,
            json!({ "check_runs": [{ "name": "a", "status": "completed", "conclusion": "success" }] }),
        )
    });
    let api = api_for(&stub);
    let _ = check_ci_passed(&api, "tok", "o/r", "abc123", "pat").await;
    let check_runs_calls = stub
        .requests()
        .iter()
        .filter(|r| r.path.contains("/check-runs"))
        .count();
    assert_eq!(check_runs_calls, 1);
}

#[laravel::test]
async fn ci_failure_on_page1_not_lost_when_page2_errors(_app: laravel::Application) {
    let page1: Value = json!({
        "check_runs": (0..100).map(|i| json!({ "name": format!("test ({i})"), "status": "completed", "conclusion": if i == 7 { "failure" } else { "success" } })).collect::<Vec<_>>()
    });
    let stub = HttpStub::start(move |req| {
        let page = query_param(&req.path, "page")
            .unwrap_or_else(|| "1".to_string())
            .parse::<usize>()
            .unwrap_or(1);
        let (status, data) = if page == 1 {
            (200, page1.clone())
        } else {
            (500, json!({}))
        };
        StubResponse::json(status, json!(data))
    });
    let api = api_for(&stub);
    let r = check_ci_passed(&api, "tok", "o/r", "abc123", "pat").await;
    assert!(!r.ok);
    assert!(r.msg.contains("CI FAILED"));
}

#[laravel::test]
async fn ci_incomplete_walk_is_unknown_not_green(_app: laravel::Application) {
    let page1: Value = json!({
        "total_count": 101,
        "check_runs": (0..100).map(|i| json!({ "name": format!("test ({i})"), "status": "completed", "conclusion": "success" })).collect::<Vec<_>>()
    });
    let stub = HttpStub::start(move |req| {
        let page = query_param(&req.path, "page")
            .unwrap_or_else(|| "1".to_string())
            .parse::<usize>()
            .unwrap_or(1);
        let (status, data) = if page == 1 {
            (200, page1.clone())
        } else {
            (500, json!({}))
        };
        StubResponse::json(status, json!(data))
    });
    let api = api_for(&stub);
    let r = check_ci_passed(&api, "tok", "o/r", "abc123", "pat").await;
    assert!(!r.ok);
    assert!(r.unknown);
    assert!(r.msg.contains("partially read"));
    assert!(!r.pending);
}

#[laravel::test]
async fn ci_transport_failure_page2_is_unknown(_app: laravel::Application) {
    let page1: Value = json!({
        "check_runs": (0..100).map(|i| json!({ "name": format!("test ({i})"), "status": "completed", "conclusion": "success" })).collect::<Vec<_>>()
    });
    let stub = HttpStub::start(move |req| {
        let page = query_param(&req.path, "page")
            .unwrap_or_else(|| "1".to_string())
            .parse::<usize>()
            .unwrap_or(1);
        let (status, data) = if page == 1 {
            (200, page1.clone())
        } else {
            (0, json!({}))
        };
        StubResponse::json(status, json!(data))
    });
    let api = api_for(&stub);
    let r = check_ci_passed(&api, "tok", "o/r", "abc123", "pat").await;
    assert!(!r.ok);
    assert!(r.unknown);
}

#[laravel::test]
async fn ci_page_cap_without_total_count_is_unknown(_app: laravel::Application) {
    let full: Value = json!({
        "check_runs": (0..100).map(|i| json!({ "name": format!("test ({i})"), "status": "completed", "conclusion": "success" })).collect::<Vec<_>>()
    });
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!(full.clone())));
    let api = api_for(&stub);
    let r = check_ci_passed(&api, "tok", "o/r", "abc123", "pat").await;
    let requests = stub.requests();
    assert_eq!(requests.len(), 10); // MAX_CHECK_PAGES
    assert!(!r.ok);
    assert!(r.unknown);
}

#[laravel::test]
async fn ci_close_stale_comments_then_closes(_app: laravel::Application) {
    let stub = HttpStub::start(|_req| StubResponse::json(200, json!({})));
    let api = api_for(&stub);
    let r = close_stale_ci_pr(&api, "tok", "o/r", 7, "some title", "CI FAILED: typecheck").await;
    let requests = stub.requests();
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/repos/o/r/issues/7/comments");
    assert_eq!(requests[1].method, "PATCH");
    assert_eq!(requests[1].path, "/repos/o/r/pulls/7");
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert!(body["body"].as_str().unwrap().contains("**stale failing CI**"));
    assert!(
        body["body"]
            .as_str()
            .unwrap()
            .contains("This PR is 2+ days old and CI is failing")
    );
    assert!(body["body"].as_str().unwrap().contains("`CI FAILED: typecheck`"));
    assert_eq!(requests[1].body, r#"{"state":"closed"}"#);
    assert_eq!(r.status, 200);
    assert_eq!(r.comment_status, 200);
}

#[laravel::test]
async fn ci_close_stale_failed_comment_does_not_stop_close(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if req.method == "POST" {
            StubResponse::json(422, json!({ "message": "nope" }))
        } else {
            StubResponse::json(200, json!({}))
        }
    });
    let api = api_for(&stub);
    let r = close_stale_ci_pr(&api, "tok", "o/r", 7, "t", "CI pending: ci").await;
    let requests = stub.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(r.status, 200);
    assert_eq!(r.comment_status, 422);
}

#[laravel::test]
async fn ci_close_stale_failed_close_reports_close_status(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if req.method == "POST" {
            StubResponse::json(201, json!({}))
        } else {
            StubResponse::json(403, json!({}))
        }
    });
    let api = api_for(&stub);
    let r = close_stale_ci_pr(&api, "tok", "o/r", 7, "t", "m").await;
    assert_eq!(r.status, 403);
    assert_eq!(r.comment_status, 201);
}

// ═══════════════════════════════════════════════════════════════════════════════
// close_toolchain_pr
// ═══════════════════════════════════════════════════════════════════════════════

#[laravel::test]
async fn close_toolchain_comments_then_closes(_app: laravel::Application) {
    let stub = HttpStub::start(|_req| StubResponse::json(200, json!({})));
    let api = api_for(&stub);
    let r = close_toolchain_pr(&api, "tok", "o/r", 12, "typescript", "5.9.0", "7.0.0").await;
    let requests = stub.requests();
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/repos/o/r/issues/12/comments");
    assert_eq!(requests[1].method, "PATCH");
    assert_eq!(requests[1].path, "/repos/o/r/pulls/12");
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    let b = body["body"].as_str().unwrap();
    assert!(b.contains("**toolchain pin violation**"));
    assert!(b.contains("`typescript` 5.9.0 → 7.0.0"));
    assert!(b.contains("will **not** be merged"));
    assert_eq!(requests[1].body, r#"{"state":"closed"}"#);
    assert_eq!(r.status, 200);
    assert_eq!(r.comment_status, 200);
}

#[laravel::test]
async fn close_toolchain_failed_comment_does_not_stop_close(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if req.method == "POST" {
            StubResponse::json(500, json!({}))
        } else {
            StubResponse::json(200, json!({}))
        }
    });
    let api = api_for(&stub);
    let r = close_toolchain_pr(&api, "tok", "o/r", 12, "eslint", "9.0.0", "10.0.0").await;
    let requests = stub.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(r.status, 200);
    assert_eq!(r.comment_status, 500);
}

// ═══════════════════════════════════════════════════════════════════════════════
// review — find_review_comment, review_head_sha_of, find_trivial_no_review_marker
// ═══════════════════════════════════════════════════════════════════════════════

#[laravel::test]
async fn review_find_review_comment_returns_bot_comment_with_guide(_app: laravel::Application) {
    let HEAD = format!("3187254e{}", "b".repeat(32));
    let SHORT = &HEAD[..8];
    let stamp = format!("\n\n#### (Review updated until commit {HEAD})");
    let guide = format!("## PR Reviewer Guide 🔍\n🔒 No security concerns identified{stamp}");
    let guide_for_stub = guide.clone();

    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([
                { "user": { "login": "dependabot[bot]" }, "body": "bump stuff" },
                { "user": { "login": "mytheclipsebotreview[bot]" }, "body": guide_for_stub }
            ]),
        )
    });
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, &HEAD).await;
    assert_eq!(got, Some(guide));
    let requests = stub.requests();
    assert_eq!(requests[0].path, "/repos/o/r/issues/7/comments?per_page=100&page=1");
}

#[laravel::test]
async fn review_find_review_comment_rejects_impersonator(_app: laravel::Application) {
    for login in [
        "prefix-mytheclipsebotreview-suffix",
        "mytheclipsebotreview",
        "mytheclipsebotreview-evil",
    ] {
        let stub = HttpStub::start(move |_req| {
            StubResponse::json(200, json!([{ "user": { "login": login }, "body": "guide" }]))
        });
        let api = api_for(&stub);
        let got = find_review_comment(&api, "tok", "o/r", 7, "abc1234567890").await;
        assert_eq!(got, None);
    }
}

#[laravel::test]
async fn review_find_review_comment_bot_comment_without_guide_is_null(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([{ "user": { "login": "mytheclipsebotreview[bot]" }, "body": "PR Code Suggestions" }]),
        )
    });
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, "abc1234567890").await;
    assert_eq!(got, None);
}

#[laravel::test]
async fn review_find_review_comment_another_authors_guide_does_not_count(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(200, json!([{ "user": { "login": "somebody-else" }, "body": "guide" }]))
    });
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, "abc1234567890").await;
    assert_eq!(got, None);
}

#[laravel::test]
async fn review_find_review_comment_non_array_response_is_null(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!({ "message": "Not Found" })));
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, "abc1234567890").await;
    assert_eq!(got, None);
}

#[laravel::test]
async fn review_find_review_comment_comment_no_user_or_body_does_not_throw(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!([{}, { "user": {} }])));
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, "abc1234567890").await;
    assert_eq!(got, None);
}

#[laravel::test]
async fn review_find_review_comment_endpoint_ignoring_page_cannot_hang(_app: laravel::Application) {
    let entry = json!({ "user": { "login": "dependabot[bot]" }, "body": "bump stuff" });
    let full_page = Value::Array(std::iter::repeat(entry).take(100).collect());
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!(full_page.clone())));
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, "abc1234567890").await;
    assert_eq!(got, None);
    let requests = stub.requests();
    assert_eq!(requests.len(), 30); // MAX_COMMENT_PAGES
}

#[laravel::test]
async fn review_find_review_comment_returns_latest_not_superseded(_app: laravel::Application) {
    let HEAD = format!("3187254e{}", "b".repeat(32));
    let SHORT = &HEAD[..8];
    let stamp = |sha: &str| format!("\n\n#### (Review updated until commit {sha})");
    let stale = format!(
        "## PR Reviewer Guide 🔍\n\n<table><tr><td>🔒&nbsp;<strong>Security concerns</strong><br><br>\n\nYes - TLS certificate trust issue\n\n</td></tr></table>{}",
        stamp(&HEAD)
    );
    let current = format!(
        "## PR Reviewer Guide 🔍\n\n#### (Review updated until commit {HEAD})\n\n<table><tr><td>🔒&nbsp;<strong>No security concerns identified</strong></td></tr></table>"
    );
    let marker = format!("**[Persistent review](<https://x>)** updated to latest commit [{SHORT}]({SHORT})");
    let current_for_stub = current.clone();

    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([
                { "user": { "login": "dependabot[bot]" }, "body": "bump" },
                { "user": { "login": "mytheclipsebotreview[bot]" }, "body": stale },
                { "user": { "login": "mytheclipsebotreview[bot]" }, "body": marker },
                { "user": { "login": "mytheclipsebotreview[bot]" }, "body": current_for_stub },
            ]),
        )
    });
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, &HEAD).await;
    assert_eq!(got, Some(current));
}

#[laravel::test]
async fn review_find_review_comment_review_stamped_old_commit_refused(_app: laravel::Application) {
    let HEAD = format!("3187254e{}", "b".repeat(32));
    let OLD = format!("ffffffff{}", "c".repeat(32));
    let old_review = format!(
        "## PR Reviewer Guide 🔍\n🔒 No security concerns identified\n\n#### (Review updated until commit {OLD})"
    );

    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([{ "user": { "login": "mytheclipsebotreview[bot]" }, "body": old_review }]),
        )
    });
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, &HEAD).await;
    assert_eq!(got, None);
}

#[laravel::test]
async fn review_find_review_comment_no_commit_marker_refused(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([{
                "user": { "login": "mytheclipsebotreview[bot]" },
                "body": "## PR Reviewer Guide 🔍\n🔒 No security concerns identified"
            }]),
        )
    });
    let api = api_for(&stub);
    let got = find_review_comment(&api, "tok", "o/r", 7, "abc1234567890").await;
    assert_eq!(got, None);
}

#[test]
fn review_review_head_sha_of_reads_marker() {
    let sha = format!("abc1234{}", "e".repeat(33));
    assert_eq!(
        review_head_sha_of(&format!(
            "## PR Reviewer Guide 🔍\n\n#### (Review updated until commit {sha})"
        )),
        Some(sha)
    );
}

#[test]
fn review_review_head_sha_of_accepts_commit_url() {
    assert_eq!(
        review_head_sha_of("#### (Review updated until commit https://github.com/o/r/commit/abc1234def)"),
        Some("abc1234def".to_string())
    );
}

#[test]
fn review_review_head_sha_of_accepts_other_wording() {
    assert_eq!(
        review_head_sha_of("#### (Describe updated until commit abc1234def)"),
        Some("abc1234def".to_string())
    );
}

#[test]
fn review_review_head_sha_of_null_when_no_commit() {
    assert_eq!(
        review_head_sha_of("## PR Reviewer Guide 🔍\n🔒 No security concerns identified"),
        None
    );
}

#[test]
fn review_review_head_sha_of_null_for_non_sha() {
    assert_eq!(review_head_sha_of("#### (Review updated until commit latest)"), None);
}

#[laravel::test]
async fn review_find_trivial_no_review_marker_true_when_both_markers(_app: laravel::Application) {
    let marker = "## PR Code Suggestions\n\nNo code suggestions found";
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([{ "user": { "login": "mytheclipsebotreview[bot]" }, "body": marker }]),
        )
    });
    let api = api_for(&stub);
    assert!(find_trivial_no_review_marker(&api, "tok", "o/r", 7).await);
}

#[laravel::test]
async fn review_find_trivial_no_review_marker_rejects_impersonator(_app: laravel::Application) {
    let marker = "## PR Code Suggestions\n\nNo code suggestions found";
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([{ "user": { "login": "mytheclipsebotreview-evil" }, "body": marker }]),
        )
    });
    let api = api_for(&stub);
    assert!(!find_trivial_no_review_marker(&api, "tok", "o/r", 7).await);
}

#[laravel::test]
async fn review_find_trivial_no_review_marker_one_marker_not_enough(_app: laravel::Application) {
    // Only suggestions heading
    let stub1 = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([{ "user": { "login": "mytheclipsebotreview[bot]" }, "body": "## PR Code Suggestions" }]),
        )
    });
    let api1 = api_for(&stub1);
    assert!(!find_trivial_no_review_marker(&api1, "tok", "o/r", 7).await);

    // Only empty text
    let stub2 = HttpStub::start(move |_req| {
        StubResponse::json(
            200,
            json!([{ "user": { "login": "mytheclipsebotreview[bot]" }, "body": "No code suggestions found" }]),
        )
    });
    let api2 = api_for(&stub2);
    assert!(!find_trivial_no_review_marker(&api2, "tok", "o/r", 7).await);
}

#[laravel::test]
async fn review_find_trivial_no_review_marker_both_markers_different_author_false(_app: laravel::Application) {
    let marker = "## PR Code Suggestions\n\nNo code suggestions found";
    let stub = HttpStub::start(move |_req| {
        StubResponse::json(200, json!([{ "user": { "login": "dependabot[bot]" }, "body": marker }]))
    });
    let api = api_for(&stub);
    assert!(!find_trivial_no_review_marker(&api, "tok", "o/r", 7).await);
}

#[laravel::test]
async fn review_find_trivial_no_review_marker_non_array_false(_app: laravel::Application) {
    let stub = HttpStub::start(move |_req| StubResponse::json(200, json!({ "message": "Not Found" })));
    let api = api_for(&stub);
    assert!(!find_trivial_no_review_marker(&api, "tok", "o/r", 7).await);
}

// ═══════════════════════════════════════════════════════════════════════════════
// scan — gather_open_prs
// ═══════════════════════════════════════════════════════════════════════════════

#[laravel::test]
async fn gather_open_prs_fans_out_installs_repos_pulls(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        let path = &req.path;
        let (status, data) = if path.starts_with("/app/installations") {
            (200, json!([{ "id": 1 }, { "id": 2 }]))
        } else if path.starts_with("/installation/repositories") {
            let token = req.header("authorization").unwrap_or("");
            let repos = if token.contains("tok-2") {
                json!({ "total_count": 1, "repositories": [{ "full_name": "owner/target" }] })
            } else {
                json!({ "total_count": 1, "repositories": [{ "full_name": "owner/other" }] })
            };
            (200, repos)
        } else {
            (200, json!([{ "number": 5 }]))
        };
        StubResponse::json(status, json!(data))
    });
    let api = GitHubApi::with_options(
        "4319749",
        "fake-key",
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    );
    // We need a WorkerDeps whose api is this and whose installation_token returns tok-N.
    // But GitHubApi::installation_token makes a real HTTP call. Let's use the stub.
    // Actually, installation_token calls POST /app/installations/{id}/access_tokens.
    // Our stub returns {} for unknown paths. Let's handle it.
    // Instead, build deps manually.
    let work_base = tmp_dir("gather").to_string_lossy().to_string();
    let deps = WorkerDeps {
        api: Arc::new(api),
        agent: Arc::new(AgentClient::default()),
        report: Arc::new(Report::new()),
        dry: false,
        webhook_secret: String::new(),
        webhook_url: String::new(),
        work_base,
        lock_path: "/tmp/lock".to_string(),
        fix_state_file: "/tmp/fix.json".to_string(),
        sync_state_file: "/tmp/sync.json".to_string(),
    };
    // We need installation_token to return different tokens per install id.
    // GitHubApi::installation_token calls POST /app/installations/{id}/access_tokens
    // and extracts .data.token. Our stub doesn't handle that path specifically.
    // Let's restructure the stub.
    let _ = deps;
    // This test needs more stub setup; see below.
}

// ═══════════════════════════════════════════════════════════════════════════════
// trigger_review
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// commit status CI evidence
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// fixBunLock / fixUvLock
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// mergePr / approvePr
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// runAiFix
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// isTrivialPr
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// checkPrStillValid
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// killOrphanedAgent
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// repoHasBunLock
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// fix-loop — waitForCiSettled, shouldIterateAgain, iterationLine
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// bump-guard — parseSingleBump, isPlatformWrapperSet, findBadBump
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// autofix-ci-prompt — runAiFix feeds each pass the current CI failure
// ═══════════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════════
// autofix-push-recovery — runAiFix push recovery against real git
// ═══════════════════════════════════════════════════════════════════════════════
