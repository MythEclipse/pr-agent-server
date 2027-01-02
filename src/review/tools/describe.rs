use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::config::PrAgentConfig;
use crate::review::diff::{FilePatchInfo, get_pr_diff};
use crate::review::prompts::describe::{DESCRIPTION_SYSTEM_TEMPLATE, DESCRIPTION_USER_TEMPLATE};
use crate::review::template::render_template;
use crate::review::token::count_prompt_tokens;
use crate::review::yaml::{load_yaml, looks_like_tool_call_leak};
use crate::services::github::GitHubProvider;
use crate::services::llm::call_with_fallback;

use super::publish::publish_persistent;

const COLLAPSIBLE_FILE_LIST_THRESHOLD: usize = 6;
const TYPES_ENUM: [&str; 5] = ["Bug fix", "Tests", "Enhancement", "Documentation", "Other"];

#[derive(Debug, Clone, Default)]
pub struct DescribeOptions {
    pub publish: Option<bool>,
    pub extra_instructions: Option<String>,
    pub publish_labels: Option<bool>,
    pub generate_ai_title: Option<bool>,
}

pub struct DescribeResult {
    pub markdown: String,
    pub data: Option<Value>,
    pub model: String,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub status: String,
}

struct FileLabelEntry {
    filename: String,
    changes_title: String,
    changes_summary: String,
}

pub async fn run_describe(
    cfg: &PrAgentConfig,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
    private_key_pem: &str,
    opts: Option<DescribeOptions>,
) -> Result<DescribeResult, String> {
    let opts = opts.unwrap_or_default();
    let provider = GitHubProvider::new(cfg, repo_owner, repo_name, pr_number, private_key_pem);
    let pr = provider.get_pr().await?;
    if !pr.is_open() {
        return Ok(DescribeResult {
            markdown: String::new(),
            data: None,
            model: cfg.model_describe.clone(),
            prompt_tokens: 0,
            completion_tokens: 0,
            status: "skipped".to_string(),
        });
    }
    let files = provider.get_diff_files().await?;

    let title = pr.title.clone();
    let description = provider.get_pr_description(true).await?;
    let branch = provider.get_pr_branch().await?;
    let commit_messages_str = provider.get_commit_messages_str(cfg.max_commits_tokens).await?;

    let mut base_vars = Map::new();
    base_vars.insert("title".to_string(), json!(title));
    base_vars.insert("branch".to_string(), json!(branch));
    base_vars.insert("description".to_string(), json!(description));
    base_vars.insert("diff".to_string(), json!(""));
    base_vars.insert("commit_messages_str".to_string(), json!(commit_messages_str));
    base_vars.insert("skills_context".to_string(), json!(""));
    base_vars.insert(
        "extra_instructions".to_string(),
        json!(opts.extra_instructions.clone().unwrap_or_default()),
    );
    base_vars.insert("repo_context".to_string(), json!(""));
    base_vars.insert("enable_custom_labels".to_string(), json!(false));
    base_vars.insert("custom_labels_class".to_string(), json!(""));
    base_vars.insert("enable_semantic_files_types".to_string(), json!(true));
    base_vars.insert("include_file_summary_changes".to_string(), json!(true));
    base_vars.insert("enable_pr_type".to_string(), json!(true));
    base_vars.insert("enable_pr_description".to_string(), json!(true));
    base_vars.insert("enable_pr_diagram".to_string(), json!(true));
    base_vars.insert("duplicate_prompt_examples".to_string(), json!(false));
    base_vars.insert("related_tickets".to_string(), json!([]));
    base_vars.insert("is_ai_metadata".to_string(), json!(false));
    let base_value = Value::Object(base_vars);

    let prompt_tokens = count_prompt_tokens(
        DESCRIPTION_SYSTEM_TEMPLATE,
        DESCRIPTION_USER_TEMPLATE,
        &base_value,
        render_template,
    );
    let languages = provider.get_languages().await.unwrap_or_default();
    let diff_result = get_pr_diff(&files, prompt_tokens, &cfg.model_describe, cfg, &languages);
    let mut vars = base_value.as_object().cloned().unwrap_or_default();
    vars.insert("diff".to_string(), json!(diff_result.diff));
    let vars_value = Value::Object(vars);
    let system_prompt = format!(
        "{}\n\nIMPORTANT (one-shot mode): You have NO tools, NO shell, and NO workspace access in this call. \
Do NOT emit `<tool_calls>`, `<tool_call>`, or `execute.call` blocks. Output ONLY the required YAML object directly.",
        render_template(DESCRIPTION_SYSTEM_TEMPLATE, &vars_value)?
    );
    let user_prompt = render_template(DESCRIPTION_USER_TEMPLATE, &vars_value)?;

    let validate = |content: &str, _model: &str| -> Option<String> {
        if parse_description_yaml(content).is_none() {
            if looks_like_tool_call_leak(content) {
                Some("model emitted a tool call instead of description YAML".to_string())
            } else {
                Some("failed to parse description YAML".to_string())
            }
        } else {
            None
        }
    };
    let mut models = vec![cfg.model_describe.clone()];
    models.extend(cfg.fallback_models.iter().cloned());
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
    let Some(data) = parse_description_yaml(&llm.content) else {
        return Err("Failed to parse description YAML".to_string());
    };
    let data_obj = data.as_object().cloned().unwrap_or_default();

    // Sanitize + reorder data.
    let mut ordered = Map::new();
    if let Some(Value::String(v)) = data_obj.get("User Description") {
        ordered.insert("User Description".to_string(), json!(v));
    }
    for key in ["type", "labels", "description"] {
        if let Some(v) = data_obj.get(key) {
            ordered.insert(key.to_string(), v.clone());
        }
    }
    if let Some(v) = data_obj.get("changes_diagram") {
        let sanitized = sanitize_diagram(&js_string(v));
        if !sanitized.is_empty() {
            ordered.insert(
                "changes_diagram".to_string(),
                json!(apply_diagram_direction(&sanitized, 5)),
            );
        }
    }
    if let Some(v) = data_obj.get("pr_files") {
        ordered.insert("pr_files".to_string(), v.clone());
    }
    for (k, v) in &data_obj {
        if !ordered.contains_key(k) {
            ordered.insert(k.clone(), v.clone());
        }
    }

    // File labels grouping.
    let mut file_label_dict: Vec<(String, Vec<FileLabelEntry>)> = Vec::new();
    if let Some(pr_files) = ordered.get("pr_files").and_then(|v| v.as_array()) {
        for f in pr_files {
            let Some(obj) = f.as_object() else {
                continue;
            };
            let req_ok = ["changes_title", "filename", "label"].iter().all(|k| {
                obj.get(*k)
                    .map(|v| !v.is_null() && !(v.is_string() && v.as_str() == Some("")))
                    .unwrap_or(false)
            });
            if !req_ok {
                continue;
            }
            let filename = js_string(obj.get("filename").unwrap_or(&Value::Null)).replace('\'', "`");
            let changes_summary = obj
                .get("changes_summary")
                .map(js_string)
                .unwrap_or_default()
                .trim()
                .to_string();
            let changes_title = js_string(obj.get("changes_title").unwrap_or(&Value::Null))
                .trim()
                .to_string();
            let label = js_string(obj.get("label").unwrap_or(&Value::Null))
                .trim()
                .to_lowercase();
            if changes_summary.is_empty() {
                continue;
            }
            let entry = FileLabelEntry {
                filename,
                changes_title,
                changes_summary,
            };
            if let Some((_, list)) = file_label_dict.iter_mut().find(|(l, _)| l == &label) {
                list.push(entry);
            } else {
                file_label_dict.push((label, vec![entry]));
            }
        }
    }

    let ai_title = ordered
        .get("title")
        .map(js_string)
        .unwrap_or_else(|| title.clone())
        .trim()
        .to_string();
    let publish_title = if opts.generate_ai_title.unwrap_or(false) {
        ai_title
    } else {
        title
    };

    let mut cleanup = ordered.clone();
    cleanup.remove("labels");
    cleanup.remove("title");
    if !cfg.desc_enable_pr_type {
        cleanup.remove("type");
    }
    if !cfg.desc_enable_pr_description {
        cleanup.remove("description");
    }

    let mut pr_body = String::new();
    let entries: Vec<(String, Value)> = cleanup.into_iter().collect();
    for (idx, (key, value)) in entries.iter().enumerate() {
        if key == "pr_files" {
            continue;
        }
        let key_publish = {
            let trimmed = key.strip_suffix(':').unwrap_or(key);
            let spaced = trimmed.replace('_', " ");
            let mut chars = spaced.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        };
        let header = if key_publish == "Type" { "PR Type" } else { &key_publish };
        pr_body.push_str(&format!("### **{header}**\n"));
        if key == "changes_diagram" {
            let diag = js_string(value).trim().to_string();
            if !diag.is_empty() {
                pr_body.push_str(&format!("```mermaid\n{diag}\n```\n"));
            }
        } else if key == "description" {
            let v = value_to_text(value);
            let normalized = v.replace("\n-", "\n\n-");
            pr_body.push_str(&format!("{}\n", normalized.trim()));
        } else {
            pr_body.push_str(&format!("{}\n", value_to_text(value)));
        }
        if idx < entries.len() - 1 {
            pr_body.push_str("\n\n___\n\n");
        }
    }

    let table = process_pr_files_prediction(&file_label_dict, &files);
    pr_body.push_str(&format!(
        "\n\n<details> <summary><h3> File walkthrough</h3></summary>\n\n{table}\n\n</details>\n\n"
    ));
    pr_body.push_str(
        "\n\n___\n\n> <details> <summary>  Need help?</summary><li>Type <code>/help how to ...</code> in the comments thread for any questions about PR-Agent usage.</li><li>Check out the <a href=\"https://qodo-merge-docs.qodo.ai/usage-guide/\">documentation</a> for more information.</li></details>",
    );

    let markdown = format!("## Title\n\n{publish_title}\n\n___\n{pr_body}");

    if opts.publish.unwrap_or(true) {
        if let Ok(false) = provider.fetch_pr_is_open().await {
            return Ok(DescribeResult {
                markdown: String::new(),
                data: None,
                model: cfg.model_describe.clone(),
                prompt_tokens: 0,
                completion_tokens: 0,
                status: "skipped".to_string(),
            });
        }
        if cfg.desc_publish_description_as_comment {
            publish_persistent(
                &provider,
                &format!("## Title\n\n{publish_title}\n\n___\n{pr_body}"),
                "## Title",
                "describe",
                cfg.desc_final_update_message,
            )
            .await?;
        } else {
            provider.update_description(Some(&publish_title), &pr_body).await?;
            if cfg.desc_final_update_message {
                let latest_commit = provider.get_latest_commit_url().await?;
                let pr_url = pr.html_url.clone();
                provider
                    .publish_comment(
                        &format!("**[PR Description]({pr_url})** updated to latest commit ({latest_commit})"),
                        false,
                    )
                    .await?;
            }
        }
        if opts.publish_labels.unwrap_or(false) {
            let labels = derive_labels(&ordered);
            let existing = provider.get_labels().await?;
            let user_labels: Vec<String> = existing
                .iter()
                .filter(|l| !TYPES_ENUM.contains(&l.as_str()))
                .cloned()
                .collect();
            let mut new_labels = labels.clone();
            new_labels.extend(user_labels);
            let need_update = new_labels.len() != existing.len() || new_labels.iter().any(|l| !existing.contains(l));
            if need_update && !new_labels.is_empty() {
                provider.add_labels(&new_labels).await?;
            }
        }
    }

    Ok(DescribeResult {
        markdown,
        data: Some(Value::Object(ordered)),
        model: llm.model,
        prompt_tokens: if llm.usage.prompt_tokens > 0 {
            llm.usage.prompt_tokens
        } else {
            prompt_tokens
        },
        completion_tokens: llm.usage.completion_tokens,
        status: "success".to_string(),
    })
}

fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 {
                    format!("{}", f as i64)
                } else {
                    f.to_string()
                }
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn value_to_text(value: &Value) -> String {
    if let Some(items) = value.as_array() {
        items
            .iter()
            .map(|x| js_string(x).trim_end().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        js_string(value)
    }
}

pub fn derive_labels(data: &Map<String, Value>) -> Vec<String> {
    let raw = data.get("labels").or_else(|| data.get("type"));
    let labels: Vec<String> = match raw {
        Some(Value::Array(items)) => items.iter().map(js_string).collect(),
        Some(Value::String(s)) => s.split(',').map(|x| x.trim().to_string()).collect(),
        _ => Vec::new(),
    };
    labels.into_iter().filter(|l| !l.is_empty()).collect()
}

pub fn sanitize_diagram(diagram_raw: &str) -> String {
    static RE_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^```mermaid\s*").unwrap());
    static RE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)```\s*$").unwrap());
    static RE_VALID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"flowchart|graph\s+[A-Za-z]").unwrap());
    let d = diagram_raw.trim();
    let d = RE_PREFIX.replace(d, "");
    let d = RE_SUFFIX.replace(&d, "");
    let d = d.trim();
    if d.is_empty() || !RE_VALID.is_match(d) {
        return String::new();
    }
    d.to_string()
}

fn apply_diagram_direction(diagram: &str, threshold: usize) -> String {
    static RE_EDGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_]+)\s*--.*-->\s*([A-Za-z0-9_]+)").unwrap());
    let edges: Vec<(String, String)> = diagram
        .split('\n')
        .map(str::trim)
        .filter(|l| l.contains("-->") || l.contains("---"))
        .filter_map(|l| RE_EDGE.captures(l).map(|c| (c[1].to_string(), c[2].to_string())))
        .collect();
    if longest_chain(&edges) > threshold {
        static RE_LR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)flowchart\s+LR").unwrap());
        if RE_LR.is_match(diagram) {
            return RE_LR.replace(diagram, "flowchart TD").to_string();
        }
    }
    diagram.to_string()
}

fn longest_chain(edges: &[(String, String)]) -> usize {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (a, b) in edges {
        adj.entry(a.as_str()).or_default().push(b.as_str());
    }
    let mut best = 0usize;
    let mut visited: Vec<&str> = Vec::new();
    fn dfs<'a>(
        n: &'a str,
        depth: usize,
        adj: &HashMap<&'a str, Vec<&'a str>>,
        visited: &mut Vec<&'a str>,
        best: &mut usize,
    ) {
        visited.push(n);
        if depth > *best {
            *best = depth;
        }
        if let Some(nbs) = adj.get(n) {
            for nb in nbs {
                if !visited.contains(nb) {
                    dfs(nb, depth + 1, adj, visited, best);
                }
            }
        }
        visited.pop();
    }
    let keys: Vec<&str> = adj.keys().copied().collect();
    for n in keys {
        dfs(n, 1, &adj, &mut visited, &mut best);
    }
    best
}

fn process_pr_files_prediction(
    file_label_dict: &[(String, Vec<FileLabelEntry>)],
    diff_files: &[FilePatchInfo],
) -> String {
    if file_label_dict.is_empty() {
        return "<table><thead><tr><th></th><th align=\"left\">Relevant files</th></tr></thead><tbody></tbody></table>"
            .to_string();
    }
    let num_files: usize = file_label_dict.iter().map(|(_, v)| v.len()).sum();
    let collapsible = num_files > COLLAPSIBLE_FILE_LIST_THRESHOLD;

    let mut out = String::from("<table>");
    out.push_str("<thead><tr><th></th><th align=\"left\">Relevant files</th></tr></thead>");
    out.push_str("<tbody>");
    for (label, entries) in file_label_dict {
        let s_label = label.replace(['\'', '"'], "");
        let mut chars = s_label.chars();
        let cap = match chars.next() {
            Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
            None => String::new(),
        };
        out.push_str(&format!("<tr><td><strong>{cap}</strong></td>"));
        out.push_str(&if collapsible {
            format!("<td><details><summary>{} files</summary><table>", entries.len())
        } else {
            "<td><table>".to_string()
        });
        for f in entries {
            let filename = f.filename.replace(['\'', '"'], "`");
            let filename = filename.trim_end().to_string();
            let base = filename.split('/').next_back().unwrap_or(&filename).to_string();
            let filename_publish = if !f.changes_title.is_empty() && f.changes_title.trim() != "..." {
                let code = format!("<code>{}</code>", f.changes_title);
                let code_br = insert_br_after_x_chars(&code, 70);
                format!("<strong>{base}</strong><dd>{code_br}</dd>")
            } else {
                format!("<strong>{base}</strong>")
            };
            let mut diff_plus_minus = String::new();
            let mut delta_nbsp = String::new();
            let strip = |s: &str| s.to_lowercase().trim_start_matches('/').to_string();
            if let Some(df) = diff_files.iter().find(|x| strip(&x.filename) == strip(&filename)) {
                diff_plus_minus = format!("+{}/-{}", df.num_plus_lines, df.num_minus_lines);
                if diff_plus_minus.len() > 12 || diff_plus_minus == "+0/-0" {
                    diff_plus_minus = "[link]".to_string();
                }
                let pad = 8usize.saturating_sub(diff_plus_minus.len());
                delta_nbsp = "&nbsp; ".repeat(pad);
            }
            let desc_br = insert_br_after_x_chars(&f.changes_summary, 70);
            out.push_str(&format!(
                "<tr>\n  <td>\n    <details>\n      <summary>{filename_publish}</summary>\n<hr>\n\n{filename}\n\n{desc_br}\n\n\n</details>\n\n\n  </td>\n  <td>{diff_plus_minus}{delta_nbsp}</td>\n\n</tr>\n"
            ));
        }
        out.push_str(if collapsible {
            "</table></details></td></tr>"
        } else {
            "</table></td></tr>"
        });
    }
    out.push_str("</tr></tbody></table>");
    out
}

pub fn insert_br_after_x_chars(text: &str, x: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        out.push(ch);
        if ch != '<' && ch != '>' && ch != '&' {
            count += 1;
            if count >= x {
                out.push_str("<br>");
                count = 0;
            }
        }
    }
    out.trim().to_string()
}

pub fn parse_description_yaml(content: &str) -> Option<Value> {
    static RE_PREFIX_YAML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^```yaml\s*").unwrap());
    static RE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)```\s*$").unwrap());
    static RE_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^```").unwrap());
    let prediction = RE_PREFIX_YAML.replace(content, "");
    let prediction = RE_SUFFIX.replace(&prediction, "");
    let prediction = prediction.trim();
    let prediction = RE_PREFIX.replace(prediction, "");
    let data = load_yaml(
        &prediction,
        &[
            "pr_files:",
            "changes_summary:",
            "changes_title:",
            "label:",
            "changes_diagram:",
            "description:",
            "type:",
        ],
        "",
        "",
    )?;
    if data.is_object() { Some(data) } else { None }
}

#[allow(dead_code)]
pub fn iso_date_now() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}
