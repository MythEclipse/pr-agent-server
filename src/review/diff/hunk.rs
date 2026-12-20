use std::sync::LazyLock;

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditType {
    Added,
    Deleted,
    Modified,
    Renamed,
    Unknown,
}

impl EditType {
    pub fn as_str(self) -> &'static str {
        match self {
            EditType::Added => "added",
            EditType::Deleted => "deleted",
            EditType::Modified => "modified",
            EditType::Renamed => "renamed",
            EditType::Unknown => "unknown",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "added" => EditType::Added,
            "deleted" => EditType::Deleted,
            "modified" => EditType::Modified,
            "renamed" => EditType::Renamed,
            _ => EditType::Unknown,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FilePatchInfo {
    pub filename: String,
    pub base_file: String,
    pub head_file: String,
    pub patch: String,
    pub edit_type: EditType,
    pub num_plus_lines: i64,
    pub num_minus_lines: i64,
}

#[derive(Debug, Clone)]
pub struct HunkHeader {
    pub start1: i64,
    pub size1: i64,
    pub start2: i64,
    pub size2: i64,
    pub section_header: String,
}

pub fn parse_hunk_header(line: &str) -> Option<HunkHeader> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@[ ]?(.*)").unwrap());
    let caps = RE.captures(line)?;
    let num = |i: usize, default: i64| -> i64 {
        caps.get(i)
            .map_or(default, |m| m.as_str().parse::<i64>().unwrap_or(default))
    };
    Some(HunkHeader {
        start1: num(1, 0),
        size1: num(2, 1),
        start2: num(3, 0),
        size2: num(4, 1),
        section_header: caps.get(5).map_or(String::new(), |m| m.as_str().to_string()),
    })
}

pub fn omit_deletion_hunks(patch: &str) -> String {
    let lines: Vec<&str> = patch.split('\n').collect();
    let mut added_patched: Vec<String> = Vec::new();
    let mut temp_hunk: Vec<String> = Vec::new();
    let mut add_hunk = false;
    let mut inside_hunk = false;

    for line in lines {
        if line.starts_with("@@") {
            if parse_hunk_header(line).is_some() {
                if inside_hunk {
                    if add_hunk {
                        added_patched.extend(temp_hunk.iter().cloned());
                    }
                    temp_hunk.clear();
                    add_hunk = false;
                }
                temp_hunk.push(line.to_string());
                inside_hunk = true;
            }
        } else {
            temp_hunk.push(line.to_string());
            if !line.is_empty() && line.starts_with('+') {
                add_hunk = true;
            }
        }
    }
    if inside_hunk && add_hunk {
        added_patched.extend(temp_hunk);
    }
    added_patched.join("\n")
}

pub fn handle_patch_deletions(
    patch: &str,
    _original_file: &str,
    new_file: &str,
    _filename: &str,
    edit_type: EditType,
) -> Option<String> {
    if new_file.is_empty() && matches!(edit_type, EditType::Deleted | EditType::Unknown) {
        return None;
    }
    Some(omit_deletion_hunks(patch))
}

pub fn decouple_and_convert_to_hunks_with_lines_numbers(patch: &str, file: Option<&FilePatchInfo>) -> String {
    let mut out = String::new();
    if let Some(file) = file {
        if file.edit_type == EditType::Deleted {
            return format!("\n\n## File '{}' was deleted\n", file.filename.trim());
        }
        out = format!("\n\n## File: '{}'\n", file.filename.trim());
    }

    let patch_lines: Vec<&str> = patch.split('\n').collect();
    let mut new_content_lines: Vec<String> = Vec::new();
    let mut old_content_lines: Vec<String> = Vec::new();
    let mut matched = false;
    let mut start2: i64 = -1;
    let mut prev_header_line = String::new();
    let mut header_line = String::new();

    let flush_hunk = |out: &mut String,
                      matched: bool,
                      new_content_lines: &mut Vec<String>,
                      old_content_lines: &mut Vec<String>,
                      prev_header_line: &str,
                      start2: i64| {
        if matched && (!new_content_lines.is_empty() || !old_content_lines.is_empty()) {
            out.push_str(&format!("\n{prev_header_line}\n"));
            let is_plus = new_content_lines.iter().any(|l| l.starts_with('+'));
            let is_minus = old_content_lines.iter().any(|l| l.starts_with('-'));
            if is_plus || is_minus {
                *out = format!("{}\n__new hunk__\n", out.trim_end());
                for (i, line) in new_content_lines.iter().enumerate() {
                    out.push_str(&format!("{} {line}\n", start2 + i as i64));
                }
            }
            if is_minus {
                *out = format!("{}\n__old hunk__\n", out.trim_end());
                for line in old_content_lines.iter() {
                    out.push_str(&format!("{line}\n"));
                }
            }
            new_content_lines.clear();
            old_content_lines.clear();
        }
    };

    for (line_i, line) in patch_lines.iter().enumerate() {
        if line.to_lowercase().contains("no newline at end of file") {
            continue;
        }
        if line.starts_with("@@") {
            header_line = line.to_string();
            let m = parse_hunk_header(line);
            if m.is_some() && (!new_content_lines.is_empty() || !old_content_lines.is_empty()) {
                flush_hunk(
                    &mut out,
                    matched,
                    &mut new_content_lines,
                    &mut old_content_lines,
                    &prev_header_line,
                    start2,
                );
            }
            if let Some(h) = &m {
                prev_header_line = header_line.clone();
                start2 = h.start2;
            }
            matched = m.is_some();
        } else if line.starts_with('+') {
            new_content_lines.push(line.to_string());
        } else if line.starts_with('-') {
            old_content_lines.push(line.to_string());
        } else {
            if line.is_empty() && line_i > 0 {
                if line_i + 1 < patch_lines.len() && patch_lines[line_i + 1].starts_with("@@") {
                    continue;
                }
                if line_i + 1 == patch_lines.len() {
                    continue;
                }
            }
            new_content_lines.push(line.to_string());
            old_content_lines.push(line.to_string());
        }
    }
    flush_hunk(
        &mut out,
        matched,
        &mut new_content_lines,
        &mut old_content_lines,
        &prev_header_line,
        start2,
    );

    out.trim_end().to_string()
}
