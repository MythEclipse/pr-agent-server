use std::sync::LazyLock;

use laravel::container::Inject;
use laravel::http::StatusCode;
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::config::PrAgentConfig;

/// `POST /api/v1/github_webhooks` and `POST /` — GitHub PR webhook.
pub async fn github_webhook(cfg: Inject<PrAgentConfig>, request: Request) -> Response {
    let body = request
        .content()
        .map(|c| String::from_utf8_lossy(&c[..]).to_string())
        .unwrap_or_default();
    let signature = request.header("x-hub-signature-256").map(str::to_string);
    let event = request.header("x-github-event").unwrap_or("").to_string();
    let (status, value) = handle_webhook(&cfg, &body, signature.as_deref(), &event).await;
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json::<Value>(value)).into_response()
}

fn verify_signature(secret: &str, body: &str, signature_header: Option<&str>) -> bool {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    use subtle::ConstantTimeEq;

    let Some(signature) = signature_header else {
        return false;
    };
    static SIG_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)^sha256=[0-9a-f]{64}$").unwrap());
    let valid_format = SIG_RE.is_match(signature);
    if secret.is_empty() || !valid_format {
        return false;
    }
    let sig_hex = &signature[7..];
    let Ok(sig_bytes) = hex::decode(sig_hex) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body.as_bytes());
    let expected = mac.finalize().into_bytes();
    sig_bytes.len() == expected.len() && bool::from(sig_bytes.ct_eq(&expected))
}

/// Verify the HMAC, filter to actionable pull_request deliveries, enqueue.
/// Returns the legacy `(status, body)` pair verbatim.
pub async fn handle_webhook(
    cfg: &PrAgentConfig,
    body: &str,
    signature_header: Option<&str>,
    event: &str,
) -> (u16, Value) {
    if signature_header.is_none() {
        return (403, json!({ "error": "missing signature" }));
    }
    if !verify_signature(&cfg.webhook_secret, body, signature_header) {
        return (403, json!({ "error": "invalid signature" }));
    }
    if event != "pull_request" {
        return (200, json!({ "ok": true, "ignored": true }));
    }

    let payload: Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => return (400, json!({ "error": "invalid JSON" })),
    };
    let Some(payload_obj) = payload.as_object() else {
        return (400, json!({ "error": "invalid payload" }));
    };
    // zod validation of the fields the handler reads
    if let Some(action) = payload_obj.get("action")
        && !action.is_string()
        && !action.is_null()
    {
        return (400, json!({ "error": "invalid payload" }));
    }
    let pr = match payload_obj.get("pull_request") {
        None | Some(Value::Null) => None,
        Some(Value::Object(pr)) => {
            if let Some(number) = pr.get("number") {
                let ok = number.as_i64().map(|n| n > 0).unwrap_or(false);
                if !ok {
                    return (400, json!({ "error": "invalid payload" }));
                }
            }
            for key in ["state", "url"] {
                if let Some(v) = pr.get(key)
                    && !v.is_string()
                    && !v.is_null()
                {
                    return (400, json!({ "error": "invalid payload" }));
                }
            }
            if let Some(draft) = pr.get("draft")
                && !draft.is_boolean()
                && !draft.is_null()
            {
                return (400, json!({ "error": "invalid payload" }));
            }
            if let Some(head) = pr.get("head") {
                if !head.is_object() && !head.is_null() {
                    return (400, json!({ "error": "invalid payload" }));
                }
                if let Some(sha) = head.get("sha")
                    && !sha.is_string()
                    && !sha.is_null()
                {
                    return (400, json!({ "error": "invalid payload" }));
                }
            }
            Some(pr)
        }
        _ => return (400, json!({ "error": "invalid payload" })),
    };

    let action = payload_obj.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let Some(pr) = pr else {
        return (200, json!({ "ok": true, "ignored": true }));
    };
    let pr_number = pr.get("number").and_then(|v| v.as_i64()).unwrap_or(0);
    let state = pr.get("state").and_then(|v| v.as_str()).unwrap_or("");
    let merged = pr.get("merged").and_then(|v| v.as_bool()).unwrap_or(false);
    let draft = pr.get("draft").and_then(|v| v.as_bool()).unwrap_or(false);

    let mut owner = String::new();
    let mut repo = String::new();
    if let Some(url) = pr.get("url").and_then(|v| v.as_str())
        && let Some(caps) = {
            static URL_RE: LazyLock<regex::Regex> =
                LazyLock::new(|| regex::Regex::new(r"/repos/([^/]+)/([^/]+)/pulls/").unwrap());
            URL_RE.captures(url)
        }
    {
        owner = caps[1].to_string();
        repo = caps[2].to_string();
    }

    // The mirror account is never reviewed: the App is installed on both
    // accounts, so a webhook from the mirror must be ignored here.
    if !owner.is_empty() && !crate::support::owner_scope::owner_allowed(&owner) {
        return (
            200,
            json!({ "ok": true, "ignored": true, "error": "repo owner not in PR_AGENT_ALLOWED_OWNERS" }),
        );
    }

    let is_private = payload_obj
        .get("repository")
        .and_then(|r| r.get("private"))
        .or_else(|| {
            pr.get("base")
                .and_then(|b| b.get("repo"))
                .and_then(|r| r.get("private"))
        })
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if is_private {
        return (
            200,
            json!({ "ok": true, "ignored": true, "error": "private repo skipped" }),
        );
    }

    if action == "closed" || merged || state == "closed" {
        if pr_number > 0 && !owner.is_empty() && !repo.is_empty() && laravel::context::Context::current().is_some() {
            match crate::services::queue::cancel(&owner, &repo, pr_number as i32).await {
                Ok(true) => {
                    tracing::info!(
                        owner,
                        repo,
                        pr = pr_number,
                        action,
                        "cancelled queued review for closed/merged PR"
                    );
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::debug!(%err, owner, repo, pr = pr_number, "could not cancel queued review");
                }
            }
            let cancelled_reviews =
                crate::services::review_history::cancel_queued(&owner, &repo, pr_number as i32).await;
            if cancelled_reviews > 0 {
                tracing::info!(
                    owner,
                    repo,
                    pr = pr_number,
                    cancelled_reviews,
                    "marked queued review history row(s) skipped for closed/merged PR"
                );
            }
        }
        return (200, json!({ "ok": true, "ignored": true }));
    }

    let reviewable = ["opened", "reopened", "synchronize", "ready_for_review"];
    if !action.is_empty() && !reviewable.contains(&action) {
        return (200, json!({ "ok": true, "ignored": true }));
    }
    if pr_number <= 0 || state != "open" || draft {
        return (200, json!({ "ok": true, "ignored": true }));
    }
    if owner.is_empty() || repo.is_empty() {
        return (200, json!({ "ok": true, "ignored": true, "error": "no repo" }));
    }

    let head_sha = pr
        .get("head")
        .and_then(|h| h.get("sha"))
        .and_then(|s| s.as_str())
        .map(str::to_string);

    let result = crate::services::queue::enqueue(&owner, &repo, pr_number as i32, head_sha.as_deref()).await;
    let verdict = match result {
        Ok(result) => result,
        Err(err) => {
            tracing::error!(%err, owner, repo, pr = pr_number, "webhook enqueue failed");
            return (500, json!({ "error": "enqueue failed" }));
        }
    };
    if !verdict.deduped
        && crate::services::review_history::insert_queued(&owner, &repo, pr_number as i32, "review")
            .await
            .is_none()
    {
        tracing::warn!(owner, repo, pr = pr_number, "failed to record queued review");
    }
    (200, json!({ "ok": true, "triggered": true }))
}
