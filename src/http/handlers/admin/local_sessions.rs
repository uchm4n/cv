use laravel::auth::Auth;
use laravel::prelude::*;
use laravel::rate_limit::{self, Limit};
use laravel::validation::ValidRequest;
use laravel::view::{View, view};
use serde::Serialize;

use crate::http::handlers::admin::requests::local_sessions::Redeem;
use crate::models::{LocalWorkspace, OnboardingStep, SESSION_EPOCH_KEY, User};
use crate::standalone::handoff;

#[derive(Serialize)]
pub struct LaunchTarget {
    pub to: &'static str,
}

/// A fresh owner's Dashboard destination follows the workspace
/// landing rule (`OnboardingStep::landing`); every other destination
/// (including explicit Settings) keeps its fixed path.
fn launch_to(destination: handoff::Destination, step: OnboardingStep, has_active_cv: bool) -> &'static str {
    match destination {
        handoff::Destination::Dashboard => step.landing(has_active_cv),
        _ => destination.path(),
    }
}

/// Minimal launcher page. The ticket arrives in the URL fragment and
/// never reaches this server; `launch.ts` reads and erases it, then
/// exchanges it through `store`.
pub async fn show() -> View {
    view("launch", ())
}

/// Exchange a one-use supervisor ticket for an owner session. The raw
/// ticket is consumed atomically before any other check, five failed
/// attempts per minute per owner/IP are throttled, and a
/// password-protected workspace refuses the exchange for fresh
/// sessions — a still-valid browser session may reuse its ticket
/// (a protected second launch) until locked.
pub async fn store(
    auth: Auth<User>,
    session: Session,
    input: ValidRequest<Redeem>,
) -> laravel::Result<Json<LaunchTarget>> {
    let (Some(config), Some(generation)) = (
        crate::config::services::local_config_dir(),
        crate::config::services::local_generation(),
    ) else {
        laravel::abort!(403);
    };
    let Some(workspace) = LocalWorkspace::current().await? else {
        laravel::abort!(403);
    };
    let owner_id = workspace.user_id;

    let limit = Limit::per_minute(5);
    let key = format!("local-session:{owner_id}|{}", input.request().ip());
    rate_limit::check(&key, limit).await??;

    let destination = match handoff::consume_at(&config, &input.ticket, &generation) {
        Ok(destination) => destination,
        Err(_) => {
            rate_limit::hit(&key, limit).await?;
            laravel::abort!(403);
        }
    };
    let has_active_cv = crate::support::cvs::active().await?.is_some();
    if workspace.password_enabled {
        let reusable = matches!(auth.user().await?, Some(user) if user.id == owner_id)
            && LocalWorkspace::epoch_allows(session.get::<i64>(SESSION_EPOCH_KEY)).await;
        if !reusable {
            rate_limit::hit(&key, limit).await?;
            laravel::abort!(403);
        }
        rate_limit::clear(&key).await?;
        session.put(SESSION_EPOCH_KEY, workspace.session_epoch);
        return Ok(Json(LaunchTarget {
            to: launch_to(destination, workspace.onboarding_step, has_active_cv),
        }));
    }

    rate_limit::clear(&key).await?;

    let owner = User::find_or_fail(owner_id).await?;
    auth.login(&owner).await?;
    session.put(SESSION_EPOCH_KEY, workspace.session_epoch);

    Ok(Json(LaunchTarget {
        to: launch_to(destination, workspace.onboarding_step, has_active_cv),
    }))
}
