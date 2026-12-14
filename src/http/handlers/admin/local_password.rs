use laravel::auth::Auth;
use laravel::hash::{self, Password};
use laravel::prelude::*;
use laravel::validation::InvalidInput;

use crate::http::handlers::admin::requests::local_password::{DisablePassword, SetPassword};
use crate::models::{LocalWorkspace, SESSION_EPOCH_KEY, User};

const MIN_PASSWORD_BYTES: usize = 6;

/// Enable protection or change the password. The new password must be
/// 6–72 UTF-8 bytes (bcrypt's input ceiling); when protection is
/// already on, the current password must be supplied and correct.
/// All other sessions are revoked by the epoch rotation.
pub async fn update(auth: Auth<User>, session: Session, Valid(input): Valid<SetPassword>) -> laravel::Result<Redirect> {
    let Some(user) = auth.user().await? else {
        laravel::abort!(403);
    };
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }

    if workspace.password_enabled
        && !matches!(&input.current_password, Some(current) if hash::check(current.as_str(), &user.password).await)
    {
        let mut errors = InvalidInput::new();
        errors.add("current_password", "The password is incorrect.");
        return Err(errors.into());
    }

    let new_password = input.password.as_str();
    if !(MIN_PASSWORD_BYTES..=72).contains(&new_password.len()) {
        let mut errors = InvalidInput::new();
        errors.add("password", "The password must be between 6 and 72 bytes.");
        return Err(errors.into());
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

    if workspace.password_enabled {
        if !matches!(&input.current_password, Some(current) if hash::check(current.as_str(), &user.password).await) {
            let mut errors = InvalidInput::new();
            errors.add("current_password", "The password is incorrect.");
            return Err(errors.into());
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
