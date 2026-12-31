use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

fn emoji_for(key_nice: &str) -> &'static str {
    match key_nice {
        "Can be split" => "🔀",
        "Key issues to review" => "⚡",
        "Recommended focus areas for review" => "⚡",
        "Score" => "🏅",
        "Relevant tests" => "🧪",
        "Focused PR" => "✨",
        "Relevant ticket" => "🎫",
        "Security concerns" => "🔒",
        "Todo sections" => "📝",
        "Insights from user's answers" => "📝",
        "Code feedback" => "🤖",
        "Estimated effort to review [1-5]" => "⏱️",
        "Contribution time cost estimate" => "⏳",
        "Ticket compliance check" => "🎫",
        _ => "",
    }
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

fn is_empty_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

fn key_nice(key: &str) -> String {
    let spaced = key.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

pub fn convert_to_markdown_v2(output_data: &Value, gfm_supported: bool, _enable_intro_text: bool) -> String {
    let mut md = "## PR Reviewer Guide 🔍\n\n".to_string();
    let review = output_data.get("review").and_then(|v| v.as_object());
    let Some(review) = review else {
        return String::new();
    };
    if review.is_empty() {
        return String::new();
    }

    if gfm_supported {
        md.push_str("<table>\n");
    }

    for (key, value) in review {
        if key == "todo_summary" {
            continue;
        }
        if is_empty_value(value) && !["can_be_split", "key_issues_to_review"].contains(&key.to_lowercase().as_str()) {
            continue;
        }
        let nice = key_nice(key);
        let emoji = emoji_for(&nice);
        let lower = nice.to_lowercase();

        if nice.contains("Estimated effort to review") {
            let k = "Estimated effort to review";
            let s = js_string(value).trim().to_string();
            let int_val = if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
                match s.parse::<i64>() {
                    Ok(v) => v,
                    Err(_) => continue,
                }
            } else {
                static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(\d+)").unwrap());
                match RE
                    .captures(&s)
                    .and_then(|c| c.get(1))
                    .and_then(|m| m.as_str().parse::<i64>().ok())
                {
                    Some(v) => v,
                    None => continue,
                }
            };
            let blue = "🔵".repeat(int_val.max(0) as usize);
            let white = "⚪".repeat((5 - int_val).max(0) as usize);
            let v = format!("{int_val} {blue}{white}");
            if gfm_supported {
                md.push_str(&format!("<tr><td>{emoji}&nbsp;<strong>{k}</strong>: {v}</td></tr>\n"));
            } else {
                md.push_str(&format!("### {emoji} {k}: {v}\n\n"));
            }
        } else if lower.contains("relevant tests") {
            let v = js_string(value).trim().to_lowercase();
            if gfm_supported {
                md.push_str(&format!(
                    "<tr><td>{emoji}&nbsp;<strong>{}</strong></td></tr>\n",
                    if is_value_no(&v) {
                        "No relevant tests"
                    } else {
                        "PR contains tests"
                    }
                ));
            } else {
                md.push_str(&format!(
                    "### {emoji} {}\n\n",
                    if is_value_no(&v) {
                        "No relevant tests"
                    } else {
                        "PR contains tests"
                    }
                ));
            }
        } else if lower.contains("ticket compliance check") {
            md.push_str(&render_ticket_compliance(emoji, value, gfm_supported));
        } else if lower.contains("contribution time cost estimate") {
            let obj = value.as_object();
            let field = |name: &str| obj.and_then(|o| o.get(name)).map(js_string).unwrap_or_default();
            let best = expand_minute_suffix(&field("best_case"));
            let avg = expand_minute_suffix(&field("average_case"));
            let worst = expand_minute_suffix(&field("worst_case"));
            if gfm_supported {
                md.push_str(&format!(
                    "<tr><td>{emoji}&nbsp;<strong>Contribution time estimate</strong> (best, average, worst case): {best} | {avg} | {worst}</td></tr>\n"
                ));
            } else {
                md.push_str(&format!(
                    "### {emoji} Contribution time estimate (best, average, worst case): {best} | {avg} | {worst}\n\n"
                ));
            }
        } else if lower.contains("security concerns") {
            if is_value_no(&js_string(value)) {
                if gfm_supported {
                    md.push_str(&format!(
                        "<tr><td>{emoji}&nbsp;<strong>No security concerns identified</strong></td></tr>\n"
                    ));
                } else {
                    md.push_str(&format!("### {emoji} No security concerns identified\n\n"));
                }
            } else {
                let v = emphasize_header(js_string(value).trim());
                if gfm_supported {
                    md.push_str(&format!(
                        "<tr><td>{emoji}&nbsp;<strong>Security concerns</strong><br><br>\n\n{v}</td></tr>\n"
                    ));
                } else {
                    md.push_str(&format!("### {emoji} Security concerns\n\n{v}\n\n"));
                }
            }
        } else if lower.contains("todo sections") {
            if gfm_supported {
                md.push_str(&format!(
                    "<tr><td>{emoji}&nbsp;<strong>Todo sections</strong><br><br>\n\n{}\n</td></tr>\n",
                    js_string(value)
                ));
            } else {
                md.push_str(&format!("### {emoji} Todo sections\n\n{}\n\n", js_string(value)));
            }
        } else if lower.contains("can be split") {
            if gfm_supported {
                md.push_str(&format!("<tr><td>{emoji}&nbsp;<strong>Can be split</strong><br><br>\n"));
                if let Some(items) = value.as_array() {
                    for item in items {
                        let title = item.get("title").map(js_string).unwrap_or_default();
                        md.push_str(&format!("- **{title}**\n"));
                        if let Some(files) = item.get("relevant_files").and_then(|f| f.as_array()) {
                            for f in files {
                                md.push_str(&format!("  - `{}`\n", js_string(f)));
                            }
                        }
                    }
                }
                md.push_str("</td></tr>\n");
            } else {
                md.push_str(&format!("### {emoji} Can be split\n\n"));
                if let Some(items) = value.as_array() {
                    for item in items {
                        let title = item.get("title").map(js_string).unwrap_or_default();
                        md.push_str(&format!("- **{title}**\n"));
                        if let Some(files) = item.get("relevant_files").and_then(|f| f.as_array()) {
                            for f in files {
                                md.push_str(&format!("  - `{}`\n", js_string(f)));
                            }
                        }
                    }
                }
                md.push('\n');
            }
        } else if lower.contains("key issues to review") {
            let items: Vec<&Value> = match value {
                Value::Array(items) => items.iter().collect(),
                other => vec![other],
            };
            let mut parts: Vec<String> = Vec::new();
            for item in items {
                if let Value::String(s) = item {
                    parts.push(s.clone());
                    continue;
                }
                let obj = item.as_object();
                let str_field = |k: &str| -> String {
                    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\n\s*").unwrap());
                    let raw = match obj.and_then(|o| o.get(k)) {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Number(n)) => js_string(&Value::Number(n.clone())),
                        _ => String::new(),
                    };
                    RE.replace_all(&raw, " ").trim().to_string()
                };
                let file = str_field("relevant_file");
                let start = str_field("start_line");
                let end = str_field("end_line");
                let line = if !start.is_empty() {
                    if !end.is_empty() && end != start {
                        format!("{start}-{end}")
                    } else {
                        start.clone()
                    }
                } else {
                    str_field("relevant_line")
                };
                let header = str_field("issue_header");
                let content_raw = {
                    let c = str_field("issue_content");
                    if c.is_empty() { str_field("suggestion") } else { c }
                };
                let body = if !header.is_empty() && !content_raw.is_empty() {
                    format!("**{header}** — {content_raw}")
                } else if !header.is_empty() {
                    header.clone()
                } else {
                    content_raw.clone()
                };
                let loc = if !file.is_empty() {
                    if !line.is_empty() {
                        format!("{file}:{line}")
                    } else {
                        file.clone()
                    }
                } else {
                    String::new()
                };
                let part = if !loc.is_empty() {
                    if !body.is_empty() {
                        format!("**{loc}** — {body}")
                    } else {
                        format!("**{loc}**")
                    }
                } else {
                    body.clone()
                };
                parts.push(part);
            }
            let v = {
                let joined: Vec<String> = parts.into_iter().filter(|s| !s.is_empty()).collect();
                let joined = joined.join("\n\n");
                if joined.is_empty() {
                    "No key issues identified".to_string()
                } else {
                    joined
                }
            };
            if gfm_supported {
                md.push_str(&format!(
                    "<tr><td>{emoji}&nbsp;<strong>Key issues to review</strong><br><br>\n\n{v}\n</td></tr>\n"
                ));
            } else {
                md.push_str(&format!("### {emoji} Key issues to review\n\n{v}\n\n"));
            }
        } else if nice == "Score" {
            if gfm_supported {
                md.push_str(&format!(
                    "<tr><td>{emoji}&nbsp;<strong>Score</strong>: {}</td></tr>\n",
                    js_string(value)
                ));
            } else {
                md.push_str(&format!("### {emoji} Score: {}\n\n", js_string(value)));
            }
        } else if lower.contains("insights from user's answers") {
            if gfm_supported {
                md.push_str(&format!(
                    "<tr><td>{emoji}&nbsp;<strong>Insights from user's answers</strong><br><br>\n\n{}\n</td></tr>\n",
                    js_string(value)
                ));
            } else {
                md.push_str(&format!(
                    "### {emoji} Insights from user's answers\n\n{}\n\n",
                    js_string(value)
                ));
            }
        } else {
            if gfm_supported {
                md.push_str(&format!(
                    "<tr><td>{emoji}&nbsp;<strong>{nice}</strong>: {}</td></tr>\n",
                    js_string(value)
                ));
            } else {
                md.push_str(&format!("### {emoji} {nice}: {}\n\n", js_string(value)));
            }
        }
    }

    if gfm_supported {
        md.push_str("</table>\n");
    }
    format!("{}\n", md.trim_end())
}

/// Is this review cell a negation? Strips markdown noise, then judges the
/// first token so "no" / "No." / "none detected" all read as negation.
pub fn is_value_no(value: &str) -> bool {
    static RE_FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)```[a-z]*|~~~").unwrap());
    static RE_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[>\s*+\-]+").unwrap());
    static RE_VERDICT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^(?:no(?:\s+(?:security\s+concerns?|key\s+issues?|major\s+issues?|issues?|relevant\s+tests?)(?:\s+(?:identified|detected|found))?)?|none(?:\s+of\s+the\s+above)?|n/a|na)[.\s!]*$",
        )
        .unwrap()
    });
    let v = RE_FENCE.replace_all(value, " ");
    let v = RE_PREFIX.replace_all(&v, " ");
    let v = v.trim().to_lowercase();
    RE_VERDICT.is_match(&v)
}

pub fn expand_minute_suffix(s: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)(m|h|d)").unwrap());
    RE.replace_all(s, "$1 $2").to_string()
}

pub fn emphasize_header(s: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([^:]{1,60}):(.*)$").unwrap());
    s.split('\n')
        .map(|l| {
            if let Some(caps) = RE.captures(l) {
                let head = caps.get(1).map_or("", |m| m.as_str()).trim();
                if !head.is_empty() {
                    return format!("**{head}**:{}", caps.get(2).map_or("", |m| m.as_str()));
                }
            }
            l.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_ticket_compliance(emoji: &str, value: &Value, gfm: bool) -> String {
    static RE_NOT_TICKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(n/?a|none|no ticket|no\b)").unwrap());
    static RE_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(https?://\S+)(?:\s+(.*))?$").unwrap());
    let Some(items) = value.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for t in items {
        let field = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let url = field("ticket_url");
        let compliance = {
            let a = field("overall_compliance_level");
            if a.is_empty() {
                field("ticket_compliance_level")
            } else {
                a
            }
        };
        let compliance = if compliance.is_empty() { "Partially" } else { compliance };
        let explanation = {
            let a = field("explanation");
            if a.is_empty() {
                field("why_compliance_level_partial")
            } else {
                a
            }
        };
        let url_trim = url.trim();
        let heading = if !url_trim.is_empty()
            && !RE_NOT_TICKET.is_match(url_trim)
            && let Some(caps) = RE_URL.captures(url_trim)
        {
            let clean_url = caps.get(1).map_or(url_trim, |m| m.as_str());
            let extra = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            let id = clean_url.split('/').rfind(|s| !s.is_empty()).unwrap_or(clean_url);
            let label = if extra.is_empty() {
                id.to_string()
            } else {
                format!("{id} {extra}")
            };
            format!("**[{label}]({clean_url}) — {compliance}**")
        } else {
            format!("**{compliance}**")
        };
        if gfm {
            out.push_str(&format!(
                "<tr><td>{emoji}&nbsp;<strong>Ticket compliance check</strong><br><br>\n{heading}\n\n"
            ));
            if !explanation.trim().is_empty() {
                out.push_str(&format!("{}\n", explanation.trim()));
            }
            out.push_str("</td></tr>\n");
        } else {
            out.push_str(&format!("### {emoji} Ticket compliance check\n\n{heading}\n\n"));
            if !explanation.trim().is_empty() {
                out.push_str(&format!("{}\n\n", explanation.trim()));
            }
        }
    }
    out
}
