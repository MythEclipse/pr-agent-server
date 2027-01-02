use laravel::db;
use serde::Serialize;

use crate::models::ReviewQueueJob;

#[derive(Debug, Clone, Serialize, Default)]
pub struct QueueStats {
    pub pending: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
}

#[derive(Debug, Clone)]
pub struct EnqueueResult {
    pub job: ReviewQueueJob,
    pub deduped: bool,
}

const JOB_COLUMNS: &str = "id, key, owner, repo, pr, state, attempts, head_sha, rerun_requested, run_after, last_error, created_at, updated_at";

/// Insert a job, or return the existing one when `key` is already queued or
/// running. Re-arms a failed job and a done job whose head SHA changed.
pub async fn enqueue(owner: &str, repo: &str, pr: i32, head_sha: Option<&str>) -> laravel::Result<EnqueueResult> {
    let key = ReviewQueueJob::queue_key(owner, repo, pr);
    let prior = db::query!("SELECT state, rerun_requested, head_sha FROM review_queue_jobs WHERE key = {key} LIMIT 1")
        .select_one()
        .await?;
    let prior_state: Option<String> = match &prior {
        Some(row) => Some(row.try_get("state")?),
        None => None,
    };
    let prior_rerun: bool = match &prior {
        Some(row) => row.try_get("rerun_requested")?,
        None => false,
    };
    let prior_head: Option<String> = match &prior {
        Some(row) => row.try_get("head_sha")?,
        None => None,
    };

    let row = db::query!(
        r#"INSERT INTO review_queue_jobs (key, owner, repo, pr, state, run_after, head_sha)
        VALUES ({key}, {owner}, {repo}, {pr}, 'pending', now(), {head_sha})
        ON CONFLICT (key) DO UPDATE SET
            state = CASE
                WHEN review_queue_jobs.state = 'failed' THEN 'pending'
                WHEN review_queue_jobs.state = 'done'
                    AND excluded.head_sha IS NOT NULL
                    AND review_queue_jobs.head_sha IS DISTINCT FROM excluded.head_sha THEN 'pending'
                ELSE review_queue_jobs.state
            END,
            last_error = CASE
                WHEN review_queue_jobs.state = 'failed' THEN NULL
                WHEN review_queue_jobs.state = 'done'
                    AND excluded.head_sha IS NOT NULL
                    AND review_queue_jobs.head_sha IS DISTINCT FROM excluded.head_sha THEN NULL
                ELSE review_queue_jobs.last_error
            END,
            run_after = CASE
                WHEN review_queue_jobs.state = 'failed' THEN now()
                WHEN review_queue_jobs.state = 'done'
                    AND excluded.head_sha IS NOT NULL
                    AND review_queue_jobs.head_sha IS DISTINCT FROM excluded.head_sha THEN now()
                WHEN review_queue_jobs.state = 'pending'
                    AND review_queue_jobs.run_after > now() THEN now()
                ELSE review_queue_jobs.run_after
            END,
            head_sha = COALESCE(excluded.head_sha, review_queue_jobs.head_sha),
            attempts = CASE
                WHEN review_queue_jobs.state = 'failed' THEN 0
                WHEN review_queue_jobs.state = 'done'
                    AND excluded.head_sha IS NOT NULL
                    AND review_queue_jobs.head_sha IS DISTINCT FROM excluded.head_sha THEN 0
                ELSE review_queue_jobs.attempts
            END,
            rerun_requested = CASE
                WHEN review_queue_jobs.state = 'failed' THEN false
                WHEN review_queue_jobs.state = 'running'
                    AND (
                        excluded.head_sha IS NULL
                        OR review_queue_jobs.head_sha IS NULL
                        OR review_queue_jobs.head_sha IS DISTINCT FROM excluded.head_sha
                    ) THEN true
                ELSE review_queue_jobs.rerun_requested
            END
        RETURNING id, key, owner, repo, pr, state, attempts, head_sha, rerun_requested, run_after,
            last_error, created_at, updated_at, (xmax::text::bigint) AS xmax"#
    )
    .insert_returning()
    .await?
    .ok_or_else(|| laravel::Error::from(std::io::Error::other("enqueue returned no row")))?;

    let xmax: i64 = row.try_get("xmax")?;
    let job = <ReviewQueueJob as db::FromRow>::from_row(&row)?;
    if xmax == 0 {
        return Ok(EnqueueResult { job, deduped: false });
    }

    let re_armed = prior_state
        .as_deref()
        .map(|s| s != "pending" && s != "running")
        .unwrap_or(false)
        && job.state == "pending";
    let flagged_rerun = job.rerun_requested
        && !(prior_state.as_deref() == Some("running")
            && prior_rerun
            && (job.head_sha.is_none() || prior_head == job.head_sha));
    Ok(EnqueueResult {
        job,
        deduped: !re_armed && !flagged_rerun,
    })
}

/// Jobs eligible to run now, oldest first, marked `running`.
pub async fn claim_due(limit: i64) -> laravel::Result<Vec<ReviewQueueJob>> {
    db::transaction(async |tx| {
        let due = db::query!(
            tx,
            "SELECT id, key, owner, repo, pr, state, attempts, head_sha, rerun_requested, run_after, last_error, created_at, updated_at
             FROM review_queue_jobs
             WHERE state = 'pending' AND run_after <= now()
             ORDER BY run_after ASC, id ASC
             LIMIT {limit}
             FOR UPDATE SKIP LOCKED"
        )
        .select()
        .await?;
        let ids: Vec<i64> = due
            .iter()
            .map(|row| row.try_get::<i64>("id"))
            .collect::<laravel::Result<Vec<_>>>()?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let claimed = db::query!(
            tx,
            "UPDATE review_queue_jobs
             SET state = 'running', updated_at = now(), attempts = attempts + 1
             WHERE id IN ({...ids})
             RETURNING id, key, owner, repo, pr, state, attempts, head_sha, rerun_requested, run_after, last_error, created_at, updated_at"
        )
        .update_returning_all_as::<ReviewQueueJob>()
        .await?;
        Ok(claimed)
    })
    .await
}

/// Move a job to a terminal state, recording any error. Resolves a coalesced
/// rerun request on success; keeps the flag on failure.
pub async fn complete(key: &str, error: Option<&str>) -> laravel::Result<bool> {
    let key = key.to_string();
    let error = error.map(str::to_string);
    db::transaction(async |tx| {
        let current = db::query!(
            tx,
            "SELECT rerun_requested, state FROM review_queue_jobs WHERE key = {key} FOR UPDATE LIMIT 1"
        )
        .select_one()
        .await?;
        let current_rerun = match &current {
            Some(row) => row.try_get::<bool>("rerun_requested")?,
            None => false,
        };
        let current_state: String = match &current {
            Some(row) => row.try_get("state")?,
            None => String::new(),
        };
        let rerun = current_rerun && error.is_none() && (current_state == "pending" || current_state == "running");
        let new_state = if error.is_some() {
            "failed"
        } else if rerun {
            "pending"
        } else {
            "done"
        };
        let rerun_flag = if error.is_some() { current_rerun } else { false };
        if rerun {
            db::query!(
                tx,
                "UPDATE review_queue_jobs
                 SET state = {new_state}, last_error = {error}, rerun_requested = {rerun_flag},
                     run_after = now(), updated_at = now()
                 WHERE key = {key}"
            )
            .update()
            .await?;
        } else {
            db::query!(
                tx,
                "UPDATE review_queue_jobs
                 SET state = {new_state}, last_error = {error}, rerun_requested = {rerun_flag},
                     updated_at = now()
                 WHERE key = {key}"
            )
            .update()
            .await?;
        }
        Ok(rerun)
    })
    .await
}

/// Return a `running` job back to `pending` after `delay_secs`, releasing the
/// concurrency slot immediately. When `count_attempt` is false, restores the
/// attempt counter so waiting for CI does not consume retry attempts. If a new
/// delivery set `rerun_requested` while this job was running, re-check now.
pub async fn defer(key: &str, delay_secs: i64, count_attempt: bool) -> laravel::Result<bool> {
    let delay_secs = delay_secs.max(1);
    let rows = db::query!(
        "UPDATE review_queue_jobs
         SET state = 'pending',
             attempts = CASE WHEN {count_attempt} THEN attempts ELSE GREATEST(attempts - 1, 0) END,
             run_after = CASE
                 WHEN rerun_requested THEN now()
                 ELSE now() + ({delay_secs} * interval '1 second')
             END,
             rerun_requested = false,
             updated_at = now()
         WHERE key = {key} AND state = 'running'
         RETURNING id"
    )
    .update_returning_all()
    .await?;
    Ok(!rows.is_empty())
}

/// Cancel queued work for a PR that has been closed or merged: pending jobs
/// become `done`, and running jobs have `rerun_requested` cleared so they do
/// not re-run after finishing.
pub async fn cancel(owner: &str, repo: &str, pr: i32) -> laravel::Result<bool> {
    let key = ReviewQueueJob::queue_key(owner, repo, pr);
    let rows = db::query!(
        "UPDATE review_queue_jobs
         SET state = CASE WHEN state = 'pending' THEN 'done' ELSE state END,
             rerun_requested = false,
             last_error = CASE WHEN state = 'pending' THEN NULL ELSE last_error END,
             updated_at = now()
         WHERE key = {key} AND (state = 'pending' OR (state = 'running' AND rerun_requested = true))
         RETURNING id"
    )
    .update_returning_all()
    .await?;
    Ok(!rows.is_empty())
}

/// Re-queue every job left `running` by a crash (at-least-once).
pub async fn requeue_interrupted() -> laravel::Result<usize> {
    let rows = db::query!(
        "UPDATE review_queue_jobs SET state = 'pending', updated_at = now()
         WHERE state = 'running' RETURNING id"
    )
    .update_returning_all()
    .await?;
    Ok(rows.len())
}

/// Re-arm recent failures, bounded by attempt count and age.
pub async fn requeue_failed(max_attempts: i64, within_ms: i64) -> laravel::Result<usize> {
    let rows = db::query!(
        "UPDATE review_queue_jobs
         SET state = 'pending',
             rerun_requested = false,
             attempts = CASE WHEN attempts >= {max_attempts} THEN 0 ELSE attempts END,
             run_after = now(),
             updated_at = now()
         WHERE state = 'failed'
           AND (attempts < {max_attempts} OR rerun_requested = true)
           AND updated_at >= now() - ({within_ms} * interval '1 millisecond')
         RETURNING id"
    )
    .update_returning_all()
    .await?;
    Ok(rows.len())
}

pub async fn stats() -> laravel::Result<QueueStats> {
    let rows = db::query!("SELECT state, count(*)::bigint AS value FROM review_queue_jobs GROUP BY state")
        .select()
        .await?;
    let mut out = QueueStats::default();
    for row in rows {
        let state: String = row.try_get("state")?;
        let value: i64 = row.try_get("value")?;
        match state.as_str() {
            "pending" => out.pending = value,
            "running" => out.running = value,
            "done" => out.done = value,
            "failed" => out.failed = value,
            _ => {}
        }
    }
    Ok(out)
}

#[allow(dead_code)]
pub const JOB_SELECT: &str = JOB_COLUMNS;
