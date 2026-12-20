use crate::config::PrAgentConfig;

use super::extend::extend_patch;
use super::filter::is_generated_or_invalid_file;
use super::hunk::{FilePatchInfo, decouple_and_convert_to_hunks_with_lines_numbers, handle_patch_deletions};
use crate::review::token::count_tokens;

pub struct MultiDiffResult {
    pub chunks: Vec<String>,
    pub chunks_no_line_numbers: Vec<String>,
}

/// Port of pr_processing.get_pr_multi_diffs: split the PR diff into up to
/// `max_calls` chunks, each with line-numbered hunks.
pub fn get_pr_multi_diffs(
    files: &[FilePatchInfo],
    prompt_tokens: usize,
    model: &str,
    cfg: &PrAgentConfig,
    max_calls: usize,
    add_line_numbers: bool,
) -> MultiDiffResult {
    let max_tokens_model = cfg.model_token_limit(model);

    let mut patches_extended: Vec<String> = Vec::new();
    let mut patches_extended_no_ln: Vec<String> = Vec::new();
    let mut total_tokens = prompt_tokens as i64;
    for file in files {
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
        let converted = decouple_and_convert_to_hunks_with_lines_numbers(&extended, Some(file));
        patches_extended.push(converted.clone());
        patches_extended_no_ln.push(format!("## File: '{}'\n\n{}", file.filename.trim(), extended.trim()));
        total_tokens += count_tokens(&converted) as i64;
    }
    let single = patches_extended.join("\n");
    let single_no_ln = patches_extended_no_ln.join("\n\n");
    if total_tokens + cfg.output_buffer_soft_threshold < max_tokens_model {
        return MultiDiffResult {
            chunks: vec![single],
            chunks_no_line_numbers: vec![single_no_ln],
        };
    }

    let mut file_dict: Vec<(String, String, String, i64)> = Vec::new();
    for file in files {
        if file.patch.is_empty() {
            continue;
        }
        let patched = handle_patch_deletions(
            &file.patch,
            &file.base_file,
            &file.head_file,
            &file.filename,
            file.edit_type,
        );
        let Some(patched) = patched else {
            continue;
        };
        if patched.is_empty() {
            continue;
        }
        if is_generated_or_invalid_file(&file.filename) {
            continue;
        }
        let converted = decouple_and_convert_to_hunks_with_lines_numbers(&patched, Some(file));
        let tokens = count_tokens(&converted) as i64;
        file_dict.push((file.filename.clone(), converted, patched, tokens));
    }
    file_dict.sort_by_key(|entry| std::cmp::Reverse(entry.3));

    let mut chunks: Vec<String> = Vec::new();
    let mut chunks_no_line_numbers: Vec<String> = Vec::new();
    let mut call_number = 1usize;
    let mut cur_chunk: Vec<String> = Vec::new();
    let mut cur_chunk_tokens = prompt_tokens as i64;
    let mut cur_chunk_no_ln: Vec<String> = Vec::new();

    let flush = |chunks: &mut Vec<String>,
                 chunks_no_line_numbers: &mut Vec<String>,
                 cur_chunk: &mut Vec<String>,
                 cur_chunk_no_ln: &mut Vec<String>,
                 cur_chunk_tokens: &mut i64| {
        if cur_chunk.is_empty() {
            return;
        }
        chunks.push(cur_chunk.join("\n"));
        chunks_no_line_numbers.push(cur_chunk_no_ln.join("\n"));
        cur_chunk.clear();
        cur_chunk_no_ln.clear();
        *cur_chunk_tokens = prompt_tokens as i64;
    };

    for (filename, patch_ln_converted, raw_patch, tokens) in &file_dict {
        if call_number > max_calls {
            break;
        }
        let patch_no_ln = format!("\n\n## File: '{}' \n\n{}\n", filename.trim(), raw_patch.trim());
        let patch_ln = if add_line_numbers {
            patch_ln_converted.clone()
        } else {
            patch_no_ln.clone()
        };
        if cur_chunk_tokens + tokens > max_tokens_model - cfg.output_buffer_soft_threshold && !cur_chunk.is_empty() {
            flush(
                &mut chunks,
                &mut chunks_no_line_numbers,
                &mut cur_chunk,
                &mut cur_chunk_no_ln,
                &mut cur_chunk_tokens,
            );
            call_number += 1;
            if call_number > max_calls {
                break;
            }
        }
        cur_chunk.push(patch_ln);
        cur_chunk_no_ln.push(patch_no_ln);
        cur_chunk_tokens += tokens;
    }
    flush(
        &mut chunks,
        &mut chunks_no_line_numbers,
        &mut cur_chunk,
        &mut cur_chunk_no_ln,
        &mut cur_chunk_tokens,
    );
    MultiDiffResult {
        chunks: if chunks.is_empty() { vec![single] } else { chunks },
        chunks_no_line_numbers: if chunks_no_line_numbers.is_empty() {
            vec![single_no_ln]
        } else {
            chunks_no_line_numbers
        },
    }
}

/// Language-based file ordering (simplified but deterministic).
pub fn sort_files_by_main_languages(
    languages: &std::collections::HashMap<String, i64>,
    files: &[FilePatchInfo],
) -> Vec<FilePatchInfo> {
    let mut lang_list: Vec<(String, i64)> = languages.iter().map(|(k, v)| (k.clone(), *v)).collect();
    lang_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let lang_list: Vec<String> = lang_list.into_iter().map(|(k, _)| k).collect();

    let extension_for = |ext: &str| -> &'static str {
        match ext {
            "py" => "Python",
            "ts" | "tsx" => "TypeScript",
            "js" | "jsx" => "JavaScript",
            "go" => "Go",
            "rs" => "Rust",
            "java" => "Java",
            "kt" => "Kotlin",
            "rb" => "Ruby",
            "php" => "PHP",
            "cs" => "C#",
            "cpp" => "C++",
            "c" | "h" => "C",
            "vue" => "Vue",
            "swift" => "Swift",
            "scala" => "Scala",
            "html" => "HTML",
            "css" => "CSS",
            "scss" => "SCSS",
            "sh" | "bash" => "Shell",
            "yml" | "yaml" => "YAML",
            "json" => "JSON",
            "toml" => "TOML",
            "md" => "Markdown",
            "dockerfile" => "Dockerfile",
            _ => "Other",
        }
    };
    let file_langs: Vec<(&FilePatchInfo, &'static str)> = files
        .iter()
        .map(|f| {
            let ext = f.filename.split('.').next_back().unwrap_or("").to_lowercase();
            (f, extension_for(&ext))
        })
        .collect();

    let mut ordered: Vec<FilePatchInfo> = Vec::new();
    for lang in &lang_list {
        for (file, file_lang) in &file_langs {
            if file_lang.eq_ignore_ascii_case(lang) {
                ordered.push((*file).clone());
            }
        }
    }
    for (file, file_lang) in &file_langs {
        if !lang_list.iter().any(|l| l.eq_ignore_ascii_case(file_lang)) {
            ordered.push((*file).clone());
        }
    }
    ordered
}
