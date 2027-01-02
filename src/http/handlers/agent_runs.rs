use laravel::auth::Auth;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::models::User;
use crate::services::agent_history::{self, AgentRunCounts, AgentRunFilter};
use crate::worker::agent;

#[laravel::query]
pub struct AgentRunListQuery {
    pub repo: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

const STATUSES: [&str; 5] = ["running", "success", "failed", "timed_out", "budget_exhausted"];
const KINDS: [&str; 6] = [
    "review",
    "autofix",
    "code_scanning",
    "sync_conflicts",
    "sync_quality",
    "other",
];

fn to_filter(query: &AgentRunListQuery) -> laravel::Result<AgentRunFilter> {
    if let Some(status) = &query.status
        && !STATUSES.contains(&status.as_str())
    {
        laravel::abort!(400, "invalid status");
    }
    if let Some(kind) = &query.kind
        && !KINDS.contains(&kind.as_str())
    {
        laravel::abort!(400, "invalid kind");
    }
    Ok(AgentRunFilter {
        repo: query.repo.clone(),
        status: query.status.clone(),
        kind: query.kind.clone(),
        limit: query.limit,
        offset: query.offset,
    })
}

/// `GET /agent` — internal agent execution dashboard.
pub async fn index(_auth: Auth<User>, Query(query): Query<AgentRunListQuery>) -> laravel::Result<Page> {
    let mut filter = to_filter(&query)?;
    filter.limit = filter.limit.or(Some(25));
    let page = agent_history::list_runs(&filter).await?;
    let counts = agent_history::count_by_status().await?;
    let runtime = agent::runtime_summary();
    Ok(inertia::render(
        "agent/index",
        props! {
            rows => page.rows,
            total => page.total,
            counts => counts,
            runtime => runtime,
            filters => json!({
                "repo": query.repo,
                "status": query.status,
                "kind": query.kind,
                "limit": query.limit,
                "offset": query.offset,
            }),
        },
    ))
}

/// `GET /agent/{id}` — live/historical trace for one internal agent run.
pub async fn show(_auth: Auth<User>, Params(id): Params<i64>) -> laravel::Result<Page> {
    let run = match agent_history::get_run(id).await? {
        Some(run) => run,
        None => laravel::abort!(404, "no agent run with id {}", id),
    };
    let steps = agent_history::list_steps(id).await?;
    Ok(inertia::render("agent/show", props! { run, steps }))
}

/// `GET /api/v1/agent/runs` — JSON list of internal agent runs.
pub async fn list_json(_auth: Auth<User>, Query(query): Query<AgentRunListQuery>) -> laravel::Result<Json<Value>> {
    let filter = to_filter(&query)?;
    let page = agent_history::list_runs(&filter).await?;
    Ok(Json(serde_json::to_value(page).unwrap_or(Value::Null)))
}

/// `GET /api/v1/agent/runs/counts` — per-status counters.
pub async fn counts_json(_auth: Auth<User>) -> laravel::Result<Json<AgentRunCounts>> {
    Ok(Json(agent_history::count_by_status().await?))
}

/// `GET /api/v1/agent/runs/{id}` — JSON run metadata and ordered step trace.
pub async fn get_json(_auth: Auth<User>, Params(id): Params<i64>) -> laravel::Result<Json<Value>> {
    let run = match agent_history::get_run(id).await? {
        Some(run) => run,
        None => laravel::abort!(404, "no agent run with id {}", id),
    };
    let steps = agent_history::list_steps(id).await?;
    Ok(Json(json!({ "run": run, "steps": steps })))
}
