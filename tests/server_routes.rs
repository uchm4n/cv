#![cfg(feature = "standalone")]

use std::path::PathBuf;

use app::models::{Cv, User};
use laravel::db;
use laravel::http::Method;
use laravel::model::update;
use laravel::testing::prelude::*;
use laravel::testing::{TestRequest, TestResponse};
use sha2::{Digest as _, Sha256};

const HOST: &str = "cv.example.com";
const ORIGIN: &str = "https://cv.example.com";
const CLIENT_IP: &str = "203.0.113.7";
const GENERATION: &str = "server-routes-generation-0001";
const SESSION_COOKIE: &str = "__Host-cv_testfixture";
const BOOT_NONCE: &str = "server-routes-nonce";
const SERVER_PASSWORD: &str = "correct horse battery staple";

fn config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-server-routes-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("server routes fixture config dir");
    dir
}

fn server_app_with(admitted: bool, seeded: bool) -> Application {
    let dir = config_dir();
    let cache = dir.join("cache");
    let media = dir.join("intro_media");
    std::fs::create_dir_all(&cache).expect("server routes cache dir");
    std::fs::create_dir_all(&media).expect("server routes media dir");
    let generation = dir.join("generations").join(GENERATION);
    std::fs::create_dir_all(&generation).expect("generation dir");
    std::fs::write(dir.join("active-generation"), GENERATION).expect("active generation");
    if admitted {
        std::fs::write(generation.join("active-attempt"), "1").expect("active attempt");
    }
    let builder = if seeded {
        app::testing::configure()
    } else {
        app::testing::unseeded()
    };
    builder
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_CACHE_DIR", cache.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("STANDALONE_BOOT_NONCE", BOOT_NONCE)
        .with_env("CV_MEDIA_PATH", media.to_string_lossy().into_owned())
        .with_env("SESSION_DRIVER", "database")
        .with_env("SESSION_COOKIE", SESSION_COOKIE)
        .with_env("SESSION_SECURE_COOKIE", "true")
        .with_env("SESSION_HTTP_ONLY", "true")
        .with_env("SESSION_PATH", "/")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .create()
}

fn admitted_app() -> Application {
    server_app_with(true, true)
}

fn unadmitted_app() -> Application {
    server_app_with(false, false)
}

fn ingress(request: TestRequest) -> TestRequest {
    request
        .header("host", HOST)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", CLIENT_IP)
}

fn media_dir() -> PathBuf {
    PathBuf::from(
        laravel::config()
            .section::<app::config::services::Cv>()
            .media_path
            .clone(),
    )
}

fn write_media(name: &str, bytes: &[u8]) {
    std::fs::write(media_dir().join(name), bytes).expect("write media fixture");
}

fn remove_media(name: &str) {
    let _ = std::fs::remove_file(media_dir().join(name));
}

async fn workspace(user_id: u64, password_enabled: bool) -> laravel::Result<()> {
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, {password_enabled}, 0, 'complete', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(())
}

async fn owner(password_enabled: bool) -> laravel::Result<User> {
    let mut owner = User::factory().admin().create().await?;
    let password_hash = laravel::hash::make(SERVER_PASSWORD).await?;
    update!(owner {
        password: password_hash
    })
    .await?;
    workspace(owner.id, password_enabled).await?;
    Ok(owner)
}

async fn login(app: &Application) -> TestResponse {
    let response = ingress(app.post("/admin/login"))
        .header("origin", ORIGIN)
        .form([("password", SERVER_PASSWORD)])
        .await;
    response.assert_redirect_to("/admin");
    response
}

async fn session_count() -> i64 {
    db::query!("SELECT COUNT(*) FROM sessions")
        .scalar()
        .await
        .expect("session count")
        .unwrap_or_default()
}

fn assert_private_headers(response: &TestResponse) {
    response
        .assert_header("cache-control", "private, no-store")
        .assert_header("x-content-type-options", "nosniff")
        .assert_header_missing("strict-transport-security");
}

fn assert_public_response(response: &TestResponse, path: &str) {
    response
        .assert_ok()
        .assert_header_missing("location")
        .assert_header_missing("set-cookie")
        .assert_header_missing("strict-transport-security")
        .assert_header("x-content-type-options", "nosniff");
    let cache = response.header("cache-control").unwrap_or_default();
    if path == "/cv.pdf" {
        assert!(cache.contains("no-store"), "PDF must stay no-store: {cache}");
    } else {
        assert!(
            cache.contains("public"),
            "public content must be cacheable: {path} {cache}"
        );
    }
}

fn asset(name: &str) -> &'static [u8] {
    app::standalone::assets::ASSETS
        .iter()
        .find(|(asset, _, _)| *asset == name)
        .map(|(_, bytes, _)| *bytes)
        .unwrap_or_else(|| panic!("missing embedded asset {name}"))
}

fn asset_path(prefix: &str, suffix: &str) -> String {
    app::standalone::assets::ASSETS
        .iter()
        .find(|(asset, _, _)| asset.starts_with(prefix) && asset.ends_with(suffix))
        .map(|(asset, _, _)| asset.trim_start_matches("public/").to_owned())
        .unwrap_or_else(|| panic!("missing embedded asset {prefix}*{suffix}"))
}

#[laravel::test(app = admitted_app)]
async fn server_public_pages_never_require_or_leak_owner_state(app: Application) -> laravel::Result<()> {
    let owner = owner(true).await?;
    let foreign = User::factory().create().await?;
    let active = Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).first_or_fail().await?;
    let inactive = Cv::query().filter(Cv::status.eq(Cv::DISABLED)).first_or_fail().await?;
    assert_ne!(active.id, inactive.id);

    let stale_login = login(&app).await;
    db::query!("UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1")
        .update()
        .await?;
    let owner_login = login(&app).await;

    write_media("intro.mp3", b"mp3-bytes");
    write_media("intro.mp4", b"mp4-bytes");

    let sessions_before = session_count().await;
    for path in ["/", "/cv.pdf", "/intro.mp3", "/intro.mp4"] {
        let guest = ingress(app.get(path)).await;
        assert_public_response(&guest, path);

        let owner_response = ingress(app.get(path)).with_cookies_from(&owner_login).await;
        assert_public_response(&owner_response, path);
        assert_eq!(
            owner_response.bytes(),
            guest.bytes(),
            "owner and guest differ on {path}"
        );

        let foreign_response = ingress(app.get(path)).acting_as(&foreign).await;
        assert_public_response(&foreign_response, path);
        assert_eq!(
            foreign_response.bytes(),
            guest.bytes(),
            "foreign and guest differ on {path}"
        );

        let stale_response = ingress(app.get(path)).with_cookies_from(&stale_login).await;
        assert_public_response(&stale_response, path);
        assert_eq!(
            stale_response.bytes(),
            guest.bytes(),
            "stale and guest differ on {path}"
        );

        if path == "/" {
            let html = guest.text();
            assert!(html.contains(&active.role), "active CV missing from public page");
            assert!(!html.contains(&inactive.role), "inactive CV leaked into public page");
            assert!(!html.contains(&owner.email), "owner identity leaked into public page");
            assert!(
                !html.contains("onboarding_step"),
                "owner workspace state leaked into public page"
            );
        }
        if path == "/cv.pdf" {
            assert!(guest.bytes().starts_with(b"%PDF"), "expected PDF bytes");
            let pdf = String::from_utf8_lossy(guest.bytes());
            let base = laravel::config().app.base_path.to_string_lossy().into_owned();
            assert!(!pdf.contains(&base), "PDF leaked the local base path");
        }
        if path == "/intro.mp3" {
            assert_eq!(guest.bytes().as_ref(), b"mp3-bytes");
            let range = ingress(app.get(path)).header("range", "bytes=0-2").await;
            range
                .assert_status(206)
                .assert_header("content-type", "audio/mpeg")
                .assert_header("accept-ranges", "bytes");
            assert_eq!(range.bytes().as_ref(), b"mp3");
        }
        if path == "/intro.mp4" {
            assert_eq!(guest.bytes().as_ref(), b"mp4-bytes");
        }

        let head = ingress(app.request(Method::HEAD, path)).await;
        head.assert_ok()
            .assert_header_missing("location")
            .assert_header_missing("set-cookie");
        assert!(head.bytes().is_empty(), "HEAD must not include a body for {path}");
    }
    assert_eq!(
        session_count().await,
        sessions_before,
        "public requests must not read or invalidate stored sessions"
    );

    // Built assets, fonts, and favicons are anonymously readable from the
    // same embedded source, with immutable caching only for fingerprinted
    // built assets.
    for (prefix, suffix, immutable) in [
        ("public/build/assets/", ".js", true),
        ("public/build/assets/", ".css", true),
        ("public/fonts/", ".ttf", false),
        ("public/fonts/", ".woff2", false),
    ] {
        let Some(_) = app::standalone::assets::ASSETS
            .iter()
            .find(|(asset, _, _)| asset.starts_with(prefix) && asset.ends_with(suffix))
        else {
            continue;
        };
        let relative = asset_path(prefix, suffix);
        let asset_name = format!("{prefix}{}", relative.rsplit('/').next().unwrap_or_default());
        let response = ingress(app.get(format!("/{relative}"))).await;
        response
            .assert_ok()
            .assert_header_missing("set-cookie")
            .assert_header("x-content-type-options", "nosniff");
        let cache = response.header("cache-control").unwrap_or_default();
        assert!(cache.contains("public"), "{relative}: {cache}");
        if immutable {
            assert!(cache.contains("immutable"), "{relative} must be immutable: {cache}");
        } else {
            assert!(!cache.contains("immutable"), "{relative} must revalidate: {cache}");
        }
        assert_eq!(response.bytes().as_ref(), asset(&asset_name), "{relative} bytes");
    }
    for name in ["public/favicon.svg", "public/favicon.ico"] {
        let relative = name.trim_start_matches("public/");
        let response = ingress(app.get(format!("/{relative}"))).await;
        response
            .assert_ok()
            .assert_header_missing("set-cookie")
            .assert_header("x-content-type-options", "nosniff");
        let cache = response.header("cache-control").unwrap_or_default();
        assert!(
            cache.contains("public") && !cache.contains("immutable"),
            "{relative}: {cache}"
        );
        assert_eq!(response.bytes().as_ref(), asset(name), "{relative} bytes");
    }
    let js_path = asset_path("public/build/assets/", ".js");
    let head = ingress(app.request(Method::HEAD, format!("/{js_path}"))).await;
    head.assert_ok().assert_header_missing("set-cookie");
    assert!(head.bytes().is_empty(), "HEAD must not include the body");
    assert_eq!(
        head.header("content-length")
            .and_then(|value| value.parse::<usize>().ok()),
        Some(asset(&format!("public/{js_path}")).len()),
        "HEAD must advertise the asset length"
    );
    for path in ["/build/manifest.json", "/.DS_Store", "/build/assets/missing.js"] {
        ingress(app.get(path))
            .await
            .assert_status(404)
            .assert_header_missing("set-cookie");
    }

    // No active profile: hosted 503 outcome for CV pages, non-HTML 404
    // for missing media.
    db::query!("UPDATE cvs SET status = 0").update().await?;
    for path in ["/", "/cv.pdf"] {
        let response = ingress(app.get(path)).await;
        response
            .assert_status(503)
            .assert_header_missing("location")
            .assert_header_missing("set-cookie");
        assert_private_headers(&response);
    }
    remove_media("intro.mp3");
    remove_media("intro.mp4");
    for path in ["/intro.mp3", "/intro.mp4"] {
        let response = ingress(app.get(path)).await;
        response
            .assert_status(404)
            .assert_header_missing("location")
            .assert_header_missing("set-cookie");
        let content_type = response.header("content-type").unwrap_or_default().to_ascii_lowercase();
        assert!(
            !content_type.contains("text/html"),
            "missing media must not be HTML: {content_type}"
        );
        assert!(!response.text().contains("<html"), "missing media must not be HTML");
    }

    Ok(())
}

#[laravel::test(app = admitted_app)]
async fn server_admin_guards_and_desktop_routes_unchanged(app: Application) -> laravel::Result<()> {
    let _owner = owner(true).await?;
    let foreign = User::factory().create().await?;
    let active = Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).first_or_fail().await?;

    // Login is reachable anonymously; admin HTML guests are redirected and
    // JSON guests get 401.
    let login_page = ingress(app.get("/admin/login")).await;
    login_page.assert_ok().assert_inertia().component("admin/Login");
    assert_private_headers(&login_page);

    let guest_page = ingress(app.get("/admin")).await;
    guest_page.assert_redirect_to("/admin/login");
    assert_private_headers(&guest_page);

    let guest_json = ingress(app.get("/admin")).header("accept", "application/json").await;
    guest_json.assert_status(401).assert_header_missing("location");
    assert_private_headers(&guest_json);

    let foreign_page = ingress(app.get("/admin")).acting_as(&foreign).await;
    foreign_page.assert_status(403);
    assert_private_headers(&foreign_page);
    let foreign_json = ingress(app.get("/admin"))
        .acting_as(&foreign)
        .header("accept", "application/json")
        .await;
    foreign_json.assert_status(403);
    assert_private_headers(&foreign_json);

    // A revoked/stale owner cookie loses access to admin HTML and JSON.
    let revoked_login = login(&app).await;
    db::query!("UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1")
        .update()
        .await?;
    let owner_login = login(&app).await;

    let revoked_page = ingress(app.get("/admin")).with_cookies_from(&revoked_login).await;
    revoked_page.assert_redirect_to("/admin/login");
    assert_private_headers(&revoked_page);
    let revoked_json = ingress(app.get("/admin"))
        .with_cookies_from(&revoked_login)
        .header("accept", "application/json")
        .await;
    revoked_json.assert_status(401).assert_header_missing("location");
    assert_private_headers(&revoked_json);

    // Current owner reaches dashboard, CV preview, export and settings.
    let dashboard = ingress(app.get("/admin")).with_cookies_from(&owner_login).await;
    dashboard.assert_ok().assert_inertia().component("admin/Dashboard");
    assert_private_headers(&dashboard);

    let preview = ingress(app.get(format!("/admin/cv/{}/preview", active.id)))
        .with_cookies_from(&owner_login)
        .await;
    preview
        .assert_ok()
        .assert_header_contains("content-security-policy", "frame-ancestors 'self'");
    assert_private_headers(&preview);

    let export = ingress(app.get(format!("/admin/cv/{}/export", active.id)))
        .with_cookies_from(&owner_login)
        .await;
    export
        .assert_ok()
        .assert_header_contains("content-disposition", "cv-profile.json");
    assert_private_headers(&export);

    let settings = ingress(app.get("/admin/settings"))
        .with_cookies_from(&owner_login)
        .await;
    settings.assert_ok().assert_inertia().component("admin/Settings");
    assert_private_headers(&settings);

    // Local tickets, non-public APIs, health, and unknown paths are denied
    // independently of authentication.
    for path in [
        "/local/launch",
        "/local/boot-proof",
        "/api/version",
        "/up",
        "/does-not-exist",
    ] {
        let response = ingress(app.get(path)).await;
        response
            .assert_status(404)
            .assert_header_missing("set-cookie")
            .assert_header_missing("location");
        assert_private_headers(&response);
        assert!(!response.text().contains("Application up"), "health body leaked");
    }
    let local_session = ingress(app.post("/local/session"))
        .header("origin", ORIGIN)
        .json(json!({ "ticket": "bogus" }))
        .await;
    local_session.assert_status(404).assert_header_missing("set-cookie");
    assert_private_headers(&local_session);

    let preflight = ingress(app.request(Method::OPTIONS, "/api/version"))
        .header("origin", ORIGIN)
        .header("access-control-request-method", "GET")
        .await;
    preflight
        .assert_status(404)
        .assert_header_missing("access-control-allow-origin")
        .assert_header_missing("set-cookie");
    assert_private_headers(&preflight);

    Ok(())
}

#[laravel::test(app = unadmitted_app)]
async fn server_boot_proof_is_only_the_exact_pre_admission_loopback_probe(app: Application) -> laravel::Result<()> {
    let digest = Sha256::digest(BOOT_NONCE.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();

    app.get("/local/boot-proof")
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store")
        .assert_header_missing("set-cookie")
        .assert_see(&digest);

    for request in [
        ingress(app.get("/local/boot-proof")),
        ingress(app.get("/local/boot-proof")).header("host", "evil.example"),
        app.get("/local/boot-proof").header("host", "evil.example"),
        app.get("/local/boot-proof").with_ip([203, 0, 113, 7]),
        ingress(app.get("/local/boot-proof")).with_ip([203, 0, 113, 7]),
    ] {
        let response = request.await;
        assert_ne!(response.status(), 200);
        assert!(!response.text().contains(&digest), "boot proof leaked");
        response.assert_header_missing("set-cookie");
    }

    let dir = app::config::services::local_config_dir().expect("config dir");
    let generation = dir.join("generations").join(GENERATION);
    std::fs::write(generation.join("active-attempt"), "1").expect("admit generation");

    app.get("/local/boot-proof")
        .await
        .assert_status(404)
        .assert_header("cache-control", "no-store")
        .assert_header_missing("set-cookie");
    ingress(app.get("/local/boot-proof"))
        .await
        .assert_status(404)
        .assert_header("cache-control", "private, no-store")
        .assert_header_missing("set-cookie");

    Ok(())
}
