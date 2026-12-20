use laravel::auth::{Auth, Authenticated};
use laravel::container::Inject;
use laravel::inertia::{self, Page, props};
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::config::PrAgentConfig;
use crate::models::User;
use crate::services::queue;
use crate::services::review_history::{self, ReviewFilter, StatusCounts};

#[laravel::query]
pub struct ReviewListQuery {
    pub owner: Option<String>,
    pub repo: Option<String>,
    pub pr: Option<i32>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

const STATUSES: [&str; 4] = ["queued", "running", "success", "failed"];
const KINDS: [&str; 3] = ["review", "describe", "improve"];

fn to_filter(query: &ReviewListQuery) -> laravel::Result<ReviewFilter> {
    if let Some(status) = &query.status {
        if !STATUSES.contains(&status.as_str()) {
            laravel::abort!(400, "invalid status");
        }
    }
    if let Some(kind) = &query.kind {
        if !KINDS.contains(&kind.as_str()) {
            laravel::abort!(400, "invalid kind");
        }
    }
    Ok(ReviewFilter {
        owner: query.owner.clone(),
        repo: query.repo.clone(),
        pr: query.pr,
        status: query.status.clone(),
        kind: query.kind.clone(),
        limit: query.limit,
        offset: query.offset,
    })
}

/// `GET /` — send signed-in users to the reviews dashboard.
pub async fn home() -> Redirect {
    Redirect::to("/reviews")
}

/// `GET /reviews` — review history dashboard.
pub async fn index(_auth: Auth<User>, Query(query): Query<ReviewListQuery>) -> laravel::Result<Page> {
    let mut filter = to_filter(&query)?;
    filter.limit = filter.limit.or(Some(25));
    let page = review_history::list_reviews(&filter).await?;
    let counts = review_history::count_by_status().await?;
    let queue_stats = queue::stats().await?;
    Ok(inertia::render(
        "reviews/index",
        props! {
            rows => page.rows,
            total => page.total,
            counts => counts,
            queue => queue_stats,
            filters => json!({
                "owner": query.owner,
                "repo": query.repo,
                "pr": query.pr,
                "status": query.status,
                "kind": query.kind,
                "limit": query.limit,
                "offset": query.offset,
            }),
        },
    ))
}

/// `GET /reviews/{id}` — one review, full markdown and metadata.
pub async fn show(_auth: Auth<User>, Params(id): Params<i64>) -> laravel::Result<Page> {
    let review = match review_history::get_review(id).await? {
        Some(review) => review,
        None => laravel::abort!(404, "no review with id {}", id),
    };
    Ok(inertia::render("reviews/show", props! { review }))
}

/// `GET /api/v1/me` — current session identity.
pub async fn me(auth: Auth<User>) -> laravel::Result<Json<Value>> {
    let user = auth.user().await?;
    Ok(Json(match user {
        Some(user) => json!({
            "userId": user.id,
            "email": user.email,
            "name": user.name,
            "role": user.role,
        }),
        None => json!({ "userId": null, "email": null, "name": null, "role": null }),
    }))
}

/// `GET /api/v1/reviews` — JSON review history.
pub async fn list_json(_auth: Auth<User>, Query(query): Query<ReviewListQuery>) -> laravel::Result<Json<Value>> {
    let filter = to_filter(&query)?;
    let page = review_history::list_reviews(&filter).await?;
    Ok(Json(serde_json::to_value(page).unwrap_or(Value::Null)))
}

/// `GET /api/v1/reviews/{id}` — JSON single review.
pub async fn get_json(_auth: Auth<User>, Params(id): Params<i64>) -> laravel::Result<Json<Value>> {
    let review = match review_history::get_review(id).await? {
        Some(review) => review,
        None => laravel::abort!(404, "no review with id {}", id),
    };
    Ok(Json(serde_json::to_value(review).unwrap_or(Value::Null)))
}

/// `GET /api/v1/reviews/counts` — per-status counters.
pub async fn counts_json(_auth: Auth<User>) -> laravel::Result<Json<StatusCounts>> {
    Ok(Json(review_history::count_by_status().await?))
}

/// `GET /api/v1/queue/stats` — queue counters.
pub async fn queue_stats_json(_auth: Auth<User>) -> laravel::Result<Json<queue::QueueStats>> {
    Ok(Json(queue::stats().await?))
}

/// Unused helper kept for route identity compatibility with `Authenticated`.
#[allow(dead_code)]
pub async fn require_user(_user: Authenticated<User>) {}
