use laravel::auth::Auth;
#[cfg(feature = "standalone")]
use laravel::hash;
use laravel::inertia::{self, Inertia, Page, props};
use laravel::prelude::*;
use laravel::rate_limit::{self, Limit};
#[cfg(feature = "standalone")]
use laravel::validation::InvalidInput;
use laravel::validation::ValidRequest;

use crate::http::handlers::admin::dashboard;
#[cfg(feature = "standalone")]
use crate::http::handlers::admin::onboarding;
#[cfg(feature = "standalone")]
use crate::http::handlers::admin::requests::local_password::LocalLogin;
use crate::http::handlers::requests::login::Login;
use crate::models::User;
#[cfg(feature = "standalone")]
use crate::models::{LocalWorkspace, SESSION_EPOCH_KEY};

#[laravel::auth::page(login)]
pub async fn show_login() -> laravel::Result<Page> {
    #[cfg(feature = "standalone")]
    let local_password = match LocalWorkspace::current().await {
        Ok(Some(workspace)) => workspace.password_enabled,
        _ => false,
    };
    #[cfg(not(feature = "standalone"))]
    let local_password = false;

    Ok(inertia::render("admin/Login", props! { local_password }))
}

pub async fn login(auth: Auth<User>, form: ValidRequest<Login>) -> laravel::Result<Redirect> {
    let limit = Limit::per_minute(5);

    let key = format!("login:{}|{}", form.email, form.request().ip());

    rate_limit::check(&key, limit).await??;

    if let Err(error) = auth.attempt(&form.email, &form.password).remember(form.remember).await {
        rate_limit::hit(&key, limit).await?;
        return Err(error);
    }

    rate_limit::clear(&key).await?;

    Ok(Redirect::intended(dashboard::index, ()))
}

/// Standalone sign-in: password only. The workspace row identifies
/// the single local owner, so no email is submitted or required;
/// the owner's internal address stays hidden from the UI. Only
/// while password protection is on — while it is off, the
/// supervisor ticket is the only way in. Without a stored intended
/// destination, sign-in lands by the workspace landing rule.
#[cfg(feature = "standalone")]
pub async fn local_login(
    auth: Auth<User>,
    session: Session,
    form: ValidRequest<LocalLogin>,
) -> laravel::Result<Redirect> {
    let limit = Limit::per_minute(5);
    let key = format!("local-login|{}", form.request().ip());

    rate_limit::check(&key, limit).await??;

    let Some(workspace) = LocalWorkspace::current().await? else {
        rate_limit::hit(&key, limit).await?;
        return Err(password_credentials_error());
    };
    if !workspace.password_enabled {
        rate_limit::hit(&key, limit).await?;
        return Err(password_credentials_error());
    }

    let owner = User::find_or_fail(workspace.user_id).await?;
    if !hash::check(form.password.as_str(), &owner.password).await {
        rate_limit::hit(&key, limit).await?;
        return Err(password_credentials_error());
    }

    rate_limit::clear(&key).await?;
    auth.login(&owner).await?;
    session.put(SESSION_EPOCH_KEY, workspace.session_epoch);

    // A stored intended destination (deep link captured while logged
    // out) still wins; the workspace landing rule is only the
    // fallback default. `Redirect::intended` takes a handler
    // fallback, so branch on the landing path to pick it.
    let has_active_cv = crate::support::cvs::active().await?.is_some();
    match workspace.onboarding_step.landing(has_active_cv) {
        "/admin/onboarding" => Ok(Redirect::intended(onboarding::show, ())),
        _ => Ok(Redirect::intended(dashboard::index, ())),
    }
}

#[cfg(feature = "standalone")]
fn password_credentials_error() -> laravel::Error {
    let mut errors = InvalidInput::new();
    errors.add("password", "These credentials do not match our records.");
    errors.into()
}

pub async fn logout(auth: Auth<User>, inertia: Inertia) -> laravel::Result<Redirect> {
    // Standalone logout revokes every other tab too, not just this one.
    #[cfg(feature = "standalone")]
    let _ = LocalWorkspace::lock_owner().await;

    auth.logout().await?;

    inertia.clear_history();

    Ok(Redirect::to("/admin/login").with("status", "Signed out."))
}
