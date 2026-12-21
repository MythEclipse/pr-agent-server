use std::collections::HashSet;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn fix_state_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Per-PR record (`skip_reason` absent, not null, when there is no skip).
pub type PrEntry = Map<String, Value>;
/// `{ "owner/repo": { "<pr>": PrEntry } }`
pub type FixState = Map<String, Value>;
/// Sync bookkeeping per fork.
pub type SyncState = Map<String, Value>;

pub const FIX_STATE_FILE: &str = "/tmp/pr-queue-fix-state.json";
pub const SYNC_STATE_FILE: &str = "/tmp/pr-queue-sync-state.json";
pub const PRUNE_THRESHOLD: usize = 5;

fn str_field(entry: &PrEntry, key: &str) -> Option<String> {
    entry.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn num_field(entry: &PrEntry, key: &str) -> Option<i64> {
    match entry.get(key) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn set_num(entry: &mut PrEntry, key: &str, value: i64) {
    entry.insert(key.to_string(), Value::from(value));
}

/// Get the per-PR entry, creating it if absent, and migrate the legacy
/// `{repo: {pr: "sha"}}` bare-string form to the dict form in place.
pub fn pr_entry<'a>(state: &'a mut FixState, repo: &str, pr: &str) -> &'a mut PrEntry {
    let repo_value = state
        .entry(repo.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !repo_value.is_object() {
        *repo_value = Value::Object(Map::new());
    }
    let repo_map = repo_value.as_object_mut().expect("repo state is an object");
    let migrate = match repo_map.get(pr) {
        Some(Value::String(sha)) => Some(sha.clone()),
        Some(Value::Object(_)) => None,
        _ => {
            repo_map.insert(pr.to_string(), Value::Object(Map::new()));
            None
        }
    };
    if let Some(sha) = migrate {
        let mut entry = Map::new();
        entry.insert("sha".to_string(), Value::String(sha));
        entry.insert("notified".to_string(), Value::Bool(false));
        repo_map.insert(pr.to_string(), Value::Object(entry));
    }
    repo_map
        .get_mut(pr)
        .and_then(|v| v.as_object_mut())
        .expect("pr entry is an object")
}

fn read_json_tolerant(file: &str) -> Map<String, Value> {
    match fs::read_to_string(file) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
        Err(_) => Map::new(),
    }
}

fn write_json_atomic(file: &str, payload: &str) -> std::io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = format!("{file}.{}.{seq}.tmp", std::process::id());
    fs::write(&tmp, payload)?;
    match fs::rename(&tmp, file) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

pub fn load_fix_state(file: Option<&str>) -> FixState {
    read_json_tolerant(file.unwrap_or(FIX_STATE_FILE))
}

/// Compact, no indent.
pub fn save_fix_state(file: &str, state: &FixState) {
    let _guard = fix_state_lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(payload) = serde_json::to_string(state) {
        let _ = write_json_atomic(file, &payload);
    }
}

/// Merge a single `(repo, pr)` entry onto the latest on-disk fix state under a
/// process lock so concurrent PR tasks never overwrite each other's updates.
pub fn save_fix_state_entry(file: &str, repo: &str, pr: &str, entry: Option<&Value>) {
    let _guard = fix_state_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut disk = read_json_tolerant(file);
    if let Some(entry) = entry {
        let repo_obj = disk
            .entry(repo.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !repo_obj.is_object() {
            *repo_obj = Value::Object(Map::new());
        }
        if let Some(map) = repo_obj.as_object_mut() {
            map.insert(pr.to_string(), entry.clone());
        }
    } else if let Some(Value::Object(map)) = disk.get_mut(repo) {
        map.remove(pr);
        if map.is_empty() {
            disk.remove(repo);
        }
    }
    if let Ok(payload) = serde_json::to_string(&disk) {
        let _ = write_json_atomic(file, &payload);
    }
}

/// Prune closed/merged PR entries from the latest on-disk fix state under the
/// same lock used by per-PR merges, returning the number of removed entries.
pub fn prune_closed_fix_state_file(file: &str, open_prs: &HashSet<String>, threshold: Option<usize>) -> usize {
    let _guard = fix_state_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut disk = read_json_tolerant(file);
    let removed = prune_closed_fix_state(&mut disk, open_prs, threshold);
    if removed > 0 {
        if let Ok(payload) = serde_json::to_string(&disk) {
            let _ = write_json_atomic(file, &payload);
        }
    }
    removed
}

pub fn load_sync_state(file: Option<&str>) -> SyncState {
    read_json_tolerant(file.unwrap_or(SYNC_STATE_FILE))
}

/// indent=1, mirroring Python's `json.dumps(state, indent=1)`.
pub fn save_sync_state(file: &str, state: &SyncState) {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    if serde::Serialize::serialize(state, &mut serializer).is_ok() {
        let _ = write_json_atomic(file, &String::from_utf8_lossy(&out));
    }
}

/// Record a failed attempt at `head_sha` and return the running count.
pub fn bump_attempt(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> i64 {
    let entry = pr_entry(state, repo, pr);
    let prior = if str_field(entry, "attempt_sha").as_deref() == Some(head_sha) {
        num_field(entry, "attempts").unwrap_or(0)
    } else {
        0
    };
    let next = prior + 1;
    entry.insert("attempt_sha".to_string(), Value::String(head_sha.to_string()));
    set_num(entry, "attempts", next);
    next
}

pub fn attempt_count(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> i64 {
    let entry = pr_entry(state, repo, pr);
    if str_field(entry, "attempt_sha").as_deref() != Some(head_sha) {
        return 0;
    }
    num_field(entry, "attempts").unwrap_or(0)
}

pub fn bump_budget_run(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> i64 {
    let entry = pr_entry(state, repo, pr);
    let prior = if str_field(entry, "budget_sha").as_deref() == Some(head_sha) {
        num_field(entry, "budget_runs").unwrap_or(0)
    } else {
        0
    };
    let next = prior + 1;
    entry.insert("budget_sha".to_string(), Value::String(head_sha.to_string()));
    set_num(entry, "budget_runs", next);
    next
}

pub fn budget_run_count(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> i64 {
    let entry = pr_entry(state, repo, pr);
    if str_field(entry, "budget_sha").as_deref() != Some(head_sha) {
        return 0;
    }
    num_field(entry, "budget_runs").unwrap_or(0)
}

pub fn bump_conflict_run(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> i64 {
    let entry = pr_entry(state, repo, pr);
    let prior = if str_field(entry, "conflict_sha").as_deref() == Some(head_sha) {
        num_field(entry, "conflict_runs").unwrap_or(0)
    } else {
        0
    };
    let next = prior + 1;
    entry.insert("conflict_sha".to_string(), Value::String(head_sha.to_string()));
    set_num(entry, "conflict_runs", next);
    next
}

pub fn conflict_run_count(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> i64 {
    let entry = pr_entry(state, repo, pr);
    if str_field(entry, "conflict_sha").as_deref() != Some(head_sha) {
        return 0;
    }
    num_field(entry, "conflict_runs").unwrap_or(0)
}

pub fn bad_bump_reason(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> Option<String> {
    let entry = pr_entry(state, repo, pr);
    if str_field(entry, "bad_bump_sha").as_deref() != Some(head_sha) {
        return None;
    }
    str_field(entry, "bad_bump")
}

pub fn mark_bad_bump(
    state: &mut FixState,
    repo: &str,
    pr: &str,
    head_sha: &str,
    reason: &str,
    file: Option<&str>,
) -> PrEntry {
    {
        let entry = pr_entry(state, repo, pr);
        entry.insert("bad_bump".to_string(), Value::String(reason.to_string()));
        entry.insert("bad_bump_sha".to_string(), Value::String(head_sha.to_string()));
    }
    if let Some(file) = file {
        save_fix_state(file, state);
    }
    pr_entry(state, repo, pr).clone()
}

pub fn prune_closed_fix_state(state: &mut FixState, open_prs: &HashSet<String>, threshold: Option<usize>) -> usize {
    let threshold = threshold.unwrap_or(PRUNE_THRESHOLD);
    if open_prs.is_empty() || open_prs.len() <= threshold {
        return 0;
    }
    let mut removed = 0;
    let repos: Vec<String> = state.keys().cloned().collect();
    for repo in repos {
        let mut empty = false;
        if let Some(Value::Object(prs)) = state.get_mut(&repo) {
            let keys: Vec<String> = prs.keys().cloned().collect();
            for key in keys {
                if !open_prs.contains(&format!("{repo}/{key}")) {
                    prs.remove(&key);
                    removed += 1;
                }
            }
            empty = prs.is_empty();
        }
        if empty {
            state.remove(&repo);
        }
    }
    removed
}

pub fn already_fixed(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> bool {
    str_field(pr_entry(state, repo, pr), "sha").as_deref() == Some(head_sha)
}

pub fn should_retry_ai_fix(state: &mut FixState, repo: &str, pr: &str, head_sha: &str, author: &str) -> bool {
    if !already_fixed(state, repo, pr, head_sha) {
        return false;
    }
    if author != "dependabot[bot]" {
        return false;
    }
    num_field(pr_entry(state, repo, pr), "fix_commits").unwrap_or(0) == 0
}

pub fn mark_fixed(
    state: &mut FixState,
    repo: &str,
    pr: &str,
    head_sha: &str,
    commits: i64,
    file: Option<&str>,
) -> PrEntry {
    {
        let entry = pr_entry(state, repo, pr);
        entry.insert("sha".to_string(), Value::String(head_sha.to_string()));
        set_num(entry, "fix_commits", commits);
        entry.remove("skip_reason");
        entry.insert("notified".to_string(), Value::Bool(false));
        entry.remove("attempts");
        entry.remove("attempt_sha");
        entry.remove("budget_runs");
        entry.remove("budget_sha");
        entry.remove("conflict_runs");
        entry.remove("conflict_sha");
    }
    if let Some(file) = file {
        save_fix_state(file, state);
    }
    pr_entry(state, repo, pr).clone()
}

pub fn get_skip_reason(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> Option<String> {
    let entry = pr_entry(state, repo, pr);
    if str_field(entry, "sha").as_deref() == Some(head_sha) {
        str_field(entry, "skip_reason")
    } else {
        None
    }
}

pub fn mark_skip(
    state: &mut FixState,
    repo: &str,
    pr: &str,
    head_sha: &str,
    reason: &str,
    file: Option<&str>,
) -> PrEntry {
    {
        let entry = pr_entry(state, repo, pr);
        if str_field(entry, "sha").as_deref() != Some(head_sha) {
            entry.insert("notified".to_string(), Value::Bool(false));
        }
        entry.insert("sha".to_string(), Value::String(head_sha.to_string()));
        entry.insert("skip_reason".to_string(), Value::String(reason.to_string()));
        entry.remove("attempts");
        entry.remove("attempt_sha");
        entry.remove("conflict_runs");
        entry.remove("conflict_sha");
    }
    if let Some(file) = file {
        save_fix_state(file, state);
    }
    pr_entry(state, repo, pr).clone()
}

pub fn was_skip_notified(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> bool {
    let entry = pr_entry(state, repo, pr);
    let notified = entry.get("notified").and_then(|v| v.as_bool()).unwrap_or(false);
    notified && str_field(entry, "sha").as_deref() == Some(head_sha)
}

pub fn mark_skip_notified(state: &mut FixState, repo: &str, pr: &str, file: Option<&str>) -> PrEntry {
    {
        let entry = pr_entry(state, repo, pr);
        entry.insert("notified".to_string(), Value::Bool(true));
    }
    if let Some(file) = file {
        save_fix_state(file, state);
    }
    pr_entry(state, repo, pr).clone()
}

pub fn rebase_step_at(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> Option<String> {
    let entry = pr_entry(state, repo, pr);
    if str_field(entry, "rebase_requested_sha").as_deref() == Some(head_sha) {
        str_field(entry, "rebase_step")
    } else {
        None
    }
}

pub fn rebase_requested_at(state: &mut FixState, repo: &str, pr: &str, head_sha: &str) -> Option<i64> {
    let entry = pr_entry(state, repo, pr);
    if str_field(entry, "rebase_requested_sha").as_deref() != Some(head_sha) {
        return None;
    }
    num_field(entry, "rebase_requested_at")
}

pub fn mark_rebase_step(
    state: &mut FixState,
    repo: &str,
    pr: &str,
    head_sha: &str,
    step: &str,
    file: Option<&str>,
    now_sec: Option<i64>,
) -> PrEntry {
    {
        let entry = pr_entry(state, repo, pr);
        entry.insert("rebase_requested_sha".to_string(), Value::String(head_sha.to_string()));
        entry.insert("rebase_step".to_string(), Value::String(step.to_string()));
        entry.remove("rebase_fail_sha");
        entry.remove("rebase_fail_step");
        entry.remove("rebase_fail_count");
        match now_sec {
            Some(now) => set_num(entry, "rebase_requested_at", now),
            None => {
                entry.remove("rebase_requested_at");
            }
        }
    }
    if let Some(file) = file {
        save_fix_state(file, state);
    }
    pr_entry(state, repo, pr).clone()
}

pub fn bump_rebase_failure(state: &mut FixState, repo: &str, pr: &str, head_sha: &str, step: &str) -> i64 {
    let entry = pr_entry(state, repo, pr);
    let same = str_field(entry, "rebase_fail_sha").as_deref() == Some(head_sha)
        && str_field(entry, "rebase_fail_step").as_deref() == Some(step);
    if !same {
        entry.insert("rebase_fail_sha".to_string(), Value::String(head_sha.to_string()));
        entry.insert("rebase_fail_step".to_string(), Value::String(step.to_string()));
        set_num(entry, "rebase_fail_count", 0);
    }
    let next = num_field(entry, "rebase_fail_count").unwrap_or(0) + 1;
    set_num(entry, "rebase_fail_count", next);
    next
}
