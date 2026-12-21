//! One fork's sync attempt: clone, merge, resolve, push, or open a PR.
//! Port of `legacy/worker/src/sync/fork.ts` (`syncForkRepo`, moved from run.ts).

use crate::worker::deps::WorkerDeps;
use crate::worker::git::{GitRunner, push_ref, redact_credentials};
use crate::worker::github::RequestOpts;
use crate::worker::state::SyncState;
use crate::worker::sync::config::sync_entry;
use crate::worker::sync::merge::{SYNC_TMP_BASE, head, set_sync_identity, sha8, sync_fetch_url, sync_unmerged_files};
use crate::worker::sync::openpr::open_sync_pr;
use crate::worker::sync::resolve::resolve_merge;
use crate::worker::sync::resolve::skip_note;
use crate::worker::sync::types::{OpenPrOpts, ResolveCtx, ResolveOutcome, SyncRequest, SyncResult, SyncStatus};
use serde_json::{Value, json};

const CLONE_TIMEOUT_SEC: u64 = 300;
const REV_PARSE_TIMEOUT_SEC: u64 = 30;
const FETCH_TIMEOUT_SEC: u64 = 300;
const MERGE_TIMEOUT_SEC: u64 = 300;
const CLONE_DETAIL: usize = 200;
const MERGE_ERROR_DETAIL: usize = 200;
const PUSH_DETAIL: usize = 200;
const PUSH_REPORT: usize = 300;

struct WorkdirGuard {
    workdirs: Workdirs,
    workdir: String,
    dry: bool,
}
impl Drop for WorkdirGuard {
    fn drop(&mut self) {
        if !self.dry {
            self.workdirs.remove(&self.workdir);
        }
    }
}

type Workdirs = crate::worker::deps::Workdirs;

fn cred_detail(stderr: &str, n: usize) -> String {
    head(redact_credentials(stderr).trim(), n)
}

/// `sync_fork_repo(...)` — one sync attempt for one fork: clone → merge upstream
/// → internal agent when needed → push (or open a PR when the branch is protected).
///
/// Never throws: every exit returns a `SyncResult`. The workdir is removed on
/// every non-dry exit (mirroring the Python `finally`).
pub async fn sync_fork_repo(
    deps: &WorkerDeps,
    req: &SyncRequest,
    state: &mut SyncState,
    cfg: &crate::worker::sync::config::SyncConfig,
    dry: bool,
) -> SyncResult {
    let deps_for_run = deps.clone();
    let run_closure =
        move |args: &[String], cwd: Option<&str>, timeout: Option<u64>| deps_for_run.run(args, cwd, timeout);
    let git_runner: &GitRunner = &run_closure;
    let workdirs = deps.workdirs();
    let workdir = format!("{}/{}", SYNC_TMP_BASE, req.fork.replace('/', "_"));
    let _guard = WorkdirGuard {
        workdirs: workdirs.clone(),
        workdir: workdir.clone(),
        dry,
    };

    if workdirs.exists(&workdir) {
        workdirs.remove(&workdir);
    }
    workdirs.mkdir(SYNC_TMP_BASE);

    let clone = deps.run(
        &vec![
            "clone".to_string(),
            crate::worker::git::credential_url(&req.token, &req.fork),
            workdir.clone(),
            "--branch".to_string(),
            req.local_branch.clone(),
        ],
        None,
        Some(CLONE_TIMEOUT_SEC),
    );
    if clone.code != 0 {
        {
            let e = sync_entry(state, &req.fork);
            e.insert("last_sync_ts".to_string(), Value::from(deps.now_secs()));
        }
        if !dry {
            deps.save_sync_state(state);
        }
        return (
            SyncStatus::Error,
            format!("clone failed: {}", cred_detail(&clone.stderr, CLONE_DETAIL)),
        );
    }

    set_sync_identity(git_runner, &workdir);
    let pre_merge_sha = deps
        .run(
            &vec!["rev-parse".to_string(), "HEAD".to_string()],
            Some(&workdir),
            Some(REV_PARSE_TIMEOUT_SEC),
        )
        .stdout
        .trim()
        .to_string();

    let upstream_ref = format!("refs/remotes/upstream/{}", req.upstream_branch);
    let fetch = deps.run(
        &vec![
            "fetch".to_string(),
            "--no-tags".to_string(),
            sync_fetch_url(&req.parent, &deps.fetch_gh_token()),
            format!("{}:{}", req.upstream_branch, upstream_ref),
        ],
        Some(&workdir),
        Some(FETCH_TIMEOUT_SEC),
    );
    if fetch.code != 0 {
        {
            let e = sync_entry(state, &req.fork);
            e.insert("last_sync_ts".to_string(), Value::from(deps.now_secs()));
        }
        if !dry {
            deps.save_sync_state(state);
        }
        return (
            SyncStatus::Error,
            format!("upstream fetch failed: {}", cred_detail(&fetch.stderr, CLONE_DETAIL)),
        );
    }

    let merge = deps.run(
        &vec!["merge".to_string(), upstream_ref.clone(), "--no-edit".to_string()],
        Some(&workdir),
        Some(MERGE_TIMEOUT_SEC),
    );
    let conflicted = sync_unmerged_files(git_runner, &workdir);
    if merge.code != 0 && conflicted.is_empty() {
        {
            let e = sync_entry(state, &req.fork);
            e.insert("last_sync_ts".to_string(), Value::from(deps.now_secs()));
        }
        if !dry {
            deps.save_sync_state(state);
        }
        let combined = format!("{}{}", merge.stderr, merge.stdout);
        return (
            SyncStatus::Error,
            format!(
                "merge error: {}",
                head(redact_credentials(&combined).trim(), MERGE_ERROR_DETAIL)
            ),
        );
    }

    let resolution = match resolve_merge(
        deps,
        state,
        &req.fork,
        &req.upstream_sha,
        cfg,
        dry,
        git_runner,
        &workdir,
        &conflicted,
        &ResolveCtx {
            fork: req.fork.clone(),
            parent: req.parent.clone(),
            upstream_branch: req.upstream_branch.clone(),
            local_branch: req.local_branch.clone(),
            pre_merge_sha: pre_merge_sha.clone(),
        },
    )
    .await
    {
        ResolveOutcome::ConflictFailed { detail } => return (SyncStatus::ConflictFailed, detail),
        ResolveOutcome::Resolved { resolution } => resolution,
    };

    let still_unmerged = sync_unmerged_files(git_runner, &workdir);
    if !still_unmerged.is_empty() {
        return (
            SyncStatus::ConflictFailed,
            skip_note(
                deps,
                state,
                &req.fork,
                deps.now_secs(),
                &req.upstream_sha,
                dry,
                &format!(
                    "unmerged paths remain: {}",
                    still_unmerged.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                ),
            ),
        );
    }

    let merged_sha = deps
        .run(
            &vec!["rev-parse".to_string(), "HEAD".to_string()],
            Some(&workdir),
            Some(REV_PARSE_TIMEOUT_SEC),
        )
        .stdout
        .trim()
        .to_string();

    if dry {
        let protection = deps
            .api
            .request(
                "GET",
                &format!("/repos/{}/branches/{}/protection", req.fork, req.local_branch),
                RequestOpts {
                    token: Some(req.token.clone()),
                    ..Default::default()
                },
            )
            .await;
        if protection.status == 200 {
            return (
                SyncStatus::PrPath,
                format!(
                    "protected branch detected ({}) — would open an upstream-sync PR",
                    req.local_branch
                ),
            );
        }
        return (
            SyncStatus::Dry,
            format!(
                "prepared in {} — pre_merge {}, upstream {}, head {}, {}",
                workdir,
                sha8(&pre_merge_sha),
                sha8(&req.upstream_sha),
                sha8(&merged_sha),
                resolution,
            ),
        );
    }

    let pat = deps.fetch_gh_token();
    let pushed = push_ref(
        &workdir,
        &req.fork,
        "HEAD",
        &format!("refs/heads/{}", req.local_branch),
        &req.token,
        false,
        None,
        &pat,
        Some(git_runner),
    );

    if pushed.ok {
        {
            let e = sync_entry(state, &req.fork);
            e.insert("last_sync_ts".to_string(), Value::from(deps.now_secs()));
            e.insert("last_attempt_sha".to_string(), Value::from(req.upstream_sha.clone()));
            e.insert(
                "last_merged_upstream_sha".to_string(),
                Value::from(req.upstream_sha.clone()),
            );
            e.insert("skip_reason".to_string(), Value::from(""));
            e.insert("notified".to_string(), Value::from(false));
            e.insert(
                "pending_verify".to_string(),
                Value::from(json!({
                    "sha": merged_sha,
                    "pre_merge_sha": pre_merge_sha,
                    "branch": req.local_branch,
                    "pushed_at": deps.now_secs(),
                })),
            );
        }
        deps.save_sync_state(state);
        return (
            SyncStatus::Synced,
            format!(
                "{} upstream commit(s) merged into {} ({}); head {}; {}",
                req.merge_count,
                req.local_branch,
                resolution,
                sha8(&merged_sha),
                pushed.detail,
            ),
        );
    }

    if pushed.protected {
        let opts = OpenPrOpts {
            now: deps.now_secs(),
            fetch_gh_token: deps.fetch_gh_token(),
        };
        let pr_num = open_sync_pr(
            git_runner,
            &deps.api,
            &req.token,
            &workdir,
            &req.fork,
            &req.parent,
            &req.local_branch,
            &req.upstream_branch,
            &req.upstream_sha,
            req.merge_count,
            req.divergence,
            &resolution,
            opts,
        )
        .await;
        if pr_num != 0 {
            {
                let e = sync_entry(state, &req.fork);
                e.insert("last_sync_ts".to_string(), Value::from(deps.now_secs()));
                e.insert("last_attempt_sha".to_string(), Value::from(req.upstream_sha.clone()));
                e.insert("last_merged_upstream_sha".to_string(), Value::from(""));
                e.insert("skip_reason".to_string(), Value::from(""));
                e.insert("notified".to_string(), Value::from(false));
            }
            deps.save_sync_state(state);
            return (
                SyncStatus::PrOpened,
                format!(
                    "{} is protected — opened PR #{} ({} upstream commit(s), {})",
                    req.local_branch, pr_num, req.merge_count, resolution,
                ),
            );
        }
        {
            let e = sync_entry(state, &req.fork);
            e.insert("last_sync_ts".to_string(), Value::from(deps.now_secs()));
        }
        if !dry {
            deps.save_sync_state(state);
        }
        return (
            SyncStatus::PushFailed,
            format!(
                "protected branch and PR creation failed: {}",
                head(&pushed.detail, PUSH_DETAIL)
            ),
        );
    }

    {
        let e = sync_entry(state, &req.fork);
        e.insert("last_sync_ts".to_string(), Value::from(deps.now_secs()));
        e.insert("last_attempt_sha".to_string(), Value::from(req.upstream_sha.clone()));
        e.insert(
            "skip_reason".to_string(),
            Value::from(head(&pushed.detail, PUSH_DETAIL)),
        );
        e.insert("notified".to_string(), Value::from(false));
    }
    deps.save_sync_state(state);
    (SyncStatus::PushFailed, head(&pushed.detail, PUSH_REPORT))
}
