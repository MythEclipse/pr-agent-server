// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * WHICH toolchain a repo resolves its lockfile with, and how that toolchain is
 * made to re-resolve it.
 *
 * DETECTION IS BY LOCKFILE, NEVER BY GUESS. A repo can hold more than one
 * lockfile (a pnpm workspace with a uv sub-project, a bun repo whose CI still
 * runs npm), so the probes return EVERY match and the caller repairs each.
 *
 * THE LOCK BUDGET IS SHORT ON PURPOSE. `install` is the step that can hang on a
 * registry, and it runs inside a tick that holds the worker lock.
 */

use crate::worker::github::{GitHubApi, RequestOpts};

/** One toolchain's repair recipe: what to probe for, and how to re-resolve. */
#[derive(Clone, Copy, Debug)]
pub struct PackageManager {
    /** Stable id, used in workdir names and the report. */
    pub id: &'static str,
    /** Human/tool name for the report line — `pnpm`, `cargo`, … */
    pub label: &'static str,
    /** Lockfile paths (repo-relative, exact tail match) whose presence means this toolchain owns the resolution. */
    pub lockfiles: &'static [&'static str],
    /** The install CI runs with the lockfile frozen — the DIAGNOSIS. */
    pub frozen_install: &'static [&'static str],
    /** The install that re-resolves and writes the lockfile. */
    pub sync_install: &'static [&'static str],
    /** Files the sync install is allowed to leave modified. */
    pub managed: &'static [&'static str],
    /** The commit subject used when this repair pushes. */
    pub commit_message: &'static str,
    /** Seconds `frozenInstall` may take. */
    pub frozen_timeout_sec: u64,
    /** Seconds `syncInstall` may take. */
    pub sync_timeout_sec: u64,
}

/** Every toolchain the worker can repair, in the order they are tried. */
pub const PACKAGE_MANAGERS: &[PackageManager] = &[
    PackageManager {
        id: "bun",
        label: "bun",
        lockfiles: &["bun.lock", "bun.lockb"],
        frozen_install: &["bun", "install", "--frozen-lockfile"],
        sync_install: &["bun", "install"],
        managed: &["bun.lock", "bun.lockb"],
        commit_message: "chore: sync bun.lock after dependabot bump",
        frozen_timeout_sec: 120,
        sync_timeout_sec: 180,
    },
    PackageManager {
        id: "pnpm",
        label: "pnpm",
        lockfiles: &["pnpm-lock.yaml"],
        frozen_install: &["pnpm", "install", "--frozen-lockfile"],
        sync_install: &["pnpm", "install", "--no-frozen-lockfile"],
        managed: &["pnpm-lock.yaml"],
        commit_message: "chore: sync pnpm-lock.yaml after dependabot bump",
        frozen_timeout_sec: 300,
        sync_timeout_sec: 180,
    },
    PackageManager {
        id: "npm",
        label: "npm",
        lockfiles: &["package-lock.json", "npm-shrinkwrap.json"],
        frozen_install: &["npm", "ci"],
        sync_install: &["npm", "install"],
        managed: &["package-lock.json", "npm-shrinkwrap.json"],
        commit_message: "chore: sync package-lock.json after dependabot bump",
        frozen_timeout_sec: 300,
        sync_timeout_sec: 180,
    },
    PackageManager {
        id: "yarn",
        label: "yarn",
        lockfiles: &["yarn.lock"],
        frozen_install: &["yarn", "install", "--frozen-lockfile"],
        sync_install: &["yarn", "install"],
        managed: &["yarn.lock"],
        commit_message: "chore: sync yarn.lock after dependabot bump",
        frozen_timeout_sec: 300,
        sync_timeout_sec: 180,
    },
    PackageManager {
        id: "uv",
        label: "uv",
        lockfiles: &["uv.lock"],
        frozen_install: &["uv", "sync", "--locked"],
        sync_install: &["uv", "lock"],
        managed: &["uv.lock"],
        commit_message: "chore: refresh uv.lock after dependabot bump",
        frozen_timeout_sec: 300,
        sync_timeout_sec: 180,
    },
    PackageManager {
        id: "go",
        label: "go",
        lockfiles: &["go.sum"],
        frozen_install: &["go", "mod", "tidy", "-diff"],
        sync_install: &["go", "mod", "tidy"],
        managed: &["go.sum", "go.mod"],
        commit_message: "chore: sync go.sum after dependabot bump",
        frozen_timeout_sec: 120,
        sync_timeout_sec: 180,
    },
    PackageManager {
        id: "composer",
        label: "composer",
        lockfiles: &["composer.lock"],
        frozen_install: &["composer", "validate", "--no-check-all", "--no-check-publish"],
        sync_install: &["composer", "update", "--lock"],
        managed: &["composer.lock"],
        commit_message: "chore: sync composer.lock after dependabot bump",
        frozen_timeout_sec: 120,
        sync_timeout_sec: 240,
    },
    PackageManager {
        id: "bundler",
        label: "bundler",
        lockfiles: &["Gemfile.lock"],
        frozen_install: &["bundle", "install", "--frozen"],
        sync_install: &["bundle", "lock"],
        managed: &["Gemfile.lock"],
        commit_message: "chore: sync Gemfile.lock after dependabot bump",
        frozen_timeout_sec: 180,
        sync_timeout_sec: 180,
    },
    PackageManager {
        id: "cargo",
        label: "cargo",
        lockfiles: &["Cargo.lock"],
        frozen_install: &["cargo", "metadata", "--locked", "--format-version", "1"],
        sync_install: &["cargo", "update"],
        managed: &["Cargo.lock"],
        commit_message: "chore: sync Cargo.lock after dependabot bump",
        frozen_timeout_sec: 300,
        sync_timeout_sec: 300,
    },
];

/** The row with this id, or `None`. */
pub fn package_manager_by_id(id: &str) -> Option<&'static PackageManager> {
    PACKAGE_MANAGERS.iter().find(|pm| pm.id == id)
}

/** The lockfile a report line names first. */
pub fn primary_lockfile(pm: &PackageManager) -> &'static str {
    pm.lockfiles.first().copied().unwrap_or("")
}

/** The single path `git add` stages for a row that does not stage everything. */
pub fn staged_lockfile(pm: &PackageManager) -> &'static str {
    pm.lockfiles.first().copied().unwrap_or("")
}

/** True when `message` already names this row's primary lockfile. */
pub fn mentions_lockfile(message: &str, pm: &PackageManager) -> bool {
    message.contains(primary_lockfile(pm))
}

/** The last path segment — so a workspace lockfile still counts as itself. */
pub fn path_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/** True when `path` names one of `lockfiles`, anywhere in the tree. */
pub fn path_is_lockfile(path: &str, lockfiles: &[&str]) -> bool {
    lockfiles.iter().any(|lf| path_basename(path) == *lf)
}

/** Every toolchain whose lockfile exists in the repo tree at `sha`. */
pub async fn detect_package_managers(api: &GitHubApi, token: &str, repo: &str, sha: &str) -> Vec<PackageManager> {
    let paths = repo_tree_paths(api, token, repo, sha).await;
    PACKAGE_MANAGERS
        .iter()
        .filter(|pm| paths.iter().any(|path| path_is_lockfile(path, pm.lockfiles)))
        .copied()
        .collect()
}

/**
 * Every path in the repo tree at `sha`, or `[]` when the tree cannot be read.
 */
async fn repo_tree_paths(api: &GitHubApi, token: &str, repo: &str, sha: &str) -> Vec<String> {
    let res = api
        .request(
            "GET",
            &format!("/repos/{repo}/git/trees/{sha}?recursive=1"),
            RequestOpts {
                token: Some(token.to_string()),
                json: None,
                retries: None,
            },
        )
        .await;
    if res.status != 200 {
        return Vec::new();
    }
    let Some(tree) = res.data.get("tree").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    tree.iter()
        .filter_map(|item| item.get("path").and_then(|v| v.as_str()).map(str::to_string))
        .filter(|path| !path.is_empty())
        .collect()
}
