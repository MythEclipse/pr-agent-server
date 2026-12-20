use laravel::container::Inject;
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::config::PrAgentConfig;

/// `GET /health` — the single liveness surface (the systemd watchdog and the
/// deploy job poll it). Reports the model actually configured for reviews.
pub async fn health(cfg: Inject<PrAgentConfig>) -> Json<Value> {
    Json(json!({ "status": "ok", "model": cfg.model_review }))
}
