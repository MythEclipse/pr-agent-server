// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * Fail-closed PR-workflow detector for `check_ci_with_suite_requirement`.
 *
 * `check_ci_with_suite_requirement` demands evidence that a real GitHub Actions
 * workflow ran on the head after an AI fix (`fix_commits > 0`), so a `[skip ci]`
 * commit cannot be merged on a third-party app's green check alone.
 *
 * However, repositories with NO PR-triggered GitHub Actions workflows can never
 * produce a `github-actions` CI run. Without checking whether any PR workflow is
 * configured, those PRs stall forever. This module inspects `.github/workflows`
 * at the head SHA and returns:
 *   - `"no"` only when we have positive proof that no active, non-self workflow
 *     can trigger on PR commits;
 *   - `"yes"` when any active workflow triggers on PR commits;
 *   - `"unknown"` on any API error, unexpected shape, or unparseable YAML
 *     (fail-closed: never waive the suite requirement on uncertainty).
 */

use std::collections::HashMap;
use std::sync::LazyLock;

use base64::Engine as _;
use percent_encoding::utf8_percent_encode;
use serde_json::Value;

use crate::worker::github::{GitHubApi, RequestOpts};

pub const SELF_WORKFLOW_FILES: &[&str] = &["dependabot-auto-merge.yml", "dependabot-auto-merge.yaml"];

const MAX_WORKFLOW_FILES: usize = 20;

const NON_PR_EVENTS: &[&str] = &[
    "workflow_dispatch",
    "workflow_call",
    "schedule",
    "release",
    "workflow_run",
    "issues",
    "issue_comment",
    "repository_dispatch",
    "merge_group",
    "deployment",
    "deployment_status",
    "page_build",
    "watch",
    "fork",
    "discussion",
    "discussion_comment",
    "label",
    "milestone",
    "project",
    "project_card",
    "project_column",
    "public",
    "create",
    "delete",
    "gollum",
    "registry_package",
    "package",
    "status",
    "check_run",
    "check_suite",
    "pull_request_review",
    "pull_request_review_comment",
    "branch_protection_rule",
    "member",
    "team_add",
];

const DEFAULT_BRANCHES: &[&str] = &["main", "master"];
const GLOB_OR_NEGATION_RE: &str = r"[*?\[\]!+]";

/** Strip `# ...` comments outside single/double quotes. */
fn strip_yaml_comment(line: &str) -> String {
    let mut in_single = false;
    let mut in_double = false;
    let mut out = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' && !in_double {
            in_single = !in_single;
            out.push(ch);
        } else if ch == '"' && !in_single && (i == 0 || chars[i - 1] != '\\') {
            in_double = !in_double;
            out.push(ch);
        } else if ch == '#' && !in_single && !in_double {
            if i == 0 || chars[i - 1].is_whitespace() {
                return out.trim_end().to_string();
            }
            out.push(ch);
        } else {
            out.push(ch);
        }
        i += 1;
    }
    out
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 {
        if (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')) {
            return s[1..s.len() - 1].to_string();
        }
    }
    s.to_string()
}

fn leading_spaces(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

fn is_block_scalar_header(val: &str) -> bool {
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^[|>][+-]?\d*$").unwrap());
    RE.is_match(val.trim())
}

/** Extract top-level `name:` from a GitHub Actions workflow YAML, or `None`. */
pub fn extract_workflow_name(yaml: &str) -> Option<String> {
    let cleaned_yaml = yaml.replace('\u{FEFF}', "").replace("\r\n", "\n");
    let lines: Vec<&str> = cleaned_yaml.split('\n').collect();
    let mut block_indent: Option<usize> = None;
    for raw_line in lines {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = leading_spaces(raw_line);
        if let Some(bi) = block_indent {
            if indent > bi {
                continue;
            }
            block_indent = None;
        }
        if indent != 0 {
            continue;
        }
        let clean_owned = strip_yaml_comment(raw_line);
        let clean = clean_owned.trim();
        static NAME_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^name\s*:\s*(.*)$").unwrap());
        let Some(m) = NAME_RE.captures(clean) else {
            continue;
        };
        let val = m.get(1).map(|g| g.as_str().trim()).unwrap_or("");
        if val.is_empty() || is_block_scalar_header(val) {
            return None;
        }
        let name = unquote_yaml_scalar(val).trim().to_string();
        return if name.is_empty() { None } else { Some(name) };
    }
    None
}

/** Parse a YAML flow sequence like `[a, "b", 'c']` into scalar items, or `None` if malformed / nested. */
fn parse_flow_sequence(raw: &str) -> Option<Vec<String>> {
    let s = raw.trim();
    if !s.starts_with('[') || !s.ends_with(']') {
        return None;
    }
    let inner = s[1..s.len() - 1].trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let mut items: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    for ch in inner.chars() {
        if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
        } else if ch == '"' && !in_single {
            in_double = !in_double;
            cur.push(ch);
        } else if (ch == '[' || ch == '{') && !in_single && !in_double {
            return None;
        } else if ch == ',' && !in_single && !in_double {
            let item = unquote_yaml_scalar(&cur).trim().to_string();
            if item.is_empty() {
                return None;
            }
            items.push(item);
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if in_single || in_double {
        return None;
    }
    let last = unquote_yaml_scalar(&cur).trim().to_string();
    if !last.is_empty() {
        items.push(last);
    }
    Some(items)
}

fn is_default_branch_only_list(items: &[String]) -> bool {
    static GLOB_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(GLOB_OR_NEGATION_RE).unwrap());
    if items.is_empty() {
        return false;
    }
    items
        .iter()
        .all(|b| !GLOB_RE.is_match(b) && DEFAULT_BRANCHES.contains(&b.as_str()))
}

/**
 * Evaluate a `push:` mapping block. Returns `true` (fail-closed) unless `push:`
 * has no `branches-ignore`, and either has `tags:` without `branches:`, or has
 * `branches:` containing only exact `main` / `master` literals.
 */
fn push_block_triggers_on_pr(lines: &[String]) -> bool {
    let mut has_branches = false;
    let mut has_tags = false;
    let mut branches_default_only = false;
    let mut i = 0;
    while i < lines.len() {
        let raw = &lines[i];
        let clean_owned = strip_yaml_comment(raw);
        let clean = clean_owned.trim();
        if clean.is_empty() {
            i += 1;
            continue;
        }
        let indent = leading_spaces(raw);
        static KEY_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"^([A-Za-z0-9_-]+)\s*:\s*(.*)$").unwrap());
        let Some(m) = KEY_RE.captures(clean) else {
            return true;
        };
        let key = m.get(1).map(|g| g.as_str()).unwrap_or("");
        let val = m.get(2).map(|g| g.as_str().trim()).unwrap_or("");
        if key == "branches-ignore" {
            return true;
        }
        if key == "tags" {
            has_tags = true;
            i += 1;
            while i < lines.len() {
                let sub = &lines[i];
                let sclean_owned = strip_yaml_comment(sub);
                let sclean = sclean_owned.trim();
                if sclean.is_empty() || leading_spaces(sub) > indent {
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        if key == "branches" {
            has_branches = true;
            if val.starts_with('[') {
                let mut combined = val.to_string();
                while !combined.contains(']') && i + 1 < lines.len() {
                    i += 1;
                    combined.push(' ');
                    combined.push_str(strip_yaml_comment(&lines[i]).trim());
                }
                let parsed = parse_flow_sequence(&combined);
                match parsed {
                    Some(p) if is_default_branch_only_list(&p) => {
                        branches_default_only = true;
                    }
                    _ => return true,
                }
                i += 1;
                continue;
            }
            if !val.is_empty() {
                let single = unquote_yaml_scalar(val).trim().to_string();
                if !is_default_branch_only_list(&[single]) {
                    return true;
                }
                branches_default_only = true;
                i += 1;
                continue;
            }
            // Block sequence under `branches:`
            let mut items: Vec<String> = Vec::new();
            i += 1;
            while i < lines.len() {
                let sub = &lines[i];
                let sub_clean_owned = strip_yaml_comment(sub);
                let sub_clean = sub_clean_owned.trim();
                if sub_clean.is_empty() {
                    i += 1;
                    continue;
                }
                if leading_spaces(sub) <= indent {
                    break;
                }
                if !sub_clean.starts_with('-') {
                    return true;
                }
                let item = unquote_yaml_scalar(&sub_clean[1..]).trim().to_string();
                if item.is_empty() {
                    return true;
                }
                items.push(item);
                i += 1;
            }
            if !is_default_branch_only_list(&items) {
                return true;
            }
            branches_default_only = true;
            continue;
        }
        // Other keys under `push:`
        i += 1;
        while i < lines.len() {
            let sub = &lines[i];
            let sclean_owned = strip_yaml_comment(sub);
            let sclean = sclean_owned.trim();
            if sclean.is_empty() || leading_spaces(sub) > indent {
                i += 1;
                continue;
            }
            break;
        }
    }
    if has_branches {
        return !branches_default_only;
    }
    if has_tags {
        return false;
    }
    true
}

/**
 * Determine whether a GitHub Actions workflow YAML can trigger on PR commits.
 * Fail-closed: returns `true` for any missing, unrecognized, or unparseable trigger.
 */
pub fn workflow_triggers_on_pr(yaml: &str) -> bool {
    let cleaned_yaml = yaml.replace('\u{FEFF}', "").replace("\r\n", "\n");
    let raw_lines: Vec<&str> = cleaned_yaml.split('\n').collect();
    let mut on_line_idx: Option<usize> = None;
    let mut on_inline_val = String::new();
    let mut block_indent: Option<usize> = None;
    for (i, raw) in raw_lines.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = leading_spaces(raw);
        if let Some(bi) = block_indent {
            if indent > bi {
                continue;
            }
            block_indent = None;
        }
        if indent != 0 {
            continue;
        }
        let clean_owned = strip_yaml_comment(raw);
        let clean = clean_owned.trim();
        static ON_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r#"^(?:on|'on'|"on")\s*:\s*(.*)$"#).unwrap());
        if let Some(m) = ON_RE.captures(clean) {
            on_line_idx = Some(i);
            on_inline_val = m.get(1).map(|g| g.as_str().trim()).unwrap_or("").to_string();
            break;
        }
        static ANY_KEY_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"^[^:#\s][^:]*:\s*(.*)$").unwrap());
        if let Some(m) = ANY_KEY_RE.captures(clean) {
            let v = m.get(1).map(|g| g.as_str().trim()).unwrap_or("");
            if is_block_scalar_header(v) {
                block_indent = Some(0);
            }
        }
    }
    let Some(on_line_idx) = on_line_idx else {
        return true;
    };

    if !on_inline_val.is_empty() {
        if on_inline_val.starts_with('[') {
            let mut combined = on_inline_val.clone();
            let mut j = on_line_idx;
            while !combined.contains(']') && j + 1 < raw_lines.len() {
                j += 1;
                combined.push(' ');
                combined.push_str(strip_yaml_comment(raw_lines[j]).trim());
            }
            let events = parse_flow_sequence(&combined);
            match events {
                Some(ev) if !ev.is_empty() => {
                    return ev.iter().any(|ev| !NON_PR_EVENTS.contains(&ev.as_str()));
                }
                _ => return true,
            }
        }
        let single = unquote_yaml_scalar(&on_inline_val).trim().to_string();
        if single.is_empty() || is_block_scalar_header(&single) {
            return true;
        }
        return !NON_PR_EVENTS.contains(&single.as_str());
    }

    // Collect block lines under `on:` (indent > 0 until next column-0 key).
    let mut on_block: Vec<&str> = Vec::new();
    for raw in raw_lines.iter().skip(on_line_idx + 1) {
        let clean_owned = strip_yaml_comment(raw);
        let clean = clean_owned.trim();
        if clean.is_empty() {
            continue;
        }
        if leading_spaces(raw) == 0 {
            break;
        }
        on_block.push(raw);
    }
    if on_block.is_empty() {
        return true;
    }
    let first_clean_owned = strip_yaml_comment(on_block[0]);
    let first_clean = first_clean_owned.trim();
    if first_clean.starts_with('-') {
        for raw in &on_block {
            let clean_owned = strip_yaml_comment(raw);
            let clean = clean_owned.trim();
            if !clean.starts_with('-') {
                return true;
            }
            let ev = unquote_yaml_scalar(&clean[1..]).trim().to_string();
            if ev.is_empty() || !NON_PR_EVENTS.contains(&ev.as_str()) {
                return true;
            }
        }
        return false;
    }

    let base_indent = leading_spaces(on_block[0]);
    let mut i = 0;
    while i < on_block.len() {
        let raw = on_block[i];
        let clean_owned = strip_yaml_comment(raw);
        let clean = clean_owned.trim();
        let indent = leading_spaces(raw);
        if indent != base_indent {
            return true;
        }
        static EVENT_KEY_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r#"^([A-Za-z0-9_'-]+|"[^"]+")\s*:\s*(.*)$"#).unwrap());
        let Some(m) = EVENT_KEY_RE.captures(clean) else {
            return true;
        };
        let ev = unquote_yaml_scalar(m.get(1).map(|g| g.as_str()).unwrap_or(""))
            .trim()
            .to_string();
        // Collect nested lines belonging to this event key.
        let mut sub_lines: Vec<&str> = Vec::new();
        i += 1;
        while i < on_block.len() && leading_spaces(on_block[i]) > base_indent {
            sub_lines.push(on_block[i]);
            i += 1;
        }
        if ev == "pull_request" || ev == "pull_request_target" {
            return true;
        }
        if ev == "push" {
            if sub_lines.is_empty() {
                return true;
            }
            let sub_owned: Vec<String> = sub_lines.iter().map(|s| s.to_string()).collect();
            if push_block_triggers_on_pr(&sub_owned) {
                return true;
            }
            continue;
        }
        if !NON_PR_EVENTS.contains(&ev.as_str()) {
            return true;
        }
    }
    false
}

async fn get_with_pat_fallback(api: &GitHubApi, token: &str, pat: &str, path: &str) -> crate::worker::github::GhResult {
    let res = api
        .request(
            "GET",
            path,
            RequestOpts {
                token: Some(token.to_string()),
                json: None,
                retries: None,
            },
        )
        .await;
    if (res.status == 401 || res.status == 403) && !pat.is_empty() {
        return api
            .request(
                "GET",
                path,
                RequestOpts {
                    token: Some(pat.to_string()),
                    json: None,
                    retries: None,
                },
            )
            .await;
    }
    res
}

/**
 * Check whether `repo` at `sha` has any active, non-self GitHub Actions
 * workflow configured to trigger on PR commits.
 */
pub async fn has_configured_pr_workflow(
    api: &GitHubApi,
    token: &str,
    repo: &str,
    sha: &str,
    pat: &str,
    self_check_names: &[&str],
) -> String {
    let dir_res = get_with_pat_fallback(
        api,
        token,
        pat,
        &format!(
            "/repos/{repo}/contents/.github/workflows?ref={}",
            utf8_percent_encode(sha, percent_encoding::NON_ALPHANUMERIC)
        ),
    )
    .await;
    if dir_res.status == 404 {
        return "no".to_string();
    }
    if dir_res.status != 200 || !dir_res.data.is_array() {
        return "unknown".to_string();
    }
    let arr = dir_res.data.as_array().unwrap();
    let candidates: Vec<&Value> = arr
        .iter()
        .filter(|entry| {
            let e = match entry.as_object() {
                Some(o) => o,
                None => return false,
            };
            if let Some(t) = e.get("type") {
                if !t.is_string() || t.as_str().unwrap_or("") != "file" {
                    return false;
                }
            }
            let name = match e.get("name").and_then(|v| v.as_str()) {
                Some(n) => n,
                None => return false,
            };
            if !name.ends_with(".yml") && !name.ends_with(".yaml") {
                return false;
            }
            !SELF_WORKFLOW_FILES.iter().any(|f| *f == name.to_lowercase())
        })
        .collect();
    if candidates.is_empty() {
        return "no".to_string();
    }
    if candidates.len() > MAX_WORKFLOW_FILES {
        return "unknown".to_string();
    }

    // Optional: filter out workflows disabled in repo Actions settings.
    let mut wf_meta: HashMap<String, (String, String)> = HashMap::new();
    let wf_res = get_with_pat_fallback(api, token, pat, "/repos/{repo}/actions/workflows?per_page=100").await;
    if wf_res.status == 200 {
        if let Some(data) = wf_res.data.as_object() {
            if let Some(workflows) = data.get("workflows").and_then(|v| v.as_array()) {
                for wf in workflows {
                    let w = match wf.as_object() {
                        Some(o) => o,
                        None => continue,
                    };
                    let path = match w.get("path").and_then(|v| v.as_str()) {
                        Some(p) => p,
                        None => continue,
                    };
                    let state = match w.get("state").and_then(|v| v.as_str()) {
                        Some(s) => s,
                        None => continue,
                    };
                    let name = w.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    wf_meta.insert(path.to_string(), (state.to_string(), name));
                }
            }
        }
    }

    let active_candidates: Vec<&Value> = candidates
        .iter()
        .filter(|c| {
            let e = c.as_object().unwrap();
            let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let wf_path: String = e
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!(".github/workflows/{name}"));
            let meta = wf_meta.get(&wf_path);
            match meta {
                None => true,
                Some((state, name)) => {
                    if state != "active" {
                        return false;
                    }
                    if !name.is_empty() && self_check_names.contains(&name.as_str()) {
                        return false;
                    }
                    true
                }
            }
        })
        .cloned()
        .collect();
    if active_candidates.is_empty() {
        return "no".to_string();
    }

    for c in active_candidates {
        let e = c.as_object().unwrap();
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let wf_path: String = e
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!(".github/workflows/{name}"));
        let encoded_path: String = wf_path
            .split('/')
            .map(|seg| utf8_percent_encode(seg, percent_encoding::NON_ALPHANUMERIC).collect::<String>())
            .collect::<Vec<_>>()
            .join("/");
        let file_res = get_with_pat_fallback(
            api,
            token,
            pat,
            &format!(
                "/repos/{repo}/contents/{encoded_path}?ref={}",
                utf8_percent_encode(sha, percent_encoding::NON_ALPHANUMERIC)
            ),
        )
        .await;
        if file_res.status != 200 || !file_res.data.is_object() {
            return "unknown".to_string();
        }
        let file = file_res.data.as_object().unwrap();
        let content = match file.get("content").and_then(|v| v.as_str()) {
            Some(c) => c,
            None => return "unknown".to_string(),
        };
        let encoding = file.get("encoding").and_then(|v| v.as_str()).unwrap_or("base64");
        let yaml: String = if encoding == "utf8" || encoding == "utf-8" {
            content.to_string()
        } else if encoding.is_empty() || encoding == "base64" {
            let cleaned: String = content.chars().filter(|c| !c.is_whitespace()).collect();
            match base64::engine::general_purpose::STANDARD.decode(cleaned.as_bytes()) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).to_string(),
                Err(_) => return "unknown".to_string(),
            }
        } else {
            return "unknown".to_string();
        };
        let wf_name = extract_workflow_name(&yaml);
        if let Some(name) = &wf_name {
            if self_check_names.contains(&name.as_str()) {
                continue;
            }
        }
        if workflow_triggers_on_pr(&yaml) {
            return "yes".to_string();
        }
    }
    "no".to_string()
}
