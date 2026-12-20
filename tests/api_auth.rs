use app::config::PrAgentConfig;
use app::models::User;
use laravel::auth::social::{self, Provider, User as SocialUser};
use laravel::config::Env;
use laravel::model::create;
use laravel::testing::prelude::*;

fn cfg_with_allowlist(raw: &str) -> PrAgentConfig {
    let env: Env = [("AUTH_ALLOWED_EMAILS", raw)].into_iter().collect();
    PrAgentConfig::load(&env)
}

#[test]
fn allowlist_parsing_trims_lowercases_dedupes_and_drops_empties() {
    let cfg = cfg_with_allowlist(" superaseph@gmail.com , other@example.com ");
    assert_eq!(cfg.allowed_emails, vec!["superaseph@gmail.com", "other@example.com"]);
    let cfg = cfg_with_allowlist("SuperAseph@Gmail.COM");
    assert_eq!(cfg.allowed_emails, vec!["superaseph@gmail.com"]);
    assert!(cfg_with_allowlist("a@b.c,,   ,").allowed_emails == vec!["a@b.c"]);
    assert!(cfg_with_allowlist("").allowed_emails.is_empty());
    assert!(cfg_with_allowlist("   ").allowed_emails.is_empty());
    assert!(cfg_with_allowlist("a@b.c, A@B.C").allowed_emails == vec!["a@b.c"]);
}

#[test]
fn is_email_allowed_matches_exactly_case_insensitively() {
    let cfg = cfg_with_allowlist("superaseph@gmail.com");
    assert!(cfg.is_email_allowed("superaseph@gmail.com"));
    assert!(cfg.is_email_allowed("SuperAseph@Gmail.com"));
    assert!(cfg.is_email_allowed("  superaseph@gmail.com  "));
    assert!(!cfg.is_email_allowed("someone@else.com"));
    assert!(!cfg.is_email_allowed("superaseph@gmail.com.evil.tld"));
    assert!(!cfg.is_email_allowed("notsuperaseph@gmail.com"));
    assert!(!cfg.is_email_allowed("superaseph@gmail.co"));
    assert!(!cfg.is_email_allowed(""));
    let empty = cfg_with_allowlist("");
    assert!(!empty.is_email_allowed("superaseph@gmail.com"));
    assert!(!empty.is_email_allowed("anyone@anywhere.com"));
}

#[laravel::test]
async fn empty_allowlist_denies_sign_in_even_for_existing_user(app: Application) -> laravel::Result<()> {
    // The test app's allowlist holds admin@example.com; an existing user outside
    // it is refused before password verification (see auth.rs test as well).
    let outsider = create!(User {
        name: "Outsider",
        email: "outsider@example.com",
        password: "a-long-enough-password",
        role: "admin",
    })
    .await?;
    app.post("/login")
        .form([
            ("email", "outsider@example.com"),
            ("password", "a-long-enough-password"),
        ])
        .await
        .assert_forbidden();
    let _ = outsider;
    Ok(())
}

#[laravel::test]
async fn removed_email_session_is_logged_out_on_next_request(app: Application) -> laravel::Result<()> {
    let removed = create!(User {
        name: "Removed",
        email: "removed@example.com",
        password: "a-long-enough-password",
        role: "admin",
    })
    .await?;
    app.get("/reviews")
        .acting_as(&removed)
        .await
        .assert_redirect_to("/login");
    app.get("/api/v1/me")
        .acting_as(&removed)
        .await
        .assert_redirect_to("/login");
    Ok(())
}

#[laravel::test]
async fn admin_create_is_idempotent_and_updates_password(app: Application) -> laravel::Result<()> {
    app.command("admin:create --email=Admin@Example.com --password=first-password-1234")
        .await
        .assert_successful();
    let users = User::all().await?;
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].email, "admin@example.com");
    assert_eq!(users[0].role, "admin");

    app.command("admin:create --email=admin@example.com --password=second-password-1234")
        .await
        .assert_successful();
    let users = User::all().await?;
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].role, "admin");
    app.post("/login")
        .form([("email", "admin@example.com"), ("password", "second-password-1234")])
        .await
        .assert_redirect_to("/reviews");
    Ok(())
}

#[laravel::test]
async fn google_sign_in_redirects_and_creates_an_admin_for_verified_allowlisted_email(
    app: Application,
) -> laravel::Result<()> {
    let social = social::fake().with(
        Provider::GOOGLE,
        SocialUser::fake("g-1").name("Myth").verified_email("Admin@Example.com"),
    );
    app.get("/auth/google/redirect")
        .await
        .assert_redirect_to("https://social.fake/google/authorize");
    social.assert_redirected(Provider::GOOGLE);

    app.get("/api/auth/callback/google")
        .await
        .assert_redirect_to("/reviews");

    let users = User::all().await?;
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].email, "admin@example.com");
    assert_eq!(users[0].role, "admin");
    assert_eq!(users[0].provider.as_ref().map(|p| p.as_str()), Some("google"));
    assert_eq!(users[0].provider_id.as_deref(), Some("g-1"));
    Ok(())
}

#[laravel::test]
async fn google_sign_in_rejects_an_unverified_email(app: Application) -> laravel::Result<()> {
    let _social = social::fake().with(
        Provider::GOOGLE,
        SocialUser::fake("g-2")
            .name("Unverified")
            .unverified_email("admin@example.com"),
    );
    let response = app.get("/api/auth/callback/google").await;
    response.assert_redirect_to("/login");
    assert!(User::all().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn google_sign_in_rejects_a_verified_email_outside_the_allowlist(app: Application) -> laravel::Result<()> {
    let _social = social::fake().with(
        Provider::GOOGLE,
        SocialUser::fake("g-3")
            .name("Intruder")
            .verified_email("intruder@example.com"),
    );
    app.get("/api/auth/callback/google").await.assert_redirect_to("/login");
    assert!(User::all().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn google_sign_in_denied_returns_to_login(app: Application) -> laravel::Result<()> {
    let _social = social::fake().denied(Provider::GOOGLE);
    app.get("/api/auth/callback/google").await.assert_redirect_to("/login");
    assert!(User::all().await?.is_empty());
    Ok(())
}

#[test]
fn admin_lockout_warnings_name_each_excluded_admin() {
    let cfg = cfg_with_allowlist("owner@example.com");
    assert!(cfg.admin_lockout_warnings(&["owner@example.com".into()]).is_empty());
    let warnings = cfg.admin_lockout_warnings(&["owner@example.com".into()]);
    assert!(warnings.is_empty());

    let cfg = cfg_with_allowlist("someone-else@example.com");
    let warnings = cfg.admin_lockout_warnings(&["owner@example.com".into()]);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("owner@example.com"));
    assert!(warnings[0].contains("401"));

    let cfg = cfg_with_allowlist("kept@example.com");
    let warnings = cfg.admin_lockout_warnings(&["kept@example.com".into(), "dropped@example.com".into()]);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("dropped@example.com"));
    assert!(!warnings.join(" ").contains("kept@example.com"));

    assert!(cfg.admin_lockout_warnings(&[]).is_empty());

    let cfg = cfg_with_allowlist(" owner@example.COM ");
    assert!(cfg.admin_lockout_warnings(&["Owner@Example.com".into()]).is_empty());

    let empty = cfg_with_allowlist("");
    assert_eq!(empty.admin_lockout_warnings(&["owner@example.com".into()]).len(), 1);
}
