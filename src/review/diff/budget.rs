use std::sync::LazyLock;

use crate::config::PrAgentConfig;
use crate::review::token::count_tokens;

use super::extend::extend_patch;
use super::filter::is_generated_or_invalid_file;
use super::hunk::{EditType, FilePatchInfo, decouple_and_convert_to_hunks_with_lines_numbers, handle_patch_deletions};
use super::multi::sort_files_by_main_languages;

pub struct PrDiffResult {
    pub diff: String,
    pub remaining_files: Vec<String>,
}

const DELETED_FILES_: &str = "Deleted files:\n";
const MORE_MODIFIED_FILES_: &str = "Additional modified files (insufficient token budget to process):\n";
const ADDED_FILES_: &str = "Additional added files (insufficient token budget to process):\n";

pub struct FullPatchResult {
    pub patches: Vec<String>,
    pub total_tokens: usize,
    pub remaining_files: Vec<String>,
    pub files_in_patch: Vec<String>,
}

pub fn generate_full_patch(
    file_dict: &[(String, String, usize, EditType)],
    max_tokens_model: i64,
    prompt_tokens: usize,
    cfg: &PrAgentConfig,
    convert_hunks_to_line_numbers: bool,
) -> FullPatchResult {
    let mut total_tokens = prompt_tokens as i64;
    let mut patches: Vec<String> = Vec::new();
    let mut remaining_files: Vec<String> = Vec::new();
    let mut files_in_patch: Vec<String> = Vec::new();
    let soft = cfg.output_buffer_soft_threshold;
    let hard = cfg.output_buffer_hard_threshold;

    for (filename, patch, tokens, _edit_type) in file_dict {
        let hard_threshold = (max_tokens_model - hard).max(0);
        let soft_threshold = (max_tokens_model - soft).max(0);
        if total_tokens > hard_threshold {
            remaining_files.push(filename.clone());
            continue;
        }
        if total_tokens + *tokens as i64 > soft_threshold {
            if soft >= max_tokens_model || soft <= 0 {
                patches.push(patch.clone());
                total_tokens += *tokens as i64;
                files_in_patch.push(filename.clone());
                continue;
            }
            remaining_files.push(filename.clone());
            continue;
        }
        let patch_final = if !convert_hunks_to_line_numbers {
            format!("\n\n## File: '{}'\n\n{}\n", filename.trim(), patch.trim())
        } else {
            format!("\n\n{}", patch.trim())
        };
        total_tokens += count_tokens(&patch_final) as i64;
        patches.push(patch_final);
        files_in_patch.push(filename.clone());
    }
    FullPatchResult {
        patches,
        total_tokens: total_tokens.max(0) as usize,
        remaining_files,
        files_in_patch,
    }
}

pub fn get_pr_diff(
    files: &[FilePatchInfo],
    prompt_tokens: usize,
    model: &str,
    cfg: &PrAgentConfig,
    languages: &std::collections::HashMap<String, i64>,
) -> PrDiffResult {
    let sorted_files = sort_files_by_main_languages(languages, files);

    let mut patches_extended: Vec<String> = Vec::new();
    let mut total_tokens = prompt_tokens as i64;
    for file in &sorted_files {
        if file.patch.is_empty() {
            continue;
        }
        let extended = extend_patch(
            &file.patch,
            &file.base_file,
            cfg.patch_extra_lines_before,
            cfg.patch_extra_lines_after,
            &file.filename,
            &file.head_file,
            cfg,
        );
        let converted_extended = decouple_and_convert_to_hunks_with_lines_numbers(&extended, Some(file));
        total_tokens += count_tokens(&converted_extended) as i64;
        patches_extended.push(converted_extended);
    }

    let max_tokens_model = cfg.model_token_limit(model);
    if total_tokens + cfg.output_buffer_soft_threshold < max_tokens_model {
        return PrDiffResult {
            diff: patches_extended.join("\n"),
            remaining_files: Vec::new(),
        };
    }

    let mut file_dict: Vec<(String, String, usize, EditType)> = Vec::new();
    let mut deleted_files: Vec<String> = Vec::new();
    for file in &sorted_files {
        let patched = handle_patch_deletions(
            &file.patch,
            &file.base_file,
            &file.head_file,
            &file.filename,
            file.edit_type,
        );
        let Some(patched) = patched else {
            if !deleted_files.contains(&file.filename) {
                deleted_files.push(file.filename.clone());
            }
            continue;
        };
        if patched.is_empty() {
            continue;
        }
        if is_generated_or_invalid_file(&file.filename) {
            continue;
        }
        let converted = decouple_and_convert_to_hunks_with_lines_numbers(&patched, Some(file));
        let tokens = count_tokens(&converted);
        file_dict.push((file.filename.clone(), converted, tokens, file.edit_type));
    }

    let FullPatchResult {
        patches,
        total_tokens: total_tokens_new,
        remaining_files,
        ..
    } = generate_full_patch(&file_dict, max_tokens_model, prompt_tokens, cfg, true);

    let max_tokens_for_lists = max_tokens_model - cfg.output_buffer_hard_threshold;
    let mut curr_token = total_tokens_new as i64;
    let mut final_diff = patches.join("\n");
    let mut included_filenames: Vec<String> = Vec::new();
    static FILE_RE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?m)^## File: '([^']+)'").unwrap());
    for p in &patches {
        if let Some(caps) = FILE_RE.captures(p) {
            included_filenames.push(caps.get(1).map_or("", |m| m.as_str()).to_string());
        } else {
            included_filenames.push(String::new());
        }
    }
    let mut added_list: Vec<String> = Vec::new();
    let mut modified_list: Vec<String> = Vec::new();
    let mut deleted_list: Vec<String> = deleted_files.clone();
    for f in &sorted_files {
        if f.edit_type == EditType::Deleted {
            if !deleted_list.contains(&f.filename) {
                deleted_list.push(f.filename.clone());
            }
            continue;
        }
        if included_filenames.iter().any(|n| n == &f.filename) {
            continue;
        }
        if f.edit_type == EditType::Added {
            added_list.push(f.filename.clone());
        } else {
            modified_list.push(f.filename.clone());
        }
    }
    let added_str = if !added_list.is_empty() {
        clip_tokens(
            &format!("{ADDED_FILES_}{}", added_list.join("\n")),
            max_tokens_for_lists - curr_token,
            None,
            true,
        )
    } else {
        String::new()
    };
    if !added_str.is_empty() {
        final_diff.push_str(&format!("\n\n{added_str}"));
        curr_token += count_tokens(&added_str) as i64 + 2;
    }
    let modified_str = if !modified_list.is_empty() {
        clip_tokens(
            &format!("{MORE_MODIFIED_FILES_}{}", modified_list.join("\n")),
            max_tokens_for_lists - curr_token,
            None,
            true,
        )
    } else {
        String::new()
    };
    if !modified_str.is_empty() {
        final_diff.push_str(&format!("\n\n{modified_str}"));
        curr_token += count_tokens(&modified_str) as i64 + 2;
    }
    let deleted_str = if !deleted_list.is_empty() {
        clip_tokens(
            &format!("{DELETED_FILES_}{}", deleted_list.join("\n")),
            max_tokens_for_lists - curr_token,
            None,
            true,
        )
    } else {
        String::new()
    };
    if !deleted_str.is_empty() {
        final_diff.push_str(&format!("\n\n{deleted_str}"));
    }

    PrDiffResult {
        diff: final_diff,
        remaining_files,
    }
}

pub fn clip_tokens(text: &str, max_tokens: i64, num_input_tokens: Option<usize>, add_three_dots: bool) -> String {
    if text.is_empty() || max_tokens <= 0 {
        return String::new();
    }
    let input_tokens = num_input_tokens.unwrap_or_else(|| count_tokens(text));
    if input_tokens as i64 <= max_tokens {
        return text.to_string();
    }
    let ratio = text.chars().count() as f64 / (input_tokens.max(1) as f64);
    let target_chars = (max_tokens as f64 * ratio * 0.9).floor() as usize;
    let mut clipped: String = text.chars().take(target_chars).collect();
    if add_three_dots {
        clipped.push_str("\n...(truncated)");
    }
    clipped
}
