use laravel::auth::Auth;
use laravel::container::Inject;
use laravel::hash::Password;
use laravel::inertia::{self, Inertia, Page, props};
use laravel::prelude::*;

use crate::config::PrAgentConfig;
use crate::http::handlers::reviews;
use crate::models::User;

#[laravel::auth::page(login)]
pub async fn show_login(cfg: Inject<PrAgentConfig>) -> Page {
    inertia::render(
        "login",
        props! {
            googleEnabled => cfg.google_enabled(),
            hasPasswordLogin => true,
        },
    )
}

#[laravel::input]
#[validate(anyone)]
pub struct LoginForm {
    #[transform(lowercase)]
    #[validate(required, email)]
    pub email: String,
    #[validate(required)]
    pub password: Password,
    #[serde(default)]
    pub remember: bool,
}

pub async fn login(
    auth: Auth<User>,
    cfg: Inject<PrAgentConfig>,
    Valid(form): Valid<LoginForm>,
) -> laravel::Result<Redirect> {
    if !cfg.is_email_allowed(&form.email) {
        laravel::abort!(403, "not authorised");
    }
    auth.attempt(&form.email, &form.password)
        .remember(form.remember)
        .await?;
    Ok(Redirect::intended(reviews::index, ()))
}

pub async fn logout(auth: Auth<User>, inertia: Inertia) -> laravel::Result<Redirect> {
    auth.logout().await?;
    inertia.clear_history();
    Ok(Redirect::to("/login"))
}
