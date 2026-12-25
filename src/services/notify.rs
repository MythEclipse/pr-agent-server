use std::sync::LazyLock;
use std::time::Duration;

use laravel::http::client;
use regex::Regex;
use serde_json::json;

static RE_BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").unwrap());
static RE_TR_CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</tr>").unwrap());
static RE_CELL_CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</t[dh]>").unwrap());
static RE_CELL_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<t[dh][^>]*>").unwrap());
static RE_ROW_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<tr[^>]*>").unwrap());
static RE_TABLE_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<table[^>]*>").unwrap());
static RE_LI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<li[^>]*>").unwrap());
static RE_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static RE_NEWLINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

/// Strip HTML table markup down to Discord-friendly plain text.
pub fn html_to_discord_plain(html: &str) -> String {
    let mut s = html.to_string();
    for (from, to) in [
        ("<details>", ""),
        ("</details>", ""),
        ("<summary>", "▶ "),
        ("</summary>", "\n"),
    ] {
        s = s.replace(from, to);
    }
    s = RE_BR.replace_all(&s, "\n").to_string();
    s = RE_TR_CLOSE.replace_all(&s, "\n").to_string();
    s = RE_CELL_CLOSE.replace_all(&s, "").to_string();
    s = RE_CELL_OPEN.replace_all(&s, "").to_string();
    s = RE_ROW_OPEN.replace_all(&s, "").to_string();
    s = RE_TABLE_OPEN.replace_all(&s, "").to_string();
    s = s.replace("</table>", "");
    s = RE_LI.replace_all(&s, "• ").to_string();
    s = RE_TAG.replace_all(&s, "").to_string();
    for (from, to) in [
        ("&nbsp;", " "),
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
    ] {
        s = s.replace(from, to);
    }
    RE_NEWLINES.replace_all(&s, "\n\n").trim().to_string()
}

/// Post an embed to a Discord webhook. Never raises — notifications must not
/// break the review path.
pub async fn send_discord(webhook: &str, content: &str, title: Option<&str>) {
    if webhook.is_empty() {
        return;
    }
    let description: String = content.chars().take(4000).collect();
    let mut embed = json!({ "description": description, "color": 0x5865f2u32 });
    if let Some(title) = title {
        embed["title"] = json!(title);
    }
    let body = json!({ "username": "PR-Agent Ops", "embeds": [embed] });
    let result = client::post(webhook)
        .header("Content-Type", "application/json")
        .timeout(Duration::from_secs(10))
        .json(body)
        .await;
    if let Err(err) = result {
        tracing::warn!(%err, "discord notification failed");
    }
}
