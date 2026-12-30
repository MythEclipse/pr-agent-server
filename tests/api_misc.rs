mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use app::http::handlers::docs::render_docs_page;
use app::services::analytics::{
    BunAnalyticsRecord, analytics_summary, append_analytics_event, append_bun_analytics_record, generate_metrics,
    read_analytics_logs,
};
use app::services::setup::setup_callback;
use common::{HttpStub, StubResponse};
use laravel::db;
use laravel::testing::prelude::*;
use serde_json::{Map, Value, json};
use url::Url;

fn tmp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pr-agent-misc-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn counter(metrics: &str, status: &str) -> u64 {
    let needle = format!("pr_agent_requests_total{{status=\"{status}\"}} ");
    let line = metrics
        .lines()
        .find(|l| l.starts_with(&needle))
        .unwrap_or_else(|| panic!("no {status} counter in:\n{metrics}"));
    line[needle.len()..].trim().parse().unwrap()
}

fn review_extra(status_success: bool, model: &str) -> Map<String, Value> {
    let mut extra = Map::new();
    extra.insert("command".into(), json!("review"));
    extra.insert(
        "pr_url".into(),
        json!("https://api.github.com/repos/MythEclipse/widgets/pulls/42"),
    );
    extra.insert("model".into(), json!(if status_success { model } else { "" }));
    extra
}

#[tokio::test]
async fn a_success_is_counted_as_success_not_failure() {
    let dir = tmp_dir("analytics-success");
    let dir_str = dir.to_string_lossy().to_string();
    append_analytics_event(
        &dir_str,
        "Generated code suggestions",
        &review_extra(true, "claude-sonnet-5"),
    )
    .await;
    let metrics = generate_metrics(&dir_str);
    assert_eq!(counter(&metrics, "success"), 1);
    assert_eq!(counter(&metrics, "failed"), 0);
    assert!(metrics.contains("pr_agent_requests_by_command{command=\"review\"} 1"));
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_failure_is_counted_as_failed() {
    let dir = tmp_dir("analytics-failed");
    let dir_str = dir.to_string_lossy().to_string();
    append_analytics_event(&dir_str, "Failed to generate gateway timeout", &review_extra(false, "")).await;
    let metrics = generate_metrics(&dir_str);
    assert_eq!(counter(&metrics, "failed"), 1);
    assert_eq!(counter(&metrics, "success"), 0);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn analytics_summary_sees_record_with_pr_context() {
    let dir = tmp_dir("analytics-summary");
    let dir_str = dir.to_string_lossy().to_string();
    append_analytics_event(
        &dir_str,
        "Generated code suggestions",
        &review_extra(true, "claude-sonnet-5"),
    )
    .await;
    let records = read_analytics_logs(&dir_str, 5);
    assert_eq!(records.len(), 1);
    let extra = records[0].get("_extra").unwrap();
    assert_eq!(extra["command"], "review");
    assert_eq!(
        extra["pr_url"],
        "https://api.github.com/repos/MythEclipse/widgets/pulls/42"
    );
    assert_eq!(extra["model"], "claude-sonnet-5");

    let summary = analytics_summary(&dir_str);
    assert_eq!(summary["total_events"], 1);
    assert_eq!(summary["recent"][0]["command"], "review");
    assert_eq!(
        summary["recent"][0]["pr_url"],
        "https://api.github.com/repos/MythEclipse/widgets/pulls/42"
    );
    assert_eq!(summary["recent"][0]["model"], "claude-sonnet-5");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn success_lands_in_raw_bun_feed() {
    let dir = tmp_dir("analytics-bun");
    let dir_str = dir.to_string_lossy().to_string();
    append_bun_analytics_record(
        &dir_str,
        &BunAnalyticsRecord {
            time: "2026-01-01T00:00:00Z".into(),
            repo: "MythEclipse/widgets".into(),
            pr: 42,
            command: "review".into(),
            model: "claude-sonnet-5".into(),
            prompt_tokens: 7,
            completion_tokens: 8,
            cached_tokens: 9,
            markdown_len: 10,
        },
    )
    .await;
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(names.contains(&"pr-agent.bun.jsonl".to_string()));
    let text = fs::read_to_string(dir.join("pr-agent.bun.jsonl")).unwrap();
    let rows: Vec<&str> = text.trim().split('\n').collect();
    assert_eq!(rows.len(), 1);
    let row: Value = serde_json::from_str(rows[0]).unwrap();
    assert_eq!(row["repo"], "MythEclipse/widgets");
    assert_eq!(row["pr"], 42);
    assert_eq!(row["command"], "review");
    assert_eq!(row["prompt_tokens"], 7);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn analytics_never_throws_when_directory_cannot_be_written() {
    let dir = tmp_dir("analytics-unwritable");
    let file = dir.join("a-file");
    fs::write(&file, "x").unwrap();
    let unwritable = file.join("nested");
    append_analytics_event(
        &unwritable.to_string_lossy(),
        "Failed to generate boom",
        &review_extra(false, ""),
    )
    .await;
    append_bun_analytics_record(
        &unwritable.to_string_lossy(),
        &BunAnalyticsRecord {
            time: String::new(),
            repo: "MythEclipse/widgets".into(),
            pr: 1,
            command: "review".into(),
            model: String::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_tokens: 0,
            markdown_len: 0,
        },
    )
    .await;
    let _ = fs::remove_dir_all(&dir);
}

#[laravel::test]
async fn docs_inline_script_is_a_module_reading_the_spec(_app: Application) {
    let html = render_docs_page("/api/docs/spec");
    let open = "<script type=\"module\">";
    let start = html.find(open).unwrap() + open.len();
    let end = html[start..].find("</script>").unwrap() + start;
    let script = &html[start..end];
    assert!(script.contains("no procedures exposed"));
    assert!(script.contains("/api/docs/spec"));
    let response = _app.get("/api/docs").await;
    assert_eq!(response.status(), 200);
    assert!(response.text().contains("PR-Agent API"));
}

#[laravel::test]
async fn docs_spec_lists_the_http_surface(app: Application) {
    let response = app.get("/api/docs/spec").await;
    assert_eq!(response.status(), 200);
    let spec: Value = response.json();
    assert_eq!(spec["openapi"], "3.0.3");
    for path in [
        "/health",
        "/api/v1/github_webhooks",
        "/api/v1/notify_review",
        "/api/metrics",
        "/api/analytics",
        "/api/v1/me",
        "/api/v1/reviews",
        "/api/v1/reviews/counts",
        "/api/v1/reviews/{id}",
        "/api/v1/queue/stats",
        "/api/docs/spec",
    ] {
        assert!(spec["paths"].get(path).is_some(), "missing spec path {path}");
    }
}

#[laravel::test]
async fn legacy_root_alias_accepts_signed_webhook(app: Application) {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    let body = json!({
        "pull_request": {
            "number": 9,
            "state": "open",
            "draft": false,
            "url": "https://api.github.com/repos/MythEclipse/widgets/pulls/9"
        }
    })
    .to_string();
    let secret = std::env::var("GITHUB_WEBHOOK_SECRET").expect("GITHUB_WEBHOOK_SECRET must be set for tests");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let response = app
        .post("/")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", sig)
        .body(body)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json(), json!({ "ok": true, "triggered": true }));
}

#[laravel::test]
async fn analytics_returns_json_summary_for_admin_session(app: Application) -> laravel::Result<()> {
    use laravel::model::create;
    let admin = create!(app::models::User {
        name: "Admin",
        email: "admin@example.com",
        password: "password",
        role: "admin",
    })
    .await?;
    let response = app.get("/api/analytics").acting_as(&admin).await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json();
    assert!(body.get("total_events").is_some());
    assert!(body.get("failure_count").is_some());
    assert!(body.get("recent").is_some());
    Ok(())
}

#[laravel::test]
async fn health_reports_the_real_configured_model(app: Application) {
    let response = app.get("/health").await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["model"], "claude-sonnet-5-5");
}

#[laravel::test]
async fn committed_migrations_create_every_table_the_app_queries(_app: Application) -> laravel::Result<()> {
    let rows = db::query!("SELECT table_name FROM information_schema.tables WHERE table_schema = 'public'")
        .select()
        .await?;
    let names: Vec<String> = rows
        .iter()
        .map(|r| r.try_get::<String>("table_name"))
        .collect::<laravel::Result<_>>()?;
    for table in ["reviews", "review_queue_jobs", "users", "sessions"] {
        assert!(names.iter().any(|n| n == table), "missing table {table}: {names:?}");
    }

    let cols = db::query!("SELECT column_name FROM information_schema.columns WHERE table_name = 'users'")
        .select()
        .await?;
    let col_names: Vec<String> = cols
        .iter()
        .map(|r| r.try_get::<String>("column_name"))
        .collect::<laravel::Result<_>>()?;
    for col in ["email", "role", "email_verified_at"] {
        assert!(col_names.iter().any(|n| n == col), "missing users.{col}: {col_names:?}");
    }
    assert!(!col_names.iter().any(|n| n == "emailVerified"));

    let cols = db::query!("SELECT column_name FROM information_schema.columns WHERE table_name = 'review_queue_jobs'")
        .select()
        .await?;
    let col_names: Vec<String> = cols
        .iter()
        .map(|r| r.try_get::<String>("column_name"))
        .collect::<laravel::Result<_>>()?;
    assert!(col_names.iter().any(|n| n == "head_sha"));
    assert!(!col_names.iter().any(|n| n == "headSha"));
    Ok(())
}

fn callback_url(code: &str) -> Url {
    Url::parse(&format!("https://pr-agent.example/setup/callback?code={code}")).unwrap()
}

#[laravel::test]
async fn setup_callback_posts_to_conversion_endpoint_and_stores_credentials(_app: Application) -> laravel::Result<()> {
    let stub = HttpStub::start(|_req| {
        StubResponse::json(
            201,
            json!({
                "id": 12345,
                "pem": "-----BEGIN RSA PRIVATE KEY-----",
                "webhook_secret": "whsec",
                "slug": "pr-agent"
            }),
        )
    });
    let dir = tmp_dir("setup-success");
    let (status, body) = setup_callback(
        &callback_url("one-time-code"),
        &dir.to_string_lossy(),
        false,
        &stub.base_url,
    )
    .await;
    let requests = stub.requests();
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/app-manifests/one-time-code/conversions");
    assert_eq!(requests[0].header("Accept"), Some("application/vnd.github+json"));
    assert_eq!(status, 200);
    assert_eq!(
        body,
        json!({
            "status": "success",
            "app_id": 12345,
            "slug": "pr-agent",
            "key_written": dir.join("private-key.pem").to_string_lossy()
        })
    );
    let written: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("credentials_callback.json")).unwrap()).unwrap();
    assert_eq!(
        written,
        json!({
            "app_id": 12345,
            "pem": "-----BEGIN RSA PRIVATE KEY-----",
            "webhook_secret": "whsec",
            "slug": "pr-agent"
        })
    );
    for name in ["credentials_callback.json", "private-key.pem"] {
        let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{name} mode");
    }
    assert_eq!(
        fs::read_to_string(dir.join("private-key.pem")).unwrap(),
        "-----BEGIN RSA PRIVATE KEY-----"
    );
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[laravel::test]
async fn setup_callback_refuses_existing_credentials_without_overwrite(_app: Application) -> laravel::Result<()> {
    let dir = tmp_dir("setup-conflict");
    fs::write(dir.join("private-key.pem"), "old").unwrap();
    let stub = HttpStub::start(|_req| StubResponse::json(201, json!({})));
    let (status, body) = setup_callback(&callback_url("code"), &dir.to_string_lossy(), false, &stub.base_url).await;
    assert_eq!(status, 409);
    assert_eq!(body["status"], "error");
    assert!(stub.requests().is_empty());
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[laravel::test]
async fn setup_callback_restricts_existing_files_when_overwriting(_app: Application) -> laravel::Result<()> {
    let dir = tmp_dir("setup-overwrite");
    for name in ["credentials_callback.json", "private-key.pem"] {
        fs::write(dir.join(name), "old").unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o644)).unwrap();
    }
    let stub = HttpStub::start(|_req| StubResponse::json(201, json!({ "id": 12345, "pem": "new-key" })));
    let (status, _) = setup_callback(&callback_url("code"), &dir.to_string_lossy(), true, &stub.base_url).await;
    assert_eq!(status, 200);
    for name in ["credentials_callback.json", "private-key.pem"] {
        let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{name} mode");
    }
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[laravel::test]
async fn setup_callback_201_without_private_key_is_error(_app: Application) -> laravel::Result<()> {
    let dir = tmp_dir("setup-incomplete");
    let stub = HttpStub::start(|_req| StubResponse::json(201, json!({ "id": 12345, "slug": "pr-agent" })));
    let (status, body) = setup_callback(&callback_url("code"), &dir.to_string_lossy(), false, &stub.base_url).await;
    assert_eq!(status, 502);
    assert_eq!(body["status"], "error");
    assert!(!dir.join("credentials_callback.json").exists());
    assert!(!dir.join("private-key.pem").exists());
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[laravel::test]
async fn setup_callback_non_201_is_error(_app: Application) -> laravel::Result<()> {
    let dir = tmp_dir("setup-404");
    let stub = HttpStub::start(|_req| StubResponse::text(404, "Not Found"));
    let (status, body) = setup_callback(&callback_url("expired"), &dir.to_string_lossy(), false, &stub.base_url).await;
    assert_eq!(status, 502);
    assert_eq!(body["status"], "error");
    assert!(!dir.join("credentials_callback.json").exists());
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[laravel::test]
async fn setup_callback_missing_code_is_400_and_makes_no_request(_app: Application) -> laravel::Result<()> {
    let dir = tmp_dir("setup-nocode");
    let stub = HttpStub::start(|_req| StubResponse::json(201, json!({})));
    let url = Url::parse("https://x/setup/callback").unwrap();
    let (status, _) = setup_callback(&url, &dir.to_string_lossy(), false, &stub.base_url).await;
    assert_eq!(status, 400);
    assert!(stub.requests().is_empty());
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
