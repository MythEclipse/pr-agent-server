// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * Refuse a dependency bump that CANNOT work, before paying for an agent run.
 *
 * THE INCIDENT. `hub#61` and `pr-agent-server#27` were both a Dependabot bump of
 * `@moonrepo/cli` 2.6.2 → 2.6.3. That release shipped with
 * `optionalDependencies` naming `@moonrepo/core-<platform>@2.6.3`, and those
 * platform packages were NEVER PUBLISHED — the registry goes 2.6.2 → 2.6.4.
 * There is no edit to the branch that can fix it, but the worker's prompt says
 * "Make the failing job pass. Do not work around it", so the agent tried, ran
 * out of its budget, and was pinned `Permanently skipped`.
 *
 * WHAT THIS DOES. For a Dependabot bump of a single package, ask the registry
 * whether the new version's platform-specific optional dependencies actually
 * exist. When they do not, the bump is unshippable by construction: report it,
 * comment the evidence on the PR, and do not run the agent.
 *
 * DELIBERATELY NARROW: only platform-keyed optionalDependencies; only a DEFINITE
 * 404 produces a refusal; at most once per head SHA; never closes the PR.
 *
 * The registry read goes through `deps.fetch_registry`, so the whole thing is
 * testable without a socket.
 */

use serde_json::Value;

use crate::worker::deps::WorkerDeps;
use crate::worker::github::{GitHubApi, RequestOpts};

const SINGLE_BUMP: &str = r"^chore\(deps(?:-dev)?\): bump ([^\s]+) from ([0-9][^\s]*) to ([0-9][^\s]*)";

/** The three fields of a registry document this guard needs. */
#[derive(Clone, Debug)]
pub struct RegistryPackument {
    pub optional_dependencies: Option<Value>,
    pub dependencies: Option<Value>,
    pub missing: bool,
}

/** A bump that cannot work, with the reason to put in the report and comment. */
#[derive(Clone, Debug)]
pub struct BadBump {
    pub pkg: String,
    pub from: String,
    pub to: String,
    pub reason: String,
}

/** Parse a single-package Dependabot bump title, or None for anything else. */
pub fn parse_single_bump(title: &str) -> Option<(String, String, String)> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(SINGLE_BUMP).unwrap());
    let m = RE.captures(title)?;
    Some((
        m.get(1).map(|g| g.as_str().to_string()).unwrap_or_default(),
        m.get(2).map(|g| g.as_str().to_string()).unwrap_or_default(),
        m.get(3).map(|g| g.as_str().to_string()).unwrap_or_default(),
    ))
}

const PLATFORM_WORD: &str =
    r"(linux|darwin|macos|win32|windows|freebsd|android|musl|gnu|arm64|x64|ia32|ppc64|s390x|riscv64)";

/** Is this dependency list a set of PLATFORM BINARY wrappers? */
pub fn is_platform_wrapper_set(deps: Option<&Value>) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(PLATFORM_WORD).unwrap());
    let names: Vec<&str> = match deps {
        Some(Value::Object(o)) => o.keys().map(|s| s.as_str()).collect(),
        _ => return false,
    };
    if names.is_empty() {
        return false;
    }
    names.iter().all(|n| RE.is_match(n))
}

/**
 * Read one packument from the npm registry via `deps.fetch_registry`.
 *
 * A 404 returns the `{ missing: true }` sentinel rather than None, because the
 * caller must be able to tell "confirmed absent" from "could not tell". Every
 * other failure is None, i.e. "pass".
 */
pub async fn fetch_packument(deps: &WorkerDeps, pkg: &str, version: &str) -> Option<RegistryPackument> {
    let url = format!(
        "https://registry.npmjs.org/{}/{}",
        percent_encoding::utf8_percent_encode(pkg, percent_encoding::NON_ALPHANUMERIC),
        percent_encoding::utf8_percent_encode(version, percent_encoding::NON_ALPHANUMERIC),
    );
    match deps.fetch_registry(&url).await {
        r if r.status == 404 => Some(RegistryPackument {
            optional_dependencies: None,
            dependencies: None,
            missing: true,
        }),
        r if r.status != 200 => None,
        r => serde_json::from_str::<Value>(&r.text)
            .ok()
            .filter(|v| !v.is_null() && v.is_object())
            .map(|v| RegistryPackument {
                optional_dependencies: v.get("optionalDependencies").cloned(),
                dependencies: v.get("dependencies").cloned(),
                missing: false,
            }),
    }
}

/**
 * Decide whether `pkg@version` is a bump that cannot install.
 *
 * Returns None when it is fine, unreadable, or out of scope — the guard only
 * ever REFUSES on positive evidence, so every uncertainty is a pass.
 */
pub async fn find_bad_bump(deps: &WorkerDeps, title: &str) -> Option<BadBump> {
    let (pkg, from, to) = parse_single_bump(title)?;
    let packument = fetch_packument(deps, &pkg, &to).await?;
    let optional = packument.optional_dependencies.as_ref()?;
    if !is_platform_wrapper_set(Some(optional)) {
        return None;
    }
    let expected: Vec<String> = match optional {
        Value::Object(o) => o
            .iter()
            .filter(|(_, v)| v.as_str() == Some(to.as_str()))
            .map(|(k, _)| k.clone())
            .collect(),
        _ => return None,
    };
    if expected.is_empty() {
        return None;
    }
    let mut missing: Vec<String> = Vec::new();
    for member in expected {
        let member_packument = fetch_packument(deps, &member, &to).await;
        if member_packument.as_ref().is_some_and(|p| p.missing) {
            missing.push(member);
        }
    }
    if missing.is_empty() {
        return None;
    }
    let members: String = missing
        .iter()
        .map(|m| format!("{}@{to}", m))
        .collect::<Vec<_>>()
        .join(", ");
    Some(BadBump {
        pkg: pkg.clone(),
        from,
        to: to.clone(),
        reason: format!(
            "{pkg}@{to} declares optionalDependencies on {members}, which {} never published. \
             The package cannot install, so this bump cannot go green — no code change fixes it.",
            if missing.len() == 1 { "was" } else { "were" }
        ),
    })
}

/**
 * The comment left on the PR. Written as a record for a human.
 */
pub fn bad_bump_comment(bad: &BadBump) -> String {
    format!(
        "⛔ Auto-detected by PR Queue Worker — **unshippable dependency bump**.\\n\\n\
        {reason}\\n\\n\
        Evidence: `npm view {pkg}@{to} optionalDependencies` names platform packages that return 404 from the registry.\\n\\n\
        This PR is left open on purpose — closing a Dependabot bump is a silent loss. \
        To fix it, bump `{pkg}` to a release whose platform packages were actually published \
        (or pin it back to `{from}`). The AI fix was **not** run: there is nothing in this branch for it to change.",
        reason = bad.reason,
        pkg = bad.pkg,
        to = bad.to,
        from = bad.from
    )
}

/**
 * Post the evidence as a PR comment, best-effort.
 *
 * Returns the HTTP status so the caller can report a failed post, but never
 * throws.
 */
pub async fn comment_bad_bump(api: &GitHubApi, token: &str, repo: &str, pr: i64, bad: &BadBump) -> u16 {
    let res = api
        .request(
            "POST",
            &format!("/repos/{repo}/issues/{pr}/comments"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(serde_json::json!({ "body": bad_bump_comment(bad) })),
                retries: None,
            },
        )
        .await;
    res.status
}
