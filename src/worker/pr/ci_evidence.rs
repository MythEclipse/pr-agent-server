// WHAT BROKE, for the agent.
//
// The AI fix sees one generic prompt on every run: "improve code quality of ALL
// changed files". It is never told WHY the PR is stuck. That is fine for a branch
// with nothing wrong, and useless for the case that actually blocks the queue — a
// red CI caused by a real failure the agent must diagnose. Measured: mcpedia#28 sat
// on `⏭️ Already fixed at this SHA` for 97 consecutive ticks with a red CI, because a
// vitest bump has nothing to "improve" and the blocker was CI itself.
//
// So the pre-fix pipeline reads the failure out of GitHub and puts it IN the prompt.
// The data comes from check-run ANNOTATIONS (`/check-runs/{id}/annotations`), which
// is where GitHub stores path, line and a message for a failing job.
//
// Everything here is BEST-EFFORT and never throws. A prompt with no evidence is the
// prompt we already had; a prompt step that blew up would take the whole PR down
// with it.

use crate::worker::github::{GitHubApi, RequestOpts};
use crate::worker::pr::ci::{is_self_check, list_check_runs};

/// One failing job, reduced to what a prompt can use.
#[derive(Clone, Debug)]
pub struct CiFailure {
    /// Check-run name, e.g. `verify` or `test (20.x)`.
    pub name: String,
    /// GitHub's conclusion: failure | timed_out | cancelled | startup_failure | …
    pub conclusion: String,
    /// Annotations, already trimmed; empty when the run published none.
    pub annotations: Vec<Annotation>,
    /// `output.summary`/`output.text` when a composite action wrote one.
    pub output: String,
}

#[derive(Clone, Debug)]
pub struct Annotation {
    pub path: String,
    pub line: Option<i64>,
    pub level: String,
    pub message: String,
}

const MAX_FAILING_JOBS: usize = 3;
const MAX_ANNOTATIONS_PER_JOB: usize = 5;
const MAX_MESSAGE_CHARS: usize = 900;
const MAX_OUTPUT_CHARS: usize = 1200;
/// Total budget for the whole evidence block, so one pathological run cannot
/// crowd out the changed-file list the prompt also has to carry.
const MAX_TOTAL_CHARS: usize = 6000;

const RED: &[&str] = &[
    "failure",
    "timed_out",
    "cancelled",
    "action_required",
    "stale",
    "startup_failure",
];

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut end = max;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}… [truncated, {} more chars]", &s[..end], s.len() - end)
    }
}

fn is_generic_exit_annotation(message: &str) -> bool {
    let trimmed = message.trim();
    trimmed.starts_with("Process completed with exit code ")
}

fn strip_ansi_and_timestamp(line: &str) -> String {
    static ANSI_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap());
    static TS_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+Z\s+").unwrap());
    let no_ts = TS_RE.replace(line, "");
    ANSI_RE.replace_all(&no_ts, "").trim_end().to_string()
}

pub fn extract_log_errors(raw_log: &str, max_chars: usize) -> String {
    static ERR_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(^|\s)(error(\[E\d+\])?:|FAILED|panicked at|cannot find|mismatched types|unresolved import|##\[error\])",
        )
        .unwrap()
    });
    let cleaned: Vec<String> = raw_log
        .lines()
        .map(strip_ansi_and_timestamp)
        .filter(|l| !l.is_empty())
        .collect();
    if cleaned.is_empty() {
        return String::new();
    }
    let matches: Vec<&str> = cleaned
        .iter()
        .map(String::as_str)
        .filter(|l| ERR_RE.is_match(l))
        .take(25)
        .collect();
    let excerpt = if !matches.is_empty() {
        matches.join("\n")
    } else {
        let start = cleaned.len().saturating_sub(25);
        cleaned[start..].join("\n")
    };
    clip(&excerpt, max_chars)
}

async fn read_job_log_excerpt(api: &GitHubApi, token: &str, repo: &str, run: &serde_json::Value) -> String {
    let Some(id) = run.get("id").and_then(|v| v.as_i64()) else {
        return String::new();
    };
    let (status, text) = api
        .request_text(
            &format!("/repos/{repo}/actions/jobs/{id}/logs"),
            RequestOpts {
                token: Some(token.to_string()),
                json: None,
                retries: Some(1),
            },
        )
        .await;
    if status != 200 || text.trim().is_empty() {
        return String::new();
    }
    extract_log_errors(&text, MAX_OUTPUT_CHARS)
}

/// GitHub returns `start_line`/`line` inconsistently; either is good enough.
fn line_of(a: &serde_json::Map<String, serde_json::Value>) -> Option<i64> {
    a.get("start_line").or_else(|| a.get("line")).and_then(|v| v.as_i64())
}

fn str_of(v: &serde_json::Value) -> String {
    if v.is_string() {
        v.as_str().unwrap_or("").to_string()
    } else {
        String::new()
    }
}

fn obj<'a>(v: &'a serde_json::Value) -> &'a serde_json::Map<String, serde_json::Value> {
    static EMPTY: std::sync::LazyLock<serde_json::Map<String, serde_json::Value>> =
        std::sync::LazyLock::new(serde_json::Map::new);
    v.as_object().unwrap_or(&EMPTY)
}

/**
 * Read the failing checks and their annotations for a SHA.
 *
 * Returns `[]` for every failure mode — a green run, a repo with no checks, a
 * token without `checks:read`, a GitHub 5xx. The caller treats an empty list as
 * "no evidence available" and falls back to the generic prompt.
 */
pub async fn collect_ci_failures(api: &GitHubApi, token: &str, repo: &str, sha: &str) -> Vec<CiFailure> {
    // THE WHOLE BODY IS GUARDED, not just the per-annotation read.
    let (status, runs, _complete) = list_check_runs(api, token, repo, sha).await;
    if status != 200 && runs.is_empty() {
        return Vec::new();
    }
    // THE WORKER'S OWN MERGE JOB IS NOT CI EVIDENCE.
    let failing: Vec<&serde_json::Value> = runs
        .iter()
        .filter(|r| !is_self_check(r))
        .filter(|r| {
            obj(r).get("status").and_then(|v| v.as_str()) == Some("completed")
                && RED.contains(&obj(r).get("conclusion").and_then(|v| v.as_str()).unwrap_or(""))
        })
        .take(MAX_FAILING_JOBS)
        .collect();
    let mut failures: Vec<CiFailure> = Vec::new();
    for run in failing {
        let output = obj(run)
            .get("output")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let out_parts: Vec<String> = [
            str_of(&output.get("title").cloned().unwrap_or(serde_json::Value::Null)),
            str_of(&output.get("summary").cloned().unwrap_or(serde_json::Value::Null)),
            str_of(&output.get("text").cloned().unwrap_or(serde_json::Value::Null)),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
        let name = str_of(&run.get("name").cloned().unwrap_or(serde_json::Value::Null));
        let annotations = read_annotations(api, token, repo, run).await;
        let mut output_text = clip(&out_parts.join("\n"), MAX_OUTPUT_CHARS);
        let annotations_sparse =
            annotations.is_empty() || annotations.iter().all(|a| is_generic_exit_annotation(&a.message));
        if output_text.is_empty() && annotations_sparse {
            let excerpt = read_job_log_excerpt(api, token, repo, run).await;
            if !excerpt.is_empty() {
                output_text = excerpt;
            }
        }
        failures.push(CiFailure {
            name: if name.is_empty() {
                "(unnamed check)".to_string()
            } else {
                name
            },
            conclusion: str_of(&run.get("conclusion").cloned().unwrap_or(serde_json::Value::Null)),
            annotations,
            output: output_text,
        });
    }
    failures
}

/**
 * Annotations for one check run. A per-run read is needed because the list
 * endpoint does not embed them. 403/404 is normal and is not worth reporting.
 */
async fn read_annotations(api: &GitHubApi, token: &str, repo: &str, run: &serde_json::Value) -> Vec<Annotation> {
    let id = run.get("id").and_then(|v| v.as_i64());
    let Some(id) = id else {
        return Vec::new();
    };
    let res = api
        .request(
            "GET",
            &format!("/repos/{repo}/check-runs/{id}/annotations"),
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
    let Some(arr) = res.data.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter(|a| str_of(&a.get("annotation_level").cloned().unwrap_or(serde_json::Value::Null)) == "failure")
        .filter(|a| {
            !str_of(&a.get("message").cloned().unwrap_or(serde_json::Value::Null))
                .trim()
                .is_empty()
        })
        .take(MAX_ANNOTATIONS_PER_JOB)
        .map(|a| {
            let path = str_of(&a.get("path").cloned().unwrap_or(serde_json::Value::Null));
            let line = line_of(obj(a));
            let level = str_of(&a.get("annotation_level").cloned().unwrap_or(serde_json::Value::Null));
            let message = clip(
                &str_of(&a.get("message").cloned().unwrap_or(serde_json::Value::Null)),
                MAX_MESSAGE_CHARS,
            );
            Annotation {
                path,
                line,
                level,
                message,
            }
        })
        .collect()
}

/**
 * Render the evidence as prompt text.
 *
 * Written as an instruction, not a log dump: the agent is told what to DO with
 * each failure and, crucially, told NOT to rewrite a workflow file to make a
 * failing test disappear.
 */
pub fn render_ci_failures(failures: &[CiFailure]) -> String {
    if failures.is_empty() {
        return String::new();
    }
    let blocks: Vec<String> = failures
        .iter()
        .map(|f| {
            let mut lines = vec![format!("### {} — {}", f.name, f.conclusion)];
            if !f.output.is_empty() {
                lines.push(clip(&f.output, MAX_OUTPUT_CHARS));
            }
            for a in &f.annotations {
                let where_ = match (a.path.as_str(), a.line) {
                    (p, Some(l)) if !p.is_empty() => format!("{p}:{l}"),
                    (p, None) if !p.is_empty() => p.to_string(),
                    (_, Some(l)) => l.to_string(),
                    _ => String::new(),
                };
                let prefix = if where_.is_empty() {
                    String::new()
                } else {
                    format!("[{where_}] ")
                };
                lines.push(format!("- {prefix}{}", a.message));
            }
            if f.annotations.is_empty() && f.output.is_empty() {
                lines.push(
                    "(GitHub published no annotation or log summary for this job — open it to read the log.)"
                        .to_string(),
                );
            }
            lines.join("\n")
        })
        .collect();
    clip(&blocks.join("\n\n"), MAX_TOTAL_CHARS)
}

/**
 * The prompt section. Only emitted when there IS evidence, so an ordinary
 * "improve the code" run keeps the exact prompt it always had.
 */
pub fn ci_failure_section(failures: &[CiFailure]) -> String {
    let body = render_ci_failures(failures);
    if body.is_empty() {
        return String::new();
    }
    format!(
        "CI IS FAILING ON THIS PR. These are the actual failures, read from GitHub:\n\n\
        {body}\n\n\
        Fix the CAUSE of these failures, in the code. Rules:\n\
        - Make the failing job pass. Do not work around it.\n\
        - Do NOT delete or skip tests, do NOT loosen assertions, and do NOT edit\n\
          workflow files or CI configuration to make a failure disappear.\n\
        - If a failure is genuinely unrelated to this PR (a broken base branch, a\n\
          flaky upstream), say so in your final message and change nothing for it.\n\
        - This is a FRESH CLONE: dependencies are NOT installed, so a test command\n\
          will fail to even start until you run the project's install step. Install\n\
          only if you need to reproduce the failure, and remember that installing\n\
          does not modify tracked files.\n\
        - If you cannot reproduce it here, still fix what the annotation shows. Say\n\
          in your final message what you changed and what you could not verify.\n\n"
    )
}
