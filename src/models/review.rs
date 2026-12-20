use laravel::model::model;
use laravel::time::Timestamp;

#[model(table = "reviews")]
pub struct Review {
    pub id: i64,
    pub owner: String,
    pub repo: String,
    pub pr: i32,
    #[default]
    pub kind: String,
    #[default]
    pub status: String,
    pub model: Option<String>,
    pub served_model: Option<String>,
    pub markdown: Option<String>,
    pub score: Option<String>,
    pub error: Option<String>,
    pub github_comment_id: Option<String>,
    pub head_sha: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Review {
    pub fn extract_score(data: Option<&serde_json::Value>) -> Option<String> {
        let review = data?.get("review")?.as_object()?;
        match review.get("score")? {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) if s.is_empty() => None,
            serde_json::Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        }
    }
}
