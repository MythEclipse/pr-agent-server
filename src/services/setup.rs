use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use crate::services::notify::send_discord;

const GITHUB_API_VERSION: &str = "2022-11-28";
const CODE_ENCODE_SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// GitHub App manifest setup callback (`/setup/callback`): exchange the
/// one-time code for app credentials and persist them next to the private key.
pub async fn setup_callback(url: &Url, app_dir: &str, allow_overwrite: bool, github_base_url: &str) -> (u16, Value) {
    if !allow_overwrite
        && (Path::new(app_dir).join("private-key.pem").exists()
            || Path::new(app_dir).join("credentials_callback.json").exists())
    {
        return (
            409,
            json!({ "status": "error", "error": "GitHub App is already configured" }),
        );
    }
    let code = url
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.to_string())
        .unwrap_or_default();
    if code.is_empty() {
        return (
            400,
            json!({
                "status": "error",
                "message": "Missing setup code. Complete setup from the GitHub App manifest flow."
            }),
        );
    }

    let encoded: String = percent_encoding::utf8_percent_encode(&code, CODE_ENCODE_SET).to_string();
    let base = if github_base_url.trim().is_empty() {
        "https://api.github.com"
    } else {
        github_base_url.trim_end_matches('/')
    };
    let endpoint = format!("{base}/app-manifests/{encoded}/conversions");
    let response = laravel::http::client::post(&endpoint)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
        .timeout(Duration::from_secs(30))
        .await;
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            tracing::error!(%err, "setup callback conversion request failed");
            return (
                502,
                json!({ "status": "error", "message": format!("GitHub App setup failed: {err}") }),
            );
        }
    };
    let status = response.status().as_u16();
    if status == 201 {
        let data: Value = match response.json() {
            Ok(data) => data,
            Err(err) => {
                tracing::error!(%err, "setup callback returned invalid JSON");
                return (
                    502,
                    json!({ "status": "error", "message": format!("GitHub App setup failed: {err}") }),
                );
            }
        };
        let pem = data.get("pem").and_then(|v| v.as_str()).unwrap_or("");
        let app_id = data.get("id").and_then(|v| v.as_i64());
        let Some(app_id) = app_id else {
            return incomplete_credentials();
        };
        if pem.is_empty() {
            return incomplete_credentials();
        }
        let webhook_secret = data.get("webhook_secret").and_then(|v| v.as_str());
        let slug = data.get("slug").and_then(|v| v.as_str());
        let mut creds = serde_json::Map::new();
        creds.insert("app_id".to_string(), json!(app_id));
        creds.insert("pem".to_string(), json!(pem));
        if let Some(secret) = webhook_secret {
            creds.insert("webhook_secret".to_string(), json!(secret));
        }
        if let Some(slug) = slug {
            creds.insert("slug".to_string(), json!(slug));
        }
        let creds_text = serde_json::to_string_pretty(&Value::Object(creds)).unwrap_or_default();
        let creds_path = Path::new(app_dir).join("credentials_callback.json");
        if let Err(err) = write_secret(&creds_path, &creds_text).await {
            tracing::error!(%err, "setup callback could not write credentials");
            return (
                502,
                json!({ "status": "error", "message": format!("GitHub App setup failed: {err}") }),
            );
        }
        let key_path = Path::new(app_dir).join("private-key.pem");
        if let Err(err) = write_secret(&key_path, pem).await {
            tracing::error!(%err, "setup callback could not write private key");
            return (
                502,
                json!({ "status": "error", "message": format!("GitHub App setup failed: {err}") }),
            );
        }
        return (
            200,
            json!({
                "status": "success",
                "app_id": app_id,
                "slug": slug,
                "key_written": key_path.to_string_lossy(),
            }),
        );
    }

    tracing::error!(status, "setup callback manifest conversion failed");
    (
        502,
        json!({ "status": "error", "message": format!("GitHub App setup failed (HTTP {status}).") }),
    )
}

fn incomplete_credentials() -> (u16, Value) {
    (
        502,
        json!({
            "status": "error",
            "message": "GitHub returned incomplete app credentials. Setup could not be completed."
        }),
    )
}

async fn write_secret(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.create(true).write(true).truncate(true).mode(0o600);
    let mut file = options.open(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    use std::io::Write;
    file.write_all(content.as_bytes())
}

#[allow(dead_code)]
pub async fn notify_setup_failure(webhook: &str, message: &str) {
    send_discord(webhook, message, Some("Setup failed")).await;
}
