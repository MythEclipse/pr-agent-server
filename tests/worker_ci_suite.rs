mod common;

use app::worker::github::GitHubApi;
use app::worker::pr::ci::{check_app_slug, check_ci_with_suite_requirement};
use common::{HttpStub, StubResponse};
use laravel::testing::prelude::*;
use serde_json::json;

const SHA: &str = "abc123";

fn api(base: &str) -> GitHubApi {
    GitHubApi::with_options("1", "", Some(base.to_string()), Some(1), Some(2_000), Default::default())
}

fn stub_with_checks(checks: serde_json::Value, include_workflow: bool) -> HttpStub {
    HttpStub::start(move |req| {
        if req.path.starts_with(&format!("/repos/o/r/commits/{SHA}/check-runs")) {
            let total = checks.as_array().map(|a| a.len()).unwrap_or(0);
            return StubResponse::json(
                200,
                json!({ "total_count": total, "check_runs": checks }),
            );
        }
        if req.path == format!("/repos/o/r/commits/{SHA}/status") {
            return StubResponse::json(
                200,
                json!({ "state": "success", "statuses": [], "total_count": 0 }),
            );
        }
        if include_workflow {
            if req.path.starts_with("/repos/o/r/contents/.github/workflows?") {
                return StubResponse::json(
                    200,
                    json!([{ "name": "ci.yml", "type": "file", "path": ".github/workflows/ci.yml" }]),
                );
            }
            if req.path.starts_with("/repos/o/r/contents/.github/workflows/ci") {
                return StubResponse::json(
                    200,
                    json!({
                        "encoding": "utf8",
                        "content": "name: CI\non:\n  pull_request:\n    branches: [main]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n"
                    }),
                );
            }
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    })
}

#[test]
fn app_slug_reads_nested_github_payload_and_plain_string() {
    assert_eq!(
        check_app_slug(&json!({ "name": "Rust", "app": { "slug": "github-actions", "id": 15368 } })),
        Some("github-actions")
    );
    assert_eq!(check_app_slug(&json!({ "app": "github-actions" })), Some("github-actions"));
    assert_eq!(check_app_slug(&json!({ "app": { "slug": "gitguardian" } })), Some("gitguardian"));
    assert_eq!(check_app_slug(&json!({ "app": null })), None);
    assert_eq!(check_app_slug(&json!({})), None);
}

#[laravel::test]
async fn any_actions_job_name_is_evidence_of_a_real_ci_run(_app: laravel::Application) {
    let stub = stub_with_checks(
        json!([{
            "name": "Rust",
            "status": "completed",
            "conclusion": "success",
            "app": { "slug": "github-actions", "id": 15368 }
        }]),
        false,
    );
    let api = api(&stub.base_url);
    let result = check_ci_with_suite_requirement(
        &api,
        "tok",
        "o/r",
        SHA,
        &["verify".to_string()],
        "",
    )
    .await;
    assert!(result.ok, "actions-owned check must satisfy the suite requirement: {result:?}");
    assert!(!result.unknown);
    assert_eq!(result.msg, "✅ 1 checks green");
}

#[laravel::test]
async fn only_third_party_checks_on_a_repo_with_pr_workflow_is_still_no_real_ci(
    _app: laravel::Application,
) {
    let stub = stub_with_checks(
        json!([{
            "name": "GitGuardian Security Checks",
            "status": "completed",
            "conclusion": "success",
            "app": { "slug": "gitguardian", "id": 123 }
        }]),
        true,
    );
    let api = api(&stub.base_url);
    let result = check_ci_with_suite_requirement(
        &api,
        "tok",
        "o/r",
        SHA,
        &["verify".to_string()],
        "",
    )
    .await;
    assert!(!result.ok);
    assert!(result.unknown);
    assert_eq!(
        result.msg,
        "⚠️ No real CI ran on this head (only: GitGuardian Security Checks) — likely a [skip ci] commit"
    );
}

#[laravel::test]
async fn expected_job_name_remains_accepted_even_without_app_slug(_app: laravel::Application) {
    let stub = stub_with_checks(
        json!([{
            "name": "verify",
            "status": "completed",
            "conclusion": "success"
        }]),
        false,
    );
    let api = api(&stub.base_url);
    let result = check_ci_with_suite_requirement(
        &api,
        "tok",
        "o/r",
        SHA,
        &["verify".to_string()],
        "",
    )
    .await;
    assert!(result.ok, "{result:?}");
}
