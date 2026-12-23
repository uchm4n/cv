use std::net::IpAddr;
use std::str::FromStr;

use laravel::config::Config;
use laravel::http::{HeaderMap, Method, Next, middleware};
use laravel::prelude::*;

use crate::config::services::StandaloneBoot;

const FORWARDING_ALIASES: [&str; 6] = [
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-protocol",
    "x-forwarded-scheme",
    "forwarded",
];
const PUBLIC_CONTENT_PATHS: [&str; 4] = ["/", "/cv.pdf", "/intro.mp3", "/intro.mp4"];
const PUBLIC_CACHE: &str = "public, max-age=0, must-revalidate";

/// Canonical server origin parsed once from the validated runtime
/// configuration. The loopback listener plus Nginx's overwrite of Host,
/// X-Forwarded-Proto and X-Forwarded-For is the trust boundary; a peer
/// outside loopback never reaches this app through the configured proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIngress {
    pub host: String,
    pub origin: String,
}

impl ServerIngress {
    pub fn from_runtime() -> Option<Self> {
        Self::from_config(&laravel::config())
    }

    pub fn from_config(config: &Config) -> Option<Self> {
        let boot = config.section::<StandaloneBoot>();
        if !boot.server {
            return None;
        }
        let raw = boot.server_origin.as_deref().filter(|value| !value.is_empty())?;
        let parsed = crate::standalone::ServerConfig::parse(raw, None, None).ok()?;
        let host = parsed.origin.host_str()?.to_owned();
        let origin = parsed.origin.origin().ascii_serialization();
        Some(Self { host, origin })
    }

    pub fn admits(&self, request: &Request) -> bool {
        self.admits_headers(request.headers())
    }

    pub fn admits_headers(&self, headers: &HeaderMap) -> bool {
        let mut hosts = headers.get_all("host").iter();
        let Some(host) = hosts.next() else {
            return false;
        };
        if hosts.next().is_some() || host.to_str().ok() != Some(self.host.as_str()) {
            return false;
        }
        if FORWARDING_ALIASES.iter().any(|name| headers.contains_key(*name)) {
            return false;
        }

        let mut protos = headers.get_all("x-forwarded-proto").iter();
        let Some(proto) = protos.next() else {
            return false;
        };
        if protos.next().is_some() || proto.to_str().ok() != Some("https") {
            return false;
        }

        self.client_ip(headers).is_some()
    }

    /// The single validated Nginx client address. Never derived from
    /// Cloudflare or other forwarding aliases.
    pub fn client_ip(&self, headers: &HeaderMap) -> Option<IpAddr> {
        let mut forwarded = headers.get_all("x-forwarded-for").iter();
        let value = forwarded.next()?;
        if forwarded.next().is_some() {
            return None;
        }
        let value = value.to_str().ok()?;
        if value.contains(',') {
            return None;
        }
        let address = IpAddr::from_str(value.trim()).ok()?;
        (!address.is_unspecified()).then_some(address)
    }

    pub fn permits_origin(&self, headers: &HeaderMap) -> bool {
        let mut origins = headers.get_all("origin").iter();
        let Some(origin) = origins.next() else {
            return false;
        };
        origins.next().is_none() && origin.to_str().ok() == Some(self.origin.as_str())
    }
}

fn safe_method(method: &Method) -> bool {
    matches!(method, &Method::GET | &Method::HEAD | &Method::OPTIONS)
}

fn local_endpoint(path: &str) -> bool {
    path == "/local" || path.starts_with("/local/")
}

fn server_admitted() -> bool {
    let config = laravel::config();
    let boot = config.section::<StandaloneBoot>();
    let Some(attempt) = boot.attempt.as_deref().filter(|value| !value.trim().is_empty()) else {
        return false;
    };
    let Some(config_dir) = crate::config::services::local_config_dir() else {
        return false;
    };
    let Some(generation) = crate::config::services::local_generation() else {
        return false;
    };
    crate::standalone::control::admitted(&config_dir, &generation, attempt)
}

/// Reject an invalid or unadmitted server request before StartSession runs,
/// so no provisional session row or cookie can be created by rejected input.
#[middleware]
pub async fn server_admission(mut request: Request, next: Next) -> laravel::Result<Response> {
    if !crate::config::services::server_mode() {
        return Ok(next.run(request).await);
    }
    let Some(ingress) = ServerIngress::from_runtime() else {
        return Ok(rejected(StatusCode::SERVICE_UNAVAILABLE));
    };
    if !server_admitted() {
        return Ok(rejected(StatusCode::SERVICE_UNAVAILABLE));
    }
    if !ingress.admits(&request) {
        return Ok(rejected(StatusCode::BAD_REQUEST));
    }
    if local_endpoint(request.path()) {
        return Ok(rejected(StatusCode::NOT_FOUND));
    }
    if !safe_method(request.method()) && !ingress.permits_origin(request.headers()) {
        return Ok(rejected(StatusCode::FORBIDDEN));
    }
    request.extensions_mut().insert(ingress);
    if *request.method() == Method::OPTIONS {
        let path = request.path().to_owned();
        let response = next.run(request).await;
        return Ok(harden_response(response, &path));
    }
    Ok(next.run(request).await)
}

/// Server web/API response boundary: exact canonical Origin for mutations,
/// private no-store for admin/auth/JSON/downloads/errors, revalidation only
/// for active public content, and frame/referrer/nosniff hardening.
#[middleware]
pub async fn server_response(request: Request, next: Next) -> laravel::Result<Response> {
    if !crate::config::services::server_mode() {
        return Ok(next.run(request).await);
    }
    let ingress = request
        .extension::<ServerIngress>()
        .cloned()
        .or_else(ServerIngress::from_runtime);
    let Some(ingress) = ingress else {
        return Ok(rejected(StatusCode::SERVICE_UNAVAILABLE));
    };
    if !safe_method(request.method()) && !ingress.permits_origin(request.headers()) {
        return Ok(rejected(StatusCode::FORBIDDEN));
    }
    let path = request.path().to_owned();
    let response = next.run(request).await;
    Ok(harden_response(response, &path))
}

fn rejected(status: StatusCode) -> Response {
    harden_error_response(status.into_response())
}

/// Every rendered server error is private, unframeable, and carries no HSTS
/// (TLS policy is owned by Nginx).
pub fn harden_error_response(response: Response) -> Response {
    response
        .with_header("cache-control", "private, no-store")
        .with_header("content-security-policy", "frame-ancestors 'none'")
        .with_header("x-frame-options", "DENY")
        .with_header("x-content-type-options", "nosniff")
        .with_header("referrer-policy", "no-referrer")
}

fn harden_response(mut response: Response, path: &str) -> Response {
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let existing_cache = response
        .headers()
        .get("cache-control")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let has_no_store = existing_cache
        .as_deref()
        .is_some_and(|cache| cache.to_ascii_lowercase().contains("no-store"));
    let is_error = status.is_client_error() || status.is_server_error();
    let is_json = content_type.contains("json");
    let is_admin = path == "/admin" || path.starts_with("/admin/");
    let is_auth = path == "/admin/login"
        || path == "/admin/logout"
        || path.starts_with("/local/")
        || path == "/broadcasting/auth";
    let is_download = response
        .headers()
        .get("content-disposition")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("attachment"));
    let is_private = is_error || is_admin || is_auth || is_json || is_download;
    let is_public_content =
        PUBLIC_CONTENT_PATHS.contains(&path) && (status.is_success() || status == StatusCode::NOT_MODIFIED);
    let session_free = response.headers().get("set-cookie").is_none()
        && response.extensions().get::<laravel::session::Session>().is_none();

    let cache = if is_private {
        if is_download && has_no_store {
            existing_cache
        } else {
            Some("private, no-store".to_owned())
        }
    } else if is_public_content && session_free {
        if path == "/cv.pdf" || content_type.contains("pdf") {
            if has_no_store {
                existing_cache
            } else {
                Some("no-store, max-age=0".to_owned())
            }
        } else if has_no_store {
            existing_cache
        } else {
            Some(PUBLIC_CACHE.to_owned())
        }
    } else if existing_cache.is_none() {
        Some("private, no-store".to_owned())
    } else {
        existing_cache
    };
    if let Some(cache) = cache {
        response = response.with_header("cache-control", cache);
    }

    let frameable = status.is_success()
        && ((path.starts_with("/admin/cv/") && path.ends_with("/preview"))
            || (path.starts_with("/admin/scheduled-scans/picker-sessions/") && path.ends_with("/page")));
    let ancestors = if frameable { "'self'" } else { "'none'" };
    let referrer = if is_error || is_auth {
        "no-referrer"
    } else {
        "strict-origin-when-cross-origin"
    };
    response
        .with_header("content-security-policy", format!("frame-ancestors {ancestors}"))
        .with_header("x-frame-options", if frameable { "SAMEORIGIN" } else { "DENY" })
        .with_header("x-content-type-options", "nosniff")
        .with_header("referrer-policy", referrer)
}
