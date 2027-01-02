use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use chrono::{DateTime, Utc};
use rand::RngExt;
use ring::rand::SystemRandom;
use ring::signature::RSA_PKCS1_SHA256;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::PrAgentConfig;
use crate::review::diff::{EditType, FilePatchInfo, is_generated_or_invalid_file};

const REFRESH_MARGIN_MS: i64 = 60_000;
const LIST_PAGE_SIZE: usize = 100;
const MAX_LIST_PAGES: usize = 30;
const MAX_FILES_ALLOWED_FULL: usize = 50;

#[derive(Debug, Clone)]
pub struct PullRequestData {
    pub number: i32,
    pub title: String,
    pub body: String,
    pub state: String,
    pub merged: bool,
    pub head_ref: String,
    pub head_sha: String,
    pub head_repo_name: Option<String>,
    pub head_repo_owner: Option<String>,
    pub base_ref: String,
    pub base_sha: String,
    pub html_url: String,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
}

impl PullRequestData {
    pub fn is_open(&self) -> bool {
        self.state == "open" && !self.merged
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiReadiness {
    /// PR is closed or merged — do not review.
    Closed,
    /// Active CI check runs or commit statuses are still running / pending.
    Pending(String),
    /// No check runs or commit statuses exist yet, but `.github/workflows`
    /// at `head_sha` has at least one PR-triggered workflow.
    AwaitingStart { head_sha: String },
    /// Either all CI checks completed (passed or failed) and commit status
    /// is non-pending, or no CI is configured for this PR.
    Ready { summary: String },
}

#[derive(Debug, Clone)]
pub struct GhComment {
    pub app_id: Option<i64>,
    pub id: i64,
    pub body: String,
    pub html_url: String,
    pub created_at: String,
}

pub fn build_large_diff(_filename: &str, base_content: &str, head_content: &str) -> String {
    if base_content.is_empty() && head_content.is_empty() {
        return String::new();
    }
    if base_content == head_content {
        return String::new();
    }
    let base_lines: Vec<&str> = base_content.split('\n').collect();
    let head_lines: Vec<&str> = head_content.split('\n').collect();
    if base_content.is_empty() {
        return format!(
            "@@ -0,0 +1,{} @@\n{}",
            head_lines.len(),
            head_lines
                .iter()
                .map(|l| format!("+{l}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    if head_content.is_empty() {
        return format!(
            "@@ -1,{} +0,0 @@\n{}",
            base_lines.len(),
            base_lines
                .iter()
                .map(|l| format!("-{l}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let body = base_lines
        .iter()
        .map(|l| format!("-{l}"))
        .chain(head_lines.iter().map(|l| format!("+{l}")))
        .collect::<Vec<_>>()
        .join("\n");
    format!("@@ -1,{} +1,{} @@\n{body}", base_lines.len(), head_lines.len())
}

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

struct RawResponse {
    status: u16,
    text: String,
    rate_limited: bool,
    retry_after: Option<String>,
}

/// GitHub App auth: mints app JWTs and caches installation tokens.
pub struct AppAuthClient<'a> {
    cfg: &'a PrAgentConfig,
    private_key_pem: String,
    app_jwt: Mutex<Option<(String, i64)>>,
    tokens: Mutex<HashMap<String, (String, i64)>>,
}

impl<'a> AppAuthClient<'a> {
    pub fn new(cfg: &'a PrAgentConfig, private_key_pem: &str) -> Self {
        Self {
            cfg,
            private_key_pem: private_key_pem.to_string(),
            app_jwt: Mutex::new(None),
            tokens: Mutex::new(HashMap::new()),
        }
    }

    fn app_jwt(&self) -> Result<String, String> {
        let now = Utc::now().timestamp();
        if let Some((token, exp)) = self.app_jwt.lock().unwrap().clone()
            && now < exp - 60
        {
            return Ok(token);
        }
        if self.private_key_pem.trim().is_empty() {
            return Err("GitHub App private key is required".to_string());
        }
        let header = base64url(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = base64url(
            format!(
                r#"{{"iat":{},"exp":{},"iss":"{}"}}"#,
                now - 60,
                now + 600,
                self.cfg.github_app_id
            )
            .as_bytes(),
        );
        let signing_input = format!("{header}.{payload}");
        let key = crate::support::crypto::rsa_key_pair_from_pem(&self.private_key_pem)?;
        let rng = SystemRandom::new();
        let mut signature = vec![0u8; key.public().modulus_len()];
        key.sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut signature)
            .map_err(|err| format!("could not sign GitHub App JWT: {err}"))?;
        let token = format!("{signing_input}.{}", base64url(&signature));
        *self.app_jwt.lock().unwrap() = Some((token.clone(), now + 540));
        Ok(token)
    }

    async fn request_once(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<RawResponse, String> {
        let mut request = match method {
            "GET" => laravel::http::client::get(url),
            "POST" => laravel::http::client::post(url),
            "PUT" => laravel::http::client::put(url),
            "PATCH" => laravel::http::client::patch(url),
            "DELETE" => laravel::http::client::delete(url),
            other => return Err(format!("unsupported HTTP method {other}")),
        };
        request = request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .timeout(Duration::from_secs(20));
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(body) = body {
            request = request.json(body.clone());
        }
        let response = request.await.map_err(|err| format!("GitHub request failed: {err}"))?;
        let status = response.status().as_u16();
        let remaining = response.header("x-ratelimit-remaining").map(str::to_string);
        let retry_after = response.header("retry-after").map(str::to_string);
        let text = response.text().to_string();
        let msg_lower = text.to_lowercase();
        let rate_limited = status == 429
            || (status == 403
                && (remaining.as_deref() == Some("0")
                    || retry_after.is_some()
                    || msg_lower.contains("rate limit")
                    || msg_lower.contains("abuse")
                    || msg_lower.contains("secondary rate")))
            || msg_lower.contains("rate limit");
        Ok(RawResponse {
            status,
            text,
            rate_limited,
            retry_after,
        })
    }

    async fn request(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Value, String> {
        let retries = self.cfg.rate_limit_retries.max(1);
        let mut last_err = String::new();
        for attempt in 0..retries {
            match self.request_once(method, url, token, body).await {
                Ok(response) => {
                    if (200..300).contains(&response.status) {
                        if response.text.trim().is_empty() {
                            return Ok(Value::Null);
                        }
                        return serde_json::from_str(&response.text)
                            .map_err(|err| format!("Invalid GitHub JSON response: {err}"));
                    }
                    let detail = serde_json::from_str::<Value>(&response.text)
                        .ok()
                        .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_string))
                        .unwrap_or_else(|| response.text.clone());
                    last_err = format!("GitHub API {}: {detail}", response.status);
                    if response.rate_limited && attempt + 1 < retries {
                        let delay_ms = if let Some(retry_after) = response.retry_after {
                            retry_after.parse::<i64>().unwrap_or(0) * 1000
                        } else {
                            self.cfg.rate_limit_delay_sec * (1i64 << attempt) * 1000
                        };
                        let jitter = rand::rng().random_range(0..1000);
                        tokio::time::sleep(Duration::from_millis((delay_ms + jitter).max(0) as u64)).await;
                        continue;
                    }
                    return Err(last_err);
                }
                Err(err) => {
                    last_err = err;
                    if attempt + 1 < retries {
                        let delay = self.cfg.rate_limit_delay_sec * (1i64 << attempt) * 1000;
                        tokio::time::sleep(Duration::from_millis(delay.max(0) as u64)).await;
                        continue;
                    }
                    return Err(last_err);
                }
            }
        }
        Err(last_err)
    }

    async fn installation_token(&self, owner: &str, repo: &str) -> Result<String, String> {
        let key = format!("{owner}/{repo}").to_lowercase();
        let cached = self.tokens.lock().unwrap().get(&key).cloned();
        if let Some((token, expires_at)) = cached
            && now_ms() < expires_at - REFRESH_MARGIN_MS
        {
            return Ok(token);
        }
        let installation_id = self.discover_installation_id(owner, repo).await?;
        let jwt = self.app_jwt()?;
        let url = format!(
            "{}/app/installations/{installation_id}/access_tokens",
            self.cfg.github_base_url.trim_end_matches('/')
        );
        let data = self.request("POST", &url, Some(&jwt), None).await?;
        let token = data
            .get("token")
            .and_then(|t| t.as_str())
            .ok_or_else(|| "GitHub installation token response had no token".to_string())?
            .to_string();
        let expires_at = data
            .get("expires_at")
            .and_then(|e| e.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis())
            .unwrap_or_else(|| now_ms() + 3_600_000);
        self.tokens.lock().unwrap().insert(key, (token.clone(), expires_at));
        Ok(token)
    }

    async fn discover_installation_id(&self, owner: &str, repo: &str) -> Result<i64, String> {
        let jwt = self.app_jwt()?;
        let base = self.cfg.github_base_url.trim_end_matches('/');
        let direct = format!("{base}/repos/{owner}/{repo}/installation");
        if let Ok(data) = self.request("GET", &direct, Some(&jwt), None).await
            && let Some(id) = data.get("id").and_then(|v| v.as_i64())
        {
            return Ok(id);
        }
        let target = format!("{owner}/{repo}").to_lowercase();
        let list_url = format!("{base}/app/installations?per_page=100");
        let installations = self.request("GET", &list_url, Some(&jwt), None).await?;
        if let Some(items) = installations.as_array() {
            for inst in items {
                let Some(id) = inst.get("id").and_then(|v| v.as_i64()) else {
                    continue;
                };
                let token_url = format!("{base}/app/installations/{id}/access_tokens");
                let Ok(token_resp) = self.request("POST", &token_url, Some(&jwt), None).await else {
                    continue;
                };
                let Some(token) = token_resp.get("token").and_then(|t| t.as_str()) else {
                    continue;
                };
                let repos_url = format!("{base}/installation/repositories?per_page=100");
                let Ok(repos) = self.request("GET", &repos_url, Some(token), None).await else {
                    continue;
                };
                let found = repos
                    .get("repositories")
                    .and_then(|r| r.as_array())
                    .map(|arr| {
                        arr.iter().any(|r| {
                            r.get("full_name")
                                .and_then(|n| n.as_str())
                                .map(|n| n.to_lowercase() == target)
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);
                if found {
                    return Ok(id);
                }
            }
        }
        Err(format!("No GitHub App installation for {owner}/{repo}"))
    }
}

pub struct GitHubProvider<'a> {
    cfg: &'a PrAgentConfig,
    auth: AppAuthClient<'a>,
    owner: String,
    repo_name: String,
    pub repo: String,
    pub pr_number: i32,
    pr: tokio::sync::Mutex<Option<PullRequestData>>,
    diffs: tokio::sync::Mutex<Option<Vec<FilePatchInfo>>>,
}

impl<'a> GitHubProvider<'a> {
    pub fn new(cfg: &'a PrAgentConfig, owner: &str, repo_name: &str, pr_number: i32, private_key_pem: &str) -> Self {
        Self {
            cfg,
            auth: AppAuthClient::new(cfg, private_key_pem),
            owner: owner.to_string(),
            repo_name: repo_name.to_string(),
            repo: format!("{owner}/{repo_name}"),
            pr_number,
            pr: tokio::sync::Mutex::new(None),
            diffs: tokio::sync::Mutex::new(None),
        }
    }

    fn base(&self) -> String {
        self.cfg.github_base_url.trim_end_matches('/').to_string()
    }

    async fn token(&self) -> Result<String, String> {
        self.auth.installation_token(&self.owner, &self.repo_name).await
    }

    async fn list_all<F, Fut>(&self, fetch_page: F) -> Result<Vec<Value>, String>
    where
        F: Fn(usize) -> Fut,
        Fut: std::future::Future<Output = Result<Value, String>>,
    {
        let mut all = Vec::new();
        for page in 1..=MAX_LIST_PAGES {
            let batch = fetch_page(page).await?;
            let items = batch.as_array().cloned().unwrap_or_default();
            let len = items.len();
            all.extend(items);
            if len < LIST_PAGE_SIZE {
                break;
            }
        }
        Ok(all)
    }

    pub async fn get_pr(&self) -> Result<PullRequestData, String> {
        {
            let guard = self.pr.lock().await;
            if let Some(pr) = guard.as_ref() {
                return Ok(pr.clone());
            }
        }
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/pulls/{}",
            self.base(),
            self.owner,
            self.repo_name,
            self.pr_number
        );
        let data = self.auth.request("GET", &url, Some(&token), None).await?;
        let pr = PullRequestData {
            number: data
                .get("number")
                .and_then(|v| v.as_i64())
                .unwrap_or(self.pr_number as i64) as i32,
            title: data.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            body: data.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            state: data.get("state").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            merged: data.get("merged").and_then(|v| v.as_bool()).unwrap_or(false),
            head_ref: data
                .pointer("/head/ref")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            head_sha: data
                .pointer("/head/sha")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            head_repo_name: data
                .pointer("/head/repo/name")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            head_repo_owner: data
                .pointer("/head/repo/owner/login")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            base_ref: data
                .pointer("/base/ref")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            base_sha: data
                .pointer("/base/sha")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            html_url: data.get("html_url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            additions: data.get("additions").and_then(|v| v.as_i64()).unwrap_or(0),
            deletions: data.get("deletions").and_then(|v| v.as_i64()).unwrap_or(0),
            changed_files: data.get("changed_files").and_then(|v| v.as_i64()).unwrap_or(0),
        };
        *self.pr.lock().await = Some(pr.clone());
        Ok(pr)
    }

    /// Re-fetch the PR state from GitHub without using the cached copy, to
    /// verify it has not been closed or merged since analysis started.
    pub async fn fetch_pr_is_open(&self) -> Result<bool, String> {
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/pulls/{}",
            self.base(),
            self.owner,
            self.repo_name,
            self.pr_number
        );
        let data = self.auth.request("GET", &url, Some(&token), None).await?;
        let state = data.get("state").and_then(|v| v.as_str()).unwrap_or("");
        let merged = data.get("merged").and_then(|v| v.as_bool()).unwrap_or(false);
        Ok(state == "open" && !merged)
    }

    async fn list_check_runs(&self, token: &str, head_sha: &str) -> Result<Vec<Value>, String> {
        let mut runs = Vec::new();
        for page in 1..=10usize {
            let url = format!(
                "{}/repos/{}/{}/commits/{}/check-runs?per_page=100&page={page}",
                self.base(),
                self.owner,
                self.repo_name,
                urlencoding_encode(head_sha)
            );
            let data = self.auth.request("GET", &url, Some(token), None).await?;
            let Some(page_runs) = data.get("check_runs").and_then(|v| v.as_array()) else {
                break;
            };
            runs.extend(page_runs.iter().cloned());
            let total = data.get("total_count").and_then(|v| v.as_i64());
            if let Some(total) = total
                && (runs.len() as i64) >= total
            {
                break;
            }
            if page_runs.is_empty() || page_runs.len() < 100 {
                break;
            }
        }
        Ok(runs)
    }

    async fn has_pr_triggered_workflow(&self, token: &str, head_sha: &str) -> bool {
        let url = format!(
            "{}/repos/{}/{}/contents/.github/workflows?ref={}",
            self.base(),
            self.owner,
            self.repo_name,
            urlencoding_encode(head_sha)
        );
        let Ok(data) = self.auth.request("GET", &url, Some(token), None).await else {
            return false;
        };
        let Some(entries) = data.as_array() else {
            return false;
        };
        let candidates: Vec<&Value> = entries
            .iter()
            .filter(|entry| {
                let Some(obj) = entry.as_object() else {
                    return false;
                };
                if let Some(t) = obj.get("type")
                    && t.as_str() != Some("file")
                {
                    return false;
                }
                let Some(name) = obj.get("name").and_then(|v| v.as_str()) else {
                    return false;
                };
                let lower = name.to_lowercase();
                if !lower.ends_with(".yml") && !lower.ends_with(".yaml") {
                    return false;
                }
                !crate::worker::pr::workflows::SELF_WORKFLOW_FILES
                    .iter()
                    .any(|f| *f == lower)
            })
            .collect();
        if candidates.is_empty() {
            return false;
        }
        if candidates.len() > 20 {
            return true;
        }
        for entry in candidates {
            let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let path = entry
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!(".github/workflows/{name}"));
            let Ok(yaml) = self.get_repo_file_content(&path, head_sha).await else {
                continue;
            };
            if yaml.trim().is_empty() {
                continue;
            }
            if let Some(wf_name) = crate::worker::pr::workflows::extract_workflow_name(&yaml)
                && crate::worker::pr::ci::SELF_CHECK_NAMES.contains(&wf_name.as_str())
            {
                continue;
            }
            if crate::worker::pr::workflows::workflow_triggers_on_pr(&yaml) {
                return true;
            }
        }
        false
    }

    /// Check whether CI on the PR head has finished (passed or failed), is
    /// still running, hasn't started yet, or isn't configured at all.
    pub async fn check_ci_readiness(&self) -> Result<CiReadiness, String> {
        let pr = self.get_pr().await?;
        if !pr.is_open() {
            return Ok(CiReadiness::Closed);
        }
        if pr.head_sha.is_empty() {
            return Ok(CiReadiness::Ready {
                summary: "missing head sha".to_string(),
            });
        }
        let token = self.token().await?;
        let all_runs = self.list_check_runs(&token, &pr.head_sha).await?;
        let real_runs: Vec<&Value> = all_runs
            .iter()
            .filter(|run| {
                let name = run.get("name").and_then(|v| v.as_str()).unwrap_or("");
                !crate::worker::pr::ci::SELF_CHECK_NAMES.contains(&name)
            })
            .collect();
        let pending_runs: Vec<&str> = real_runs
            .iter()
            .filter(|run| run.get("status").and_then(|v| v.as_str()) != Some("completed"))
            .map(|run| run.get("name").and_then(|v| v.as_str()).unwrap_or("unknown"))
            .collect();
        if !pending_runs.is_empty() {
            let names = pending_runs.into_iter().take(3).collect::<Vec<_>>().join(", ");
            return Ok(CiReadiness::Pending(format!("check runs still running: {names}")));
        }

        let status_url = format!(
            "{}/repos/{}/{}/commits/{}/status",
            self.base(),
            self.owner,
            self.repo_name,
            urlencoding_encode(&pr.head_sha)
        );
        let status_count = match self.auth.request("GET", &status_url, Some(&token), None).await {
            Ok(data) => {
                let total_count = data.get("total_count").and_then(|v| v.as_i64()).unwrap_or(0);
                let state = data.get("state").and_then(|v| v.as_str()).unwrap_or("");
                if total_count > 0 && state == "pending" {
                    return Ok(CiReadiness::Pending("commit status pending".to_string()));
                }
                total_count
            }
            Err(_) => 0,
        };

        if !real_runs.is_empty() || status_count > 0 {
            return Ok(CiReadiness::Ready {
                summary: format!(
                    "{} check run(s) completed, {} commit status(es)",
                    real_runs.len(),
                    status_count
                ),
            });
        }

        if self.has_pr_triggered_workflow(&token, &pr.head_sha).await {
            return Ok(CiReadiness::AwaitingStart { head_sha: pr.head_sha });
        }

        Ok(CiReadiness::Ready {
            summary: "no CI configured".to_string(),
        })
    }

    pub async fn get_pr_description(&self, _full: bool) -> Result<String, String> {
        Ok(self.get_pr().await?.body)
    }

    pub async fn get_title(&self) -> Result<String, String> {
        Ok(self.get_pr().await?.title)
    }

    pub async fn get_pr_branch(&self) -> Result<String, String> {
        Ok(self.get_pr().await?.head_ref)
    }

    pub async fn get_commits(&self) -> Result<Vec<String>, String> {
        let token = self.token().await?;
        let base = self.base();
        let owner = self.owner.clone();
        let repo = self.repo_name.clone();
        let pr = self.pr_number;
        let items = self
            .list_all(|page| {
                let token = token.clone();
                let base = base.clone();
                let owner = owner.clone();
                let repo = repo.clone();
                async move {
                    let url =
                        format!("{base}/repos/{owner}/{repo}/pulls/{pr}/commits?per_page={LIST_PAGE_SIZE}&page={page}");
                    self.auth.request("GET", &url, Some(&token), None).await
                }
            })
            .await?;
        Ok(items
            .iter()
            .map(|c| {
                c.pointer("/commit/message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect())
    }

    pub async fn get_commit_messages_str(&self, _max_tokens: i64) -> Result<String, String> {
        let messages = self.get_commits().await?;
        Ok(messages
            .iter()
            .enumerate()
            .map(|(i, m)| format!("{}. {m}", i + 1))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub async fn get_languages(&self) -> Result<HashMap<String, i64>, String> {
        let token = self.token().await?;
        let url = format!("{}/repos/{}/{}/languages", self.base(), self.owner, self.repo_name);
        let data = self.auth.request("GET", &url, Some(&token), None).await?;
        let mut map = HashMap::new();
        if let Some(obj) = data.as_object() {
            for (k, v) in obj {
                map.insert(k.clone(), v.as_i64().unwrap_or(0));
            }
        }
        Ok(map)
    }

    pub async fn get_repo_file_content(&self, path: &str, git_ref: &str) -> Result<String, String> {
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/contents/{}?ref={}",
            self.base(),
            self.owner,
            self.repo_name,
            path.split('/').map(urlencoding_encode).collect::<Vec<_>>().join("/"),
            urlencoding_encode(git_ref)
        );
        let data = match self.auth.request("GET", &url, Some(&token), None).await {
            Ok(data) => data,
            Err(_) => return Ok(String::new()),
        };
        if data.is_array() {
            return Ok(String::new());
        }
        let content = data.get("content").and_then(|c| c.as_str()).unwrap_or("");
        if content.is_empty() {
            return Ok(String::new());
        }
        let cleaned: String = content.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(cleaned.as_bytes())
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    pub async fn get_merge_base_sha(&self) -> Result<String, String> {
        let token = self.token().await?;
        let pr = self.get_pr().await?;
        let url = format!(
            "{}/repos/{}/{}/compare/{}...{}",
            self.base(),
            self.owner,
            self.repo_name,
            pr.base_sha,
            pr.head_sha
        );
        match self.auth.request("GET", &url, Some(&token), None).await {
            Ok(data) => Ok(data
                .pointer("/merge_base_commit/sha")
                .and_then(|v| v.as_str())
                .unwrap_or(&pr.base_sha)
                .to_string()),
            Err(_) => Ok(pr.base_sha),
        }
    }

    pub async fn get_raw_diff_files(&self) -> Result<Vec<(String, String)>, String> {
        let token = self.token().await?;
        let base = self.base();
        let owner = self.owner.clone();
        let repo = self.repo_name.clone();
        let pr = self.pr_number;
        let files = self
            .list_all(|page| {
                let token = token.clone();
                let base = base.clone();
                let owner = owner.clone();
                let repo = repo.clone();
                async move {
                    let url =
                        format!("{base}/repos/{owner}/{repo}/pulls/{pr}/files?per_page={LIST_PAGE_SIZE}&page={page}");
                    self.auth.request("GET", &url, Some(&token), None).await
                }
            })
            .await?;
        Ok(files
            .into_iter()
            .filter_map(|f| {
                let filename = f.get("filename").and_then(|v| v.as_str())?.to_string();
                let patch = f.get("patch").and_then(|v| v.as_str()).unwrap_or("").to_string();
                Some((filename, patch))
            })
            .collect())
    }

    pub async fn get_diff_files(&self) -> Result<Vec<FilePatchInfo>, String> {
        {
            let guard = self.diffs.lock().await;
            if let Some(diffs) = guard.as_ref() {
                return Ok(diffs.clone());
            }
        }
        let token = self.token().await?;
        let pr = self.get_pr().await?;
        let merge_base_sha = self.get_merge_base_sha().await?;
        let base = self.base();
        let owner = self.owner.clone();
        let repo = self.repo_name.clone();
        let pr_number = self.pr_number;
        let files = self
            .list_all(|page| {
                let token = token.clone();
                let base = base.clone();
                let owner = owner.clone();
                let repo = repo.clone();
                async move {
                    let url = format!(
                        "{base}/repos/{owner}/{repo}/pulls/{pr_number}/files?per_page={LIST_PAGE_SIZE}&page={page}"
                    );
                    self.auth.request("GET", &url, Some(&token), None).await
                }
            })
            .await?;

        let mut diff_files: Vec<FilePatchInfo> = Vec::new();
        let mut counter_valid = 0usize;
        for f in files {
            let filename = f.get("filename").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if filename.is_empty() || is_generated_or_invalid_file(&filename) {
                continue;
            }
            let mut patch = f.get("patch").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mut new_content = String::new();
            let mut base_content = String::new();
            counter_valid += 1;
            let avoid_load = counter_valid >= MAX_FILES_ALLOWED_FULL && !patch.is_empty();
            let status = f.get("status").and_then(|v| v.as_str()).unwrap_or("modified");
            if !avoid_load {
                if status != "removed" {
                    new_content = self.get_repo_file_content(&filename, &pr.head_sha).await?;
                }
                if status != "added" {
                    let previous = f.get("previous_filename").and_then(|v| v.as_str()).unwrap_or(&filename);
                    base_content = self.get_repo_file_content(previous, &merge_base_sha).await?;
                }
            }
            if new_content.contains('\0') || base_content.contains('\0') {
                continue;
            }
            if patch.is_empty() {
                patch = build_large_diff(&filename, &base_content, &new_content);
                if patch.is_empty()
                    && status == "renamed"
                    && let Some(previous) = f.get("previous_filename").and_then(|v| v.as_str())
                {
                    patch = format!("@@ -0,0 +0,0 @@\n# Renamed from {previous} to {filename}");
                }
            }
            if patch.is_empty() {
                continue;
            }
            let edit_type = match status {
                "added" => EditType::Added,
                "removed" => EditType::Deleted,
                "renamed" => EditType::Renamed,
                _ => EditType::Modified,
            };
            diff_files.push(FilePatchInfo {
                filename,
                base_file: base_content,
                head_file: new_content,
                patch,
                edit_type,
                num_plus_lines: f.get("additions").and_then(|v| v.as_i64()).unwrap_or(0),
                num_minus_lines: f.get("deletions").and_then(|v| v.as_i64()).unwrap_or(0),
            });
        }
        *self.diffs.lock().await = Some(diff_files.clone());
        Ok(diff_files)
    }

    pub async fn publish_comment(&self, body: &str, _is_temporary: bool) -> Result<GhComment, String> {
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/issues/{}/comments",
            self.base(),
            self.owner,
            self.repo_name,
            self.pr_number
        );
        let data = self
            .auth
            .request("POST", &url, Some(&token), Some(&json!({ "body": body })))
            .await?;
        Ok(GhComment {
            app_id: data.pointer("/performed_via_github_app/id").and_then(|v| v.as_i64()),
            id: data.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
            body: data.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            html_url: data.get("html_url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            created_at: data
                .get("created_at")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }

    pub async fn edit_comment(&self, comment_id: i64, body: &str) -> Result<(), String> {
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/issues/comments/{comment_id}",
            self.base(),
            self.owner,
            self.repo_name
        );
        self.auth
            .request("PATCH", &url, Some(&token), Some(&json!({ "body": body })))
            .await?;
        Ok(())
    }

    pub async fn delete_comment(&self, comment_id: i64) -> Result<(), String> {
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/issues/comments/{comment_id}",
            self.base(),
            self.owner,
            self.repo_name
        );
        self.auth.request("DELETE", &url, Some(&token), None).await?;
        Ok(())
    }

    pub async fn list_issue_comments(&self) -> Result<Vec<GhComment>, String> {
        let token = self.token().await?;
        let base = self.base();
        let owner = self.owner.clone();
        let repo = self.repo_name.clone();
        let pr = self.pr_number;
        let items = self
            .list_all(|page| {
                let token = token.clone();
                let base = base.clone();
                let owner = owner.clone();
                let repo = repo.clone();
                async move {
                    let url = format!(
                        "{base}/repos/{owner}/{repo}/issues/{pr}/comments?per_page={LIST_PAGE_SIZE}&page={page}"
                    );
                    self.auth.request("GET", &url, Some(&token), None).await
                }
            })
            .await?;
        Ok(items
            .iter()
            .map(|c| GhComment {
                id: c.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                body: c.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                html_url: c.get("html_url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                created_at: c.get("created_at").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                app_id: c.pointer("/performed_via_github_app/id").and_then(|v| v.as_i64()),
            })
            .collect())
    }

    pub async fn add_labels(&self, labels: &[String]) -> Result<(), String> {
        if labels.is_empty() {
            return Ok(());
        }
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/issues/{}/labels",
            self.base(),
            self.owner,
            self.repo_name,
            self.pr_number
        );
        self.auth
            .request("POST", &url, Some(&token), Some(&json!({ "labels": labels })))
            .await?;
        Ok(())
    }

    pub async fn get_labels(&self) -> Result<Vec<String>, String> {
        let token = self.token().await?;
        let base = self.base();
        let owner = self.owner.clone();
        let repo = self.repo_name.clone();
        let pr = self.pr_number;
        let items = self
            .list_all(|page| {
                let token = token.clone();
                let base = base.clone();
                let owner = owner.clone();
                let repo = repo.clone();
                async move {
                    let url =
                        format!("{base}/repos/{owner}/{repo}/issues/{pr}/labels?per_page={LIST_PAGE_SIZE}&page={page}");
                    self.auth.request("GET", &url, Some(&token), None).await
                }
            })
            .await?;
        Ok(items
            .iter()
            .filter_map(|l| l.get("name").and_then(|n| n.as_str()).map(str::to_string))
            .collect())
    }

    pub async fn update_description(&self, title: Option<&str>, body: &str) -> Result<(), String> {
        let token = self.token().await?;
        let url = format!(
            "{}/repos/{}/{}/pulls/{}",
            self.base(),
            self.owner,
            self.repo_name,
            self.pr_number
        );
        let mut payload = serde_json::Map::new();
        if let Some(title) = title {
            payload.insert("title".to_string(), json!(title));
        }
        payload.insert("body".to_string(), json!(body));
        self.auth
            .request("PATCH", &url, Some(&token), Some(&Value::Object(payload)))
            .await?;
        Ok(())
    }

    pub async fn get_line_link(
        &self,
        filename: &str,
        relevant_line_start: i64,
        relevant_line_end: Option<i64>,
    ) -> Result<String, String> {
        let _ = self.get_pr().await?;
        let sha = hex::encode(Sha256::digest(filename.as_bytes()));
        let anchor = if relevant_line_start == -1 {
            format!("#diff-{sha}")
        } else if let Some(end) = relevant_line_end {
            if end > relevant_line_start {
                format!("#diff-{sha}R{relevant_line_start}-R{end}")
            } else {
                format!("#diff-{sha}R{relevant_line_start}")
            }
        } else {
            format!("#diff-{sha}R{relevant_line_start}")
        };
        Ok(format!(
            "https://github.com/{}/pull/{}/files{anchor}",
            self.repo, self.pr_number
        ))
    }

    pub async fn get_pr_url(&self) -> Result<String, String> {
        Ok(self.get_pr().await?.html_url)
    }

    pub async fn publish_persistent_comment(
        &self,
        content: &str,
        initial_header: &str,
        name: &str,
        final_update_message: bool,
    ) -> Result<(), String> {
        let comments = self.list_issue_comments().await?;
        let matching: Vec<&GhComment> = comments
            .iter()
            .filter(|c| {
                c.app_id
                    .map(|id| id.to_string() == self.cfg.github_app_id)
                    .unwrap_or(false)
                    && matches_persistent_header(&c.body, initial_header)
            })
            .collect();
        let latest_commit = self.get_latest_commit_url().await?;
        let capitalized = {
            let mut chars = name.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        };
        let updated_header = format!("{initial_header}\n\n#### ({capitalized} updated until commit {latest_commit})\n");
        let stamped = if content.contains(initial_header) {
            content.replacen(initial_header, &updated_header, 1)
        } else {
            format!("{updated_header}\n{content}")
        };
        if !matching.is_empty() {
            let target = matching[matching.len() - 1];
            for dup in &matching[..matching.len() - 1] {
                let _ = self.delete_comment(dup.id).await;
            }
            self.edit_comment(target.id, &stamped).await?;
            if final_update_message {
                let commit_href = if latest_commit.starts_with("http") {
                    latest_commit.clone()
                } else {
                    static PULL_PATH_RE: std::sync::LazyLock<regex::Regex> =
                        std::sync::LazyLock::new(|| regex::Regex::new(r"/pull/\d+.*$").unwrap());
                    let base = PULL_PATH_RE.replace(&target.html_url, "").to_string();
                    format!("{base}/commit/{latest_commit}")
                };
                self.publish_comment(
                    &format!(
                        "**[Persistent {name}](<{}>)** updated to latest commit [{latest_commit}]({commit_href})",
                        target.html_url
                    ),
                    false,
                )
                .await?;
            }
            return Ok(());
        }
        self.publish_comment(&stamped, false).await?;
        Ok(())
    }

    pub async fn get_latest_commit_url(&self) -> Result<String, String> {
        Ok(self.get_pr().await?.head_sha)
    }

    pub async fn remove_initial_comment(&self, initial_body_contains: &str) -> Result<(), String> {
        let comments = self.list_issue_comments().await?;
        for c in comments {
            if c.body.contains(initial_body_contains) && c.body.contains("Preparing review") {
                let _ = self.delete_comment(c.id).await;
            }
        }
        Ok(())
    }
}

fn matches_persistent_header(body: &str, header: &str) -> bool {
    if body.starts_with(header) {
        return true;
    }
    body.split('\n').any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with(header) && !trimmed.starts_with('>')
    })
}

fn urlencoding_encode(segment: &str) -> String {
    percent_encoding::utf8_percent_encode(segment, percent_encoding::NON_ALPHANUMERIC).to_string()
}
