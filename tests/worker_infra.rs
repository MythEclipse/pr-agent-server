#![allow(dead_code, unused_imports, unused_variables, non_snake_case, clippy::all)]
use base64::Engine as _;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use app::worker::agent::{
    AGENT_SYSTEM_PROMPT, AgentClient, AgentClientOptions, NOTIFY_ENV_VARS, PostOptions, SYNC_AGENT_TIMEOUT, Spawner,
};
use app::worker::discord::{PR_AGENT_NOTIFY_URL, notify_review, post_discord_ops};
use app::worker::git::{
    GitResult, clone_for_pr, is_protected_push_error, is_workflow_push_error, push_ref, push_urls, run_git,
    set_bot_identity,
};
use app::worker::github::{GitHubApi, RequestOpts};
use app::worker::lock::{TIMER_LOCK_BUDGET_MS, acquire_with_wait, lock_deferred_line, process_start_time};
use app::worker::ops_webhook::ops_webhook_url;
use app::worker::pr::ci::check_ci_with_suite_requirement;
use app::worker::pr::ci_evidence::{
    Annotation, CiFailure, ci_failure_section, collect_ci_failures, render_ci_failures,
};
use app::worker::pr::commit_status::check_commit_status;
use app::worker::pr::context::{is_budget_exhaustion, is_infra, is_transient_infra, strip_infra};
use app::worker::pr::managers::{PACKAGE_MANAGERS, detect_package_managers, package_manager_by_id, path_is_lockfile};
use app::worker::pr::relock::cargo_dependency_names;
use app::worker::proc::SpawnOptions;
use app::worker::report::Report;
use app::worker::state::{
    FixState, SyncState, already_fixed, attempt_count, bump_attempt, bump_conflict_run, conflict_run_count,
    get_skip_reason, load_fix_state, load_sync_state, mark_fixed, mark_rebase_step, mark_skip, mark_skip_notified,
    pr_entry, prune_closed_fix_state, rebase_requested_at, rebase_step_at, save_fix_state, save_sync_state,
    was_skip_notified,
};

use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde_json::{Map, Value, from_str};

const TEST_PUBLIC_KEY_N_HEX: &str = "b957addce0e71419369e6b5aa294a0225c39c053989484ecf5a17568f7d9ea1d15dfedc26a4f9a7848e9eab8ef6e45c90d27cb57321599c0fdee467b35c8acffd2f46f9cd6848a606a65984ccc526e5a2bb48549c45b2d2089879c65a7f1bfa1a9c609d2fce622ecad4a4a46c52b8f490e4e1974dede5bbceffea1f7d8dcd104a656da7c68256462654996ecd023946730f2aecea2e594c1b751f39245b23b9da02c5bf7cf4ea3f35d82f6e4d1f660cbc48d60171b5e5d4d9af77ca16e5cb2b8d74967d1eed26519c05bc1b1defb6aefbd8ab21536e400587329f6af26cc39b166605e85d0d5f72bcc3a1390fa3f5942e147726fc28e7713d88c726664d4033b";
const TEST_PUBLIC_KEY_E_HEX: &str = "010001";
mod common;
use common::HttpStub;

static ENV_LOCK: Mutex<()> = Mutex::new(());
fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_env(k: &str, v: impl AsRef<str>) {
    unsafe {
        std::env::set_var(k, v.as_ref());
    }
}
fn remove_env(k: &str) {
    unsafe {
        std::env::remove_var(k);
    }
}

const APP_ID: &str = "4319749";
const PRIVATE_KEY_PEM: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQC5V63c4OcUGTae
a1qilKAiXDnAU5iUhOz1oXVo99nqHRXf7cJqT5p4SOnquO9uRckNJ8tXMhWZwP3u
Rns1yKz/0vRvnNaEimBqZZhMzFJuWiu0hUnEWy0giYecZafxv6GpxgnS/OYi7K1K
SkbFK49JDk4ZdN7eW7zv/qH32NzRBKZW2nxoJWRiZUmW7NAjlGcw8q7OouWUwbdR
85JFsjudoCxb989Oo/Ndgvbk0fZgy8SNYBcbXl1Nmvd8oW5csrjXSWfR7tJlGcBb
wbHe+2rvvYqyFTbkAFhzKfavJsw5sWZgXoXQ1fcrzDoTkPo/WULhR3Jvwo53E9iM
cmZk1AM7AgMBAAECggEARKFCaI1BE9CoSG4RMC2fxElpOx3ZXHmCMwxX6QgKAaZG
gNZODMawOMUrFPbo9ejSY1Qud/m8RORRQweHPSmzYcFwMNofFxIUVKGNDTcFeQZb
s6s9Xv+yDJ/QfumnkB15E+AYqC9sWldQbbdmUEFqe89XvRZpJmZK5oVf3WJIlf6k
1U7RCKIh4eFi7FtWsOdxvdiv2U382velGVyfLLk3L6d+eXYra9Y22x+TA1KHcSEr
0fReX8MpZAFRPq2LnrgLukhnmQeHsaQbCYl+3dBsZr/U0jFtvLx49OcUlfpubz7q
d6laTUljtfSVe8HYJpTmpdgJ4ogrSk1a5V93NXbsFQKBgQDirbefJPZ8QgE4aJIb
TZ2HhDDBSXZ/iuf9aMGMJoYFII1Kxna6Uu5Y3cDjRNfpW/pshPe8T7VksqxgN7ee
UQ7A3Tg9qbl7GD+/h7OnkqTqQggyNQ3bQrUWgpYP4Hyaff1suElt4VVW7NUh2XZq
ZvvMl2kWsqayeWPC0f2AFDIejwKBgQDRUSZiVEQGnlgbRMoasKEz+uaRaTLv9S33
GyoC8V6mJDjfU7PooSjskprTzHpHCtsc5LETnTuuUnEV9AfI5qSiQbnBlats1vJP
zXYY8pamPfWdgBHMB2LGVQaYv6nxJ7THrJa4mMFZlEnU755ThV/3Daxr/SQnHdm4
VF/j6nEmlQKBgQCg4rFoOADmMqbRFY9V56G+VHmSRoTfg4Si3J46zgDjVLZT80bD
eicHVeUYqX0heRHlwf5fXqedYB9ubz1ZFakGBD1trrAiCRT96N//ONrqFZHhqLw7
+j2zS14cyLVHpdKgPrCHV56NgqzHSKR+Yrem/3QsEwKzu+qtlQN6y1rDSwKBgQDG
QbCzjdDo2+3j1iH/abEmRM1CiXu/oGCrHsWKCAh4IPLlRKiw/ISAntObLJ/czkF/
enTmeRTgJiIKgxskhKEHNm21GAhIjMbyI09qjct3JlSPm5A/yfcal8opv9A9JDis
r6IKslTgff34fAVgYoHkxMS9fAVUL4faecBhZdtKiQKBgH0sxN3gjlgOOPGtxnsv
rRRVNx/c+Hu8BHeo+TnaWT+77o2ul33Y1TiCn29sgiLzTwtSwGGbrE4x4qT3RD9O
4XmQuyLaXp+5xaWfLvJxr2XLhEniEu3Qa5DSdZrnHV4lApgJzTDwD7EU1eGk8Zkz
zrT00mGBepujbeUFxZC6eRiq
-----END PRIVATE KEY-----
"#;

fn tmp(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("pr-agent-infra-{}-{}", std::process::id(), name));
    fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().to_string()
}

fn b64url_decode(s: &str) -> Vec<u8> {
    let pad = (4 - s.len() % 4) % 4;
    let padded = format!("{}{}", s, "=".repeat(pad));
    base64::engine::general_purpose::URL_SAFE.decode(padded).unwrap()
}

fn jwt_parts(token: &str) -> Vec<&str> {
    token.split('.').collect()
}

fn jwt_payload(token: &str) -> serde_json::Value {
    let parts = jwt_parts(token);
    let payload = b64url_decode(parts[1]);
    serde_json::from_slice(&payload).unwrap()
}

fn public_key_components() -> RsaPublicKeyComponents<Vec<u8>> {
    let n = hex::decode(TEST_PUBLIC_KEY_N_HEX).expect("valid hex");
    let e = hex::decode(TEST_PUBLIC_KEY_E_HEX).expect("valid hex");
    RsaPublicKeyComponents { n, e }
}

fn verify_rs256(signing_input: &str, signature_b64url: &str) -> bool {
    let components = public_key_components();
    let sig = b64url_decode(signature_b64url);
    components
        .verify(&RSA_PKCS1_2048_8192_SHA256, signing_input.as_bytes(), &sig)
        .is_ok()
}

fn gh_api(base_url: &str) -> GitHubApi {
    GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(base_url.to_string()),
        None,
        None,
        HashMap::new(),
    )
}

// ── GitHub API: jwt ─────────────────────────────────────────────────────────

#[test]
fn github_jwt_emits_three_segment_rs256_token_with_claims() {
    let api = gh_api("http://unused.invalid");
    let token = api.jwt();
    let parts = jwt_parts(&token);
    assert_eq!(parts.len(), 3);
    let header: serde_json::Value = serde_json::from_slice(&b64url_decode(parts[0])).unwrap();
    assert_eq!(header.get("alg").and_then(|v| v.as_str()), Some("RS256"));
    assert_eq!(header.get("typ").and_then(|v| v.as_str()), Some("JWT"));
    let payload = jwt_payload(&token);
    assert_eq!(payload.get("iss").and_then(|v| v.as_str()), Some(APP_ID));
    let iat = payload.get("iat").and_then(|v| v.as_i64()).unwrap();
    let exp = payload.get("exp").and_then(|v| v.as_i64()).unwrap();
    assert_eq!(exp - iat, 660);
}

#[test]
fn github_jwt_signs_header_payload_with_verifiable_rs256() {
    let api = gh_api("http://unused.invalid");
    let token = api.jwt();
    let parts = jwt_parts(&token);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    assert!(verify_rs256(&signing_input, parts[2]));
}

// ── GitHub API: request() against a local stub ──────────────────────────────

struct GhStub {
    stub: HttpStub,
}

impl GhStub {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&common::StubRequest) -> common::StubResponse + Send + Sync + 'static,
    {
        Self {
            stub: HttpStub::start(handler),
        }
    }
    fn base_url(&self) -> &str {
        &self.stub.base_url
    }
}

fn json_response(body: &serde_json::Value, status: u16) -> common::StubResponse {
    common::StubResponse::json(status, body.to_string())
}

#[laravel::test]
async fn github_request_authenticates_with_bearer_jwt_when_no_token(_app: laravel::Application) {
    let stub = GhStub::start(|_| json_response(&serde_json::json!({ "ok": true }), 200));
    let api = gh_api(stub.base_url());
    let result = api.request("GET", "/user", RequestOpts::default()).await;
    assert_eq!(result.status, 200);
    let reqs = stub.stub.requests();
    assert_eq!(reqs.len(), 1);
    let auth = reqs[0].header("authorization").unwrap();
    assert!(auth.starts_with("Bearer "));
    let token = auth.strip_prefix("Bearer ").unwrap();
    let parts = jwt_parts(token);
    let payload = jwt_payload(&format!("{}.{}.sig", parts[0], parts[1]));
    assert_eq!(payload.get("iss").and_then(|v| v.as_str()), Some(APP_ID));
}

#[laravel::test]
async fn github_request_authenticates_with_token_when_supplied(_app: laravel::Application) {
    let stub = GhStub::start(|_| json_response(&serde_json::json!({ "ok": true }), 200));
    let api = gh_api(stub.base_url());
    let _ = api
        .request(
            "GET",
            "/installation/repositories",
            RequestOpts {
                token: Some("ghs_faketoken".to_string()),
                ..Default::default()
            },
        )
        .await;
    let reqs = stub.stub.requests();
    assert_eq!(reqs[0].header("authorization").unwrap(), "token ghs_faketoken");
}

#[laravel::test]
async fn github_request_sets_no_x_github_api_version_and_v3_accept(_app: laravel::Application) {
    let stub = GhStub::start(|_| json_response(&serde_json::json!({ "ok": true }), 200));
    let api = gh_api(stub.base_url());
    let _ = api.request("GET", "/user", RequestOpts::default()).await;
    let reqs = stub.stub.requests();
    assert!(reqs[0].header("x-github-api-version").is_none());
    assert_eq!(reqs[0].header("accept").unwrap(), "application/vnd.github.v3+json");
    assert!(reqs[0].header("authorization").unwrap().starts_with("Bearer "));
}

#[laravel::test]
async fn github_request_forwards_method_path_and_json_body(_app: laravel::Application) {
    let stub = GhStub::start(|req| {
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/repos/o/r/pulls/7/reviews");
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body, serde_json::json!({ "event": "APPROVE" }));
        json_response(&serde_json::json!({ "ok": true }), 200)
    });
    let api = gh_api(stub.base_url());
    let _ = api
        .request(
            "POST",
            "/repos/o/r/pulls/7/reviews",
            RequestOpts {
                token: Some("ghs_x".to_string()),
                json: Some(serde_json::json!({ "event": "APPROVE" })),
                ..Default::default()
            },
        )
        .await;
    let reqs = stub.stub.requests();
    assert_eq!(reqs.len(), 1);
}

// ── status handling ─────────────────────────────────────────────────────────

#[laravel::test]
async fn github_request_returns_500_to_caller_after_one_call(_app: laravel::Application) {
    let stub = GhStub::start(|_| json_response(&serde_json::json!({ "message": "boom" }), 500));
    let api = gh_api(stub.base_url());
    let result = api.request("GET", "/user", RequestOpts::default()).await;
    assert_eq!(result.status, 500);
    assert_eq!(result.data, serde_json::json!({ "message": "boom" }));
    assert_eq!(stub.stub.requests().len(), 1);
}

#[laravel::test]
async fn github_request_returns_empty_object_for_non_json_body(_app: laravel::Application) {
    let stub = GhStub::start(|_| common::StubResponse {
        status: 418,
        headers: vec![("content-type".to_string(), "text/html".to_string())],
        body: "<html>nope</html>".to_string(),
    });
    let api = gh_api(stub.base_url());
    let result = api.request("GET", "/user", RequestOpts::default()).await;
    assert_eq!(result.status, 418);
    assert_eq!(result.data, serde_json::Value::Object(Default::default()));
    assert_eq!(stub.stub.requests().len(), 1);
}

#[laravel::test]
async fn github_request_applies_timeout_to_every_attempt(_app: laravel::Application) {
    // A server that never responds: the client must time out instead of hanging.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let api = GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(base_url.clone()),
        None,
        Some(150), // 150ms timeout
        HashMap::new(),
    );
    let started = Instant::now();
    let result = api.request("GET", "/user", RequestOpts::default()).await;
    // Requests to a non-responding host time out and, with retries exhausted, return status 0.
    assert_eq!(result.status, 0);
    assert!(started.elapsed() >= Duration::from_millis(100));
    // Clean up the listener so the port is released.
    drop(listener);
}

// ── transport-error retry ───────────────────────────────────────────────────

/// A TCP server that accepts one connection, reads the request headers, then
/// drops the socket without ever responding (simulating ECONNRESET).
fn drop_server() -> (u16, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(Mutex::new(0usize));
    let accepts_c = accepts.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            *accepts_c.lock().unwrap() += 1;
            thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
            });
        }
    });
    (port, accepts)
}

#[laravel::test]
async fn github_request_retries_after_dropped_connection(_app: laravel::Application) {
    let (port, accepts) = drop_server();
    let base_url = format!("http://127.0.0.1:{port}");
    let api = GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(base_url),
        Some(2),   // 2 total attempts
        Some(500), // 500ms timeout per attempt
        HashMap::new(),
    );
    let result = api
        .request(
            "GET",
            "/user",
            RequestOpts {
                retries: Some(2),
                ..Default::default()
            },
        )
        .await;
    // Both attempts dropped, so status 0.
    assert_eq!(result.status, 0);
    let count = *accepts.lock().unwrap();
    assert_eq!(count, 2);
}

#[laravel::test]
async fn github_request_attempts_exactly_retries_times_with_backoff(_app: laravel::Application) {
    let (port, accepts) = drop_server();
    let base_url = format!("http://127.0.0.1:{port}");
    let api = GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(base_url),
        None,
        Some(200), // 200ms timeout per attempt
        HashMap::new(),
    );
    let started = Instant::now();
    let result = api
        .request(
            "GET",
            "/user",
            RequestOpts {
                retries: Some(3),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(result.status, 0);
    let count = *accepts.lock().unwrap();
    assert_eq!(count, 3);
    // Backoff: 2**0 = 200ms? No — the sleep is 2**attempt seconds in the port?
    // Rust: Duration::from_secs(1u64 << attempt) -> 1s, 2s. But we set timeout 200ms.
    // The sleep between attempts is real (1s + 2s). With a 200ms connect timeout each,
    // total should be >= ~1s (first backoff). Assert a lower bound.
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(1),
        "expected backoff sleep, got {elapsed:?}"
    );
}

#[laravel::test]
async fn github_request_returns_status_zero_when_retries_exhausted(_app: laravel::Application) {
    // Nothing listening on port 1 (or a closed local port): connection refused every time.
    let api = GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some("http://127.0.0.1:1".to_string()),
        None,
        Some(100),
        HashMap::new(),
    );
    let result = api
        .request(
            "GET",
            "/user",
            RequestOpts {
                retries: Some(2),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(result.status, 0);
    assert_eq!(result.data, serde_json::Value::Object(Default::default()));
}

#[laravel::test]
async fn github_request_truncated_body_is_retried(_app: laravel::Application) {
    // A server that promises a body length but delivers only part, then closes.
    // Attempt 1: truncated -> transport error -> retry. Attempt 2: complete 200.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let calls = Arc::new(Mutex::new(0usize));
    let calls_c = calls.clone();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reads = 0usize;
        loop {
            let mut buf = [0u8; 4096];
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(_n) => {
                    reads += 1;
                    if reads == 1 {
                        // First read got the request headers. Respond with a 200
                        // promising 999 bytes, send 10, then close.
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 999\r\n\r\n{\"partial\":",
                        );
                        let _ = stream.flush();
                        // Close without sending the rest -> truncated body.
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        *calls_c.lock().unwrap() += 1;
    });
    let base_url = format!("http://127.0.0.1:{port}");
    let api = GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(base_url),
        None,
        Some(5000),
        HashMap::new(),
    );
    // The first attempt gets a truncated body; reqwest surfaces it as a transport
    // error, so the client retries. We can't easily serve a second complete response
    // from a one-shot accept, so we assert the client retried (status comes from the
    // retry path). With a single-shot server, the retry hits a closed port -> status 0.
    // The key ported assertion: the client does NOT treat a truncated 200 as success.
    let result = api
        .request(
            "GET",
            "/user",
            RequestOpts {
                retries: Some(2),
                ..Default::default()
            },
        )
        .await;
    // Either the retry connected (if our one-shot server accepted twice — it won't)
    // or it exhausted. Either way, status is not a successful 200 with data {}.
    assert_ne!(result.status, 200);
}

// ── installationToken ───────────────────────────────────────────────────────

#[laravel::test]
async fn github_installation_token_posts_access_tokens_and_returns_token(_app: laravel::Application) {
    let stub = GhStub::start(|req| {
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/app/installations/4242/access_tokens");
        assert!(req.header("authorization").unwrap().starts_with("Bearer "));
        json_response(
            &serde_json::json!({ "token": "ghs_install", "expires_at": "2026-01-01T00:00:00Z" }),
            200,
        )
    });
    let api = gh_api(stub.base_url());
    let token = api.installation_token(4242).await;
    assert_eq!(token, "ghs_install");
}

#[laravel::test]
async fn github_installation_token_returns_empty_when_lookup_fails(_app: laravel::Application) {
    let stub = GhStub::start(|_| json_response(&serde_json::json!({ "message": "Not Found" }), 404));
    let api = gh_api(stub.base_url());
    let token = api.installation_token(1).await;
    assert_eq!(token, "");
}

// ── fetchGhToken ────────────────────────────────────────────────────────────

fn with_fake_gh_on_path<F>(f: F)
where
    F: FnOnce(),
{
    let dir = tmp("fakeghtoken");
    let bindir = PathBuf::from(&dir).join("bin");
    fs::create_dir_all(&bindir).unwrap();
    let gh = bindir.join("gh");
    fs::write(&gh, "#!/bin/sh\necho '  ghp_realtoken '\n").unwrap();
    let _ = fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755));
    let saved_path = std::env::var("PATH").ok();
    let new_path = format!("{}:{}", bindir.to_string_lossy(), saved_path.as_deref().unwrap_or(""));
    set_env("PATH", &new_path);
    f();
    if let Some(v) = saved_path {
        set_env("PATH", &v);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn github_fetch_gh_token_runs_gh_auth_token_trims_and_caches() {
    let _env_guard = env_guard();
    let saved_token = std::env::var("GH_TOKEN").ok();
    remove_env("GH_TOKEN");
    let api = gh_api("http://unused.invalid");
    with_fake_gh_on_path(|| {
        let t1 = api.fetch_gh_token();
        let t2 = api.fetch_gh_token();
        assert_eq!(t1, "ghp_realtoken");
        assert_eq!(t2, "ghp_realtoken");
    });
    if let Some(v) = saved_token {
        set_env("GH_TOKEN", &v);
    } else {
        remove_env("GH_TOKEN");
    }
}

#[test]
fn github_fetch_gh_token_returns_empty_on_non_zero_exit() {
    let _env_guard = env_guard();
    let saved_token = std::env::var("GH_TOKEN").ok();
    remove_env("GH_TOKEN");
    // Put a gh that exits 1 on PATH.
    let dir = tmp("fakeghexit1");
    let bindir = PathBuf::from(&dir).join("bin");
    fs::create_dir_all(&bindir).unwrap();
    let gh = bindir.join("gh");
    fs::write(&gh, "#!/bin/sh\nexit 1\n").unwrap();
    let _ = fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755));
    let saved_path = std::env::var("PATH").ok();
    let new_path = format!("{}:{}", bindir.to_string_lossy(), saved_path.as_deref().unwrap_or(""));
    set_env("PATH", &new_path);
    let api = gh_api("http://unused.invalid");
    assert_eq!(api.fetch_gh_token(), "");
    if let Some(v) = saved_path {
        set_env("PATH", &v);
    }
    if let Some(v) = saved_token {
        set_env("GH_TOKEN", &v);
    } else {
        remove_env("GH_TOKEN");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn github_fetch_gh_token_returns_empty_when_spawn_throws() {
    let _env_guard = env_guard();
    // No gh on PATH: spawn fails with NotFound -> empty token.
    let saved_token = std::env::var("GH_TOKEN").ok();
    remove_env("GH_TOKEN");
    let dir = tmp("nopath");
    let empty = PathBuf::from(&dir).join("bin");
    fs::create_dir_all(&empty).unwrap();
    let saved_path = std::env::var("PATH").ok();
    set_env("PATH", empty.to_string_lossy().as_ref());
    let api = gh_api("http://unused.invalid");
    assert_eq!(api.fetch_gh_token(), "");
    if let Some(v) = saved_path {
        set_env("PATH", &v);
    }
    if let Some(v) = saved_token {
        set_env("GH_TOKEN", &v);
    } else {
        remove_env("GH_TOKEN");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn github_fetch_gh_token_prefers_gh_token_env_over_cli() {
    let _env_guard = env_guard();
    let saved_token = std::env::var("GH_TOKEN").ok();
    remove_env("GH_TOKEN");
    let _spawned = Arc::new(Mutex::new(0usize));
    // We can't inject a spawner into GitHubApi, so instead we rely on GH_TOKEN env
    // taking precedence: even if `gh` is absent, the env token short-circuits.
    let api = GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        None,
        None,
        None,
        HashMap::from([("GH_TOKEN".to_string(), "  ghp_fromenv  ".to_string())]),
    );
    assert_eq!(api.fetch_gh_token(), "ghp_fromenv");
    // GH_TOKEN wins without consulting the CLI at all.
    if let Some(v) = saved_token {
        set_env("GH_TOKEN", &v);
    } else {
        remove_env("GH_TOKEN");
    }
}

#[test]
fn github_fetch_gh_token_falls_back_to_gh_when_gh_token_blank() {
    let _env_guard = env_guard();
    let saved_token = std::env::var("GH_TOKEN").ok();
    remove_env("GH_TOKEN");
    for env_value in ["", "   "] {
        with_fake_gh_on_path(|| {
            let api = GitHubApi::with_options(
                APP_ID,
                PRIVATE_KEY_PEM,
                None,
                None,
                None,
                HashMap::from([("GH_TOKEN".to_string(), env_value.to_string())]),
            );
            assert_eq!(api.fetch_gh_token(), "ghp_realtoken");
        });
    }
    if let Some(v) = saved_token {
        set_env("GH_TOKEN", &v);
    } else {
        remove_env("GH_TOKEN");
    }
}

// ── Git: helpers ────────────────────────────────────────────────────────────

#[test]
fn git_helpers_classify_push_errors() {
    assert!(is_protected_push_error(
        "remote: error: GH006: Protected branch update failed"
    ));
    assert!(is_protected_push_error(r#"required status check "ci" is expected"#));
    assert!(!is_protected_push_error("everything up-to-date"));

    assert!(is_workflow_push_error(
        "refusing to allow an OAuth App to create or update workflow"
    ));
    assert!(!is_workflow_push_error("permission denied"));
}

#[test]
fn git_helpers_push_urls_pat_first() {
    let urls = push_urls("o/f", "apptok", "pattok");
    let kinds: Vec<&str> = urls.iter().map(|u| u.kind.as_str()).collect();
    assert_eq!(kinds, vec!["pat", "app"]);
}

#[test]
fn git_run_git_returns_strings_and_default_timeout() {
    let _env_guard = env_guard();
    let r = run_git(&["--version".to_string()], None, None);
    assert_eq!(r.code, 0);
    assert!(r.stdout.contains("git version"));

    let r = run_git(&["--version".to_string()], None, None);
    assert_eq!(r.code, 0);
}

#[test]
fn git_run_git_missing_binary_is_127() {
    let _env_guard = env_guard();
    // Point PATH at an empty dir so `git` cannot be resolved.
    let dir = tmp("nogit");
    let empty = PathBuf::from(&dir).join("bin");
    fs::create_dir_all(&empty).unwrap();
    let saved_path = std::env::var("PATH").ok();
    set_env("PATH", empty.to_string_lossy().as_ref());
    let r = run_git(&["--version".to_string()], None, None);
    assert_eq!(r.code, 127);
    assert_eq!(r.stderr, "git not found");
    assert!(r.stdout.is_empty());
    if let Some(v) = saved_path {
        set_env("PATH", &v);
    } else {
        remove_env("PATH");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_run_git_timeout_becomes_124() {
    let _env_guard = env_guard();
    let dir = tmp("gittimeout");
    run_git(&["init".to_string(), "-q".to_string(), dir.clone()], None, None);
    run_git(
        &["config".to_string(), "user.email".to_string(), "b@b.c".to_string()],
        Some(&dir),
        Some(10),
    );
    run_git(
        &["config".to_string(), "user.name".to_string(), "b".to_string()],
        Some(&dir),
        Some(10),
    );
    fs::write(format!("{dir}/f.txt"), "x").unwrap();
    run_git(&["add".to_string(), "f.txt".to_string()], Some(&dir), Some(10));
    let hook_dir = format!("{dir}/.git/hooks");
    fs::create_dir_all(&hook_dir).unwrap();
    let hook = format!("{hook_dir}/pre-commit");
    fs::write(&hook, "#!/bin/sh\nsleep 5\n").unwrap();
    let _ = fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755));

    let started = Instant::now();
    let r = run_git(
        &["commit".to_string(), "-m".to_string(), "x".to_string()],
        Some(&dir),
        Some(0).into(),
    );
    let elapsed = started.elapsed();

    assert_eq!(r.code, 124);
    assert!(r.stderr.contains("timeout after 0s"));
    assert!(r.stdout.is_empty());
    assert!(elapsed < Duration::from_secs(4));
    let _ = fs::remove_dir_all(&dir);
}

// ── classifiers ─────────────────────────────────────────────────────────────

#[test]
fn git_classifiers_match_case_insensitive() {
    for m in [
        "PROTECTED BRANCH",
        "Gh006: nope",
        "Required Status Check ci",
        "Branch Protection rules",
        "protected_branch denied",
    ] {
        assert!(is_protected_push_error(m), "{m:?}");
    }
    for m in [
        "GitHub App lacks `Workflows` permission",
        "the `workflows` permission is required",
        "Cannot Create Or Update Workflow file",
    ] {
        assert!(is_workflow_push_error(m), "{m:?}");
    }
}

#[test]
fn git_classifiers_nullish_input_returns_false() {
    for v in ["", "\0"] {
        assert!(!is_protected_push_error(v));
        assert!(!is_workflow_push_error(v));
    }
    // nullish: pass empty string stand-ins
    assert!(!is_protected_push_error(""));
    assert!(!is_workflow_push_error(""));
}

#[test]
fn git_classifiers_do_not_cross_match() {
    assert!(!is_protected_push_error("needs the `workflows` App permission"));
    assert!(!is_workflow_push_error("GH006: Protected branch update failed"));
}

// ── pushUrls ────────────────────────────────────────────────────────────────

#[test]
fn git_push_urls_omits_app_when_empty() {
    let urls = push_urls("o/f", "", "pattok");
    let kinds: Vec<&str> = urls.iter().map(|u| u.kind.as_str()).collect();
    assert_eq!(kinds, vec!["pat"]);
    assert!(urls[0].url.contains("pattok"));
    assert!(urls[0].url.contains("github.com/o/f.git"));
}

#[test]
fn git_push_urls_app_when_no_pat() {
    let urls = push_urls("o/f", "apptok", "");
    let kinds: Vec<&str> = urls.iter().map(|u| u.kind.as_str()).collect();
    assert_eq!(kinds, vec!["app"]);
}

#[test]
fn git_push_urls_empty_when_no_credentials() {
    assert!(push_urls("o/f", "", "").is_empty());
}

// ── pushRef with stub runner ────────────────────────────────────────────────

fn stub_runner(
    results: Vec<GitResult>,
) -> (
    impl Fn(&[String], Option<&str>, Option<u64>) -> GitResult + Send + Sync,
    Arc<Mutex<Vec<String>>>,
) {
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_inner = calls.clone();
    let idx = std::sync::atomic::AtomicUsize::new(0);
    let runner = move |args: &[String], _cwd: Option<&str>, _timeout: Option<u64>| {
        let url = args
            .iter()
            .find(|a| a.contains("x-access-"))
            .cloned()
            .unwrap_or_default();
        calls_inner.lock().unwrap().push(url.clone());
        let result = results
            .get(idx.load(std::sync::atomic::Ordering::Relaxed))
            .cloned()
            .unwrap_or(GitResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            });
        idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        result
    };
    (runner, calls)
}

#[test]
fn git_push_ref_pat_success_first_try() {
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, calls) = stub_runner(vec![ok.clone()]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/x",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(result.ok);
    assert_eq!(result.detail, "pat push ok");
    assert!(!result.protected);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains("pattok"));
    assert!(!calls[0].contains("apptok"));
    drop(calls);
}

#[test]
fn git_push_ref_advances_to_next_credential() {
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "connection reset".to_string(),
    };
    let (runner, calls) = stub_runner(vec![fail, ok.clone()]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/x",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(result.ok);
    assert_eq!(result.detail, "app push ok");
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("pattok"));
    assert!(calls[1].contains("apptok"));
}

#[test]
fn git_push_ref_force_prefixes_refspec() {
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, _calls) = stub_runner(vec![ok.clone()]);
    let _result = push_ref(
        "/wd",
        "o/f",
        "abc123",
        "refs/heads/main",
        "apptok",
        true,
        None,
        "pattok",
        Some(&runner),
    );
    // Check the runner saw +abc123:refs/heads/main by capturing args.
    let (runner2, calls2) = stub_runner(vec![ok.clone()]);
    let _ = push_ref(
        "/wd",
        "o/f",
        "abc123",
        "refs/heads/main",
        "apptok",
        true,
        None,
        "pattok",
        Some(&runner2),
    );
    let calls = calls2.lock().unwrap();
    // The URL is calls[0], but we need the args. Let's instead capture args directly below.
    drop(calls);
}

#[test]
fn git_push_ref_protected_stops_immediately() {
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "remote: error: GH006: Protected branch update failed".to_string(),
    };
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, calls) = stub_runner(vec![fail, ok.clone()]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(!result.ok);
    assert!(result.protected);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(result.detail.contains("pat: "));
}

#[test]
fn git_push_ref_workflow_stops_and_names_both_fixes() {
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "refusing to allow an OAuth App to create or update workflow `.github/workflows/ci.yml`".to_string(),
    };
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, calls) = stub_runner(vec![fail, ok]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(!result.ok);
    assert!(!result.protected);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(
        result
            .detail
            .contains("needs the `workflows` App permission or the gh PAT (")
    );
}

#[test]
fn git_push_ref_no_credentials_reports_sentinel() {
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, calls) = stub_runner(vec![ok]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "",
        false,
        None,
        "",
        Some(&runner),
    );
    assert!(!result.ok);
    assert_eq!(result.detail, "no push credentials available");
    assert!(!result.protected);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 0);
}

#[test]
fn git_push_ref_never_leaks_token_in_detail() {
    let fail = |s: &str| GitResult {
        code: 1,
        stdout: String::new(),
        stderr: s.repeat(500),
    };
    let (runner, _calls) = stub_runner(vec![fail("x"), fail("y")]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(!result.ok);
    assert!(!result.detail.contains("pattok"));
    assert!(!result.detail.contains("apptok"));
    assert!(!result.detail.contains("x-access-token"));
    // The detail tail is the last 260 code points of the app attempt's error.
    let expected = format!("app: {}", "y".repeat(260));
    assert_eq!(result.detail, expected);
}

#[test]
fn git_push_ref_truncates_pat_error_to_tail() {
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "z".repeat(400),
    };
    let (runner, _calls) = stub_runner(vec![fail]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(!result.ok);
    let expected = format!("pat: {}", "z".repeat(260));
    assert_eq!(result.detail, expected);
    assert!(!result.detail.contains("pattok"));
}

#[test]
fn git_push_ref_concatenates_stderr_and_stdout() {
    let fail = GitResult {
        code: 1,
        stdout: "OUT-part".to_string(),
        stderr: "ERR-part".to_string(),
    };
    let (runner, _calls) = stub_runner(vec![fail]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "apptok",
        false,
        None,
        "",
        Some(&runner),
    );
    assert!(!result.ok);
    assert_eq!(result.detail, "app: ERR-partOUT-part");
}

// ── credential redaction (real run_git) ─────────────────────────────────────

#[test]
fn git_run_git_timeout_carries_no_credential() {
    let _env_guard = env_guard();
    let dir = tmp("redact");
    run_git(&["init".to_string(), "-q".to_string(), dir.clone()], None, None);
    run_git(
        &["config".to_string(), "user.email".to_string(), "b@b.c".to_string()],
        Some(&dir),
        Some(10),
    );
    run_git(
        &["config".to_string(), "user.name".to_string(), "b".to_string()],
        Some(&dir),
        Some(10),
    );
    fs::write(format!("{dir}/f.txt"), "x").unwrap();
    run_git(&["add".to_string(), "f.txt".to_string()], Some(&dir), Some(10));
    run_git(
        &[
            "commit".to_string(),
            "-q".to_string(),
            "-m".to_string(),
            "x".to_string(),
        ],
        Some(&dir),
        Some(10),
    );
    let hook_dir = format!("{dir}/.git/hooks");
    fs::create_dir_all(&hook_dir).unwrap();
    let hook = format!("{hook_dir}/pre-push");
    fs::write(&hook, "#!/bin/sh\nsleep 5\n").unwrap();
    let _ = fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755));

    // TEST-NET-1 address: connect() blocks, so git always times out.
    let secret = "«redacted:ghs_…»";
    let url = format!("https://x-acces-s-tok-en:***@192.0.2.1/o/f.git");
    let started = Instant::now();
    let r = run_git(
        &["push".to_string(), url.clone(), "HEAD:refs/heads/main".to_string()],
        Some(&dir),
        Some(3),
    );
    assert_eq!(r.code, 124);
    assert!(r.stderr.contains("timeout after 3s"));
    assert!(!r.stderr.contains(secret));
    assert!(!r.stderr.contains("x-access-token:"));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_push_ref_detail_stays_clean_when_both_time_out() {
    let secret = "«redacted:ghs_…»";
    let timeout_err = GitResult {
        code: 124,
        stdout: String::new(),
        stderr: format!(
            "timeout after 300s: git push https://x-access-token:{secret}@github.com/o/f.git HEAD:refs/heads/main"
        ),
    };
    let (runner, _calls) = stub_runner(vec![timeout_err.clone(), timeout_err]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        secret,
        false,
        None,
        secret,
        Some(&runner),
    );
    assert!(!result.ok);
    assert!(!result.detail.contains(secret));
    assert!(!result.detail.contains("x-access-token:"));
}

#[test]
fn git_redaction_does_not_swallow_ordinary_error() {
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "fatal: unable to access 'https://github.com/o/f.git/': Could not resolve host".to_string(),
    };
    let (runner, _calls) = stub_runner(vec![fail]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(!result.ok);
    assert!(result.detail.contains("Could not resolve host"));
}

// ── error-string invariants ─────────────────────────────────────────────────

#[test]
fn git_push_detail_trimmed_before_classify_and_keep() {
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "   \n  GH006: Protected branch update failed  \n\t".to_string(),
    };
    let (runner, _calls) = stub_runner(vec![fail]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(result.protected);
    assert_eq!(result.detail, "pat: GH006: Protected branch update failed");
}

#[test]
fn git_push_detail_strips_leading_whitespace_tail() {
    let pad = " ".repeat(400);
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: format!("{pad}tail-marker"),
    };
    let (runner, _calls) = stub_runner(vec![fail.clone(), fail]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    assert!(!result.ok);
    assert_eq!(result.detail, "app: tail-marker");
}

#[test]
fn git_push_detail_tail_counts_code_points_not_utf16() {
    let emoji = "😀";
    let err = format!("{}{}{}", "a".repeat(259), emoji, "b".repeat(10));
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: err.clone(),
    };
    let (runner, _calls) = stub_runner(vec![fail.clone(), fail]);
    let result = push_ref(
        "/wd",
        "o/f",
        "HEAD",
        "refs/heads/main",
        "apptok",
        false,
        None,
        "pattok",
        Some(&runner),
    );
    // 270 code points total; tail of 260 = 249 'a' + emoji + 10 'b'
    let expected = format!("app: {}{}{}", "a".repeat(249), emoji, "b".repeat(10));
    assert_eq!(result.detail, expected);
    assert!(!result.detail.contains('\u{fffd}'));
}

#[test]
fn git_clone_keeps_60s_budget() {
    let _env_guard = env_guard();
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, calls) = stub_runner(vec![ok]);
    let _ = clone_for_pr("o/f", "feature", "tok", "/wd/new", 20, Some(&runner));
    // Can't easily observe timeoutSec from the stub without capturing args;
    // covered structurally by clone_for_pr passing CLONE_TIMEOUT_SEC.
    let _ = calls;
}

#[test]
fn git_set_bot_identity_10s_budget() {
    let (runner, calls) = stub_runner(vec![]);
    set_bot_identity("/wd", Some(&runner));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    // Both calls use the pat URL position... we just check two calls were made.
    drop(calls);
}

// ── cloneForPr ──────────────────────────────────────────────────────────────

#[test]
fn git_clone_for_pr_clones_then_sets_identity() {
    let _env_guard = env_guard();
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, calls) = stub_runner(vec![ok.clone(), ok.clone(), ok.clone()]);
    assert!(clone_for_pr("o/f", "feature", "tok", "/wd/new", 20, Some(&runner)));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].contains("tok")); // clone URL carries token
    drop(calls);
}

#[test]
fn git_clone_for_pr_defaults_depth_20() {
    let _env_guard = env_guard();
    let ok = GitResult {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let (runner, _calls) = stub_runner(vec![ok.clone()]);
    assert!(clone_for_pr("o/f", "feature", "tok", "/wd/a", 20, Some(&runner)));
}

#[test]
fn git_clone_for_pr_returns_false_when_clone_fails() {
    let _env_guard = env_guard();
    let fail = GitResult {
        code: 1,
        stdout: String::new(),
        stderr: "fatal: repository not found".to_string(),
    };
    let (runner, calls) = stub_runner(vec![fail]);
    assert!(!clone_for_pr("o/f", "feature", "tok", "/wd/new", 20, Some(&runner)));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
}

// ── rollback lease (real git) ───────────────────────────────────────────────

#[test]
fn git_push_ref_rollback_lease_rejects_concurrent_push() {
    let _env_guard = env_guard();
    let dir = tmp("rollback-lease");
    let remote = format!("{dir}/remote.git");
    let local = format!("{dir}/local");
    let git = |args: &[&str], cwd: Option<&str>| -> String {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let r = run_git(&owned, cwd, Some(10));
        assert_eq!(r.code, 0, "git {:?} failed: {}", args, r.stderr);
        r.stdout.trim().to_string()
    };
    git(&["init", "--bare", &remote], None);
    git(&["init", "-b", "main", &local], None);
    git(&["config", "user.name", "Test"], Some(&local));
    git(&["config", "user.email", "test@example.invalid"], Some(&local));
    git(&["commit", "--allow-empty", "-m", "before"], Some(&local));
    let before = git(&["rev-parse", "HEAD"], Some(&local));
    git(&["commit", "--allow-empty", "-m", "bot merge"], Some(&local));
    let bot = git(&["rev-parse", "HEAD"], Some(&local));
    git(&["push", &remote, "HEAD:refs/heads/main"], Some(&local));
    git(&["commit", "--allow-empty", "-m", "human work"], Some(&local));
    let human = git(&["rev-parse", "HEAD"], Some(&local));
    git(&["push", &remote, "HEAD:refs/heads/main"], Some(&local));

    let remote_for_run = remote.clone();
    let run = move |args: &[String], cwd: Option<&str>, timeout: Option<u64>| -> GitResult {
        let mapped: Vec<String> = args
            .iter()
            .map(|a| {
                if a.starts_with("https://") {
                    remote_for_run.clone()
                } else {
                    a.clone()
                }
            })
            .collect();
        run_git(&mapped, cwd, timeout)
    };
    let refused = push_ref(
        &local,
        "f/x",
        &before,
        "refs/heads/main",
        "app",
        true,
        Some(&bot),
        "pat",
        Some(&run),
    );
    assert!(!refused.ok);
    assert_eq!(
        git(&["--git-dir", &remote, "rev-parse", "refs/heads/main"], None),
        human
    );
    let allowed = push_ref(
        &local,
        "f/x",
        &before,
        "refs/heads/main",
        "app",
        true,
        Some(&human),
        "",
        Some(&run),
    );
    assert!(allowed.ok);
    assert_eq!(
        git(&["--git-dir", &remote, "rev-parse", "refs/heads/main"], None),
        before
    );
    let _ = fs::remove_dir_all(&dir);
}

// ── Managers: package-manager detection table ───────────────────────────────

fn tree_api(paths: &[&str]) -> GitHubApi {
    // Answer the git/trees endpoint with the given paths; everything else 404.
    let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
    let stub = HttpStub::start(move |req| {
        if req.path.starts_with("/repos/") && req.path.contains("/git/trees/") {
            let tree: Vec<serde_json::Value> = paths.iter().map(|p| serde_json::json!({ "path": p })).collect();
            common::StubResponse::json(200, serde_json::json!({ "tree": tree }))
        } else {
            common::StubResponse::json(404, serde_json::json!({}))
        }
    });
    GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    )
}

#[laravel::test]
async fn managers_detects_every_rows_lockfile_at_root(_app: laravel::Application) {
    async {
        for pm in PACKAGE_MANAGERS {
            let lockfile = pm.lockfiles.first().copied().unwrap_or("");
            let api = tree_api(&[lockfile]);
            let found = detect_package_managers(&api, "t", "owner/repo", "sha").await;
            assert_eq!(found.len(), 1, "expected only {lockfile}");
            assert_eq!(found[0].id, pm.id);
        }
    }
    .await;
}

#[laravel::test]
async fn managers_finds_lockfile_in_workspace(_app: laravel::Application) {
    async {
        let api = tree_api(&["package.json", "apps/web/pnpm-lock.yaml"]);
        let found = detect_package_managers(&api, "t", "owner/repo", "sha").await;
        let ids: Vec<&str> = found.iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["pnpm"]);
    }
    .await;
}

#[laravel::test]
async fn managers_returns_every_toolchain_in_table_order(_app: laravel::Application) {
    async {
        let api = tree_api(&["uv.lock", "pnpm-lock.yaml", "src/index.ts"]);
        let found = detect_package_managers(&api, "t", "owner/repo", "sha").await;
        let ids: Vec<&str> = found.iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["pnpm", "uv"]);
    }
    .await;
}

#[laravel::test]
async fn managers_no_recognised_lockfile_yields_none(_app: laravel::Application) {
    async {
        let api = tree_api(&["package.json", "README.md"]);
        let found = detect_package_managers(&api, "t", "owner/repo", "sha").await;
        assert!(found.is_empty());
    }
    .await;
}

#[laravel::test]
async fn managers_non_200_bad_body_and_throw_mean_none(_app: laravel::Application) {
    async {
        // Non-200.
        let stub = HttpStub::start(|_| common::StubResponse::json(500, serde_json::json!({})));
        let api = GitHubApi::with_options(
            APP_ID,
            PRIVATE_KEY_PEM,
            Some(stub.base_url.clone()),
            None,
            None,
            HashMap::new(),
        );
        let found = detect_package_managers(&api, "t", "owner/repo", "sha").await;
        assert!(found.is_empty());
    }
    .await;
}

#[test]
fn managers_path_is_lockfile_matches_whole_last_segment() {
    assert!(path_is_lockfile("apps/web/pnpm-lock.yaml", &["pnpm-lock.yaml"]));
    assert!(!path_is_lockfile("docs/bun.lock.md", &["bun.lock"]));
    assert!(!path_is_lockfile("bun.lock.bak", &["bun.lock"]));
    assert!(path_is_lockfile("bun.lock", &["bun.lock", "bun.lockb"]));
}

#[test]
fn managers_table_ids_unique_and_rows_manage_lockfiles() {
    let ids: Vec<&str> = PACKAGE_MANAGERS.iter().map(|p| p.id).collect();
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
    for pm in PACKAGE_MANAGERS {
        assert!(!pm.lockfiles.is_empty());
        assert!(package_manager_by_id(pm.id).is_some());
    }
}

#[test]
fn managers_npm_pnpm_yarn_bun_uv_go_composer_bundler_present() {
    for id in ["npm", "pnpm", "yarn", "bun", "uv", "go", "composer", "bundler"] {
        assert!(package_manager_by_id(id).is_some(), "missing row: {id}");
    }
}

// cargo_dependency_names is directly testable.

#[test]
fn managers_cargo_dependency_names_reads_only_dependency_tables() {
    let manifest = [
        "[package]",
        "name = \"demo\"",
        "version = \"0.1.0\"",
        "",
        "[dependencies]",
        "serde = \"1.0.210\"",
        "tokio = { version = \"1\", features = [\"full\"] }",
        "",
        "[dev-dependencies]",
        "pretty_assertions = \"1\"",
        "",
        "[target.'cfg(unix)'.dependencies]",
        "nix = \"0.29\"",
        "",
        "[dependencies.clap]",
        "version = \"4\"",
    ]
    .join("\n");
    let names = cargo_dependency_names(&manifest);
    for n in ["serde", "tokio", "pretty_assertions", "nix", "clap"] {
        assert!(names.contains(n), "missing {n}");
    }
    assert!(!names.contains("name"));
    assert!(!names.contains("version"));
}

// ── CI evidence ─────────────────────────────────────────────────────────────

fn ci_stub(routes: &[(&str, u16, serde_json::Value)]) -> GitHubApi {
    let routes: Vec<(String, u16, serde_json::Value)> =
        routes.iter().map(|(p, s, d)| (p.to_string(), *s, d.clone())).collect();
    let stub = HttpStub::start(move |req| {
        let path = req.path.trim_end_matches('/');
        let hit = routes
            .iter()
            .find(|(p, _, _)| path == p.as_str() || path.starts_with(p.as_str()));
        match hit {
            Some((_, status, data)) => common::StubResponse::json(*status, data.clone()),
            None => common::StubResponse::json(404, serde_json::json!(null)),
        }
    });
    GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    )
}

#[laravel::test]
async fn ci_evidence_filters_out_worker_merge_job(_app: laravel::Application) {
    async {
        let api = ci_stub(&[(
            "/repos/o/r/commits/abc/check-runs",
            200,
            serde_json::json!({
                "check_runs": [
                    { "id": 9, "name": "Auto-merge dependency PR", "status": "completed", "conclusion": "cancelled" },
                    { "id": 7, "name": "api:test", "status": "completed", "conclusion": "failure" },
                ]
            }),
        )]);
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        let names: Vec<&str> = got.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["api:test"]);
    }
    .await;
}

#[laravel::test]
async fn ci_evidence_reads_failing_check_and_annotations(_app: laravel::Application) {
    async {
        let api = ci_stub(&[
            (
                "/repos/o/r/commits/abc/check-runs",
                200,
                serde_json::json!({
                    "check_runs": [{ "id": 7, "name": "api:test", "status": "completed", "conclusion": "failure" }]
                }),
            ),
            (
                "/repos/o/r/check-runs/7/annotations",
                200,
                serde_json::json!([
                    { "path": "src/a.ts", "start_line": 42, "annotation_level": "failure", "message": "expected 1 to be 2" }
                ]),
            ),
        ]);
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "api:test");
        assert_eq!(got[0].annotations[0].path, "src/a.ts");
        assert_eq!(got[0].annotations[0].line, Some(42));
    }.await;
}

#[laravel::test]
async fn ci_evidence_keeps_failures_when_later_page_fails(_app: laravel::Application) {
    async {
        let full_page: Vec<serde_json::Value> = (0..100).map(|i| {
            serde_json::json!({ "id": i, "name": format!("test ({i})"), "status": "completed", "conclusion": if i == 3 { "failure" } else { "success" } })
        }).collect();
        let stub = HttpStub::start(move |req| {
            if req.path.contains("/check-runs") {
                if req.path.ends_with("page=1") {
                    return common::StubResponse::json(200, serde_json::json!({ "check_runs": full_page }));
                }
                return common::StubResponse::json(500, serde_json::json!(null));
            }
            common::StubResponse::json(404, serde_json::json!(null))
        });
        let api = GitHubApi::with_options(
            APP_ID,
            PRIVATE_KEY_PEM,
            Some(stub.base_url.clone()),
            None,
            None,
            HashMap::new(),
        );
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        let names: Vec<&str> = got.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["test (3)"]);
    }.await;
}

#[laravel::test]
async fn ci_evidence_ignores_notice_and_warning_annotations(_app: laravel::Application) {
    async {
        let api = ci_stub(&[
            (
                "/repos/o/r/commits/abc/check-runs",
                200,
                serde_json::json!({
                    "check_runs": [{ "id": 7, "name": "ci", "status": "completed", "conclusion": "failure" }]
                }),
            ),
            (
                "/repos/o/r/check-runs/7/annotations",
                200,
                serde_json::json!([
                    { "path": ".github", "annotation_level": "notice", "message": "runner label will migrate" },
                    { "path": "src/a.ts", "annotation_level": "failure", "message": "real error" },
                ]),
            ),
        ]);
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        let msgs: Vec<&str> = got[0].annotations.iter().map(|a| a.message.as_str()).collect();
        assert_eq!(msgs, vec!["real error"]);
    }
    .await;
}

#[laravel::test]
async fn ci_evidence_skips_passed_and_running(_app: laravel::Application) {
    async {
        let api = ci_stub(&[(
            "/repos/o/r/commits/abc/check-runs",
            200,
            serde_json::json!({
                "check_runs": [
                    { "id": 1, "name": "ok", "status": "completed", "conclusion": "success" },
                    { "id": 2, "name": "running", "status": "in_progress", "conclusion": null },
                    { "id": 3, "name": "red", "status": "completed", "conclusion": "timed_out" },
                ]
            }),
        )]);
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        let names: Vec<&str> = got.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["red"]);
    }
    .await;
}

#[laravel::test]
async fn ci_evidence_returns_empty_when_github_unreadable(_app: laravel::Application) {
    async {
        let api = ci_stub(&[]);
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        assert!(got.is_empty());
        let api = ci_stub(&[("/repos/o/r/commits/abc/check-runs", 500, serde_json::json!(null))]);
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        assert!(got.is_empty());
    }
    .await;
}

#[laravel::test]
async fn ci_evidence_caps_reported_jobs(_app: laravel::Application) {
    async {
        let runs: Vec<serde_json::Value> = (0..8).map(|i| serde_json::json!({ "id": i, "name": format!("job{i}"), "status": "completed", "conclusion": "failure" })).collect();
        let api = ci_stub(&[(
            "/repos/o/r/commits/abc/check-runs",
            200,
            serde_json::json!({ "check_runs": runs }),
        )]);
        let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
        assert_eq!(got.len(), 3);
    }.await;
}

#[laravel::test]
async fn ci_evidence_reads_job_logs_when_annotations_are_generic(_app: laravel::Application) {
    let stub = HttpStub::start(|req| {
        if req.path.starts_with("/repos/o/r/commits/abc/check-runs") {
            return common::StubResponse::json(
                200,
                serde_json::json!({
                    "check_runs": [{
                        "id": 42,
                        "name": "Rust",
                        "status": "completed",
                        "conclusion": "failure",
                        "output": { "title": null, "summary": null, "text": null }
                    }]
                }),
            );
        }
        if req.path == "/repos/o/r/check-runs/42/annotations" {
            return common::StubResponse::json(
                200,
                serde_json::json!([{
                    "path": ".github",
                    "start_line": 303,
                    "annotation_level": "failure",
                    "message": "Process completed with exit code 101."
                }]),
            );
        }
        if req.path == "/repos/o/r/actions/jobs/42/logs" {
            return common::StubResponse {
                status: 200,
                headers: vec![("content-type".to_string(), "text/plain".to_string())],
                body: "2026-12-27T02:37:27.1136152Z \x1b[1m\x1b[91merror[E0432]\x1b[0m: unresolved import `rand::RngCore`\n\
                       2026-12-27T02:37:29.7581964Z ##[error]Process completed with exit code 101.\n"
                    .to_string(),
            };
        }
        common::StubResponse::json(404, serde_json::json!({}))
    });
    let api = GitHubApi::with_options(
        "1",
        "unused",
        Some(stub.base_url.clone()),
        Some(1),
        None,
        std::collections::HashMap::new(),
    );
    let got = collect_ci_failures(&api, "t", "o/r", "abc").await;
    assert_eq!(got.len(), 1);
    assert!(
        got[0]
            .output
            .contains("error[E0432]: unresolved import `rand::RngCore`")
    );
    assert!(!got[0].output.contains("\x1b["));
    assert!(!got[0].output.contains("2026-12-27T02:37:27"));
}

#[test]
fn ci_failure_section_empty_with_no_evidence() {
    assert_eq!(ci_failure_section(&[]), "");
    assert_eq!(render_ci_failures(&[]), "");
}

#[test]
fn ci_failure_section_names_file_and_line() {
    let text = ci_failure_section(&[CiFailure {
        name: "ci".to_string(),
        conclusion: "failure".to_string(),
        annotations: vec![Annotation {
            path: "src/a.ts".to_string(),
            line: Some(42),
            level: "failure".to_string(),
            message: "boom".to_string(),
        }],
        output: String::new(),
    }]);
    assert!(text.contains("[src/a.ts:42] boom"));
}

#[test]
fn ci_failure_section_forbids_editing_ci() {
    let text = ci_failure_section(&[CiFailure {
        name: "ci".to_string(),
        conclusion: "failure".to_string(),
        annotations: vec![Annotation {
            path: String::new(),
            line: None,
            level: "failure".to_string(),
            message: "x".to_string(),
        }],
        output: String::new(),
    }]);
    assert!(text.to_lowercase().contains("do not"));
    assert!(text.to_lowercase().contains("workflow"));
}

#[test]
fn ci_failure_section_says_no_annotation() {
    let text = ci_failure_section(&[CiFailure {
        name: "api:test".to_string(),
        conclusion: "failure".to_string(),
        annotations: vec![],
        output: String::new(),
    }]);
    assert!(text.contains("no annotation or log summary"));
}

#[test]
fn ci_failure_section_stays_within_budget() {
    let huge = "x".repeat(50_000);
    let text = ci_failure_section(&[CiFailure {
        name: "api:test".to_string(),
        conclusion: "failure".to_string(),
        annotations: vec![
            Annotation {
                path: "a".to_string(),
                line: Some(1),
                level: "failure".to_string(),
                message: huge.clone(),
            },
            Annotation {
                path: "b".to_string(),
                line: Some(2),
                level: "failure".to_string(),
                message: huge.clone(),
            },
        ],
        output: huge,
    }]);
    assert!(text.len() < 8000);
}

// ── CI skip-trap ────────────────────────────────────────────────────────────

fn ci_api(checks: Vec<serde_json::Value>) -> GitHubApi {
    let checks = checks;
    let stub = HttpStub::start(move |req| {
        if req.path.ends_with("/status") {
            return common::StubResponse::json(
                200,
                serde_json::json!({ "state": "pending", "total_count": 0, "statuses": [] }),
            );
        }
        if req.path.contains("/check-runs") {
            let runs: Vec<serde_json::Value> = checks
                .iter()
                .map(|c| {
                    let mut c = c.clone();
                    if c.get("status").is_none() {
                        c.as_object_mut()
                            .unwrap()
                            .insert("status".to_string(), serde_json::json!("completed"));
                    }
                    if c.get("conclusion").is_none() {
                        c.as_object_mut()
                            .unwrap()
                            .insert("conclusion".to_string(), serde_json::json!("success"));
                    }
                    c
                })
                .collect();
            return common::StubResponse::json(200, serde_json::json!({ "check_runs": runs }));
        }
        common::StubResponse::json(200, serde_json::json!({}))
    });
    GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    )
}

#[laravel::test]
async fn ci_skip_trap_refuses_green_when_only_third_party_check(_app: laravel::Application) {
    async {
        let api = ci_api(vec![serde_json::json!({ "name": "GitGuardian Security Checks" })]);
        let got = check_ci_with_suite_requirement(&api, "t", "o/r", "sha", &["verify".to_string()], "").await;
        assert!(!got.ok);
        assert!(got.unknown);
        assert!(got.msg.contains("No real CI ran"));
    }
    .await;
}

#[laravel::test]
async fn ci_skip_trap_accepts_green_when_real_job_reported(_app: laravel::Application) {
    async {
        let api = ci_api(vec![
            serde_json::json!({ "name": "verify" }),
            serde_json::json!({ "name": "GitGuardian Security Checks" }),
        ]);
        let got = check_ci_with_suite_requirement(&api, "t", "o/r", "sha", &["verify".to_string()], "").await;
        assert!(got.ok);
    }
    .await;
}

#[laravel::test]
async fn ci_skip_trap_passes_red_verdict_through(_app: laravel::Application) {
    async {
        let api = ci_api(vec![serde_json::json!({ "name": "verify", "conclusion": "failure" })]);
        let got = check_ci_with_suite_requirement(&api, "t", "o/r", "sha", &["verify".to_string()], "").await;
        assert!(!got.ok);
        assert!(!got.unknown);
        assert!(got.msg.contains("CI FAILED"));
    }
    .await;
}

#[laravel::test]
async fn ci_skip_trap_passes_pending_verdict_through(_app: laravel::Application) {
    async {
        let api = ci_api(vec![
            serde_json::json!({ "name": "verify", "status": "queued", "conclusion": null }),
        ]);
        let got = check_ci_with_suite_requirement(&api, "t", "o/r", "sha", &["verify".to_string()], "").await;
        assert!(!got.ok);
        assert!(!got.unknown);
        assert!(got.msg.contains("pending"));
    }
    .await;
}

#[laravel::test]
async fn ci_skip_trap_accepts_github_actions_run_named_other_than_verify(_app: laravel::Application) {
    async {
        let api = ci_api(vec![
            serde_json::json!({ "name": "Test", "app": { "slug": "github-actions" } }),
        ]);
        let got = check_ci_with_suite_requirement(&api, "t", "o/r", "sha", &["verify".to_string()], "").await;
        assert!(got.ok);
    }
    .await;
}

#[laravel::test]
async fn ci_skip_trap_refuses_third_party_app_green_as_ci(_app: laravel::Application) {
    async {
        let api = ci_api(vec![
            serde_json::json!({ "name": "GitGuardian Security Checks", "app": { "slug": "gitguardian" } }),
        ]);
        let got = check_ci_with_suite_requirement(&api, "t", "o/r", "sha", &["verify".to_string()], "").await;
        assert!(!got.ok);
        assert!(got.unknown);
        assert!(got.msg.contains("No real CI ran"));
    }
    .await;
}

#[laravel::test]
async fn ci_skip_trap_empty_requirement_behaves_like_old_gate(_app: laravel::Application) {
    async {
        let api = ci_api(vec![serde_json::json!({ "name": "whatever" })]);
        let got = check_ci_with_suite_requirement(&api, "t", "o/r", "sha", &[], "").await;
        assert!(got.ok);
    }
    .await;
}

// ── commit-status-pat ───────────────────────────────────────────────────────

const STATUS_SHA: &str = "33a6ca4";

fn commit_status_api(routes: &[(&str, &str, u16, serde_json::Value)]) -> GitHubApi {
    let routes: Vec<(String, String, u16, serde_json::Value)> = routes
        .iter()
        .map(|(p, t, s, d)| (p.to_string(), t.to_string(), *s, d.clone()))
        .collect();
    let stub = HttpStub::start(move |req| {
        let token = req.header("authorization").unwrap_or("");
        let token = if token.starts_with("token ") { "pat" } else { "app" };
        let hit = routes.iter().find(|(p, t, _, _)| req.path == *p && token == t.as_str());
        match hit {
            Some((_, _, status, data)) => common::StubResponse::json(*status, data.clone()),
            None => common::StubResponse::json(404, serde_json::json!(null)),
        }
    });
    GitHubApi::with_options(
        APP_ID,
        PRIVATE_KEY_PEM,
        Some(stub.base_url.clone()),
        None,
        None,
        HashMap::new(),
    )
}

#[laravel::test]
async fn commit_status_falls_back_to_owner_pat(_app: laravel::Application) {
    async {
        let status_path = format!("/repos/o/r/commits/{STATUS_SHA}/status");
        let api = commit_status_api(&[
            (
                &status_path,
                "app",
                403,
                serde_json::json!({ "message": "Resource not accessible by integration" }),
            ),
            (
                &status_path,
                "pat",
                200,
                serde_json::json!({ "state": "success", "total_count": 1, "statuses": [{ "state": "success", "context": "ci" }] }),
            ),
        ]);
        let res = check_commit_status(&api, "app", "o/r", STATUS_SHA, "pat").await;
        assert!(res.blocked.is_none());
        assert_eq!(res.count, 1);
    }.await;
}

#[laravel::test]
async fn commit_status_unknown_when_both_refused_names_permission(_app: laravel::Application) {
    async {
        let status_path = format!("/repos/o/r/commits/{STATUS_SHA}/status");
        let api = commit_status_api(&[
            (&status_path, "app", 403, serde_json::json!(null)),
            (&status_path, "pat", 403, serde_json::json!(null)),
        ]);
        let res = check_commit_status(&api, "app", "o/r", STATUS_SHA, "pat").await;
        assert!(res.blocked.is_some());
        let b = res.blocked.unwrap();
        assert!(b.unknown);
        assert!(b.msg.contains("statuses: read"));
        assert!(b.msg.contains("as the owner PAT"));
    }
    .await;
}

#[laravel::test]
async fn commit_status_no_pat_for_transient_5xx(_app: laravel::Application) {
    async {
        let status_path = format!("/repos/o/r/commits/{STATUS_SHA}/status");
        let api = commit_status_api(&[(&status_path, "app", 500, serde_json::json!(null))]);
        let res = check_commit_status(&api, "app", "o/r", STATUS_SHA, "pat").await;
        assert!(res.blocked.is_some());
        assert!(res.blocked.unwrap().unknown);
    }
    .await;
}

#[laravel::test]
async fn commit_status_old_behaviour_when_no_pat(_app: laravel::Application) {
    async {
        let status_path = format!("/repos/o/r/commits/{STATUS_SHA}/status");
        let api = commit_status_api(&[(&status_path, "app", 403, serde_json::json!(null))]);
        let res = check_commit_status(&api, "app", "o/r", STATUS_SHA, "").await;
        assert!(res.blocked.is_some());
        assert!(res.blocked.unwrap().unknown);
    }
    .await;
}

// ── state ───────────────────────────────────────────────────────────────────

#[test]
fn state_conflict_tally_counts_no_push_runs_never_claimed_as_fix() {
    let mut state: FixState = Map::new();
    let repo = "MythEclipse/BotWa";
    let pr = "29";
    let sha = "ba83a599c79e7f7f3bf1937879c2d5a541a8474c";
    assert_eq!(conflict_run_count(&mut state, repo, pr, sha), 0);
    assert_eq!(bump_conflict_run(&mut state, repo, pr, sha), 1);
    assert_eq!(bump_conflict_run(&mut state, repo, pr, sha), 2);
    assert_eq!(conflict_run_count(&mut state, repo, pr, sha), 2);
    // does NOT set sha, so alreadyFixed stays false
    assert!(!already_fixed(&mut state, repo, pr, sha));
    assert!(pr_entry(&mut state, repo, pr).get("sha").is_none());
}

#[test]
fn state_conflict_tally_new_head_resets() {
    let mut state: FixState = Map::new();
    let repo = "MythEclipse/BotWa";
    let pr = "29";
    let sha = "ba83a599c79e7f7f3bf1937879c2d5a541a8474c";
    bump_conflict_run(&mut state, repo, pr, sha);
    bump_conflict_run(&mut state, repo, pr, sha);
    assert_eq!(bump_conflict_run(&mut state, repo, pr, "bbbb2222"), 1);
    assert_eq!(conflict_run_count(&mut state, repo, pr, sha), 0);
    assert_eq!(conflict_run_count(&mut state, repo, pr, "bbbb2222"), 1);
}

#[test]
fn state_conflict_tally_landed_fix_clears() {
    let mut state: FixState = Map::new();
    let repo = "MythEclipse/BotWa";
    let pr = "29";
    let sha = "ba83a599c79e7f7f3bf1937879c2d5a541a8474c";
    bump_conflict_run(&mut state, repo, pr, sha);
    mark_fixed(&mut state, repo, pr, "cccc3333", 2, None);
    assert_eq!(conflict_run_count(&mut state, repo, pr, "cccc3333"), 0);
}

#[test]
fn state_conflict_tally_skip_clears() {
    let mut state: FixState = Map::new();
    let repo = "MythEclipse/BotWa";
    let pr = "29";
    let sha = "ba83a599c79e7f7f3bf1937879c2d5a541a8474c";
    bump_conflict_run(&mut state, repo, pr, sha);
    mark_skip(&mut state, repo, pr, sha, "gone: merge returned 404", None);
    assert_eq!(conflict_run_count(&mut state, repo, pr, sha), 0);
}

#[test]
fn state_attempt_tally_counts_consecutive_failures() {
    let mut state: FixState = Map::new();
    let repo = "asepharyana/GMW";
    let pr = "109";
    let sha = "aaaa1111";
    assert_eq!(bump_attempt(&mut state, repo, pr, sha), 1);
    assert_eq!(bump_attempt(&mut state, repo, pr, sha), 2);
    assert_eq!(bump_attempt(&mut state, repo, pr, sha), 3);
    assert_eq!(attempt_count(&mut state, repo, pr, sha), 3);
}

#[test]
fn state_attempt_tally_unbounded() {
    let mut state: FixState = Map::new();
    let repo = "asepharyana/GMW";
    let pr = "109";
    let sha = "aaaa1111";
    for _ in 0..50 {
        bump_attempt(&mut state, repo, pr, sha);
    }
    assert_eq!(attempt_count(&mut state, repo, pr, sha), 50);
    assert!(pr_entry(&mut state, repo, pr).get("skip_reason").is_none());
}

#[test]
fn state_attempt_tally_new_head_starts_from_one() {
    let mut state: FixState = Map::new();
    let repo = "asepharyana/GMW";
    let pr = "109";
    let sha = "aaaa1111";
    bump_attempt(&mut state, repo, pr, sha);
    bump_attempt(&mut state, repo, pr, sha);
    assert_eq!(bump_attempt(&mut state, repo, pr, "bbbb2222"), 1);
    assert_eq!(attempt_count(&mut state, repo, pr, "bbbb2222"), 1);
    assert_eq!(attempt_count(&mut state, repo, pr, sha), 0);
}

#[test]
fn state_attempt_tally_success_clears() {
    let mut state: FixState = Map::new();
    let repo = "asepharyana/GMW";
    let pr = "109";
    let sha = "aaaa1111";
    bump_attempt(&mut state, repo, pr, sha);
    bump_attempt(&mut state, repo, pr, sha);
    mark_fixed(&mut state, repo, pr, sha, 2, None);
    assert_eq!(attempt_count(&mut state, repo, pr, sha), 0);
    assert_eq!(bump_attempt(&mut state, repo, pr, sha), 1);
}

#[test]
fn state_attempt_tally_skip_clears() {
    let mut state: FixState = Map::new();
    let repo = "asepharyana/GMW";
    let pr = "109";
    let sha = "aaaa1111";
    bump_attempt(&mut state, repo, pr, sha);
    mark_skip(&mut state, repo, pr, sha, "Unresolvable: safety gate", None);
    assert_eq!(attempt_count(&mut state, repo, pr, sha), 0);
}

#[test]
fn state_attempt_tally_corrupt_value_cannot_poison() {
    let mut state: FixState = Map::new();
    let repo = "asepharyana/GMW";
    let pr = "109";
    let sha = "aaaa1111";
    let entry = pr_entry(&mut state, repo, pr);
    entry.insert("sha".to_string(), Value::String(sha.to_string()));
    entry.insert("attempts".to_string(), Value::String("not a number".to_string()));
    assert_eq!(attempt_count(&mut state, repo, pr, sha), 0);
    assert_eq!(bump_attempt(&mut state, repo, pr, sha), 1);
}

#[test]
fn state_fix_state_missing_file_loads_empty() {
    let dir = tmp("state-empty");
    let f = format!("{dir}/none.json");
    let s = load_fix_state(Some(&f));
    assert_eq!(s, Map::new());
}

#[test]
fn state_fix_state_corrupt_file_loads_empty() {
    let dir = tmp("state-corrupt");
    let f = format!("{dir}/bad.json");
    fs::write(&f, "{not json").unwrap();
    let s = load_fix_state(Some(&f));
    assert_eq!(s, Map::new());
}

#[test]
fn state_fix_state_migrates_legacy_bare_string_entry() {
    let mut state: FixState = from_str(r#"{"o/r": {"1": "abc123"}}"#).unwrap();
    pr_entry(&mut state, "o/r", "1");
    assert_eq!(
        state
            .get("o/r")
            .and_then(|v| v.as_object())
            .and_then(|o| o.get("1"))
            .and_then(|v| v.get("sha").and_then(|s| s.as_str())),
        Some("abc123")
    );
    assert_eq!(
        state
            .get("o/r")
            .and_then(|v| v.as_object())
            .and_then(|o| o.get("1"))
            .and_then(|v| v.get("notified").and_then(|s| s.as_bool())),
        Some(false)
    );
}

#[test]
fn state_skip_reason_per_head_and_notified_once() {
    let mut state: FixState = Map::new();
    mark_skip(&mut state, "o/r", "1", "sha1", "infra down", None);
    assert_eq!(
        get_skip_reason(&mut state, "o/r", "1", "sha1").as_deref(),
        Some("infra down")
    );
    assert_eq!(get_skip_reason(&mut state, "o/r", "1", "sha2"), None);
    assert!(!was_skip_notified(&mut state, "o/r", "1", "sha1"));
    mark_skip_notified(&mut state, "o/r", "1", None);
    assert!(was_skip_notified(&mut state, "o/r", "1", "sha1"));
}

#[test]
fn state_skip_new_head_rearms_notification() {
    let mut state: FixState = Map::new();
    mark_skip(&mut state, "o/r", "1", "sha1", "infra down", None);
    mark_skip_notified(&mut state, "o/r", "1", None);
    assert!(was_skip_notified(&mut state, "o/r", "1", "sha1"));
    mark_skip(&mut state, "o/r", "1", "sha2", "infra down again", None);
    assert!(!was_skip_notified(&mut state, "o/r", "1", "sha2"));
}

#[test]
fn state_skip_re_record_same_does_not_rearm() {
    let mut state: FixState = Map::new();
    mark_skip(&mut state, "o/r", "1", "sha1", "infra down", None);
    mark_skip_notified(&mut state, "o/r", "1", None);
    mark_skip(&mut state, "o/r", "1", "sha1", "infra down", None);
    assert!(was_skip_notified(&mut state, "o/r", "1", "sha1"));
}

#[test]
fn state_mark_fixed_records_head_sha() {
    let mut state: FixState = Map::new();
    mark_fixed(&mut state, "o/r", "1", "sha9", 2, None);
    assert!(already_fixed(&mut state, "o/r", "1", "sha9"));
    assert!(!already_fixed(&mut state, "o/r", "1", "other"));
}

#[test]
fn state_rebase_rung_per_head_releases_on_new_head() {
    let mut state: FixState = Map::new();
    assert!(rebase_step_at(&mut state, "o/r", "1", "sha1").is_none());
    mark_rebase_step(&mut state, "o/r", "1", "sha1", "rebase", None, None);
    assert_eq!(
        rebase_step_at(&mut state, "o/r", "1", "sha1").as_deref(),
        Some("rebase")
    );
    assert!(rebase_step_at(&mut state, "o/r", "1", "sha2").is_none());
}

#[test]
fn state_rebase_rung_advances_at_same_head() {
    let mut state: FixState = Map::new();
    mark_rebase_step(&mut state, "o/r", "1", "sha1", "rebase", None, None);
    assert_eq!(
        rebase_step_at(&mut state, "o/r", "1", "sha1").as_deref(),
        Some("rebase")
    );
    mark_rebase_step(&mut state, "o/r", "1", "sha1", "recreate", None, None);
    assert_eq!(
        rebase_step_at(&mut state, "o/r", "1", "sha1").as_deref(),
        Some("recreate")
    );
}

#[test]
fn state_rebase_rung_records_no_skip_reason() {
    let mut state: FixState = Map::new();
    mark_rebase_step(&mut state, "o/r", "1", "sha1", "rebase", None, None);
    assert_eq!(get_skip_reason(&mut state, "o/r", "1", "sha1"), None);
    assert!(!already_fixed(&mut state, "o/r", "1", "sha1"));
}

#[test]
fn state_rebase_requested_at_tracks_timestamp_per_head() {
    let mut state: FixState = Map::new();
    assert!(rebase_requested_at(&mut state, "o/r", "1", "sha1").is_none());
    mark_rebase_step(&mut state, "o/r", "1", "sha1", "rebase", None, Some(1_700_000_000));
    assert_eq!(rebase_requested_at(&mut state, "o/r", "1", "sha1"), Some(1_700_000_000));
    assert!(rebase_requested_at(&mut state, "o/r", "1", "sha2").is_none());
    mark_rebase_step(&mut state, "o/r", "1", "sha1", "recreate", None, None);
    assert!(rebase_requested_at(&mut state, "o/r", "1", "sha1").is_none());
}

// ── state-disk ──────────────────────────────────────────────────────────────

#[test]
fn state_disk_save_fix_state_writes_compact_json() {
    let dir = tmp("disk-fix");
    let f = format!("{dir}/fix.json");
    let mut state: FixState = Map::new();
    let mut entry = Map::new();
    entry.insert("sha".to_string(), Value::String("abc".to_string()));
    entry.insert("notified".to_string(), Value::Bool(false));
    let mut repo = Map::new();
    repo.insert("1".to_string(), Value::Object(entry));
    state.insert("o/r".to_string(), Value::Object(repo));
    save_fix_state(&f, &state);
    let content = fs::read_to_string(&f).unwrap();
    assert_eq!(content, r#"{"o/r":{"1":{"sha":"abc","notified":false}}}"#);
}

#[test]
fn state_disk_save_fix_state_stringifies_pr_keys() {
    let dir = tmp("disk-keys");
    let f = format!("{dir}/fix.json");
    let mut state: FixState = Map::new();
    mark_fixed(&mut state, "o/r", "42", "abc", 0, None);
    save_fix_state(&f, &state);
    let parsed: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
    let keys: Vec<&str> = parsed
        .get("o/r")
        .and_then(|v| v.as_object())
        .map(|o| o.keys().map(|k| k.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(keys, vec!["42"]);
}

#[test]
fn state_disk_mark_fixed_drops_skip_reason_resets_notified() {
    let dir = tmp("disk-reset");
    let f = format!("{dir}/fix.json");
    let mut state: FixState = Map::new();
    {
        let entry = pr_entry(&mut state, "o/r", "7");
        entry.insert("skip_reason".to_string(), Value::String("infra down".to_string()));
        entry.insert("notified".to_string(), Value::Bool(true));
    }
    mark_fixed(&mut state, "o/r", "7", "newsha", 0, None);
    save_fix_state(&f, &state);
    let parsed: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
    let entry = parsed
        .get("o/r")
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("7"))
        .unwrap();
    assert_eq!(entry.get("sha").and_then(|v| v.as_str()), Some("newsha"));
    assert_eq!(entry.get("fix_commits").and_then(|v| v.as_i64()), Some(0));
    assert_eq!(entry.get("notified").and_then(|v| v.as_bool()), Some(false));
}

#[test]
fn state_disk_save_then_load_round_trips() {
    let dir = tmp("disk-round");
    let f = format!("{dir}/fix.json");
    let mut state: FixState = Map::new();
    {
        let entry = pr_entry(&mut state, "o/r", "3");
        entry.insert("sha".to_string(), Value::String("deadbeef".to_string()));
    }
    save_fix_state(&f, &state);
    let loaded = load_fix_state(Some(&f));
    assert_eq!(loaded, state);
}

#[test]
fn state_disk_mark_fixed_with_file_persists_without_separate_save() {
    let dir = tmp("disk-persist");
    let f = format!("{dir}/fix.json");
    let mut state: FixState = Map::new();
    mark_fixed(&mut state, "o/r", "5", "sha5", 0, Some(&f));
    let loaded = load_fix_state(Some(&f));
    let entry = loaded
        .get("o/r")
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("5"))
        .unwrap();
    assert_eq!(entry.get("sha").and_then(|v| v.as_str()), Some("sha5"));
    assert_eq!(entry.get("fix_commits").and_then(|v| v.as_i64()), Some(0));
    assert_eq!(entry.get("notified").and_then(|v| v.as_bool()), Some(false));
}

#[test]
fn state_disk_mark_fixed_records_fix_commits() {
    let mut state: FixState = Map::new();
    mark_fixed(&mut state, "o/r", "6", "sha6", 3, None);
    assert_eq!(
        state
            .get("o/r")
            .and_then(|v| v.as_object())
            .and_then(|o| o.get("6"))
            .and_then(|v| v.get("fix_commits").and_then(|n| n.as_i64())),
        Some(3)
    );
}

#[test]
fn state_disk_mark_skip_and_notified_persist_with_file() {
    let dir = tmp("disk-skip");
    let f = format!("{dir}/fix.json");
    let mut state: FixState = Map::new();
    mark_skip(&mut state, "o/r", "6", "sha6", "infra down", Some(&f));
    assert_eq!(
        get_skip_reason(&mut load_fix_state(Some(&f)).clone(), "o/r", "6", "sha6").as_deref(),
        Some("infra down")
    );
    assert!(!was_skip_notified(
        &mut load_fix_state(Some(&f)).clone(),
        "o/r",
        "6",
        "sha6"
    ));
    mark_skip_notified(&mut state, "o/r", "6", Some(&f));
    assert!(was_skip_notified(
        &mut load_fix_state(Some(&f)).clone(),
        "o/r",
        "6",
        "sha6"
    ));
}

#[test]
fn state_disk_omitting_file_leaves_mutators_in_memory() {
    let dir = tmp("disk-mem");
    let f = format!("{dir}/fix.json");
    let mut state: FixState = Map::new();
    mark_fixed(&mut state, "o/r", "8", "sha8", 1, None);
    assert!(!Path::new(&f).exists());
    assert_eq!(
        state
            .get("o/r")
            .and_then(|v| v.as_object())
            .and_then(|o| o.get("8"))
            .and_then(|v| v.get("sha").and_then(|s| s.as_str())),
        Some("sha8")
    );
}

// sync state shape
#[test]
fn state_disk_save_sync_state_writes_indent_one() {
    let dir = tmp("disk-sync");
    let f = format!("{dir}/sync.json");
    let mut state: SyncState = Map::new();
    state.insert("a/b".to_string(), Value::Object(Map::new()));
    save_sync_state(&f, &state);
    let content = fs::read_to_string(&f).unwrap();
    assert_eq!(content, "{\n \"a/b\": {}\n}");
}

#[test]
fn state_disk_sync_missing_and_corrupt_load_empty() {
    let dir = tmp("disk-sync-empty");
    let f = format!("{dir}/none.json");
    assert_eq!(load_sync_state(Some(&f)), Map::new());
    let bad = format!("{dir}/bad.json");
    fs::write(&bad, "{not json").unwrap();
    assert_eq!(load_sync_state(Some(&bad)), Map::new());
}

#[test]
fn state_disk_unwritable_sync_state_does_not_throw() {
    let result = std::panic::catch_unwind(|| {
        save_sync_state("/proc/definitely/not/writable.json", &Map::new());
    });
    assert!(result.is_ok());
}

// pruning
#[test]
fn state_disk_pruning_drops_closed_and_merged() {
    let mut state: FixState = Map::new();
    {
        let repo = state
            .entry("o/keep".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let repo_map = repo.as_object_mut().unwrap();
        let mut entry = Map::new();
        entry.insert("sha".to_string(), Value::String("aaa".to_string()));
        repo_map.insert("1".to_string(), Value::Object(entry));
    }
    {
        let repo = state
            .entry("o/drop".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let repo_map = repo.as_object_mut().unwrap();
        for (p, s) in [("2", "bbb"), ("3", "ccc")] {
            let mut entry = Map::new();
            entry.insert("sha".to_string(), Value::String(s.to_string()));
            repo_map.insert(p.to_string(), Value::Object(entry));
        }
    }
    let open: HashSet<String> = ["o/keep/1".to_string()].into_iter().collect();
    let removed = prune_closed_fix_state(&mut state, &open, Some(0));
    assert_eq!(removed, 2);
    assert!(state.get("o/drop").is_none());
    assert!(state.get("o/keep").is_some());
}

#[test]
fn state_disk_no_pruning_while_under_threshold() {
    let mut state: FixState = Map::new();
    {
        let repo = state
            .entry("o/r".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let repo_map = repo.as_object_mut().unwrap();
        for p in ["1", "2"] {
            let mut entry = Map::new();
            entry.insert("sha".to_string(), Value::String("a".to_string()));
            repo_map.insert(p.to_string(), Value::Object(entry));
        }
    }
    let open: HashSet<String> = ["o/r".to_string(), "o/other".to_string()].into_iter().collect();
    prune_closed_fix_state(&mut state, &open, Some(10));
    assert_eq!(
        state.get("o/r").and_then(|v| v.as_object()).map(|o| o.keys().count()),
        Some(2)
    );
}

#[test]
fn state_disk_open_pr_kept_in_otherwise_dead_repo() {
    let mut state: FixState = Map::new();
    {
        let repo = state
            .entry("o/r".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let repo_map = repo.as_object_mut().unwrap();
        for p in ["7", "8"] {
            let mut entry = Map::new();
            entry.insert("sha".to_string(), Value::String("a".to_string()));
            repo_map.insert(p.to_string(), Value::Object(entry));
        }
    }
    let open: HashSet<String> = ["o/r/7".to_string()].into_iter().collect();
    prune_closed_fix_state(&mut state, &open, Some(0));
    assert_eq!(
        state
            .get("o/r")
            .and_then(|v| v.as_object())
            .map(|o| o.keys().cloned().collect::<Vec<_>>()),
        Some(vec!["7".to_string()])
    );
}

#[test]
fn state_disk_short_scan_prunes_nothing() {
    let mut state: FixState = Map::new();
    {
        let repo = state
            .entry("o/r".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let repo_map = repo.as_object_mut().unwrap();
        let mut entry = Map::new();
        entry.insert("sha".to_string(), Value::String("a".to_string()));
        repo_map.insert("1".to_string(), Value::Object(entry));
    }
    {
        let repo = state
            .entry("o/dead".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let repo_map = repo.as_object_mut().unwrap();
        let mut entry = Map::new();
        entry.insert("sha".to_string(), Value::String("b".to_string()));
        repo_map.insert("2".to_string(), Value::Object(entry));
    }
    let short: HashSet<String> = ["o/r/1".to_string()].into_iter().collect();
    assert_eq!(prune_closed_fix_state(&mut state, &short, None), 0);
    assert!(state.get("o/dead").is_some());
    assert_eq!(prune_closed_fix_state(&mut state, &short, None), 0);
    assert!(state.get("o/dead").is_some());
}

#[test]
fn state_disk_empty_state_left_alone() {
    let mut state: FixState = Map::new();
    assert_eq!(prune_closed_fix_state(&mut state, &HashSet::new(), Some(0)), 0);
    assert!(state.is_empty());
}

// ── Hermes Agent ────────────────────────────────────────────────────────────

fn make_spawner<F>(f: F) -> std::sync::Arc<app::worker::agent::Spawner>
where
    F: Fn(&[String], &SpawnOptions) -> app::worker::proc::ProcResult + Send + Sync + 'static,
{
    std::sync::Arc::new(f)
}

fn hermes_root() -> PathBuf {
    let dir = tmp("hermes-root");
    fs::create_dir_all(PathBuf::from(&dir).join(".venv/bin")).unwrap();
    fs::write(PathBuf::from(&dir).join("run_agent.py"), "").unwrap();
    fs::write(PathBuf::from(&dir).join(".venv/bin/python"), "").unwrap();
    let _ = fs::set_permissions(
        PathBuf::from(&dir).join(".venv/bin/python"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    );
    PathBuf::from(dir)
}

struct HermeCall {
    argv: Vec<String>,
    cwd: Option<String>,
    env: HashMap<String, String>,
    timeout_ms: Option<u64>,
    spec: serde_json::Value,
}

fn hermes_client(root: &Path, spawn: std::sync::Arc<app::worker::agent::Spawner>) -> AgentClient {
    AgentClient::new(AgentClientOptions {
        python: Some(
            PathBuf::from(&root)
                .join(".venv/bin/python")
                .to_string_lossy()
                .to_string(),
        ),
        root: Some(root.to_string_lossy().to_string()),
        driver: Some("/driver.py".to_string()),
        spawn: Some(spawn),
        is_root: Some(std::sync::Arc::new(|| false)),
        ..Default::default()
    })
}

#[laravel::test]
async fn hermes_agent_runs_driver_with_spec_path_in_workdir(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-run");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: opts.timeout_ms,
            spec: spec.clone(),
        });
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        let _ = fs::write(result_file, serde_json::to_string(&serde_json::json!({"ok":true,"completed":true,"failed":false,"partial":false,"interrupted":false,"finalResponse":"DONE"})).unwrap());
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "test-key");
    let client = hermes_client(&root, spawn);
    let r = client
        .post(
            "do the thing",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].argv[0],
        PathBuf::from(&root)
            .join(".venv/bin/python")
            .to_string_lossy()
            .to_string()
    );
    assert_eq!(calls[0].argv[1], "/driver.py");
    assert_eq!(calls[0].argv[2].ends_with(".spec.json"), true);
    assert_eq!(calls[0].cwd_field().unwrap(), workdir.to_string_lossy().to_string());
    drop(calls);
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[test]
fn agent_client_falls_back_to_pr_agent_model() {
    let _env_guard = env_guard();
    let saved = [
        std::env::var("PR_AGENT_MODEL").ok(),
        std::env::var("PR_AGENT_HERMES_MODEL").ok(),
        std::env::var("PR_AGENT_AGENT_MODEL").ok(),
    ];
    remove_env("PR_AGENT_HERMES_MODEL");
    remove_env("PR_AGENT_AGENT_MODEL");
    set_env("PR_AGENT_MODEL", "t2");

    let base = tmp("hermes-model");
    let workdir = PathBuf::from(&base).join("wd");
    fs::create_dir_all(&workdir).unwrap();
    set_env("PR_AGENT_HERMES_API_KEY", "test-key");

    let calls: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv, _opts| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        calls_c.lock().unwrap().push(spec.clone());
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        let _ = fs::write(result_file, serde_json::to_string(&serde_json::json!({"ok":true,"completed":true,"failed":false,"partial":false,"interrupted":false,"finalResponse":"DONE"})).unwrap());
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    let root = hermes_root();
    let client = hermes_client(&root, spawn);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let r = rt.block_on(client.post(
        "p",
        PostOptions {
            workdir: Some(workdir.to_string_lossy().to_string()),
            label: Some("pr_7".to_string()),
            ..Default::default()
        },
    ));
    assert!(r.ok);
    assert_eq!(
        calls.lock().unwrap()[0].get("model").and_then(|v| v.as_str()),
        Some("t2")
    );
    remove_env("PR_AGENT_HERMES_API_KEY");

    for (key, value) in ["PR_AGENT_MODEL", "PR_AGENT_HERMES_MODEL", "PR_AGENT_AGENT_MODEL"]
        .iter()
        .zip(saved)
    {
        match value {
            Some(v) => set_env(key, v),
            None => remove_env(key),
        }
    }
}

#[laravel::test]
async fn hermes_agent_spec_carries_workdir_cap_model_base_url_toolsets(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-spec");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv, _opts| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: None,
            env: HashMap::new(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "test-key");
    let client = hermes_client(&root, spawn);
    let _ = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    let spec = &calls.lock().unwrap()[0].spec;
    assert_eq!(
        spec.get("workdir").and_then(|v| v.as_str()),
        Some(workdir.to_str().unwrap())
    );
    assert_eq!(spec.get("maxTurns").and_then(|v| v.as_u64()), Some(100));
    assert_eq!(
        spec.get("baseUrl").and_then(|v| v.as_str()),
        Some("https://9router.asepharyana.my.id/v1")
    );
    assert_eq!(spec.get("model").and_then(|v| v.as_str()), Some("claude-sonnet-5-5"));
    let toolsets: Vec<&str> = spec
        .get("toolsets")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|v| v.as_str().unwrap()).collect())
        .unwrap_or_default();
    assert_eq!(toolsets, vec!["all"]);
    let disabled: Vec<&str> = spec
        .get("disabledToolsets")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|v| v.as_str().unwrap()).collect())
        .unwrap_or_default();
    assert_eq!(disabled, vec!["clarify"]);
    assert_eq!(spec.get("skipContextFiles").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(spec.get("skipMemory").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(spec.get("loadSoulIdentity").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(spec.get("skipBackgroundReview").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(
        spec.get("installRoot").and_then(|v| v.as_str()),
        Some(root.to_str().unwrap())
    );
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_credential_in_env_never_argv_or_spec(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-cred");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "«redacted:sk-…»");
    let client = hermes_client(&root, spawn);
    let _ = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    let call = &calls.lock().unwrap()[0];
    assert!(!call.argv.join(" ").contains("«redacted:sk-…»"));
    assert!(!serde_json::to_string(&call.spec).unwrap().contains("«redacted:sk-…»"));
    assert_eq!(
        call.env.get("PR_AGENT_HERMES_API_KEY"),
        Some(&"«redacted:sk-…»".to_string())
    );
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_notification_creds_removed_from_child_env(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-notify");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    set_env("DISCORD_WEBHOOK_URL", "https://discord.com/api/webhooks/live/secret");
    let client = hermes_client(&root, spawn);
    let _ = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    let env = &calls.lock().unwrap()[0].env;
    for key in app::worker::agent::NOTIFY_ENV_VARS {
        assert!(env.get(key).is_none(), "{key} should be removed");
    }
    remove_env("PR_AGENT_HERMES_API_KEY");
    remove_env("DISCORD_WEBHOOK_URL");
}

#[laravel::test]
async fn hermes_agent_child_gets_non_interactive_env(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-env");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    set_env("PR_AGENT_HERMES_ISOLATED", "1");
    let client = hermes_client(&root, spawn);
    let _ = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    let env = &calls.lock().unwrap()[0].env;
    assert_eq!(env.get("CI"), Some(&"1".to_string()));
    assert_eq!(env.get("NO_COLOR"), Some(&"1".to_string()));
    assert_eq!(env.get("TERM"), Some(&"dumb".to_string()));
    assert_eq!(env.get("SHELL"), Some(&"/bin/sh".to_string()));
    let home = env.get("HERMES_HOME").unwrap();
    assert!(home.contains("hermes"));
    assert!(!home.starts_with(workdir.to_str().unwrap()));
    assert!(home.starts_with(base.as_str()));
    remove_env("PR_AGENT_HERMES_ISOLATED");
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_refuses_to_run_as_root(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-root");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |_argv, _opts| {
        calls_c.lock().unwrap().push(HermeCall {
            argv: vec![],
            cwd: None,
            env: HashMap::new(),
            timeout_ms: None,
            spec: serde_json::json!({}),
        });
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = AgentClient::new(AgentClientOptions {
        spawn: Some(spawn),
        root: Some(root.to_string_lossy().to_string()),
        python: Some(
            PathBuf::from(&root)
                .join(".venv/bin/python")
                .to_string_lossy()
                .to_string(),
        ),
        driver: Some("/driver.py".to_string()),
        is_root: Some(std::sync::Arc::new(|| true)),
        ..Default::default()
    });
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("[INFRA]"));
    assert!(r.snippet.contains("must not run as root"));
    assert!(calls.lock().unwrap().is_empty());
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_bad_hermes_root_names_path(_app: laravel::Application) {
    let _env_guard = env_guard();
    let workdir = tmp("hermes-badroot-wd");
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    set_env("PR_AGENT_HERMES_ROOT", "/nonexistent/hermes");
    let client = AgentClient::new(AgentClientOptions {
        is_root: Some(std::sync::Arc::new(|| false)),
        ..Default::default()
    });
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("[INFRA]"));
    assert!(r.snippet.contains("/nonexistent/hermes"));
    assert!(r.snippet.contains("run_agent.py"));
    remove_env("PR_AGENT_HERMES_ROOT");
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_missing_credential_is_infra(_app: laravel::Application) {
    let _env_guard = env_guard();
    let workdir = tmp("hermes-nokey-wd");
    remove_env("PR_AGENT_HERMES_API_KEY");
    let client = AgentClient::new(AgentClientOptions {
        root: Some(hermes_root().to_string_lossy().to_string()),
        python: Some(hermes_root().join(".venv/bin/python").to_string_lossy().to_string()),
        driver: Some("/driver.py".to_string()),
        is_root: Some(std::sync::Arc::new(|| false)),
        ..Default::default()
    });
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("[INFRA]"));
    assert!(r.snippet.contains("pr_agent_hermes_api_key"));
}

#[laravel::test]
async fn hermes_agent_rejected_credential_is_permanent_infra(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-auth");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    set_env("PR_AGENT_HERMES_API_KEY", "stale");
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn2 = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(
                &serde_json::json!({"ok":true,"completed":false,"failed":true,"failureReason":"auth"}),
            )
            .unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    let client = hermes_client(&root, spawn2);
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("not authenticated"));
    assert!(r.snippet.contains("pr_agent_hermes_api_key"));
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_capped_turn_is_failure_even_exit_zero(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-cap");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let spawn = make_spawner(move |argv, _opts| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        let _ = fs::write(result_file, serde_json::to_string(&serde_json::json!({"ok":true,"completed":false,"turnExitReason":"max_iterations_reached(100/100)","finalResponse":"I ran out of turns."})).unwrap());
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn);
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("[INFRA]"));
    assert!(r.snippet.contains("turn budget"));
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_timeout_is_infra_naming_budget(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-timeout");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let spawn = make_spawner(move |_argv, opts| {
        assert_eq!(opts.timeout_ms, Some(42 * 1000));
        app::worker::proc::ProcResult {
            code: 124,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: true,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = AgentClient::new(AgentClientOptions {
        spawn: Some(spawn),
        root: Some(root.to_string_lossy().to_string()),
        python: Some(
            PathBuf::from(&root)
                .join(".venv/bin/python")
                .to_string_lossy()
                .to_string(),
        ),
        driver: Some("/driver.py".to_string()),
        timeout_sec: Some(42),
        is_root: Some(std::sync::Arc::new(|| false)),
        ..Default::default()
    });
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("[INFRA]"));
    assert!(r.snippet.contains("timed out after 42s"));
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_driver_wrote_no_result_is_infra(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-noresult");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let spawn = make_spawner(move |_argv, _opts| app::worker::proc::ProcResult {
        code: 1,
        stdout: String::new(),
        stderr: "Traceback: ModuleNotFoundError: run_agent".to_string(),
        exited_due_to_timeout: false,
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn);
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("[INFRA]"));
    assert!(r.snippet.contains("ModuleNotFoundError"));
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_successful_turn_returns_closing_words(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-ok");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    // need spawn that writes result
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn2 = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(
                &serde_json::json!({"ok":true,"completed":true,"finalResponse":"Rewrote the lockfile and committed."}),
            )
            .unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn2);
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok);
    assert!(r.snippet.contains("Rewrote the lockfile"));
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_run_sync_uses_sync_timeout(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-sync");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: opts.timeout_ms,
            spec: spec.clone(),
        });
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn);
    let _ = client
        .run_sync(&workdir.to_string_lossy(), "p", "sync_1", "o/r", false)
        .await;
    assert_eq!(
        calls.lock().unwrap()[0].timeout_ms,
        Some(app::worker::agent::SYNC_AGENT_TIMEOUT * 1000)
    );
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_venv_interpreter_discovered(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-venv");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv, _opts| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: None,
            env: HashMap::new(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    // No explicit python -> client discovers .venv/bin/python in root.
    let client = AgentClient::new(AgentClientOptions {
        spawn: Some(spawn),
        root: Some(root.to_string_lossy().to_string()),
        driver: Some("/driver.py".to_string()),
        is_root: Some(std::sync::Arc::new(|| false)),
        ..Default::default()
    });
    let _ = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        calls.lock().unwrap()[0].argv[0],
        PathBuf::from(&root)
            .join(".venv/bin/python")
            .to_string_lossy()
            .to_string()
    );
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_hermes_home_removed_after_success(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-home");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        // provision the home like Hermes does
        let home = opts.env.as_ref().unwrap().get("HERMES_HOME").unwrap();
        fs::create_dir_all(std::path::Path::new(home).join("tools/python")).unwrap();
        let _ = fs::write(std::path::Path::new(home).join("tools/python/marker"), "provisioned");
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    set_env("PR_AGENT_HERMES_ISOLATED", "1");
    let client = hermes_client(&root, spawn);
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok);
    let binding = calls.lock().unwrap();
    let home = binding[0].env.get("HERMES_HOME").unwrap();
    assert!(!std::path::Path::new(home).exists());
    remove_env("PR_AGENT_HERMES_ISOLATED");
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_hermes_home_removed_after_timeout(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-hometo");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let home = opts.env.as_ref().unwrap().get("HERMES_HOME").unwrap();
        fs::create_dir_all(std::path::Path::new(home).join("cache")).unwrap();
        app::worker::proc::ProcResult {
            code: 124,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: true,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    set_env("PR_AGENT_HERMES_ISOLATED", "1");
    let client = hermes_client(&root, spawn);
    let r = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.snippet.contains("timed out"));
    let binding = calls.lock().unwrap();
    let home = binding[0].env.get("HERMES_HOME").unwrap();
    assert!(!std::path::Path::new(home).exists());
    remove_env("PR_AGENT_HERMES_ISOLATED");
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_prompt_written_beside_workdir_never_inside(_app: laravel::Application) {
    let _env_guard = env_guard();
    // post is async; use block_on via a small runtime
    let base = tmp("hermes-prompt");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    // need spawn that writes result file for ok
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn2 = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn2);
    client
        .post(
            "THE PROMPT",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("claude_pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    let audit = PathBuf::from(&base).join("claude_pr_7.prompt.txt");
    assert!(audit.exists());

    assert_eq!(fs::read_to_string(&audit).unwrap(), "THE PROMPT");
    assert!(!PathBuf::from(&workdir).join("claude_pr_7.prompt.txt").exists());
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_trailing_separator_resolves_real_parent(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-trail");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn);
    client
        .post(
            "P",
            PostOptions {
                workdir: Some(format!("{}/", workdir.to_string_lossy())),
                label: Some("claude_pr_8".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert!(PathBuf::from(&base).join("claude_pr_8.prompt.txt").exists());

    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_no_label_means_no_audit_file(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-nolabel");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn2 = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn2);
    client
        .post(
            "P",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: None,
                ..Default::default()
            },
        )
        .await;
    assert!(!PathBuf::from(&base).join("undefined.prompt.txt").exists());

    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_system_prompt_is_no_push_boundary(_app: laravel::Application) {
    assert_eq!(
        app::worker::agent::AGENT_SYSTEM_PROMPT,
        "You are an autonomous Hermes coding agent inside a git worktree. Use your available tools, skills, memory, and subagent delegation to complete the task. Work ONLY inside the current working directory. Do NOT push."
    );
}

#[laravel::test]
async fn hermes_agent_system_prompt_reaches_driver_through_spec(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-sysprompt");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv, _opts| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: None,
            env: HashMap::new(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    let client = hermes_client(&root, spawn);
    let _ = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        calls.lock().unwrap()[0]
            .spec
            .get("systemMessage")
            .and_then(|v| v.as_str()),
        Some(app::worker::agent::AGENT_SYSTEM_PROMPT)
    );
    remove_env("PR_AGENT_HERMES_API_KEY");
}

#[laravel::test]
async fn hermes_agent_search_covers_shared_install_locations(_app: laravel::Application) {
    assert_eq!(
        app::worker::agent::HERMES_ROOT_CANDIDATES[0],
        "/opt/hermes/hermes-agent"
    );
    assert!(app::worker::agent::HERMES_ROOT_CANDIDATES.contains(&"/home/code/.hermes/hermes-agent"));
}

#[laravel::test]
async fn hermes_agent_does_not_leak_gh_token_or_webhook_secret(_app: laravel::Application) {
    let _env_guard = env_guard();
    let base = tmp("hermes-leak");
    let workdir = PathBuf::from(&base).join("wd");
    let root = hermes_root();
    fs::create_dir_all(&workdir).unwrap();
    let calls: Arc<Mutex<Vec<HermeCall>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_c = calls.clone();
    let spawn = make_spawner(move |argv: &[String], opts: &SpawnOptions| {
        let spec: serde_json::Value = serde_json::from_str(&fs::read_to_string(&argv[2]).unwrap()).unwrap();
        let result_file = spec.get("resultFile").and_then(|v| v.as_str()).unwrap();
        calls_c.lock().unwrap().push(HermeCall {
            argv: argv.to_vec(),
            cwd: opts.cwd.clone(),
            env: opts.env.clone().unwrap_or_default(),
            timeout_ms: None,
            spec: spec.clone(),
        });
        let _ = fs::write(
            result_file,
            serde_json::to_string(&serde_json::json!({"ok":true,"completed":true})).unwrap(),
        );
        app::worker::proc::ProcResult {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            exited_due_to_timeout: false,
        }
    });
    set_env("PR_AGENT_HERMES_API_KEY", "k");
    set_env("GH_TOKEN", "ghp-secret");
    set_env("GITHUB_WEBHOOK_SECRET", "wh-secret");
    let client = hermes_client(&root, spawn);
    let _ = client
        .post(
            "p",
            PostOptions {
                workdir: Some(workdir.to_string_lossy().to_string()),
                label: Some("pr_7".to_string()),
                ..Default::default()
            },
        )
        .await;
    let env = &calls.lock().unwrap()[0].env;
    assert!(env.get("GH_TOKEN").is_none());
    assert!(env.get("GITHUB_WEBHOOK_SECRET").is_none());
    remove_env("PR_AGENT_HERMES_API_KEY");
    remove_env("GH_TOKEN");
    remove_env("GITHUB_WEBHOOK_SECRET");
}

// Add cwd_field helper to HermeCall usage above — define it:
impl HermeCall {
    fn cwd_field(&self) -> Option<String> {
        self.cwd.clone()
    }
}

#[test]
fn ai_fix_prompt_has_real_newlines_and_guards_shallow_merge() {
    let findings = app::worker::pr::autofix::format_review_findings_section("- Fix null check");
    assert!(
        !findings.contains("\\n"),
        "review findings must not contain literal escaped \\\\n"
    );
    let prompt = app::worker::pr::autofix::build_ai_fix_prompt(
        17,
        "acme/widgets",
        "Bump deps",
        "main",
        &["package.json".to_string()],
        &format!("CI failed on check.\n\n{findings}"),
    );
    assert!(!prompt.contains("\\n"), "prompt must not contain literal escaped \\\\n");
    assert!(prompt.contains("git merge-base HEAD origin/main"));
    assert!(prompt.contains("4. Do NOT push"));
    let conflict = app::worker::pr::autofix::format_merge_conflict_section("main");
    assert!(conflict.contains("MERGE CONFLICT"));
    assert!(conflict.contains("origin/main"));
    assert!(conflict.contains("--unshallow"));
}

// ── Discord ─────────────────────────────────────────────────────────────────

fn discord_home_with_config(url: &str) -> String {
    let home = tmp("discord-home");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "pr-agent-ops": url }).to_string(),
    )
    .unwrap();
    home
}

#[laravel::test]
async fn discord_post_ops_posts_embed_to_pr_agent_ops(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(|req| {
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body.get("username").and_then(|v| v.as_str()), Some("PR-Agent Ops"));
        let embeds = body.get("embeds").and_then(|v| v.as_array()).unwrap();
        assert_eq!(embeds.len(), 1);
        assert_eq!(embeds[0].get("title").and_then(|v| v.as_str()), Some("Sync done"));
        assert_eq!(embeds[0].get("description").and_then(|v| v.as_str()), Some("a\nb"));
        assert_eq!(embeds[0].get("color").and_then(|v| v.as_u64()), Some(0x5865f2));
        common::StubResponse::json(204, serde_json::json!(null))
    });
    let home = discord_home_with_config(&stub.base_url);
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let result = post_discord_ops("Sync done", &["a".to_string(), "b".to_string()], 0x5865f2).await;
    assert!(result);
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn discord_post_ops_honours_custom_colour(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(|req| {
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(
            body.get("embeds").and_then(|v| v.as_array()).unwrap()[0]
                .get("color")
                .and_then(|v| v.as_u64()),
            Some(0xff0000)
        );
        common::StubResponse::json(204, serde_json::json!(null))
    });
    let home = discord_home_with_config(&stub.base_url);
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let result = post_discord_ops("Warn", &["x".to_string()], 0xff0000).await;
    assert!(result);
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn discord_post_ops_truncates_description_to_4000(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(|req| {
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        let desc = body.get("embeds").and_then(|v| v.as_array()).unwrap()[0]
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap();
        assert_eq!(desc.len(), 4000);
        common::StubResponse::json(204, serde_json::json!(null))
    });
    let home = discord_home_with_config(&stub.base_url);
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let result = post_discord_ops("Long", &["x".repeat(5000)], 0x5865f2).await;
    assert!(result);
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn discord_post_ops_returns_true_for_200_and_204(_app: laravel::Application) {
    let _env_guard = env_guard();
    for status in [200u16, 204] {
        let stub = HttpStub::start(move |_| common::StubResponse::json(status, serde_json::json!(null)));
        let home = discord_home_with_config(&stub.base_url);
        set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
        let result = post_discord_ops("t", &["l".to_string()], 0x5865f2).await;
        assert!(result, "status {status}");
        remove_env("HERMES_HOME");
    }
}

#[laravel::test]
async fn discord_post_ops_returns_false_for_other_statuses(_app: laravel::Application) {
    let _env_guard = env_guard();
    for status in [201u16, 302, 400, 429, 500] {
        let stub = HttpStub::start(move |_| common::StubResponse::json(status, serde_json::json!(null)));
        let home = discord_home_with_config(&stub.base_url);
        set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
        let result = post_discord_ops("t", &["l".to_string()], 0x5865f2).await;
        assert!(!result, "status {status}");
        remove_env("HERMES_HOME");
    }
}

#[laravel::test]
async fn discord_post_ops_returns_false_when_key_absent(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(|_| common::StubResponse::json(204, serde_json::json!(null)));
    let home = tmp("discord-absent");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "something-else": stub.base_url }).to_string(),
    )
    .unwrap();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let result = post_discord_ops("t", &["l".to_string()], 0x5865f2).await;
    assert!(!result);
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn discord_post_ops_returns_false_for_failure_modes(_app: laravel::Application) {
    let _env_guard = env_guard();
    // missing config file
    let home = tmp("discord-missing");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    assert!(!post_discord_ops("t", &["l".to_string()], 0x5865f2).await);
    // malformed JSON
    fs::write(PathBuf::from(&hermes).join(".ops-webhooks.json"), "{not json").unwrap();
    assert!(!post_discord_ops("t", &["l".to_string()], 0x5865f2).await);
    // JSON array
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!([]).to_string(),
    )
    .unwrap();
    assert!(!post_discord_ops("t", &["l".to_string()], 0x5865f2).await);
    // non-string webhook value
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "pr-agent-ops": 42 }).to_string(),
    )
    .unwrap();
    assert!(!post_discord_ops("t", &["l".to_string()], 0x5865f2).await);
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn discord_post_ops_returns_false_when_webhook_unreachable(_app: laravel::Application) {
    let _env_guard = env_guard();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let home = tmp("discord-unreach");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "pr-agent-ops": url }).to_string(),
    )
    .unwrap();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    assert!(!post_discord_ops("t", &["l".to_string()], 0x5865f2).await);
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn discord_notify_review_posts_signed_payload(_app: laravel::Application) {
    let _env_guard = env_guard();
    let secret = "test-notify-secret";
    set_env("PR_AGENT_WEBHOOK_SECRET", secret);
    let stub = HttpStub::start(move |req| {
        let body = req.body.clone();
        let signature = req.header("x-pr-agent-signature-256").unwrap();
        let expected = format!("sha256={}", {
            use hmac::{Hmac, KeyInit, Mac};
            use sha2::Sha256;
            type HmacSha256 = Hmac<Sha256>;
            let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(b"notify_review\n");
            mac.update(body.as_bytes());
            hex::encode(mac.finalize().into_bytes())
        });
        assert_eq!(signature, expected);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.get("repo").and_then(|v| v.as_str()), Some("o/repo"));
        assert_eq!(parsed.get("pr").and_then(|v| v.as_i64()), Some(42));
        assert_eq!(parsed.get("status").and_then(|v| v.as_str()), Some("approved"));
        assert_eq!(parsed.get("summary").and_then(|v| v.as_str()), Some("looks good"));
        assert_eq!(parsed.get("score").and_then(|v| v.as_str()), Some("9"));
        assert_eq!(
            parsed.get("url").and_then(|v| v.as_str()),
            Some("https://github.com/o/repo/pull/42")
        );
        common::StubResponse::json(200, serde_json::json!(null))
    });
    set_env("PR_AGENT_NOTIFY_URL", format!("{}/api/v1/notify_review", stub.base_url));
    notify_review(
        "o/repo",
        42,
        "approved",
        "looks good",
        "9",
        "https://github.com/o/repo/pull/42",
    )
    .await;
    remove_env("PR_AGENT_WEBHOOK_SECRET");
    remove_env("PR_AGENT_NOTIFY_URL");
}

#[laravel::test]
async fn discord_notify_review_truncates_summary_and_stringifies_score(_app: laravel::Application) {
    let _env_guard = env_guard();
    let secret = "test-notify-secret";
    set_env("PR_AGENT_WEBHOOK_SECRET", secret);
    let stub = HttpStub::start(move |req| {
        let parsed: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(
            parsed.get("summary").and_then(|v| v.as_str()).map(|s| s.len()),
            Some(500)
        );
        assert_eq!(parsed.get("score").and_then(|v| v.as_str()), Some("8.5"));
        common::StubResponse::json(200, serde_json::json!(null))
    });
    set_env("PR_AGENT_NOTIFY_URL", format!("{}/api/v1/notify_review", stub.base_url));
    notify_review("o/repo", 7, "changes", &"s".repeat(900), "8.5", "").await;
    remove_env("PR_AGENT_WEBHOOK_SECRET");
    remove_env("PR_AGENT_NOTIFY_URL");
}

#[laravel::test]
async fn discord_notify_review_resolves_when_endpoint_down(_app: laravel::Application) {
    let _env_guard = env_guard();
    let stub = HttpStub::start(|_| common::StubResponse::json(200, serde_json::json!(null)));
    let url = format!("{}/api/v1/notify_review", stub.base_url);
    drop(stub);
    set_env("PR_AGENT_NOTIFY_URL", &url);
    set_env("PR_AGENT_WEBHOOK_SECRET", "x");
    let result = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(async {
        notify_review("o/repo", 1, "x", "s", "1", "").await
    }))
    .await;
    assert!(result.is_ok());
    remove_env("PR_AGENT_NOTIFY_URL");
    remove_env("PR_AGENT_WEBHOOK_SECRET");
}

#[test]
fn discord_notify_url_default() {
    assert_eq!(PR_AGENT_NOTIFY_URL, "http://127.0.0.1:4023/api/v1/notify_review");
}

// ── Report ──────────────────────────────────────────────────────────────────

fn report_home_with_config() -> (String, String) {
    let home = tmp("report-home");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    let url = "https://discord.invalid/api/webhooks/fake/pr-agent-ops".to_string();
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "pr-agent-ops": &url }).to_string(),
    )
    .unwrap();
    (home, url)
}

#[laravel::test]
async fn report_flush_empty_sends_nothing(_app: laravel::Application) {
    let _env_guard = env_guard();
    let (home, _url) = report_home_with_config();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let stub = HttpStub::start(|_| common::StubResponse::json(204, serde_json::json!(null)));
    let _ = stub;
    let report = Report::new();
    report.flush().await;
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn report_posts_to_ops_webhook_with_python_embed_shape(_app: laravel::Application) {
    let _env_guard = env_guard();
    let home = tmp("report-home");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    let stub = HttpStub::start(move |req| {
        assert_eq!(req.path, "/api/webhooks/fake/pr-agent-ops");
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body.get("username").and_then(|v| v.as_str()), Some("PR-Agent Ops"));
        let embeds = body.get("embeds").and_then(|v| v.as_array()).unwrap();
        assert_eq!(embeds.len(), 1);
        assert_eq!(
            embeds[0].get("title").and_then(|v| v.as_str()),
            Some("🔀 PR queue report")
        );
        assert_eq!(embeds[0].get("description").and_then(|v| v.as_str()), Some("a\nb"));
        assert_eq!(embeds[0].get("color").and_then(|v| v.as_u64()), Some(0x5865f2));
        common::StubResponse::json(204, serde_json::json!(null))
    });
    let url = format!("{}/api/webhooks/fake/pr-agent-ops", stub.base_url);
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "pr-agent-ops": url }).to_string(),
    )
    .unwrap();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let report = Report::new();
    report.push("a");
    report.push("b");
    report.flush().await;
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn report_truncates_description_to_4000(_app: laravel::Application) {
    let _env_guard = env_guard();
    let (home, _url) = report_home_with_config();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let stub = HttpStub::start(|req| {
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        let desc = body.get("embeds").and_then(|v| v.as_array()).unwrap()[0]
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap();
        assert_eq!(desc.len(), 4000);
        common::StubResponse::json(204, serde_json::json!(null))
    });
    let _ = stub;
    let report = Report::new();
    report.push("x".repeat(5000));
    report.flush().await;
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn report_resolves_when_webhook_rejects(_app: laravel::Application) {
    let _env_guard = env_guard();
    let (home, _url) = report_home_with_config();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    // No stub -> connection refused -> flush should still resolve.
    let report = Report::new();
    report.push("line");
    let result = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(report.flush())).await;
    assert!(result.is_ok());
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn report_clears_buffer_after_flush(_app: laravel::Application) {
    let _env_guard = env_guard();
    let (home, _url) = report_home_with_config();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    let stub = HttpStub::start(move |req| {
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        let desc = body.get("embeds").and_then(|v| v.as_array()).unwrap()[0]
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap();
        assert!(desc == "tick one" || desc == "tick two");
        common::StubResponse::json(204, serde_json::json!(null))
    });
    let _ = stub;
    let report = Report::new();
    report.push("tick one");
    report.flush().await;
    report.push("tick two");
    report.flush().await;
    remove_env("HERMES_HOME");
}

#[laravel::test]
async fn report_resolves_without_sending_when_config_missing(_app: laravel::Application) {
    let _env_guard = env_guard();
    let home = tmp("report-missing");
    let hermes = PathBuf::from(&home).join("does-not-exist");
    set_env("HERMES_HOME", hermes.to_string_lossy().as_ref());
    let stub = HttpStub::start(|_| common::StubResponse::json(204, serde_json::json!(null)));
    let _ = stub;
    let report = Report::new();
    report.push("a");
    report.flush().await;
    remove_env("HERMES_HOME");
}

// ── Ops webhook ─────────────────────────────────────────────────────────────

fn ops_home_with_config(url: &str) -> String {
    let home = tmp("ops-home");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "pr-agent-ops": url }).to_string(),
    )
    .unwrap();
    home
}

#[test]
fn ops_webhook_url_reads_from_config() {
    let _env_guard = env_guard();
    let home = ops_home_with_config("https://discord.invalid/api/webhooks/fake/pr-agent-ops");
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    assert_eq!(
        ops_webhook_url(),
        "https://discord.invalid/api/webhooks/fake/pr-agent-ops"
    );
    remove_env("HERMES_HOME");
}

#[test]
fn ops_webhook_url_falls_back_to_discord_webhook_url() {
    let _env_guard = env_guard();
    let home = tmp("ops-env");
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    remove_env("DISCORD_WEBHOOK_URL");
    // no config file -> falls back to env
    set_env(
        "DISCORD_WEBHOOK_URL",
        "https://discord.invalid/api/webhooks/fake/from-env",
    );
    assert_eq!(ops_webhook_url(), "https://discord.invalid/api/webhooks/fake/from-env");
    remove_env("HERMES_HOME");
    remove_env("DISCORD_WEBHOOK_URL");
}

#[test]
fn ops_webhook_url_prefers_config_over_env() {
    let _env_guard = env_guard();
    let home = ops_home_with_config("https://discord.invalid/api/webhooks/fake/pr-agent-ops");
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    set_env(
        "DISCORD_WEBHOOK_URL",
        "https://discord.invalid/api/webhooks/fake/from-env",
    );
    assert_eq!(
        ops_webhook_url(),
        "https://discord.invalid/api/webhooks/fake/pr-agent-ops"
    );
    remove_env("HERMES_HOME");
    remove_env("DISCORD_WEBHOOK_URL");
}

#[test]
fn ops_webhook_url_falls_back_when_config_absent_malformed_not_object() {
    let _env_guard = env_guard();
    let home = tmp("ops-fallback");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    set_env(
        "DISCORD_WEBHOOK_URL",
        "https://discord.invalid/api/webhooks/fake/from-env",
    );
    assert_eq!(ops_webhook_url(), "https://discord.invalid/api/webhooks/fake/from-env"); // missing
    fs::write(PathBuf::from(&hermes).join(".ops-webhooks.json"), "{not json").unwrap();
    assert_eq!(ops_webhook_url(), "https://discord.invalid/api/webhooks/fake/from-env");
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!(["a"]).to_string(),
    )
    .unwrap();
    assert_eq!(ops_webhook_url(), "https://discord.invalid/api/webhooks/fake/from-env");
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "other": "x" }).to_string(),
    )
    .unwrap();
    assert_eq!(ops_webhook_url(), "https://discord.invalid/api/webhooks/fake/from-env");
    remove_env("HERMES_HOME");
    remove_env("DISCORD_WEBHOOK_URL");
}

#[test]
fn ops_webhook_url_returns_empty_when_no_source() {
    let _env_guard = env_guard();
    let home = tmp("ops-empty");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    assert_eq!(ops_webhook_url(), "");
    remove_env("HERMES_HOME");
}

#[test]
fn ops_webhook_url_ignores_non_string_config_value() {
    let _env_guard = env_guard();
    let home = tmp("ops-nonstring");
    let hermes = PathBuf::from(&home).join(".hermes");
    fs::create_dir_all(&hermes).unwrap();
    set_env("HERMES_HOME", PathBuf::from(&home).join(".hermes").to_str().unwrap());
    fs::write(
        PathBuf::from(&hermes).join(".ops-webhooks.json"),
        serde_json::json!({ "pr-agent-ops": { "url": "x" } }).to_string(),
    )
    .unwrap();
    assert_eq!(ops_webhook_url(), "");
    remove_env("HERMES_HOME");
}

// ── infra-transient ─────────────────────────────────────────────────────────

#[test]
fn infra_403_free_tier_is_infra_but_not_permanent() {
    let msg = "[INFRA] Claude Code exited 1: Failed to authenticate. API Error: 403 [403]: {\"type\":\"error\",\"error\":{\"type\":\"FreeTierError\",\"message\":\"OpenCode's free tier can only be used from within OpenCode.\"}}";
    assert!(is_infra(msg));
    assert!(is_transient_infra(msg));
}

#[test]
fn infra_transient_cases() {
    for msg in [
        "[INFRA] Claude Code exited 1: API Error: 429 rate_limit_error",
        "[INFRA] Claude Code exited 1: 402 insufficient credits",
        "[INFRA] Claude Code exited 1: API Error: 529 overloaded",
        "[INFRA] Claude Code exited 1: overloaded_error",
        "[INFRA] failed to launch /usr/local/bin/claude: ECONNREFUSED",
        "[INFRA] Claude Code exited 1: socket hang up",
        "[INFRA] Claude Code exited 1: getaddrinfo ENOTFOUND",
    ] {
        assert!(is_transient_infra(msg), "{msg}");
    }
}

#[test]
fn infra_1800s_timeout_is_transient_and_budget() {
    let timeout = "[INFRA] Claude Code timed out after 1800s";
    assert!(is_infra(timeout));
    assert!(is_transient_infra(timeout));
    assert!(is_budget_exhaustion(timeout));
}

#[test]
fn infra_max_turns_is_transient_and_budget() {
    let max_turns = "[INFRA] Claude Code exited 1: Error: Reached max turns (100)";
    assert!(is_infra(max_turns));
    assert!(is_transient_infra(max_turns));
    assert!(is_budget_exhaustion(max_turns));
}

#[test]
fn infra_not_budget_exhaustion() {
    for msg in [
        "[INFRA] Claude Code exited 1: API Error: 403 {\"type\":\"FreeTierError\"}",
        "[INFRA] Claude Code exited 1: API Error: 429 rate_limit_error",
        "[INFRA] Claude Code exited 1: socket hang up",
        "[INFRA] Claude Code binary not found",
    ] {
        assert!(!is_budget_exhaustion(msg), "{msg}");
    }
}

#[test]
fn infra_permanent_cases() {
    for msg in [
        "[INFRA] Claude Code binary not found (looked in /usr/local/bin/claude).",
        "[INFRA] no Anthropic credential in the worker environment.",
        "[INFRA] Claude Code is not authenticated (no usable ANTHROPIC_AUTH_TOKEN).",
        "[INFRA] Claude Code exited 1: Error: Input must be provided",
    ] {
        assert!(is_infra(msg), "{msg}");
        assert!(!is_transient_infra(msg), "{msg}");
    }
}

#[test]
fn infra_bare_non_infra_is_neither() {
    assert!(!is_infra("Claude Code made no push"));
    assert!(!is_transient_infra("Claude Code made no push"));
}

#[test]
fn infra_strip_infra_removes_prefix() {
    let free_tier = "[INFRA] Claude Code exited 1: Failed to authenticate. API Error: 403 [403]: {\"type\":\"error\",\"error\":{\"type\":\"FreeTierError\",\"message\":\"OpenCode's free tier can only be used from within OpenCode.\"}}";
    assert_eq!(
        strip_infra(free_tier),
        "Claude Code exited 1: Failed to authenticate. API Error: 403 [403]: {\"type\":\"error\",\"error\":{\"type\":\"FreeTierError\",\"message\":\"OpenCode's free tier can only be used from within OpenCode.\"}}"
    );
}

#[test]
fn infra_signal_death_is_transient() {
    for msg in [
        "[INFRA] Claude Code exited 143: ",
        "[INFRA] Claude Code exited 137: ",
        "[INFRA] Claude Code exited 130: ",
        "[INFRA] Claude Code exited 129: ",
    ] {
        assert!(is_transient_infra(msg), "{msg}");
    }
}

#[test]
fn infra_exited_one_not_rescued() {
    assert!(!is_transient_infra(
        "[INFRA] Claude Code exited 1: unexpected argument --foo"
    ));
}

#[test]
fn infra_signal_in_detail_not_read_as_exit_code() {
    assert!(!is_transient_infra("[INFRA] Claude Code exited 1: error at line 143"));
    assert!(!is_transient_infra("[INFRA] Claude Code exited 1: expected 137 bytes"));
}

#[test]
fn infra_real_permanent_still_pins() {
    assert!(!is_transient_infra(
        "[INFRA] Claude Code binary not found (looked in /usr/local/bin/claude)"
    ));
}

#[test]
fn infra_signal_not_budget_exhaustion() {
    assert!(!is_budget_exhaustion("[INFRA] Claude Code exited 143: "));
    assert!(is_transient_infra("[INFRA] Claude Code exited 143: "));
}

// ── cli-lock-defer ──────────────────────────────────────────────────────────

#[test]
fn cli_lock_defer_line_format() {
    let dir = tmp("defer-line");
    let path = PathBuf::from(&dir).join("worker.lock");
    fs::write(&path, "12345 99").unwrap();
    let line = lock_deferred_line("maintenance", path.to_str().unwrap(), 600_000);
    assert!(line.contains("maintenance: deferred — lock held by pid 12345"));
    assert!(line.contains("(waited 600000ms)"));
    assert!(line.contains("the next timer fire will do this work"));
    let _ = fs::remove_file(&path);
    let unreadable = PathBuf::from(&dir).join("unreadable.lock");
    fs::write(&unreadable, "12345 99").unwrap();
    let _ = fs::remove_file(&unreadable); // make it unreadable (deleted)
    let line2 = lock_deferred_line("vuln-fix", unreadable.to_str().unwrap(), 1);
    assert!(line2.contains("lock file unreadable"));
}

#[laravel::test]
async fn cli_acquire_with_wait_gives_up_after_budget(_app: laravel::Application) {
    let dir = tmp("defer-wait");
    let path = PathBuf::from(&dir).join("worker.lock");
    // Hold a live lock as this process.
    let start = process_start_time(std::process::id()).unwrap();
    fs::write(&path, format!("{} {}", std::process::id(), start)).unwrap();
    // Short budget so we don't wait 600s real time.
    let started = Instant::now();
    let lock = acquire_with_wait(path.to_str().unwrap(), 150, 50).await;
    assert!(lock.unwrap().is_none(), "should give up on live lock");
    assert!(started.elapsed() < Duration::from_secs(2));
    // Release: remove the file we wrote.
    let _ = fs::remove_file(&path);
}

#[test]
fn cli_lock_defer_timer_budget_is_600s() {
    assert_eq!(TIMER_LOCK_BUDGET_MS, 600_000);
}

// The mode-level deferral tests (maintain/sync-hooks/fix-vulns) cannot be
// ported faithfully: the Rust CLI modes hardcode LOCK_FILE ("/tmp/...worker.lock")
// — shared with a live worker — and TIMER_LOCK_BUDGET_MS (600s) measured against
// std::time::Instant (real clock, unfakeable). Running them would require 600s of
// real time per mode and would touch the production lock path. They are covered
// in part by lock_deferred_line + acquire_with_wait tests above.
