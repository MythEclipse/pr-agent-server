// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code; GitHub payloads are untyped JSON
/*
 * Toolchain pin guards — port of `scripts/pr-queue-worker.py` lines
 * 503-520 (`TOOLCHAIN_PINS`), 523-541 (`toolchain_pin_violation`) and 544-561
 * (`close_toolchain_pr`).
 *
 * `TOOLCHAIN_PINS` IS A POLICY TABLE, NOT CONFIGURATION. It is transcribed
 * package for package from Python, and it is deliberately not read from the
 * environment: a policy that an env var can silently switch off is not a
 * policy. Changing a pin is a code change, on purpose.
 */

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::pr::ci::CloseResult;

/**
 * Python `TOOLCHAIN_PINS` (lines 510-520), byte-for-byte.
 * `repo full name -> { package -> allowed major }`.
 */
pub const TOOLCHAIN_PINS: &[(&str, &[(&str, i64)])] = &[(
    "asepharyana/nextjs-template",
    &[
        ("typescript", 6),
        ("eslint", 9),
        ("eslint-config-next", 16),
        ("eslint-plugin-react", 7),
        ("@tsparticles/react", 3),
        ("@tsparticles/engine", 3),
        ("@tsparticles/slim", 3),
    ],
)];

fn pins_for(repo: &str) -> Option<&[(&str, i64)]> {
    TOOLCHAIN_PINS.iter().find(|(r, _)| *r == repo).map(|(_, p)| *p)
}

/**
 * Python line 531, anchored at the start (Python `re.match`).
 *
 * The anchor matters: a title with a prefix ("Re-run: chore(deps): …") must NOT
 * match, or a re-run of an old title would be judged as if it were the current
 * one. `^` is the JS spelling of `re.match`.
 */
const BUMP_TITLE: &str = r"^chore\(deps(?:-dev)?\): bump ([^ ]+) from ([0-9.]+) to ([0-9.]+)";

/** Python's `(pkg, old_ver, new_ver)` tuple, as an array. */
pub type PinViolation = (String, String, String);

/**
 * Python `toolchain_pin_violation(repo_full, title)` (lines 523-541).
 *
 * THE DIVERGENCE (deliberate): Python does `int(new_ver.split(".")[0])`, which
 * RAISES ValueError when the first segment is empty, and a raise inside this
 * call would abort the whole tick. Here a non-finite major returns None instead.
 * THIS FAILS OPEN: the `([0-9.]+)` capture is what produces the major, and a
 * Dependabot-generated title always yields a numeric major, so the only inputs
 * that reach the None branch are hand-written or corrupt.
 */
pub fn toolchain_pin_violation(repo: &str, title: &str) -> Option<PinViolation> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(BUMP_TITLE).unwrap());
    let pins = pins_for(repo)?; // Python lines 528-529
    let caps = RE.captures(title)?; // Python line 532-533
    let pkg = caps.get(1).map(|m| m.as_str().to_string())?;
    let old_ver = caps.get(2).map(|m| m.as_str().to_string())?;
    let new_ver = caps.get(3).map(|m| m.as_str().to_string())?;
    let allowed_pins: &[(&str, i64)] = pins;
    let allowed_major = allowed_pins.iter().find(|(p, _)| *p == pkg).map(|(_, v)| *v);
    let Some(allowed_major) = allowed_major else {
        return None; // Python lines 536-537
    };
    let new_major = to_major(&new_ver)?; // divergence, see above
    if new_major != allowed_major {
        return Some((pkg, old_ver, new_ver));
    }
    None
}

/**
 * The major version of `ver`, or null when it is not one.
 *
 * This is deliberately NOT `ver.split(".").next().parse::<i64>()`. Rust coerces
 * neither, but the Python `int()` rejects an empty segment; a strict `^\d+$`
 * reproduces its accept set for the input this regex can capture.
 */
fn to_major(ver: &str) -> Option<i64> {
    static DIGITS_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\d+$").unwrap());
    let segment = ver.split('.').next().unwrap_or("");
    if !DIGITS_RE.is_match(segment) {
        return None;
    }
    segment.parse::<i64>().ok()
}

/**
 * Python `close_toolchain_pr(token, repo_full, pr_num, pkg, old_ver, new_ver)`
 * (lines 544-561).
 *
 * Same ordering contract as `close_stale_ci_pr`: explanatory comment first
 * (best-effort — Python assigns its result and the call site discards it), then
 * the close PATCH. The comment is the only record of why a dependabot PR was
 * rejected, so it goes first.
 */
pub async fn close_toolchain_pr(
    api: &GitHubApi,
    token: &str,
    repo: &str,
    pr: i64,
    pkg: &str,
    old_ver: &str,
    new_ver: &str,
) -> CloseResult {
    let body = format!(
        "⛔ Auto-closed by PR Queue Worker — **toolchain pin violation**.\\n\\n\
        `{pkg}` {old_ver} → {new_ver} bumps a pinned toolchain package \
        whose major must stay as declared in `package.json` (exact pin) and \
        `.github/dependabot.yml` (`ignore` rule). The vendored Aceternity \
        components and the CI stack are validated against this major only.\\n\\n\
        This PR conflicts with the pinned toolchain policy and will **not** be merged. \
        To update the pin, open a regular PR that changes the policy explicitly."
    );
    let comment = api
        .request(
            "POST",
            &format!("/repos/{repo}/issues/{pr}/comments"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(serde_json::json!({ "body": body })),
                retries: None,
            },
        )
        .await;
    let closed = api
        .request(
            "PATCH",
            &format!("/repos/{repo}/pulls/{pr}"),
            RequestOpts {
                token: Some(token.to_string()),
                json: Some(serde_json::json!({ "state": "closed" })),
                retries: None,
            },
        )
        .await;
    CloseResult {
        status: closed.status,
        comment_status: comment.status,
    }
}
