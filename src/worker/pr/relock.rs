// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * The lockfile re-resolve-and-push flow for trivial (dependabot) PRs — ONE flow,
 * parameterised by a `PackageManager` row from `./managers`.
 *
 * THE PYTHON'S PARITY CONTRACT IS KEPT. For the bun and uv rows the summary
 * strings, the TAIL-then-HEAD truncation order (`stderr[-300:]` then `[:100]`),
 * the per-site widths, the argv and the workdir names are byte-identical to
 * what shipped, because a summary string is read on an ops channel and several
 * are contracts.
 *
 * The frozen install is the DIAGNOSIS, not a step: if it SUCCEEDS the lockfile
 * was never the problem, and the right answer is to say so and stop rather than
 * re-resolve a consistent lockfile and push the noise.
 */

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::worker::deps::WorkerDeps;
use crate::worker::git::GitResult;
use crate::worker::pr::lockfix::{TMP_BASE, clone_pr, head, reportable};
use crate::worker::pr::managers::PackageManager;

// ── Timeout budgets ─────────────────────────────────────────────────────────
// One per Python `subprocess.run(..., timeout=N)`, each with its line cited.
const FETCH_TIMEOUT_SEC: u64 = 30;
const MERGE_TIMEOUT_SEC: u64 = 30;
const ABORT_TIMEOUT_SEC: u64 = 15;
const DIFF_TIMEOUT_SEC: u64 = 15;
const ADD_TIMEOUT_SEC: u64 = 15;
const COMMIT_TIMEOUT_SEC: u64 = 30;
const PUSH_TIMEOUT_SEC: u64 = 60;
/** Python `clone ... "--depth", "5"` — the uv lockfix clone only. */
const LOCKFIX_DEPTH: u32 = 5;

// ── Summary slice widths, one per Python site ───────────────────────────────
const STDERR_TAIL: usize = 300; // `stderr[-300:]`
const DETAIL: usize = 100; // `[:100]` of that tail
const CLONE_DETAIL: usize = 200; // the bun clone site only
const FILE_CAP: usize = 3; // `changed[:3]`

fn changed_paths(stdout: &str) -> Vec<String> {
    stdout
        .split('\n')
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
        .map(str::to_string)
        .collect()
}

/// The outcome every branch of `fix_lockfile` returns.
#[derive(Clone, Debug)]
pub struct LockfixResult {
    pub ok: bool,
    pub summary: String,
}

/// How one toolchain's clone is merged, staged and reported.
struct FlowShape {
    depth: Option<u32>,
    merge_flags: &'static [&'static str],
    stage_all: bool,
    tolerate_nothing_to_commit: bool,
    clone_detail_width: usize,
    clone_detail: bool,
    probe_first: bool,
}

const SHAPES_BUN: FlowShape = FlowShape {
    depth: None,
    merge_flags: &["--no-edit", "--no-ff"],
    stage_all: false,
    tolerate_nothing_to_commit: true,
    clone_detail_width: CLONE_DETAIL,
    clone_detail: true,
    probe_first: true,
};

const SHAPES_UV: FlowShape = FlowShape {
    depth: Some(LOCKFIX_DEPTH),
    merge_flags: &["--no-edit"],
    stage_all: true,
    tolerate_nothing_to_commit: false,
    clone_detail_width: DETAIL,
    clone_detail: false,
    probe_first: false,
};

const DEFAULT_SHAPE: FlowShape = FlowShape {
    depth: Some(LOCKFIX_DEPTH),
    merge_flags: &["--no-edit"],
    stage_all: false,
    tolerate_nothing_to_commit: false,
    clone_detail_width: DETAIL,
    clone_detail: true,
    probe_first: true,
};

fn shape_of(pm: &PackageManager) -> &'static FlowShape {
    if pm.id == "bun" {
        &SHAPES_BUN
    } else if pm.id == "uv" {
        &SHAPES_UV
    } else {
        &DEFAULT_SHAPE
    }
}

/// The infix between repo and PR in the clone's directory name.
fn workdir_infix_of(pm: &PackageManager) -> String {
    if pm.id == "uv" {
        "lockfix".to_string()
    } else {
        format!("{}fix", pm.id)
    }
}

/// The merge-conflict summary, which does not name a toolchain.
fn conflict_summary(base_ref: &str) -> String {
    format!("merge conflict with {base_ref}")
}

// ── Cargo: the narrow re-resolve ─────────────────────────────────────────────

/// What a cargo repair moves: where cargo runs, which lockfile to stage, and
/// which crates changed in the PR's manifests.
pub struct CargoTarget {
    pub cwd: String,
    pub lock_path: String,
    pub packages: Vec<String>,
}

/// Section names in Cargo.toml whose keys are dependency names.
const CARGO_DEP_SECTION: &str = r"^(?:dependencies|dev-dependencies|build-dependencies|workspace\.dependencies|target\..+\.(?:dependencies|dev-dependencies|build-dependencies))$";

/** The dependency names declared in a Cargo.toml. */
pub fn cargo_dependency_names(toml: &str) -> HashSet<String> {
    static DEP_SECTION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(CARGO_DEP_SECTION).unwrap());
    static HEADER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[([^\]]+)\]$").unwrap());
    static TABLE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:.+\.)?(?:dependencies|dev-dependencies|build-dependencies)\.([A-Za-z0-9_-]+)$").unwrap()
    });
    static KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_-]+)\s*=").unwrap());
    let mut out = HashSet::new();
    let mut section = String::new();
    for raw in toml.split('\n') {
        let line_owned = raw.split('#').next().unwrap_or("").trim().to_string();
        let line = line_owned.as_str();
        // `replace(|c| c=='#')` strips everything from first `#`; matches `/#.*$/`.
        if let Some(m) = HEADER_RE.captures(line) {
            section = m.get(1).map(|g| g.as_str().trim()).unwrap_or("").to_string();
            if let Some(m) = TABLE_RE.captures(&section) {
                out.insert(m.get(1).map(|g| g.as_str().to_string()).unwrap_or_default());
            }
            continue;
        }
        if !DEP_SECTION_RE.is_match(&section) {
            continue;
        }
        if let Some(m) = KEY_RE.captures(line) {
            out.insert(m.get(1).map(|g| g.as_str().to_string()).unwrap_or_default());
        }
    }
    out
}

/// The `name@version` specs cargo prints when `-p <name>` is ambiguous.
fn cargo_ambiguous_specs(output: &str, name: &str) -> Vec<String> {
    let escaped = regex::escape(name);
    let re = regex::Regex::new(&format!(r"(?m)^\s*{escaped}@(\d[^\s,;]*)\s*$")).unwrap();
    let mut out = Vec::new();
    for m in re.captures_iter(output) {
        let v = m.get(1).map(|g| g.as_str()).unwrap_or("");
        let spec = format!("{name}@{v}");
        if !v.is_empty() && !out.contains(&spec) {
            out.push(spec);
        }
    }
    out
}

/**
 * What the cargo repair should move, derived from the PR's own diff.
 */
pub fn cargo_target(
    run: &impl Fn(&[String], Option<&str>, Option<u64>) -> GitResult,
    workdir: &str,
    base_ref: &str,
) -> Option<CargoTarget> {
    let listed = run(
        &[
            "ls-files".to_string(),
            "--".to_string(),
            "Cargo.lock".to_string(),
            ":(glob)**/Cargo.lock".to_string(),
        ],
        Some(workdir),
        Some(DIFF_TIMEOUT_SEC),
    );
    let lock_path = changed_paths(&listed.stdout)
        .into_iter()
        .find(|p| lockfix_path_basename(p) == "Cargo.lock")?;
    let dir = if lock_path.contains('/') {
        lock_path[..lock_path.rfind('/')?].to_string()
    } else {
        String::new()
    };
    let cwd = if dir.is_empty() {
        workdir.to_string()
    } else {
        format!("{workdir}/{dir}")
    };
    let mut packages: Vec<String> = Vec::new();
    let names = run(
        &[
            "diff".to_string(),
            "--name-only".to_string(),
            format!("origin/{base_ref}"),
        ],
        Some(workdir),
        Some(DIFF_TIMEOUT_SEC),
    );
    for manifest in changed_paths(&names.stdout)
        .into_iter()
        .filter(|p| lockfix_path_basename(p) == "Cargo.toml")
    {
        let shown = run(
            &["show".to_string(), format!("HEAD:{manifest}")],
            Some(workdir),
            Some(DIFF_TIMEOUT_SEC),
        );
        let declared = cargo_dependency_names(&shown.stdout);
        let diff = run(
            &[
                "diff".to_string(),
                "--unified=0".to_string(),
                format!("origin/{base_ref}"),
                "--".to_string(),
                manifest.clone(),
            ],
            Some(workdir),
            Some(DIFF_TIMEOUT_SEC),
        );
        for line in diff.stdout.split('\n') {
            if !line.starts_with('+') || line.starts_with("+++") {
                continue;
            }
            let key = {
                static KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\+\s*([A-Za-z0-9_-]+)\s*=").unwrap());
                KEY_RE
                    .captures(line)
                    .and_then(|c| c.get(1).map(|g| g.as_str().to_string()))
            };
            if let Some(key) = key {
                if declared.contains(&key) && !packages.contains(&key) {
                    packages.push(key);
                }
            }
        }
    }
    if packages.is_empty() {
        return None;
    }
    Some(CargoTarget {
        cwd,
        lock_path,
        packages,
    })
}

/// Run the narrow cargo updates; returns an error detail or `None` on success.
fn run_cargo_update(
    exec: &impl Fn(&[String], Option<&str>, u64) -> GitResult,
    target: &CargoTarget,
    timeout_sec: u64,
) -> Option<String> {
    let fail_detail = |r: &GitResult| {
        head(
            &tail(
                &reportable(if r.stderr.is_empty() { &r.stdout } else { &r.stderr }),
                STDERR_TAIL,
            ),
            DETAIL,
        )
    };
    for name in &target.packages {
        let mut r = exec(
            &[
                "cargo".to_string(),
                "update".to_string(),
                "-p".to_string(),
                name.clone(),
            ],
            Some(&target.cwd),
            timeout_sec,
        );
        static AMBIGUOUS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)is ambiguous").unwrap());
        if r.code != 0 && AMBIGUOUS_RE.is_match(&format!("{}{}", r.stderr, r.stdout)) {
            let specs = cargo_ambiguous_specs(&format!("{}{}", r.stderr, r.stdout), name);
            if specs.is_empty() {
                return Some(fail_detail(&r));
            }
            for spec in &specs {
                let retry = exec(
                    &[
                        "cargo".to_string(),
                        "update".to_string(),
                        "-p".to_string(),
                        spec.clone(),
                    ],
                    Some(&target.cwd),
                    timeout_sec,
                );
                if retry.code != 0 {
                    return Some(fail_detail(&retry));
                }
            }
            r = GitResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            };
        }
        if r.code != 0 {
            return Some(fail_detail(&r));
        }
    }
    None
}

/**
 * Re-resolve `pm`'s lockfile on the PR branch and push it, or report why not.
 */
pub async fn fix_lockfile(
    deps: &WorkerDeps,
    pm: &PackageManager,
    repo: &str,
    pr: i64,
    head_ref: &str,
    base_ref: &str,
) -> LockfixResult {
    let workdirs = deps.workdirs();
    let workdir = format!(
        "{TMP_BASE}/{}/{}_fix_{pr}",
        repo.replace('/', "_"),
        workdir_infix_of(pm)
    );
    let fail = |summary: String| LockfixResult { ok: false, summary };

    if workdirs.exists(&workdir) {
        workdirs.remove(&workdir);
    }
    workdirs.mkdir(&workdir);

    let gh_token = deps.fetch_gh_token();
    if gh_token.is_empty() {
        return fail("no gh token".to_string());
    }

    let cloned = clone_pr(deps, repo, head_ref, &gh_token, &workdir, shape_of(pm).depth);
    if cloned.code != 0 {
        return fail(if shape_of(pm).clone_detail {
            format!(
                "clone failed: {}",
                head(&reportable(&cloned.stderr), shape_of(pm).clone_detail_width)
            )
        } else {
            "clone failed".to_string()
        });
    }

    let tracking_ref = format!("{base_ref}:refs/remotes/origin/{base_ref}");
    let fetch_args = if shape_of(pm).depth.is_none() {
        vec!["fetch".to_string(), "origin".to_string(), tracking_ref]
    } else {
        vec![
            "fetch".to_string(),
            "origin".to_string(),
            tracking_ref.clone(),
            "--depth".to_string(),
            shape_of(pm).depth.unwrap().to_string(),
        ]
    };
    deps.run(&fetch_args, Some(&workdir), Some(FETCH_TIMEOUT_SEC));
    let merge = deps.run(
        &["merge".to_string(), format!("origin/{base_ref}")]
            .into_iter()
            .chain(shape_of(pm).merge_flags.iter().map(|f| f.to_string()))
            .collect::<Vec<_>>(),
        Some(&workdir),
        Some(MERGE_TIMEOUT_SEC),
    );
    if merge.code != 0 {
        deps.run(
            &["merge".to_string(), "--abort".to_string()],
            Some(&workdir),
            Some(ABORT_TIMEOUT_SEC),
        );
        return fail(conflict_summary(base_ref));
    }

    let cargo = if pm.id == "cargo" {
        cargo_target(&|args, cwd, timeout| deps.run(args, cwd, timeout), &workdir, base_ref)
    } else {
        None
    };
    if pm.id == "cargo" && cargo.is_none() {
        return fail(
            "cargo: no Cargo.lock or no changed dependency requirement in the PR's Cargo.toml — nothing narrow to update".to_string(),
        );
    }

    if shape_of(pm).probe_first {
        let cwd = cargo.as_ref().map(|c| c.cwd.as_str()).unwrap_or(&workdir);
        let frozen = deps.exec(
            &pm.frozen_install.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            Some(cwd),
            pm.frozen_timeout_sec,
        );
        if frozen.code == 0 {
            return fail(already_consistent(pm));
        }
    }

    if let Some(cargo) = &cargo {
        let detail = run_cargo_update(
            &|args, cwd, timeout| deps.exec(args, cwd, timeout),
            cargo,
            pm.sync_timeout_sec,
        );
        if let Some(detail) = detail {
            return fail(format!("cargo update failed: {detail}"));
        }
    } else {
        let sync = deps.exec(
            &pm.sync_install.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            Some(&workdir),
            pm.sync_timeout_sec,
        );
        if sync.code != 0 {
            return fail(format!(
                "{}: {}",
                sync_failed_label(pm),
                head(&tail(&reportable(&sync.stderr), STDERR_TAIL), DETAIL)
            ));
        }
    }

    let diff = deps.run(
        &["diff".to_string(), "--name-only".to_string()],
        Some(&workdir),
        Some(DIFF_TIMEOUT_SEC),
    );
    let changed = changed_paths(&diff.stdout);
    if changed.is_empty() {
        return fail(no_change_summary(pm));
    }

    if !changed.iter().any(|path| touches_managed(pm, path)) {
        return fail(unexpected_files_summary(pm, &changed));
    }

    deps.run(
        &if let Some(cargo) = &cargo {
            vec!["add".to_string(), cargo.lock_path.clone()]
        } else {
            staged_paths(shape_of(pm), pm)
        },
        Some(&workdir),
        Some(ADD_TIMEOUT_SEC),
    );
    let commit = deps.run(
        &["commit".to_string(), "-m".to_string(), pm.commit_message.to_string()],
        Some(&workdir),
        Some(COMMIT_TIMEOUT_SEC),
    );
    let benign = shape_of(pm).tolerate_nothing_to_commit && commit.stderr.contains("nothing to commit");
    if commit.code != 0 && !benign {
        return fail(format!("commit failed: {}", head(&reportable(&commit.stderr), DETAIL)));
    }

    let pushed = deps.run(
        &["push".to_string(), "origin".to_string(), format!("HEAD:{head_ref}")],
        Some(&workdir),
        Some(PUSH_TIMEOUT_SEC),
    );
    workdirs.remove(&workdir);

    if pushed.code == 0 {
        return LockfixResult {
            ok: true,
            summary: pushed_summary(pm),
        };
    }
    LockfixResult {
        ok: false,
        summary: format!("push failed: {}", head(&reportable(&pushed.stderr), DETAIL)),
    }
}

// ── The summaries and staging, per row ──────────────────────────────────────

fn summary_for(pm: &PackageManager, bun: &str, generic: &str) -> String {
    if pm.id == "bun" {
        bun.to_string()
    } else {
        generic.to_string()
    }
}

fn already_consistent(pm: &PackageManager) -> String {
    summary_for(
        pm,
        "bun.lock already consistent with package.json (CI failure elsewhere)",
        &format!(
            "{} lockfile already consistent with the manifest (CI failure elsewhere)",
            pm.label
        ),
    )
}

fn sync_failed_label(pm: &PackageManager) -> String {
    summary_for(
        pm,
        "bun install sync failed",
        &format!("{} install sync failed", pm.label),
    )
}

fn no_change_summary(pm: &PackageManager) -> String {
    summary_for(
        pm,
        &format!("bun install ran but bun.lock unchanged (unexpected files: [])"),
        &format!("no change ({} already consistent)", primary_lockfile(pm)),
    )
}

fn unexpected_files_summary(pm: &PackageManager, changed: &[String]) -> String {
    let files = serde_json::to_string(&changed.iter().take(FILE_CAP).collect::<Vec<_>>()).unwrap_or("[]".to_string());
    summary_for(
        pm,
        &format!("bun install ran but bun.lock unchanged (unexpected files: {files})"),
        &format!("unexpected files changed: {files}"),
    )
}

fn pushed_summary(pm: &PackageManager) -> String {
    summary_for(
        pm,
        "bun.lock regenerated and pushed",
        &format!("{} regenerated and pushed", primary_lockfile(pm)),
    )
}

fn touches_managed(pm: &PackageManager, path: &str) -> bool {
    pm.managed.iter().any(|m| lockfix_path_basename(path) == *m)
}

fn staged_paths(shape: &FlowShape, pm: &PackageManager) -> Vec<String> {
    if shape.stage_all {
        vec!["add".to_string(), "-A".to_string()]
    } else {
        vec!["add".to_string(), primary_lockfile(pm).to_string()]
    }
}

// ── The two named flows, kept for their existing callers and suites ─────────

pub async fn fix_uv_lock(deps: &WorkerDeps, repo: &str, pr: i64, head_ref: &str, base_ref: &str) -> LockfixResult {
    fix_lockfile(
        deps,
        crate::worker::pr::managers::package_manager_by_id("uv").expect("uv registered"),
        repo,
        pr,
        head_ref,
        base_ref,
    )
    .await
}

pub async fn fix_bun_lock(deps: &WorkerDeps, repo: &str, pr: i64, head_ref: &str, base_ref: &str) -> LockfixResult {
    fix_lockfile(
        deps,
        crate::worker::pr::managers::package_manager_by_id("bun").expect("bun registered"),
        repo,
        pr,
        head_ref,
        base_ref,
    )
    .await
}

// Helpers that mirror `lockfix.ts` exports so callers keep one import surface.
fn lockfix_path_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn primary_lockfile(pm: &PackageManager) -> &str {
    pm.lockfiles.first().copied().unwrap_or("")
}

fn tail(text: &str, n: usize) -> String {
    let points: Vec<char> = text.chars().collect();
    if points.len() <= n {
        text.to_string()
    } else {
        points.into_iter().rev().take(n).rev().collect()
    }
}
