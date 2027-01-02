mod common;

use std::sync::{Arc, Mutex, OnceLock};

use app::config::PrAgentConfig;
use app::services::github::{CiReadiness, GitHubProvider};
use base64::{Engine, engine::general_purpose::STANDARD};
use common::{HttpStub, StubRequest, StubResponse, query_param};
use laravel::config::Env;
use rand::rng;
use rsa::{PrivateKey, pkcs1::EncodeRsaPrivateKey};
use serde_json::{Value, json};

static FIXTURE: OnceLock<String> = OnceLock::new();

/// Throwaway RSA private key generated at test time: no real secret is committed
/// to the repository (the `tests/fixtures/*.pem` files were removed for this
/// reason). Mirrors the key generation already used by `tests/github_key.rs`.
fn fixture() -> &'static str {
    FIXTURE.get_or_init(|| fixture_pem())
}

fn fixture_pem() -> String {
    let mut rng = rng();
    let key = PrivateKey::new(&mut rng, 2048).expect("failed to generate test RSA key");
    let der = key
        .to_pkcs1_der()
        .expect("failed to serialize PKCS#1 key")
        .as_bytes()
        .to_vec();
    let encoded = STANDARD.encode(&der);
    let mut pem = String::new();
    pem.push_str("-----BEGIN RSA PRIVATE KEY-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END RSA PRIVATE KEY-----\n");
    pem
}
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEADER: &str = "## PR Reviewer Guide 🔍";
const COMMIT_URL: &str = "https://github.com/o/r/commit/abc123";

fn cfg_for(base_url: &str) -> PrAgentConfig {
    let mut cfg = PrAgentConfig::load(&Env::default());
    cfg.github_base_url = base_url.to_string();
    cfg.github_app_id = "4319749".to_string();
    cfg.rate_limit_retries = 1;
    cfg.rate_limit_delay_sec = 0;
    cfg
}

fn auth_response(req: &StubRequest) -> Option<StubResponse> {
    if req.method == "GET" && req.path == "/repos/o/r/installation" {
        return Some(StubResponse::json(200, json!({ "id": 42 })));
    }
    if req.method == "POST" && req.path == "/app/installations/42/access_tokens" {
        return Some(StubResponse::json(
            200,
            json!({ "token": "tok", "expires_at": "2099-01-01T00:00:00Z" }),
        ));
    }
    None
}

fn pr_json() -> Value {
    json!({
        "number": 7,
        "title": "Test PR",
        "body": "body",
        "state": "open",
        "head": { "ref": "feature", "sha": HEAD, "repo": { "name": "r", "owner": { "login": "o" } } },
        "base": { "ref": "main", "sha": "base", "repo": { "name": "r", "owner": { "login": "o" } } },
        "html_url": "https://github.com/o/r/pull/7",
        "additions": 1,
        "deletions": 1,
        "changed_files": 1
    })
}

fn content_response(path: &str) -> StubResponse {
    let content = if path.contains("new") { "new" } else { "old" };
    let encoded = base64::engine::general_purpose::STANDARD.encode(content);
    StubResponse::json(200, json!({ "content": encoded, "encoding": "base64" }))
}

fn changed_file(n: usize) -> Value {
    json!({
        "filename": format!("src/file-{n}.ts"),
        "status": "modified",
        "patch": "@@ -1 +1 @@\n-old\n+new",
        "additions": 1,
        "deletions": 1
    })
}

#[laravel::test]
async fn get_diff_files_walks_past_100_files_instead_of_truncating(_app: laravel::Application) {
    let pages: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let pages_in = pages.clone();
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path.starts_with("/repos/o/r/pulls/7/files") {
            let page: usize = query_param(&req.path, "page").unwrap().parse().unwrap();
            pages_in.lock().unwrap().push(page);
            let items: Vec<Value> = if page == 1 {
                (1..=100).map(changed_file).collect()
            } else {
                (101..=102).map(changed_file).collect()
            };
            return StubResponse::json(200, Value::Array(items));
        }
        if req.path.starts_with("/repos/o/r/contents/") {
            return content_response(&req.path);
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    let files = provider.get_diff_files().await.unwrap();
    assert_eq!(files.len(), 102);
    assert_eq!(files.last().unwrap().filename, "src/file-102.ts");
    assert_eq!(*pages.lock().unwrap(), vec![1, 2]);
}

#[laravel::test]
async fn get_diff_files_stops_after_a_short_page(_app: laravel::Application) {
    let pages: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let pages_in = pages.clone();
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path.starts_with("/repos/o/r/pulls/7/files") {
            let page: usize = query_param(&req.path, "page").unwrap().parse().unwrap();
            pages_in.lock().unwrap().push(page);
            return StubResponse::json(200, Value::Array((1..=3).map(changed_file).collect()));
        }
        if req.path.starts_with("/repos/o/r/contents/") {
            return content_response(&req.path);
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    let files = provider.get_diff_files().await.unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(*pages.lock().unwrap(), vec![1]);
}

#[laravel::test]
async fn get_diff_files_ends_walk_on_full_page_then_empty_page(_app: laravel::Application) {
    let pages: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let pages_in = pages.clone();
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path.starts_with("/repos/o/r/pulls/7/files") {
            let page: usize = query_param(&req.path, "page").unwrap().parse().unwrap();
            pages_in.lock().unwrap().push(page);
            let items: Vec<Value> = if page == 1 {
                (1..=100).map(changed_file).collect()
            } else {
                Vec::new()
            };
            return StubResponse::json(200, Value::Array(items));
        }
        if req.path.starts_with("/repos/o/r/contents/") {
            return content_response(&req.path);
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    let files = provider.get_diff_files().await.unwrap();
    assert_eq!(files.len(), 100);
    assert_eq!(*pages.lock().unwrap(), vec![1, 2]);
}

#[laravel::test]
async fn list_issue_comments_reads_every_page(_app: laravel::Application) {
    let pages: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let pages_in = pages.clone();
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path.starts_with("/repos/o/r/issues/7/comments") {
            let page: usize = query_param(&req.path, "page").unwrap().parse().unwrap();
            pages_in.lock().unwrap().push(page);
            let comment = |id: usize| {
                json!({
                    "id": id,
                    "body": format!("comment {id}"),
                    "performed_via_github_app": { "id": 4319749 },
                    "html_url": format!("https://gh/{id}"),
                    "created_at": ""
                })
            };
            let items: Vec<Value> = if page == 1 {
                (1..=100).map(comment).collect()
            } else {
                vec![comment(101)]
            };
            return StubResponse::json(200, Value::Array(items));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    let comments = provider.list_issue_comments().await.unwrap();
    assert_eq!(comments.len(), 101);
    assert_eq!(comments.last().unwrap().id, 101);
    assert_eq!(comments.last().unwrap().app_id, Some(4319749));
    assert_eq!(*pages.lock().unwrap(), vec![1, 2]);
}

#[laravel::test]
async fn get_labels_reads_every_page(_app: laravel::Application) {
    let pages: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let pages_in = pages.clone();
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path.starts_with("/repos/o/r/issues/7/labels") {
            let page: usize = query_param(&req.path, "page").unwrap().parse().unwrap();
            pages_in.lock().unwrap().push(page);
            let items: Vec<Value> = if page == 1 {
                (0..100).map(|i| json!({ "name": format!("label-{i}") })).collect()
            } else {
                vec![json!({ "name": "pr-agent: skip" })]
            };
            return StubResponse::json(200, Value::Array(items));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    let labels = provider.get_labels().await.unwrap();
    assert_eq!(labels.len(), 101);
    assert!(labels.iter().any(|l| l == "pr-agent: skip"));
    assert_eq!(*pages.lock().unwrap(), vec![1, 2]);
}

#[laravel::test]
async fn renamed_file_loads_old_path_at_merge_base(_app: laravel::Application) {
    for patch in [None, Some("@@ -1 +1 @@\n-old\n+new")] {
        let stub = HttpStub::start(move |req| {
            if let Some(resp) = auth_response(req) {
                return resp;
            }
            if req.path.starts_with("/repos/o/r/pulls/7/files") {
                let mut f = json!({
                    "filename": "src/new.ts",
                    "previous_filename": "src/old.ts",
                    "status": "renamed",
                    "additions": 1,
                    "deletions": 1
                });
                if let Some(p) = patch {
                    f["patch"] = json!(p);
                }
                return StubResponse::json(200, json!([f]));
            }
            if req.path.starts_with("/repos/o/r/contents/") {
                return content_response(&req.path);
            }
            if req.path == "/repos/o/r/pulls/7" {
                return StubResponse::json(200, pr_json());
            }
            StubResponse::json(404, json!({ "message": "not found" }))
        });
        let cfg = cfg_for(&stub.base_url);
        let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
        let files = provider.get_diff_files().await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].base_file, "old");
        assert_eq!(files[0].head_file, "new");
        assert_eq!(files[0].patch, patch.unwrap_or("@@ -1,1 +1,1 @@\n-old\n+new"));
    }
}

struct PersistentSetup {
    stub: HttpStub,
    edits: Arc<Mutex<Vec<(i64, String)>>>,
    deleted: Arc<Mutex<Vec<i64>>>,
    published: Arc<Mutex<Vec<String>>>,
}

fn persistent_stub(comments: Vec<Value>) -> PersistentSetup {
    let edits = Arc::new(Mutex::new(Vec::new()));
    let deleted = Arc::new(Mutex::new(Vec::new()));
    let published = Arc::new(Mutex::new(Vec::new()));
    let comments = Arc::new(Mutex::new(comments));
    let edits_in = edits.clone();
    let deleted_in = deleted.clone();
    let published_in = published.clone();
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path.starts_with("/repos/o/r/issues/7/comments") && req.method == "GET" {
            return StubResponse::json(200, Value::Array(comments.lock().unwrap().clone()));
        }
        if req.path == "/repos/o/r/pulls/7" {
            let mut pr = pr_json();
            pr["head"]["sha"] = json!(COMMIT_URL);
            return StubResponse::json(200, pr);
        }
        if let Some(id) = req
            .path
            .strip_prefix("/repos/o/r/issues/comments/")
            .filter(|_| req.method == "PATCH")
        {
            let id: i64 = id.parse().unwrap();
            let body: Value = serde_json::from_str(&req.body).unwrap();
            edits_in
                .lock()
                .unwrap()
                .push((id, body["body"].as_str().unwrap_or("").to_string()));
            return StubResponse::json(200, json!({}));
        }
        if let Some(id) = req
            .path
            .strip_prefix("/repos/o/r/issues/comments/")
            .filter(|_| req.method == "DELETE")
        {
            deleted_in.lock().unwrap().push(id.parse().unwrap());
            return StubResponse::json(204, "");
        }
        if req.path == "/repos/o/r/issues/7/comments" && req.method == "POST" {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            published_in
                .lock()
                .unwrap()
                .push(body["body"].as_str().unwrap_or("").to_string());
            return StubResponse::json(
                201,
                json!({
                    "id": 99,
                    "body": body["body"],
                    "html_url": "https://gh/comment/99",
                    "created_at": ""
                }),
            );
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    PersistentSetup {
        stub,
        edits,
        deleted,
        published,
    }
}

fn persistent_provider(setup: &PersistentSetup) -> (PrAgentConfig, String) {
    let cfg = cfg_for(&setup.stub.base_url);
    let base = setup.stub.base_url.clone();
    (cfg, base)
}

#[laravel::test]
async fn persistent_comment_adds_updated_header_when_missing(_app: laravel::Application) {
    let setup = persistent_stub(vec![json!({
        "id": 7,
        "body": format!("{HEADER}\n\nprevious review"),
        "performed_via_github_app": { "id": 4319749 },
        "html_url": "https://gh/comment/7",
        "created_at": ""
    })]);
    let (cfg, _) = persistent_provider(&setup);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider
        .publish_persistent_comment("a review body with no header at all", HEADER, "review", false)
        .await
        .unwrap();
    let edits = setup.edits.lock().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].0, 7);
    assert!(
        edits[0]
            .1
            .contains(&format!("#### (Review updated until commit {COMMIT_URL})"))
    );
    assert!(edits[0].1.starts_with(HEADER));
    assert!(edits[0].1.contains("a review body with no header at all"));
}

#[laravel::test]
async fn persistent_comment_replaces_header_in_place(_app: laravel::Application) {
    let setup = persistent_stub(vec![json!({
        "id": 7,
        "body": format!("{HEADER}\n\nprevious review"),
        "performed_via_github_app": { "id": 4319749 },
        "html_url": "https://gh/comment/7",
        "created_at": ""
    })]);
    let (cfg, _) = persistent_provider(&setup);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider
        .publish_persistent_comment(&format!("{HEADER}\n\nfresh review body"), HEADER, "review", false)
        .await
        .unwrap();
    let edits = setup.edits.lock().unwrap();
    assert_eq!(edits.len(), 1);
    assert!(edits[0].1.starts_with(HEADER));
    assert!(edits[0].1.contains("fresh review body"));
    assert!(!edits[0].1.contains("previous review"));
}

#[laravel::test]
async fn persistent_comment_matches_dependency_facts_before_header(_app: laravel::Application) {
    let body = format!("### Dependency changes\n\n| Package | From | To | Change |\n\n{HEADER}\n\nprevious review");
    let setup = persistent_stub(vec![json!({
        "id": 42,
        "body": body,
        "performed_via_github_app": { "id": 4319749 },
        "html_url": "https://gh/comment/42",
        "created_at": ""
    })]);
    let (cfg, _) = persistent_provider(&setup);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    let content = format!("### Dependency changes\n\n| Package | From | To | Change |\n\n{HEADER}\n\nfresh review");
    provider
        .publish_persistent_comment(&content, HEADER, "review", false)
        .await
        .unwrap();
    let edits = setup.edits.lock().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].0, 42);
    assert!(edits[0].1.contains("fresh review"));
    assert!(setup.published.lock().unwrap().is_empty());
}

#[laravel::test]
async fn persistent_comment_stamps_commit_on_first_publish(_app: laravel::Application) {
    let setup = persistent_stub(vec![]);
    let (cfg, _) = persistent_provider(&setup);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider
        .publish_persistent_comment(&format!("{HEADER}\n\nfresh review body"), HEADER, "review", false)
        .await
        .unwrap();
    let published = setup.published.lock().unwrap();
    assert_eq!(published.len(), 1);
    assert!(published[0].starts_with(HEADER));
    assert!(published[0].contains(&format!("#### (Review updated until commit {COMMIT_URL})")));
}

#[laravel::test]
async fn persistent_comment_cleans_duplicates_and_updates_latest(_app: laravel::Application) {
    let setup = persistent_stub(vec![
        json!({
            "id": 10,
            "body": format!("### Dependency changes\n\n{HEADER}\n\nstale review 1"),
            "performed_via_github_app": { "id": 4319749 },
            "html_url": "https://gh/comment/10",
            "created_at": ""
        }),
        json!({
            "id": 11,
            "body": format!("### Dependency changes\n\n{HEADER}\n\nstale review 2"),
            "performed_via_github_app": { "id": 4319749 },
            "html_url": "https://gh/comment/11",
            "created_at": ""
        }),
    ]);
    let (cfg, _) = persistent_provider(&setup);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider
        .publish_persistent_comment(&format!("{HEADER}\n\nfresh unified review"), HEADER, "review", false)
        .await
        .unwrap();
    assert!(setup.deleted.lock().unwrap().contains(&10));
    let edits = setup.edits.lock().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].0, 11);
    assert!(edits[0].1.contains("fresh unified review"));
    assert!(setup.published.lock().unwrap().is_empty());
}

#[laravel::test]
async fn persistent_comment_ignores_human_and_other_app_copies(_app: laravel::Application) {
    let comment = |id: i64, app: Option<i64>| {
        let mut v = json!({
            "id": id,
            "body": format!("{HEADER}\nCopied review"),
            "html_url": format!("https://gh/{id}"),
            "created_at": ""
        });
        if let Some(app) = app {
            v["performed_via_github_app"] = json!({ "id": app });
        }
        v
    };
    let setup = persistent_stub(vec![
        comment(1, Some(4319749)),
        comment(2, None),
        comment(3, Some(999)),
        comment(4, None),
    ]);
    let (cfg, _) = persistent_provider(&setup);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider
        .publish_persistent_comment("Fresh review", HEADER, "review", false)
        .await
        .unwrap();
    let ids: Vec<i64> = setup.edits.lock().unwrap().iter().map(|e| e.0).collect();
    assert_eq!(ids, vec![1]);
    assert!(setup.deleted.lock().unwrap().is_empty());
}

#[laravel::test]
async fn persistent_comment_publishes_new_when_only_human_copies_exist(_app: laravel::Application) {
    let setup = persistent_stub(vec![json!({
        "id": 1,
        "body": HEADER,
        "html_url": "https://gh/1",
        "created_at": ""
    })]);
    let (cfg, _) = persistent_provider(&setup);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider
        .publish_persistent_comment("Fresh review", HEADER, "review", false)
        .await
        .unwrap();
    assert!(setup.edits.lock().unwrap().is_empty());
    assert!(setup.deleted.lock().unwrap().is_empty());
    assert_eq!(setup.published.lock().unwrap().len(), 1);
}

#[laravel::test]
async fn installation_token_is_cached_while_more_than_60s_remain(_app: laravel::Application) {
    let stub = HttpStub::start(|req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path.starts_with("/repos/o/r/issues/7/labels") {
            return StubResponse::json(200, json!([]));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider.get_labels().await.unwrap();
    provider.get_labels().await.unwrap();
    let mints = stub
        .requests()
        .iter()
        .filter(|r| r.path == "/app/installations/42/access_tokens")
        .count();
    assert_eq!(mints, 1);
}

#[laravel::test]
async fn installation_token_refreshes_when_less_than_60s_remain(_app: laravel::Application) {
    let minted = Arc::new(Mutex::new(0usize));
    let minted_in = minted.clone();
    let stub = HttpStub::start(move |req| {
        if req.method == "GET" && req.path == "/repos/o/r/installation" {
            return StubResponse::json(200, json!({ "id": 42 }));
        }
        if req.method == "POST" && req.path == "/app/installations/42/access_tokens" {
            let mut count = minted_in.lock().unwrap();
            *count += 1;
            let expires = if *count == 1 {
                (chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339()
            } else {
                "2099-01-01T00:00:00Z".to_string()
            };
            return StubResponse::json(200, json!({ "token": format!("tok_{count}"), "expires_at": expires }));
        }
        if req.path.starts_with("/repos/o/r/issues/7/labels") {
            return StubResponse::json(200, json!([]));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    provider.get_labels().await.unwrap();
    provider.get_labels().await.unwrap();
    assert_eq!(*minted.lock().unwrap(), 2);
}

#[laravel::test]
async fn check_ci_readiness_pending_while_any_check_run_is_running(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        if req.path.starts_with(&format!("/repos/o/r/commits/{HEAD}/check-runs")) {
            return StubResponse::json(
                200,
                json!({
                    "total_count": 2,
                    "check_runs": [
                        { "name": "lint", "status": "completed", "conclusion": "failure" },
                        { "name": "test", "status": "in_progress", "conclusion": null }
                    ]
                }),
            );
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert!(matches!(
        provider.check_ci_readiness().await.unwrap(),
        CiReadiness::Pending(msg) if msg.contains("test")
    ));
}

#[laravel::test]
async fn check_ci_readiness_ready_when_checks_completed_with_failure(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        if req.path.starts_with(&format!("/repos/o/r/commits/{HEAD}/check-runs")) {
            return StubResponse::json(
                200,
                json!({
                    "total_count": 1,
                    "check_runs": [
                        { "name": "test", "status": "completed", "conclusion": "failure" }
                    ]
                }),
            );
        }
        if req.path == format!("/repos/o/r/commits/{HEAD}/status") {
            return StubResponse::json(200, json!({ "state": "pending", "total_count": 0 }));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert!(matches!(
        provider.check_ci_readiness().await.unwrap(),
        CiReadiness::Ready { .. }
    ));
}

#[laravel::test]
async fn check_ci_readiness_ready_when_checks_completed_with_success(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        if req.path.starts_with(&format!("/repos/o/r/commits/{HEAD}/check-runs")) {
            return StubResponse::json(
                200,
                json!({
                    "total_count": 1,
                    "check_runs": [
                        { "name": "test", "status": "completed", "conclusion": "success" }
                    ]
                }),
            );
        }
        if req.path == format!("/repos/o/r/commits/{HEAD}/status") {
            return StubResponse::json(200, json!({ "state": "success", "total_count": 1 }));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert!(matches!(
        provider.check_ci_readiness().await.unwrap(),
        CiReadiness::Ready { .. }
    ));
}

#[laravel::test]
async fn check_ci_readiness_pending_when_commit_status_is_pending(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        if req.path.starts_with(&format!("/repos/o/r/commits/{HEAD}/check-runs")) {
            return StubResponse::json(200, json!({ "total_count": 0, "check_runs": [] }));
        }
        if req.path == format!("/repos/o/r/commits/{HEAD}/status") {
            return StubResponse::json(200, json!({ "state": "pending", "total_count": 1 }));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert!(matches!(
        provider.check_ci_readiness().await.unwrap(),
        CiReadiness::Pending(msg) if msg.contains("commit status")
    ));
}

#[laravel::test]
async fn check_ci_readiness_ready_when_no_checks_and_no_workflows(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        if req.path.starts_with(&format!("/repos/o/r/commits/{HEAD}/check-runs")) {
            return StubResponse::json(200, json!({ "total_count": 0, "check_runs": [] }));
        }
        if req.path == format!("/repos/o/r/commits/{HEAD}/status") {
            return StubResponse::json(200, json!({ "state": "pending", "total_count": 0 }));
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert!(matches!(
        provider.check_ci_readiness().await.unwrap(),
        CiReadiness::Ready { summary } if summary.contains("no CI")
    ));
}

#[laravel::test]
async fn check_ci_readiness_awaiting_start_when_pr_workflow_exists(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        if req.path.starts_with(&format!("/repos/o/r/commits/{HEAD}/check-runs")) {
            return StubResponse::json(200, json!({ "total_count": 0, "check_runs": [] }));
        }
        if req.path == format!("/repos/o/r/commits/{HEAD}/status") {
            return StubResponse::json(200, json!({ "state": "pending", "total_count": 0 }));
        }
        if req.path.starts_with("/repos/o/r/contents/.github/workflows/ci.yml") {
            let yaml = base64::engine::general_purpose::STANDARD.encode("name: CI\non: [pull_request]\njobs: {}\n");
            return StubResponse::json(200, json!({ "content": yaml, "encoding": "base64" }));
        }
        if req.path.starts_with("/repos/o/r/contents/.github/workflows") {
            return StubResponse::json(
                200,
                json!([{ "name": "ci.yml", "path": ".github/workflows/ci.yml", "type": "file" }]),
            );
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert!(matches!(
        provider.check_ci_readiness().await.unwrap(),
        CiReadiness::AwaitingStart { head_sha } if head_sha == HEAD
    ));
}

#[laravel::test]
async fn check_ci_readiness_ready_when_only_self_or_non_pr_workflows_exist(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            return StubResponse::json(200, pr_json());
        }
        if req.path.starts_with(&format!("/repos/o/r/commits/{HEAD}/check-runs")) {
            return StubResponse::json(200, json!({ "total_count": 0, "check_runs": [] }));
        }
        if req.path == format!("/repos/o/r/commits/{HEAD}/status") {
            return StubResponse::json(200, json!({ "state": "pending", "total_count": 0 }));
        }
        if req
            .path
            .starts_with("/repos/o/r/contents/.github/workflows/release.yml")
        {
            let yaml = base64::engine::general_purpose::STANDARD.encode("name: Release\non: [release]\njobs: {}\n");
            return StubResponse::json(200, json!({ "content": yaml, "encoding": "base64" }));
        }
        if req.path.starts_with("/repos/o/r/contents/.github/workflows") {
            return StubResponse::json(
                200,
                json!([
                    { "name": "dependabot-auto-merge.yml", "path": ".github/workflows/dependabot-auto-merge.yml", "type": "file" },
                    { "name": "release.yml", "path": ".github/workflows/release.yml", "type": "file" }
                ]),
            );
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert!(matches!(
        provider.check_ci_readiness().await.unwrap(),
        CiReadiness::Ready { summary } if summary.contains("no CI")
    ));
}

#[laravel::test]
async fn check_ci_readiness_closed_when_pr_is_merged(_app: laravel::Application) {
    let stub = HttpStub::start(move |req| {
        if let Some(resp) = auth_response(req) {
            return resp;
        }
        if req.path == "/repos/o/r/pulls/7" {
            let mut pr = pr_json();
            pr["merged"] = json!(true);
            return StubResponse::json(200, pr);
        }
        StubResponse::json(404, json!({ "message": "not found" }))
    });
    let cfg = cfg_for(&stub.base_url);
    let provider = GitHubProvider::new(&cfg, "o", "r", 7, fixture());
    assert_eq!(provider.check_ci_readiness().await.unwrap(), CiReadiness::Closed);
}
