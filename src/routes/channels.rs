use laravel::auth::Authenticated;
use laravel::broadcast::Channels;
use laravel::prelude::*;

use crate::models::User;
#[cfg(feature = "standalone")]
use crate::models::{LocalSession, LocalWorkspace, SESSION_EPOCH_KEY};
#[cfg(feature = "standalone")]
use laravel::db;
#[cfg(feature = "standalone")]
use laravel::time::Timestamp;

pub fn routes(channel: &mut Channels, server: bool) {
    #[cfg(feature = "standalone")]
    if server {
        channel.private("server.scan-runs.{audience}", server_scan_runs);
        channel.private("server.apply-runs.{audience}", server_apply_runs);
        channel.private("server.assistant.{audience}", server_assistant);
        return;
    }
    #[cfg(not(feature = "standalone"))]
    let _ = server;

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

/// Server mode subscriptions: the requested audience must equal the
/// audience carried by this request's session, the authenticated admin
/// must be the active workspace owner at the current epoch, and the live
/// database session row must still be unexpired and carry that same
/// audience/epoch. Any read error fails closed.
#[cfg(feature = "standalone")]
async fn server_channel_allows(audience: &str, auth_user: &User, request: &Request) -> bool {
    if !crate::config::services::server_mode() || !auth_user.is_admin() {
        return false;
    }
    let Ok(session) = request.session() else {
        return false;
    };
    let Some(session_audience) = LocalSession::current(request) else {
        return false;
    };
    if session_audience != audience {
        return false;
    }
    let Some(stamp) = session.get::<i64>(SESSION_EPOCH_KEY) else {
        return false;
    };
    let Ok(Some(workspace)) = LocalWorkspace::current().await else {
        return false;
    };
    if workspace.user_id != auth_user.id || workspace.session_epoch != stamp {
        return false;
    }

    #[derive(db::FromRow)]
    struct SessionRow {
        payload: String,
        last_activity: Timestamp,
    }
    let session_id = session.id();
    let user_id = auth_user.id;
    let rows: Vec<SessionRow> =
        match db::query!("SELECT payload, last_activity FROM sessions WHERE id = {session_id} AND user_id = {user_id}")
            .select_as::<SessionRow>()
            .await
        {
            Ok(rows) => rows,
            Err(_) => return false,
        };
    let Some(row) = rows.into_iter().next() else {
        return false;
    };
    let lifetime_ns = i128::try_from(laravel::config().session.lifetime.as_nanos()).unwrap_or(i128::MAX);
    let cutoff = laravel::now().timestamp().as_nanosecond().saturating_sub(lifetime_ns);
    if row.last_activity.as_nanosecond() < cutoff {
        return false;
    }
    let Some(payload) = crate::models::parse_session_payload(&row.payload) else {
        return false;
    };
    payload.epoch == stamp && payload.audience.as_deref() == Some(audience)
}

#[cfg(feature = "standalone")]
async fn server_scan_runs(
    Params(audience): Params<String>,
    Authenticated(auth_user): Authenticated<User>,
    request: Request,
) -> bool {
    server_channel_allows(&audience, &auth_user, &request).await
}

#[cfg(feature = "standalone")]
async fn server_apply_runs(
    Params(audience): Params<String>,
    Authenticated(auth_user): Authenticated<User>,
    request: Request,
) -> bool {
    server_channel_allows(&audience, &auth_user, &request).await
}

#[cfg(feature = "standalone")]
async fn server_assistant(
    Params(audience): Params<String>,
    Authenticated(auth_user): Authenticated<User>,
    request: Request,
) -> bool {
    server_channel_allows(&audience, &auth_user, &request).await
}
