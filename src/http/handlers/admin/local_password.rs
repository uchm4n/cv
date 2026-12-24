use laravel::auth::Auth;
use laravel::db;
use laravel::hash::{self, Password};
use laravel::model::update;
use laravel::prelude::*;
use laravel::validation::{InvalidInput, ValidRequest};

use crate::http::handlers::admin::requests::local_password::{DisablePassword, SetPassword};
use crate::http::handlers::admin::service_actions::maintenance_http_error;
use crate::models::{LocalWorkspace, SESSION_EPOCH_KEY, User};
use crate::standalone::server::MaintenanceLock;

const MIN_PASSWORD_BYTES: usize = 6;

fn current_password_error() -> laravel::Error {
    let mut errors = InvalidInput::new();
    errors.add("current_password", "The password is incorrect.");
    errors.into()
}

fn password_policy_error() -> laravel::Error {
    let mut errors = InvalidInput::new();
    let message = if crate::config::services::server_mode() {
        "The password must be at least 15 characters and no more than 72 bytes."
    } else {
        "The password must be between 6 and 72 bytes."
    };
    errors.add("password", message);
    errors.into()
}

/// Enable protection or change the password. In server mode the current
/// password is always reconfirmed through the shared per-owner limiter,
/// the new password follows the 15-character/72-byte policy, and the hash,
/// protection flag, epoch, remember state and other sessions change in one
/// transaction. Desktop keeps its 6–72 byte behavior.
pub async fn update(auth: Auth<User>, session: Session, input: ValidRequest<SetPassword>) -> laravel::Result<Redirect> {
    let Some(user) = auth.user().await? else {
        laravel::abort!(403);
    };
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }

    if crate::config::services::server_mode() {
        let Some(config) = crate::config::services::local_config_dir() else {
            laravel::abort!(404);
        };
        let _maintenance = MaintenanceLock::try_acquire(&config).map_err(maintenance_http_error)?;
        let Some(current) = input.current_password.as_ref() else {
            return Err(current_password_error());
        };
        crate::http::middleware::server_password::confirm_owner_password(&user, current).await?;
        if !crate::http::middleware::server_password::valid_password(input.password.as_str()) {
            return Err(password_policy_error());
        }

        let new_hash = hash::make(input.password.as_str()).await?;
        let user_id = user.id;
        let session_id = session.id();
        // Capture other logins' audiences before rotation revokes them; the
        // requesting session rotates to a fresh audience and reloads its page.
        let current_audience = crate::models::LocalSession::current(input.request());
        let mut old_audiences = crate::services::realtime::capture_audiences(user_id).await;
        if let Some(current_audience) = current_audience {
            old_audiences.retain(|audience| audience != &current_audience);
        }
        let epoch = db::transaction(async move |_| {
            let mut owner = User::find_or_fail(user_id).await?;
            update!(owner {
                password: new_hash,
                remember_token: None,
            })
            .await?;
            workspace.rotate_epoch(Some(true), Some(&session_id)).await
        })
        .await?;

        // Keep this session authenticated under the new password hash and
        // epoch; auth.login regenerates its ID and refreshes the fingerprint.
        let owner = User::find_or_fail(user_id).await?;
        auth.login(&owner).await?;
        crate::http::middleware::server_password::stamp_owner_session(&session, epoch);
        LocalWorkspace::purge_tickets();
        crate::services::realtime::publish_local_lock(user_id, &old_audiences).await;
        return Ok(Redirect::back().with("status", "Password protection updated."));
    }

    if workspace.password_enabled
        && !matches!(&input.current_password, Some(current) if hash::check(current.as_str(), &user.password).await)
    {
        return Err(current_password_error());
    }

    let new_password = input.password.as_str();
    if !(MIN_PASSWORD_BYTES..=72).contains(&new_password.len()) {
        return Err(password_policy_error());
    }

    auth.update_password(&input.password).await?;
    let epoch = workspace.rotate_epoch(Some(true), Some(&session.id())).await?;
    LocalWorkspace::purge_tickets();
    session.put(SESSION_EPOCH_KEY, epoch);

    Ok(Redirect::back().with("status", "Password protection updated."))
}

/// Disable protection. Requires the current password while protection
/// is on; the owner credential is replaced with a fresh unguessable
/// random one so ordinary login stays disabled until re-enabled.
pub async fn destroy(
    auth: Auth<User>,
    session: Session,
    Valid(input): Valid<DisablePassword>,
) -> laravel::Result<Redirect> {
    let Some(user) = auth.user().await? else {
        laravel::abort!(403);
    };
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }
    if crate::config::services::server_mode() {
        laravel::abort!(403);
    }

    if workspace.password_enabled {
        if !matches!(&input.current_password, Some(current) if hash::check(current.as_str(), &user.password).await) {
            return Err(current_password_error());
        }

        let mut random = [0u8; 32];
        getrandom::fill(&mut random)
            .map_err(|_| laravel::Error::new(500, std::io::Error::other("random generation failed")))?;
        let credential: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        auth.update_password(&Password::from(credential)).await?;

        let epoch = workspace.rotate_epoch(Some(false), Some(&session.id())).await?;
        LocalWorkspace::purge_tickets();
        session.put(SESSION_EPOCH_KEY, epoch);
    } else {
        session.put(SESSION_EPOCH_KEY, workspace.session_epoch);
    }

    Ok(Redirect::back().with("status", "Password protection turned off."))
}
