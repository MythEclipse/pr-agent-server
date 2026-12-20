use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use serde_json::json;
use sha2::Sha256;

use super::ops_webhook::ops_webhook_url;

/// Default local notify endpoint.
pub const PR_AGENT_NOTIFY_URL: &str = "http://127.0.0.1:4023/api/v1/notify_review";
const WEBHOOK_TIMEOUT_MS: u64 = 15_000;
const NOTIFY_TIMEOUT_MS: u64 = 5_000;
const MAX_DESCRIPTION: usize = 4000;
const MAX_SUMMARY: usize = 500;
pub const DEFAULT_COLOR: u32 = 0x5865f2;

/// Post an embed to the ops webhook. True only for HTTP 200/204.
pub async fn post_discord_ops(title: &str, lines: &[String], color: u32) -> bool {
    let url = ops_webhook_url();
    if url.is_empty() {
        return false;
    }
    let description: String = lines.join("\n").chars().take(MAX_DESCRIPTION).collect();
    let body = json!({
        "username": "PR-Agent Ops",
        "embeds": [{ "title": title, "description": description, "color": color }],
    });
    match laravel::http::client::post(&url)
        .header("content-type", "application/json")
        .timeout(Duration::from_millis(WEBHOOK_TIMEOUT_MS))
        .json(body)
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            status == 200 || status == 204
        }
        Err(_) => false,
    }
}

/// Fire-and-forget signed notification to the local server.
pub async fn notify_review(repo: &str, pr: i64, status: &str, summary: &str, score: &str, url: &str) {
    let notify_url = std::env::var("PR_AGENT_NOTIFY_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| PR_AGENT_NOTIFY_URL.to_string());
    let secret = std::env::var("PR_AGENT_WEBHOOK_SECRET")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("GITHUB_WEBHOOK_SECRET").ok().filter(|v| !v.is_empty()))
        .unwrap_or_default();
    if secret.is_empty() {
        return;
    }
    let summary: String = summary.chars().take(MAX_SUMMARY).collect();
    let body = json!({
        "repo": repo,
        "pr": pr,
        "status": status,
        "summary": summary,
        "score": score,
        "url": url,
    })
    .to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(b"notify_review\n");
    mac.update(body.as_bytes());
    let signature = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let _ = laravel::http::client::post(&notify_url)
        .header("content-type", "application/json")
        .header("x-pr-agent-signature-256", signature)
        .timeout(Duration::from_millis(NOTIFY_TIMEOUT_MS))
        .body(body, "application/json")
        .await;
}
