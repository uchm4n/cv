use laravel::auth::Auth;
use laravel::db;
use laravel::http::{Method, Next, StatusCode, middleware};
use laravel::prelude::*;

use crate::models::{SESSION_EPOCH_KEY, User};

/// Paths a guest (or a not-yet-owner session) must reach before the
/// account guard can apply: the login page and the ticket exchange.
const GUARD_EXEMPT: [&str; 4] = ["/admin/login", "/local/launch", "/local/session", "/local/boot-proof"];

fn server_public_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/cv.pdf" | "/intro.mp3" | "/intro.mp4" | "/favicon.svg" | "/favicon.ico"
    ) || path.starts_with("/build/assets/")
        || path.starts_with("/fonts/")
}
const FORWARDED_HEADERS: [&str; 6] = [
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-for",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "forwarded",
];

fn configured() -> Option<(String, String)> {
    let url = url::Url::parse(&laravel::config().app.url).ok()?;
    let authority = url.authority();
    if authority.is_empty() || !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some((authority.to_owned(), format!("{}://{authority}", url.scheme())))
}

fn loopback_boot_proof(request: &Request) -> bool {
    if request.method() != Method::GET || request.path() != "/local/boot-proof" {
        return false;
    }
    let Some((authority, _)) = configured() else {
        return false;
    };
    if request.headers().get_all("host").iter().count() != 1 || request.header("host") != Some(authority.as_str()) {
        return false;
    }
    if FORWARDED_HEADERS
        .iter()
        .any(|name| request.headers().contains_key(*name))
    {
        return false;
    }
    request.ip().is_loopback()
}

fn closed(status: StatusCode) -> Response {
    status.into_response().with_header("cache-control", "no-store")
}

// Run before sessions, including on GETs: even a rejected session-bearing
// request could otherwise write to a provisional database.
#[middleware]
pub async fn local_admission(request: Request, next: Next) -> laravel::Result<Response> {
    let server = crate::config::services::server_mode();
    if !server && crate::standalone::control::web_admitted() {
        return Ok(next.run(request).await);
    }
    if loopback_boot_proof(&request) {
        if server && crate::standalone::control::web_admitted() {
            return Ok(closed(StatusCode::NOT_FOUND));
        }
        if crate::config::services::boot_nonce().is_none() {
            return Ok(closed(StatusCode::NOT_FOUND));
        }
        return Ok(crate::routes::web::boot_proof()
            .await?
            .into_response()
            .with_header("cache-control", "no-store"));
    }
    if server {
        return Ok(next.run(request).await);
    }
    Ok(closed(StatusCode::SERVICE_UNAVAILABLE))
}

/// Standalone browser boundary: the request must arrive at the exact
/// configured authority (the supervisor's loopback `APP_URL`), mutations
/// must carry that exact `Origin`, and forwarded headers — meaningless
/// without a trusted proxy — are rejected outright. Private HTML is
/// never storable and never frameable outside its own origin, except
/// the authenticated same-origin previews that embed it.
#[middleware]
pub async fn local_origin(request: Request, next: Next) -> laravel::Result<Response> {
    let Some((authority, origin)) = configured() else {
        laravel::abort!(400);
    };

    for name in FORWARDED_HEADERS {
        if request.header(name).is_some() {
            laravel::abort!(400);
        }
    }
    if request.headers().get_all("host").iter().count() != 1 || request.header("host") != Some(authority.as_str()) {
        laravel::abort!(400);
    }
    if !matches!(request.method(), &Method::GET | &Method::HEAD | &Method::OPTIONS)
        && request.header("origin") != Some(origin.as_str())
    {
        laravel::abort!(403);
    }

    let path = request.path().to_owned();
    let mut response = next.run(request).await;

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let is_html = content_type.contains("text/html");
    let is_local = path == "/local/launch" || path == "/local/session";
    if (is_html || is_local) && response.headers().get("cache-control").is_none() {
        response = response.with_header("cache-control", "no-store");
    }
    if is_local {
        response = response.with_header("referrer-policy", "no-referrer");
    }
    if is_html {
        let frameable = (path.starts_with("/admin/cv/") && path.ends_with("/preview"))
            || (path.starts_with("/admin/scheduled-scans/picker-sessions/") && path.ends_with("/page"));
        let ancestors = if frameable { "'self'" } else { "'none'" };
        response = response.with_header("content-security-policy", format!("frame-ancestors {ancestors}"));
    }

    Ok(response)
}

/// Standalone account guard: an authenticated session may only act as
/// the single local workspace owner, and only under the session epoch
/// it was authenticated at — lock and password transitions bump the
/// epoch, so stale tabs are invalidated here on their next request.
/// Guests pass through so the `Authenticate` middleware can redirect
/// them to login.
#[middleware]
pub async fn local_owner(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    if GUARD_EXEMPT.contains(&request.path())
        || (crate::config::services::server_mode() && server_public_path(request.path()))
    {
        return Ok(next.run(request).await);
    }
    if let Some(user) = auth.user().await? {
        let owner_id: Option<u64> = db::query!("SELECT user_id FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?;
        let epoch: i64 = db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?
            .unwrap_or_default();
        if owner_id != Some(user.id) {
            laravel::abort!(403);
        }

        let stale = {
            let session = request.session().ok();
            match session.and_then(|session| session.get::<i64>(SESSION_EPOCH_KEY)) {
                Some(stamp) => stamp != epoch,
                // Sessions minted outside the login/handoff paths (test
                // doubles, pre-stamp sessions) adopt the current epoch.
                None => {
                    if let Ok(session) = request.session() {
                        session.put(SESSION_EPOCH_KEY, epoch);
                    }
                    false
                }
            }
        };
        if stale {
            if let Ok(session) = request.session() {
                let _ = session.invalidate();
            }
            if request.path().starts_with("/broadcasting/") {
                laravel::abort!(403);
            }
            if request.expects_json() {
                laravel::abort!(401);
            }
            return Ok(Redirect::to("/admin/login").into_response());
        }
    }
    Ok(next.run(request).await)
}
