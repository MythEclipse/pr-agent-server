use laravel::auth::Auth;
use laravel::container::Inject;
use laravel::http::{StatusCode, header};
use laravel::prelude::*;
use serde_json::json;

use crate::config::PrAgentConfig;
use crate::models::User;
use crate::services::analytics;

/// `ANY /api/metrics` — Prometheus text exposition.
pub async fn metrics(cfg: Inject<PrAgentConfig>) -> Response {
    let body = analytics::generate_metrics(&cfg.analytics_dir);
    (
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}

/// `ANY /api/analytics` — JSON summary. Allowed for a caller presenting the
/// configured bearer token or an authenticated admin session.
pub async fn analytics_summary(
    cfg: Inject<PrAgentConfig>,
    auth: Auth<User>,
    request: Request,
) -> laravel::Result<Response> {
    let token_ok = !cfg.analytics_token.is_empty()
        && request
            .header("authorization")
            .map(|v| v == format!("Bearer {}", cfg.analytics_token))
            .unwrap_or(false);
    if !token_ok {
        let is_admin = auth.user().await?.map(|user| user.is_admin()).unwrap_or(false);
        if !is_admin {
            return Ok((StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" }))).into_response());
        }
    }
    Ok(Json(analytics::analytics_summary(&cfg.analytics_dir)).into_response())
}
