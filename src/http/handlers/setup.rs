use laravel::container::Inject;
use laravel::http::StatusCode;
use laravel::prelude::*;
use serde_json::Value;

use crate::config::PrAgentConfig;

/// `ANY /setup/callback` — GitHub App manifest setup callback.
pub async fn callback(cfg: Inject<PrAgentConfig>, request: Request) -> Response {
    let url = url::Url::parse(&request.full_url())
        .unwrap_or_else(|_| url::Url::parse("http://localhost/setup/callback").expect("static url"));
    let allow_overwrite = std::env::var("PR_AGENT_ALLOW_SETUP_OVERWRITE")
        .map(|v| v == "1")
        .unwrap_or(false);
    let (status, body) =
        crate::services::setup::setup_callback(&url, &cfg.app_dir, allow_overwrite, &cfg.github_base_url).await;
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json::<Value>(body)).into_response()
}
