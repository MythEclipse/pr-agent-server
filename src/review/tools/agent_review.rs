use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::config::PrAgentConfig;
use crate::review::diff::{FilePatchInfo, decouple_and_convert_to_hunks_with_lines_numbers, extend_patch};
use crate::review::markdown::convert_to_markdown_v2;
use crate::review::prompts::review::{REVIEW_SYSTEM_TEMPLATE, REVIEW_USER_TEMPLATE};
use crate::review::template::render_template;
use crate::review::yaml::{load_yaml, looks_like_tool_call_leak, strip_model_envelopes};
use crate::worker::agent::{AgentClient, AgentClientOptions, PostOptions};

/// Shared with `run_review`: the same repair hints and markdown contract.
const REVIEW_KEYS_FIX: [&str; 17] = [
    "ticket_compliance_check:",
    "ticket_url:",
    "ticket_requirements:",
    "fully_compliant_requirements:",
    "not_compliant_requirements:",
    "requires_further_human_verification:",
    "overall_compliance_level:",
    "explanation:",
    "estimated_effort_to_review_[1-5]:",
    "relevant_tests:",
    "key_issues_to_review:",
    "relevant_file:",
    "issue_header:",
    "issue_content:",
    "security_concerns:",
    "relevant_line:",
    "suggestion:",
];

static REVIEW_SEQ: AtomicU64 = AtomicU64::new(0);

const REVIEW_SCHEMA_KEYS: [&str; 9] = [
    "score",
    "estimated_effort_to_review_[1-5]",
    "estimated_effort_to_review",
    "key_issues_to_review",
    "security_concerns",
    "relevant_tests",
    "ticket_compliance_check",
    "can_be_split",
    "todo_sections",
];

fn normalize_review_object(parsed: Value) -> Option<Value> {
    let obj = parsed.as_object()?;
    if let Some(review) = obj.get("review") {
        return review.is_object().then_some(parsed);
    }
    if REVIEW_SCHEMA_KEYS.iter().any(|k| obj.contains_key(*k)) {
        return Some(json!({ "review": parsed }));
    }
    None
}

fn render_direct_markdown_review(content: &str) -> Option<(String, Value)> {
    static RE_ERROR_STUB: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)failed to generate|internal server error|traceback").unwrap());
    static RE_HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^#{1,4}\s+\S").unwrap());
    static RE_LABEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\*\*(?:score|security|key issues|summary|findings)\b").unwrap());
    static RE_SCORE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:🏅\s*)?(?:\*\*)?score(?:\*\*)?\s*[:\-]\s*(\d{1,3})").unwrap());

    let stripped = strip_model_envelopes(content);
    let mut text = stripped.trim().to_string();
    for prefix in ["```markdown", "```md", "```"] {
        if text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix) {
            text = text[prefix.len()..].to_string();
            break;
        }
    }
    let text = text.trim_end().strip_suffix("```").unwrap_or(&text).trim();
    if text.len() < 30 || RE_ERROR_STUB.is_match(text) {
        return None;
    }
    let has_review_marker = text.contains("PR Reviewer Guide")
        || text.contains('🔒')
        || text.contains('⚡')
        || text.contains('🏅')
        || text.contains('⏱')
        || text.contains('🧪')
        || text.contains('🎫');
    if looks_like_tool_call_leak(content) && !has_review_marker {
        return None;
    }
    let looks_like_review =
        has_review_marker || (text.len() >= 40 && (RE_HEADING.is_match(text) || RE_LABEL.is_match(text)));
    if !looks_like_review {
        return None;
    }

    let md = if text.contains("PR Reviewer Guide") {
        format!("{text}\n")
    } else {
        format!("## PR Reviewer Guide 🔍\n\n{text}\n")
    };
    let data = match RE_SCORE
        .captures(text)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
    {
        Some(score) => json!({ "review": { "score": score } }),
        None => json!({ "review": {} }),
    };
    Some((md, data))
}

pub fn render_review_response(content: &str, cfg: &PrAgentConfig) -> Option<(String, Value)> {
    if let Some(parsed) = load_yaml(content, &REVIEW_KEYS_FIX, "review", "security_concerns")
        && let Some(wrapped) = normalize_review_object(parsed)
    {
        let md = convert_to_markdown_v2(&wrapped, false, cfg.enable_intro_text);
        if !md.is_empty() {
            return Some((md, wrapped));
        }
    }
    render_direct_markdown_review(content)
}

pub fn fresh_review_workdir(owner: &str, repo: &str, pr: i32) -> PathBuf {
    let clean = |raw: &str| -> String {
        let safe: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe = safe.trim_matches('_');
        if safe.is_empty() {
            "unknown".to_string()
        } else {
            safe.chars().take(40).collect()
        }
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = REVIEW_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "pr-agent-review-{}-{}-{}-{}-{}-{}",
        clean(owner),
        clean(repo),
        pr,
        std::process::id(),
        stamp,
        seq
    ))
}

/// Numbered basename-safe patch file name; the index maps it back to the real path.
pub fn patch_filename(filename: &str, index: usize) -> String {
    let leaf = Path::new(filename)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let clean: String = leaf
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean: String = clean.trim_matches(|c| c == '.' || c == '_').chars().take(80).collect();
    if clean.is_empty() {
        format!("{index:03}-file.patch")
    } else {
        format!("{index:03}-{clean}.patch")
    }
}

/// Write every file's full (extended, line-numbered) patch plus the filename index.
pub fn stage_patches(workdir: &Path, files: &[FilePatchInfo], cfg: &PrAgentConfig) -> Result<Vec<String>, String> {
    let diff_dir = workdir.join("diff");
    fs::create_dir_all(&diff_dir).map_err(|err| format!("cannot create {}: {err}", diff_dir.display()))?;

    let mut index = Vec::with_capacity(files.len());
    for (i, file) in files.iter().enumerate() {
        let name = patch_filename(&file.filename, i);
        let extended = extend_patch(
            &file.patch,
            &file.base_file,
            cfg.patch_extra_lines_before,
            cfg.patch_extra_lines_after,
            &file.filename,
            &file.head_file,
            cfg,
        );
        let rendered = decouple_and_convert_to_hunks_with_lines_numbers(&extended, Some(file));
        fs::write(diff_dir.join(&name), format!("{rendered}\n"))
            .map_err(|err| format!("cannot write {}: {err}", name))?;
        index.push(format!("{name}\t{}", file.filename));
    }
    let index_text = format!("{}\n", index.join("\n"));
    fs::write(diff_dir.join("DIFF_INDEX.txt"), index_text)
        .map_err(|err| format!("cannot write DIFF_INDEX.txt: {err}"))?;
    Ok(index)
}

pub struct AgentReviewOutcome {
    pub markdown: String,
    pub data: Value,
    pub served_model: Option<String>,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
}

/// System prompt (with `diff=""` so the schema and rules are exact), PR info,
/// and explicit instructions to read every staged patch via agent tools.
pub fn build_agent_prompt(vars: &Map<String, Value>, file_count: usize) -> Result<String, String> {
    build_agent_prompt_with_facts(vars, file_count, "")
}

pub fn build_agent_prompt_with_facts(
    vars: &Map<String, Value>,
    file_count: usize,
    dep_facts: &str,
) -> Result<String, String> {
    let mut vars = vars.clone();
    vars.insert("diff".to_string(), json!(""));
    let vars_value = Value::Object(vars);
    let system = render_template(REVIEW_SYSTEM_TEMPLATE, &vars_value)?;
    let user = render_template(REVIEW_USER_TEMPLATE, &vars_value)?;
    let facts_section = if dep_facts.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n\n#### Dependency & lockfile facts (from raw PR diff)\n\
Note: lockfiles (e.g. `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `Cargo.lock`) are intentionally filtered out of `./diff/`. \
Use the verified facts below instead of assuming a lockfile is missing or out of sync:\n\n{dep_facts}"
        )
    };
    Ok(format!(
        "{system}\n\n{user}{facts_section}\n\n\
#### Complete PR diff (agent workflow)\n\
The complete diff of all {file_count} changed file(s) is staged as numbered `.patch` files in `./diff/`.\n\
`./diff/DIFF_INDEX.txt` maps each patch filename back to its real repository path.\n\
BEFORE answering, use your full Hermes toolset (file, terminal, search, code execution, skills, memory, subagent delegation, and web/docs if relevant) — starting with `ls ./diff`, `cat ./diff/DIFF_INDEX.txt`, and reading `./diff/<patch>` —\
 to read EVERY `.patch` file in `./diff/`, in batches if needed, so that no file is skipped.\n\
Each patch uses the same `__new hunk__` / `__old hunk__` line-numbered format described above.\n\
Use the real paths from `DIFF_INDEX.txt` for `relevant_file` in your findings.\n\
Do NOT modify any files. Do NOT push or perform any git write operations.\n\
Return ONLY the `$PRReview` YAML object (starting with `review:`), with no prose, commentary, or code fences."
    ))
}

pub fn cleanup_review_workdir(workdir: &Path, label: &str) {
    let _ = fs::remove_dir_all(workdir);
    if let Some(parent) = workdir.parent() {
        let _ = fs::remove_file(parent.join(format!("{label}.prompt.txt")));
    }
}

/// Delegate full-diff analysis to the Hermes agent: it reads the staged patches
/// in chunks, so no file is dropped for exceeding the one-shot prompt budget.
pub async fn run_agent_review(
    cfg: &PrAgentConfig,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
    files: &[FilePatchInfo],
    vars: &Map<String, Value>,
    dep_facts: &str,
) -> Result<AgentReviewOutcome, String> {
    let workdir = fresh_review_workdir(repo_owner, repo_name, pr_number);
    let label = workdir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "agent-review".to_string());
    let result = run_agent_review_in(
        &workdir, &label, cfg, repo_owner, repo_name, pr_number, files, vars, dep_facts,
    )
    .await;
    cleanup_review_workdir(&workdir, &label);
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_agent_review_in(
    workdir: &Path,
    label: &str,
    cfg: &PrAgentConfig,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
    files: &[FilePatchInfo],
    vars: &Map<String, Value>,
    dep_facts: &str,
) -> Result<AgentReviewOutcome, String> {
    stage_patches(workdir, files, cfg)?;
    let prompt = build_agent_prompt_with_facts(vars, files.len(), dep_facts)?;
    let timeout_sec = (cfg.ai_timeout_ms / 1000).max(600);
    let env_opt = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
    };
    let non_empty = |value: &str| (!value.trim().is_empty()).then(|| value.to_string());
    let agent = AgentClient::new(AgentClientOptions {
        trace: crate::worker::deps::default_trace_sink(),
        api_key: env_opt(&["PR_AGENT_HERMES_API_KEY", "PR_AGENT_AGENT_API_KEY"])
            .or_else(|| non_empty(&cfg.llm_api_key)),
        base_url: env_opt(&["PR_AGENT_HERMES_BASE_URL", "PR_AGENT_AGENT_BASE_URL"])
            .or_else(|| non_empty(&cfg.llm_base_url)),
        model: env_opt(&["PR_AGENT_HERMES_MODEL", "PR_AGENT_AGENT_MODEL", "PR_AGENT_MODEL"])
            .or_else(|| non_empty(&cfg.model_review)),
        ..Default::default()
    });
    let post = agent
        .post_full(
            &prompt,
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some(label.to_string()),
                repo: Some(format!("{repo_owner}/{repo_name}")),
                pr: Some(pr_number),
                timeout_sec: Some(timeout_sec),
                session_id: None,
            },
        )
        .await;
    if !post.ok {
        return Err(format!("Hermes agent review failed: {}", post.snippet));
    }
    if let Some((markdown, data)) = render_review_response(&post.final_response, cfg) {
        return Ok(AgentReviewOutcome {
            markdown,
            data,
            served_model: post.served_model,
            prompt_tokens: post.prompt_tokens,
            completion_tokens: post.completion_tokens,
        });
    }
    let preview: String = post
        .final_response
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect();
    tracing::warn!(
        owner = repo_owner,
        repo = repo_name,
        pr = pr_number,
        preview = %preview,
        "Hermes agent review returned unparsable YAML"
    );
    Err("Hermes agent review returned unparsable YAML".to_string())
}
