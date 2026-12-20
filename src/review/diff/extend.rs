use crate::config::PrAgentConfig;

use super::filter::should_skip_patch;
use super::hunk::parse_hunk_header;

const MAX_EXTRA_LINES: i64 = 10;

fn slice_lines(lines: &[String], start: i64, end: i64) -> Vec<String> {
    let len = lines.len() as i64;
    let s = if start < 0 {
        (len + start).max(0)
    } else {
        start.min(len)
    };
    let e = if end < 0 { (len + end).max(0) } else { end.min(len) };
    if e <= s {
        return Vec::new();
    }
    lines[s as usize..e as usize].to_vec()
}

fn arrays_equal(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

fn check_hunk_lines_match(i: usize, original_lines: &[String], patch_lines: &[String], start1: i64) -> bool {
    if i + 1 < patch_lines.len() && patch_lines[i + 1].starts_with(' ') {
        let orig_idx = start1 - 1;
        let original = if orig_idx >= 0 && (orig_idx as usize) < original_lines.len() {
            original_lines[orig_idx as usize].as_str()
        } else {
            ""
        };
        if patch_lines[i + 1].trim() != original.trim() {
            return false;
        }
    }
    true
}

pub fn extend_patch(
    patch_str: &str,
    original_file_str: &str,
    patch_extra_lines_before: i64,
    patch_extra_lines_after: i64,
    filename: &str,
    new_file_str: &str,
    cfg: &PrAgentConfig,
) -> String {
    if patch_str.is_empty()
        || (patch_extra_lines_before == 0 && patch_extra_lines_after == 0)
        || original_file_str.is_empty()
    {
        return patch_str.to_string();
    }
    if should_skip_patch(filename, &cfg.patch_extension_skip_types) {
        return patch_str.to_string();
    }

    let allow_dynamic_context = cfg.allow_dynamic_context;
    let patch_extra_before_dynamic = cfg.max_extra_lines_before_dynamic_context.min(MAX_EXTRA_LINES);

    let file_original_lines: Vec<String> = original_file_str.split('\n').map(str::to_string).collect();
    let file_new_lines: Vec<String> = if new_file_str.is_empty() {
        Vec::new()
    } else {
        new_file_str.split('\n').map(str::to_string).collect()
    };
    let len_original_lines = file_original_lines.len() as i64;
    let patch_lines: Vec<String> = patch_str.split('\n').map(str::to_string).collect();
    let mut extended_patch_lines: Vec<String> = Vec::new();

    let mut is_valid_hunk = true;
    let mut start1: i64 = -1;
    let mut size1: i64 = -1;
    let mut start2: i64 = -1;
    let mut size2: i64 = -1;

    let calc_context_limits =
        |before: i64, start1: i64, size1: i64, start2: i64, size2: i64, after: i64| -> (i64, i64, i64, i64) {
            let ext_start1 = 1.max(start1 - before);
            let mut ext_size1 = size1 + (start1 - ext_start1) + after;
            let ext_start2 = 1.max(start2 - before);
            let mut ext_size2 = size2 + (start2 - ext_start2) + after;
            if ext_start1 - 1 + ext_size1 > len_original_lines {
                let delta_cap = ext_start1 - 1 + ext_size1 - len_original_lines;
                ext_size1 = (ext_size1 - delta_cap).max(size1);
                ext_size2 = (ext_size2 - delta_cap).max(size2);
            }
            (ext_start1, ext_size1, ext_start2, ext_size2)
        };

    for (i, line) in patch_lines.iter().enumerate() {
        if line.starts_with("@@") {
            if let Some(m) = parse_hunk_header(line) {
                if is_valid_hunk && start1 != -1 && patch_extra_lines_after > 0 {
                    let slice = slice_lines(
                        &file_original_lines,
                        start1 + size1 - 1,
                        start1 + size1 - 1 + patch_extra_lines_after,
                    );
                    extended_patch_lines.extend(slice.iter().map(|l| format!(" {l}")));
                }
                let mut section_header = m.section_header.clone();
                start1 = m.start1;
                size1 = m.size1;
                start2 = m.start2;
                size2 = m.size2;

                is_valid_hunk = check_hunk_lines_match(i, &file_original_lines, &patch_lines, start1);

                if is_valid_hunk && (patch_extra_lines_before > 0 || patch_extra_lines_after > 0) {
                    let mut limits = calc_context_limits(
                        patch_extra_lines_before,
                        start1,
                        size1,
                        start2,
                        size2,
                        patch_extra_lines_after,
                    );
                    let mut delta_lines_original: Vec<String> = Vec::new();
                    if allow_dynamic_context && !file_new_lines.is_empty() {
                        limits = calc_context_limits(
                            patch_extra_before_dynamic,
                            start1,
                            size1,
                            start2,
                            size2,
                            patch_extra_lines_after,
                        );
                        let lines_before_original = slice_lines(&file_original_lines, limits.0 - 1, start1 - 1);
                        let lines_before_new = slice_lines(&file_new_lines, limits.2 - 1, start2 - 1);
                        let mut found_header = false;
                        if !section_header.is_empty() {
                            for j in 0..lines_before_original.len() {
                                if lines_before_original[j].contains(&section_header) {
                                    limits.0 += j as i64;
                                    limits.2 += j as i64;
                                    limits.1 -= j as i64;
                                    limits.3 -= j as i64;
                                    let dyn_orig = lines_before_original[j..].to_vec();
                                    let dyn_new = lines_before_new[j.min(lines_before_new.len())..].to_vec();
                                    if arrays_equal(&dyn_orig, &dyn_new) {
                                        found_header = true;
                                        section_header.clear();
                                    }
                                    break;
                                }
                            }
                        }
                        if !found_header {
                            limits = calc_context_limits(
                                patch_extra_lines_before,
                                start1,
                                size1,
                                start2,
                                size2,
                                patch_extra_lines_after,
                            );
                        }
                    }

                    delta_lines_original = slice_lines(&file_original_lines, limits.0 - 1, start1 - 1)
                        .iter()
                        .map(|l| format!(" {l}"))
                        .collect();
                    if !file_new_lines.is_empty() {
                        let mut delta_lines_new = slice_lines(&file_new_lines, limits.2 - 1, start2 - 1)
                            .iter()
                            .map(|l| format!(" {l}"))
                            .collect::<Vec<_>>();
                        if !arrays_equal(&delta_lines_original, &delta_lines_new) {
                            let mut found_mini_match = false;
                            for k in 0..delta_lines_original.len() {
                                let a = delta_lines_original[k..].to_vec();
                                let b = if k < delta_lines_new.len() {
                                    delta_lines_new[k..].to_vec()
                                } else {
                                    Vec::new()
                                };
                                if arrays_equal(&a, &b) {
                                    delta_lines_original = a;
                                    delta_lines_new = b;
                                    limits.0 += k as i64;
                                    limits.1 -= k as i64;
                                    limits.2 += k as i64;
                                    limits.3 -= k as i64;
                                    found_mini_match = true;
                                    break;
                                }
                            }
                            if !found_mini_match {
                                limits = (start1, size1, start2, size2);
                                delta_lines_original.clear();
                            }
                        }
                    }

                    if !section_header.is_empty() && !allow_dynamic_context {
                        for l in &delta_lines_original {
                            if l.contains(&section_header) {
                                section_header.clear();
                                break;
                            }
                        }
                    }
                    extended_patch_lines.push(format!(
                        "@@ -{},{} +{},{} @@ {}",
                        limits.0, limits.1, limits.2, limits.3, section_header
                    ));
                    extended_patch_lines.extend(delta_lines_original);
                    continue;
                } else {
                    extended_patch_lines.push(format!("@@ -{start1},{size1} +{start2},{size2} @@ {section_header}"));
                    continue;
                }
            }
        }
        extended_patch_lines.push(line.clone());
    }

    if start1 != -1 && patch_extra_lines_after > 0 && is_valid_hunk {
        let delta = slice_lines(
            &file_original_lines,
            start1 + size1 - 1,
            start1 + size1 - 1 + patch_extra_lines_after,
        );
        extended_patch_lines.extend(delta.iter().map(|l| format!(" {l}")));
    }

    extended_patch_lines.join("\n")
}
