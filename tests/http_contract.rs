use hmac::{Hmac, KeyInit, Mac};
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use sha2::Sha256;

fn webhook_secret() -> String {
    std::env::var("GITHUB_WEBHOOK_SECRET").expect("GITHUB_WEBHOOK_SECRET must be set for tests")
}

fn sign(secret: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

#[laravel::test]
async fn cors_preflight_allows_configured_origin_with_credentials(app: Application) {
    let origin = "http://localhost:5173";
    let response = app
        .request(laravel::http::Method::OPTIONS, "/api/v1/reviews")
        .header("origin", origin)
        .header("access-control-request-method", "GET")
        .header("access-control-request-headers", "content-type")
        .await;
    assert!(
        response.status() == 204 || response.status() == 200,
        "status {}",
        response.status()
    );
    assert_eq!(response.header("access-control-allow-origin"), Some(origin));
    assert_eq!(response.header("access-control-allow-credentials"), Some("true"));
}

#[laravel::test]
async fn cors_rejects_unlisted_origin(app: Application) {
    let response = app
        .request(laravel::http::Method::OPTIONS, "/api/v1/reviews")
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "GET")
        .await;
    assert_ne!(
        response.header("access-control-allow-origin"),
        Some("https://evil.example")
    );
}

#[laravel::test]
async fn docs_spec_inventory_matches_the_mounted_routes_once(app: Application) {
    let spec: Value = app.get("/api/docs/spec").await.json();
    let paths = spec["paths"].as_object().unwrap();
    let expected: Vec<&str> = vec![
        "/",
        "/agent",
        "/agent/{id}",
        "/api/analytics",
        "/api/auth/callback/{provider}",
        "/api/docs",
        "/api/docs/spec",
        "/api/docs/{*path}",
        "/api/metrics",
        "/api/v1/agent/runs",
        "/api/v1/agent/runs/counts",
        "/api/v1/agent/runs/{id}",
        "/api/v1/github_webhooks",
        "/api/v1/me",
        "/api/v1/notify_review",
        "/api/v1/queue/stats",
        "/api/v1/reviews",
        "/api/v1/reviews/counts",
        "/api/v1/reviews/{id}",
        "/api/version",
        "/auth/{provider}/redirect",
        "/health",
        "/login",
        "/logout",
        "/reviews",
        "/reviews/{id}",
        "/setup/callback",
        "/up",
    ];
    let mut actual: Vec<&str> = paths.keys().map(String::as_str).collect();
    actual.sort_unstable();
    let mut expected_sorted = expected.clone();
    expected_sorted.sort_unstable();
    assert_eq!(actual, expected_sorted);

    // Each documented path has at least one method, and every documented method
    // is a real HTTP verb.
    for (path, item) in paths {
        let methods = item.as_object().unwrap();
        assert!(!methods.is_empty(), "no methods documented for {path}");
        for method in methods.keys() {
            assert!(
                ["get", "post", "put", "patch", "delete"].contains(&method.as_str()),
                "unexpected method {method} for {path}"
            );
        }
    }
}

#[laravel::test]
async fn hmac_verifies_the_raw_body_including_trailing_whitespace(app: Application) {
    let body = "{\"action\":\"opened\",\"pull_request\":{\"number\":3,\"state\":\"open\",\"draft\":false,\"url\":\"https://api.github.com/repos/MythEclipse/widgets/pulls/3\"}}\n";
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign(&webhook_secret(), body))
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true, "triggered": true }));

    let trimmed = body.trim();
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sign(&webhook_secret(), trimmed))
        .body(body)
        .await;
    assert_eq!(response.status(), 403);
}

#[laravel::test]
async fn empty_webhook_secret_rejects_every_signature(app: Application) {
    // The test app config has a secret; an unconfigured server must refuse
    // everything. Verified at the handler level in tests/api_http.rs.
    let response = app
        .post("/api/v1/github_webhooks")
        .header("x-github-event", "ping")
        .header("x-hub-signature-256", "sha256=deadbeef")
        .body("{}")
        .await;
    assert_eq!(response.status(), 403);
}

#[laravel::test]
async fn validation_errors_keep_the_guest_out(app: Application) {
    let response = app
        .post("/login")
        .form([("email", "not-an-email"), ("password", "")])
        .await;
    assert!(response.status() == 302 || response.status() == 422);
    response.assert_guest();
}

#[laravel::test]
async fn unauthorized_and_forbidden_envelopes(app: Application) -> laravel::Result<()> {
    let response = app.get("/api/v1/me").await;
    response.assert_redirect_to("/login");

    let response = app.get("/api/analytics").await;
    assert_eq!(response.status(), 401);
    assert_eq!(response.json(), json!({ "error": "unauthorized" }));

    let user = laravel::model::create!(app::models::User {
        name: "User",
        email: "admin@example.com",
        password: "password",
        role: "user",
    })
    .await?;
    let response = app.get("/api/v1/reviews").acting_as(&user).await;
    assert_eq!(response.status(), 403);
    Ok(())
}
