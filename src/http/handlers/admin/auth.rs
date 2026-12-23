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
    if crate::config::services::server_mode() {
        return server_local_login(auth, session, form).await;
    }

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
    login_destination(&session, &workspace).await
}

/// Server-mode sign-in: password only, with per-client and shared endpoint
/// quotas consumed before any password work. The client key comes from the
/// validated Nginx ingress address, never a client-supplied header.
#[cfg(feature = "standalone")]
async fn server_local_login(
    auth: Auth<User>,
    session: Session,
    form: ValidRequest<LocalLogin>,
) -> laravel::Result<Redirect> {
    use crate::http::middleware::ServerIngress;
    use crate::http::middleware::server_password::{stamp_owner_session, valid_password};

    let request = form.request();
    let Some(ip) = request
        .extension::<ServerIngress>()
        .and_then(|ingress| ingress.client_ip(request.headers()))
    else {
        laravel::abort!(400);
    };
    let ip_key = format!("local-login:ip:{ip}");
    let global_key = "local-login:global";
    rate_limit::attempt(&ip_key, Limit::per_minute(5)).await??;
    rate_limit::attempt(global_key, Limit::per_minute(30)).await??;

    let Some(workspace) = LocalWorkspace::current().await? else {
        return Err(password_credentials_error());
    };
    if !workspace.password_enabled {
        return Err(password_credentials_error());
    }
    let Some(owner) = User::find(workspace.user_id).await? else {
        return Err(password_credentials_error());
    };
    if !owner.is_admin() || !valid_password(form.password.as_str()) {
        return Err(password_credentials_error());
    }
    if !hash::check(form.password.as_str(), &owner.password).await {
        return Err(password_credentials_error());
    }

    auth.login(&owner).await?;
    stamp_owner_session(&session, workspace.session_epoch);
    rate_limit::clear(&ip_key).await?;
    rate_limit::clear(global_key).await?;
    login_destination(&session, &workspace).await
}

#[cfg(feature = "standalone")]
async fn login_destination(session: &Session, workspace: &LocalWorkspace) -> laravel::Result<Redirect> {
    // A stored same-origin admin destination (deep link captured while
    // logged out) still wins; anything else falls back to the workspace
    // landing rule.
    let has_active_cv = crate::support::cvs::active().await?.is_some();
    let fallback = workspace.onboarding_step.landing(has_active_cv);
    let destination = session
        .pull::<String>("url.intended")
        .filter(|url| same_origin_admin(url))
        .unwrap_or_else(|| fallback.to_owned());
    Ok(Redirect::to(destination))
}

#[cfg(feature = "standalone")]
fn same_origin_admin(url: &str) -> bool {
    let config = laravel::config();
    let origin = config.app.url.trim_end_matches('/');
    let path = url
        .strip_prefix(origin)
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(url);
    path == "/admin" || path.starts_with("/admin/") || path.starts_with("/admin?")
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
    if let Err(error) = LocalWorkspace::lock_owner().await {
        tracing::warn!(%error, "local logout revocation failed");
        return Err(error);
    }

    auth.logout().await?;

    inertia.clear_history();

    Ok(Redirect::to("/admin/login").with("status", "Signed out."))
}
