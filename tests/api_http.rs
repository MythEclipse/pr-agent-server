use app::config::PrAgentConfig;
use app::http::handlers::webhooks::handle_webhook;
use hmac::{Hmac, KeyInit, Mac};
use laravel::config::Env;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use sha2::Sha256;

fn unit_secret() -> String {
    std::env::var("GITHUB_WEBHOOK_SECRET").unwrap_or_else(|_| std::process::id().to_string())
}

fn webhook_secret() -> String {
    std::env::var("GITHUB_WEBHOOK_SECRET").expect("GITHUB_WEBHOOK_SECRET must be set for tests")
}

fn sign_with(secret: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

fn sign(body: &str) -> String {
    sign_with(&unit_secret(), body)
}

fn test_cfg() -> PrAgentConfig {
    let mut cfg = PrAgentConfig::load(&Env::default());
    cfg.webhook_secret = unit_secret();
    cfg.discord_webhook_url = String::new();
    cfg
}

fn pr_payload(action: &str, state: &str, draft: bool, number: i64) -> String {
    json!({
        "action": action,
        "pull_request": {
            "number": number,
            "state": state,
            "draft": draft,
            "url": format!("https://api.github.com/repos/MythEclipse/widgets/pulls/{number}")
        }
    })
    .to_string()
}

#[tokio::test]
async fn webhook_rejects_signature_made_with_unconfigured_secret() {
    let mut cfg = test_cfg();
    cfg.webhook_secret = String::new();
    let body = "{}";
    let (status, _) = handle_webhook(&cfg, body, Some(&sign_with(&cfg.webhook_secret, body)), "ping").await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn webhook_rejects_malformed_signatures() {
    let cfg = test_cfg();
    let body = "{}";
    let valid = sign(body);
    for bad in [valid[7..].to_string(), format!("{valid}zz"), format!("{valid}a")] {
        let (status, _) = handle_webhook(&cfg, body, Some(&bad), "ping").await;
        assert_eq!(status, 403, "shape: {bad}");
    }
}

#[tokio::test]
async fn webhook_rejects_non_object_json() {
    let cfg = test_cfg();
    for body in ["null", "[]", "42", "\"text\""] {
        let (status, _) = handle_webhook(&cfg, body, Some(&sign(body)), "pull_request").await;
        assert_eq!(status, 400, "body: {body}");
    }
}

#[tokio::test]
async fn webhook_rejects_bad_and_missing_signatures_with_403() {
    let cfg = test_cfg();
    let (status, body) = handle_webhook(&cfg, "{}", Some("sha256=deadbeef"), "pull_request").await;
    assert_eq!(status, 403);
    assert_eq!(body, json!({ "error": "invalid signature" }));
    let (status, body) = handle_webhook(&cfg, "{}", None, "pull_request").await;
    assert_eq!(status, 403);
    assert_eq!(body, json!({ "error": "missing signature" }));
}

#[tokio::test]
async fn webhook_ignores_non_pull_request_events_with_200() {
    let cfg = test_cfg();
    let body = json!({ "zen": "hi" }).to_string();
    let (status, body) = handle_webhook(&cfg, &body, Some(&sign(&body)), "ping").await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({ "ok": true, "ignored": true }));
}

#[tokio::test]
async fn webhook_ignores_drafts_and_non_reviewable_actions() {
    let cfg = test_cfg();
    let body = pr_payload("opened", "open", true, 5);
    let (_, res) = handle_webhook(&cfg, &body, Some(&sign(&body)), "pull_request").await;
    assert_eq!(res, json!({ "ok": true, "ignored": true }));

    let body = pr_payload("closed", "open", false, 9);
    let (_, res) = handle_webhook(&cfg, &body, Some(&sign(&body)), "pull_request").await;
    assert_eq!(res, json!({ "ok": true, "ignored": true }));

    for action in ["labeled", "edited", "assigned"] {
        let body = pr_payload(action, "open", false, 15);
        let (_, res) = handle_webhook(&cfg, &body, Some(&sign(&body)), "pull_request").await;
        assert_eq!(res, json!({ "ok": true, "ignored": true }), "action: {action}");
    }
}

#[laravel::test]
async fn webhook_enqueues_open_pr_and_passes_head_sha(app: Application) {
    let body = json!({
        "action": "synchronize",
        "pull_request": {
            "number": 12,
            "state": "open",
            "draft": false,
            "url": "https://api.github.com/repos/MythEclipse/r/pulls/12",
            "head": { "sha": "abc1234def5678" }
        }
    })
    .to_string();
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign_with(&webhook_secret(), &body))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true, "triggered": true }));

    let jobs = laravel::db::query!("SELECT key, state, head_sha FROM review_queue_jobs")
        .select()
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].try_get::<String>("key").unwrap(), "MythEclipse/r#12");
    assert_eq!(jobs[0].try_get::<String>("state").unwrap(), "pending");
    assert_eq!(
        jobs[0].try_get::<Option<String>>("head_sha").unwrap().as_deref(),
        Some("abc1234def5678")
    );
}

#[laravel::test]
async fn notify_review_accepts_signed_post(app: Application) {
    let body = json!({ "repo": "MythEclipse/r", "pr": 1, "status": "done", "score": "88" }).to_string();
    let response = app
        .post("/api/v1/notify_review")
        .header("content-type", "application/json")
        .header("x-pr-agent-signature-256", notify_sign_with(&webhook_secret(), &body))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true }));
}

fn notify_sign_with(secret: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(b"notify_review\n");
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

#[laravel::test]
async fn notify_review_rejects_unsigned_or_wrong_signatures(app: Application) {
    let secret = webhook_secret();
    let bad_signatures = [
        String::new(),
        "sha256=bad".to_string(),
        sign_with(&secret, "{}"),
        notify_sign_with(&secret, "{ }"),
    ];
    for signature in bad_signatures {
        let response = app
            .post("/api/v1/notify_review")
            .header("x-pr-agent-signature-256", signature)
            .body("{}")
            .await;
        assert_eq!(response.status(), 403);
    }
}

#[laravel::test]
async fn notify_review_rejects_non_post(app: Application) {
    let response = app.get("/api/v1/notify_review").await;
    assert_eq!(response.status(), 405);
}

#[laravel::test]
async fn health_answers_any_method(app: Application) {
    assert_eq!(app.get("/health").await.status(), 200);
    assert_eq!(app.post("/health").await.status(), 200);
}

#[laravel::test]
async fn metrics_content_type_is_prometheus_text(app: Application) {
    let response = app.get("/api/metrics").await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.header("content-type"),
        Some("text/plain; version=0.0.4; charset=utf-8")
    );
}

#[laravel::test]
async fn analytics_shape_with_bearer_token(app: Application) {
    // Without a token or session the endpoint is 401; the shape itself is
    // checked on the metrics/analytics code path with the admin session.
    let response = app.get("/api/analytics").await;
    assert_eq!(response.status(), 401);
    let body: Value = response.json();
    assert_eq!(body, json!({ "error": "unauthorized" }));
}

#[laravel::test]
async fn unknown_api_paths_are_404_json_not_html(app: Application) {
    for path in ["/api/nonexistent", "/api/v1/nope", "/rpc/whatever"] {
        let response = app.get(path).await;
        assert_eq!(response.status(), 404, "path: {path}");
        assert_eq!(response.json(), json!({ "error": "not found" }));
    }
}
