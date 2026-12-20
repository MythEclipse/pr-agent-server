//! Merge mechanics for the upstream sync — port of `legacy/worker/src/sync/merge.ts`.

use crate::worker::deps::Workdirs;
use crate::worker::git::{self, GitRunner, push_ref, redact_credentials};
use crate::worker::sync::types::{MergeOutcome, RevertArgs, RevertOutcome};
use serde_json::Value;

/// `SYNC_PR_PREFIX` (Python line 987).
pub const SYNC_PR_PREFIX: &str = "upstream-sync-";
/// `SYNC_TMP_BASE` (Python line 986).
pub const SYNC_TMP_BASE: &str = "/tmp/pr-queue-sync-work";
/// `SYNC_CLAUDE_TIMEOUT` (Python line 988).
const SYNC_AGENT_TIMEOUT: u64 = 3600;
/// `git grep -E '^(<<<<<<<(\s.*)?|>>>>>>>(\s.*)?|=======)$'` (line 1329), verbatim.
const CONFLICT_MARKER_PATTERN: &str = r"^(<<<<<<<(\s.*)?|>>>>>>>(\s.*)?|=======)$";
/// One budget per Python `subprocess.run(..., timeout=N)`.
const UNMERGED_TIMEOUT_SEC: u64 = 60;
const MARKER_TIMEOUT_SEC: u64 = 60;
const FINISH_ADD_TIMEOUT_SEC: u64 = 120;
const FINISH_COMMIT_TIMEOUT_SEC: u64 = 120;
const DIRTY_STATUS_TIMEOUT_SEC: u64 = 60;
const DIRTY_ADD_TIMEOUT_SEC: u64 = 120;
const DIRTY_COMMIT_TIMEOUT_SEC: u64 = 120;
const REVERT_CLONE_TIMEOUT_SEC: u64 = 300;
const REVERT_CATFILE_TIMEOUT_SEC: u64 = 60;
/// `[:5]` in both refusal messages — a cap, not a filter.
const FILE_CAP: usize = 5;
const REVERT_CLONE_DETAIL: usize = 160;
const REVERT_PUSH_DETAIL: usize = 200;
const COMMIT_DETAIL: usize = 200;

/// `head(text, n)` — first `n` Unicode code points (Python `[:n]`).
pub fn head(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// `sha8(s)` — first 8 chars, safe for short strings.
pub fn sha8(s: &str) -> &str {
    &s[..8.min(s.len())]
}

/// `encode_uri_component(s)` — JS `encodeURIComponent` subset for path segments.
pub(crate) fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'!'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(b as char),
            _ => {
                out.push('%');
                out.push_str(&format!("{:02X}", b));
            }
        }
    }
    out
}

fn lines(stdout: &str) -> Vec<String> {
    stdout
        .split('\n')
        .map(|f| f.trim().to_string())
        .filter(|f| !f.is_empty())
        .collect()
}

/// `_sync_unmerged_files(workdir)` — the paths git still considers unmerged.
pub fn sync_unmerged_files(run: &dyn GitRunner, workdir: &str) -> Vec<String> {
    let r = run(
        &vec![
            "diff".to_string(),
            "--name-only".to_string(),
            "--diff-filter=U".to_string(),
        ],
        Some(workdir),
        Some(UNMERGED_TIMEOUT_SEC),
    );
    lines(&r.stdout)
}

/// `_sync_has_conflict_markers(workdir)` — tracked files that still contain
/// conflict markers. The three-way branch on the exit code is load-bearing.
pub fn sync_has_conflict_markers(run: &dyn GitRunner, workdir: &str) -> Vec<String> {
    let r = run(
        &vec![
            "grep".to_string(),
            "-l".to_string(),
            "-E".to_string(),
            CONFLICT_MARKER_PATTERN.to_string(),
        ],
        Some(workdir),
        Some(MARKER_TIMEOUT_SEC),
    );
    if r.code != 0 && r.code != 1 {
        return Vec::new();
    }
    lines(&r.stdout)
}

/// `_sync_finish_merge(workdir)` — complete an in-progress merge once every
/// conflict is resolved.
pub fn sync_finish_merge(run: &dyn GitRunner, workdir: &str) -> MergeOutcome {
    let unmerged = sync_unmerged_files(run, workdir);
    if !unmerged.is_empty() {
        return MergeOutcome {
            ok: false,
            detail: format!(
                "{} file(s) still unmerged: {}",
                unmerged.len(),
                unmerged
                    .iter()
                    .take(FILE_CAP)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
    }
    let marked = sync_has_conflict_markers(run, workdir);
    if !marked.is_empty() {
        return MergeOutcome {
            ok: false,
            detail: format!(
                "conflict markers left in: {}",
                marked
                    .iter()
                    .take(FILE_CAP)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
    }
    run(
        &vec!["add".to_string(), "-A".to_string()],
        Some(workdir),
        Some(FINISH_ADD_TIMEOUT_SEC),
    );
    let r = run(
        &vec!["commit".to_string(), "--no-edit".to_string()],
        Some(workdir),
        Some(FINISH_COMMIT_TIMEOUT_SEC),
    );
    if r.code != 0 {
        let combined = format!("{}{}", r.stdout, r.stderr).to_lowercase();
        if combined.contains("nothing to commit") {
            return MergeOutcome {
                ok: true,
                detail: String::new(),
            };
        }
        // Byte-for-byte: `((r.stderr or r.stdout or "").strip()[:200]`.
        let detail = format!("{}{}", r.stderr, r.stdout);
        return MergeOutcome {
            ok: false,
            detail: head(detail.trim(), COMMIT_DETAIL),
        };
    }
    MergeOutcome {
        ok: true,
        detail: String::new(),
    }
}

/// `_sync_commit_if_dirty(workdir, message)` — commit pending edits from a
/// quality pass. Returns true if a commit was created.
pub fn sync_commit_if_dirty(run: &dyn GitRunner, workdir: &str, message: &str) -> bool {
    let st = run(
        &vec!["status".to_string(), "--porcelain".to_string()],
        Some(workdir),
        Some(DIRTY_STATUS_TIMEOUT_SEC),
    );
    if st.stdout.trim().is_empty() {
        return false;
    }
    run(
        &vec!["add".to_string(), "-A".to_string()],
        Some(workdir),
        Some(DIRTY_ADD_TIMEOUT_SEC),
    );
    run(
        &vec![
            "commit".to_string(),
            "--message".to_string(),
            message.to_string(),
        ],
        Some(workdir),
        Some(DIRTY_COMMIT_TIMEOUT_SEC),
    );
    true
}

/// The credentialed clone URL — byte-identical redacted placeholder
/// (`https://x-access-token:***`), matching `git.rs`'s `credential_url`.
pub(crate) fn credential_url(_token: &str, _repo: &str) -> String {
    "https://x-access-token:***".to_string()
}

/// `_sync_fetch_url(parent)` — PAT when available, plain HTTPS otherwise.
pub fn sync_fetch_url(parent: &str, pat: &str) -> String {
    if pat.is_empty() {
        format!("https://github.com/{parent}.git")
    } else {
        credential_url(pat, parent)
    }
}

/// `_sync_revert_merge(...)` — force the fork branch back to the pre-merge
/// commit. SHA-guarded by the caller.
pub fn sync_revert_merge(
    run: &dyn GitRunner,
    workdirs: &Workdirs,
    args: RevertArgs,
) -> RevertOutcome {
    if args.expected_head_sha.is_empty() || args.pre_merge_sha.is_empty() {
        return RevertOutcome {
            ok: false,
            detail: "missing rollback commit identity".to_string(),
        };
    }
    let fork = &args.fork;
    let dir = format!("{}/{}_revert", SYNC_TMP_BASE, fork.replace('/', "_"));

    struct RevertGuard {
        workdirs: Workdirs,
        dir: String,
    }
    impl Drop for RevertGuard {
        fn drop(&mut self) {
            self.workdirs.remove(&self.dir);
        }
    }
    let _guard = RevertGuard {
        workdirs: workdirs.clone(),
        dir: dir.clone(),
    };

    if workdirs.exists(&dir) {
        workdirs.remove(&dir);
    }
    workdirs.mkdir(SYNC_TMP_BASE);

    let clone_url = if args.app_token.is_empty() {
        format!("https://github.com/{fork}.git")
    } else {
        credential_url(&args.app_token, fork)
    };
    let r = run(
        &vec![
            "clone".to_string(),
            clone_url,
            dir.clone(),
            "--branch".to_string(),
            args.branch.clone(),
        ],
        None,
        Some(REVERT_CLONE_TIMEOUT_SEC),
    );
    if r.code != 0 {
        return RevertOutcome {
            ok: false,
            detail: format!(
                "revert clone failed: {}",
                head(redact_credentials(&r.stderr).trim(), REVERT_CLONE_DETAIL)
            ),
        };
    }
    let have = run(
        &vec![
            "cat-file".to_string(),
            "-e".to_string(),
            format!("{}{{commit}}", args.pre_merge_sha),
        ],
        Some(&dir),
        Some(REVERT_CATFILE_TIMEOUT_SEC),
    );
    if have.code != 0 {
        return RevertOutcome {
            ok: false,
            detail: format!(
                "pre-merge commit {} not found in clone",
                sha8(&args.pre_merge_sha)
            ),
        };
    }
    let pat = args.fetch_gh_token.as_ref().map(|f| f()).unwrap_or_default();
    let pushed = push_ref(
        &dir,
        fork,
        &args.pre_merge_sha,
        &format!("refs/heads/{}", args.branch),
        &args.app_token,
        true,
        Some(&args.expected_head_sha),
        &pat,
        Some(run),
    );
    if pushed.ok {
        return RevertOutcome {
            ok: true,
            detail: format!(
                "reverted {} to {} ({})",
                args.branch,
                sha8(&args.pre_merge_sha),
                args.reason
            ),
        };
    }
    RevertOutcome {
        ok: false,
        detail: format!("revert push failed: {}", head(&pushed.detail, REVERT_PUSH_DETAIL)),
    }
}

/// `setSyncIdentity(run, workdir)` — bot identity for a sync workdir (30s
/// budget, not `set_bot_identity`'s 10s).
pub fn set_sync_identity(run: &dyn GitRunner, workdir: &str) {
    let budget = 30;
    run(
        &vec![
            "config".to_string(),
            "user.name".to_string(),
            "mytheclipsebotreview".to_string(),
        ],
        Some(workdir),
        Some(budget),
    );
    run(
        &vec![
            "config".to_string(),
            "user.email".to_string(),
            "bot@users.noreply.github.com".to_string(),
        ],
        Some(workdir),
        Some(budget),
    );
}

/// `RESOLVING_LINE` — the conflict pass report line (Python line 1570).
pub fn resolving_line(n: usize) -> String {
    format!(
        "      🤖 resolving {} conflict(s) with Hermes (up to {}s)...",
        n, SYNC_AGENT_TIMEOUT
    )
}

/// `QUALITY_LINE` — the quality pass report line (Python line 1612).
pub fn quality_line(n: usize) -> String {
    format!("      🤖 Hermes quality pass on {} merged file(s)...", n)
}

/// `SALVAGE_LINE` — the salvage report line (Python line 1583).
pub const SALVAGE_LINE: &str = "      ♻️ agent call ended early but the merge is complete — salvaged";
