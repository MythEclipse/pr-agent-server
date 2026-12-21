use std::io::IsTerminal;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;

use super::ops_webhook::ops_webhook_url;

const MAX_DESCRIPTION: usize = 4000;
const TIMEOUT_MS: u64 = 15_000;
const EMBED_COLOR: u32 = 0x5865f2;

/// Buffered run report: accumulates the tick's log lines and emits them once
/// (stdout for a human watching, otherwise the ops Discord webhook).
#[derive(Default)]
pub struct Report {
    buffer: Mutex<Vec<String>>,
}

impl Report {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, line: impl Into<String>) {
        if let Ok(mut buffer) = self.buffer.lock() {
            buffer.push(line.into());
        }
    }

    /// Drain all buffered lines in order (used to merge per-PR reports without interleaving).
    pub fn take_lines(&self) -> Vec<String> {
        match self.buffer.lock() {
            Ok(mut buffer) => std::mem::take(&mut *buffer),
            Err(_) => Vec::new(),
        }
    }

    /// Emit and clear the buffer. Never fails.
    pub async fn flush(&self) {
        let report = {
            let mut buffer = match self.buffer.lock() {
                Ok(buffer) => buffer,
                Err(_) => return,
            };
            let report = buffer.join("\n");
            buffer.clear();
            report
        };
        if report.is_empty() {
            return;
        }
        if std::io::stdin().is_terminal() {
            println!("{report}");
            return;
        }
        let url = ops_webhook_url();
        if url.is_empty() {
            return;
        }
        let description: String = report.chars().take(MAX_DESCRIPTION).collect();
        let body = json!({
            "username": "PR-Agent Ops",
            "embeds": [{ "title": "🔀 PR queue report", "description": description, "color": EMBED_COLOR }],
        });
        let _ = laravel::http::client::post(&url)
            .header("content-type", "application/json")
            .timeout(Duration::from_millis(TIMEOUT_MS))
            .json(body)
            .await;
    }
}
