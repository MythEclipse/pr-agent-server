use laravel::auth::{Authenticate, RedirectIfAuthenticated};
use laravel::prelude::*;
use serde_json::json;

use crate::http::handlers::{agent_runs, auth, metrics, reviews, social};
use crate::http::middleware::{ensure_allowed_email, require_admin};

pub fn routes(route: &mut Router) {
    route.middleware(RedirectIfAuthenticated).group(|route| {
        route.get("/login", auth::show_login);
        route.post("/login", auth::login);
        route.get("/auth/{provider}/redirect", social::redirect);
        // Keep the legacy better-auth callback path: the Google OAuth client
        // already has it registered (GOOGLE_REDIRECT_URI pins it in prod).
        route.get("/api/auth/callback/{provider}", social::callback);
    });

    // Session-authenticated surface. The allowlist is re-checked per request.
    route.middleware((Authenticate, ensure_allowed_email)).group(|route| {
        route.post("/logout", auth::logout);
        route.get("/", reviews::home);
        route.get("/api/v1/me", reviews::me);
        route.middleware(require_admin).group(|route| {
            route.get("/reviews", reviews::index);
            route.get("/reviews/{id}", reviews::show);
            route.get("/agent", agent_runs::index);
            route.get("/agent/{id}", agent_runs::show);
            route.get("/api/v1/reviews", reviews::list_json);
            route.get("/api/v1/reviews/counts", reviews::counts_json);
            route.get("/api/v1/reviews/{id}", reviews::get_json);
            route.get("/api/v1/queue/stats", reviews::queue_stats_json);
            route.get("/api/v1/agent/runs", agent_runs::list_json);
            route.get("/api/v1/agent/runs/counts", agent_runs::counts_json);
            route.get("/api/v1/agent/runs/{id}", agent_runs::get_json);
        });
    });

    // Analytics accepts a bearer token without a session, or an admin session.
    route.any("/api/analytics", metrics::analytics_summary);

    route.fallback(async || {
        (
            laravel::http::StatusCode::NOT_FOUND,
            Json(json!({ "error": "not found" })),
        )
            .into_response()
    });
}
