//! Disk guard: measure, reap stale workdirs, prune toolchain caches, refuse
//! when the disk is still full. Ported from `legacy/worker/src/ops/diskGuard.ts`.

use crate::worker::deps::TMP_BASE;
use crate::worker::git::GitResult;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct DiskGuardDeps {
    pub exec: Arc<dyn Fn(&[String], Option<&str>, u64) -> GitResult + Send + Sync>,
    pub say: Arc<dyn Fn(String) + Send + Sync>,
}

pub fn node_disk_deps(
    exec: Arc<dyn Fn(&[String], Option<&str>, u64) -> GitResult + Send + Sync>,
    say: Arc<dyn Fn(String) + Send + Sync>,
) -> DiskGuardDeps {
    DiskGuardDeps { exec, say }
}

#[derive(Debug, Clone)]
pub struct DiskGuardOptions {
    pub base: String,
    pub reap_at_pct: Option<u8>,
    /// Filesystem checked alongside `base`; defaults to `/`.
    pub system_path: Option<String>,
}

impl Default for DiskGuardOptions {
    fn default() -> Self {
        Self {
            base: TMP_BASE.to_string(),
            reap_at_pct: Some(85),
            system_path: None,
        }
    }
}

pub struct DiskGuardResult {
    pub used_pct_before: u8,
    pub used_pct_after: u8,
    pub removed: usize,
    pub pruned: Vec<String>,
    pub refuse: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Default)]
struct Space {
    free_bytes: u64,
    total_bytes: u64,
}

fn pct(space: &Space) -> u8 {
    if space.total_bytes == 0 {
        0
    } else {
        ((space.total_bytes.saturating_sub(space.free_bytes) as f64 / space.total_bytes as f64) * 100.0).round() as u8
    }
}

fn statvfs(path: &str) -> Option<Space> {
    use std::ffi::CString;
    let c_path = CString::new(path).ok()?;
    let mut buf: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut buf) };
    if rc != 0 {
        return None;
    }
    let frsize = if buf.f_frsize > 0 {
        buf.f_frsize as u64
    } else {
        buf.f_bsize as u64
    };
    Some(Space {
        free_bytes: (buf.f_bavail as u64).saturating_mul(frsize),
        total_bytes: (buf.f_blocks as u64).saturating_mul(frsize),
    })
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "K", "M", "G", "T"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0}{}", UNITS[unit])
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

/// Bytes free and total for a path that may not exist yet: walk up to the
/// nearest existing ancestor, which is the filesystem the base would be
/// created on.
fn space_of(path: &str) -> Space {
    let mut target = path.to_string();
    loop {
        match statvfs(&target) {
            Some(space) => return space,
            None => match Path::new(&target).parent() {
                Some(parent) if parent != Path::new(&target) => {
                    target = parent.to_string_lossy().to_string();
                }
                _ => {
                    return Space {
                        free_bytes: 0,
                        total_bytes: 0,
                    };
                }
            },
        }
    }
}

fn worst_pct(base: &str, system_path: &str) -> u8 {
    pct(&space_of(base)).max(pct(&space_of(system_path)))
}

fn reap_workdirs(deps: &DiskGuardDeps, base: &str, max_age_ms: u64, prefixes: &[&str]) -> usize {
    let _cutoff = now_ms().saturating_sub(max_age_ms);
    let mut removed = 0;
    let Ok(entries) = fs::read_dir(base) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
            continue;
        }
        if !prefixes.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let path = format!("{base}/{name}");
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if now_ms().saturating_sub(mtime_ms) < max_age_ms {
            continue;
        }
        let result = if meta.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Ok(()) => removed += 1,
            Err(err) => (deps.say)(format!("   ⚠️ could not remove {name}: {err}")),
        }
    }
    removed
}

fn cache_prune_commands(home: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = vec![vec!["pnpm".to_string(), "store".to_string(), "prune".to_string()]];
    let cache_dir = format!("{home}/.cache");
    let has_uv_cache = fs::read_dir(&cache_dir)
        .ok()
        .is_some_and(|entries| entries.flatten().any(|entry| entry.file_name() == "uv"));
    if has_uv_cache {
        let local_bin = format!("{home}/.local/bin");
        let uv = if fs::read_dir(&local_bin)
            .ok()
            .is_some_and(|entries| entries.flatten().any(|entry| entry.file_name() == "uv"))
        {
            format!("{local_bin}/uv")
        } else {
            "uv".to_string()
        };
        commands.push(vec![uv, "cache".to_string(), "clean".to_string()]);
    }
    let npm_dir = format!("{home}/.npm");
    if fs::read_dir(&npm_dir)
        .ok()
        .is_some_and(|entries| entries.flatten().any(|entry| entry.file_name() == "_cacache"))
    {
        commands.push(vec![
            "npm".to_string(),
            "cache".to_string(),
            "clean".to_string(),
            "--force".to_string(),
        ]);
    }
    commands
}

#[derive(Debug)]
struct DuEntry {
    path: String,
    bytes: u64,
}

/// Parse `du -xh --max-depth=1` output into sizes.
fn parse_du_output(text: &str) -> Vec<DuEntry> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^(\d+(?:\.\d+)?)([BKMGTP]?)$").unwrap());
    let mut parsed: Vec<DuEntry> = Vec::new();
    for line in text.split('\n') {
        let (size, dir) = match line.split_once('\t') {
            Some((size, dir)) => (size, dir),
            None => continue,
        };
        if size.is_empty() || dir.is_empty() {
            continue;
        }
        let Some(caps) = RE.captures(size) else {
            continue;
        };
        let num: f64 = caps.get(1).map(|m| m.as_str().parse().unwrap_or(0.0)).unwrap_or(0.0);
        let unit = "BKMGTP"
            .find(caps.get(2).map(|m| m.as_str()).unwrap_or(""))
            .unwrap_or(0);
        parsed.push(DuEntry {
            path: dir.to_string(),
            bytes: (num * 1024_f64.powi(unit as i32)) as u64,
        });
    }
    parsed
}

pub fn guard_disk(deps: &DiskGuardDeps, opts: &DiskGuardOptions) -> DiskGuardResult {
    let reap_at_pct = opts.reap_at_pct.unwrap_or(85);
    const REFUSE_AT_PCT: u8 = 95;
    const MAX_AGE_MS: u64 = 6 * 60 * 60 * 1000;
    const OWNED_PREFIXES: &[&str] = &["_vuln_", "pr-queue-"];
    let cache_home = env::var("HOME")
        .ok()
        .or_else(|| env::home_dir().map(|p| p.to_string_lossy().to_string()))
        .unwrap_or_default();
    let system_path = opts.system_path.as_deref().unwrap_or("/");
    let base = &opts.base;

    let base_before = space_of(base);
    let system_before = space_of(system_path);
    let used_pct_before = pct(&base_before).max(pct(&system_before));
    let mut removed = 0;
    let mut pruned: Vec<String> = Vec::new();

    if used_pct_before >= reap_at_pct {
        let hours = MAX_AGE_MS / 3_600_000;
        let free_min = base_before.free_bytes.min(system_before.free_bytes);
        (deps.say)(format!(
            "disk: {used_pct_before}% used ({} free) — reaping workdirs older than {hours}h",
            format_bytes(free_min)
        ));
        removed = reap_workdirs(deps, base, MAX_AGE_MS, OWNED_PREFIXES);
        if removed > 0 {
            (deps.say)(format!("disk: removed {removed} stale workdir(s)"));
        }

        let worst = worst_pct(base, system_path);
        if worst >= reap_at_pct {
            for argv in cache_prune_commands(&cache_home) {
                let res = (deps.exec)(&argv, None, 3600);
                let label = argv.join(" ");
                let entry = if res.code == 0 {
                    label.clone()
                } else {
                    format!("{label} (exit {})", res.code)
                };
                pruned.push(entry.clone());
                (deps.say)(format!("disk: pruned {entry}"));
            }

            let scan = (deps.exec)(
                &[
                    "du".to_string(),
                    "-xh".to_string(),
                    "--max-depth=1".to_string(),
                    system_path.to_string(),
                ],
                None,
                120,
            );
            let mut biggest = parse_du_output(&scan.stdout);
            biggest.sort_by(|a, b| b.bytes.cmp(&a.bytes));
            for DuEntry { path, bytes } in biggest.into_iter().take(3) {
                (deps.say)(format!("disk: {path} is {}", format_bytes(bytes)));
            }
        }
    }

    let base_after = space_of(base);
    let system_after = space_of(system_path);
    let used_pct_after = pct(&base_after).max(pct(&system_after));
    let refuse = used_pct_after >= REFUSE_AT_PCT;
    if refuse {
        let free_min = base_after.free_bytes.min(system_after.free_bytes);
        (deps.say)(format!(
            "disk: STILL {used_pct_after}% used ({} free) after cleanup — refusing to start new work",
            format_bytes(free_min)
        ));
    }

    DiskGuardResult {
        used_pct_before,
        used_pct_after,
        removed,
        pruned,
        refuse,
    }
}
