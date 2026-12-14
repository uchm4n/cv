use laravel::auth::Authenticated;
use laravel::broadcast::Channels;
use laravel::prelude::*;

use crate::models::User;
#[cfg(feature = "standalone")]
use crate::models::{LocalWorkspace, SESSION_EPOCH_KEY};

pub fn routes(channel: &mut Channels) {
    channel.private("scan-runs.{user}", scan_runs);
    channel.private("assistant.{user}", assistant);
    channel.private("apply-runs.{user}", apply_runs);
}

/// Standalone: a session minted before a lock/password epoch rotation
/// may not (re)subscribe, even though its cookie still parses. Hosted
/// keeps the plain identity check.
#[cfg(feature = "standalone")]
async fn epoch_allows(request: &Request) -> bool {
    let stamp = request
        .session()
        .ok()
        .and_then(|session| session.get::<i64>(SESSION_EPOCH_KEY));
    LocalWorkspace::epoch_allows(stamp).await
}

#[cfg(feature = "standalone")]
async fn scan_runs(Params(user): Params<u64>, Authenticated(auth_user): Authenticated<User>, request: Request) -> bool {
    auth_user.id == user && epoch_allows(&request).await
}

#[cfg(not(feature = "standalone"))]
async fn scan_runs(Params(user): Params<u64>, Authenticated(auth_user): Authenticated<User>) -> bool {
    auth_user.id == user
}

#[cfg(feature = "standalone")]
async fn apply_runs(
    Params(user): Params<u64>,
    Authenticated(auth_user): Authenticated<User>,
    request: Request,
) -> bool {
    auth_user.id == user && epoch_allows(&request).await
}

#[cfg(not(feature = "standalone"))]
async fn apply_runs(Params(user): Params<u64>, Authenticated(auth_user): Authenticated<User>) -> bool {
    auth_user.id == user
}

#[cfg(feature = "standalone")]
async fn assistant(Params(user): Params<u64>, Authenticated(auth_user): Authenticated<User>, request: Request) -> bool {
    auth_user.id == user && epoch_allows(&request).await
}

#[cfg(not(feature = "standalone"))]
async fn assistant(Params(user): Params<u64>, Authenticated(auth_user): Authenticated<User>) -> bool {
    auth_user.id == user
}
