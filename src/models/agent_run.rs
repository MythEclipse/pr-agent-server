use laravel::model::model;
use laravel::time::Timestamp;

#[model(table = "agent_runs")]
pub struct AgentRun {
    pub id: i64,
    pub label: String,
    #[default]
    pub kind: String,
    pub repo: Option<String>,
    pub pr: Option<i32>,
    #[default]
    pub status: String,
    pub model: String,
    pub served_model: Option<String>,
    #[default]
    pub tool_name: String,
    #[default]
    pub max_turns: i32,
    #[default]
    pub turns_used: i32,
    #[default]
    pub tool_calls_count: i32,
    #[default]
    pub prompt_tokens: i64,
    #[default]
    pub completion_tokens: i64,
    #[default]
    pub total_tokens: i64,
    pub prompt: String,
    pub final_response: Option<String>,
    pub error: Option<String>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[model(table = "agent_run_steps")]
pub struct AgentRunStep {
    pub id: i64,
    pub run_id: i64,
    pub seq: i32,
    pub turn: i32,
    pub step_type: String,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub command: Option<String>,
    pub content: Option<String>,
    pub exit_code: Option<i32>,
    #[default]
    pub timed_out: bool,
    #[default]
    pub truncated_bytes: i32,
    pub duration_ms: Option<i32>,
    pub prompt_tokens: Option<i32>,
    pub completion_tokens: Option<i32>,
    pub created_at: Timestamp,
}
