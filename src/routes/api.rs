use laravel::prelude::*;
use serde_json::json;

pub fn routes(route: &mut Router) {
    route.get("/version", async || Json(json!({ "laravel": laravel::VERSION })));

    // Unknown /api/* paths must keep the legacy JSON envelope rather than the
    // framework's default 404 page (the SPA/CLI probes depend on it).
    route.fallback(async || {
        (
            laravel::http::StatusCode::NOT_FOUND,
            Json(json!({ "error": "not found" })),
        )
            .into_response()
    });
}
