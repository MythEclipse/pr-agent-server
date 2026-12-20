use laravel::auth::Auth;
use laravel::auth::social::{self, Provider};
use laravel::container::Inject;
use laravel::model::{create, update};
use laravel::prelude::*;

use crate::config::PrAgentConfig;
use crate::http::handlers::{auth as auth_handlers, reviews};
use crate::models::User;

pub async fn redirect(Params(provider): Params<Provider>) -> laravel::Result<Redirect> {
    social::redirect(provider)
}

pub async fn callback(
    Params(provider): Params<Provider>,
    auth: Auth<User>,
    cfg: Inject<PrAgentConfig>,
) -> laravel::Result<Redirect> {
    let profile = match social::user(provider).await {
        Ok(profile) => profile,
        Err(social::Error::Denied) => return Ok(redirect!(auth_handlers::show_login)),
        Err(err) => return Err(err.into()),
    };
    let Some(email) = profile.verified_email().map(str::to_lowercase) else {
        return Ok(redirect!(auth_handlers::show_login).with("status", "We couldn't confirm your email address."));
    };
    if !cfg.is_email_allowed(&email) {
        tracing::warn!(email = %email, "refusing social sign-in: email is not on AUTH_ALLOWED_EMAILS");
        return Ok(
            redirect!(auth_handlers::show_login).with("status", "This email address is not authorised to sign in.")
        );
    }
    let Some(user) = find_or_create_user(&profile, &email).await? else {
        return Ok(redirect!(auth_handlers::show_login).with("status", "We couldn't confirm your email address."));
    };
    auth.login(&user).remember(true).await?;
    Ok(Redirect::intended(reviews::index, ()))
}

async fn find_or_create_user(profile: &social::User, email: &str) -> laravel::Result<Option<User>> {
    let linked = User::first_where(User::provider.eq(&profile.provider) & User::provider_id.eq(&profile.id)).await?;
    if linked.is_some() {
        return Ok(linked);
    }
    if let Some(mut user) = User::first_where(User::email.eq(email)).await? {
        if user.email_verified_at.is_none() {
            update!(user {
                password: None,
                email_verified_at: laravel::now()
            })
            .await?;
        }
        if user.provider.is_none() {
            update!(user {
                provider: &profile.provider,
                provider_id: &profile.id
            })
            .await?;
        }
        if !user.is_admin() {
            update!(user { role: "admin" }).await?;
        }
        return Ok(Some(user));
    }
    let user = create!(User {
        name: profile.name.as_deref().unwrap_or(email),
        email,
        email_verified_at: laravel::now(),
        provider: &profile.provider,
        provider_id: &profile.id,
        role: "admin",
    })
    .await?;
    Ok(Some(user))
}
