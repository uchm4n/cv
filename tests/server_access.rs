#![cfg(feature = "standalone")]

use std::path::PathBuf;

use app::models::{Cv, User};
use laravel::db;
use laravel::testing::prelude::*;
use laravel::testing::{TestRequest, TestResponse};

const HOST: &str = "cv.example.com";
const ORIGIN: &str = "https://cv.example.com";
const CLIENT_IP: &str = "203.0.113.7";
const GENERATION: &str = "server-access-generation-0001";
const SESSION_COOKIE: &str = "__Host-cv_testfixture";

fn config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-server-access-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("server access fixture config dir");
    dir
}

fn server_app_with(admitted: bool, attempt: Option<&str>, origin: Option<&str>) -> Application {
    let dir = config_dir();
    std::fs::create_dir_all(dir.join("cache")).expect("server access cache dir");
    if admitted {
        let generation = dir.join("generations").join(GENERATION);
        std::fs::create_dir_all(&generation).expect("generation dir");
        std::fs::write(dir.join("active-generation"), GENERATION).expect("active generation");
        std::fs::write(generation.join("active-attempt"), "1").expect("active attempt");
    }
    let mut builder = app::testing::configure()
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_CACHE_DIR", dir.join("cache").to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("STANDALONE_BOOT_NONCE", "server-access-nonce")
        .with_env("SESSION_DRIVER", "database")
        .with_env("SESSION_COOKIE", SESSION_COOKIE)
        .with_env("SESSION_SECURE_COOKIE", "true")
        .with_env("SESSION_HTTP_ONLY", "true")
        .with_env("SESSION_PATH", "/")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true");
    if let Some(attempt) = attempt {
        builder = builder.with_env("STANDALONE_ATTEMPT", attempt);
    }
    if let Some(origin) = origin {
        builder = builder.with_env("STANDALONE_SERVER_ORIGIN", origin);
    }
    builder.create()
}

fn admitted_app() -> Application {
    server_app_with(true, Some("1"), Some(ORIGIN))
}

fn unadmitted_app() -> Application {
    server_app_with(false, Some("1"), Some(ORIGIN))
}

fn missing_attempt_app() -> Application {
    server_app_with(true, None, Some(ORIGIN))
}

fn missing_origin_app() -> Application {
    server_app_with(true, Some("1"), None)
}

fn empty_origin_app() -> Application {
    server_app_with(true, Some("1"), Some(""))
}

fn ingress(request: TestRequest) -> TestRequest {
    request
        .header("host", HOST)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", CLIENT_IP)
}

fn assert_rejected_without_cookie(response: &TestResponse, status: u16) {
    response
        .assert_status(status)
        .assert_header("cache-control", "private, no-store")
        .assert_header("content-security-policy", "frame-ancestors 'none'")
        .assert_header("x-content-type-options", "nosniff")
        .assert_header_missing("set-cookie");
}

fn assert_private_headers(response: &TestResponse) {
    response
        .assert_header("cache-control", "private, no-store")
        .assert_header("x-content-type-options", "nosniff")
        .assert_header_present("referrer-policy")
        .assert_header_missing("strict-transport-security");
}

async fn workspace(user_id: u64) -> laravel::Result<()> {
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, false, 0, 'welcome', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(())
}

async fn owner() -> laravel::Result<User> {
    let owner = User::factory().admin().create().await?;
    workspace(owner.id).await?;
    Ok(owner)
}

#[laravel::test(app = admitted_app)]
async fn only_nginx_canonical_https_reaches_server(app: Application) -> laravel::Result<()> {
    // Every non-canonical Host / scheme / forwarding shape is rejected before
    // StartSession can create a session row or emit a cookie.
    let invalid_headers: &[(&str, &str)] = &[
        ("host", "cv.example.com:8443"),
        ("host", "cv.example.com:443"),
        ("host", "cv.example.com."),
        ("host", "sub.cv.example.com"),
        ("host", "[::1]"),
        ("host", "[cv.example.com]"),
        ("host", "cv.example.com, cv.example.com"),
        ("host", "CV.EXAMPLE.COM"),
        ("host", ""),
        ("x-forwarded-proto", "http"),
        ("x-forwarded-proto", "https, https"),
        ("x-forwarded-proto", "HTTPS"),
        ("x-forwarded-protocol", "https"),
        ("x-forwarded-for", "203.0.113.7, 198.51.100.7"),
        ("x-forwarded-for", "[2001:db8::7]"),
        ("x-forwarded-for", "[203.0.113.7]"),
        ("x-forwarded-for", "203.0.113.7:443"),
        ("x-forwarded-for", "203.0.113.7 198.51.100.7"),
        ("x-forwarded-for", "unknown"),
        ("x-forwarded-for", ""),
        ("x-forwarded-for", "203.0.113.999"),
        ("x-forwarded-for", "0.0.0.0"),
        ("x-forwarded-host", HOST),
        ("x-forwarded-port", "443"),
        ("x-forwarded-prefix", "/"),
        ("x-forwarded-scheme", "https"),
        ("forwarded", "for=203.0.113.7;proto=https"),
    ];
    for (name, value) in invalid_headers {
        let response = ingress(app.get("/admin/login")).header(name, value).await;
        assert_rejected_without_cookie(&response, 400);
    }

    // Missing canonical fields, a Cloudflare substitute, and an untrusted peer
    // cannot reach the app either.
    for request in [
        ingress(app.get("/admin/login")).header("x-forwarded-proto", ""),
        ingress(app.get("/admin/login")).header("x-forwarded-for", ""),
        app.get("/admin/login")
            .header("host", HOST)
            .header("x-forwarded-proto", "https"),
        app.get("/admin/login")
            .header("host", HOST)
            .header("x-forwarded-for", CLIENT_IP),
        app.get("/admin/login")
            .header("host", HOST)
            .header("x-forwarded-proto", "https")
            .header("cf-connecting-ip", CLIENT_IP),
        ingress(app.get("/admin/login")).with_ip([203, 0, 113, 50]),
        ingress(app.get("/admin/login")).with_ip([127, 0, 0, 2]),
    ] {
        let response = request.await;
        assert_rejected_without_cookie(&response, 400);
    }
    app.assert_database_count("sessions", 0).await;

    // One Nginx pair is accepted; the framework resolves the client IP from
    // X-Forwarded-For, never from CF-Connecting-IP. The Nginx overwrite means
    // callers cannot append or bracket addresses.
    let login = ingress(app.get("/admin/login"))
        .header("cf-connecting-ip", "198.51.100.9")
        .await;
    login
        .assert_ok()
        .assert_header("cache-control", "private, no-store")
        .assert_header_contains("content-security-policy", "frame-ancestors 'none'")
        .assert_header("x-content-type-options", "nosniff")
        .assert_header_missing("strict-transport-security");
    let cookies: Vec<String> = login
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect();
    let session = cookies
        .iter()
        .find(|cookie| cookie.starts_with(&format!("{SESSION_COOKIE}=")))
        .expect("session cookie");
    for attribute in ["Secure", "HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(session.contains(attribute), "missing {attribute} in {session}");
    }
    assert!(
        !session.contains("Domain="),
        "session cookie must be host-only: {session}"
    );
    assert!(
        !session.contains("Max-Age=") && !session.contains("Expires="),
        "session cookie must expire with the browser: {session}"
    );
    assert!(!session.contains("198.51.100.9"), "{session}");

    // An unbracketed IPv6 client address is still one valid IP.
    ingress(app.get("/admin/login"))
        .header("x-forwarded-for", "2001:db8::7")
        .await
        .assert_ok();

    Ok(())
}

#[laravel::test(app = unadmitted_app)]
async fn unadmitted_server_stays_closed_before_session_writes(app: Application) -> laravel::Result<()> {
    let response = ingress(app.get("/admin/login")).await;
    assert_rejected_without_cookie(&response, 503);
    let response = ingress(app.post("/admin/logout")).header("origin", ORIGIN).await;
    assert_rejected_without_cookie(&response, 503);
    let preflight = ingress(app.request(laravel::http::Method::OPTIONS, "/api/version"))
        .header("origin", ORIGIN)
        .header("access-control-request-method", "GET");
    assert_rejected_without_cookie(&preflight.await, 503);
    app.assert_database_count("sessions", 0).await;

    // The headerless loopback supervisor probe stays separate from proxied traffic.
    app.get("/local/boot-proof").await.assert_ok();
    Ok(())
}

#[laravel::test(app = missing_attempt_app)]
async fn missing_attempt_fails_closed_before_session_writes(app: Application) -> laravel::Result<()> {
    let response = ingress(app.get("/admin/login")).await;
    assert_rejected_without_cookie(&response, 503);
    app.assert_database_count("sessions", 0).await;
    Ok(())
}

#[laravel::test(app = missing_origin_app)]
async fn missing_server_origin_fails_closed_before_session_writes(app: Application) -> laravel::Result<()> {
    let response = ingress(app.get("/admin/login")).await;
    assert_rejected_without_cookie(&response, 503);
    app.assert_database_count("sessions", 0).await;
    Ok(())
}

#[laravel::test(app = empty_origin_app)]
async fn empty_server_origin_fails_closed_before_session_writes(app: Application) -> laravel::Result<()> {
    let response = ingress(app.get("/admin/login")).await;
    assert_rejected_without_cookie(&response, 503);
    app.assert_database_count("sessions", 0).await;
    Ok(())
}

#[laravel::test(app = admitted_app)]
async fn proxied_local_endpoints_are_unreachable(app: Application) -> laravel::Result<()> {
    for path in ["/local/boot-proof", "/local/launch"] {
        let response = ingress(app.get(path)).await;
        assert_rejected_without_cookie(&response, 404);
    }
    let response = ingress(app.post("/local/session"))
        .header("origin", ORIGIN)
        .json(json!({ "ticket": "bogus" }))
        .await;
    assert_rejected_without_cookie(&response, 404);
    app.assert_database_count("sessions", 0).await;
    Ok(())
}

#[laravel::test(app = admitted_app)]
async fn cors_preflight_cannot_bypass_server_admission(app: Application) -> laravel::Result<()> {
    for request in [
        ingress(app.request(laravel::http::Method::OPTIONS, "/api/version"))
            .header("origin", "https://evil.example")
            .header("access-control-request-method", "GET")
            .header("host", "evil.example"),
        ingress(app.request(laravel::http::Method::OPTIONS, "/api/version"))
            .header("origin", ORIGIN)
            .header("access-control-request-method", "GET")
            .header("x-forwarded-proto", "http"),
    ] {
        let response = request.await;
        assert_rejected_without_cookie(&response, 400);
        response.assert_header_missing("access-control-allow-origin");
    }
    app.assert_database_count("sessions", 0).await;

    // CORS is removed in server mode (same-origin only); a valid admitted
    // preflight reaches the router and cannot be answered as a bypass.
    let valid = ingress(app.request(laravel::http::Method::OPTIONS, "/api/version"))
        .header("origin", ORIGIN)
        .header("access-control-request-method", "GET")
        .await;
    valid
        .assert_ok()
        .assert_header("allow", "GET, HEAD")
        .assert_header("cache-control", "private, no-store")
        .assert_header("x-content-type-options", "nosniff")
        .assert_header_missing("access-control-allow-origin")
        .assert_header_missing("set-cookie");
    ingress(app.get("/api/version"))
        .await
        .assert_ok()
        .assert_header("cache-control", "private, no-store");
    Ok(())
}

#[laravel::test(app = admitted_app)]
async fn origin_mutations_and_safe_methods(app: Application) -> laravel::Result<()> {
    // Mutations require the exact canonical Origin; missing or crossed origins
    // are rejected before a session is created.
    for origin in [
        None,
        Some("https://evil.example"),
        Some("http://cv.example.com"),
        Some("https://cv.example.com:443"),
        Some("https://cv.example.com/"),
        Some("https://cv.example.com, https://cv.example.com"),
        Some("null"),
    ] {
        let mut request = ingress(app.post("/admin/logout"));
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let response = request.await;
        assert_rejected_without_cookie(&response, 403);
    }
    app.assert_database_count("sessions", 0).await;

    // Safe reads work without an Origin, even when one is supplied cross-origin.
    ingress(app.get("/admin/login")).await.assert_ok();
    ingress(app.get("/admin/login"))
        .header("origin", "https://evil.example")
        .await
        .assert_ok();
    ingress(app.get("/admin/login"))
        .header("origin", ORIGIN)
        .await
        .assert_ok();

    // Canonical Origin reaches the route (a guest logout redirects to login).
    let accepted = ingress(app.post("/admin/logout")).header("origin", ORIGIN).await;
    accepted
        .assert_redirect_to("/admin/login")
        .assert_header("cache-control", "private, no-store");

    // Broadcast authorization lives in the same web group and gets the same
    // exact-Origin requirement.
    ingress(app.post("/broadcasting/auth"))
        .json(json!({ "socket_id": "1234.5678", "channel_name": "private-scan-runs.1" }))
        .await
        .assert_status(403);
    ingress(app.post("/broadcasting/auth"))
        .header("origin", "https://evil.example")
        .json(json!({ "socket_id": "1234.5678", "channel_name": "private-scan-runs.1" }))
        .await
        .assert_status(403);

    Ok(())
}

#[laravel::test(app = admitted_app)]
async fn private_responses_uncacheable_and_unframeable(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;

    fn assert_cacheable_without_session(response: &TestResponse) {
        if response
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("public"))
        {
            assert!(
                response.headers().get("set-cookie").is_none(),
                "public-cache response must not emit Set-Cookie"
            );
        }
    }

    let login = ingress(app.get("/admin/login")).await;
    login
        .assert_ok()
        .assert_header_contains("content-security-policy", "frame-ancestors 'none'");
    assert_private_headers(&login);

    let admin = ingress(app.get("/admin")).acting_as(&owner).await;
    admin
        .assert_ok()
        .assert_header_contains("content-security-policy", "frame-ancestors 'none'");
    assert_private_headers(&admin);

    let cv = Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).first_or_fail().await?;
    let preview = ingress(app.get(format!("/admin/cv/{}/preview", cv.id)))
        .acting_as(&owner)
        .await;
    preview
        .assert_ok()
        .assert_header_contains("content-security-policy", "frame-ancestors 'self'");
    assert_private_headers(&preview);

    let api = ingress(app.get("/api/version")).await;
    api.assert_ok()
        .assert_header("content-type", "application/json")
        .assert_header("cache-control", "private, no-store")
        .assert_header("x-content-type-options", "nosniff")
        .assert_header_missing("strict-transport-security");

    let export = ingress(app.get(format!("/admin/cv/{}/export", cv.id)))
        .acting_as(&owner)
        .await;
    export
        .assert_ok()
        .assert_header("cache-control", "private, no-store")
        .assert_header_contains("content-disposition", "cv-profile.json");
    assert_private_headers(&export);

    let pdf = ingress(app.get("/cv.pdf")).acting_as(&owner).await;
    pdf.assert_ok()
        .assert_header_contains("cache-control", "no-store")
        .assert_header_contains("content-security-policy", "frame-ancestors 'none'")
        .assert_header("x-content-type-options", "nosniff");

    let sessioned_cv = ingress(app.get("/")).acting_as(&owner).await;
    sessioned_cv
        .assert_ok()
        .assert_header("cache-control", "private, no-store")
        .assert_header_contains("content-security-policy", "frame-ancestors 'none'")
        .assert_header("x-content-type-options", "nosniff")
        .assert_header_missing("strict-transport-security");
    assert!(
        sessioned_cv.headers().get("set-cookie").is_some(),
        "current / is still session-bearing; it must stay private until Task 2"
    );
    assert_cacheable_without_session(&sessioned_cv);

    let picker_id = format!("test{}", laravel::str::random(20));
    let picker_dir = app::config::services::picker_dir();
    std::fs::create_dir_all(&picker_dir)?;
    std::fs::write(
        picker_dir.join(format!("{picker_id}.json")),
        json!({
            "kind": "html",
            "final_url": "https://example.com/listings",
            "created_at": laravel::now().timestamp().as_second(),
            "used_browser": false,
        })
        .to_string(),
    )?;
    std::fs::write(
        picker_dir.join(format!("{picker_id}.body")),
        "<html><body><article><h2><a href=\"/jobs/1\">One</a></h2></article></body></html>",
    )?;
    let picker = ingress(app.get(format!("/admin/scheduled-scans/picker-sessions/{picker_id}/page")))
        .acting_as(&owner)
        .await;
    let _ = std::fs::remove_file(picker_dir.join(format!("{picker_id}.json")));
    let _ = std::fs::remove_file(picker_dir.join(format!("{picker_id}.body")));
    picker
        .assert_ok()
        .assert_header("cache-control", "private, no-store")
        .assert_header_contains("content-security-policy", "frame-ancestors 'self'");

    let error = ingress(app.get("/admin/cv/999999/export")).acting_as(&owner).await;
    error
        .assert_not_found()
        .assert_header_contains("content-security-policy", "frame-ancestors 'none'");
    assert_private_headers(&error);
    let text = error.text().to_ascii_lowercase();
    assert!(!text.contains("modelnotfound"), "error leaked internals: {text}");
    assert!(!text.contains("src/models"), "error leaked source: {text}");
    assert!(!text.contains("debug"), "error leaked debug view: {text}");

    for response in [
        &login,
        &admin,
        &preview,
        &api,
        &export,
        &pdf,
        &sessioned_cv,
        &picker,
        &error,
    ] {
        assert_cacheable_without_session(response);
    }
    Ok(())
}

#[laravel::test(app = admitted_app)]
async fn ingress_rejects_duplicate_host_and_forwarding_headers(_app: Application) {
    use laravel::http::HeaderMap;

    let ingress = app::http::middleware::ServerIngress::from_runtime().expect("server ingress");
    assert_eq!(ingress.host, HOST);
    assert_eq!(ingress.origin, ORIGIN);

    let headers = |build: fn(&mut HeaderMap)| {
        let mut headers = HeaderMap::new();
        headers.insert("host", HOST.parse().unwrap());
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        headers.insert("x-forwarded-for", CLIENT_IP.parse().unwrap());
        build(&mut headers);
        headers
    };

    assert!(ingress.admits_headers(&headers(|_| {})));
    assert!(!ingress.admits_headers(&headers(|headers| {
        headers.append("host", HOST.parse().unwrap());
    })));
    assert!(!ingress.admits_headers(&headers(|headers| {
        headers.append("x-forwarded-proto", "https".parse().unwrap());
    })));
    assert!(!ingress.admits_headers(&headers(|headers| {
        headers.append("x-forwarded-for", CLIENT_IP.parse().unwrap());
    })));
    let mut origins = HeaderMap::new();
    origins.append("origin", ORIGIN.parse().unwrap());
    origins.append("origin", ORIGIN.parse().unwrap());
    assert!(!ingress.permits_origin(&origins));
}

#[laravel::test(app = admitted_app)]
async fn raw_duplicate_headers_are_rejected_over_tcp(app: Application) -> laravel::Result<()> {
    use std::net::SocketAddr;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    app.boot().await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let router = app.clone().into_router();
    let server = tokio::spawn(async move {
        let _ = laravel::axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
    });

    let request = async |bytes: &str| -> laravel::Result<String> {
        let exchange = async {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream.write_all(bytes.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.unwrap();
            String::from_utf8_lossy(&response).into_owned()
        };
        Ok(tokio::time::timeout(Duration::from_secs(5), exchange)
            .await
            .expect("raw HTTP exchange timed out"))
    };

    let duplicate_host = "GET /admin/login HTTP/1.1\r\nHost: cv.example.com\r\nHost: cv.example.com\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 203.0.113.7\r\nConnection: close\r\n\r\n";
    let response = request(duplicate_host).await?;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");

    let duplicate_proto = "GET /admin/login HTTP/1.1\r\nHost: cv.example.com\r\nX-Forwarded-Proto: https\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 203.0.113.7\r\nConnection: close\r\n\r\n";
    let response = request(duplicate_proto).await?;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    let lower = response.to_ascii_lowercase();
    assert!(lower.contains("cache-control: private, no-store"), "{response}");
    assert!(!lower.contains("set-cookie"), "{response}");

    let duplicate_forwarded = "GET /admin/login HTTP/1.1\r\nHost: cv.example.com\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 203.0.113.7\r\nX-Forwarded-For: 203.0.113.7\r\nConnection: close\r\n\r\n";
    let response = request(duplicate_forwarded).await?;
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    let lower = response.to_ascii_lowercase();
    assert!(lower.contains("cache-control: private, no-store"), "{response}");
    assert!(!lower.contains("set-cookie"), "{response}");

    let duplicate_origin = "POST /admin/logout HTTP/1.1\r\nHost: cv.example.com\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 203.0.113.7\r\nOrigin: https://cv.example.com\r\nOrigin: https://cv.example.com\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let response = request(duplicate_origin).await?;
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    let lower = response.to_ascii_lowercase();
    assert!(lower.contains("cache-control: private, no-store"), "{response}");
    assert!(!lower.contains("set-cookie"), "{response}");

    server.abort();
    let _ = server.await;
    app.assert_database_count("sessions", 0).await;
    Ok(())
}
