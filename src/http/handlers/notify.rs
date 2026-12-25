use std::sync::LazyLock;

use laravel::container::Inject;
use laravel::http::StatusCode;
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::config::PrAgentConfig;

/// `ANY /api/v1/notify_review` — loopback notification from the worker, signed
/// with `x-pr-agent-signature-256: sha256=HMAC(webhook_secret, "notify_review\n" + raw)`.
pub async fn notify_review(cfg: Inject<PrAgentConfig>, request: Request) -> Response {
    if request.method() != laravel::http::Method::POST {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(json!({ "ok": false, "error": "method not allowed" })),
        )
            .into_response();
    }
    let raw = request
        .content()
        .map(|c| String::from_utf8_lossy(&c[..]).to_string())
        .unwrap_or_default();
    let signature = request.header("x-pr-agent-signature-256").unwrap_or("");
    if !verify_notify_signature(&cfg.webhook_secret, &raw, signature) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "invalid notification signature" })),
        )
            .into_response();
    }
    let body: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let repo = body.get("repo").and_then(|v| v.as_str()).unwrap_or("");
    let pr_num = match body.get("pr") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    };
    let status = body
        .get("status")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("done");
    let summary = js_string(body.get("summary"));
    let score = js_string(body.get("score"));
    let url = js_string(body.get("url"));
    let status_label = match status {
        "done" => "Completed",
        "failed" => "Failed",
        "retry" => "Retry pending",
        "skipped" => "Skipped",
        other => other,
    };
    let mut content = format!("PR {repo}#{pr_num} — {status_label}");
    if !score.is_empty() {
        content.push_str(&format!(" · score {score}"));
    }
    content.push_str(&format!("\n{summary}\n{url}"));
    if !cfg.discord_webhook_url.is_empty() {
        let webhook = cfg.discord_webhook_url.clone();
        laravel::task::spawn(async move {
            crate::services::notify::send_discord(&webhook, &content, None).await;
        });
    } else {
        tracing::info!(repo, pr = %pr_num, status, score, url, "notify");
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

fn js_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn verify_notify_signature(secret: &str, raw: &str, signature: &str) -> bool {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    use subtle::ConstantTimeEq;

    static SIG_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^sha256=[0-9a-f]{64}$").unwrap());
    if secret.is_empty() || !SIG_RE.is_match(signature) {
        return false;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(b"notify_review\n");
    mac.update(raw.as_bytes());
    let expected_hex = hex::encode(mac.finalize().into_bytes());
    let expected = format!("sha256={expected_hex}");
    signature.as_bytes().ct_eq(expected.as_bytes()).into()
}
