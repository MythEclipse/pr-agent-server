use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::Utc;
use futures::future::join_all;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::config::PrAgentConfig;
use crate::review::diff::get_pr_multi_diffs;
use crate::review::prompts::suggestions::{SUGGESTIONS_SYSTEM_TEMPLATE, SUGGESTIONS_USER_TEMPLATE};
use crate::review::template::render_template;
use crate::review::token::count_prompt_tokens;
use crate::review::yaml::{load_yaml, looks_like_tool_call_leak};
use crate::services::github::GitHubProvider;
use crate::services::llm::call_with_fallback;

use super::describe::insert_br_after_x_chars;
use super::publish::publish_persistent;

#[derive(Debug, Clone, Default)]
pub struct Suggestion {
    pub relevant_file: String,
    pub language: String,
    pub existing_code: String,
    pub suggestion_content: String,
    pub improved_code: String,
    pub one_sentence_summary: String,
    pub label: String,
    pub score: Option<f64>,
    pub score_why: Option<String>,
    pub relevant_lines_start: Option<f64>,
    pub relevant_lines_end: Option<f64>,
}

impl Suggestion {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("relevant_file".to_string(), json!(self.relevant_file));
        map.insert("language".to_string(), json!(self.language));
        map.insert("existing_code".to_string(), json!(self.existing_code));
        map.insert("suggestion_content".to_string(), json!(self.suggestion_content));
        map.insert("improved_code".to_string(), json!(self.improved_code));
        map.insert("one_sentence_summary".to_string(), json!(self.one_sentence_summary));
        map.insert("label".to_string(), json!(self.label));
        if let Some(score) = self.score {
            map.insert("score".to_string(), json!(score));
        }
        if let Some(why) = &self.score_why {
            map.insert("score_why".to_string(), json!(why));
        }
        if let Some(start) = self.relevant_lines_start {
            map.insert("relevant_lines_start".to_string(), json!(start));
        }
        if let Some(end) = self.relevant_lines_end {
            map.insert("relevant_lines_end".to_string(), json!(end));
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ImproveOptions {
    pub publish: Option<bool>,
    pub extra_instructions: Option<String>,
    pub focus_only_on_problems: Option<bool>,
}

pub struct ImproveResult {
    pub markdown: String,
    pub data: Option<Value>,
    pub model: String,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub status: String,
}

pub async fn run_improve(
    cfg: &PrAgentConfig,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
    private_key_pem: &str,
    opts: Option<ImproveOptions>,
) -> Result<ImproveResult, String> {
    let opts = opts.unwrap_or_default();
    let provider = GitHubProvider::new(cfg, repo_owner, repo_name, pr_number, private_key_pem);
    let pr = provider.get_pr().await?;
    if !pr.is_open() {
        return Ok(ImproveResult {
            markdown: String::new(),
            data: None,
            model: cfg.model_improve.clone(),
            prompt_tokens: 0,
            completion_tokens: 0,
            status: "skipped".to_string(),
        });
    }
    let files = provider.get_diff_files().await?;
    if files.is_empty() {
        return Ok(ImproveResult {
            markdown: String::new(),
            data: None,
            model: cfg.model_improve.clone(),
            prompt_tokens: 0,
            completion_tokens: 0,
            status: "empty".to_string(),
        });
    }

    let focus = opts.focus_only_on_problems.unwrap_or(true);
    let num_code_suggestions = 3;

    let mut base_vars = Map::new();
    base_vars.insert("title".to_string(), json!(pr.title));
    base_vars.insert("date".to_string(), json!(Utc::now().format("%Y-%m-%d").to_string()));
    base_vars.insert("diff_no_line_numbers".to_string(), json!(""));
    base_vars.insert("focus_only_on_problems".to_string(), json!(focus));
    base_vars.insert("num_code_suggestions".to_string(), json!(num_code_suggestions));
    base_vars.insert("is_ai_metadata".to_string(), json!(false));
    base_vars.insert("skills_context".to_string(), json!(""));
    base_vars.insert(
        "extra_instructions".to_string(),
        json!(opts.extra_instructions.clone().unwrap_or_default()),
    );
    base_vars.insert("repo_context".to_string(), json!(""));
    base_vars.insert("duplicate_prompt_examples".to_string(), json!(false));
    let base_value = Value::Object(base_vars);

    let prompt_tokens = count_prompt_tokens(
        SUGGESTIONS_SYSTEM_TEMPLATE,
        SUGGESTIONS_USER_TEMPLATE,
        &base_value,
        render_template,
    );

    let multi = get_pr_multi_diffs(&files, prompt_tokens, &cfg.model_improve, cfg, 3, true);

    let models = {
        let mut models = vec![cfg.model_improve.clone()];
        models.extend(cfg.fallback_models.iter().cloned());
        models
    };

    let mut handles = Vec::new();
    for (index, chunk_no_ln) in multi.chunks_no_line_numbers.iter().cloned().enumerate() {
        let models = models.clone();
        let base_vars = base_value.as_object().cloned().unwrap_or_default();
        let cfg_ref = cfg;
        let model_improve = cfg.model_improve.clone();
        handles.push(async move {
            let mut vars = base_vars;
            vars.insert("diff_no_line_numbers".to_string(), json!(chunk_no_ln));
            let vars_value = Value::Object(vars);
            let system = format!(
                "{}\n\nIMPORTANT (one-shot mode): You have NO tools, NO shell, and NO workspace access in this call. \
Do NOT emit `<tool_calls>`, `<tool_call>`, or `execute.call` blocks. Output ONLY the required YAML object directly.",
                render_template(SUGGESTIONS_SYSTEM_TEMPLATE, &vars_value)?
            );
            let user = render_template(SUGGESTIONS_USER_TEMPLATE, &vars_value)?;
            let validate = |content: &str, _model: &str| -> Option<String> {
                if parse_suggestions_yaml(content).is_none() {
                    if looks_like_tool_call_leak(content) {
                        Some("model emitted a tool call instead of suggestions YAML".to_string())
                    } else {
                        Some("failed to parse suggestions YAML".to_string())
                    }
                } else {
                    None
                }
            };
            let res = call_with_fallback(
                &models,
                &system,
                &user,
                Some(cfg_ref.temperature),
                cfg_ref,
                2,
                Some(&validate),
            )
            .await?;
            let suggestions = parse_suggestions_yaml(&res.content);
            Ok::<_, String>((index, res.model, res.usage, suggestions, model_improve))
        });
    }
    let results = join_all(handles).await;
    let mut preds: Vec<Option<Vec<Suggestion>>> = vec![None; multi.chunks_no_line_numbers.len()];
    let mut used_model = cfg.model_improve.clone();
    let mut total_prompt = 0usize;
    let mut total_completion = 0usize;
    for result in results {
        let (index, model, usage, suggestions, _) = result?;
        total_prompt += usage.prompt_tokens;
        total_completion += usage.completion_tokens;
        if index == 0 {
            used_model = model;
        }
        preds[index] = suggestions;
    }

    let threshold = 0.0f64;
    let mut all: Vec<Suggestion> = Vec::new();
    for list in preds.into_iter().flatten() {
        for mut s in list {
            let score = s.score.unwrap_or(1.0);
            if score >= threshold {
                s.score = Some(score);
                all.push(s);
            }
        }
    }

    let data = json!({ "code_suggestions": all.iter().map(Suggestion::to_json).collect::<Vec<_>>() });
    let markdown = if !all.is_empty() {
        generate_summarised_suggestions(&all, &provider).await
    } else {
        "## PR Code Suggestions ✨\n\nNo code suggestions found for this PR.".to_string()
    };

    if opts.publish.unwrap_or(true) {
        if let Ok(false) = provider.fetch_pr_is_open().await {
            return Ok(ImproveResult {
                markdown: String::new(),
                data: None,
                model: cfg.model_improve.clone(),
                prompt_tokens: 0,
                completion_tokens: 0,
                status: "skipped".to_string(),
            });
        }
        publish_persistent(&provider, &markdown, "## PR Code Suggestions ✨", "suggestions", false).await?;
    }

    Ok(ImproveResult {
        markdown,
        data: Some(data),
        model: used_model,
        prompt_tokens: if total_prompt > 0 { total_prompt } else { prompt_tokens },
        completion_tokens: total_completion,
        status: "success".to_string(),
    })
}

async fn generate_summarised_suggestions(suggestions: &[Suggestion], provider: &GitHubProvider<'_>) -> String {
    let mut pr_body = "## PR Code Suggestions ✨\n\n".to_string();

    let mut groups: Vec<(String, Vec<&Suggestion>)> = Vec::new();
    for s in suggestions {
        let label = s.label.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
        if let Some((_, list)) = groups.iter_mut().find(|(l, _)| l == &label) {
            list.push(s);
        } else {
            groups.push((label, vec![s]));
        }
    }
    let max_score = |list: &Vec<&Suggestion>| -> f64 {
        list.iter()
            .map(|s| s.score.unwrap_or(0.0))
            .fold(f64::NEG_INFINITY, f64::max)
    };
    groups.sort_by(|a, b| {
        max_score(&b.1)
            .partial_cmp(&max_score(&a.1))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    pr_body.push_str("<table>");
    pr_body.push_str("<thead><tr><td><strong>Category</strong></td><td align=left><strong>Suggestion&nbsp; </strong></td><td align=center><strong>Impact</strong></td></tr>");
    pr_body.push_str("<tbody>");
    for (label, list) in groups {
        let mut list = list;
        list.sort_by(|a, b| {
            b.score
                .unwrap_or(0.0)
                .partial_cmp(&a.score.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut chars = label.chars();
        let cap = match chars.next() {
            Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
            None => String::new(),
        };
        pr_body.push_str(&format!("<tr><td rowspan={}>{cap}</td>\n", list.len()));
        for (i, s) in list.iter().enumerate() {
            let file = s.relevant_file.trim();
            let start = s.relevant_lines_start.unwrap_or(1.0).max(1.0);
            let end = s.relevant_lines_end.unwrap_or(start).max(start);
            let range_str = if start == end {
                format!("[{start}]")
            } else {
                format!("[{start}-{end}]")
            };
            let start_i = start as i64;
            let end_i = end as i64;
            let link = provider
                .get_line_link(file, start_i, if end_i > start_i { Some(end_i) } else { None })
                .await
                .unwrap_or_default();
            let content = insert_br_after_x_chars(
                s.suggestion_content.strip_suffix('\n').unwrap_or(&s.suggestion_content),
                84,
            );
            let existing = format!("{}\n", s.existing_code.strip_suffix('\n').unwrap_or(&s.existing_code));
            let improved = format!("{}\n", s.improved_code.strip_suffix('\n').unwrap_or(&s.improved_code));
            let patch = unified_diff(&existing, &improved);
            let mut summary = s.one_sentence_summary.trim().trim_end_matches('.').to_string();
            static RE_ANGLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:^|['"])<.*>(?:['"]|$)"#).unwrap());
            if RE_ANGLE.is_match(&summary) {
                summary = summary.replace("'<", "`<").replace(">'", ">`");
            }
            pr_body.push_str(if i == 0 { "<td>\n\n" } else { "<tr><td>\n\n" });
            pr_body.push_str(&format!("\n\n<details><summary>{summary}</summary>\n\n___\n\n"));
            pr_body.push_str(&format!("**{content}**\n\n[{file} {range_str}]({link})\n\n{patch}\n"));
            if let Some(why) = &s.score_why
                && !why.is_empty()
            {
                let score_int = js_number_string(s.score.unwrap_or(0.0));
                pr_body.push_str(&format!(
                        "<details><summary>Suggestion importance[1-10]: {score_int}</summary>\n\n__\n\nWhy: {why}\n\n</details>"
                    ));
            }
            pr_body.push_str("</details>");
            pr_body.push_str(&format!(
                "</td><td align=center>{}\n\n",
                score_str(s.score.unwrap_or(0.0))
            ));
            pr_body.push_str("</td></tr>");
        }
    }
    pr_body.push_str("</tr></tbody></table>");
    pr_body
}

fn js_number_string(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        v.to_string()
    }
}

fn score_str(score: f64) -> &'static str {
    if score >= 9.0 {
        "High"
    } else if score >= 7.0 {
        "Medium"
    } else {
        "Low"
    }
}

fn unified_diff(existing: &str, improved: &str) -> String {
    let mut old_lines: Vec<&str> = existing.split('\n').collect();
    let mut new_lines: Vec<&str> = improved.split('\n').collect();
    if old_lines.last() == Some(&"") {
        old_lines.pop();
    }
    if new_lines.last() == Some(&"") {
        new_lines.pop();
    }
    let mut prefix = 0usize;
    while prefix < old_lines.len() && prefix < new_lines.len() && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let start = prefix + 1;
    let mut out: Vec<String> = vec!["```diff".to_string()];
    out.push(format!("@@ -{start},{} +{start},{} @@", old_mid.len(), new_mid.len()));
    for l in old_mid {
        out.push(format!("-{l}"));
    }
    for l in new_mid {
        out.push(format!("+{l}"));
    }
    out.push("```".to_string());
    out.join("\n")
}

pub fn parse_suggestions_yaml(content: &str) -> Option<Vec<Suggestion>> {
    static RE_PREFIX_YAML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^```yaml\s*").unwrap());
    static RE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)```\s*$").unwrap());
    let cleaned = RE_PREFIX_YAML.replace(content, "");
    let cleaned = RE_SUFFIX.replace(&cleaned, "");
    let cleaned = cleaned.trim();
    let data = load_yaml(
        cleaned,
        &[
            "code_suggestions:",
            "relevant_file:",
            "suggestion_content:",
            "improved_code:",
            "one_sentence_summary:",
            "label:",
            "score:",
        ],
        "",
        "",
    )?;
    let items = data.get("code_suggestions")?.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let obj = item.as_object()?;
        let text = |k: &str| -> String {
            match obj.get(k) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            }
        };
        let number = |k: &str| -> Option<f64> {
            match obj.get(k) {
                Some(Value::Number(n)) => n.as_f64(),
                Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
                _ => None,
            }
        };
        out.push(Suggestion {
            relevant_file: text("relevant_file"),
            language: text("language"),
            existing_code: text("existing_code"),
            suggestion_content: text("suggestion_content"),
            improved_code: text("improved_code"),
            one_sentence_summary: text("one_sentence_summary"),
            label: text("label"),
            score: number("score"),
            score_why: obj.get("score_why").and_then(|v| v.as_str()).map(str::to_string),
            relevant_lines_start: number("relevant_lines_start"),
            relevant_lines_end: number("relevant_lines_end"),
        });
    }
    Some(out)
}

#[allow(dead_code)]
fn _unused_hashmap() -> HashMap<String, String> {
    HashMap::new()
}
