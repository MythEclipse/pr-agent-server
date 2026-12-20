use app::config::PrAgentConfig;
use laravel::config::Env;

fn env_of(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn legacy_defaults_are_preserved() {
    let cfg = PrAgentConfig::load(&Env::default());
    assert_eq!(cfg.port, 4023);
    assert_eq!(cfg.model, "claude-sonnet-5-5");
    assert_eq!(cfg.model_review, "claude-sonnet-5-5");
    assert_eq!(cfg.model_describe, "claude-sonnet-5-5");
    assert_eq!(cfg.model_improve, "claude-sonnet-5-5");
    assert_eq!(
        cfg.fallback_models,
        vec!["claude-opus-5-5", "claude-haiku-4-5-20251001"]
    );
    assert_eq!(cfg.web_origin, "http://localhost:5173");
    assert_eq!(cfg.llm_base_url, "https://9router.asepharyana.my.id/v1");
    assert_eq!(cfg.github_base_url, "https://api.github.com");
    assert_eq!(cfg.queue_backend, "memory");
    assert_eq!(cfg.analytics_dir, "/var/lib/pr-agent-server/analytics");
    assert!(cfg.allowed_emails.is_empty());
    assert!(!cfg.google_enabled());
}

#[test]
fn legacy_env_vars_produce_expected_typed_values() {
    let env = env_of(&[
        ("PORT", "4123"),
        ("PR_AGENT_MODEL", "m-base"),
        ("PR_AGENT_MODEL_REVIEW", "m-review"),
        ("PR_AGENT_MODEL_DESCRIBE", "m-describe"),
        ("PR_AGENT_MODEL_IMPROVE", "m-improve"),
        ("PR_AGENT_FALLBACK_MODELS", " fallback-a , fallback-b,, "),
        ("PR_AGENT_MAX_MODEL_TOKENS", "50000"),
        ("PR_AGENT_CUSTOM_MODEL_MAX_TOKENS", "64000"),
        ("PR_AGENT_AI_TIMEOUT", "2"),
        ("PR_AGENT_TEMPERATURE", "25"),
        ("AUTH_ALLOWED_EMAILS", " Owner@Example.com , second@example.com "),
        ("WEB_ORIGIN", "https://dashboard.example.com"),
        ("GITHUB_WEBHOOK_SECRET", "secret"),
        ("GITHUB_API_BASE", "https://ghe.example.com/api/v3"),
        ("OPENAI_API_BASE", "https://llm.example.com/v1"),
        ("QUEUE_BACKEND", "db"),
        ("PR_AGENT_ANALYTICS_DIR", "/tmp/analytics-test"),
        ("GOOGLE_CLIENT_ID", "id"),
        ("GOOGLE_CLIENT_SECRET", "secret"),
    ]);
    let cfg = PrAgentConfig::load(&env);
    assert_eq!(cfg.port, 4123);
    assert_eq!(cfg.model, "m-base");
    assert_eq!(cfg.model_review, "m-review");
    assert_eq!(cfg.model_describe, "m-describe");
    assert_eq!(cfg.model_improve, "m-improve");
    assert_eq!(cfg.fallback_models, vec!["fallback-a", "fallback-b"]);
    assert_eq!(cfg.max_model_tokens, 50_000);
    assert_eq!(cfg.custom_model_max_tokens, 64_000);
    assert_eq!(cfg.ai_timeout_ms, 2000);
    assert_eq!(cfg.temperature, 0.25);
    assert_eq!(cfg.allowed_emails, vec!["owner@example.com", "second@example.com"]);
    assert_eq!(cfg.web_origin, "https://dashboard.example.com");
    assert_eq!(cfg.webhook_secret, "secret");
    assert_eq!(cfg.github_base_url, "https://ghe.example.com/api/v3");
    assert_eq!(cfg.llm_base_url, "https://llm.example.com/v1");
    assert_eq!(cfg.queue_backend, "db");
    assert_eq!(cfg.analytics_dir, "/tmp/analytics-test");
    assert!(cfg.google_enabled());
}

#[test]
fn fallback_models_fall_back_to_single_model_when_unset() {
    let env = env_of(&[("PR_AGENT_MODEL", "only-model")]);
    let cfg = PrAgentConfig::load(&env);
    assert_eq!(cfg.model_review, "only-model");
    assert_eq!(cfg.model_describe, "only-model");
    assert_eq!(cfg.model_improve, "only-model");
    assert_eq!(
        cfg.fallback_models,
        vec!["claude-opus-5-5", "claude-haiku-4-5-20251001"]
    );
}

#[test]
fn explicit_token_cap_and_model_windows_interact() {
    let mut cfg = PrAgentConfig::load(&Env::default());
    assert_eq!(cfg.model_token_limit("claude-sonnet-5-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-opus-5-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-haiku-4-5-20251001"), 200_000);
    assert_eq!(cfg.model_token_limit("unknown-model"), 128_000);
    cfg.custom_model_max_tokens = 300_000;
    assert_eq!(cfg.model_token_limit("unknown-model"), 300_000);
    cfg.max_model_tokens = 100_000;
    assert_eq!(cfg.model_token_limit("claude-sonnet-5-5"), 100_000);
}

#[test]
fn allowlist_is_fail_closed_and_exact() {
    let cfg = PrAgentConfig::load(&Env::default());
    assert!(!cfg.is_email_allowed("anyone@example.com"));
    let cfg = PrAgentConfig::load(&env_of(&[("AUTH_ALLOWED_EMAILS", "owner@example.com")]));
    assert!(cfg.is_email_allowed("OWNER@example.com"));
    assert!(!cfg.is_email_allowed("owner@example.com.evil"));
}
