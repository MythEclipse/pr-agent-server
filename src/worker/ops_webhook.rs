use std::fs;
use std::path::PathBuf;

const CONFIG_KEY: &str = "pr-agent-ops";

/// The `pr-agent-ops` Discord webhook URL, or "" when no source yields one.
pub fn ops_webhook_url() -> String {
    config_file_url()
        .or_else(|| std::env::var("DISCORD_WEBHOOK_URL").ok())
        .unwrap_or_default()
}

fn config_file_url() -> Option<String> {
    let home = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/home/code"));
    let hermes_home = std::env::var("HERMES_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home.join(".hermes"));
    let path = hermes_home.join(".ops-webhooks.json");
    let text = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let obj = value.as_object()?;
    obj.get(CONFIG_KEY)?.as_str().map(str::to_string)
}
