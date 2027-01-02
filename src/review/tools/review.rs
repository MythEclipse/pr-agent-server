use std::collections::HashMap;

use chrono::Utc;
use serde_json::{Map, Value, json};

use crate::config::PrAgentConfig;
use crate::review::diff::{FilePatchInfo, clip_tokens, get_pr_diff};
use crate::review::prompts::review::{REVIEW_SYSTEM_TEMPLATE, REVIEW_USER_TEMPLATE};
use crate::review::template::render_template;
use crate::review::token::{count_prompt_tokens, count_tokens};
use crate::review::yaml::looks_like_tool_call_leak;
use crate::services::github::GitHubProvider;
use crate::services::llm::call_with_fallback;

use super::agent_review::{self, render_review_response};
use super::dependency_facts::{analyse_dependency_pr, render_dependency_facts};
use super::publish::publish_persistent;

pub struct ReviewOptions {
    pub publish: Option<bool>,
    pub extra_instructions: Option<String>,
}

pub struct ReviewResult {
    pub markdown: String,
    pub data: Option<Value>,
    pub model: String,
    pub served_model: Option<String>,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
    pub remaining_files: Vec<String>,
    pub diff: String,
    pub status: String,
    pub head_sha: String,
}

pub async fn run_review(
    cfg: &PrAgentConfig,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
    private_key_pem: &str,
    opts: Option<ReviewOptions>,
) -> Result<ReviewResult, String> {
    let provider = GitHubProvider::new(cfg, repo_owner, repo_name, pr_number, private_key_pem);
    let pr = provider.get_pr().await?;
    if !pr.is_open() {
        tracing::info!(
            owner = repo_owner,
            repo = repo_name,
            pr = pr_number,
            state = %pr.state,
            merged = pr.merged,
            "skipping review: PR is already merged or closed"
        );
        return Ok(ReviewResult {
            markdown: String::new(),
            data: None,
            model: cfg.model_review.clone(),
            served_model: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_tokens: 0,
            remaining_files: Vec::new(),
            diff: String::new(),
            status: "skipped".to_string(),
            head_sha: pr.head_sha,
        });
    }
    let raw_files = provider.get_raw_diff_files().await?;
    let files = provider.get_diff_files().await?;

    let languages: HashMap<String, i64> = provider.get_languages().await.unwrap_or_default();
    let main_language = get_main_pr_language(&languages, &files);

    let description = provider.get_pr_description(true).await?;
    let branch = provider.get_pr_branch().await?;
    let commit_messages_raw = provider.get_commit_messages_str(cfg.max_commits_tokens).await?;
    let commit_messages_str = clip_tokens(&commit_messages_raw, cfg.max_commits_tokens, None, true);
    let title = pr.title.clone();
    let date = Utc::now().format("%Y-%m-%d").to_string();

    let mut vars = Map::new();
    vars.insert("title".to_string(), json!(title));
    vars.insert("branch".to_string(), json!(branch));
    vars.insert("description".to_string(), json!(description));
    vars.insert("language".to_string(), json!(main_language));
    vars.insert("diff".to_string(), json!(""));
    vars.insert("num_pr_files".to_string(), json!(files.len()));
    vars.insert("num_max_findings".to_string(), json!(cfg.num_max_findings));
    vars.insert("require_score".to_string(), json!(cfg.require_score_review));
    vars.insert("require_tests".to_string(), json!(cfg.require_tests_review));
    vars.insert(
        "require_estimate_effort_to_review".to_string(),
        json!(cfg.require_estimate_effort_to_review),
    );
    vars.insert(
        "require_estimate_contribution_time_cost".to_string(),
        json!(cfg.require_estimate_contribution_time_cost),
    );
    vars.insert(
        "require_can_be_split_review".to_string(),
        json!(cfg.require_can_be_split_review),
    );
    vars.insert(
        "require_security_review".to_string(),
        json!(cfg.require_security_review),
    );
    vars.insert("require_todo_scan".to_string(), json!(cfg.require_todo_scan));
    vars.insert("question_str".to_string(), json!(""));
    vars.insert("answer_str".to_string(), json!(""));
    vars.insert(
        "extra_instructions".to_string(),
        json!(
            opts.as_ref()
                .and_then(|o| o.extra_instructions.clone())
                .unwrap_or_else(|| cfg.extra_instructions.clone())
        ),
    );
    vars.insert("skills_context".to_string(), json!(""));
    vars.insert("repo_context".to_string(), json!(""));
    vars.insert("commit_messages_str".to_string(), json!(commit_messages_str));
    vars.insert("custom_labels".to_string(), json!(""));
    vars.insert("enable_custom_labels".to_string(), json!(false));
    vars.insert("is_ai_metadata".to_string(), json!(false));
    vars.insert("related_tickets".to_string(), json!([]));
    vars.insert("duplicate_prompt_examples".to_string(), json!(false));
    vars.insert("date".to_string(), json!(date));
    let vars_value = Value::Object(vars);

    let prompt_tokens = count_prompt_tokens(
        REVIEW_SYSTEM_TEMPLATE,
        REVIEW_USER_TEMPLATE,
        &vars_value,
        render_template,
    );

    let PrDiff { diff, remaining_files } = {
        let result = get_pr_diff(&files, prompt_tokens, &cfg.model_review, cfg, &languages);
        PrDiff {
            diff: result.diff,
            remaining_files: result.remaining_files,
        }
    };

    let publish = opts.as_ref().and_then(|o| o.publish).unwrap_or(true);
    let dep_report = analyse_dependency_pr(&raw_files);
    let dep_facts = render_dependency_facts(&dep_report);
    let render = |content: &str| render_review_response(content, cfg);

    if files.is_empty() || (diff.trim().is_empty() && remaining_files.is_empty()) {
        let fallback_body = if !dep_facts.is_empty() {
            "## PR Reviewer Guide 🔍\n\nNo reviewable code changes found (dependency/lockfile-only bump)."
        } else {
            "## PR Reviewer Guide 🔍\n\nNo reviewable code changes found."
        };
        let Some(fallback_md) = publish_review_markdown(
            cfg,
            &provider,
            repo_owner,
            repo_name,
            pr_number,
            &pr.head_sha,
            fallback_body,
            &dep_facts,
            publish,
        )
        .await?
        else {
            return Ok(ReviewResult {
                markdown: String::new(),
                data: None,
                model: cfg.model_review.clone(),
                served_model: None,
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: 0,
                head_sha: pr.head_sha,
                remaining_files: Vec::new(),
                diff: String::new(),
                status: "skipped".to_string(),
            });
        };
        return Ok(ReviewResult {
            markdown: fallback_md,
            data: Some(json!({})),
            model: cfg.model_review.clone(),
            served_model: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_tokens: 0,
            head_sha: pr.head_sha,
            remaining_files: Vec::new(),
            diff: String::new(),
            status: "success".to_string(),
        });
    }

    match agent_review::run_agent_review(
        cfg,
        repo_owner,
        repo_name,
        pr_number,
        &files,
        vars_value.as_object().unwrap_or(&Map::new()),
        &dep_facts,
    )
    .await
    {
        Ok(outcome) => {
            let Some(with_facts) = publish_review_markdown(
                cfg,
                &provider,
                repo_owner,
                repo_name,
                pr_number,
                &pr.head_sha,
                &outcome.markdown,
                &dep_facts,
                publish,
            )
            .await?
            else {
                return Ok(ReviewResult {
                    markdown: String::new(),
                    data: None,
                    model: agent_review_model(cfg),
                    served_model: outcome.served_model,
                    prompt_tokens: outcome.prompt_tokens,
                    completion_tokens: outcome.completion_tokens,
                    cached_tokens: 0,
                    remaining_files: Vec::new(),
                    diff: String::new(),
                    status: "skipped".to_string(),
                    head_sha: pr.head_sha,
                });
            };
            return Ok(ReviewResult {
                markdown: with_facts,
                data: Some(outcome.data),
                model: agent_review_model(cfg),
                served_model: outcome.served_model,
                prompt_tokens: outcome.prompt_tokens,
                completion_tokens: outcome.completion_tokens,
                cached_tokens: 0,
                remaining_files: Vec::new(),
                diff: String::new(),
                status: "success".to_string(),
                head_sha: pr.head_sha,
            });
        }
        Err(err) => {
            tracing::warn!(
                owner = repo_owner,
                repo = repo_name,
                pr = pr_number,
                error = %err,
                "Hermes agent review failed; falling back to one-shot review"
            );
        }
    }

    let mut full_vars = vars_value.as_object().cloned().unwrap_or_default();
    full_vars.insert("diff".to_string(), json!(diff));
    let full_vars = Value::Object(full_vars);
    let system_prompt = format!(
        "{}\n\nIMPORTANT (one-shot mode): You have NO tools, NO shell, and NO workspace access in this call. \
Do NOT emit `<tool_calls>`, `<tool_call>`, or `execute.call` blocks. Analyze only the diff provided in the user message \
and output ONLY the `$PRReview` YAML object starting with `review:`.",
        render_template(REVIEW_SYSTEM_TEMPLATE, &full_vars)?
    );
    let user_prompt = render_template(REVIEW_USER_TEMPLATE, &full_vars)?;

    let mut models = vec![cfg.model_review.clone()];
    models.extend(cfg.fallback_models.iter().cloned());
    let validate = |content: &str, _model: &str| -> Option<String> {
        if render(content).is_none() {
            if looks_like_tool_call_leak(content) {
                Some("model emitted a tool call instead of review YAML".to_string())
            } else {
                Some("failed to parse review response into markdown".to_string())
            }
        } else {
            None
        }
    };
    let llm = call_with_fallback(
        &models,
        &system_prompt,
        &user_prompt,
        Some(cfg.temperature),
        cfg,
        2,
        Some(&validate),
    )
    .await?;

    let Some((markdown, data)) = render(&llm.content) else {
        return Err("All models failed: failed to parse review response into markdown".to_string());
    };

    let published = if !remaining_files.is_empty() {
        format!("{markdown}\n\n{}", large_pr_notice(&remaining_files))
    } else {
        markdown
    };
    let Some(with_facts) = publish_review_markdown(
        cfg,
        &provider,
        repo_owner,
        repo_name,
        pr_number,
        &pr.head_sha,
        &published,
        &dep_facts,
        publish,
    )
    .await?
    else {
        return Ok(ReviewResult {
            markdown: String::new(),
            data: None,
            model: llm.model,
            served_model: llm.served_model,
            prompt_tokens: if llm.usage.prompt_tokens > 0 {
                llm.usage.prompt_tokens
            } else {
                prompt_tokens
            },
            completion_tokens: llm.usage.completion_tokens,
            cached_tokens: llm.usage.cached_tokens,
            remaining_files,
            diff,
            status: "skipped".to_string(),
            head_sha: pr.head_sha,
        });
    };

    Ok(ReviewResult {
        markdown: with_facts,
        data: Some(data),
        model: llm.model,
        served_model: llm.served_model,
        prompt_tokens: if llm.usage.prompt_tokens > 0 {
            llm.usage.prompt_tokens
        } else {
            prompt_tokens
        },
        completion_tokens: llm.usage.completion_tokens,
        cached_tokens: llm.usage.cached_tokens,
        remaining_files,
        diff,
        status: "success".to_string(),
        head_sha: pr.head_sha,
    })
}

fn agent_review_model(cfg: &PrAgentConfig) -> String {
    ["PR_AGENT_HERMES_MODEL", "PR_AGENT_AGENT_MODEL", "PR_AGENT_MODEL"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
        .or_else(|| (!cfg.model_review.trim().is_empty()).then(|| cfg.model_review.clone()))
        .unwrap_or_else(|| "hermes-agent".to_string())
}

/// Shared publish path for the agent review and the one-shot fallback.
/// Returns `None` when the PR closed while the review was running.
async fn publish_review_markdown(
    cfg: &PrAgentConfig,
    provider: &GitHubProvider<'_>,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
    head_sha: &str,
    published: &str,
    dep_facts: &str,
    publish: bool,
) -> Result<Option<String>, String> {
    let with_facts = if dep_facts.is_empty() {
        published.to_string()
    } else {
        format!("{dep_facts}\n\n{published}")
    };

    if publish && !with_facts.is_empty() {
        if let Ok(false) = provider.fetch_pr_is_open().await {
            tracing::info!(
                owner = repo_owner,
                repo = repo_name,
                pr = pr_number,
                "skipping review publish: PR was merged or closed during analysis"
            );
            return Ok(None);
        }
        if cfg.persistent_comment {
            publish_persistent(
                provider,
                &with_facts,
                "## PR Reviewer Guide 🔍",
                "review",
                cfg.final_update_message,
            )
            .await?;
        } else {
            provider
                .publish_comment(
                    &format!("{with_facts}\n\n#### (Review updated until commit {head_sha})"),
                    false,
                )
                .await?;
        }
    }

    Ok(Some(with_facts))
}

struct PrDiff {
    diff: String,
    remaining_files: Vec<String>,
}

/// Disclosure appended to the comment when part of the diff was not sent.
pub fn large_pr_notice(remaining_files: &[String]) -> String {
    let shown: Vec<&String> = remaining_files.iter().take(20).collect();
    let more = remaining_files.len().saturating_sub(shown.len());
    let list = shown.iter().map(|f| format!("- `{f}`")).collect::<Vec<_>>().join("\n");
    let overflow = if more > 0 {
        format!("\n- …and {more} more")
    } else {
        String::new()
    };
    [
        "---",
        "",
        &format!(
            "**⚠️ Partial review — {} file(s) were not analysed.**",
            remaining_files.len()
        ),
        "",
        "This PR's diff exceeded the prompt budget, so the files below were dropped",
        "before the review ran. Their contents were never seen by the model, and any",
        "assessment above does not cover them.",
        "",
        &format!("{list}{overflow}"),
    ]
    .join("\n")
}

fn get_main_pr_language(languages: &HashMap<String, i64>, files: &[FilePatchInfo]) -> String {
    if languages.is_empty() || files.is_empty() {
        return String::new();
    }
    let mut entries: Vec<(&String, &i64)> = languages.iter().collect();
    entries.sort_by(|a, b| b.1.cmp(a.1));
    let top = entries[0].0.to_lowercase();
    let ext = files[0].filename.split('.').next_back().unwrap_or("").to_lowercase();
    let map: HashMap<&str, &str> = HashMap::from([
        ("python", "Python"),
        ("typescript", "TypeScript"),
        ("javascript", "JavaScript"),
        ("go", "Go"),
        ("rust", "Rust"),
        ("java", "Java"),
        ("csharp", "C#"),
        ("cpp", "C++"),
        ("ruby", "Ruby"),
        ("php", "PHP"),
        ("swift", "Swift"),
        ("kotlin", "Kotlin"),
        ("shell", "Shell"),
        ("html", "HTML"),
        ("css", "CSS"),
        ("vue", "Vue"),
        ("scala", "Scala"),
    ]);
    let ext_lang: HashMap<&str, &str> = HashMap::from([
        ("py", "python"),
        ("ts", "typescript"),
        ("tsx", "typescript"),
        ("js", "javascript"),
        ("jsx", "javascript"),
        ("go", "go"),
        ("rs", "rust"),
        ("java", "java"),
        ("cs", "csharp"),
        ("cpp", "cpp"),
        ("rb", "ruby"),
        ("php", "php"),
        ("swift", "swift"),
        ("kt", "kotlin"),
        ("sh", "shell"),
        ("bash", "shell"),
        ("html", "html"),
        ("css", "css"),
        ("vue", "vue"),
        ("scala", "scala"),
    ]);
    let lang_of_ext = ext_lang.get(ext.as_str()).copied().unwrap_or("");
    if !lang_of_ext.is_empty() && lang_of_ext == top {
        return map.get(top.as_str()).copied().unwrap_or(top.as_str()).to_string();
    }
    if !lang_of_ext.is_empty() {
        return map.get(lang_of_ext).copied().unwrap_or(lang_of_ext).to_string();
    }
    map.get(top.as_str()).copied().unwrap_or(top.as_str()).to_string()
}

#[allow(dead_code)]
pub fn count_review_tokens(text: &str) -> usize {
    count_tokens(text)
}
