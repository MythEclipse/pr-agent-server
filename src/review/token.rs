use std::sync::LazyLock;

use tiktoken_rs::CoreBPE;

static ENCODER: LazyLock<&'static CoreBPE> = LazyLock::new(tiktoken_rs::o200k_base_singleton);

/// Count tokens with the same o200k_base encoding the legacy `js-tiktoken`
/// encoder used. Falls back to the ~4 chars/token approximation if the
/// encoder cannot run.
pub fn count_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    match std::panic::catch_unwind(|| ENCODER.encode_with_special_tokens(text).len()) {
        Ok(count) => count,
        Err(_) => text.chars().count().div_ceil(4),
    }
}

/// Approximation of pr_agent's `TokenHandler.prompt_tokens`: render the system
/// and user prompt strings and count both.
pub fn count_prompt_tokens(
    system_template: &str,
    user_template: &str,
    vars: &serde_json::Value,
    render: fn(&str, &serde_json::Value) -> Result<String, String>,
) -> usize {
    match (render(system_template, vars), render(user_template, vars)) {
        (Ok(system), Ok(user)) => count_tokens(&system) + count_tokens(&user),
        _ => 0,
    }
}
