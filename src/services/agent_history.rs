use laravel::db::{self, col};
use serde::Serialize;

use crate::models::{AgentRun, AgentRunStep};
use crate::worker::git::redact_credentials;

#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentRunCounts {
    pub running: i64,
    pub success: i64,
    pub failed: i64,
    pub timed_out: i64,
    pub budget_exhausted: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentRunPage {
    pub rows: Vec<AgentRun>,
    pub total: i64,
}

#[derive(Debug, Clone, Default)]
pub struct AgentRunFilter {
    pub repo: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

pub struct StartAgentRun<'a> {
    pub label: &'a str,
    pub kind: &'a str,
    pub repo: Option<&'a str>,
    pub pr: Option<i32>,
    pub model: &'a str,
    pub tool_name: &'a str,
    pub max_turns: i32,
    pub prompt: &'a str,
}

pub struct NewAgentStep<'a> {
    pub run_id: i64,
    pub seq: i32,
    pub turn: i32,
    pub step_type: &'a str,
    pub tool_call_id: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub command: Option<&'a str>,
    pub content: Option<&'a str>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub truncated_bytes: i32,
    pub duration_ms: Option<i32>,
    pub prompt_tokens: Option<i32>,
    pub completion_tokens: Option<i32>,
}

pub struct AgentProgress<'a> {
    pub run_id: i64,
    pub turns_used: i32,
    pub tool_calls_count: i32,
    pub served_model: Option<&'a str>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
}

pub struct FinishAgentRun<'a> {
    pub run_id: i64,
    pub status: &'a str,
    pub turns_used: i32,
    pub tool_calls_count: i32,
    pub served_model: Option<&'a str>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub final_response: Option<&'a str>,
    pub error: Option<&'a str>,
}

const DEFAULT_LIMIT: i64 = 25;
const MAX_LIMIT: i64 = 200;
const MAX_PROMPT_CHARS: usize = 32 * 1024;
const MAX_COMMAND_CHARS: usize = 4 * 1024;
const MAX_STEP_CONTENT_CHARS: usize = 16 * 1024;
const MAX_FINAL_CHARS: usize = 16 * 1024;

fn sanitize(text: &str, max_chars: usize) -> String {
    let redacted = redact_credentials(text);
    let mut iter = redacted.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}\n... [truncated for dashboard]")
    } else {
        head
    }
}

/// Derive a coarse run category from the caller label.
pub fn kind_from_label(label: &str) -> &'static str {
    if label.starts_with("agent_pr_") || label.starts_with("claude_pr_") {
        "autofix"
    } else if label.starts_with("agent_sync_conflicts") || label.starts_with("hermes_sync_conflicts") {
        "sync_conflicts"
    } else if label.starts_with("agent_sync_quality") || label.starts_with("hermes_sync_quality") {
        "sync_quality"
    } else if label.starts_with("pr-agent-review-") {
        "review"
    } else if label.starts_with("code_scanning_") {
        "code_scanning"
    } else {
        "other"
    }
}

/// Insert a `running` row for an internal agent turn. Never fails the caller.
pub async fn start_run(input: StartAgentRun<'_>) -> Option<i64> {
    let prompt = sanitize(input.prompt, MAX_PROMPT_CHARS);
    let result = db::query!(
        "INSERT INTO agent_runs (label, kind, repo, pr, status, model, tool_name, max_turns, prompt, started_at, created_at, updated_at)
         VALUES ({input.label}, {input.kind}, {input.repo}, {input.pr}, 'running', {input.model}, {input.tool_name}, {input.max_turns}, {prompt}, now(), now(), now())
         RETURNING id"
    )
    .insert_returning_id()
    .await;
    match result {
        Ok(id) => id,
        Err(err) => {
            tracing::error!(%err, label = input.label, "failed to record agent run start");
            None
        }
    }
}

/// Record one step (assistant message, terminal execution, or tool recovery error).
pub async fn append_step(input: NewAgentStep<'_>) {
    let command = input.command.map(|c| sanitize(c, MAX_COMMAND_CHARS));
    let content = input.content.map(|c| sanitize(c, MAX_STEP_CONTENT_CHARS));
    let result = db::query!(
        "INSERT INTO agent_run_steps (
             run_id, seq, turn, step_type, tool_call_id, tool_name, command, content,
             exit_code, timed_out, truncated_bytes, duration_ms, prompt_tokens, completion_tokens, created_at
         ) VALUES (
             {input.run_id}, {input.seq}, {input.turn}, {input.step_type}, {input.tool_call_id},
             {input.tool_name}, {command}, {content}, {input.exit_code}, {input.timed_out},
             {input.truncated_bytes}, {input.duration_ms}, {input.prompt_tokens}, {input.completion_tokens}, now()
         )"
    )
    .insert()
    .await;
    if let Err(err) = result {
        tracing::error!(%err, run_id = input.run_id, seq = input.seq, "failed to record agent step");
    }
}

/// Refresh live counters after each turn while the run is still active.
pub async fn update_progress(input: AgentProgress<'_>) {
    let result = db::query!(
        "UPDATE agent_runs
         SET turns_used = {input.turns_used}, tool_calls_count = {input.tool_calls_count},
             served_model = COALESCE({input.served_model}, served_model),
             prompt_tokens = {input.prompt_tokens}, completion_tokens = {input.completion_tokens},
             total_tokens = {input.total_tokens}, updated_at = now()
         WHERE id = {input.run_id}"
    )
    .update()
    .await;
    if let Err(err) = result {
        tracing::error!(%err, run_id = input.run_id, "failed to update agent run progress");
    }
}

/// Move an agent run to its terminal status.
pub async fn finish_run(input: FinishAgentRun<'_>) {
    let final_response = input.final_response.map(|s| sanitize(s, MAX_FINAL_CHARS));
    let error = input.error.map(|s| sanitize(s, MAX_FINAL_CHARS));
    let result = db::query!(
        "UPDATE agent_runs
         SET status = {input.status}, turns_used = {input.turns_used}, tool_calls_count = {input.tool_calls_count},
             served_model = COALESCE({input.served_model}, served_model),
             prompt_tokens = {input.prompt_tokens}, completion_tokens = {input.completion_tokens},
             total_tokens = {input.total_tokens}, final_response = {final_response}, error = {error},
             finished_at = now(), updated_at = now()
         WHERE id = {input.run_id}"
    )
    .update()
    .await;
    if let Err(err) = result {
        tracing::error!(%err, run_id = input.run_id, "failed to finish agent run");
    }
}

/// Fail unfinished `running` agent runs matching `kinds` from before `before`.
pub async fn mark_interrupted(before: chrono::DateTime<chrono::Utc>, message: &str, kinds: &[&str]) -> usize {
    if kinds.is_empty() {
        return 0;
    }
    let before_ms = before.timestamp_millis();
    let kind_strings: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
    let result = db::query!(
        "UPDATE agent_runs
         SET status = 'failed', error = {message}, finished_at = now(), updated_at = now()
         WHERE status = 'running'
           AND kind IN ({...kind_strings})
           AND finished_at IS NULL
           AND started_at < to_timestamp({before_ms}::double precision / 1000)
         RETURNING id"
    )
    .update_returning_all()
    .await;
    match result {
        Ok(rows) => rows.len(),
        Err(err) => {
            tracing::error!(%err, "failed to mark interrupted agent runs");
            0
        }
    }
}

pub async fn count_by_status() -> laravel::Result<AgentRunCounts> {
    let rows = db::query!("SELECT status, count(*)::bigint AS value FROM agent_runs GROUP BY status")
        .select()
        .await?;
    let mut out = AgentRunCounts::default();
    for row in rows {
        let status: String = row.try_get("status")?;
        let value: i64 = row.try_get("value")?;
        match status.as_str() {
            "running" => out.running = value,
            "success" => out.success = value,
            "failed" => out.failed = value,
            "timed_out" => out.timed_out = value,
            "budget_exhausted" => out.budget_exhausted = value,
            _ => {}
        }
    }
    Ok(out)
}

pub async fn list_runs(filter: &AgentRunFilter) -> laravel::Result<AgentRunPage> {
    let mut query = db::table("agent_runs");
    if let Some(repo) = &filter.repo {
        let escaped = repo.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let by_repo = db::raw!("COALESCE(repo, '') ILIKE {pattern}");
        let by_label = db::raw!("label ILIKE {pattern}");
        query = query.filter(by_repo | by_label);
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
    let rows: Vec<AgentRun> = query
        .order_by(col("created_at").desc())
        .order_by(col("id").desc())
        .limit(limit as u64)
        .offset(offset as u64)
        .get()
        .await?;
    Ok(AgentRunPage { rows, total })
}

pub async fn get_run(id: i64) -> laravel::Result<Option<AgentRun>> {
    db::query!("SELECT * FROM agent_runs WHERE id = {id} LIMIT 1")
        .select_one_as::<AgentRun>()
        .await
}

pub async fn list_steps(run_id: i64) -> laravel::Result<Vec<AgentRunStep>> {
    db::query!("SELECT * FROM agent_run_steps WHERE run_id = {run_id} ORDER BY seq ASC, id ASC")
        .select_as::<AgentRunStep>()
        .await
}
