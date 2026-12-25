// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code / test fixtures use untyped JSON
/*
 * PR-Agent trigger + review-comment detection — port of
 * `scripts/pr-queue-worker.py` lines 320-330 (`find_review_comment`),
 * 333-348 (`find_trivial_noreview_marker`) and 410-453
 * (`trigger_pr_agent_review`), plus `BOT_LOGIN` from line 64.
 *
 * THE PR-AGENT TRIGGER IS THE INTERESTING PART. PR-Agent normally learns about
 * a PR from a GitHub webhook. Here the worker is the one that notices the PR
 * (it polls), so it has to FABRICATE the webhook itself: build a synthetic
 * `pull_request` event body, sign it with the shared secret exactly as GitHub
 * would, and POST it to the server. The server is a real HMAC-verifying
 * endpoint, so a wrong signature is a 403.
 *
 * WHY THE PAYLOAD MUST BE COMPLETE: PR-Agent's `_check_pull_request_event`
 * requires `pull_request.url`. Without it the server returns HTTP 200 and then
 * rejects the event internally — and NO REVIEW RUNS. The failure is silent:
 * the worker would report "triggered (HTTP 200)" every five minutes forever.
 *
 * The signature is computed over the EXACT bytes that are sent. The payload is
 * serialised ONCE, that string is both signed and POSTed, and no re-serialisation
 * happens anywhere between the two.
 */

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use serde_json::{Value, json};

use crate::worker::deps::WorkerDeps;
use crate::worker::github::{GitHubApi, RequestOpts};

/** Python `BOT_LOGIN` (line 64). */
pub const BOT_LOGIN: &str = "mytheclipsebotreview";

/** Python `WEBHOOK_SECRET` default (line 61) — empty, never a real secret. */
pub const DEFAULT_WEBHOOK_SECRET: &str = "";
/** Python `PR_AGENT_WEBHOOK_URL` default (line 62). */
pub const DEFAULT_WEBHOOK_URL: &str = "https://pr-agent.asepharyana.my.id/api/v1/github_webhooks";
/** Python `httpx.Client(timeout=30)` (line 446) for the webhook POST. */
const WEBHOOK_TIMEOUT_MS: u64 = 30_000;

/** Python's return: an int status, or `f"error: {e}"` (line 453). */
pub enum TriggerResult {
    Status(u16),
    Error(String),
}

fn login_of(c: &Value) -> String {
    c.get("user")
        .and_then(|u| u.as_object())
        .and_then(|o| o.get("login").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

fn body_of(c: &Value) -> String {
    c.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string()
}

const COMMENT_PAGE_SIZE: u32 = 100;
const MAX_COMMENT_PAGES: u32 = 30;

async fn list_all_comments(api: &GitHubApi, token: &str, repo: &str, pr: i64) -> Vec<Value> {
    let mut all: Vec<Value> = Vec::new();
    for page in 1..=MAX_COMMENT_PAGES {
        let res = api
            .request(
                "GET",
                &format!("/repos/{repo}/issues/{pr}/comments?per_page={COMMENT_PAGE_SIZE}&page={page}"),
                RequestOpts {
                    token: Some(token.to_string()),
                    json: None,
                    retries: None,
                },
            )
            .await;
        let Some(data) = res.data.as_array() else {
            break;
        };
        all.extend(data.iter().cloned());
        if (data.len() as u32) < COMMENT_PAGE_SIZE {
            break;
        }
    }
    all
}

/**
 * The commit a review comment claims to have reviewed, or null.
 *
 * The publisher writes `#### (Review updated until commit <sha>)` right under the
 * guide header. A commit URL is accepted too. A `Describe updated until commit …`
 * marker matches as well — only the SHA is load-bearing.
 */
const REVIEW_HEADER_RE: &str = r"(?i)#{2,4}\s*\(\s*(?:[A-Za-z]+\s+)?updated until commit\s+([^)\s]+)\s*\)";
const SHA_TAIL_RE: &str = r"(?i)([0-9a-f]{7,40})\s*$";

static REVIEW_HEADER: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(REVIEW_HEADER_RE).unwrap());
static SHA_TAIL: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(SHA_TAIL_RE).unwrap());
static NO_SUGGESTIONS_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)No (?:code )?suggestions found").unwrap());

pub fn review_head_sha_of(body: &str) -> Option<String> {
    let marker = REVIEW_HEADER.captures(body)?;
    let raw = marker.get(1).map(|m| m.as_str()).unwrap_or("");
    // A commit URL is accepted; cut anything after `?`/`#`.
    let value = raw.split(|c| c == '?' || c == '#').next().unwrap_or("");
    let tail = SHA_TAIL.captures(value)?;
    Some(tail.get(1).map(|m| m.as_str().to_lowercase()).unwrap_or_default())
}

/**
 * Does the recorded SHA name the same commit as `headSha`?
 *
 * Prefix comparison in BOTH directions: GitHub shortens SHAs in prose (7-12
 * characters) while the API reports 40. A mismatch of fewer than 7 characters
 * is not treated as a match.
 */
fn sha_names_commit(recorded: &str, head_sha: &str) -> bool {
    let a = recorded.to_lowercase();
    let b = head_sha.to_lowercase();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let (shorter, longer) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    shorter.len() >= 7 && longer.starts_with(shorter)
}

/**
 * The bot's review body for `pr` AT `headSha`, or null. Python lines 320-330,
 * hardened: scan forward, do not stop at the first matching author.
 */
pub async fn find_review_comment(api: &GitHubApi, token: &str, repo: &str, pr: i64, head_sha: &str) -> Option<String> {
    let comments = list_all_comments(api, token, repo, pr).await;
    let mut found: Option<String> = None;
    let bot_login = format!("{}[bot]", BOT_LOGIN);
    for c in comments {
        if login_of(&c).to_lowercase() != bot_login {
            continue;
        }
        let body = body_of(&c);
        if !body.contains("PR Reviewer Guide") {
            continue;
        }
        let reviewed = match review_head_sha_of(&body) {
            Some(r) => r,
            None => continue,
        };
        if !sha_names_commit(&reviewed, head_sha) {
            continue;
        }
        found = Some(body);
    }
    found
}

/**
 * Python `find_trivial_noreview_marker` (lines 333-348).
 */
pub async fn find_trivial_no_review_marker(api: &GitHubApi, token: &str, repo: &str, pr: i64) -> bool {
    let comments = list_all_comments(api, token, repo, pr).await;
    let bot_login = format!("{}[bot]", BOT_LOGIN);
    for c in comments {
        if login_of(&c).to_lowercase() != bot_login {
            continue;
        }
        let body = body_of(&c);
        if body.contains("PR Code Suggestions") && NO_SUGGESTIONS_RE.is_match(&body) {
            return true;
        }
    }
    false
}

const INSTALL_PAGE_SIZE: u32 = 100;
const MAX_INSTALL_PAGES: u32 = 20;

/**
 * Best-effort installation id for `repo` — Python lines 418-430.
 *
 * Walks every installation's repository list looking for the repo. Any failure
 * here means id 0, and the webhook is still sent.
 */
async fn resolve_install_id(api: &GitHubApi, repo: &str) -> i64 {
    for page in 1..=MAX_INSTALL_PAGES {
        let res = api
            .request(
                "GET",
                &format!("/app/installations?per_page={INSTALL_PAGE_SIZE}&page={page}"),
                RequestOpts {
                    token: None,
                    json: None,
                    retries: None,
                },
            )
            .await;
        let Some(installs) = res.data.as_array() else {
            return 0;
        };
        if installs.is_empty() {
            break;
        }
        for inst in installs {
            let id = inst.get("id").and_then(|v| v.as_i64());
            let Some(id) = id else {
                continue;
            };
            if !crate::support::owner_scope::installation_allowed(inst) {
                continue;
            }
            let token = api.installation_token(id).await;
            let mut seen = 0;
            for rp in 1..=MAX_INSTALL_PAGES {
                let res = api
                    .request(
                        "GET",
                        &format!("/installation/repositories?per_page={INSTALL_PAGE_SIZE}&page={rp}"),
                        RequestOpts {
                            token: Some(token.clone()),
                            json: None,
                            retries: None,
                        },
                    )
                    .await;
                let empty_map = serde_json::Map::new();
                let body = res.data.as_object().unwrap_or(&empty_map);
                let list = body
                    .get("repositories")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                if list.is_empty() {
                    break;
                }
                seen += list.len();
                let fulls: Vec<&str> = list
                    .iter()
                    .filter_map(|r| r.get("full_name").and_then(|v| v.as_str()))
                    .collect();
                if fulls.iter().any(|f| *f == repo) {
                    return id;
                }
                let total = body.get("total_count").and_then(|v| v.as_i64()).unwrap_or(0);
                if total > 0 {
                    if (seen as i64) >= total {
                        break;
                    }
                } else if (list.len() as u32) < INSTALL_PAGE_SIZE {
                    break;
                }
            }
        }
        if (installs.len() as u32) < INSTALL_PAGE_SIZE {
            break;
        }
    }
    0
}

/**
 * Python `trigger_pr_agent_review(repo_full, pr_num, title, head_sha, head_ref,
 * base_ref)` (lines 410-453).
 *
 * Returns the HTTP status number, or `error: <message>` if the POST itself
 * failed (line 453).
 */
pub async fn trigger_review(
    deps: &WorkerDeps,
    repo: &str,
    pr: i64,
    title: &str,
    head_sha: &str,
    head_ref: &str,
    base_ref: &str,
) -> TriggerResult {
    let install_id = resolve_install_id(&deps.api, repo).await;

    // Key order is the Python's (lines 431-443).
    let payload = json!({
        "action": "opened",
        "number": pr,
        "sender": { "login": "mytheclipsebotreview", "id": 0, "type": "Bot" },
        "installation": { "id": install_id },
        "pull_request": {
            "url": format!("https://api.github.com/repos/{repo}/pulls/{pr}"),
            "number": pr,
            "title": title,
            "state": "open",
            "draft": false,
            "labels": [],
            "head": { "sha": head_sha, "ref": head_ref },
            "base": { "ref": base_ref, "repo": { "full_name": repo } },
        },
        "repository": { "full_name": repo },
    });
    // Serialise ONCE; sign and POST the SAME string.
    let payload_str = serde_json::to_string(&payload).unwrap();

    let secret = deps.webhook_secret.as_str();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(payload_str.as_bytes());
    let signature = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let url = deps.webhook_url.as_str();
    let res = laravel_http_post(url, &payload_str, &signature, now_sec, pr).await;
    match res {
        Ok(status) => TriggerResult::Status(status),
        Err(e) => TriggerResult::Error(format!("error: {e}")),
    }
}

async fn laravel_http_post(url: &str, body: &str, signature: &str, now_sec: u64, pr: i64) -> Result<u16, String> {
    let res = laravel::http::client::post(url.to_string())
        .header("Content-Type", "application/json")
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", signature.to_string())
        .header("x-github-delivery", format!("cron-{now_sec}-{pr}"))
        .timeout(std::time::Duration::from_millis(WEBHOOK_TIMEOUT_MS))
        .body(body.to_string(), "application/json")
        .await;
    match res {
        Ok(response) => Ok(response.status().as_u16()),
        Err(err) => Err(err.to_string()),
    }
}
