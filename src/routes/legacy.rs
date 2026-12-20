use laravel::prelude::*;

use crate::http::handlers::{docs, health, metrics, notify, setup, webhooks};

/// Legacy HTTP contract routes, mounted without session/CSRF and without an
/// `/api` prefix so the exact paths from the TypeScript server survive:
/// `/health`, `/setup/callback`, `/api/v1/github_webhooks`, `/`,
/// `/api/v1/notify_review`, `/api/metrics`, `/api/docs`.
pub fn routes(route: &mut Router) {
    route.any("/health", health::health);
    route.any("/setup/callback", setup::callback);
    route.post("/api/v1/github_webhooks", webhooks::github_webhook);
    route.post("/", webhooks::github_webhook);
    route.any("/api/v1/notify_review", notify::notify_review);
    route.any("/api/metrics", metrics::metrics);
    route.any("/api/docs", docs::page);
    route.any("/api/docs/spec", docs::spec);
    route.any("/api/docs/{*path}", docs::page);
}
