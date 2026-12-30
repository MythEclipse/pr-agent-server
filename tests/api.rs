use hmac::{Hmac, KeyInit, Mac};
use laravel::db;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use sha2::Sha256;

fn webhook_secret() -> String {
    std::env::var("GITHUB_WEBHOOK_SECRET").expect("GITHUB_WEBHOOK_SECRET must be set for tests")
}

fn sign_webhook(body: &str, secret: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

fn pr_payload(action: &str, state: &str, draft: bool) -> String {
    json!({
        "action": action,
        "pull_request": {
            "number": 7,
            "state": state,
            "draft": draft,
            "url": "https://api.github.com/repos/MythEclipse/widget/pulls/7",
            "head": { "sha": "abc123" }
        }
    })
    .to_string()
}

#[laravel::test]
async fn the_api_reports_laravels_version(app: Application) {
    app.get("/api/version")
        .await
        .assert_ok()
        .assert_json(json!({ "laravel": laravel::VERSION }));
}

#[laravel::test]
async fn health_reports_ok_and_the_configured_review_model(app: Application) {
    let response = app.get("/health").await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json();
    assert_eq!(body["status"], "ok");
    assert!(body["model"].is_string(), "model must be reported: {body}");
}

#[laravel::test]
async fn webhook_rejects_a_missing_signature(app: Application) {
    let body = pr_payload("opened", "open", false);
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .body(body)
        .await;
    assert_eq!(response.status(), 403);
    assert_eq!(response.json(), json!({ "error": "missing signature" }));
}

#[laravel::test]
async fn webhook_rejects_an_invalid_signature(app: Application) {
    let body = pr_payload("opened", "open", false);
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", format!("sha256={}", "0".repeat(64)))
        .body(body)
        .await;
    assert_eq!(response.status(), 403);
    assert_eq!(response.json(), json!({ "error": "invalid signature" }));
}

#[laravel::test]
async fn webhook_ignores_non_pull_request_events(app: Application) {
    let body = "{}";
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "push")
        .header("x-hub-signature-256", sign_webhook(body, &webhook_secret()))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true, "ignored": true }));
}

#[laravel::test]
async fn webhook_ignores_closed_pr_deliveries(app: Application) {
    // GitHub keeps state=open on a `closed` delivery for a merged PR; the
    // action alone decides whether work is enqueued.
    let body = pr_payload("closed", "open", false);
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_webhook(&body, &webhook_secret()))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true, "ignored": true }));
}

#[laravel::test]
async fn webhook_closed_cancels_pending_job_and_clears_rerun(app: Application) {
    // 1. Open PR #7 -> pending job created.
    let open = pr_payload("opened", "open", false);
    let res = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_webhook(&open, &webhook_secret()))
        .body(open)
        .await;
    assert_eq!(res.status(), 200);

    // 2. Closed delivery cancels the pending job.
    let closed = pr_payload("closed", "closed", false);
    let res = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_webhook(&closed, &webhook_secret()))
        .body(closed.clone())
        .await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.json(), json!({ "ok": true, "ignored": true }));

    let row = db::query!("SELECT state, rerun_requested FROM review_queue_jobs WHERE key = 'MythEclipse/widget#7'")
        .select_one()
        .await
        .unwrap()
        .expect("job row");
    assert_eq!(row.try_get::<String>("state").unwrap(), "done");
    assert!(!row.try_get::<bool>("rerun_requested").unwrap());

    // 3. Running job with rerun_requested=true has its rerun cleared when closed.
    db::query!(
        "UPDATE review_queue_jobs SET state = 'running', rerun_requested = true WHERE key = 'MythEclipse/widget#7'"
    )
    .update()
    .await
    .unwrap();
    let res = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_webhook(&closed, &webhook_secret()))
        .body(closed)
        .await;
    assert_eq!(res.status(), 200);

    let row = db::query!("SELECT state, rerun_requested FROM review_queue_jobs WHERE key = 'MythEclipse/widget#7'")
        .select_one()
        .await
        .unwrap()
        .expect("job row");
    assert_eq!(row.try_get::<String>("state").unwrap(), "running");
    assert!(!row.try_get::<bool>("rerun_requested").unwrap());
}

#[laravel::test]
async fn webhook_enqueues_an_opened_pr_once_and_records_queued_history(app: Application) {
    let body = pr_payload("opened", "open", false);
    let signature = sign_webhook(&body, &webhook_secret());

    for _ in 0..2 {
        let response = app
            .post("/api/v1/github_webhooks")
            .header("x-github-event", "pull_request")
            .header("x-hub-signature-256", &signature)
            .body(body.clone())
            .await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.json(), json!({ "ok": true, "triggered": true }));
    }

    let jobs = db::query!("SELECT key, state, attempts, head_sha FROM review_queue_jobs")
        .select()
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].try_get::<String>("key").unwrap(), "MythEclipse/widget#7");
    assert_eq!(jobs[0].try_get::<String>("state").unwrap(), "pending");
    assert_eq!(
        jobs[0].try_get::<Option<String>>("head_sha").unwrap().as_deref(),
        Some("abc123")
    );

    // Only the delivery that created work writes a `queued` history row.
    let reviews = db::query!("SELECT status FROM reviews").select().await.unwrap();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].try_get::<String>("status").unwrap(), "queued");
}

#[laravel::test]
async fn webhook_ignores_private_repositories(app: Application) {
    let body = json!({
        "action": "opened",
        "repository": { "private": true, "full_name": "MythEclipse/secret" },
        "pull_request": {
            "number": 9,
            "state": "open",
            "merged": false,
            "draft": false,
            "url": "https://api.github.com/repos/MythEclipse/secret/pulls/9",
            "head": { "sha": "def456" }
        }
    })
    .to_string();
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_webhook(&body, &webhook_secret()))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json(),
        json!({ "ok": true, "ignored": true, "error": "private repo skipped" })
    );
    let jobs = db::query!("SELECT key FROM review_queue_jobs").select().await.unwrap();
    assert!(jobs.is_empty());
}

#[laravel::test]
async fn webhook_ignores_draft_prs(app: Application) {
    let body = pr_payload("opened", "open", true);
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_webhook(&body, &webhook_secret()))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true, "ignored": true }));
}

#[laravel::test]
async fn the_root_alias_also_accepts_webhooks(app: Application) {
    let body = pr_payload("synchronize", "open", false);
    let response = app
        .post("/")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_webhook(&body, &webhook_secret()))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true, "triggered": true }));
}

#[laravel::test]
async fn metrics_are_exposed_as_prometheus_text(app: Application) {
    let response = app.get("/api/metrics").await;
    assert_eq!(response.status(), 200);
    let text = response.text();
    assert!(text.contains("pr_agent_requests_total"), "metrics body: {text}");
    assert!(text.contains("pr_agent_requests_by_command"));
}

#[laravel::test]
async fn analytics_requires_a_token_or_admin_session(app: Application) {
    let response = app.get("/api/analytics").await;
    assert_eq!(response.status(), 401);
    assert_eq!(response.json(), json!({ "error": "unauthorized" }));
}

#[laravel::test]
async fn unknown_paths_return_the_legacy_json_not_found(app: Application) {
    let response = app.get("/no-such-route").await;
    assert_eq!(response.status(), 404);
    assert_eq!(response.json(), json!({ "error": "not found" }));
}

#[laravel::test]
async fn docs_serves_the_spec(app: Application) {
    let response = app.get("/api/docs/spec").await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json();
    assert_eq!(body["info"]["title"], "PR-Agent API");
    assert!(body["paths"]["/api/v1/github_webhooks"].is_object());

    let page = app.get("/api/docs").await;
    assert_eq!(page.status(), 200);
    assert!(page.text().contains("/api/docs/spec"));
}
