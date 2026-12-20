use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Value, json};

/// Analytics: legacy pr-agent JSONL reader, Prometheus metrics and the
/// appenders. Reads the legacy `pr-agent.*.log` line format so `/api/metrics`
/// and `/api/analytics` keep working across the cut-over.
pub fn read_analytics_logs(dir: &str, max_files: usize) -> Vec<Value> {
    let path = Path::new(dir);
    let mut files: Vec<(String, SystemTime)> = Vec::new();
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".log") {
                continue;
            }
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((name, mtime));
        }
    }
    files.sort_by_key(|entry| std::cmp::Reverse(entry.1));

    let mut records: Vec<Value> = Vec::new();
    for (file, _) in files.into_iter().take(max_files) {
        let Ok(content) = fs::read_to_string(path.join(&file)) else {
            continue;
        };
        for line in content.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(mut rec) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if let Some(inner) = rec.get("record").filter(|v| v.is_object()) {
                rec = inner.clone();
            }
            let mut extra = rec
                .get("extra")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            if let Some(artifact) = extra.get("artifact").and_then(|v| v.as_object()).cloned() {
                extra.remove("artifact");
                for (k, v) in artifact {
                    extra.insert(k, v);
                }
            }
            if let Some(obj) = rec.as_object_mut() {
                obj.insert("_extra".to_string(), Value::Object(extra));
                obj.insert("_file".to_string(), Value::String(file.clone()));
            }
            records.push(rec);
        }
    }
    records
}

pub fn generate_metrics(dir: &str) -> String {
    let mut lines = vec![
        "# HELP pr_agent_requests_total Total PR-Agent analytics events".to_string(),
        "# TYPE pr_agent_requests_total counter".to_string(),
    ];
    let records = read_analytics_logs(dir.trim(), 5);
    let mut failed = 0u64;
    let mut success = 0u64;
    let mut command_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut model_failures: BTreeMap<String, u64> = BTreeMap::new();
    for rec in &records {
        let extra = rec.get("_extra").and_then(|v| v.as_object());
        let command = extra
            .and_then(|e| e.get("command"))
            .map(value_to_trimmed)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        *command_counts.entry(command).or_insert(0) += 1;
        let msg = rec.get("message").and_then(|v| v.as_str()).unwrap_or("");
        let level = rec
            .get("level")
            .and_then(|l| l.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("");
        if msg.contains("Failed to generate") || (msg.to_lowercase().contains("error") && level == "WARNING") {
            failed += 1;
            let model = extra
                .and_then(|e| e.get("model"))
                .map(value_to_trimmed)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            *model_failures.entry(model).or_insert(0) += 1;
        } else {
            success += 1;
        }
    }
    let esc = |v: &str| v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    lines.push(format!("pr_agent_requests_total{{status=\"success\"}} {success}"));
    lines.push(format!("pr_agent_requests_total{{status=\"failed\"}} {failed}"));
    lines.push("# HELP pr_agent_requests_by_command PR-Agent events by command".to_string());
    lines.push("# TYPE pr_agent_requests_by_command counter".to_string());
    for (cmd, count) in &command_counts {
        lines.push(format!(
            "pr_agent_requests_by_command{{command=\"{}\"}} {count}",
            esc(cmd)
        ));
    }
    lines.push("# HELP pr_agent_model_failures PR-Agent model failures by model".to_string());
    lines.push("# TYPE pr_agent_model_failures counter".to_string());
    for (model, count) in &model_failures {
        lines.push(format!("pr_agent_model_failures{{model=\"{}\"}} {count}", esc(model)));
    }
    format!("{}\n", lines.join("\n"))
}

fn value_to_trimmed(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Null => String::new(),
        other => other.to_string().trim().to_string(),
    }
}

/// `/api/analytics` JSON summary over the same JSONL records.
pub fn analytics_summary(dir: &str) -> Value {
    let records = read_analytics_logs(dir, 5);
    let recent: Vec<Value> = records
        .iter()
        .rev()
        .take(30)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|rec| {
            let extra = rec.get("_extra").and_then(|v| v.as_object());
            json!({
                "time": rec.get("time").and_then(|t| t.get("repr")).and_then(|v| v.as_str()).unwrap_or(""),
                "command": extra.and_then(|e| e.get("command")).cloned().unwrap_or_else(|| json!("")),
                "message": rec.get("message").cloned().unwrap_or_else(|| json!("")),
                "pr_url": extra.and_then(|e| e.get("pr_url")).cloned().unwrap_or_else(|| json!("")),
                "model": extra.and_then(|e| e.get("model")).cloned().unwrap_or_else(|| json!("")),
                "level": rec.get("level").and_then(|l| l.get("name")).cloned().unwrap_or_else(|| json!("")),
            })
        })
        .collect();
    let failures: Vec<&Value> = records
        .iter()
        .filter(|r| {
            r.get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .contains("Failed to generate")
        })
        .collect();
    let failure_rows: Vec<Value> = failures
        .iter()
        .rev()
        .take(20)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|r| {
            let extra = r.get("_extra").and_then(|v| v.as_object());
            let message = r.get("message").and_then(|m| m.as_str()).unwrap_or("");
            let short: String = message.chars().take(200).collect();
            json!({
                "time": r.get("time").and_then(|t| t.get("repr")).and_then(|v| v.as_str()).unwrap_or(""),
                "command": extra.and_then(|e| e.get("command")).and_then(|v| v.as_str()).unwrap_or(""),
                "model": extra.and_then(|e| e.get("model")).and_then(|v| v.as_str()).unwrap_or(""),
                "message": short,
            })
        })
        .collect();
    json!({
        "total_events": records.len(),
        "failure_count": failures.len(),
        "recent": recent,
        "failures": failure_rows,
    })
}

fn iso_now() -> (String, f64) {
    let now = Utc::now();
    (
        now.to_rfc3339_opts(SecondsFormat::Millis, true),
        now.timestamp_millis() as f64 / 1000.0,
    )
}

/// Append an analytics event in the legacy pr-agent JSONL shape.
pub async fn append_analytics_event(dir: &str, message: &str, extra: &Map<String, Value>) {
    if dir.is_empty() {
        return;
    }
    let (repr, timestamp) = iso_now();
    let rec = json!({
        "text": "",
        "record": {
            "time": { "repr": repr, "timestamp": timestamp },
            "level": { "name": "INFO" },
            "message": message,
            "extra": Value::Object(extra.clone()),
            "_file": "",
        },
    });
    let path = Path::new(dir).join(format!("pr-agent.{}.log", std::process::id()));
    if let Err(err) = tokio::fs::create_dir_all(dir).await {
        tracing::warn!(%err, "analytics directory could not be created");
        return;
    }
    let line = format!("{rec}\n");
    match tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
    {
        Ok(mut file) => {
            use tokio::io::AsyncWriteExt;
            let _ = file.write_all(line.as_bytes()).await;
        }
        Err(err) => tracing::warn!(%err, "analytics log could not be opened"),
    }
}

pub struct BunAnalyticsRecord {
    pub time: String,
    pub repo: String,
    pub pr: i32,
    pub command: String,
    pub model: String,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
    pub markdown_len: usize,
}

pub async fn append_bun_analytics_record(dir: &str, record: &BunAnalyticsRecord) {
    if dir.is_empty() {
        return;
    }
    let value = json!({
        "time": record.time,
        "repo": record.repo,
        "pr": record.pr,
        "command": record.command,
        "model": record.model,
        "prompt_tokens": record.prompt_tokens,
        "completion_tokens": record.completion_tokens,
        "cached_tokens": record.cached_tokens,
        "markdown_len": record.markdown_len,
    });
    if tokio::fs::create_dir_all(dir).await.is_err() {
        return;
    }
    let path = Path::new(dir).join("pr-agent.bun.jsonl");
    if let Ok(mut file) = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
    {
        use tokio::io::AsyncWriteExt;
        let _ = file.write_all(format!("{value}\n").as_bytes()).await;
    }
}

pub fn iso_timestamp_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
