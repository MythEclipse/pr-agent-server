use laravel::db::{self, col};
use serde::Serialize;

use crate::models::Review;

#[derive(Debug, Clone, Default, Serialize)]
pub struct StatusCounts {
    pub queued: i64,
    pub running: i64,
    pub success: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewPage {
    pub rows: Vec<Review>,
    pub total: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ReviewFilter {
    pub owner: Option<String>,
    pub repo: Option<String>,
    pub pr: Option<i32>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

/// Insert the `queued` row for a delivery that created work. Never fails the
/// caller: history is bookkeeping.
pub async fn insert_queued(owner: &str, repo: &str, pr: i32, kind: &str) -> Option<i64> {
    let result = db::query!(
        "INSERT INTO reviews (owner, repo, pr, kind, status, started_at)
         VALUES ({owner}, {repo}, {pr}, {kind}, 'queued', NULL)
         RETURNING id"
    )
    .insert_returning_id()
    .await;
    match result {
        Ok(id) => id,
        Err(err) => {
            tracing::error!(%err, "failed to queue review row");
            None
        }
    }
}

/// Mark the review RUNNING: flip the newest queued row for this PR, or insert
/// a running row when there is none.
pub async fn start(owner: &str, repo: &str, pr: i32, kind: &str) -> Option<i64> {
    let flipped = db::query!(
        "UPDATE reviews SET status = 'running', started_at = now(), updated_at = now()
         WHERE id = (
             SELECT id FROM reviews
             WHERE owner = {owner} AND repo = {repo} AND pr = {pr} AND status = 'queued'
             ORDER BY id DESC LIMIT 1
         )
         RETURNING id"
    )
    .update_returning()
    .await;
    match flipped {
        Ok(Some(row)) => match row.try_get::<i64>("id") {
            Ok(id) => return Some(id),
            Err(err) => {
                tracing::error!(%err, "failed to read running review id");
                return None;
            }
        },
        Ok(None) => {}
        Err(err) => {
            tracing::error!(%err, "failed to mark review running");
            return None;
        }
    }
    match db::query!(
        "INSERT INTO reviews (owner, repo, pr, kind, status, started_at)
         VALUES ({owner}, {repo}, {pr}, {kind}, 'running', now())
         RETURNING id"
    )
    .insert_returning_id()
    .await
    {
        Ok(id) => id,
        Err(err) => {
            tracing::error!(%err, "failed to insert running review row");
            None
        }
    }
}

pub struct FinishInput<'a> {
    pub status: &'a str,
    pub model: Option<&'a str>,
    pub served_model: Option<&'a str>,
    pub markdown: Option<&'a str>,
    pub score: Option<&'a str>,
    pub error: Option<&'a str>,
    pub head_sha: Option<&'a str>,
}

/// Move `id` to its terminal state. Swallows and reports errors so history
/// bookkeeping never fails the review it describes.
pub async fn finish(id: Option<i64>, input: FinishInput<'_>) {
    let Some(id) = id else {
        return;
    };
    let result = db::query!(
        "UPDATE reviews
         SET status = {input.status}, model = {input.model}, served_model = {input.served_model},
             markdown = {input.markdown}, score = {input.score}, error = {input.error},
             head_sha = {input.head_sha}, finished_at = now(), updated_at = now()
         WHERE id = {id}"
    )
    .update()
    .await;
    if let Err(err) = result {
        tracing::error!(%err, id, "failed to record finished review");
    }
}

/// Close any still-queued review rows for a PR that was closed or merged
/// before execution started so they do not stay stuck in `queued`.
pub async fn cancel_queued(owner: &str, repo: &str, pr: i32) -> usize {
    let result = db::query!(
        "UPDATE reviews
         SET status = 'success',
             markdown = 'Skipped: PR was merged or closed before review started.',
             finished_at = now(),
             updated_at = now()
         WHERE owner = {owner} AND repo = {repo} AND pr = {pr} AND status = 'queued'
         RETURNING id"
    )
    .update_returning_all()
    .await;
    match result {
        Ok(rows) => rows.len(),
        Err(err) => {
            tracing::error!(%err, owner, repo, pr, "failed to cancel queued review rows");
            0
        }
    }
}

/// Close `queued` review rows whose queue job is no longer active (`done` with
/// no rerun requested, or missing) after a short grace window so missed/raced
/// close webhooks or deploys can never leave rows stuck in `queued` forever.
pub async fn reconcile_orphaned_queued() -> usize {
    let result = db::query!(
        "UPDATE reviews r
         SET status = 'success',
             markdown = 'Skipped: PR was merged or closed before review started.',
             finished_at = now(),
             updated_at = now()
         WHERE r.kind = 'review'
           AND r.status = 'queued'
           AND r.finished_at IS NULL
           AND r.created_at < now() - interval '30 seconds'
           AND NOT EXISTS (
               SELECT 1 FROM review_queue_jobs j
               WHERE j.key = (r.owner || '/' || r.repo || '#' || r.pr::text)
                 AND (j.state IN ('pending', 'running') OR j.rerun_requested = true)
           )
         RETURNING r.id"
    )
    .update_returning_all()
    .await;
    match result {
        Ok(rows) => rows.len(),
        Err(err) => {
            tracing::error!(%err, "failed to reconcile orphaned queued reviews");
            0
        }
    }
}

/// Fail unfinished rows from before `before`, returning how many were healed.
pub async fn mark_interrupted(before: chrono::DateTime<chrono::Utc>, message: &str, statuses: &[&str]) -> usize {
    if statuses.is_empty() {
        return 0;
    }
    let before_ms = before.timestamp_millis();
    let status_strings: Vec<String> = statuses.iter().map(|s| s.to_string()).collect();
    let result = db::query!(
        "UPDATE reviews
         SET status = 'failed', error = {message}, finished_at = now(), updated_at = now()
         WHERE status IN ({...status_strings})
           AND finished_at IS NULL
           AND COALESCE(started_at, created_at) < to_timestamp({before_ms}::double precision / 1000)
         RETURNING id"
    )
    .update_returning_all()
    .await;
    match result {
        Ok(rows) => rows.len(),
        Err(err) => {
            tracing::error!(%err, "failed to mark interrupted reviews");
            0
        }
    }
}

pub async fn count_by_status() -> laravel::Result<StatusCounts> {
    let rows = db::query!("SELECT status, count(*)::bigint AS value FROM reviews GROUP BY status")
        .select()
        .await?;
    let mut out = StatusCounts::default();
    for row in rows {
        let status: String = row.try_get("status")?;
        let value: i64 = row.try_get("value")?;
        match status.as_str() {
            "queued" => out.queued = value,
            "running" => out.running = value,
            "success" => out.success = value,
            "failed" => out.failed = value,
            _ => {}
        }
    }
    Ok(out)
}

pub async fn list_reviews(filter: &ReviewFilter) -> laravel::Result<ReviewPage> {
    let mut query = db::table("reviews");
    if let Some(owner) = &filter.owner {
        query = query.filter(col("owner").eq(owner.as_str()));
    }
    if let Some(repo) = &filter.repo {
        let escaped = repo.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let combined = db::raw!("(owner || '/' || repo) ILIKE {pattern}");
        if repo.contains('/') {
            query = query.filter(combined);
        } else {
            let repo_only = db::raw!("repo ILIKE {pattern}");
            query = query.filter(repo_only | combined);
        }
    }
    if let Some(pr) = filter.pr {
        query = query.filter(col("pr").eq(pr));
    }
    if let Some(status) = &filter.status {
        query = query.filter(col("status").eq(status.as_str()));
    }
    if let Some(kind) = &filter.kind {
        query = query.filter(col("kind").eq(kind.as_str()));
    }

    let limit = filter.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = filter.offset.unwrap_or(0).max(0);
    let total = query.clone().count().await? as i64;
    let rows: Vec<Review> = query
        .order_by(col("created_at").desc())
        .order_by(col("id").desc())
        .limit(limit as u64)
        .offset(offset as u64)
        .get()
        .await?;
    Ok(ReviewPage { rows, total })
}

pub async fn get_review(id: i64) -> laravel::Result<Option<Review>> {
    db::query!("SELECT * FROM reviews WHERE id = {id} LIMIT 1")
        .select_one_as::<Review>()
        .await
}
