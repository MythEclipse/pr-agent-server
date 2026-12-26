use std::collections::HashMap;
use std::fs;

use laravel::config::{Env, Section};

/// Legacy `PR_AGENT_*` configuration, mirroring `settings/configuration.toml`
/// defaults with env-var overrides. Every production env name is accepted
/// unchanged so an existing deployment keeps working without edits.
#[derive(Debug, Clone)]
pub struct PrAgentConfig {
    // model routing
    pub model: String,
    pub model_review: String,
    pub model_describe: String,
    pub model_improve: String,
    pub fallback_models: Vec<String>,
    pub max_model_tokens: i64,
    pub custom_model_max_tokens: i64,
    pub ai_timeout_ms: u64,
    pub temperature: f64,
    // review features
    pub require_score_review: bool,
    pub require_tests_review: bool,
    pub require_estimate_effort_to_review: bool,
    pub require_security_review: bool,
    pub require_can_be_split_review: bool,
    pub require_estimate_contribution_time_cost: bool,
    pub require_todo_scan: bool,
    pub num_max_findings: i64,
    pub persistent_comment: bool,
    pub inline_key_issues: bool,
    pub publish_output_no_suggestions: bool,
    pub enable_help_text: bool,
    pub enable_review_coverage_footer: bool,
    pub enable_intro_text: bool,
    pub extra_instructions: String,
    pub final_update_message: bool,
    // pr_description
    pub desc_max_ai_calls: i64,
    pub desc_enable_large_pr_handling: bool,
    pub desc_enable_pr_type: bool,
    pub desc_enable_pr_description: bool,
    pub desc_enable_pr_diagram: bool,
    pub desc_publish_description_as_comment: bool,
    pub desc_publish_labels: bool,
    pub desc_final_update_message: bool,
    // git/diff
    pub patch_extra_lines_before: i64,
    pub patch_extra_lines_after: i64,
    pub patch_extension_skip_types: Vec<String>,
    pub allow_dynamic_context: bool,
    pub max_extra_lines_before_dynamic_context: i64,
    pub max_description_tokens: i64,
    pub max_commits_tokens: i64,
    pub output_buffer_soft_threshold: i64,
    pub output_buffer_hard_threshold: i64,
    // github
    pub github_base_url: String,
    pub github_deployment_type: String,
    pub github_app_id: String,
    pub publish_as_check_run: bool,
    pub rate_limit_retries: i64,
    pub rate_limit_delay_sec: i64,
    // llm
    pub llm_base_url: String,
    pub llm_api_key: String,
    // deployment / surface
    pub app_dir: String,
    pub analytics_dir: String,
    pub analytics_token: String,
    pub webhook_secret: String,
    pub discord_webhook_url: String,
    pub discord_alert_webhook_url: String,
    pub private_key_pem: String,
    pub allowed_emails: Vec<String>,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub web_origin: String,
    pub port: u16,
    pub queue_backend: String,
    pub app_base_path: String,
}

#[derive(Clone, Section)]
pub struct PrAgentSection {
    #[env(with = load_pr_agent)]
    pub config: Option<PrAgentConfig>,
}

fn load_pr_agent(env: &Env) -> Option<PrAgentConfig> {
    Some(PrAgentConfig::load(env))
}

fn get_str(env: &Env, key: &str) -> Option<String> {
    env.get::<String>(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn str_or(env: &Env, key: &str, default: &str) -> String {
    get_str(env, key).unwrap_or_else(|| default.to_string())
}

fn env_int(env: &Env, key: &str, default: i64) -> i64 {
    env.get::<i64>(key).unwrap_or(default)
}

fn env_bool(env: &Env, key: &str, default: bool) -> bool {
    match get_str(env, key) {
        Some(value) => value.eq_ignore_ascii_case("true"),
        None => default,
    }
}

pub(crate) const DEFAULT_FALLBACK_MODELS: &[&str] = &["claude-opus-5-5", "claude-haiku-4-5-20251001"];

pub(crate) fn parse_fallback_models(raw: &str) -> Vec<String> {
    if let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw) {
        return items
            .into_iter()
            .map(|item| match item {
                serde_json::Value::String(s) => s.trim().to_string(),
                other => other.to_string().trim().to_string(),
            })
            .filter(|s| !s.is_empty())
            .collect();
    }
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_allowlist(raw: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for entry in raw.split(',') {
        let normalized = entry.trim().to_lowercase();
        if !normalized.is_empty() && !seen.contains(&normalized) {
            seen.push(normalized);
        }
    }
    seen
}

fn read_key(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn resolve_private_key_pem(env: &Env, app_dir: &str) -> String {
    let env_path = get_str(env, "PRIVATE_KEY_PATH").or_else(|| get_str(env, "PR_AGENT_KEY_PATH"));
    let primary = env_path.unwrap_or_else(|| format!("{app_dir}/private-key.pem"));
    let first = read_key(&primary);
    if !first.is_empty() {
        return first;
    }
    read_key(&format!("{app_dir}/private-key.pem"))
}

impl Default for PrAgentConfig {
    fn default() -> Self {
        Self::load(&Env::default())
    }
}

impl PrAgentConfig {
    pub fn load(env: &Env) -> Self {
        let app_dir = str_or(env, "PR_AGENT_APP_DIR", "/var/lib/pr-agent-server");
        let model = str_or(env, "PR_AGENT_MODEL", "claude-sonnet-5-5");
        let fallback_models = match get_str(env, "PR_AGENT_FALLBACK_MODELS") {
            Some(raw) => parse_fallback_models(&raw),
            None => DEFAULT_FALLBACK_MODELS.iter().map(|m| (*m).to_string()).collect(),
        };

        let file_key = fs::read_to_string(format!("{app_dir}/omniroute_key"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let llm_api_key = get_str(env, "OMNIROUTE_API_KEY")
            .or_else(|| get_str(env, "ANTHROPIC_API_KEY"))
            .or_else(|| get_str(env, "OPENAI_API_KEY"))
            .or_else(|| (!file_key.is_empty()).then_some(file_key))
            .unwrap_or_default();
        let llm_base_url = str_or(env, "OPENAI_API_BASE", "https://9router.asepharyana.my.id/v1");

        let allowed_emails = parse_allowlist(&str_or(env, "AUTH_ALLOWED_EMAILS", ""));

        Self {
            model: model.clone(),
            model_review: get_str(env, "PR_AGENT_MODEL_REVIEW")
                .or_else(|| get_str(env, "PR_AGENT_MODEL"))
                .unwrap_or_else(|| "claude-sonnet-5-5".to_string()),
            model_describe: get_str(env, "PR_AGENT_MODEL_DESCRIBE")
                .or_else(|| get_str(env, "PR_AGENT_MODEL"))
                .unwrap_or_else(|| "claude-sonnet-5-5".to_string()),
            model_improve: get_str(env, "PR_AGENT_MODEL_IMPROVE")
                .or_else(|| get_str(env, "PR_AGENT_MODEL"))
                .unwrap_or_else(|| "claude-sonnet-5-5".to_string()),
            fallback_models,
            max_model_tokens: env_int(env, "PR_AGENT_MAX_MODEL_TOKENS", 0),
            custom_model_max_tokens: env_int(env, "PR_AGENT_CUSTOM_MODEL_MAX_TOKENS", 128000),
            ai_timeout_ms: (env_int(env, "PR_AGENT_AI_TIMEOUT", 600).max(1) as u64) * 1000,
            temperature: env_int(env, "PR_AGENT_TEMPERATURE", 20) as f64 / 100.0,
            require_score_review: env_bool(env, "PR_AGENT_REQUIRE_SCORE", true),
            require_tests_review: env_bool(env, "PR_AGENT_REQUIRE_TESTS", true),
            require_estimate_effort_to_review: env_bool(env, "PR_AGENT_REQUIRE_EFFORT", true),
            require_security_review: env_bool(env, "PR_AGENT_REQUIRE_SECURITY", true),
            require_can_be_split_review: env_bool(env, "PR_AGENT_REQUIRE_SPLIT", false),
            require_estimate_contribution_time_cost: env_bool(env, "PR_AGENT_REQUIRE_TIME_COST", false),
            require_todo_scan: env_bool(env, "PR_AGENT_REQUIRE_TODO", false),
            num_max_findings: env_int(env, "PR_AGENT_MAX_FINDINGS", 3),
            persistent_comment: env_bool(env, "PR_AGENT_PERSISTENT_COMMENT", true),
            inline_key_issues: env_bool(env, "PR_AGENT_INLINE_KEY_ISSUES", false),
            publish_output_no_suggestions: env_bool(env, "PR_AGENT_PUBLISH_NO_SUGGESTIONS", true),
            enable_help_text: env_bool(env, "PR_AGENT_ENABLE_HELP_TEXT", false),
            enable_review_coverage_footer: env_bool(env, "PR_AGENT_ENABLE_COVERAGE_FOOTER", true),
            enable_intro_text: env_bool(env, "PR_AGENT_ENABLE_INTRO", true),
            extra_instructions: str_or(env, "PR_AGENT_EXTRA_INSTRUCTIONS", ""),
            final_update_message: env_bool(env, "PR_AGENT_FINAL_UPDATE", true),
            desc_max_ai_calls: env_int(env, "PR_AGENT_MAX_AI_CALLS", 4),
            desc_enable_large_pr_handling: env_bool(env, "PR_AGENT_LARGE_PR_HANDLING", true),
            desc_enable_pr_type: env_bool(env, "PR_AGENT_DESC_ENABLE_TYPE", true),
            desc_enable_pr_description: env_bool(env, "PR_AGENT_DESC_ENABLE_DESCRIPTION", true),
            desc_enable_pr_diagram: env_bool(env, "PR_AGENT_DESC_ENABLE_DIAGRAM", true),
            desc_publish_description_as_comment: env_bool(env, "PR_AGENT_DESC_PUBLISH_AS_COMMENT", false),
            desc_publish_labels: env_bool(env, "PR_AGENT_DESC_PUBLISH_LABELS", false),
            desc_final_update_message: env_bool(env, "PR_AGENT_DESC_FINAL_UPDATE", true),
            patch_extra_lines_before: env_int(env, "PR_AGENT_PATCH_EXTRA_BEFORE", 5),
            patch_extra_lines_after: env_int(env, "PR_AGENT_PATCH_EXTRA_AFTER", 1),
            patch_extension_skip_types: vec![".md".to_string(), ".txt".to_string()],
            allow_dynamic_context: env_bool(env, "PR_AGENT_DYNAMIC_CONTEXT", true),
            max_extra_lines_before_dynamic_context: env_int(env, "PR_AGENT_MAX_DYNAMIC_CONTEXT", 10),
            max_description_tokens: env_int(env, "PR_AGENT_MAX_DESCRIPTION_TOKENS", 500),
            max_commits_tokens: env_int(env, "PR_AGENT_MAX_COMMITS_TOKENS", 500),
            output_buffer_soft_threshold: env_int(env, "PR_AGENT_OUTPUT_SOFT", 1500),
            output_buffer_hard_threshold: env_int(env, "PR_AGENT_OUTPUT_HARD", 1000),
            github_base_url: str_or(env, "GITHUB_API_BASE", "https://api.github.com"),
            github_deployment_type: str_or(env, "GITHUB__DEPLOYMENT_TYPE", "app"),
            github_app_id: get_str(env, "GITHUB_APP_ID")
                .or_else(|| get_str(env, "PR_AGENT_APP_ID"))
                .unwrap_or_else(|| "4319749".to_string()),
            publish_as_check_run: env_bool(env, "PR_AGENT_PUBLISH_CHECK_RUN", false),
            rate_limit_retries: env_int(env, "PR_AGENT_RATE_LIMIT_RETRIES", 5),
            rate_limit_delay_sec: env_int(env, "PR_AGENT_RATE_LIMIT_DELAY", 2),
            llm_base_url,
            llm_api_key,
            analytics_dir: str_or(env, "PR_AGENT_ANALYTICS_DIR", "/var/lib/pr-agent-server/analytics"),
            analytics_token: str_or(env, "PR_AGENT_ANALYTICS_TOKEN", ""),
            webhook_secret: get_str(env, "GITHUB_WEBHOOK_SECRET")
                .or_else(|| get_str(env, "PR_AGENT_WEBHOOK_SECRET"))
                .unwrap_or_default(),
            discord_webhook_url: str_or(env, "DISCORD_WEBHOOK_URL", ""),
            discord_alert_webhook_url: str_or(env, "DISCORD_ALERT_WEBHOOK_URL", ""),
            private_key_pem: resolve_private_key_pem(env, &app_dir),
            allowed_emails,
            google_client_id: get_str(env, "GOOGLE_CLIENT_ID"),
            google_client_secret: get_str(env, "GOOGLE_CLIENT_SECRET"),
            web_origin: get_str(env, "WEB_ORIGIN")
                .or_else(|| get_str(env, "APP_URL"))
                .unwrap_or_else(|| "http://localhost:5173".to_string()),
            port: env
                .get::<u16>("PORT")
                .or_else(|| env.get::<u16>("SERVER_PORT"))
                .unwrap_or(4023),
            queue_backend: str_or(env, "QUEUE_BACKEND", "memory"),
            app_base_path: str_or(env, "APP_BASE_PATH", "."),
            app_dir,
        }
    }

    /// Boot-time guard: name every admin whose address is not on the
    /// allowlist. Such an account can still complete sign-in, but the
    /// per-request allowlist check then answers 401 and the dashboard renders
    /// empty — the exact production lockout this warning exists to surface.
    pub fn admin_lockout_warnings(&self, admin_emails: &[String]) -> Vec<String> {
        admin_emails
            .iter()
            .filter(|email| !self.is_email_allowed(email))
            .map(|email| {
                format!(
                    "admin account {} is not on AUTH_ALLOWED_EMAILS; sign-in succeeds but every request will answer 401. Add the address to AUTH_ALLOWED_EMAILS.",
                    email.trim()
                )
            })
            .collect()
    }

    pub fn is_email_allowed(&self, email: &str) -> bool {
        let target = email.trim().to_lowercase();
        self.allowed_emails.iter().any(|allowed| allowed == &target)
    }

    pub fn google_enabled(&self) -> bool {
        self.google_client_id.is_some() && self.google_client_secret.is_some()
    }

    /// Token window for a model, from the same table as the legacy server.
    /// `PR_AGENT_MAX_MODEL_TOKENS` is an optional ceiling; 0 means no cap.
    pub fn model_token_limit(&self, model: &str) -> i64 {
        let table: HashMap<&str, i64> = HashMap::from([
            ("claude-sonnet-5-5", 1_000_000),
            ("anthropic/claude-sonnet-5-5", 1_000_000),
            ("claude-opus-5-5", 1_000_000),
            ("anthropic/claude-opus-5-5", 1_000_000),
            ("claude-opus-5", 1_000_000),
            ("anthropic/claude-opus-5", 1_000_000),
            ("claude-sonnet-5", 1_000_000),
            ("anthropic/claude-sonnet-5", 1_000_000),
            ("claude-haiku-4-5-20251001", 200_000),
            ("anthropic/claude-haiku-4-5-20251001", 200_000),
            ("gpt-5", 200_000),
            ("gpt-5.6", 1_050_000),
        ]);
        let mut limit = table.get(model).copied().unwrap_or({
            if self.custom_model_max_tokens > 0 {
                self.custom_model_max_tokens
            } else {
                128_000
            }
        });
        if self.max_model_tokens > 0 {
            limit = limit.min(self.max_model_tokens);
        }
        limit
    }
}
