use laravel::model::model;
use laravel::time::Timestamp;

#[model(table = "review_queue_jobs")]
pub struct ReviewQueueJob {
    pub id: i64,
    pub key: String,
    pub owner: String,
    pub repo: String,
    pub pr: i32,
    #[default]
    pub state: String,
    #[default]
    pub attempts: i32,
    pub head_sha: Option<String>,
    #[default]
    pub rerun_requested: bool,
    pub run_after: Timestamp,
    pub last_error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl ReviewQueueJob {
    pub fn queue_key(owner: &str, repo: &str, pr: i32) -> String {
        format!("{owner}/{repo}#{pr}")
    }
}
