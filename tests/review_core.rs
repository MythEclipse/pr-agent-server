use app::config::PrAgentConfig;
use app::review::diff::{
    EditType, FilePatchInfo, decouple_and_convert_to_hunks_with_lines_numbers, extend_patch, generate_full_patch,
    omit_deletion_hunks, parse_hunk_header,
};
use app::review::markdown::{convert_to_markdown_v2, is_value_no};
use app::review::prompts::review::{REVIEW_SYSTEM_TEMPLATE, REVIEW_USER_TEMPLATE};
use app::review::template::render_template;
use app::review::token::count_tokens;
use app::review::tools::agent_review::{
    build_agent_prompt, build_agent_prompt_with_facts, cleanup_review_workdir, fresh_review_workdir, patch_filename,
    render_review_response, stage_patches,
};
use app::review::tools::review::large_pr_notice;
use app::review::yaml::{load_yaml, looks_like_tool_call_leak};
use app::worker::agent::{AgentClient, AgentClientOptions, PostOptions};
use app::worker::proc::ProcResult;
use laravel::config::Env;
use serde_json::{Value, json};

#[test]
fn parse_hunk_header_parses_sections_and_single_line_hunks() {
    let h = parse_hunk_header("@@ -12,4 +13,6 @@ def foo()").unwrap();
    assert_eq!(h.start1, 12);
    assert_eq!(h.size1, 4);
    assert_eq!(h.start2, 13);
    assert_eq!(h.size2, 6);
    assert_eq!(h.section_header, "def foo()");
    let h = parse_hunk_header("@@ -1 +1 @@").unwrap();
    assert_eq!(h.start1, 1);
    assert_eq!(h.size1, 1);
    assert_eq!(h.start2, 1);
    assert_eq!(h.size2, 1);
    assert_eq!(h.section_header, "");
}

#[test]
fn omit_deletion_hunks_drops_delete_only_hunks() {
    let patch = [
        "@@ -1,3 +1,3 @@",
        " line1",
        "-old",
        "+new",
        " line3",
        "@@ -5,3 +5,1 @@",
        "-a",
        "-b",
        "+c",
        "@@ -10,2 +10,2 @@",
        "-gone1",
        "-gone2",
    ]
    .join("\n");
    let out = omit_deletion_hunks(&patch);
    assert!(out.contains("-old"));
    assert!(out.contains("+new"));
    assert!(out.contains("+c"));
    assert!(!out.contains("-gone1"));
}

#[test]
fn extend_patch_adds_context_lines_with_line_numbers() {
    let original = ["a", "b", "c", "d", "e", "f"].join("\n");
    let patch = "@@ -2,1 +2,1 @@\n b\n-c\n+d\n";
    let cfg = PrAgentConfig::load(&Env::default());
    let extended = extend_patch(patch, &original, 1, 1, "test.ts", "", &cfg);
    assert!(extended.contains("@@ -1,3 +1,3 @@"));
    assert!(extended.contains(" a"));
    assert!(extended.contains(" c"));
}

#[test]
fn decouple_convert_renders_numbered_hunks_and_deleted_marker() {
    let patch = "@@ -1,3 +1,3 @@\n line1\n-old\n+new\n line3\n";
    let file = FilePatchInfo {
        filename: "src/x.py".into(),
        base_file: "line1\nold\nline3\n".into(),
        head_file: "line1\nnew\nline3\n".into(),
        patch: patch.into(),
        edit_type: EditType::Modified,
        num_plus_lines: 1,
        num_minus_lines: 1,
    };
    let out = decouple_and_convert_to_hunks_with_lines_numbers(patch, Some(&file));
    assert!(out.contains("## File: 'src/x.py'"));
    assert!(out.contains("__new hunk__"));
    assert!(out.contains("__old hunk__"));
    assert!(out.contains("1  line1"));
    assert!(out.contains("2 +new"));
    assert!(out.contains("-old"));

    let gone = FilePatchInfo {
        filename: "gone.py".into(),
        base_file: "x".into(),
        head_file: "".into(),
        patch: "".into(),
        edit_type: EditType::Deleted,
        num_plus_lines: 0,
        num_minus_lines: 1,
    };
    let out = decouple_and_convert_to_hunks_with_lines_numbers("", Some(&gone));
    assert!(out.contains("was deleted"));
}

#[test]
fn generate_full_patch_respects_token_budget() {
    let mut cfg = PrAgentConfig::load(&Env::default());
    cfg.max_model_tokens = 200;
    cfg.custom_model_max_tokens = 200;
    cfg.output_buffer_soft_threshold = 0;
    cfg.output_buffer_hard_threshold = 0;
    let file_dict = vec![
        ("a.py".to_string(), "aaa".to_string(), 10, EditType::Modified),
        ("b.py".to_string(), "bbb".to_string(), 10, EditType::Modified),
    ];
    let res = generate_full_patch(&file_dict, 100, 5, &cfg, true);
    assert_eq!(res.patches.len(), 2);
    assert!(res.remaining_files.is_empty());
    let res2 = generate_full_patch(&file_dict, 11, 10, &cfg, true);
    assert_eq!(res2.patches.len(), 1);
    assert_eq!(res2.remaining_files.len(), 1);
}

#[test]
fn load_yaml_parses_clean_review() {
    let text = "review:\n  score: 89\n  relevant_tests: |\n    No\n  key_issues_to_review:\n    - relevant_file: src/x.py\n      issue_header: Possible Bug\n      issue_content: something\n      start_line: 12\n      end_line: 14\n";
    let data = load_yaml(&text, &["review:", "relevant_tests:"], "review", "security_concerns").unwrap();
    let review = &data["review"];
    assert_eq!(review["score"], 89);
    assert_eq!(review["key_issues_to_review"].as_array().unwrap().len(), 1);
}

#[test]
fn load_yaml_recovers_from_fenced_yaml() {
    let text = "Here is the review:\n```yaml\nreview:\n  score: 42\n```\n";
    let data = load_yaml(&text, &[], "review", "security_concerns").unwrap();
    assert!(data.get("review").is_some());
}

#[test]
fn load_yaml_recovers_from_fence_followed_by_prose() {
    let text = "```yaml\nreview:\n  estimated_effort_to_review_[1-5]: 1\n  security_concerns: |\n    No\n```\n\n**Review summary:**\n\nThis is a Dependabot patch-level dependency bump.\nNothing to flag.";
    let data = load_yaml(&text, &[], "review", "security_concerns").unwrap();
    let review = &data["review"];
    assert_eq!(review["estimated_effort_to_review_[1-5]"], 1);
    assert_eq!(review["security_concerns"].as_str().unwrap().trim(), "No");
    let md = convert_to_markdown_v2(&data, true, true);
    assert!(!md.contains("Review summary"));
}

#[test]
fn load_yaml_recovers_under_indented_block_scalar() {
    let text = [
        "```yaml",
        "review:",
        "  ticket_compliance_check:",
        "    - ticket_url: |",
        " dependabot/npm_and_yarn/vite-8.3.4",
        "      ticket_requirements: |",
        "        - Bump the vite dev dependency.",
        "  estimated_effort_to_review_[1-5]: 1",
        "  key_issues_to_review:",
        "    - relevant_file: |",
        "        package.json",
        "      issue_header: |",
        "        Major Version Bump",
        "      start_line: 1",
        "      end_line: 1",
        "  security_concerns: |",
        "    No",
        "```",
    ]
    .join("\n");
    let data = load_yaml(&text, &[], "review", "security_concerns").unwrap();
    let review = &data["review"];
    assert_eq!(review["security_concerns"].as_str().unwrap().trim(), "No");
    let issues = review["key_issues_to_review"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    let compliance = review["ticket_compliance_check"].as_array().unwrap();
    assert_eq!(
        compliance[0]["ticket_url"].as_str().unwrap().trim(),
        "dependabot/npm_and_yarn/vite-8.3.4"
    );
    assert!(
        compliance[0]["ticket_requirements"]
            .to_string()
            .contains("Bump the vite dev dependency")
    );
}

#[test]
fn load_yaml_splits_collapsed_list_items() {
    let text = [
        "```yaml",
        "review:",
        "  ticket_compliance_check: []",
        "  estimated_effort_to_review_[1-5]: |",
        "    2",
        "",
        "  key_issues_to_review:",
        "    - relevant_file: |",
        "        package.json",
        "      issue_header: |",
        "        Major version bump",
        "      start_line: 1",
        "      end_line: 1    - relevant_file: |",
        "        package.json",
        "      issue_header: |",
        "        Lockfile not updated",
        "      start_line: 1",
        "      end_line: 1",
        "",
        "  security_concerns: |",
        "    No",
        "```",
    ]
    .join("\n");
    let data = load_yaml(&text, &[], "review", "security_concerns").unwrap();
    let review = &data["review"];
    assert_eq!(review["key_issues_to_review"].as_array().unwrap().len(), 2);
    assert_eq!(review["security_concerns"].as_str().unwrap().trim(), "No");
}

#[test]
fn count_tokens_with_o200k() {
    let n = count_tokens("Hello world");
    assert!(n > 0);
    assert!(n < 10);
}

#[test]
fn convert_to_markdown_v2_renders_sections() {
    let md = convert_to_markdown_v2(
        &json!({
            "review": {
                "estimated_effort_to_review": "3",
                "relevant_tests": "No",
                "security_concerns": "No",
                "key_issues_to_review": [],
                "score": 89
            }
        }),
        true,
        true,
    );
    assert!(md.contains("## PR Reviewer Guide 🔍"));
    assert!(md.contains("🔵"));
    assert!(md.contains("No relevant tests"));
    assert!(md.contains("Score"));
}

#[test]
fn render_template_strict_undefined_and_review_prompts() {
    let rendered = render_template(
        "{% if require_score %}s={{score}}{% endif %}",
        &json!({ "require_score": true, "score": 89 }),
    )
    .unwrap();
    assert_eq!(rendered, "s=89");
    assert!(render_template("{{missing}}", &json!({})).is_err());

    let vars: Value = json!({
        "title": "feat: x",
        "branch": "main",
        "description": "desc",
        "language": "TypeScript",
        "diff": "diff",
        "num_pr_files": 2,
        "num_max_findings": 3,
        "require_score": true,
        "require_tests": true,
        "require_estimate_effort_to_review": true,
        "require_security_review": true,
        "require_estimate_contribution_time_cost": false,
        "require_can_be_split_review": false,
        "require_todo_scan": false,
        "question_str": "",
        "answer_str": "",
        "extra_instructions": "",
        "skills_context": "",
        "repo_context": "",
        "commit_messages_str": "1. fix",
        "custom_labels": "",
        "enable_custom_labels": false,
        "is_ai_metadata": false,
        "related_tickets": [],
        "duplicate_prompt_examples": false,
        "date": "2026-09-21"
    });
    let sys = render_template(REVIEW_SYSTEM_TEMPLATE, &vars).unwrap();
    assert!(sys.contains("You are PR-Reviewer"));
    assert!(sys.contains("key_issues_to_review"));
    let mut user_vars = vars.clone();
    user_vars["diff"] = json!("the diff");
    let user = render_template(REVIEW_USER_TEMPLATE, &user_vars).unwrap();
    assert!(user.contains("Title: feat: x"));
    assert!(user.contains("the diff"));
}

#[test]
fn model_token_limit_uses_real_window() {
    let mut cfg = PrAgentConfig::load(&Env::default());
    cfg.max_model_tokens = 0;
    cfg.custom_model_max_tokens = 0;
    assert_eq!(cfg.model_token_limit("claude-opus-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-sonnet-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-haiku-4-5-20251001"), 200_000);
    cfg.max_model_tokens = 50_000;
    assert_eq!(cfg.model_token_limit("claude-opus-5"), 50_000);
}

#[test]
fn partial_review_disclosure_names_and_caps_files() {
    let notice = large_pr_notice(&["src/big.ts".into(), "src/other.ts".into()]);
    assert!(notice.contains("2 file(s) were not analysed"));
    assert!(notice.contains("src/big.ts"));
    assert!(notice.contains("src/other.ts"));
    assert!(notice.to_lowercase().contains("never seen by the model"));

    let many: Vec<String> = (0..35).map(|i| format!("src/file{i}.ts")).collect();
    let notice = large_pr_notice(&many);
    assert!(notice.contains("35 file(s) were not analysed"));
    assert!(notice.contains("src/file19.ts"));
    assert!(!notice.contains("src/file20.ts"));
    assert!(notice.contains("and 15 more"));

    assert!(large_pr_notice(&[]).contains("0 file(s)"));
}

#[test]
fn is_value_no_rejects_real_findings_starting_with_no() {
    assert!(is_value_no("No"));
    assert!(is_value_no("No security concerns identified"));
    assert!(!is_value_no("No, missing auth check on /admin"));
}

#[test]
fn agent_patch_staging_writes_every_file_with_safe_names_and_accurate_index() {
    let cfg = PrAgentConfig::load(&Env::default());
    let files = vec![
        FilePatchInfo {
            filename: "src/a.rs".into(),
            base_file: "line1\nold\n".into(),
            head_file: "line1\nnew\n".into(),
            patch: "@@ -1,2 +1,2 @@\n line1\n-old\n+new\n".into(),
            edit_type: EditType::Modified,
            num_plus_lines: 1,
            num_minus_lines: 1,
        },
        FilePatchInfo {
            filename: "src/../../weird name; rm -rf / b.rs".into(),
            base_file: "first\n".into(),
            head_file: "first\nsecond\n".into(),
            patch: "@@ -1,1 +1,2 @@\n first\n+second\n".into(),
            edit_type: EditType::Modified,
            num_plus_lines: 1,
            num_minus_lines: 0,
        },
        FilePatchInfo {
            filename: "src/gone.rs".into(),
            base_file: "x".into(),
            head_file: "".into(),
            patch: "".into(),
            edit_type: EditType::Deleted,
            num_plus_lines: 0,
            num_minus_lines: 1,
        },
    ];

    let workdir = fresh_review_workdir("acme", "widget", 42);
    let name = format!("{}.prompt.txt", workdir.file_name().unwrap().to_string_lossy());
    let prompt_audit = workdir.parent().unwrap().join(&name);
    std::fs::write(&prompt_audit, "audit").unwrap();

    let index = stage_patches(&workdir, &files, &cfg).unwrap();
    assert_eq!(index.len(), 3);

    let diff_dir = workdir.join("diff");
    let entries: Vec<String> = std::fs::read_dir(&diff_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries.len(), 4, "three patches plus DIFF_INDEX.txt");
    assert!(entries.contains(&"DIFF_INDEX.txt".to_string()));

    let index_text = std::fs::read_to_string(diff_dir.join("DIFF_INDEX.txt")).unwrap();
    for (i, file) in files.iter().enumerate() {
        let patch_name = patch_filename(&file.filename, i);
        assert!(!patch_name.contains('/'));
        assert!(!patch_name.contains(".."));
        assert!(patch_name.ends_with(".patch"));
        assert!(entries.contains(&patch_name));
        let expected = format!("{patch_name}\t{}", file.filename);
        assert!(index_text.lines().any(|line| line == expected));
        let body = std::fs::read_to_string(diff_dir.join(&patch_name)).unwrap();
        if file.edit_type == EditType::Deleted {
            assert!(body.contains(&format!("## File '{}' was deleted", file.filename.trim())));
        } else {
            assert!(body.contains(&format!("## File: '{}'", file.filename.trim())));
        }
    }
    let weird = std::fs::read_to_string(diff_dir.join(patch_filename(&files[1].filename, 1))).unwrap();
    assert!(weird.contains("+second"));
    let deleted = std::fs::read_to_string(diff_dir.join(patch_filename(&files[2].filename, 2))).unwrap();
    assert!(deleted.contains("was deleted"));

    cleanup_review_workdir(&workdir, workdir.file_name().unwrap().to_str().unwrap());
    assert!(!workdir.exists());
    assert!(!prompt_audit.exists());
}

#[test]
fn agent_review_prompt_carries_schema_and_read_all_patch_instructions() {
    let vars = json!({
        "title": "feat: x",
        "branch": "main",
        "description": "desc",
        "language": "TypeScript",
        "diff": "SHOULD NOT APPEAR",
        "num_pr_files": 2,
        "num_max_findings": 3,
        "require_score": true,
        "require_tests": true,
        "require_estimate_effort_to_review": true,
        "require_security_review": true,
        "require_estimate_contribution_time_cost": false,
        "require_can_be_split_review": false,
        "require_todo_scan": false,
        "question_str": "",
        "answer_str": "",
        "extra_instructions": "",
        "skills_context": "",
        "repo_context": "",
        "commit_messages_str": "1. fix",
        "custom_labels": "",
        "enable_custom_labels": false,
        "is_ai_metadata": false,
        "related_tickets": [],
        "duplicate_prompt_examples": false,
        "date": "2026-09-21"
    });
    let prompt = build_agent_prompt(vars.as_object().unwrap(), 2).unwrap();
    assert!(prompt.contains("class PRReview(BaseModel)"));
    assert!(prompt.contains("key_issues_to_review"));
    assert!(prompt.contains("security_concerns"));
    assert!(prompt.contains("Title: feat: x"));
    assert!(prompt.contains("1. fix"));
    assert!(!prompt.contains("SHOULD NOT APPEAR"));
    assert!(prompt.contains("./diff/"));
    assert!(prompt.contains("DIFF_INDEX.txt"));
    assert!(prompt.contains("EVERY `.patch` file"));
    assert!(prompt.contains("in batches if needed"));
    assert!(prompt.contains("Do NOT modify any files"));
    assert!(prompt.contains("Do NOT push"));
    assert!(prompt.contains("Return ONLY the `$PRReview` YAML object"));
    assert!(prompt.contains("no prose, commentary, or code fences"));
}

#[test]
fn render_review_response_parses_yaml_and_rejects_garbage() {
    let cfg = PrAgentConfig::load(&Env::default());
    let yaml = "```yaml\nreview:\n  score: 89\n  estimated_effort_to_review_[1-5]: 2\n  relevant_tests: |\n    No\n  security_concerns: |\n    No\n  key_issues_to_review: []\n```";
    let (md, data) = render_review_response(yaml, &cfg).unwrap();
    assert_eq!(data["review"]["score"], 89);
    assert!(md.contains("## PR Reviewer Guide 🔍"));
    assert!(render_review_response("still not yaml: [", &cfg).is_none());
    assert!(render_review_response("foo: bar", &cfg).is_none());
}

#[test]
fn load_yaml_strips_unopened_thinking_prose_with_suffixed_close_tag() {
    let cfg = PrAgentConfig::load(&Env::default());
    let raw = "I'll analyze the PR diff carefully.\nLet me produce the final YAML output.</think:6124c78e>```yaml\nreview:\n  ticket_compliance_check: []\n  estimated_effort_to_review_[1-5]: 1\n  score: 95\n  relevant_tests: |\n    Yes\n  key_issues_to_review: []\n  security_concerns: |\n    No\n```";
    let (md, data) = render_review_response(raw, &cfg).unwrap();
    assert_eq!(data["review"]["score"], 95);
    assert!(md.contains("## PR Reviewer Guide 🔍"));
}

#[test]
fn load_yaml_prefers_last_yaml_fence_and_repairs_extracted_block() {
    let raw = [
        "<think>",
        "```rust",
        "fn helper() {}",
        "```",
        "</think>",
        "```yaml",
        "review:",
        "  estimated_effort_to_review_[1-5]: 2",
        "  key_issues_to_review:",
        "    - relevant_file: |",
        " src/main.rs",
        "      issue_header: Possible Bug",
        "      issue_content: Check error path: timeout handling",
        "      start_line: 10",
        "      end_line: 12",
        "  security_concerns: |",
        "    No",
        "```",
    ]
    .join("\n");
    let data = load_yaml(&raw, &["issue_content:"], "review", "security_concerns").unwrap();
    assert_eq!(data["review"]["estimated_effort_to_review_[1-5]"], 2);
    assert_eq!(data["review"]["key_issues_to_review"].as_array().unwrap().len(), 1);
}

#[test]
fn load_yaml_extracts_unfenced_review_without_security_concerns() {
    let raw =
        "Here is my analysis:\n\nreview:\n  score: 91\n  relevant_tests: |\n    Yes\n  key_issues_to_review: []\n";
    let data = load_yaml(raw, &[], "review", "security_concerns").unwrap();
    assert_eq!(data["review"]["score"], 91);
}

#[test]
fn render_review_response_rejects_raw_tool_call_leak() {
    let cfg = PrAgentConfig::load(&Env::default());
    let leaked = "I'll analyze this PR diff.<tool_calls:6124c78e><tool_call:6124c78e>execute.call>{\"tool\":\"bash\",\"args\":{\"command\":\"ls\"}}</tool_call:6124c78e></tool_calls:6124c78e>";
    assert!(looks_like_tool_call_leak(leaked));
    assert!(render_review_response(leaked, &cfg).is_none());
}

#[test]
fn render_review_response_emits_pure_markdown_without_html_tables() {
    let cfg = PrAgentConfig::load(&Env::default());
    let yaml = "```yaml\nreview:\n  ticket_compliance_check:\n    - ticket_url: https://github.com/MythEclipse/repo/security/dependabot/22 (GHSA-p9q2-3w37-w9wr)\n      overall_compliance_level: Partially\n  estimated_effort_to_review_[1-5]: 1\n  score: 85\n  relevant_tests: Yes\n  key_issues_to_review: []\n  security_concerns: No\n```";
    let (md, data) = render_review_response(yaml, &cfg).unwrap();
    assert_eq!(data["review"]["score"], 85);
    assert!(md.starts_with("## PR Reviewer Guide 🔍"));
    assert!(!md.contains("<table>"));
    assert!(!md.contains("<tr>"));
    assert!(!md.contains("<td>"));
    assert!(md.contains("[22 (GHSA-p9q2-3w37-w9wr)](https://github.com/MythEclipse/repo/security/dependabot/22)"));

    let safety = app::worker::pr::safety::analyze_review_safety(&md);
    assert!(
        safety.safe,
        "expected pure-markdown clean review to be safe: {safety:?}"
    );
}

#[test]
fn render_review_response_accepts_flat_yaml_json_and_direct_markdown() {
    let cfg = PrAgentConfig::load(&Env::default());

    let flat_yaml = "estimated_effort_to_review_[1-5]: 2\nscore: 90\nrelevant_tests: No\nkey_issues_to_review: []\nsecurity_concerns: No\n";
    let (md, data) = render_review_response(flat_yaml, &cfg).unwrap();
    assert_eq!(data["review"]["score"], 90);
    assert!(md.contains("## PR Reviewer Guide 🔍"));
    assert!(!md.contains("<table>"));

    let json_body = r#"{"review":{"score":77,"estimated_effort_to_review_[1-5]":1,"key_issues_to_review":[],"security_concerns":"No"}}"#;
    let (md, data) = render_review_response(json_body, &cfg).unwrap();
    assert_eq!(data["review"]["score"], 77);
    assert!(md.contains("### 🏅 Score: 77"));

    let direct_md = "### Summary\n\nLooks clean overall and fixes the null check.\n\n**Score**: 88\n\n### 🔒 No security concerns identified\n";
    let (md, data) = render_review_response(direct_md, &cfg).unwrap();
    assert_eq!(data["review"]["score"], 88);
    assert!(md.starts_with("## PR Reviewer Guide 🔍"));
    assert!(md.contains("Looks clean overall"));
}

#[test]
fn convert_to_markdown_v2_splits_ticket_url_annotation_in_gfm_mode() {
    let data = json!({
        "review": {
            "ticket_compliance_check": [{
                "ticket_url": "https://github.com/MythEclipse/repo/security/dependabot/22 (GHSA-p9q2-3w37-w9wr)",
                "overall_compliance_level": "Partially"
            }]
        }
    });
    let md = convert_to_markdown_v2(&data, true, false);
    assert!(md.contains("<table>"));
    assert!(md.contains("[22 (GHSA-p9q2-3w37-w9wr)](https://github.com/MythEclipse/repo/security/dependabot/22)"));
}

#[test]
fn build_agent_prompt_with_facts_includes_dep_facts_and_lockfile_note() {
    let vars = json!({
        "title": "fix(deps): bump minimatch",
        "branch": "fix/vuln-minimatch",
        "description": "",
        "language": "JavaScript",
        "diff": "",
        "num_pr_files": 1,
        "num_max_findings": 3,
        "require_score": true,
        "require_tests": true,
        "require_estimate_effort_to_review": true,
        "require_security_review": true,
        "require_estimate_contribution_time_cost": false,
        "require_can_be_split_review": false,
        "require_todo_scan": false,
        "question_str": "",
        "answer_str": "",
        "extra_instructions": "",
        "skills_context": "",
        "repo_context": "",
        "commit_messages_str": "",
        "custom_labels": "",
        "enable_custom_labels": false,
        "is_ai_metadata": false,
        "related_tickets": [],
        "duplicate_prompt_examples": false,
        "date": "2027-01-02"
    });
    let facts = "### Dependency changes\n\nLockfile updated alongside the manifests.";
    let prompt = build_agent_prompt_with_facts(vars.as_object().unwrap(), 1, facts).unwrap();
    assert!(prompt.contains("Dependency & lockfile facts (from raw PR diff)"));
    assert!(prompt.contains("intentionally filtered out of `./diff/`"));
    assert!(prompt.contains("Lockfile updated alongside the manifests."));
}

#[tokio::test]
async fn agent_post_full_preserves_entire_final_response_beyond_snippet_tail() {
    let long = format!("review:\n  score: 89\n  notes: |\n    {}\n", "x".repeat(1200));
    let expected = long.clone();
    let dir = std::env::temp_dir().join(format!("pr-agent-post-full-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let client = AgentClient::new(AgentClientOptions {
        python: Some("/bin/fake-python".to_string()),
        root: Some("/fake/hermes".to_string()),
        driver: Some("/fake/driver.py".to_string()),
        api_key: Some("k".to_string()),
        is_root: Some(std::sync::Arc::new(|| false)),
        spawn: Some(std::sync::Arc::new(move |argv, _opts| {
            let spec: Value = serde_json::from_str(&std::fs::read_to_string(&argv[2]).unwrap()).unwrap();
            std::fs::write(
                spec["resultFile"].as_str().unwrap(),
                json!({
                    "ok": true,
                    "completed": true,
                    "finalResponse": expected
                })
                .to_string(),
            )
            .unwrap();
            ProcResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
                exited_due_to_timeout: false,
            }
        })),
        ..Default::default()
    });

    let full = client
        .post_full(
            "review the diff",
            PostOptions {
                workdir: Some(dir.to_string_lossy().to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(full.ok, "unexpected error: {}", full.snippet);
    assert_eq!(full.final_response, long);
    assert!(full.snippet.chars().count() <= 400);
    assert!(full.final_response.len() > full.snippet.len());
    assert!(full.snippet.contains(&"x".repeat(300)));

    let short = client
        .post(
            "review the diff",
            PostOptions {
                workdir: Some(dir.to_string_lossy().to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(short.ok);
    assert_eq!(short.snippet, full.snippet);
    let _ = std::fs::remove_dir_all(&dir);
}
