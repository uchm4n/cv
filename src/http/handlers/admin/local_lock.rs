use laravel::auth::Auth;
use laravel::inertia::Inertia;
use laravel::prelude::*;

use crate::models::{LocalWorkspace, User};

/// Lock the workspace: revoke every session and ticket, broadcast the
/// lock instruction, ask the supervisor to restart Reverb (dropping
/// live sockets), then sign this tab out.
pub async fn store(auth: Auth<User>, inertia: Inertia) -> laravel::Result<Redirect> {
    let Some(user) = auth.user().await? else {
        laravel::abort!(403);
    };
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }

    LocalWorkspace::lock_owner().await?;

    // Best effort: no live supervisor (tests, trayless fallbacks) simply
    // keeps the current Reverb; epoch revocation still refuses re-auth.
    if let Some(config) = crate::config::services::local_config_dir() {
        let _ = crate::standalone::Control::new(config).send(crate::standalone::Action::Lock);
    }

    auth.logout().await?;
    inertia.clear_history();

    Ok(Redirect::to("/admin/login").with("status", "Locked."))
}
