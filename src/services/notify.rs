use std::time::Duration;

use laravel::http::client;
use regex::Regex;
use serde_json::json;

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
    let re_br = Regex::new(r"(?i)<br\s*/?>").unwrap();
    s = re_br.replace_all(&s, "\n").to_string();
    let re_tr_close = Regex::new(r"(?i)</tr>").unwrap();
    s = re_tr_close.replace_all(&s, "\n").to_string();
    let re_cell_close = Regex::new(r"(?i)</t[dh]>").unwrap();
    s = re_cell_close.replace_all(&s, "").to_string();
    let re_cell_open = Regex::new(r"(?i)<t[dh][^>]*>").unwrap();
    s = re_cell_open.replace_all(&s, "").to_string();
    let re_row_open = Regex::new(r"(?i)<tr[^>]*>").unwrap();
    s = re_row_open.replace_all(&s, "").to_string();
    let re_table_open = Regex::new(r"(?i)<table[^>]*>").unwrap();
    s = re_table_open.replace_all(&s, "").to_string();
    s = s.replace("</table>", "");
    let re_li = Regex::new(r"(?i)<li[^>]*>").unwrap();
    s = re_li.replace_all(&s, "• ").to_string();
    let re_tag = Regex::new(r"<[^>]+>").unwrap();
    s = re_tag.replace_all(&s, "").to_string();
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
    let re_newlines = Regex::new(r"\n{3,}").unwrap();
    re_newlines.replace_all(&s, "\n\n").trim().to_string()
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
