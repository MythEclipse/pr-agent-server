use app::config::PrAgentConfig;
use app::review::diff::{
    EditType, FilePatchInfo, clip_tokens, decouple_and_convert_to_hunks_with_lines_numbers, extend_patch,
    is_generated_or_invalid_file, parse_hunk_header,
};
use app::review::markdown::{convert_to_markdown_v2, emphasize_header, expand_minute_suffix, is_value_no};
use app::review::prompts::review::{REVIEW_SYSTEM_TEMPLATE, REVIEW_USER_TEMPLATE};
use app::review::template::render_template;
use app::review::tools::dependency_facts::{analyse_dependency_pr, render_dependency_facts};
use app::review::yaml::load_yaml;
use serde_json::json;

const SNAPSHOT: &str = include_str!("fixtures/review-prompt.snapshot.txt");

#[test]
fn review_templates_render_byte_identically_to_the_fixture() {
    let vars = json!({
        "title": "T",
        "branch": "b",
        "description": "d",
        "language": "TypeScript",
        "diff": "DIFF",
        "num_pr_files": 1,
        "num_max_findings": 3,
        "require_score": true,
        "require_tests": true,
        "require_estimate_effort_to_review": true,
        "require_estimate_contribution_time_cost": false,
        "require_can_be_split_review": false,
        "require_security_review": true,
        "require_todo_scan": false,
        "question_str": "",
        "answer_str": "",
        "extra_instructions": "",
        "skills_context": "",
        "repo_context": "",
        "commit_messages_str": "1. c",
        "custom_labels": "",
        "enable_custom_labels": false,
        "is_ai_metadata": false,
        "related_tickets": [],
        "duplicate_prompt_examples": false,
        "date": "2026-09-25",
    });
    let out = format!(
        "{}\n===USER===\n{}",
        render_template(REVIEW_SYSTEM_TEMPLATE, &vars).unwrap(),
        render_template(REVIEW_USER_TEMPLATE, &vars).unwrap()
    );
    if out != SNAPSHOT {
        let a: Vec<char> = out.chars().collect();
        let b: Vec<char> = SNAPSHOT.chars().collect();
        let idx = a
            .iter()
            .zip(&b)
            .position(|(x, y)| x != y)
            .unwrap_or(a.len().min(b.len()));
        let start = idx.saturating_sub(80);
        eprintln!("first diff at {idx} (out len {}, fixture len {})", a.len(), b.len());
        eprintln!(
            "OUT: {:?}",
            a[start..(idx + 120).min(a.len())].iter().collect::<String>()
        );
        eprintln!(
            "FIX: {:?}",
            b[start..(idx + 120).min(b.len())].iter().collect::<String>()
        );
    }
    assert_eq!(out, SNAPSHOT);
}

#[test]
fn template_render_fails_on_undefined_variables() {
    assert!(render_template("{{ missing }}", &json!({})).is_err());
}

#[test]
fn hunk_headers_parse_with_defaults() {
    let h = parse_hunk_header("@@ -10,3 +12,4 @@ fn main()").unwrap();
    assert_eq!((h.start1, h.size1, h.start2, h.size2), (10, 3, 12, 4));
    assert_eq!(h.section_header, "fn main()");
    let h = parse_hunk_header("@@ -1 +1 @@").unwrap();
    assert_eq!((h.size1, h.size2), (1, 1));
    assert!(parse_hunk_header("not a header").is_none());
}

#[test]
fn generated_and_binary_files_are_detected() {
    assert!(is_generated_or_invalid_file("Cargo.lock"));
    assert!(is_generated_or_invalid_file("web/app.min.js"));
    assert!(is_generated_or_invalid_file("assets/logo.png"));
    assert!(is_generated_or_invalid_file("public/images/logo-pixel.svg"));
    assert!(is_generated_or_invalid_file("public/images/og-image.png"));
    assert!(!is_generated_or_invalid_file("src/main.rs"));
}

#[test]
fn yaml_loader_recovers_fenced_and_repairable_responses() {
    let ok = load_yaml("```yaml\nreview:\n  score: 8\n```", &[], "review", "security_concerns").unwrap();
    assert_eq!(ok["review"]["score"], 8);

    let repaired = load_yaml("review:\n  score: 9\n", &[], "review", "security_concerns").unwrap();
    assert_eq!(repaired["review"]["score"], 9);

    assert!(load_yaml("not yaml at all: [", &[], "", "").is_none());
}

#[test]
fn markdown_v2_renders_score_effort_and_negations() {
    let data = json!({
        "review": {
            "estimated_effort_to_review_[1-5]": 3,
            "relevant_tests": "No relevant tests",
            "security_concerns": "No security concerns identified",
            "score": 8,
            "can_be_split": [],
            "key_issues_to_review": []
        }
    });
    let md = convert_to_markdown_v2(&data, true, true);
    assert!(md.starts_with("## PR Reviewer Guide 🔍\n\n<table>"));
    assert!(md.contains("3 🔵🔵🔵⚪⚪"));
    assert!(md.contains("No relevant tests"));
    assert!(md.contains("No security concerns identified"));
    assert!(md.contains("No key issues identified"));
    assert!(md.trim_end().ends_with("</table>"));

    assert!(is_value_no("No."));
    assert!(is_value_no("none of the above"));
    assert!(!is_value_no("SQL injection on line 4"));
    assert_eq!(expand_minute_suffix("1h 30m"), "1 h 30 m");
    assert_eq!(emphasize_header("Risk: line 4"), "**Risk**: line 4");
}

#[test]
fn dependency_pr_facts_render_bump_table_and_lockfile_warning() {
    let files = vec![(
        "package.json".to_string(),
        "@@ -1,3 +1,3 @@\n-\t\"left-pad\": \"1.2.0\",\n+\t\"left-pad\": \"2.0.0\",\n".to_string(),
    )];
    let report = analyse_dependency_pr(&files);
    assert!(report.is_dependency_pr);
    assert_eq!(report.bumps.len(), 1);
    assert_eq!(report.bumps[0].name, "left-pad");
    let md = render_dependency_facts(&report);
    assert!(md.contains("`left-pad`"));
    assert!(md.contains("**major**"));
    assert!(md.contains("Lockfile not updated"));
}

#[test]
fn hunk_conversion_numbers_new_lines() {
    let file = FilePatchInfo {
        filename: "src/a.rs".to_string(),
        base_file: String::new(),
        head_file: String::new(),
        patch: "@@ -1,2 +1,3 @@\n line1\n-old\n+new\n+added\n".to_string(),
        edit_type: EditType::Modified,
        num_plus_lines: 2,
        num_minus_lines: 1,
    };
    let out = decouple_and_convert_to_hunks_with_lines_numbers(&file.patch, Some(&file));
    assert!(out.contains("## File: 'src/a.rs'"));
    assert!(out.contains("__new hunk__"));
    assert!(out.contains("1  line1"));
    assert!(out.contains("2 +new"));
    assert!(out.contains("3 +added"));
    assert!(out.contains("__old hunk__"));
    assert!(out.contains("-old"));
}

#[test]
fn extend_patch_adds_context_lines() {
    let original = "a\nb\nc\nd\ne\nf";
    let patch = "@@ -3,1 +3,1 @@\n-c\n+C";
    let cfg = PrAgentConfig::default();
    let extended = extend_patch(patch, original, 1, 1, "src/x.rs", "", &cfg);
    assert!(extended.contains(" b"), "extended: {extended}");
    assert!(extended.contains(" d"), "extended: {extended}");
}

#[test]
fn clip_tokens_truncates_oversized_text() {
    let long = "word ".repeat(5000);
    let clipped = clip_tokens(&long, 100, None, true);
    assert!(clipped.len() < long.len());
    assert!(clipped.ends_with("\n...(truncated)"));
    assert_eq!(clip_tokens("short", 100, None, true), "short");
}
