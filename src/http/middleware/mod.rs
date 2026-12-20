mod handle_inertia_requests;

use laravel::auth::Auth;
use laravel::container::Inject;
use laravel::http::{Next, middleware};
use laravel::prelude::*;

use crate::config::PrAgentConfig;
use crate::models::User;

pub use handle_inertia_requests::HandleInertiaRequests;

/// Re-checks the allowlist on every authenticated request. A user removed from
/// `AUTH_ALLOWED_EMAILS` loses access immediately rather than when the session
/// expires, matching the legacy server's per-request check.
#[middleware]
pub async fn ensure_allowed_email(
    auth: Auth<User>,
    cfg: Inject<PrAgentConfig>,
    request: Request,
    next: Next,
) -> laravel::Result<Response> {
    if let Some(user) = auth.user().await? {
        if !cfg.is_email_allowed(&user.email) {
            tracing::warn!(
                email = %user.email,
                "refusing existing session: email is no longer on AUTH_ALLOWED_EMAILS"
            );
            auth.logout().await?;
            return Ok(Redirect::to("/login").into_response());
        }
    }
    Ok(next.run(request).await)
}

/// Dashboard pages and admin JSON endpoints require the `admin` role.
#[middleware]
pub async fn require_admin(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    let Some(user) = auth.user().await? else {
        return Ok(Redirect::to("/login").into_response());
    };
    if !user.is_admin() {
        laravel::abort!(403, "admin role required");
    }
    Ok(next.run(request).await)
}
