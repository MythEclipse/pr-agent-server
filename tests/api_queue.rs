use app::models::ReviewQueueJob;
use app::services::queue::{claim_due, complete, defer, enqueue, requeue_interrupted, stats};
use app::services::review_history::{
    FinishInput, ReviewFilter, count_by_status, finish, get_review, insert_queued, list_reviews, start,
};
use laravel::db;
use laravel::testing::prelude::*;
use laravel::time::SignedDuration;
use serde_json::json;

const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn enq(pr: i32, sha: Option<&str>) -> app::services::queue::EnqueueResult {
    enqueue("o", "r", pr, sha).await.unwrap()
}

async fn claimed_prs(limit: i64) -> Vec<i32> {
    claim_due(limit).await.unwrap().into_iter().map(|j| j.pr).collect()
}

fn future_row_ok(job: &ReviewQueueJob) -> bool {
    job.run_after <= laravel::now().timestamp() + SignedDuration::from_secs(1)
}

#[laravel::test]
async fn db_queue_dedupe_and_rerun(_app: Application) -> laravel::Result<()> {
    let first = enq(1, None).await;
    assert!(!first.deduped);
    assert_eq!(first.job.key, "o/r#1");
    assert_eq!(first.job.state, "pending");
    assert_eq!(first.job.attempts, 0);

    let second = enq(1, None).await;
    assert!(second.deduped);
    assert_eq!(second.job.key, "o/r#1");
    assert_eq!(stats().await?.pending, 1);

    let claimed = claim_due(1).await?;
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].state, "running");
    assert_eq!(claimed[0].attempts, 1);
    let again = enq(1, None).await;
    assert!(again.job.rerun_requested);
    assert_eq!(again.job.state, "running");
    assert_eq!(stats().await?.running, 1);
    Ok(())
}

#[laravel::test]
async fn duplicate_delivery_for_same_commit_mid_run_does_not_buy_second_review(
    _app: Application,
) -> laravel::Result<()> {
    enq(40, Some(FIRST)).await;
    claim_due(1).await?;
    let again = enq(40, Some(FIRST)).await;
    assert!(again.deduped);
    assert!(!again.job.rerun_requested);
    let rerun = complete("o/r#40", None).await?;
    assert!(!rerun);
    let s = stats().await?;
    assert_eq!(s.done, 1);
    assert_eq!(s.pending, 0);
    Ok(())
}

#[laravel::test]
async fn push_mid_run_buys_exactly_one_re_review(_app: Application) -> laravel::Result<()> {
    enq(41, Some(FIRST)).await;
    claim_due(1).await?;
    let again = enq(41, Some(SECOND)).await;
    assert!(!again.deduped);
    assert!(again.job.rerun_requested);
    assert_eq!(again.job.head_sha.as_deref(), Some(SECOND));
    assert!(complete("o/r#41", None).await?);
    Ok(())
}

#[laravel::test]
async fn complete_reports_no_rerun_without_midflight_delivery(_app: Application) -> laravel::Result<()> {
    enq(8, None).await;
    let claimed = claim_due(1).await?;
    assert_eq!(claimed[0].state, "running");
    assert!(!complete("o/r#8", None).await?);
    let s = stats().await?;
    assert_eq!(s.done, 1);
    assert_eq!(s.pending, 0);
    Ok(())
}

#[laravel::test]
async fn webhook_mid_review_puts_job_back_on_pending(_app: Application) -> laravel::Result<()> {
    enq(9, None).await;
    claim_due(1).await?;
    let again = enq(9, None).await;
    assert!(!again.deduped);
    assert!(again.job.rerun_requested);
    assert!(complete("o/r#9", None).await?);
    let s = stats().await?;
    assert_eq!(s.pending, 1);
    assert_eq!(s.done, 0);
    let rerun = claim_due(1).await?;
    assert_eq!(rerun[0].attempts, 2);
    Ok(())
}

#[laravel::test]
async fn failed_job_not_rearmed_by_coalesced_rerun(_app: Application) -> laravel::Result<()> {
    enq(10, None).await;
    claim_due(1).await?;
    enq(10, None).await;
    assert!(!complete("o/r#10", Some("boom")).await?);
    let s = stats().await?;
    assert_eq!(s.failed, 1);
    assert_eq!(s.pending, 0);
    Ok(())
}

#[laravel::test]
async fn collapsing_burst_coalesces_into_one_rerun(_app: Application) -> laravel::Result<()> {
    enq(11, None).await;
    claim_due(1).await?;
    for _ in 0..5 {
        enq(11, None).await;
    }
    complete("o/r#11", None).await?;
    assert_eq!(stats().await?.pending, 1);
    Ok(())
}

#[laravel::test]
async fn different_prs_are_different_jobs(_app: Application) -> laravel::Result<()> {
    enq(1, None).await;
    enq(2, None).await;
    assert_eq!(stats().await?.pending, 2);
    Ok(())
}

#[laravel::test]
async fn reenqueueing_failed_job_rearms_it(_app: Application) -> laravel::Result<()> {
    enq(7, None).await;
    let job = claim_due(1).await?.remove(0);
    complete(&job.key, Some("All models failed: boom")).await?;
    assert_eq!(stats().await?.failed, 1);
    let again = enq(7, None).await;
    assert_eq!(again.job.state, "pending");
    assert!(again.job.last_error.is_none());
    assert!(!again.deduped);
    let claimed = claim_due(1).await?;
    assert_eq!(claimed.iter().map(|j| j.pr).collect::<Vec<_>>(), vec![7]);
    assert_eq!(claimed[0].attempts, 1);
    Ok(())
}

#[laravel::test]
async fn reenqueueing_done_job_same_commit_stays_deduped(_app: Application) -> laravel::Result<()> {
    enq(8, Some(FIRST)).await;
    let job = claim_due(1).await?.remove(0);
    complete(&job.key, None).await?;
    assert_eq!(stats().await?.done, 1);
    let again = enq(8, Some(FIRST)).await;
    assert!(again.deduped);
    assert_eq!(again.job.state, "done");
    assert!(claim_due(1).await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn reenqueueing_done_job_new_commit_rearms_it(_app: Application) -> laravel::Result<()> {
    enq(8, Some(FIRST)).await;
    let job = claim_due(1).await?.remove(0);
    complete(&job.key, None).await?;
    let again = enq(8, Some(SECOND)).await;
    assert!(!again.deduped);
    assert_eq!(again.job.state, "pending");
    assert_eq!(again.job.head_sha.as_deref(), Some(SECOND));
    assert!(future_row_ok(&again.job));
    let claimed = claim_due(1).await?;
    assert_eq!(claimed[0].pr, 8);
    assert_eq!(claimed[0].attempts, 1);
    Ok(())
}

#[laravel::test]
async fn row_records_newest_commit_so_next_delivery_is_judged_against_it(_app: Application) -> laravel::Result<()> {
    enq(33, Some(FIRST)).await;
    let first = claim_due(1).await?.remove(0);
    complete(&first.key, None).await?;
    let rearmed = enq(33, Some(SECOND)).await;
    assert_eq!(rearmed.job.head_sha.as_deref(), Some(SECOND));
    let second = claim_due(1).await?.remove(0);
    complete(&second.key, None).await?;
    let third = enq(33, Some("cccccccccccccccccccccccccccccccccccccccc")).await;
    assert!(!third.deduped);
    assert_eq!(third.job.state, "pending");
    assert!(third.job.last_error.is_none());
    Ok(())
}

#[laravel::test]
async fn delivery_without_commit_dedupes_and_keeps_recorded_head(_app: Application) -> laravel::Result<()> {
    enq(34, Some(FIRST)).await;
    let job = claim_due(1).await?.remove(0);
    complete(&job.key, None).await?;
    let again = enq(34, None).await;
    assert!(again.deduped);
    assert_eq!(again.job.state, "done");
    assert_eq!(again.job.head_sha.as_deref(), Some(FIRST));
    Ok(())
}

#[laravel::test]
async fn first_enqueue_is_claimable_immediately(_app: Application) -> laravel::Result<()> {
    for pr in [21, 22, 23, 24, 25] {
        let res = enq(pr, None).await;
        assert!(!res.deduped);
        assert_eq!(res.job.state, "pending");
        assert!(future_row_ok(&res.job));
    }
    assert_eq!(claim_due(5).await?.len(), 5);
    Ok(())
}

#[laravel::test]
async fn rerequest_pulls_future_run_after_back_to_now(_app: Application) -> laravel::Result<()> {
    let job = enq(30, None).await.job;
    let key = job.key.clone();
    db::query!("UPDATE review_queue_jobs SET run_after = now() + interval '1 hour' WHERE key = {key}")
        .update()
        .await?;
    assert!(claim_due(1).await?.is_empty());
    let again = enq(30, None).await;
    assert!(again.deduped);
    assert!(future_row_ok(&again.job));
    assert_eq!(claim_due(1).await?.len(), 1);
    Ok(())
}

#[laravel::test]
async fn rerequest_on_still_pending_row_coalesces_without_flag(_app: Application) -> laravel::Result<()> {
    enq(31, None).await;
    let mid = enq(31, None).await;
    assert!(!mid.job.rerun_requested);
    let claimed = claim_due(1).await?.remove(0);
    assert!(!complete(&claimed.key, None).await?);
    let s = stats().await?;
    assert_eq!(s.pending, 0);
    assert_eq!(s.done, 1);
    Ok(())
}

#[laravel::test]
async fn rerequest_mid_run_survives_failing_run(_app: Application) -> laravel::Result<()> {
    enq(32, None).await;
    claim_due(1).await?;
    enq(32, None).await;
    assert!(!complete("o/r#32", Some("boom")).await?);
    assert_eq!(stats().await?.failed, 1);
    let key = "o/r#32";
    let row = db::query!("SELECT state, rerun_requested FROM review_queue_jobs WHERE key = {key}")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(row.try_get::<String>("state")?, "failed");
    assert!(row.try_get::<bool>("rerun_requested")?);
    Ok(())
}

#[laravel::test]
async fn claiming_marks_running_increments_and_never_double_hands(_app: Application) -> laravel::Result<()> {
    enq(1, None).await;
    let claimed = claim_due(5).await?;
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].state, "running");
    assert_eq!(claimed[0].attempts, 1);
    assert!(claim_due(5).await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn claim_due_honours_limit_and_insertion_order(_app: Application) -> laravel::Result<()> {
    for pr in [1, 2, 3] {
        enq(pr, None).await;
    }
    assert_eq!(claimed_prs(2).await, vec![1, 2]);
    assert_eq!(claimed_prs(2).await, vec![3]);
    Ok(())
}

#[laravel::test]
async fn completion_clean_and_failure_paths(_app: Application) -> laravel::Result<()> {
    enq(1, None).await;
    let job = claim_due(1).await?.remove(0);
    complete(&job.key, None).await?;
    let s = stats().await?;
    assert_eq!(s.done, 1);
    assert_eq!(s.failed, 0);

    enq(3, None).await;
    enq(4, None).await;
    let job = claim_due(1).await?.remove(0);
    complete(&job.key, Some("boom")).await?;
    let s = stats().await?;
    assert_eq!(s.failed, 1);
    assert_eq!(s.pending, 1);
    assert_eq!(claimed_prs(1).await, vec![4]);
    Ok(())
}

#[laravel::test]
async fn restart_survival_requeues_interrupted_jobs(_app: Application) -> laravel::Result<()> {
    enq(42, None).await;
    claim_due(1).await?;
    assert_eq!(requeue_interrupted().await?, 1);
    let s = stats().await?;
    assert_eq!(s.pending, 1);
    assert_eq!(s.running, 0);
    let after = claim_due(1).await?;
    assert_eq!(after[0].pr, 42);
    assert_eq!(after[0].attempts, 2);
    Ok(())
}

#[laravel::test]
async fn pending_job_at_boot_is_picked_up_without_reset(_app: Application) -> laravel::Result<()> {
    enq(5, None).await;
    assert_eq!(requeue_interrupted().await?, 0);
    assert_eq!(claimed_prs(1).await, vec![5]);
    Ok(())
}

#[laravel::test]
async fn fresh_process_sees_pending_job(_app: Application) -> laravel::Result<()> {
    enq(99, None).await;
    assert_eq!(requeue_interrupted().await?, 0);
    let claimed = claim_due(1).await?;
    assert_eq!(claimed[0].key, "o/r#99");
    Ok(())
}

#[test]
fn queue_key_format() {
    assert_eq!(
        ReviewQueueJob::queue_key("asepharyana", "GMW", 19),
        "asepharyana/GMW#19"
    );
}

#[laravel::test]
async fn review_repository_round_trips_and_filters(_app: Application) -> laravel::Result<()> {
    let id = start("o", "r", 3, "review").await.unwrap();
    finish(
        Some(id),
        FinishInput {
            status: "success",
            model: Some("claude-sonnet-5"),
            served_model: None,
            markdown: Some("## PR Reviewer Guide"),
            score: Some("82/100"),
            error: None,
            head_sha: None,
        },
    )
    .await;
    let fetched = get_review(id).await?.unwrap();
    assert_eq!(fetched.markdown.as_deref(), Some("## PR Reviewer Guide"));
    assert_eq!(fetched.score.as_deref(), Some("82/100"));
    finish(
        Some(id),
        FinishInput {
            status: "failed",
            model: None,
            served_model: None,
            markdown: None,
            score: None,
            error: Some("nope"),
            head_sha: None,
        },
    )
    .await;
    let updated = get_review(id).await?.unwrap();
    assert_eq!(updated.status, "failed");
    assert_eq!(updated.error.as_deref(), Some("nope"));
    Ok(())
}

#[laravel::test]
async fn list_reviews_filters_by_pr_and_paginates(_app: Application) -> laravel::Result<()> {
    for pr in [1, 1, 2] {
        insert_queued("o", "r", pr, "review").await;
    }
    let page = list_reviews(&ReviewFilter {
        owner: Some("o".into()),
        repo: Some("r".into()),
        pr: Some(1),
        ..Default::default()
    })
    .await?;
    assert_eq!(page.total, 2);
    assert_eq!(page.rows.len(), 2);
    let limited = list_reviews(&ReviewFilter {
        owner: Some("o".into()),
        repo: Some("r".into()),
        limit: Some(1),
        ..Default::default()
    })
    .await?;
    assert_eq!(limited.rows.len(), 1);
    assert_eq!(limited.total, 3);
    Ok(())
}

#[laravel::test]
async fn list_reviews_returns_empty_page(_app: Application) -> laravel::Result<()> {
    let page = list_reviews(&ReviewFilter {
        limit: Some(10_000),
        ..Default::default()
    })
    .await?;
    assert_eq!(page.total, 0);
    Ok(())
}

#[laravel::test]
async fn review_history_restart_recovery_heals_old_queued_rows(_app: Application) -> laravel::Result<()> {
    let old = db::query!(
        "INSERT INTO reviews (owner, repo, pr, kind, status, started_at, created_at)
         VALUES ('o', 'r', 1, 'review', 'queued', NULL, '2026-01-01T00:00:00Z') RETURNING id"
    )
    .insert_returning_id()
    .await?
    .unwrap();
    let recent = db::query!(
        "INSERT INTO reviews (owner, repo, pr, kind, status, started_at, created_at)
         VALUES ('o', 'r', 2, 'review', 'queued', NULL, '2026-01-03T00:00:00Z') RETURNING id"
    )
    .insert_returning_id()
    .await?
    .unwrap();
    let before: chrono::DateTime<chrono::Utc> = "2026-01-02T00:00:00Z".parse().unwrap();
    assert_eq!(
        app::services::review_history::mark_interrupted(before, "interrupted", &["queued", "running"]).await,
        1
    );
    let healed = get_review(old).await?.unwrap();
    assert_eq!(healed.status, "failed");
    assert_eq!(healed.error.as_deref(), Some("interrupted"));
    assert!(healed.finished_at.is_some());
    let untouched = get_review(recent).await?.unwrap();
    assert_eq!(untouched.status, "queued");
    assert!(untouched.finished_at.is_none());
    assert_eq!(
        app::services::review_history::mark_interrupted(before, "interrupted again", &["queued", "running"]).await,
        0
    );
    Ok(())
}

#[laravel::test]
async fn restart_recovery_preserves_terminal_rows(_app: Application) -> laravel::Result<()> {
    for status in ["success", "failed"] {
        db::query!(
            "INSERT INTO reviews (owner, repo, pr, kind, status, started_at, finished_at, created_at)
             VALUES ('o', 'r', 1, 'review', {status}, '2026-01-01T00:00:00Z', NULL, '2026-01-01T00:00:00Z')"
        )
        .insert()
        .await?;
    }
    let before: chrono::DateTime<chrono::Utc> = "2026-01-02T00:00:00Z".parse().unwrap();
    assert_eq!(
        app::services::review_history::mark_interrupted(before, "interrupted", &["queued", "running"]).await,
        0
    );
    let page = list_reviews(&ReviewFilter::default()).await?;
    assert_eq!(
        page.rows.iter().map(|r| r.status.as_str()).collect::<Vec<_>>(),
        vec!["failed", "success"]
    );
    Ok(())
}

#[laravel::test]
async fn successful_review_leaves_one_listable_row(_app: Application) -> laravel::Result<()> {
    let id = start("o", "r", 5, "review").await.unwrap();
    assert_eq!(get_review(id).await?.unwrap().status, "running");
    finish(
        Some(id),
        FinishInput {
            status: "success",
            model: Some("claude-sonnet-5"),
            served_model: None,
            markdown: Some("## PR Reviewer Guide 🔍"),
            score: Some("82/100"),
            error: None,
            head_sha: Some("abc123"),
        },
    )
    .await;
    let page = list_reviews(&ReviewFilter {
        owner: Some("o".into()),
        repo: Some("r".into()),
        ..Default::default()
    })
    .await?;
    assert_eq!(page.total, 1);
    let row = &page.rows[0];
    assert_eq!(row.status, "success");
    assert_eq!(row.model.as_deref(), Some("claude-sonnet-5"));
    assert_eq!(row.markdown.as_deref(), Some("## PR Reviewer Guide 🔍"));
    assert_eq!(row.score.as_deref(), Some("82/100"));
    assert_eq!(row.head_sha.as_deref(), Some("abc123"));
    assert!(row.started_at.is_some());
    assert!(row.finished_at.is_some());
    Ok(())
}

#[laravel::test]
async fn failed_review_records_error_and_no_markdown(_app: Application) -> laravel::Result<()> {
    let id = start("o", "r", 6, "review").await.unwrap();
    finish(
        Some(id),
        FinishInput {
            status: "failed",
            model: None,
            served_model: None,
            markdown: None,
            score: None,
            error: Some("All models failed: failed to parse review response"),
            head_sha: None,
        },
    )
    .await;
    let row = get_review(id).await?.unwrap();
    assert_eq!(row.status, "failed");
    assert!(row.error.unwrap().contains("failed to parse"));
    assert!(row.markdown.is_none());
    Ok(())
}

#[laravel::test]
async fn each_attempt_is_its_own_row(_app: Application) -> laravel::Result<()> {
    for sha in ["first", "second"] {
        let id = start("o", "r", 7, "review").await.unwrap();
        finish(
            Some(id),
            FinishInput {
                status: "success",
                model: None,
                served_model: None,
                markdown: None,
                score: None,
                error: None,
                head_sha: Some(sha),
            },
        )
        .await;
    }
    let page = list_reviews(&ReviewFilter {
        owner: Some("o".into()),
        repo: Some("r".into()),
        pr: Some(7),
        ..Default::default()
    })
    .await?;
    assert_eq!(page.total, 2);
    assert_eq!(
        page.rows
            .iter()
            .map(|r| r.head_sha.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec!["second", "first"]
    );
    Ok(())
}

#[laravel::test]
async fn delivery_writes_queued_then_start_flips_same_row(_app: Application) -> laravel::Result<()> {
    let queued_id = insert_queued("o", "r", 9, "review").await.unwrap();
    let queued = get_review(queued_id).await?.unwrap();
    assert_eq!(queued.status, "queued");
    assert!(queued.started_at.is_none());
    let running_id = start("o", "r", 9, "review").await.unwrap();
    assert_eq!(running_id, queued_id);
    let running = get_review(queued_id).await?.unwrap();
    assert_eq!(running.status, "running");
    assert!(running.started_at.is_some());
    Ok(())
}

#[laravel::test]
async fn count_by_status_reports_every_status(_app: Application) -> laravel::Result<()> {
    let running = start("o", "r", 1, "review").await.unwrap();
    finish(
        Some(running),
        FinishInput {
            status: "success",
            model: None,
            served_model: None,
            markdown: None,
            score: None,
            error: None,
            head_sha: None,
        },
    )
    .await;
    insert_queued("o", "r", 2, "review").await;
    let in_flight = insert_queued("o", "r", 3, "review").await.unwrap();
    start("o", "r", 3, "review").await.unwrap();
    let _ = in_flight;
    let counts = count_by_status().await?;
    assert_eq!(counts.queued, 1);
    assert_eq!(counts.running, 1);
    assert_eq!(counts.success, 1);
    assert_eq!(counts.failed, 0);
    Ok(())
}

#[laravel::test]
async fn open_row_from_dead_process_is_failed_on_next_boot(_app: Application) -> laravel::Result<()> {
    let id = start("o", "r", 11, "review").await.unwrap();
    let before = chrono::Utc::now() + chrono::Duration::seconds(1);
    let healed = app::services::review_history::mark_interrupted(
        before,
        "interrupted: the process exited while this review was running",
        &["queued", "running"],
    )
    .await;
    assert_eq!(healed, 1);
    let row = get_review(id).await?.unwrap();
    assert_eq!(row.status, "failed");
    assert!(row.error.unwrap().contains("interrupted"));
    assert!(row.finished_at.is_some());
    Ok(())
}

#[laravel::test]
async fn mark_interrupted_leaves_still_running_review_alone(_app: Application) -> laravel::Result<()> {
    let id = start("o", "r", 12, "review").await.unwrap();
    let before = chrono::Utc::now() - chrono::Duration::seconds(60);
    assert_eq!(
        app::services::review_history::mark_interrupted(before, "interrupted", &["queued", "running"]).await,
        0
    );
    assert_eq!(get_review(id).await?.unwrap().status, "running");
    Ok(())
}

#[laravel::test]
async fn finish_with_null_id_is_a_no_op(_app: Application) {
    finish(
        None,
        FinishInput {
            status: "success",
            model: None,
            served_model: None,
            markdown: None,
            score: None,
            error: None,
            head_sha: None,
        },
    )
    .await;
}

#[test]
fn score_extraction_from_yaml() {
    use app::models::Review;
    assert_eq!(
        Review::extract_score(Some(&json!({ "review": { "score": 89 } }))),
        Some("89".to_string())
    );
    assert_eq!(
        Review::extract_score(Some(&json!({ "review": { "score": "82/100" } }))),
        Some("82/100".to_string())
    );
    assert!(Review::extract_score(None).is_none());
    assert!(Review::extract_score(Some(&json!({}))).is_none());
    assert!(Review::extract_score(Some(&json!({ "review": {} }))).is_none());
    assert!(Review::extract_score(Some(&json!({ "review": { "score": "" } }))).is_none());
}

#[laravel::test]
async fn defer_requeues_running_job_with_future_run_after_and_restores_attempts(
    _app: Application,
) -> laravel::Result<()> {
    enq(51, Some(FIRST)).await;
    let claimed = claim_due(1).await?.remove(0);
    assert_eq!(claimed.attempts, 1);

    assert!(defer(&claimed.key, 60, false).await?);
    assert!(claim_due(1).await?.is_empty());

    let row = db::query!("SELECT state, attempts, run_after FROM review_queue_jobs WHERE key = {claimed.key} LIMIT 1")
        .select_one()
        .await?
        .expect("deferred job exists");
    assert_eq!(row.try_get::<String>("state")?, "pending");
    assert_eq!(row.try_get::<i32>("attempts")?, 0);
    let run_after: laravel::time::Timestamp = row.try_get("run_after")?;
    assert!(run_after > laravel::now().timestamp());
    Ok(())
}

#[laravel::test]
async fn defer_with_rerun_requested_schedules_immediately(_app: Application) -> laravel::Result<()> {
    enq(52, Some(FIRST)).await;
    let claimed = claim_due(1).await?.remove(0);
    let again = enq(52, Some(SECOND)).await;
    assert!(again.job.rerun_requested);

    assert!(defer(&claimed.key, 60, false).await?);
    let next = claim_due(1).await?.remove(0);
    assert_eq!(next.pr, 52);
    assert!(!next.rerun_requested);
    Ok(())
}

#[laravel::test]
async fn defer_with_count_attempt_keeps_incremented_attempts(_app: Application) -> laravel::Result<()> {
    enq(53, Some(FIRST)).await;
    let claimed = claim_due(1).await?.remove(0);
    assert_eq!(claimed.attempts, 1);

    assert!(defer(&claimed.key, 60, true).await?);
    let row = db::query!("SELECT state, attempts FROM review_queue_jobs WHERE key = {claimed.key} LIMIT 1")
        .select_one()
        .await?
        .expect("deferred job exists");
    assert_eq!(row.try_get::<String>("state")?, "pending");
    assert_eq!(row.try_get::<i32>("attempts")?, 1);
    Ok(())
}

#[laravel::test]
async fn cancel_queued_closes_orphaned_queued_review_rows(_app: Application) -> laravel::Result<()> {
    let queued_id = insert_queued("o", "r", 61, "review").await.expect("queued row");
    let running_id = start("o", "r", 61, "review").await.expect("running row");
    // Ensure queued_id stays queued and running_id is running (start flips newest queued row).
    assert_eq!(queued_id, running_id);
    let orphaned_queued = insert_queued("o", "r", 61, "review")
        .await
        .expect("orphaned queued row");

    assert_eq!(app::services::review_history::cancel_queued("o", "r", 61).await, 1);

    let cancelled = get_review(orphaned_queued).await?.expect("cancelled row");
    assert_eq!(cancelled.status, "success");
    assert!(cancelled.finished_at.is_some());
    assert!(
        cancelled
            .markdown
            .as_deref()
            .unwrap_or("")
            .contains("Skipped: PR was merged or closed")
    );

    let still_running = get_review(running_id).await?.expect("running row");
    assert_eq!(still_running.status, "running");
    assert!(still_running.finished_at.is_none());
    Ok(())
}

#[laravel::test]
async fn reconcile_orphaned_queued_closes_done_jobs_and_preserves_active_ones(
    _app: Application,
) -> laravel::Result<()> {
    // PR 62: pending queue job + old queued review -> must stay queued.
    enq(62, Some(FIRST)).await;
    let active_review = insert_queued("o", "r", 62, "review").await.expect("active review");
    db::query!("UPDATE reviews SET created_at = now() - interval '2 minutes' WHERE id = {active_review}")
        .update()
        .await?;

    // PR 63: done/cancelled queue job + old queued review -> must be closed.
    enq(63, Some(FIRST)).await;
    app::services::queue::cancel("o", "r", 63).await?;
    let orphaned_review = insert_queued("o", "r", 63, "review").await.expect("orphaned review");
    db::query!("UPDATE reviews SET created_at = now() - interval '2 minutes' WHERE id = {orphaned_review}")
        .update()
        .await?;

    // PR 64: no queue row yet, fresh queued review -> protected by 30s grace window.
    let fresh_review = insert_queued("o", "r", 64, "review").await.expect("fresh review");

    assert_eq!(app::services::review_history::reconcile_orphaned_queued().await, 1);

    let active = get_review(active_review).await?.expect("active");
    assert_eq!(active.status, "queued");
    assert!(active.finished_at.is_none());

    let orphaned = get_review(orphaned_review).await?.expect("orphaned");
    assert_eq!(orphaned.status, "success");
    assert!(orphaned.finished_at.is_some());
    assert!(
        orphaned
            .markdown
            .as_deref()
            .unwrap_or("")
            .contains("Skipped: PR was merged or closed")
    );

    let fresh = get_review(fresh_review).await?.expect("fresh");
    assert_eq!(fresh.status, "queued");
    assert!(fresh.finished_at.is_none());
    Ok(())
}
