use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use serde_json::Value;

use crate::support::crypto::sign_rs256_jwt;

use super::proc::{SpawnOptions, spawn_sync_compat};

const GITHUB_BASE_URL: &str = "https://api.github.com";
const TIMEOUT_MS: u64 = 30_000;
const GH_CLI_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_RETRIES: usize = 3;

#[derive(Debug, Clone)]
pub struct GhResult {
    pub status: u16,
    pub data: Value,
    pub link: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RequestOpts {
    /// When present, authenticates as `token <t>`; absent, `Bearer <jwt>`.
    pub token: Option<String>,
    pub json: Option<Value>,
    pub retries: Option<usize>,
}

impl GhResult {
    pub fn ok(&self) -> bool {
        self.status == 200
    }
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// GitHub App API client for the worker.
pub struct GitHubApi {
    app_id: String,
    private_key_pem: String,
    base_url: String,
    retries: usize,
    timeout_ms: u64,
    env: HashMap<String, String>,
    gh_token: Mutex<Option<String>>,
}

impl GitHubApi {
    pub fn new(app_id: &str, private_key_pem: &str) -> Self {
        Self::with_options(app_id, private_key_pem, None, None, None, HashMap::new())
    }

    pub fn with_options(
        app_id: &str,
        private_key_pem: &str,
        base_url: Option<String>,
        retries: Option<usize>,
        timeout_ms: Option<u64>,
        env: HashMap<String, String>,
    ) -> Self {
        Self {
            app_id: app_id.to_string(),
            private_key_pem: private_key_pem.to_string(),
            base_url: base_url.unwrap_or_else(|| GITHUB_BASE_URL.to_string()),
            retries: retries.unwrap_or(DEFAULT_RETRIES),
            timeout_ms: timeout_ms.unwrap_or(TIMEOUT_MS),
            env,
            gh_token: Mutex::new(None),
        }
    }

    /// Fresh RS256 App JWT per call.
    pub fn jwt(&self) -> String {
        let now = Utc::now().timestamp();
        sign_rs256_jwt(&self.app_id, &self.private_key_pem, now).unwrap_or_default()
    }

    /// Issue one HTTP request with transport-only retries. Never throws: after
    /// the attempts are exhausted it returns the `{status: 0, data: {}}`
    /// sentinel. HTTP 5xx is returned as-is without retrying.
    pub async fn request(&self, method: &str, path: &str, opts: RequestOpts) -> GhResult {
        let retries = opts.retries.unwrap_or(self.retries).max(1);
        let authorization = match &opts.token {
            Some(token) if !token.is_empty() => format!("token {token}"),
            _ => format!("Bearer {}", self.jwt()),
        };
        let url = format!("{}{}", self.base_url.trim_end_matches('/'), path);
        let mut last_error = String::new();
        for attempt in 0..retries {
            let mut builder = match method {
                "GET" => laravel::http::client::get(&url),
                "POST" => laravel::http::client::post(&url),
                "PUT" => laravel::http::client::put(&url),
                "PATCH" => laravel::http::client::patch(&url),
                "DELETE" => laravel::http::client::delete(&url),
                _ => {
                    return GhResult {
                        status: 0,
                        data: Value::Object(Default::default()),
                        link: None,
                    };
                }
            };
            builder = builder
                .header("Accept", "application/vnd.github.v3+json")
                .header("Authorization", authorization.clone())
                .timeout(Duration::from_millis(self.timeout_ms));
            if let Some(json) = &opts.json {
                builder = builder.json(json.clone());
            }
            match builder.await {
                Ok(response) => {
                    let status = response.status().as_u16();
                    let link = response.header("link").map(str::to_string);
                    let text = response.text().to_string();
                    let data = serde_json::from_str(&text).unwrap_or_else(|_| Value::Object(Default::default()));
                    return GhResult { status, data, link };
                }
                Err(err) => {
                    last_error = err.to_string();
                    if attempt + 1 < retries {
                        tokio::time::sleep(Duration::from_secs(1u64 << attempt)).await;
                    }
                }
            }
        }
        eprintln!("[gh_api] connect failed after {retries} attempts: {last_error}");
        GhResult {
            status: 0,
            data: Value::Object(Default::default()),
            link: None,
        }
    }

    /// Issue a GET request and return the raw response body text (e.g. for
    /// GitHub Actions job logs). Never throws; returns `(0, "")` on transport error.
    pub async fn request_text(&self, path: &str, opts: RequestOpts) -> (u16, String) {
        let authorization = match &opts.token {
            Some(token) if !token.is_empty() => format!("token {token}"),
            _ => format!("Bearer {}", self.jwt()),
        };
        let url = format!("{}{}", self.base_url.trim_end_matches('/'), path);
        let builder = laravel::http::client::get(&url)
            .header("Accept", "application/vnd.github.v3+json")
            .header("Authorization", authorization)
            .timeout(Duration::from_millis(self.timeout_ms));
        match builder.await {
            Ok(response) => {
                let status = response.status().as_u16();
                let text = response.text().to_string();
                (status, text)
            }
            Err(_) => (0, String::new()),
        }
    }

    /// Installation token via a JWT-authenticated call.
    pub async fn installation_token(&self, install_id: i64) -> String {
        let result = self
            .request(
                "POST",
                &format!("/app/installations/{install_id}/access_tokens"),
                RequestOpts::default(),
            )
            .await;
        result
            .data
            .get("token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    /// `GH_TOKEN` first, then `gh auth token`. Only a success is cached.
    pub fn fetch_gh_token(&self) -> String {
        if let Ok(guard) = self.gh_token.lock()
            && let Some(token) = guard.as_ref()
        {
            return token.clone();
        }
        let from_env = self
            .env
            .get("GH_TOKEN")
            .cloned()
            .or_else(|| std::env::var("GH_TOKEN").ok())
            .unwrap_or_default()
            .trim()
            .to_string();
        if !from_env.is_empty() {
            if let Ok(mut guard) = self.gh_token.lock() {
                *guard = Some(from_env.clone());
            }
            return from_env;
        }
        let mut token = String::new();
        let options = SpawnOptions {
            timeout_ms: Some(GH_CLI_TIMEOUT_MS),
            ..Default::default()
        };
        if let Ok(result) = spawn_sync_compat(&["gh".to_string(), "auth".to_string(), "token".to_string()], &options)
            && result.code == 0
        {
            token = result.stdout.trim().to_string();
        }
        if !token.is_empty()
            && let Ok(mut guard) = self.gh_token.lock()
        {
            *guard = Some(token.clone());
        }
        token
    }
}
