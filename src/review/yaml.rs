use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

const KEYS_YAML: [&str; 8] = [
    "relevant line:",
    "suggestion content:",
    "relevant file:",
    "existing code:",
    "improved code:",
    "label:",
    "why:",
    "suggestion_summary:",
];

/// Detect raw tool-call markup leaked into assistant text instead of structured output.
pub fn looks_like_tool_call_leak(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<tool_calls")
        || lower.contains("<tool_call")
        || lower.contains("</tool_call")
        || lower.contains("execute.call>")
        || lower.contains("<invoke ")
}

/// Remove model thinking tags and leaked tool-call XML envelopes before YAML parsing.
/// Handles suffixed tags emitted by some providers (e.g. `</think:6124c78e>`).
pub fn strip_model_envelopes(raw: &str) -> String {
    static RE_THINK_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<think(?:ing)?(?::[^>\s]*)?\s*>[\s\S]*?</think(?:ing)?(?::[^>\s]*)?\s*>").unwrap()
    });
    static RE_THINK_CLOSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)</think(?:ing)?(?::[^>\s]*)?\s*>").unwrap());
    static RE_TOOL_CALLS_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<tool_calls?(?::[^>\s]*)?\s*>[\s\S]*?</tool_calls?(?::[^>\s]*)?\s*>").unwrap()
    });

    let mut text = RE_THINK_BLOCK.replace_all(raw, "").into_owned();
    if let Some(last_close) = RE_THINK_CLOSE.find_iter(&text).last() {
        text = text[last_close.end()..].to_string();
    }
    text = RE_TOOL_CALLS_BLOCK.replace_all(&text, "").into_owned();
    text
}

/// YAML loading with pr_agent's resilient fallback chain (`load_yaml` +
/// `try_fix_yaml`). Returns a JSON value (object/array/scalar) or None.
pub fn load_yaml(response_text: &str, keys_fix_yaml: &[&str], first_key: &str, last_key: &str) -> Option<Value> {
    let original = response_text;
    let stripped = strip_model_envelopes(response_text);
    let mut text = stripped.trim_start_matches('\n').trim().to_string();
    for prefix in ["```yaml", "```yml", "```json", "```"] {
        if text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix) {
            text = text[prefix.len()..].to_string();
            break;
        }
    }
    if text.len() >= 5 && text[..5].eq_ignore_ascii_case("yaml\n") {
        text = text[5..].to_string();
    } else if text.len() >= 6 && text[..6].eq_ignore_ascii_case("yaml\r\n") {
        text = text[6..].to_string();
    }
    let mut text = text.trim_end().to_string();
    if let Some(rest) = text.strip_suffix("```") {
        text = rest.to_string();
    }

    if let Some(data) = try_parse(&text) {
        return Some(data);
    }
    try_fix_yaml(&text, keys_fix_yaml, first_key, last_key, original)
}

fn try_parse(text: &str) -> Option<Value> {
    let parsed: serde_yaml::Value = serde_yaml::from_str(text).ok()?;
    match parsed {
        serde_yaml::Value::Mapping(_) | serde_yaml::Value::Sequence(_) => serde_json::to_value(parsed).ok(),
        _ => None,
    }
}

fn list_dash_indent(lines: &[String]) -> Option<usize> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\s*)-\s+\S").unwrap());
    for line in lines.iter().rev() {
        if let Some(caps) = RE.captures(line) {
            return Some(caps.get(1).map_or(0, |m| m.as_str().len()));
        }
    }
    None
}

fn reindent_blocks(src: &str) -> String {
    static RE_HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[^#\s][^:]*:\s*[|>][-+]?\s*$").unwrap());
    static RE_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[^#\s][^:]*:").unwrap());

    let mut out: Vec<String> = src.split('\n').map(str::to_string).collect();
    let indent_of = |l: &str| l.len() - l.trim_start().len();
    let mut key_indent: i64 = -1;
    let mut block_indent: i64 = -1;

    for line in out.iter_mut() {
        if line.trim().is_empty() {
            continue;
        }
        let is_key = RE_KEY.is_match(line);
        if is_key && block_indent != -1 && (indent_of(line) as i64) <= key_indent {
            block_indent = -1;
            key_indent = -1;
        }
        if is_key {
            if RE_HEADER.is_match(line) {
                key_indent = indent_of(line) as i64;
                block_indent = key_indent + 4;
            }
            continue;
        }
        if block_indent == -1 {
            continue;
        }
        let indent = indent_of(line) as i64;
        if indent < block_indent {
            *line = format!("{}{}", " ".repeat(block_indent as usize), line.trim_start());
        }
    }
    out.join("\n")
}

fn try_repair_yaml_body(response_text: &str, keys_yaml: &[String]) -> Option<Value> {
    static RE_15: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\|\n").unwrap());
    static RE_16: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\s*[^#\s][^:]*:\s*(?:\||>|-?\d*)\s*\S.*?)\s{2,}(-\s+\S.*)$").unwrap());

    let lines: Vec<String> = response_text.split('\n').map(str::to_string).collect();

    let copy_f1: Vec<String> = lines
        .iter()
        .map(|l| {
            for key in keys_yaml {
                if let Some(idx) = l.find(key.as_str()) {
                    let after = l[idx + key.len()..].trim();
                    if after.is_empty()
                        || after == "[]"
                        || after == "{}"
                        || after.starts_with('|')
                        || after.starts_with('>')
                    {
                        continue;
                    }
                    let base_indent = l.len() - l.trim_start().len();
                    let val_indent = " ".repeat((base_indent + 2).max(4));
                    return format!("{}{key} |\n{val_indent}{after}", &l[..idx]);
                }
            }
            l.clone()
        })
        .collect();
    let f1_joined = copy_f1.join("\n");
    if let Some(data) = try_parse(&f1_joined) {
        return Some(data);
    }
    if let Some(data) = try_parse(&reindent_blocks(&f1_joined)) {
        return Some(data);
    }

    // 1.5: '|\n' -> '|2\n'
    let copy: Vec<String> = RE_15
        .replace_all(response_text, "|2\n")
        .split('\n')
        .map(str::to_string)
        .collect();
    if let Some(data) = try_parse(&copy.join("\n")) {
        return Some(data);
    }

    // 1.5b: indent depth-2 lines containing '}'
    let copy_b: Vec<String> = copy
        .iter()
        .map(|l| {
            let init_space = l.len() - l.trim_start().len();
            if init_space == 2 && !l.contains("|2") && l.contains('}') {
                format!("    {}", l.trim_start())
            } else {
                l.clone()
            }
        })
        .collect();
    if let Some(data) = try_parse(&copy_b.join("\n")) {
        return Some(data);
    }

    // 1.5: re-indent block-scalar continuation lines
    let copy: Vec<String> = reindent_blocks(response_text).split('\n').map(str::to_string).collect();
    if let Some(data) = try_parse(&copy.join("\n")) {
        return Some(data);
    }

    // 1.6: split list items the model emitted onto one line
    let copy: Vec<String> = copy
        .iter()
        .flat_map(|l| {
            if let Some(caps) = RE_16.captures(l) {
                let dash_indent = list_dash_indent(&copy).unwrap_or_else(|| l.len() - l.trim_start().len());
                let first = caps.get(1).map_or("", |m| m.as_str());
                let second = caps.get(2).map_or("", |m| m.as_str());
                format!("{first}\n{}{second}", " ".repeat(dash_indent))
                    .split('\n')
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            } else {
                vec![l.clone()]
            }
        })
        .collect();
    if let Some(data) = try_parse(&copy.join("\n")) {
        return Some(data);
    }

    // fallback 5: remove leading '+'
    let copy: Vec<String> = lines
        .iter()
        .map(|l| {
            if let Some(rest) = l.strip_prefix('+') {
                format!(" {rest}")
            } else {
                l.clone()
            }
        })
        .collect();
    if let Some(data) = try_parse(&copy.join("\n")) {
        return Some(data);
    }

    // fallback 6: tabs -> spaces
    if response_text.contains('\t')
        && let Some(data) = try_parse(&response_text.replace('\t', "    "))
    {
        return Some(data);
    }

    // fallback 7: indent sections for code blocks
    let improve_sections = ["existing_code:", "improved_code:", "response:", "why:"];
    let describe_sections = ["description:", "title:", "changes_diagram:", "pr_files:", "pr_ticket:"];
    let mut start_line: i64 = -1;
    let lines7: Vec<String> = response_text
        .split('\n')
        .enumerate()
        .map(|(i, l)| {
            let strip = l.trim_end();
            if improve_sections.iter().any(|k| strip.contains(k)) || describe_sections.iter().any(|k| strip.contains(k))
            {
                start_line = i as i64;
                return l.to_string();
            }
            if strip.ends_with(": |")
                || strip.ends_with(": |-")
                || strip.ends_with(": |2")
                || keys_yaml.iter().any(|k| strip.ends_with(k.as_str()))
            {
                start_line = -1;
                return l.to_string();
            }
            if start_line != -1 {
                return format!("    {l}");
            }
            l.to_string()
        })
        .collect();
    let t7 = lines7.join("\n").replace(" |\n", " |2\n");
    if let Some(data) = try_parse(&t7) {
        return Some(data);
    }

    // fallback 8: strip leading pipes
    if let Some(rest) = response_text.strip_prefix("|\n")
        && let Some(data) = try_parse(rest)
    {
        return Some(data);
    }

    None
}

pub fn try_fix_yaml(
    response_text: &str,
    keys_fix_yaml: &[&str],
    first_key: &str,
    last_key: &str,
    original: &str,
) -> Option<Value> {
    static RE_FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)```(yaml|yml|json)?\r?\n([\s\S]*?)```").unwrap());

    let mut keys_yaml: Vec<String> = KEYS_YAML.iter().map(|s| s.to_string()).collect();
    keys_yaml.extend(keys_fix_yaml.iter().map(|s| s.to_string()));

    if let Some(data) = try_repair_yaml_body(response_text, &keys_yaml) {
        return Some(data);
    }

    // fallback 2: extract fenced blocks, preferring yaml/yml blocks in reverse order
    let mut yaml_blocks: Vec<&str> = Vec::new();
    let mut other_blocks: Vec<&str> = Vec::new();
    for source in [response_text, original] {
        for caps in RE_FENCE.captures_iter(source) {
            let lang = caps.get(1).map(|m| m.as_str().to_ascii_lowercase()).unwrap_or_default();
            let Some(body) = caps.get(2).map(|m| m.as_str()) else {
                continue;
            };
            if lang == "yaml" || lang == "yml" {
                yaml_blocks.push(body);
            } else {
                other_blocks.push(body);
            }
        }
    }
    for block in yaml_blocks.into_iter().rev().chain(other_blocks.into_iter().rev()) {
        if let Some(data) = try_parse(block).or_else(|| try_repair_yaml_body(block, &keys_yaml)) {
            return Some(data);
        }
    }

    // fallback 3: remove leading/trailing braces
    let mut t3 = response_text.trim().to_string();
    if let Some(rest) = t3.strip_prefix('{') {
        t3 = rest.to_string();
    }
    if let Some(rest) = t3.strip_suffix('}') {
        t3 = rest.to_string();
    }
    if let Some(rest) = t3.strip_suffix(':') {
        t3 = rest.to_string();
    }
    if let Some(data) = try_parse(&t3) {
        return Some(data);
    }

    // fallback 4: extract from first_key line to EOF (or trailing prose boundary),
    // falling back to first_key..last_key bounded slice
    if !first_key.is_empty() {
        let marker = format!("{first_key}:");
        let line_start = response_text
            .rmatch_indices('\n')
            .find_map(|(pos, _)| {
                let candidate = &response_text[pos + 1..];
                candidate.starts_with(&marker).then_some(pos + 1)
            })
            .or_else(|| response_text.starts_with(&marker).then_some(0));

        if let Some(start) = line_start {
            let tail = response_text[start..].trim();
            if !tail.is_empty()
                && let Some(data) = try_parse(tail).or_else(|| try_repair_yaml_body(tail, &keys_yaml))
            {
                return Some(data);
            }
            if let Some(blank) = tail.find("\n\n") {
                let trimmed = tail[..blank].trim();
                if !trimmed.is_empty()
                    && let Some(data) = try_parse(trimmed).or_else(|| try_repair_yaml_body(trimmed, &keys_yaml))
                {
                    return Some(data);
                }
            }
        }
    }

    if !first_key.is_empty() && !last_key.is_empty() {
        let mut idx_start = response_text.find(&format!("\n{first_key}:"));
        if idx_start.is_none() {
            idx_start = response_text.find(&format!("{first_key}:"));
        }
        let idx_last = response_text.rfind(&format!("{last_key}:"));
        if let (Some(start), Some(last)) = (idx_start, idx_last) {
            let mut idx_end = response_text[last..]
                .find("\n\n")
                .map(|off| last + off)
                .unwrap_or(response_text.len());
            if idx_end < start {
                idx_end = response_text.len();
            }
            let mut t4 = response_text[start..idx_end].trim().to_string();
            if let Some(rest) = t4.strip_prefix("```yaml") {
                t4 = rest.to_string();
            }
            if let Some(rest) = t4.strip_prefix('`') {
                t4 = rest.to_string();
            }
            if let Some(rest) = t4.strip_suffix('`') {
                t4 = rest.to_string();
            }
            if !t4.is_empty()
                && let Some(data) = try_parse(&t4).or_else(|| try_repair_yaml_body(&t4, &keys_yaml))
            {
                return Some(data);
            }
        }
    }

    None
}
