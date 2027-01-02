// biome-ignore-all lint/suspicious/noExplicitAny: ported pr_agent code / test fixtures use untyped JSON
/*
 * PR-Agent review safety analysis — port of `scripts/pr-queue-worker.py`
 * lines 352-391 (`analyze_review_safety`).
 *
 * The worker will not AI-fix or merge a PR unless the bot's review body says
 * it is safe. This module is that gate: it scores the body and blocks on the
 * two conditions that make a review untrustworthy (a generator error, or a
 * real security / breaking-change finding).
 *
 * TWO REGEX FACTS THIS PORT DOES NOT CHANGE. They are most of the module:
 *
 * 1. THE DOT IS LINE-SCOPED, for the PHRASE patterns. Neither Python's `.` nor
 *    JS's `.` matches a newline, so every `⚡`/`🧪`/`⏱️` phrase pattern can only
 *    see the line the emoji is on. Do not add the `s` flag to those.
 *
 * 2. THE PHRASE FLAGS ARE ASYMMETRIC, and that is intentional. The "danger"
 *    patterns are case-insensitive (the bot may write "Security concern" or
 *    "security concerns"); the "clear" patterns are NOT, because their wording
 *    is load-bearing — `No major issues detected` must match literally.
 */

use std::sync::LazyLock;

use regex::Regex;

/// Python's `(safe, reasons, score)` triple, as an object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafetyResult {
    pub safe: bool,
    pub reasons: Vec<String>,
    pub score: i64,
}

/// Python's starting score (line 355).
const BASE_SCORE: i64 = 5;
/// The pass threshold, applied AFTER clamping (Python line 391).
const SAFE_THRESHOLD: i64 = 6;
/// Minimum PR-Agent reviewer score (0-100) to treat `⚡ Key issues` as advisory
/// when the `🔒` security row is clean.
const REVIEWER_SCORE_PASS: i64 = 70;

/** Python line 357, verbatim and in order. The first hit wins and short-circuits
 * the whole analysis with score 0 — a body that failed to generate has no
 * meaningful sections to score. */
const ERROR_PATTERNS: &[&str] = &[
    "Failed to generate",
    "Error during",
    "RetryError",
    "traceback",
    "Internal Server Error",
];

/// The verdict a `🔒` row carries: `clear` (the reviewer found nothing),
/// `concern` (it reported something), or `absent` (no such row in the body).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecurityVerdict {
    Clear,
    Concern,
    Absent,
}

/**
 * The boundary of one review section: a cell close (`</td>`), an `### ` heading,
 * or the next emoji-led row heading.
 *
 * NEITHER a bare newline NOR a blank line is a boundary, and each was tried and
 * was wrong in a different way. `</td>` and the next emoji heading are exactly
 * what the format emits only when a section ends.
 */
const SEC_SECTION_END: &str = r"(?m)</td>|^\s*#{2,6}\s|^\s*---\s*$|\n\s*(?:🔒|⚡|🧪|⏱️|🏅|🔫|📝|🔀|✨|🎫|🔍)\s";

/**
 * The verdict words a model's YAML produced for "nothing wrong here". Matched
 * against the row's CONTENT with the heading already stripped.
 */
const SEC_NEGATION: &str = r"(?i)^(?:no(?:\s+(?:security\s+concerns?|key\s+issues?|major\s+issues?|issues?|problems?)(?:\s+(?:identified|detected|found))?)?|none(?:\s+(?:identified|detected|found))?|n/a|na)[.\s!]*$";

static ERROR_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    ERROR_PATTERNS
        .iter()
        .map(|pat| Regex::new(&format!("(?i){}", regex::escape(pat))).unwrap())
        .collect()
});
static SEC_SECTION_END_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(SEC_SECTION_END).unwrap());
static SEC_NEGATION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(SEC_NEGATION).unwrap());
static HTML_TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
static CODE_FENCE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)```[a-z]*|~~~|&nbsp;").unwrap());
static SECURITY_PHRASE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)no security concerns identified|security concerns?").unwrap());
static BULLET_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[>\s*+-]+").unwrap());
static NBSP_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&nbsp;").unwrap());
static SCORE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)score\D{0,10}(\d{1,3})").unwrap());
static ISSUES_ROW_HEADING_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(ISSUES_ROW_HEADING).unwrap());
static ISSUES_CLEAR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(ISSUES_CLEAR).unwrap());
static ISSUES_DANGER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(ISSUES_DANGER).unwrap());
static TEST_MISSING_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(TEST_MISSING).unwrap());
static TEST_IRRELEVANT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(TEST_IRRELEVANT).unwrap());
static EFFORT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(EFFORT).unwrap());

fn read_security_row(body: &str) -> (SecurityVerdict, String) {
    let start = match body.find('🔒') {
        Some(s) => s,
        None => return (SecurityVerdict::Absent, String::new()),
    };
    let rest = &body[start + "🔒".len()..];
    let end = SEC_SECTION_END_RE.find(rest).map(|m| m.start());
    let row = match end {
        Some(e) => &rest[..e],
        None => rest,
    };
    let mut detail = HTML_TAG_RE.replace_all(row, " ").to_string();
    detail = CODE_FENCE_RE.replace_all(&detail, " ").to_string();
    detail = SECURITY_PHRASE_RE.replace_all(&detail, " ").to_string();
    detail = BULLET_RE.replace_all(&detail, " ").to_string();
    let detail = detail.trim().to_string();
    let verdict = if SEC_NEGATION_RE.is_match(&detail) || detail.is_empty() {
        SecurityVerdict::Clear
    } else {
        SecurityVerdict::Concern
    };
    (verdict, detail)
}

fn read_reviewer_score(body: &str) -> Option<i64> {
    let start = body.find('🏅')?;
    let rest = &body[start + "🏅".len()..];
    let end = SEC_SECTION_END_RE.find(rest).map(|m| m.start());
    let row = end.map_or(rest, |e| &rest[..e]);
    let no_html = HTML_TAG_RE.replace_all(row, " ");
    let stripped = NBSP_RE.replace_all(&no_html, " ");
    SCORE_RE
        .captures(&stripped)
        .and_then(|cap| cap.get(1)?.as_str().parse::<i64>().ok())
}

/**
 * The heading a ⚡ row uses when it carries the model's findings list. TWO
 * labels, both live.
 */
const ISSUES_ROW_HEADING: &str = r"(?i)key issues to review|recommended focus areas for review";

fn read_issues_row(body: &str) -> &'static str {
    let start = match body.find('⚡') {
        Some(s) => s,
        None => return "absent",
    };
    let rest = &body[start + "⚡".len()..];
    let end = SEC_SECTION_END_RE.find(rest).map(|m| m.start());
    let row = match end {
        Some(e) => &rest[..e],
        None => rest,
    };
    if !ISSUES_ROW_HEADING_RE.is_match(row) {
        return "absent";
    }
    let mut detail = HTML_TAG_RE.replace_all(row, " ").to_string();
    detail = CODE_FENCE_RE.replace_all(&detail, " ").to_string();
    detail = ISSUES_ROW_HEADING_RE.replace_all(&detail, " ").to_string();
    detail = BULLET_RE.replace_all(&detail, " ").to_string();
    let detail = detail.trim().to_string();
    if SEC_NEGATION_RE.is_match(&detail) || detail.is_empty() {
        "clear"
    } else {
        "reported"
    }
}

/** Python line 370. */
const ISSUES_CLEAR: &str = r"⚡.*No major (issues|problems) detected";
/** Python line 371. */
const ISSUES_DANGER: &str = r"(?i)⚡.*(breaking change|major issue|critical|problem detected)";
/** Python line 379 — `tests?` is greedy-optional, so "test missing" matches too. */
const TEST_MISSING: &str = r"(?i)🧪.*(Test required|tests? missing|no tests found)";
/** Python line 380. Wins over TEST_MISSING: the bot says the tests are irrelevant. */
const TEST_IRRELEVANT: &str = r"(?i)🧪.*No relevant tests";
/** Python line 384. Lazy — see fact 3. */
const EFFORT: &str = r"⏱️.*?(\d+)";

/**
 * Python `analyze_review_safety(body)` (lines 352-391).
 *
 * Scoring is additive and order-sensitive; the early returns are what make a
 * body "unsafe" rather than merely low-scoring, so a security concern and a
 * zero-effort review are different outcomes (one blocks, the other may still
 * pass at score 6).
 */
pub fn analyze_review_safety(body: &str) -> SafetyResult {
    if body.is_empty() {
        return SafetyResult {
            safe: false,
            reasons: vec!["❌ No review".to_string()],
            score: 0,
        }; // line 354
    }

    let mut reasons: Vec<String> = Vec::new();
    let mut score = BASE_SCORE;

    for (re, pat) in ERROR_RES.iter().zip(ERROR_PATTERNS) {
        // Python re.search with re.IGNORECASE — a bare substring test is NOT
        // equivalent: "Traceback (most recent call last)" must match "traceback".
        if re.is_match(body) {
            return SafetyResult {
                safe: false,
                reasons: vec![format!("❌ Review error: {pat}")],
                score: 0,
            };
        }
    }

    let (sec_verdict, _sec_detail) = read_security_row(body);
    if sec_verdict == SecurityVerdict::Clear {
        reasons.push("✅ Security: clean".to_string());
        score += 2;
    } else if sec_verdict == SecurityVerdict::Concern {
        return SafetyResult {
            safe: false,
            reasons: vec!["🔴 Security concern — blocking".to_string()],
            score: 0,
        };
    } else {
        // No `🔒` row at all. Neither a pass nor a penalty.
        reasons.push("⚠️ No security row in the review".to_string());
    }

    let issues = read_issues_row(body);
    let reviewer_score = read_reviewer_score(body);
    let advisory_issues_allowed = issues == "reported"
        && sec_verdict == SecurityVerdict::Clear
        && reviewer_score.is_some_and(|s| s >= REVIEWER_SCORE_PASS);
    if issues == "reported" && !advisory_issues_allowed {
        return SafetyResult {
            safe: false,
            reasons: vec!["🔴 Review findings need resolution — blocking".to_string()],
            score: 0,
        };
    }
    if advisory_issues_allowed {
        reasons.push(format!(
            "⚠️ Advisory review findings (reviewer score: {}/100)",
            reviewer_score.unwrap()
        ));
    } else if issues == "clear" || ISSUES_CLEAR_RE.is_match(body) {
        reasons.push("✅ No major issues".to_string());
        score += 2;
    } else if ISSUES_DANGER_RE.is_match(body) {
        return SafetyResult {
            safe: false,
            reasons: vec!["🔴 Major issues — blocking".to_string()],
            score: 0,
        };
    } else {
        reasons.push("⚠️ Issues unclear".to_string());
        score -= 1;
    }

    // Python lines 379-382: a missing-test warning is suppressed when the body
    // ALSO says the tests are irrelevant.
    let test_missing = TEST_MISSING_RE.is_match(body);
    let test_irrelevant = TEST_IRRELEVANT_RE.is_match(body);
    if test_missing && !test_irrelevant {
        reasons.push("⚠️ Tests missing".to_string());
        score -= 1;
    }

    // Python lines 384-388.
    let effort_rating = EFFORT_RE
        .captures(body)
        .and_then(|cap| cap.get(1).map(|m| m.as_str().parse::<i64>().unwrap_or(0)));
    if let Some(rating) = effort_rating {
        if rating >= 4 {
            reasons.push(format!("⚠️ Large PR (effort: {rating})"));
            score -= 1;
        } else {
            score += 1;
        }
    } else {
        score += 1;
    }

    // Python line 390, then line 391. Clamp BEFORE the comparison.
    let clamped = score.clamp(0, 10);
    SafetyResult {
        safe: clamped >= SAFE_THRESHOLD,
        reasons,
        score: clamped,
    }
}
