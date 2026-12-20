use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Major,
    Minor,
    Patch,
    Unknown,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Major => "major",
            Severity::Minor => "minor",
            Severity::Patch => "patch",
            Severity::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DepBump {
    pub name: String,
    pub from: String,
    pub to: String,
    pub file: String,
    pub severity: Severity,
    pub zero_x: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DepBumpReport {
    pub is_dependency_pr: bool,
    pub bumps: Vec<DepBump>,
    pub manifests: Vec<String>,
    pub lockfile_changed: bool,
    pub manifests_without_lockfile: Vec<String>,
    pub other_files: Vec<String>,
}

const LOCKFILES: [&str; 11] = [
    "pnpm-lock.yaml",
    "package-lock.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "Cargo.lock",
    "poetry.lock",
    "uv.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManifestKind {
    Npm,
    Toml,
}

fn manifest_kind(filename: &str) -> Option<ManifestKind> {
    static PATTERNS: LazyLock<Vec<(Regex, ManifestKind)>> = LazyLock::new(|| {
        vec![
            (Regex::new(r"(^|/)package\.json$").unwrap(), ManifestKind::Npm),
            (Regex::new(r"(^|/)Cargo\.toml$").unwrap(), ManifestKind::Toml),
            (Regex::new(r"(^|/)pyproject\.toml$").unwrap(), ManifestKind::Toml),
            (Regex::new(r"(^|/)requirements[^/]*\.txt$").unwrap(), ManifestKind::Toml),
            (Regex::new(r"(^|/)Gemfile$").unwrap(), ManifestKind::Toml),
        ]
    });
    PATTERNS
        .iter()
        .find(|(re, _)| re.is_match(filename))
        .map(|(_, kind)| *kind)
}

pub fn is_manifest(filename: &str) -> bool {
    manifest_kind(filename).is_some()
}

pub fn is_lockfile(filename: &str) -> bool {
    let base = filename.split('/').next_back().unwrap_or("");
    LOCKFILES.contains(&base)
}

fn parse_version(v: &str) -> Option<[i64; 3]> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)(?:\.(\d+))?(?:\.(\d+))?").unwrap());
    let caps = RE.captures(v)?;
    let num = |i: usize| caps.get(i).map_or(0, |m| m.as_str().parse::<i64>().unwrap_or(0));
    Some([num(1), num(2), num(3)])
}

fn classify(from: &str, to: &str) -> (Severity, bool) {
    let (Some(a), Some(b)) = (parse_version(from), parse_version(to)) else {
        return (Severity::Unknown, false);
    };
    let zero_x = a[0] == 0 || b[0] == 0;
    if a[0] != b[0] {
        return (Severity::Major, zero_x);
    }
    if a[1] != b[1] {
        return (Severity::Minor, zero_x);
    }
    (Severity::Patch, zero_x)
}

fn npm_bumps(patch: &str, file: &str) -> Vec<DepBump> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^[-+]\s*"(@?[^"]+)"\s*:\s*"([^"]+)""#).unwrap());
    let mut out = Vec::new();
    let lines: Vec<&str> = patch.split('\n').collect();
    for i in 0..lines.len().saturating_sub(1) {
        let Some(minus) = RE.captures(lines[i]) else {
            continue;
        };
        let Some(plus) = RE.captures(lines[i + 1]) else {
            continue;
        };
        if !lines[i].starts_with('-') || !lines[i + 1].starts_with('+') {
            continue;
        }
        let name = minus.get(1).map_or("", |m| m.as_str());
        let from = minus.get(2).map_or("", |m| m.as_str());
        let plus_name = plus.get(1).map_or("", |m| m.as_str());
        let to = plus.get(2).map_or("", |m| m.as_str());
        if name != plus_name || from == to {
            continue;
        }
        let (severity, zero_x) = classify(from, to);
        out.push(DepBump {
            name: name.to_string(),
            from: from.to_string(),
            to: to.to_string(),
            file: file.to_string(),
            severity,
            zero_x,
        });
    }
    out
}

fn toml_bumps(patch: &str, file: &str) -> Vec<DepBump> {
    static RE_MINUS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^-\s*([A-Za-z0-9_-]+)\s*=\s*"([^"]+)""#).unwrap());
    static RE_PLUS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^\+\s*([A-Za-z0-9_-]+)\s*=\s*"([^"]+)""#).unwrap());
    let mut out = Vec::new();
    let lines: Vec<&str> = patch.split('\n').collect();
    for i in 0..lines.len().saturating_sub(1) {
        let Some(m) = RE_MINUS.captures(lines[i]) else {
            continue;
        };
        let Some(p) = RE_PLUS.captures(lines[i + 1]) else {
            continue;
        };
        let name = m.get(1).map_or("", |x| x.as_str());
        let from = m.get(2).map_or("", |x| x.as_str());
        let p_name = p.get(1).map_or("", |x| x.as_str());
        let to = p.get(2).map_or("", |x| x.as_str());
        if p_name != name || to == from {
            continue;
        }
        if !from.chars().any(|c| c.is_ascii_digit()) || !to.chars().any(|c| c.is_ascii_digit()) {
            continue;
        }
        let (severity, zero_x) = classify(from, to);
        out.push(DepBump {
            name: name.to_string(),
            from: from.to_string(),
            to: to.to_string(),
            file: file.to_string(),
            severity,
            zero_x,
        });
    }
    out
}

/// Describe a PR's dependency movement from its raw diff files.
pub fn analyse_dependency_pr(files: &[(String, String)]) -> DepBumpReport {
    static NOISE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(^|/)(\.github/|\.gitignore$|README|CHANGELOG|LICENSE)").unwrap());
    let mut manifests = Vec::new();
    let mut bumps = Vec::new();
    let mut other_files = Vec::new();
    let mut lockfile_changed = false;

    for (filename, patch) in files {
        if is_lockfile(filename) {
            lockfile_changed = true;
            continue;
        }
        if let Some(kind) = manifest_kind(filename) {
            manifests.push(filename.clone());
            match kind {
                ManifestKind::Npm => bumps.extend(npm_bumps(patch, filename)),
                ManifestKind::Toml => bumps.extend(toml_bumps(patch, filename)),
            }
            continue;
        }
        if NOISE.is_match(filename) {
            continue;
        }
        other_files.push(filename.clone());
    }
    let is_dependency_pr = !manifests.is_empty() && other_files.is_empty();
    let manifests_without_lockfile = if !manifests.is_empty() && !lockfile_changed {
        manifests.clone()
    } else {
        Vec::new()
    };
    DepBumpReport {
        is_dependency_pr,
        bumps,
        manifests,
        lockfile_changed,
        manifests_without_lockfile,
        other_files,
    }
}

/// Render the computed facts as the review's leading section.
pub fn render_dependency_facts(report: &DepBumpReport) -> String {
    if !report.is_dependency_pr {
        return String::new();
    }
    let mut lines: Vec<String> = vec!["### Dependency changes".to_string(), String::new()];
    let mut seen: HashSet<String> = HashSet::new();
    let unique: Vec<&DepBump> = report
        .bumps
        .iter()
        .filter(|b| seen.insert(format!("{}::{}::{}", b.name, b.from, b.to)))
        .collect();
    if unique.is_empty() {
        lines.push(
            "No version movement could be parsed from the manifest diff — the lockfile changed but no manifest range did."
                .to_string(),
        );
    } else {
        lines.push("| Package | From | To | Change |".to_string());
        lines.push("| --- | --- | --- | --- |".to_string());
        for b in &unique {
            let flag = if b.severity == Severity::Major {
                "**major**".to_string()
            } else {
                b.severity.as_str().to_string()
            };
            let zero = if b.zero_x { " (0.x — no semver guarantee)" } else { "" };
            lines.push(format!("| `{}` | `{}` | `{}` | {flag}{zero} |", b.name, b.from, b.to));
        }
    }
    lines.push(String::new());
    if !report.manifests_without_lockfile.is_empty() {
        let names = report
            .manifests_without_lockfile
            .iter()
            .map(|m| format!("`{m}`"))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "⚠️ **Lockfile not updated** for {names}. The manifest range moved without a lockfile change, so a frozen-lockfile install will either fail or resolve differently than intended."
        ));
    } else if report.lockfile_changed {
        lines.push("Lockfile updated alongside the manifests.".to_string());
    }
    let majors: Vec<&DepBump> = unique
        .iter()
        .filter(|b| b.severity == Severity::Major)
        .copied()
        .collect();
    if !majors.is_empty() {
        lines.push(String::new());
        let names = majors
            .iter()
            .map(|m| format!("`{}`", m.name))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "**{} major bump(s)** — read the upstream changelog for {names} before merging; a major version may remove APIs this repo uses.",
            majors.len()
        ));
    }
    lines.join("\n")
}
