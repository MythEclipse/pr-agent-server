use laravel::db::seeder;

/// The default seeder intentionally creates nothing: accounts are provisioned
/// with `pr-agent-server admin:create` (or Google sign-in against the
/// AUTH_ALLOWED_EMAILS allowlist).
#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
    Ok(())
}
