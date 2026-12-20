use std::fs;

use laravel::console::{Console, command};
use laravel::container::Inject;
use laravel::prelude::*;

use crate::config::PrAgentConfig;
use crate::review::tools;

/// One-shot review / describe / improve against a PR.
#[command("review")]
async fn review(
    console: &mut Console,
    cfg: Inject<PrAgentConfig>,
    #[arg(long)] repo: String,
    #[arg(long)] pr: i32,
    #[arg(long, default_value = "review")] tool: String,
    #[arg(long)] private_key: Option<String>,
    #[arg(long)] no_publish: bool,
) -> laravel::Result<()> {
    let Some((owner, repo_name)) = repo.split_once('/') else {
        return Err(std::io::Error::other("--repo must be owner/name").into());
    };
    let private_key = resolve_key(private_key.as_deref(), &cfg.private_key_pem);
    let publish = !no_publish;

    let (markdown, summary, command_name) = match tool.as_str() {
        "describe" => {
            let result = tools::run_describe(
                &cfg,
                owner,
                repo_name,
                pr,
                &private_key,
                Some(tools::describe::DescribeOptions {
                    publish: Some(publish),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|err| std::io::Error::other(err))?;
            (
                result.markdown,
                serde_json::json!({
                    "tool": "describe",
                    "model": result.model,
                    "promptTokens": result.prompt_tokens,
                    "completionTokens": result.completion_tokens,
                }),
                "describe",
            )
        }
        "improve" => {
            let result = tools::run_improve(
                &cfg,
                owner,
                repo_name,
                pr,
                &private_key,
                Some(tools::improve::ImproveOptions {
                    publish: Some(publish),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|err| std::io::Error::other(err))?;
            (
                result.markdown,
                serde_json::json!({
                    "tool": "improve",
                    "model": result.model,
                    "promptTokens": result.prompt_tokens,
                    "completionTokens": result.completion_tokens,
                }),
                "improve",
            )
        }
        _ => {
            let result = tools::run_review(
                &cfg,
                owner,
                repo_name,
                pr,
                &private_key,
                Some(tools::review::ReviewOptions {
                    publish: Some(publish),
                    extra_instructions: None,
                }),
            )
            .await
            .map_err(|err| std::io::Error::other(err))?;
            (
                result.markdown,
                serde_json::json!({
                    "model": result.model,
                    "promptTokens": result.prompt_tokens,
                    "completionTokens": result.completion_tokens,
                    "cachedTokens": result.cached_tokens,
                    "remainingFiles": result.remaining_files.len(),
                }),
                "review",
            )
        }
    };

    console.line(serde_json::to_string_pretty(&summary).unwrap_or_default());
    console.line("\n--- MARKDOWN ---\n");
    console.line(markdown);

    let mut extra = serde_json::Map::new();
    extra.insert("command".to_string(), serde_json::json!(command_name));
    extra.insert("pr_url_short".to_string(), serde_json::json!(format!("{repo}#{pr}")));
    extra.insert("model".to_string(), serde_json::json!(""));
    extra.insert("error".to_string(), serde_json::json!(""));
    crate::services::analytics::append_analytics_event(&cfg.analytics_dir, "Generated code suggestions", &extra).await;
    Ok(())
}

fn resolve_key(explicit: Option<&str>, configured: &str) -> String {
    if let Some(path) = explicit {
        return fs::read_to_string(path).unwrap_or_default();
    }
    if !configured.trim().is_empty() {
        return configured.to_string();
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/code".to_string());
    fs::read_to_string(format!("{home}/.hermes/keys/pr-agent-key.pem")).unwrap_or_default()
}
