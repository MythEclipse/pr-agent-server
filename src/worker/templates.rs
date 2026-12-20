//! Dependabot / CodeQL templates embedded in the binary so the worker does
//! not depend on its build directory layout at runtime.

pub const DEPENDABOT_YML: &str = include_str!("templates/dependabot.yml");
pub const DEPENDABOT_GMW_YML: &str = include_str!("templates/dependabot-gmw.yml");
pub const DEPENDABOT_AUTO_MERGE_YML: &str = include_str!("templates/dependabot-auto-merge.yml");
pub const CODEQL_YML: &str = include_str!("templates/codeql.yml");

/// Template body by filename (as installed under `.github/`).
pub fn template_body(filename: &str) -> Option<&'static str> {
    match filename {
        "dependabot.yml" => Some(DEPENDABOT_YML),
        "dependabot-gmw.yml" => Some(DEPENDABOT_GMW_YML),
        "dependabot-auto-merge.yml" => Some(DEPENDABOT_AUTO_MERGE_YML),
        "codeql.yml" => Some(CODEQL_YML),
        _ => None,
    }
}
