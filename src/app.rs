use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use laravel::container::Inject;
use laravel::foundation::{self, ApplicationBuilder};
use laravel::{Application, inertia, model};

use crate::config::pr_agent::{PrAgentConfig, PrAgentSection};
use crate::http::middleware::HandleInertiaRequests;
use crate::models::{Review, User};
use crate::review::tools;
use crate::routes;
use crate::services::analytics::{self, BunAnalyticsRecord};
use crate::services::github::{CiReadiness, GitHubProvider};
use crate::services::queue;
use crate::services::review_history::{self, FinishInput};

laravel::db::migrations!(fn migrations = "database/migrations");

const DEFAULT_QUEUE_CONCURRENCY: usize = 2;
const CI_POLL_DELAY_SECS: i64 = 30;
const CI_START_GRACE_SECS: u64 = 90;
const CI_START_TRACKER_TTL_SECS: u64 = 600;

static AWAITING_CI_START: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn should_wait_for_ci_start(job_key: &str, head_sha: &str) -> bool {
    let mut map = AWAITING_CI_START.lock().unwrap_or_else(|e| e.into_inner());
    let ttl = Duration::from_secs(CI_START_TRACKER_TTL_SECS);
    map.retain(|_, seen| seen.elapsed() <= ttl);
    let key = format!("{job_key}@{head_sha}");
    let first_seen = *map.entry(key.clone()).or_insert_with(Instant::now);
    if first_seen.elapsed() < Duration::from_secs(CI_START_GRACE_SECS) {
        true
    } else {
        map.remove(&key);
        false
    }
}

fn clear_ci_start_wait(job_key: &str) {
    let prefix = format!("{job_key}@");
    let mut map = AWAITING_CI_START.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|k, _| !k.starts_with(&prefix));
}

fn queue_concurrency() -> usize {
    std::env::var("PR_AGENT_QUEUE_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_QUEUE_CONCURRENCY)
}

/// Process-local accounting for review jobs this server has in flight.
#[derive(Clone)]
pub struct QueuePumpState {
    pub in_flight: Arc<AtomicUsize>,
    pub cfg: PrAgentConfig,
}

impl QueuePumpState {
    pub fn new(cfg: PrAgentConfig) -> Self {
        Self {
            in_flight: Arc::new(AtomicUsize::new(0)),
            cfg,
        }
    }
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_schema(laravel::db::schema!("database/schema"))
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_services(|services| {
            let cfg = services
                .config()
                .section::<PrAgentSection>()
                .config
                .clone()
                .expect("PrAgentSection must load PrAgentConfig");
            if cfg.allowed_emails.is_empty() {
                tracing::warn!(
                    "AUTH_ALLOWED_EMAILS is empty — NOBODY can sign in. Set it to a comma-separated list of allowed addresses."
                );
            }
            if !cfg.google_enabled() {
                tracing::warn!("GOOGLE_CLIENT_ID/SECRET unset — Google sign-in is disabled");
            }
            if cfg.private_key_pem.trim().is_empty() {
                tracing::warn!(
                    app_dir = %cfg.app_dir,
                    "no GitHub App private key found; reviews will fail until it exists"
                );
            }
            services.instance(QueuePumpState::new(cfg.clone()));
            services.instance(cfg);
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .api(routes::api::routes)
                .routes(routes::legacy::routes)
                .channels(routes::channels::routes)
                .health("/up");
        })
        .with_middleware(|middleware, _| {
            middleware
                .trust_proxies(["127.0.0.1", "::1"])
                .trust_hosts(trusted_hosts())
                .web(|web| {
                    web.append(inertia::middleware(HandleInertiaRequests));
                });
        })
        .with_ticks(|ticks, config| {
            let cfg = config
                .section::<PrAgentSection>()
                .config
                .clone()
                .expect("PrAgentSection must load PrAgentConfig");
            let pump_interval = Duration::from_secs(1);
            ticks
                .every(pump_interval, tick_queue_pump)
                .name("review-queue")
                .when(|host| host.is_server());
            ticks
                .every(Duration::from_secs(1800), tick_requeue_failed)
                .name("review-queue-retry")
                .when(|host| host.is_server());
            ticks
                .every(Duration::from_secs(60), tick_reconcile_queued)
                .name("review-queue-reconcile")
                .when(|host| host.is_server());
            ticks
                .every(Duration::from_secs(60), tick_embedded_worker)
                .name("embedded-worker-scheduler")
                .when(|host| host.is_server() && crate::services::worker_scheduler::enabled());
            let _ = &cfg;
        })
        .booted(|app| async move {
            let is_server = foundation::host().is_some_and(|h| h.is_server())
                || std::env::args().nth(1).is_none_or(|a| a == "serve" || a.starts_with("--"));
            if !is_server {
                return Ok(());
            }
            crate::services::worker_scheduler::mark_boot();
            if let Ok(requeued) = queue::requeue_interrupted().await
                && requeued > 0 {
                    tracing::info!(requeued, "re-queued jobs interrupted by the previous process");
                }
            let healed = review_history::mark_interrupted(
                chrono::Utc::now(),
                "interrupted: the process exited while this review was running",
                &["running"],
            )
            .await;
            if healed > 0 {
                tracing::info!(healed, "marked interrupted review(s) as failed");
            }
            let reconciled = review_history::reconcile_orphaned_queued().await;
            if reconciled > 0 {
                tracing::info!(reconciled, "closed orphaned queued review row(s)");
            }
            let healed_agents = crate::services::agent_history::mark_interrupted(
                chrono::Utc::now(),
                "interrupted: the server exited while this review agent run was active",
                &["review"],
            )
            .await;
            if healed_agents > 0 {
                tracing::info!(healed_agents, "marked interrupted review agent run(s) as failed");
            }
            if let Ok(requeued) = queue::requeue_failed(5, 24 * 60 * 60 * 1000).await
                && requeued > 0 {
                    tracing::info!(requeued, "re-armed failed jobs from the last 24h");
                }
            let cfg = app.config().section::<PrAgentSection>().config.clone();
            if let Some(cfg) = cfg
                && let Ok(rows) = laravel::db::query!("SELECT email FROM users WHERE role = 'admin'")
                    .select()
                    .await
            {
                let emails: Vec<String> = rows
                    .iter()
                    .filter_map(|row| row.try_get::<String>("email").ok())
                    .collect();
                for warning in cfg.admin_lockout_warnings(&emails) {
                    tracing::warn!("{warning}");
                }
            }
            let _ = app;
            Ok(())
        })
}

pub fn create() -> Application {
    configure().create()
}

async fn tick_queue_pump(state: Inject<QueuePumpState>) -> laravel::Result<()> {
    let limit = queue_concurrency();
    let in_flight = state.in_flight.load(Ordering::SeqCst);
    if in_flight >= limit {
        return Ok(());
    }
    let slots = limit - in_flight;
    let jobs = match queue::claim_due(slots as i64).await {
        Ok(jobs) => jobs,
        Err(err) => {
            tracing::error!(%err, "failed to claim review queue jobs");
            return Ok(());
        }
    };
    for job in jobs {
        state.in_flight.fetch_add(1, Ordering::SeqCst);
        let cfg = state.cfg.clone();
        let counter = state.in_flight.clone();
        laravel::task::spawn(async move {
            run_job(job, cfg).await;
            counter.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

async fn tick_requeue_failed() -> laravel::Result<()> {
    match queue::requeue_failed(5, 24 * 60 * 60 * 1000).await {
        Ok(requeued) if requeued > 0 => {
            tracing::info!(requeued, "re-armed failed review jobs");
        }
        Ok(_) => {}
        Err(err) => tracing::error!(%err, "failed to re-arm review jobs"),
    }
    Ok(())
}

async fn tick_reconcile_queued() -> laravel::Result<()> {
    let reconciled = review_history::reconcile_orphaned_queued().await;
    if reconciled > 0 {
        tracing::info!(reconciled, "closed orphaned queued review row(s)");
    }
    Ok(())
}

async fn tick_embedded_worker(state: Inject<QueuePumpState>) -> laravel::Result<()> {
    crate::services::worker_scheduler::run_due_task(&state.cfg.app_dir).await;
    Ok(())
}

/// Run one claimed review job to completion, writing history, analytics and
/// the terminal queue state. Failures are recorded and surfaced through the
/// queue's `failed` state (and retried on the next re-arm window).
pub async fn run_job(job: crate::models::ReviewQueueJob, cfg: PrAgentConfig) {
    if !crate::support::owner_scope::owner_allowed(&job.owner) {
        tracing::info!(
            owner = %job.owner,
            repo = %job.repo,
            pr = job.pr,
            "review skipped: owner is not in PR_AGENT_ALLOWED_OWNERS"
        );
        if let Err(err) = queue::complete(&job.key, None).await {
            tracing::error!(%err, key = %job.key, "failed to close out-of-scope review job");
        }
        return;
    }
    if !cfg.private_key_pem.trim().is_empty() {
        let gh = GitHubProvider::new(&cfg, &job.owner, &job.repo, job.pr, &cfg.private_key_pem);
        match gh.check_ci_readiness().await {
            Ok(CiReadiness::Closed) => {
                clear_ci_start_wait(&job.key);
                tracing::info!(
                    owner = %job.owner,
                    repo = %job.repo,
                    pr = job.pr,
                    "review skipped: PR is already merged or closed"
                );
                let cancelled = review_history::cancel_queued(&job.owner, &job.repo, job.pr).await;
                if cancelled > 0 {
                    tracing::info!(
                        owner = %job.owner,
                        repo = %job.repo,
                        pr = job.pr,
                        cancelled,
                        "marked queued review row(s) skipped for closed/merged PR"
                    );
                }
                if let Err(err) = queue::complete(&job.key, None).await {
                    tracing::error!(%err, key = %job.key, "failed to mark skipped review job done");
                }
                return;
            }
            Ok(CiReadiness::Pending(reason)) => {
                tracing::info!(
                    owner = %job.owner,
                    repo = %job.repo,
                    pr = job.pr,
                    reason = %reason,
                    delay_secs = CI_POLL_DELAY_SECS,
                    "waiting for CI to finish before starting review"
                );
                if let Err(err) = queue::defer(&job.key, CI_POLL_DELAY_SECS, false).await {
                    tracing::error!(%err, key = %job.key, "failed to defer pending-CI review job");
                }
                return;
            }
            Ok(CiReadiness::AwaitingStart { head_sha }) => {
                if should_wait_for_ci_start(&job.key, &head_sha) {
                    tracing::info!(
                        owner = %job.owner,
                        repo = %job.repo,
                        pr = job.pr,
                        head_sha = %head_sha,
                        delay_secs = CI_POLL_DELAY_SECS,
                        "CI workflow configured but no checks reported yet; deferring review"
                    );
                    if let Err(err) = queue::defer(&job.key, CI_POLL_DELAY_SECS, false).await {
                        tracing::error!(%err, key = %job.key, "failed to defer awaiting-CI review job");
                    }
                    return;
                }
                tracing::info!(
                    owner = %job.owner,
                    repo = %job.repo,
                    pr = job.pr,
                    head_sha = %head_sha,
                    "no CI checks started within grace window; proceeding with review"
                );
            }
            Ok(CiReadiness::Ready { summary }) => {
                clear_ci_start_wait(&job.key);
                tracing::info!(
                    owner = %job.owner,
                    repo = %job.repo,
                    pr = job.pr,
                    summary = %summary,
                    "CI gate satisfied; starting review"
                );
            }
            Err(err) => {
                tracing::warn!(
                    owner = %job.owner,
                    repo = %job.repo,
                    pr = job.pr,
                    attempts = job.attempts,
                    error = %err,
                    "failed to check CI readiness"
                );
                if job.attempts <= 2 {
                    if let Err(defer_err) = queue::defer(&job.key, CI_POLL_DELAY_SECS, true).await {
                        tracing::error!(%defer_err, key = %job.key, "failed to defer review job after CI check error");
                    }
                    return;
                }
            }
        }
    }
    let review_id = review_history::start(&job.owner, &job.repo, job.pr, "review").await;
    let analytics_dir = cfg.analytics_dir.clone();
    match tools::review::run_review(&cfg, &job.owner, &job.repo, job.pr, &cfg.private_key_pem, None).await {
        Ok(result) if result.status == "skipped" => {
            tracing::info!(
                owner = %job.owner,
                repo = %job.repo,
                pr = job.pr,
                "review skipped: PR is already merged or closed"
            );
            review_history::finish(
                review_id,
                FinishInput {
                    status: "success",
                    model: None,
                    served_model: None,
                    markdown: Some("Skipped: PR is already merged or closed."),
                    score: None,
                    error: None,
                    head_sha: Some(&result.head_sha),
                },
            )
            .await;
            if let Err(err) = queue::complete(&job.key, None).await {
                tracing::error!(%err, key = %job.key, "failed to mark skipped review job done");
            }
        }
        Ok(result) => {
            let score = Review::extract_score(result.data.as_ref());
            review_history::finish(
                review_id,
                FinishInput {
                    status: "success",
                    model: Some(&result.model),
                    served_model: result.served_model.as_deref(),
                    markdown: Some(&result.markdown),
                    score: score.as_deref(),
                    error: None,
                    head_sha: Some(&result.head_sha),
                },
            )
            .await;
            record_success_analytics(&analytics_dir, &job, &result).await;
            if let Err(err) = queue::complete(&job.key, None).await {
                tracing::error!(%err, key = %job.key, "failed to mark review job done");
            }
        }
        Err(err) => {
            review_history::finish(
                review_id,
                FinishInput {
                    status: "failed",
                    model: None,
                    served_model: None,
                    markdown: None,
                    score: None,
                    error: Some(&err),
                    head_sha: None,
                },
            )
            .await;
            record_failure_analytics(&analytics_dir, &job, &err).await;
            tracing::error!(owner = %job.owner, repo = %job.repo, pr = job.pr, error = %err, "review FAILED");
            if let Err(queue_err) = queue::complete(&job.key, Some(&err)).await {
                tracing::error!(%queue_err, key = %job.key, "failed to mark review job failed");
            }
        }
    }
}

async fn record_success_analytics(dir: &str, job: &crate::models::ReviewQueueJob, result: &tools::ReviewResult) {
    if dir.is_empty() {
        return;
    }
    let model = result.served_model.clone().unwrap_or_else(|| result.model.clone());
    let mut extra = serde_json::Map::new();
    extra.insert("command".to_string(), serde_json::json!("review"));
    extra.insert(
        "pr_url".to_string(),
        serde_json::json!(format!(
            "https://api.github.com/repos/{}/{}/pulls/{}",
            job.owner, job.repo, job.pr
        )),
    );
    extra.insert("model".to_string(), serde_json::json!(model));
    extra.insert("model_request".to_string(), serde_json::json!(model));
    extra.insert(
        "pr_url_short".to_string(),
        serde_json::json!(format!("{}/{}#{}", job.owner, job.repo, job.pr)),
    );
    extra.insert("error".to_string(), serde_json::json!(""));
    analytics::append_analytics_event(dir, "Generated code suggestions", &extra).await;
    analytics::append_bun_analytics_record(
        dir,
        &BunAnalyticsRecord {
            time: analytics::iso_timestamp_now(),
            repo: format!("{}/{}", job.owner, job.repo),
            pr: job.pr,
            command: "review".to_string(),
            model,
            prompt_tokens: result.prompt_tokens,
            completion_tokens: result.completion_tokens,
            cached_tokens: result.cached_tokens,
            markdown_len: result.markdown.chars().count(),
        },
    )
    .await;
}

async fn record_failure_analytics(dir: &str, job: &crate::models::ReviewQueueJob, error: &str) {
    if dir.is_empty() {
        return;
    }
    let mut extra = serde_json::Map::new();
    extra.insert("command".to_string(), serde_json::json!("review"));
    extra.insert(
        "pr_url".to_string(),
        serde_json::json!(format!(
            "https://api.github.com/repos/{}/{}/pulls/{}",
            job.owner, job.repo, job.pr
        )),
    );
    extra.insert(
        "pr_url_short".to_string(),
        serde_json::json!(format!("{}/{}#{}", job.owner, job.repo, job.pr)),
    );
    extra.insert("model".to_string(), serde_json::json!(""));
    extra.insert("error".to_string(), serde_json::json!(error));
    analytics::append_analytics_event(dir, &format!("Failed to generate {error}"), &extra).await;
}

/// Hosts the production server answers for. `TrustHosts` rejects every other
/// Host header with 400, so the public domain and the loopback health check
/// must both be listed; `PR_AGENT_TRUSTED_HOSTS` (comma separated) extends it.
fn trusted_hosts() -> Vec<String> {
    let mut hosts: Vec<String> = vec![
        "pr-agent.asepharyana.my.id".to_string(),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "[::1]".to_string(),
    ];
    if let Ok(extra) = std::env::var("PR_AGENT_TRUSTED_HOSTS") {
        for host in extra.split(',').map(str::trim).filter(|h| !h.is_empty()) {
            hosts.push(host.to_string());
        }
    }
    hosts
}
