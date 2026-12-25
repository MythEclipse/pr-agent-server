//! Dependabot security remediation analysis: derive the lanes a repo
//! actually needs from its open alerts, and render the Dependabot config
//! that carries them. Ported from `legacy/worker/src/ops/vulnFixer.ts`.

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::ops::security::fetch_open_dependabot_alerts_result;
use base64::Engine as _;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;

/// One `(ecosystem, directory)` pair, and how many open alerts sit on it.
#[derive(Debug, Clone, Serialize)]
pub struct Lane {
    pub ecosystem: String,
    pub directory: String,
    pub fixable: usize,
}

/// One open Dependabot alert, keeping every field read by `has_patch`,
/// `derivable_lanes` and `summarize_vulns` from the untyped GitHub payload.
#[derive(Debug, Clone, Serialize)]
pub struct VulnAlert {
    pub number: i64,
    pub dependency: VulnDependency,
    pub security_advisory: VulnSecurityAdvisory,
    pub security_vulnerability: VulnSecurityVulnerability,
    pub url: String,
    pub html_url: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VulnDependency {
    pub package: VulnPackage,
    pub manifest_path: String,
    pub scope: Option<String>,
    pub relationship: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VulnPackage {
    pub ecosystem: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VulnSecurityAdvisory {
    pub ghsa_id: String,
    pub cve_id: Option<String>,
    pub summary: String,
    pub severity: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VulnSecurityVulnerability {
    pub package: VulnPackage,
    pub severity: String,
    pub vulnerable_version_range: String,
    pub first_patched_version: Option<PatchedVersion>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatchedVersion {
    pub identifier: String,
}

/// One repo's alert scan result.
#[derive(Debug, Clone)]
pub struct RepoScanResult {
    pub repo: String,
    pub alerts: Vec<VulnAlert>,
    pub ok: bool,
    pub status: u16,
}

/// The base64-decoded file body out of a contents API response, or `None`.
fn decode_content(data: &Value) -> Option<String> {
    let content = data.get("content")?.as_str()?;
    base64::engine::general_purpose::STANDARD
        .decode(content)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

/** Parse one alert row leniently: missing fields become defaults so a row
 * that is partly shaped still survives the walk, mirroring the untyped
 * TypeScript cast. */
pub fn alert_from_value(value: &Value) -> Option<VulnAlert> {
    let dependency = value.get("dependency")?;
    let package = dependency.get("package")?;
    let security_advisory = value.get("security_advisory")?;
    let security_vulnerability = value.get("security_vulnerability")?;
    Some(VulnAlert {
        number: value.get("number").and_then(|v| v.as_i64()).unwrap_or(0),
        dependency: VulnDependency {
            package: VulnPackage {
                ecosystem: package
                    .get("ecosystem")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                name: package.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            },
            manifest_path: dependency
                .get("manifest_path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            scope: dependency.get("scope").and_then(|v| v.as_str()).map(|s| s.to_string()),
            relationship: dependency
                .get("relationship")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        },
        security_advisory: VulnSecurityAdvisory {
            ghsa_id: security_advisory
                .get("ghsa_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            cve_id: security_advisory
                .get("cve_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            summary: security_advisory
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            severity: security_advisory
                .get("severity")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        },
        security_vulnerability: VulnSecurityVulnerability {
            package: VulnPackage {
                ecosystem: security_vulnerability
                    .get("package")
                    .and_then(|p| p.get("ecosystem").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .to_string(),
                name: security_vulnerability
                    .get("package")
                    .and_then(|p| p.get("name").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .to_string(),
            },
            severity: security_vulnerability
                .get("severity")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            vulnerable_version_range: security_vulnerability
                .get("vulnerable_version_range")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            first_patched_version: security_vulnerability
                .get("first_patched_version")
                .and_then(|p| p.get("identifier").and_then(|v| v.as_str()))
                .map(|s| PatchedVersion {
                    identifier: s.to_string(),
                }),
        },
        url: value.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        html_url: value.get("html_url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        created_at: value
            .get("created_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

/// True when the advisory names a version to move to.
pub fn has_patch(alert: &VulnAlert) -> bool {
    matches!(
        alert.security_vulnerability.first_patched_version.as_ref(),
        Some(patched) if !patched.identifier.trim().is_empty()
    )
}

const KNOWN_ECOSYSTEMS: &[&str] = &[
    "bundler",
    "cargo",
    "composer",
    "docker",
    "docker-compose",
    "dotnet-sdk",
    "elm",
    "gitsubmodule",
    "github-actions",
    "gomod",
    "gradle",
    "helm",
    "hex",
    "maven",
    "mix",
    "npm",
    "nuget",
    "pip",
    "pub",
    "swift",
    "terraform",
];

const ECOSYSTEM_ALIASES: &[(&str, &str)] = &[
    ("rust", "cargo"),
    ("rust-lang", "cargo"),
    ("python", "pip"),
    ("javascript", "npm"),
    ("node", "npm"),
    ("php", "composer"),
    ("java", "maven"),
    ("golang", "gomod"),
    ("go", "gomod"),
    ("ruby", "bundler"),
    ("dotnet", "nuget"),
    ("c#", "nuget"),
    ("gh-actions", "github-actions"),
    ("actions", "github-actions"),
];

const MANIFEST_ECOSYSTEM: &[(&str, &str)] = &[
    ("package.json", "npm"),
    ("package-lock.json", "npm"),
    ("pnpm-lock.yaml", "npm"),
    ("yarn.lock", "npm"),
    ("npm-shrinkwrap.json", "npm"),
    ("requirements.txt", "pip"),
    ("pipfile", "pip"),
    ("pipfile.lock", "pip"),
    ("pyproject.toml", "pip"),
    ("poetry.lock", "pip"),
    ("setup.py", "pip"),
    ("uv.lock", "pip"),
    ("cargo.toml", "cargo"),
    ("cargo.lock", "cargo"),
    ("composer.json", "composer"),
    ("composer.lock", "composer"),
    ("pom.xml", "maven"),
    ("build.gradle", "gradle"),
    ("build.gradle.kts", "gradle"),
    ("go.mod", "gomod"),
    ("go.sum", "gomod"),
    ("gemfile", "bundler"),
    ("gemfile.lock", "bundler"),
    ("pubspec.yaml", "pub"),
    ("mix.exs", "mix"),
    ("dockerfile", "docker"),
];

fn normalise_ecosystem(raw: &str) -> Option<String> {
    let key = raw.trim().to_lowercase();
    let mapped = ECOSYSTEM_ALIASES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .unwrap_or(&key);
    if KNOWN_ECOSYSTEMS.contains(&mapped) {
        Some(mapped.to_string())
    } else {
        None
    }
}

/// The directory a manifest path lives in, in Dependabot's `/`-rooted form.
pub fn directory_of(manifest_path: &str) -> String {
    if manifest_path.trim().is_empty() {
        return "/".to_string();
    }
    let Some(slash) = manifest_path.rfind('/') else {
        return "/".to_string();
    };
    let dir = manifest_path[..slash].trim();
    if dir.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", dir.trim_start_matches('/').trim_end_matches('/'))
    }
}

/// The ecosystem of an alert: the API's own answer first, the filename second.
pub fn ecosystem_of(alert: &VulnAlert) -> Option<String> {
    let from_api = normalise_ecosystem(&alert.dependency.package.ecosystem);
    if from_api.is_some() {
        return from_api;
    }
    let manifest = &alert.dependency.manifest_path;
    let base = manifest
        .rsplit_once('/')
        .map(|(_, after)| after)
        .unwrap_or(manifest)
        .to_lowercase();
    MANIFEST_ECOSYSTEM
        .iter()
        .find(|(name, _)| *name == base)
        .map(|(_, eco)| eco.to_string())
}

/// The lanes a repo's own open alerts say it needs.
fn lanes_for_alerts(alerts: &[VulnAlert]) -> Vec<Lane> {
    let mut counts: HashMap<String, (Lane, usize)> = HashMap::new();
    for alert in alerts {
        let Some(ecosystem) = ecosystem_of(alert) else {
            continue;
        };
        let directory = directory_of(&alert.dependency.manifest_path);
        let key = format!("{}\u{0}{directory}", ecosystem);
        let patchable = if has_patch(alert) { 1 } else { 0 };
        match counts.get_mut(&key) {
            Some((held, n)) => {
                *n += 1;
                held.fixable += patchable;
            }
            None => {
                counts.insert(
                    key,
                    (
                        Lane {
                            ecosystem,
                            directory,
                            fixable: patchable,
                        },
                        1,
                    ),
                );
            }
        }
    }
    let mut out: Vec<(Lane, usize)> = counts.into_values().collect();
    out.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.ecosystem.cmp(&b.0.ecosystem))
            .then_with(|| a.0.directory.cmp(&b.0.directory))
    });
    out.into_iter().map(|(lane, _)| lane).collect()
}

/// The lanes worth writing: those where at least one alert has a patch to move to.
pub fn derivable_lanes(alerts: &[VulnAlert]) -> Vec<Lane> {
    lanes_for_alerts(alerts)
        .into_iter()
        .filter(|lane| lane.fixable > 0)
        .collect()
}

/// The lanes a Dependabot config already declares.
///
/// A focused scan, not a YAML parse: `package-ecosystem` followed by
/// `directory` on the following non-comment, non-blank line.
pub fn lanes_in_config(body: &str) -> Vec<Lane> {
    static ECO_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new("^-?\\s*package-ecosystem:\\s*\\\"?([A-Za-z0-9_.-]+)\\\"?\\s*$").unwrap()
    });
    static DIR_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new("^directory:\\s*\\\"?([^\\\"#]+?)\\\"?\\s*$").unwrap());
    let mut lanes: Vec<Lane> = Vec::new();
    let mut pending_ecosystem: Option<String> = None;
    for raw in body.split('\n') {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(caps) = ECO_RE.captures(line) {
            pending_ecosystem = Some(caps.get(1).map(|m| m.as_str().to_string()).unwrap_or_default());
            continue;
        }
        if let Some(caps) = DIR_RE.captures(line) {
            if let Some(ecosystem) = pending_ecosystem.take() {
                lanes.push(Lane {
                    ecosystem,
                    directory: caps.get(1).map(|m| m.as_str().trim().to_string()).unwrap_or_default(),
                    fixable: 0,
                });
            }
        }
    }
    lanes
}

/// True when a config already declares this exact lane.
fn covers(lanes: &[Lane], need: &Lane) -> bool {
    lanes
        .iter()
        .any(|lane| lane.ecosystem == need.ecosystem && lane.directory == need.directory)
}

/// The lanes a repo needs and its config does not declare.
pub fn missing_lanes(needs: &[Lane], existing: &[Lane]) -> Vec<Lane> {
    needs.iter().filter(|need| !covers(existing, need)).cloned().collect()
}

/// Render one lane as YAML, indented to sit in the template's `updates:` list.
///
/// `directory` is double-quoted because real manifest directories here contain
/// characters YAML reads as syntax (`modul7&8/modul8` is the live example,
/// where an unquoted `&` starts an anchor and the whole file is rejected).
fn render_lane(lane: &Lane) -> String {
    [
        "  # Derived from open Dependabot alert(s) on",
        &format!(
            "  # {} — without this lane Dependabot never sees the manifest, so",
            lane.directory
        ),
        "  # the advisory can never become a PR. Re-derived on every sync; do not edit.",
        &format!("  - package-ecosystem: \"{}\"", lane.ecosystem),
        &format!("    directory: \"{}\"", lane.directory),
        "    schedule:",
        "      interval: \"weekly\"",
        "      day: \"monday\"",
        "      time: \"06:00\"",
        "      timezone: \"Asia/Jakarta\"",
        "    labels: [\"dependencies\"]",
        "    open-pull-requests-limit: 3",
        "    groups:",
        "      production:",
        "        dependency-type: \"production\"",
        "      development:",
        "        dependency-type: \"development\"",
    ]
    .join("\n")
}

/// The Dependabot config a repo should have: the shared template, plus a lane
/// for every manifest its own open alerts point at that the template does not cover.
pub fn with_derived_lanes(template: &str, needed: &[Lane]) -> String {
    let missing = missing_lanes(needed, &lanes_in_config(template));
    if missing.is_empty() {
        return template.to_string();
    }
    let body = if template.ends_with('\n') {
        template.to_string()
    } else {
        format!("{template}\n")
    };
    format!(
        "{body}\n{}\n",
        missing.iter().map(render_lane).collect::<Vec<_>>().join("\n\n")
    )
}

/// Group open alerts by manifest path (e.g. `package.json`, `Cargo.lock`).
pub fn group_alerts_by_manifest(alerts: &[VulnAlert]) -> HashMap<String, Vec<VulnAlert>> {
    let mut map: HashMap<String, Vec<VulnAlert>> = HashMap::new();
    for alert in alerts {
        let manifest = if alert.dependency.manifest_path.is_empty() {
            "root"
        } else {
            &alert.dependency.manifest_path
        };
        map.entry(manifest.to_string()).or_default().push(alert.clone());
    }
    map
}

/// Generate a security summary report for a repository.
pub fn summarize_vulns(repo: &str, alerts: &[VulnAlert]) -> Vec<String> {
    if alerts.is_empty() {
        return vec![format!("✅ {repo}: 0 open Dependabot security alerts")];
    }
    let fixable = alerts.iter().filter(|a| has_patch(a)).count();
    let skipped = alerts.len() - fixable;
    let mut lines = vec![format!(
        "🛡️  {repo}: {} open security alert{}:",
        alerts.len(),
        if alerts.len() > 1 { "s" } else { "" }
    )];
    for a in alerts.iter().take(10) {
        let pkg = &a.dependency.package.name;
        let patched = a
            .security_vulnerability
            .first_patched_version
            .as_ref()
            .map(|p| p.identifier.as_str());
        let cve = a
            .security_advisory
            .cve_id
            .as_deref()
            .unwrap_or(&a.security_advisory.ghsa_id);
        let target = match patched {
            Some(patched) => format!("-> patch {patched}"),
            None => "-> NO PATCH AVAILABLE (skipped)".to_string(),
        };
        lines.push(format!(
            "   - {pkg} ({cve}, severity: {}) {target}",
            a.security_vulnerability.severity
        ));
    }
    if alerts.len() > 10 {
        lines.push(format!("   ... and {} more", alerts.len() - 10));
    }
    if skipped > 0 {
        lines.push(format!(
            "   ↳ {skipped} of {} have no patched version — nothing to upgrade to, skipped",
            alerts.len()
        ));
    }
    lines
}

/// Scan all repositories for open Dependabot alerts, carrying the failure through.
pub async fn scan_vulns(api: &GitHubApi, repos: &[String], token: &str) -> Vec<RepoScanResult> {
    let mut results = Vec::new();
    for repo in repos {
        let res = fetch_open_dependabot_alerts_result(api, repo, token).await;
        results.push(RepoScanResult {
            repo: repo.clone(),
            alerts: res.alerts,
            ok: res.ok,
            status: if res.ok { 200 } else { res.status },
        });
    }
    results
}

/// The one path Dependabot reads its configuration from.
pub const DEPENDABOT_CONFIG_PATH: &str = ".github/dependabot.yml";

/// The lanes a repo's live config declares, falling back to the template.
pub async fn repo_lanes(api: &GitHubApi, repo: &str, token: &str, fallback_template: &str) -> Vec<Lane> {
    let res = api
        .request(
            "GET",
            &format!("/repos/{repo}/contents/{DEPENDABOT_CONFIG_PATH}"),
            RequestOpts {
                token: Some(token.to_string()),
                ..Default::default()
            },
        )
        .await;
    if res.status == 200 {
        if let Some(body) = decode_content(&res.data) {
            if !body.trim().is_empty() {
                return lanes_in_config(&body);
            }
        }
    }
    lanes_in_config(fallback_template)
}

/// `https://github.com/<repo>/security/dependabot` — the page a human opens.
pub fn dependabot_url(repo: &str) -> String {
    format!("https://github.com/{repo}/security/dependabot")
}
