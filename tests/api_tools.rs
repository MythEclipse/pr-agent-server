use std::collections::HashMap;
use std::fs;

use app::config::PrAgentConfig;
use app::review::diff::{EditType, FilePatchInfo, get_pr_diff, get_pr_multi_diffs};
use app::review::markdown::convert_to_markdown_v2;
use app::review::tools::dependency_facts::{analyse_dependency_pr, is_lockfile, is_manifest, render_dependency_facts};
use app::review::tools::describe::{derive_labels, insert_br_after_x_chars, parse_description_yaml, sanitize_diagram};
use app::review::tools::improve::parse_suggestions_yaml;
use laravel::config::Env;
use serde_json::{Map, Value, json};

fn empty_cfg() -> PrAgentConfig {
    PrAgentConfig::load(&Env::default())
}

fn tmp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pr-agent-api-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn file(filename: &str, patch: &str) -> FilePatchInfo {
    FilePatchInfo {
        filename: filename.to_string(),
        base_file: "a\nb\nc\n".to_string(),
        head_file: "a\nB\nc\n".to_string(),
        patch: patch.to_string(),
        edit_type: EditType::Modified,
        num_plus_lines: 1,
        num_minus_lines: 1,
    }
}

#[test]
fn describe_helpers_derive_labels_sanitize_and_wrap() {
    let map = |v: Value| v.as_object().unwrap().clone();

    assert_eq!(
        derive_labels(&map(json!({ "type": ["Bug fix", "Enhancement"] }))),
        vec!["Bug fix", "Enhancement"]
    );
    assert_eq!(
        derive_labels(&map(json!({ "type": "Bug fix, Tests" }))),
        vec!["Bug fix", "Tests"]
    );
    assert_eq!(
        derive_labels(&map(json!({ "labels": ["Bug fix"], "type": ["Other"] }))),
        vec!["Bug fix"]
    );
    assert!(derive_labels(&Map::new()).is_empty());

    assert_eq!(
        sanitize_diagram("```mermaid\nflowchart LR\n  A --> B\n```"),
        "flowchart LR\n  A --> B"
    );
    assert_eq!(sanitize_diagram("plain text without diagram"), "");
    assert_eq!(sanitize_diagram(""), "");
    assert_eq!(sanitize_diagram("graph TD\n  A --> B"), "graph TD\n  A --> B");

    let long = "a".repeat(80);
    let wrapped = insert_br_after_x_chars(&long, 70);
    assert!(wrapped.contains("<br>"));
    assert_eq!(wrapped.replace("<br>", ""), long);
    let with_tag = insert_br_after_x_chars("<code>abcdef</code>", 70);
    assert_eq!(with_tag.len(), "<code>abcdef</code>".len());
}

#[test]
fn describe_yaml_validation() {
    let fenced = parse_description_yaml("```yaml\nlabel: Bug fix\ndescription: x\n```").unwrap();
    assert_eq!(fenced["label"], "Bug fix");
    let bare = parse_description_yaml("label: Enhancement\ndescription: y").unwrap();
    assert_eq!(bare["label"], "Enhancement");
    assert!(parse_description_yaml("Looks fine to me!").is_none());
    assert!(parse_description_yaml("").is_none());
    assert!(parse_description_yaml("42").is_none());
    assert!(parse_description_yaml("\"just a string\"").is_none());
}

const VALID_SUGGESTIONS: &str = r#"code_suggestions:
  - relevant_file: src/app.ts
    suggestion_content: Handle the null case
    improved_code: |
      const x = y ?? 0
    one_sentence_summary: Guard the null
    label: Possible bug
    score: 8
"#;

#[test]
fn improve_suggestions_parsing() {
    let fenced = format!("```yaml\n{VALID_SUGGESTIONS}```");
    let out = parse_suggestions_yaml(&fenced).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].relevant_file, "src/app.ts");
    assert_eq!(out[0].score, Some(8.0));

    let out = parse_suggestions_yaml(VALID_SUGGESTIONS).unwrap();
    assert_eq!(out.len(), 1);

    let empty = parse_suggestions_yaml("```yaml\ncode_suggestions: []\n```").unwrap();
    assert!(empty.is_empty());

    assert!(parse_suggestions_yaml("I could not find anything to improve.").is_none());
    assert!(parse_suggestions_yaml("").is_none());
    assert!(parse_suggestions_yaml("```yaml\nother_key: 1\n```").is_none());
    assert!(parse_suggestions_yaml("```yaml\ncode_suggestions: nope\n```").is_none());
}

#[test]
fn get_pr_diff_orders_main_language_files_first() {
    let mut cfg = empty_cfg();
    cfg.max_model_tokens = 1500;
    cfg.output_buffer_soft_threshold = 1500;
    cfg.output_buffer_hard_threshold = 1000;
    let files = vec![
        file("docs/readme.md", "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"),
        file("src/app.py", "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"),
    ];
    let languages = HashMap::from([("Python".to_string(), 9000), ("Markdown".to_string(), 10)]);
    let result = get_pr_diff(&files, 0, "claude-opus-5", &cfg, &languages);
    let diff = result.diff;
    assert!(diff.find("src/app.py") < diff.find("docs/readme.md"));
}

#[test]
fn diff_resolves_model_limits_through_config() {
    let mut cfg = empty_cfg();
    cfg.max_model_tokens = 0;
    cfg.custom_model_max_tokens = 0;
    cfg.output_buffer_soft_threshold = 1500;
    cfg.output_buffer_hard_threshold = 1000;
    let files = vec![file("src/app.py", "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n")];

    let fits = get_pr_diff(&files, 150000, "gpt-5", &cfg, &HashMap::new());
    assert!(fits.remaining_files.is_empty());
    assert!(!fits.diff.is_empty());

    let over = get_pr_diff(&files, 150000, "some-unknown-model", &cfg, &HashMap::new());
    assert_eq!(over.remaining_files, vec!["src/app.py"]);
    assert_eq!(over.diff, "");

    let multi_fits = get_pr_multi_diffs(&files, 150000, "gpt-5", &cfg, 3, true);
    assert!(multi_fits.chunks[0].contains("## File:"));
    let multi_over = get_pr_multi_diffs(&files, 150000, "some-unknown-model", &cfg, 3, true);
    assert!(multi_over.chunks[0].contains("## File:"));
}

#[test]
fn model_token_limit_parity() {
    let mut cfg = empty_cfg();
    cfg.max_model_tokens = 0;
    cfg.custom_model_max_tokens = 0;
    assert_eq!(cfg.model_token_limit("claude-opus-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-haiku-4-5-20251001"), 200_000);
    assert_eq!(cfg.model_token_limit("some-unknown-model"), 128_000);

    cfg.max_model_tokens = 200;
    assert_eq!(cfg.model_token_limit("claude-opus-5"), 200);
}

#[test]
fn model_defaults_are_pinned() {
    let cfg = empty_cfg();
    assert_eq!(cfg.model, "claude-sonnet-5-5");
    assert_eq!(cfg.model_review, "claude-sonnet-5-5");
    assert_eq!(cfg.model_describe, "claude-sonnet-5-5");
    assert_eq!(cfg.model_improve, "claude-sonnet-5-5");
    for retired in ["claude-opus-5", "claude-sonnet-5"] {
        assert!(!cfg.fallback_models.iter().any(|m| m == retired));
    }

    let env: Env = [("PR_AGENT_MODEL", "ATLAS")].into_iter().collect();
    assert_eq!(PrAgentConfig::load(&env).model, "ATLAS");
}

#[test]
fn token_limits_for_5_5_generation() {
    let cfg = empty_cfg();
    assert_eq!(cfg.model_token_limit("claude-sonnet-5-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-opus-5-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-opus-5"), 1_000_000);
    assert_eq!(cfg.model_token_limit("claude-sonnet-5"), 1_000_000);
}

#[test]
fn private_key_resolution_order() {
    let fake_key = "[REDACTED PRIVATE KEY]\n";
    let dir = tmp_dir("private-key");
    fs::write(dir.join("private-key.pem"), fake_key).unwrap();

    let env: Env = [("PR_AGENT_APP_DIR", dir.to_string_lossy().to_string())]
        .into_iter()
        .collect();
    assert_eq!(PrAgentConfig::load(&env).private_key_pem, fake_key);

    let explicit = dir.join("other.pem");
    fs::write(&explicit, "EXPLICIT").unwrap();
    let env: Env = [
        ("PRIVATE_KEY_PATH", explicit.to_string_lossy().to_string()),
        ("PR_AGENT_APP_DIR", dir.to_string_lossy().to_string()),
    ]
    .into_iter()
    .collect();
    assert_eq!(PrAgentConfig::load(&env).private_key_pem, "EXPLICIT");

    let env: Env = [
        ("PRIVATE_KEY_PATH", dir.join("nope.pem").to_string_lossy().to_string()),
        ("PR_AGENT_APP_DIR", dir.to_string_lossy().to_string()),
    ]
    .into_iter()
    .collect();
    assert_eq!(PrAgentConfig::load(&env).private_key_pem, fake_key);

    let env: Env = [(
        "PR_AGENT_APP_DIR",
        std::env::temp_dir()
            .join("audit-no-such-dir")
            .to_string_lossy()
            .to_string(),
    )]
    .into_iter()
    .collect();
    assert_eq!(PrAgentConfig::load(&env).private_key_pem, "");
    let _ = fs::remove_dir_all(&dir);
}

fn pkg(from: &str, to: &str, file: &str) -> (String, String) {
    (
        file.to_string(),
        [
            "@@ -31,7 +31,7 @@".to_string(),
            "     \"hono\": \"^4.13.13\",".to_string(),
            format!("-    \"openai\": \"{from}\","),
            format!("+    \"openai\": \"{to}\","),
        ]
        .join("\n"),
    )
}

fn lock() -> (String, String) {
    (
        "pnpm-lock.yaml".to_string(),
        "@@ -1 +1 @@\n-  openai: 7.36.0\n+  openai: 7.38.0\n".to_string(),
    )
}

#[test]
fn dependency_pr_detection() {
    let r = analyse_dependency_pr(&[pkg("^7.36.0", "^7.38.0", "apps/backend/package.json"), lock()]);
    assert!(r.is_dependency_pr);
    assert!(r.lockfile_changed);

    let r = analyse_dependency_pr(&[
        pkg("^7.36.0", "^7.38.0", "apps/backend/package.json"),
        lock(),
        (
            "apps/api/src/main.ts".to_string(),
            "@@\n-const a = 1\n+const a = 2".to_string(),
        ),
    ]);
    assert!(!r.is_dependency_pr);
    assert!(r.other_files.iter().any(|f| f == "apps/api/src/main.ts"));
    assert_eq!(render_dependency_facts(&r), "");

    let r = analyse_dependency_pr(&[
        pkg("^1.0.0", "^1.0.1", "apps/backend/package.json"),
        (
            ".github/workflows/ci.yml".to_string(),
            "@@\n-  a: 1\n+  a: 2".to_string(),
        ),
        ("README.md".to_string(), "@@\n-x\n+y".to_string()),
    ]);
    assert!(r.is_dependency_pr);

    let r = analyse_dependency_pr(&[("src/x.ts".to_string(), "@@\n-a\n+b".to_string())]);
    assert!(!r.is_dependency_pr);
    assert!(r.bumps.is_empty());
}

#[test]
fn dependency_version_movement() {
    let r = analyse_dependency_pr(&[
        pkg("^7.36.0", "^7.38.0", "apps/backend/package.json"),
        (
            "apps/frontend/package.json".to_string(),
            "@@\n-    \"@tanstack/react-query\": \"^5.104.3\",\n+    \"@tanstack/react-query\": \"^5.104.4\","
                .to_string(),
        ),
        lock(),
    ]);
    let openai = r.bumps.iter().find(|b| b.name == "openai").unwrap();
    assert_eq!(openai.from, "^7.36.0");
    assert_eq!(openai.to, "^7.38.0");
    assert_eq!(openai.severity.as_str(), "minor");
    let rq = r.bumps.iter().find(|b| b.name == "@tanstack/react-query").unwrap();
    assert_eq!(rq.from, "^5.104.3");
    assert_eq!(rq.to, "^5.104.4");
    assert_eq!(rq.severity.as_str(), "patch");

    let sev = |from: &str, to: &str| {
        analyse_dependency_pr(&[pkg(from, to, "apps/backend/package.json")]).bumps[0]
            .severity
            .as_str()
            .to_string()
    };
    assert_eq!(sev("^1.2.3", "^2.0.0"), "major");
    assert_eq!(sev("^1.2.3", "^1.3.0"), "minor");
    assert_eq!(sev("^1.2.3", "^1.2.4"), "patch");

    let r = analyse_dependency_pr(&[pkg("^0.9.0", "^0.10.0", "apps/backend/package.json")]);
    assert!(r.bumps[0].zero_x);
    assert!(render_dependency_facts(&r).contains("0.x"));

    let r = analyse_dependency_pr(&[(
        "package.json".to_string(),
        "@@\n-    \"a\": \"1.0.0\",\n+    \"b\": \"1.0.0\",".to_string(),
    )]);
    assert!(r.bumps.is_empty());

    let r = analyse_dependency_pr(&[(
        "package.json".to_string(),
        "@@\n-    \"a\": \"1.0.0\",\n+    \"a\": \"1.0.0\",".to_string(),
    )]);
    assert!(r.bumps.is_empty());
}

#[test]
fn dependency_lockfile_consistency() {
    let r = analyse_dependency_pr(&[pkg("^1.0.0", "^1.1.0", "apps/backend/package.json")]);
    assert!(!r.lockfile_changed);
    assert!(
        r.manifests_without_lockfile
            .iter()
            .any(|f| f == "apps/backend/package.json")
    );
    assert!(render_dependency_facts(&r).contains("Lockfile not updated"));

    let r = analyse_dependency_pr(&[pkg("^1.0.0", "^1.1.0", "apps/backend/package.json"), lock()]);
    assert!(render_dependency_facts(&r).contains("Lockfile updated"));

    for f in [
        "pnpm-lock.yaml",
        "package-lock.json",
        "yarn.lock",
        "bun.lock",
        "Cargo.lock",
    ] {
        assert!(is_lockfile(&format!("some/dir/{f}")));
    }
    assert!(!is_lockfile("src/lock.ts"));
}

#[test]
fn dependency_rendering() {
    let r = analyse_dependency_pr(&[pkg("^1.0.0", "^2.0.0", "apps/backend/package.json"), lock()]);
    let md = render_dependency_facts(&r);
    assert!(md.contains("major bump"));
    assert!(md.contains("`openai`"));

    let r = analyse_dependency_pr(&[pkg("^1.0.0", "^1.2.0", "apps/backend/package.json"), lock()]);
    let md = render_dependency_facts(&r).to_lowercase();
    assert!(!md.contains("safe to merge"));
    assert!(!md.contains("no issues"));

    let r = analyse_dependency_pr(&[
        pkg("^5.0.5", "^5.1.0", "apps/backend/package.json"),
        pkg("^5.0.5", "^5.1.0", "apps/frontend/package.json"),
        lock(),
    ]);
    let md = render_dependency_facts(&r);
    assert_eq!(md.matches("`openai`").count(), 1);

    assert!(is_manifest("Cargo.toml"));
    assert!(is_manifest("pyproject.toml"));
    assert!(is_manifest("apps/api/package.json"));
    assert!(!is_manifest("src/app.ts"));
}

#[test]
fn review_markdown_renders_current_prompt_schema() {
    let current = json!({
        "review": {
            "score": "70",
            "key_issues_to_review": [{
                "relevant_file": "apps/api/src/users.ts",
                "issue_header": "SQL injection",
                "issue_content": "ids are interpolated into the query string without parameterisation.",
                "start_line": 12,
                "end_line": 14
            }],
            "security_concerns": "No"
        }
    });
    let md = convert_to_markdown_v2(&current, true, false);
    assert!(md.contains("SQL injection"));
    assert!(md.contains("interpolated into the query string"));
    assert!(md.contains("apps/api/src/users.ts:12-14"));
    assert!(!md.contains("** — \n") && !md.contains("** — \n"));

    let single = json!({
        "review": {
            "key_issues_to_review": [{
                "relevant_file": "a.ts",
                "issue_header": "Bug",
                "issue_content": "broken",
                "start_line": 7,
                "end_line": 7
            }]
        }
    });
    let md = convert_to_markdown_v2(&single, true, false);
    assert!(md.contains("a.ts:7**"));
    assert!(!md.contains("7-7"));

    let old = json!({
        "review": {
            "key_issues_to_review": [{
                "relevant_file": "b.ts",
                "relevant_line": "21",
                "suggestion": "Close the handle."
            }]
        }
    });
    let md = convert_to_markdown_v2(&old, true, false);
    assert!(md.contains("b.ts:21"));
    assert!(md.contains("Close the handle."));

    let ints = json!({
        "review": {
            "key_issues_to_review": [{
                "relevant_file": "c.ts",
                "issue_content": "x",
                "start_line": 5
            }]
        }
    });
    assert!(convert_to_markdown_v2(&ints, true, false).contains("c.ts:5"));

    let empty = json!({ "review": { "key_issues_to_review": [] } });
    assert!(convert_to_markdown_v2(&empty, true, false).contains("No key issues identified"));

    let newline = json!({
        "review": {
            "key_issues_to_review": [{
                "relevant_file": "src/findUsers.ts\n",
                "issue_header": "SQL Injection\n",
                "issue_content": "Parameterise the query.",
                "start_line": 4,
                "end_line": 6
            }]
        }
    });
    let md = convert_to_markdown_v2(&newline, true, false);
    assert!(md.contains("src/findUsers.ts:4-6"));
    assert!(!md.contains("**src/findUsers.ts\n:4-6**"));
}
