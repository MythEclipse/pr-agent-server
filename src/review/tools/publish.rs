use crate::services::github::GitHubProvider;

/// Publish the tool output as a persistent comment: find the previous comment
/// starting with `header` and update it in place, else create a new one.
pub async fn publish_persistent(
    provider: &GitHubProvider<'_>,
    markdown: &str,
    header: &str,
    name: &str,
    final_update_message: bool,
) -> Result<(), String> {
    provider
        .publish_persistent_comment(markdown, header, name, final_update_message)
        .await
}
