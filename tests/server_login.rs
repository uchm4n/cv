#![cfg(feature = "standalone")]

use std::path::PathBuf;

use app::models::{LOCAL_AUDIENCE_KEY, LocalSession, LocalWorkspace, SESSION_EPOCH_KEY, User};
use laravel::config::session::Driver;
use laravel::cookie::SameSite;
use laravel::db;
use laravel::hash::{self, Password};
use laravel::model::update;
use laravel::testing::prelude::*;
use laravel::testing::{TestRequest, TestResponse};
use laravel::time::{Timestamp, ToSpan};

const HOST: &str = "cv.example.com";
const ORIGIN: &str = "https://cv.example.com";
const CLIENT_IP: &str = "203.0.113.7";
const GENERATION: &str = "server-login-generation-0001";
const SESSION_COOKIE: &str = "__Host-cv_testfixture";
const PASSWORD: &str = "correct horse battery staple";
const NEW_PASSWORD: &str = "sixsix";

fn config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-server-login-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("server login fixture config dir");
    dir
}

fn server_app() -> Application {
    let dir = config_dir();
    let cache = dir.join("cache");
    std::fs::create_dir_all(&cache).expect("server login cache dir");
    let generation = dir.join("generations").join(GENERATION);
    std::fs::create_dir_all(&generation).expect("generation dir");
    std::fs::write(dir.join("active-generation"), GENERATION).expect("active generation");
    std::fs::write(generation.join("active-attempt"), "1").expect("active attempt");
    app::testing::configure()
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_CACHE_DIR", cache.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("SESSION_DRIVER", "database")
        .with_env("SESSION_COOKIE", SESSION_COOKIE)
        .with_env("SESSION_SECURE_COOKIE", "true")
        .with_env("SESSION_HTTP_ONLY", "true")
        .with_env("SESSION_PATH", "/")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .create()
}

fn ingress(request: TestRequest) -> TestRequest {
    request
        .header("host", HOST)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", CLIENT_IP)
}

fn ingress_from(request: TestRequest, ip: &str) -> TestRequest {
    request
        .header("host", HOST)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", ip)
}

async fn workspace(owner_id: u64, password_enabled: bool) -> laravel::Result<()> {
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {owner_id}, {password_enabled}, 0, 'complete', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(())
}

async fn owner_with_password(password: &str) -> laravel::Result<User> {
    let mut owner = User::factory().admin().create().await?;
    let password_hash = hash::make(password).await?;
    update!(owner {
        password: password_hash
    })
    .await?;
    workspace(owner.id, true).await?;
    Ok(owner)
}

async fn owner() -> laravel::Result<User> {
    owner_with_password(PASSWORD).await
}

async fn login(app: &Application, password: &str) -> TestResponse {
    ingress(app.post("/admin/login"))
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", password)])
        .await
}

async fn login_from_ip(app: &Application, ip: &str, password: &str) -> TestResponse {
    ingress_from(app.post("/admin/login"), ip)
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", password)])
        .await
}

async fn current_epoch() -> i64 {
    db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
        .scalar()
        .await
        .expect("epoch query")
        .expect("workspace")
}

async fn password_enabled() -> bool {
    db::query!("SELECT password_enabled FROM local_workspaces WHERE id = 1")
        .scalar()
        .await
        .expect("flag query")
        .expect("workspace")
}

async fn owner_session_count(user_id: u64) -> i64 {
    db::query!("SELECT COUNT(*) FROM sessions WHERE user_id = {user_id}")
        .scalar()
        .await
        .expect("session count")
        .unwrap_or_default()
}

fn session_cookie_header(response: &TestResponse) -> String {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|cookie| cookie.starts_with(&format!("{SESSION_COOKIE}=")))
        .expect("installation session cookie")
        .to_owned()
}

fn session_cookie_value(response: &TestResponse) -> String {
    session_cookie_header(response)
        .split(';')
        .next()
        .and_then(|pair| pair.split_once('='))
        .map(|(_, value)| value.to_owned())
        .expect("session cookie value")
}

fn assert_audience(value: &str) {
    assert_eq!(value.len(), 32, "audience must be 32 hex characters: {value}");
    assert!(
        value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "audience must be lowercase hex: {value}"
    );
}

async fn admin_page_audience(app: &Application, session: &TestResponse) -> String {
    let response = ingress(app.get("/admin")).with_cookies_from(session).await;
    let page = response.assert_ok().assert_inertia();
    page.page().props["realtime_audience"]
        .as_str()
        .expect("realtime_audience prop")
        .to_owned()
}

async fn session_ids(user_id: u64) -> laravel::Result<Vec<String>> {
    db::query!("SELECT id FROM sessions WHERE user_id = {user_id}")
        .select_as::<String>()
        .await
}

async fn insert_session(id: &str, user_id: u64, payload: &str, last_activity: Timestamp) -> laravel::Result<()> {
    db::query!(
        "INSERT INTO sessions (id, user_id, ip_address, user_agent, payload, last_activity) VALUES ({id}, {user_id}, '127.0.0.1', 'synthetic', {payload}, {last_activity})"
    )
    .insert()
    .await?;
    Ok(())
}

#[derive(db::FromRow)]
struct StoredSession {
    id: String,
    payload: String,
}

async fn stored_sessions(user_id: u64) -> laravel::Result<Vec<StoredSession>> {
    db::query!("SELECT id, payload FROM sessions WHERE user_id = {user_id} ORDER BY id")
        .select_as::<StoredSession>()
        .await
}

async fn session_id_for_audience(user_id: u64, audience: &str) -> laravel::Result<String> {
    for session in stored_sessions(user_id).await? {
        let payload: serde_json::Value = serde_json::from_str(&session.payload)?;
        if payload[LOCAL_AUDIENCE_KEY].as_str() == Some(audience) {
            return Ok(session.id);
        }
    }
    Err(laravel::Error::msg("session with audience is missing"))
}

#[laravel::test(app = server_app)]
async fn server_login_limits_attempts_before_hashing(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let wrong = "wrong horse battery staple";

    // Per-client quota: five failures are allowed, the sixth is a quota error
    // even when a spoofed client-IP header is supplied.
    let ip_a = "198.51.100.10";
    for _ in 0..5 {
        login_from_ip(&app, ip_a, wrong)
            .await
            .assert_redirect_back_with_errors(&["password"]);
    }
    login_from_ip(&app, ip_a, wrong).await.assert_too_many_requests();
    ingress_from(app.post("/admin/login"), ip_a)
        .header("cf-connecting-ip", "203.0.113.250")
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", wrong)])
        .await
        .assert_too_many_requests();

    // A successful login clears the client and global login counters.
    let ip_b = "198.51.100.11";
    for _ in 0..4 {
        login_from_ip(&app, ip_b, wrong)
            .await
            .assert_redirect_back_with_errors(&["password"]);
    }
    login_from_ip(&app, ip_b, PASSWORD).await.assert_redirect_to("/admin");
    for _ in 0..5 {
        login_from_ip(&app, ip_b, wrong)
            .await
            .assert_redirect_back_with_errors(&["password"]);
    }
    login_from_ip(&app, ip_b, wrong).await.assert_too_many_requests();

    // Independent clients get the shared 30/minute endpoint quota. Clear the
    // earlier counters with one valid sign-in from a new client first.
    login_from_ip(&app, "198.51.100.12", PASSWORD)
        .await
        .assert_redirect_to("/admin");

    // Concurrent attempts consume the shared budget before hashing: five
    // requests pass to password verification and one is already throttled.
    let concurrent_ip = "198.51.100.40";
    let requests = (0..6).map(|_| async { login_from_ip(&app, concurrent_ip, wrong).await.status().as_u16() });
    let statuses = futures::future::join_all(requests).await;
    assert_eq!(
        statuses.iter().filter(|status| **status == 302).count(),
        5,
        "{statuses:?}"
    );
    assert_eq!(
        statuses.iter().filter(|status| **status == 429).count(),
        1,
        "{statuses:?}"
    );

    login_from_ip(&app, "198.51.100.41", PASSWORD)
        .await
        .assert_redirect_to("/admin");
    for host in 20..26 {
        let ip = format!("198.51.100.{host}");
        for _ in 0..5 {
            login_from_ip(&app, &ip, wrong)
                .await
                .assert_redirect_back_with_errors(&["password"]);
        }
    }
    let thirty_first = login_from_ip(&app, "198.51.100.30", wrong).await;
    thirty_first.assert_too_many_requests();

    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_login_rejects_malformed_and_oversized_without_oracle(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;

    // Missing and malformed credentials fail with the same generic password
    // feedback, without reflection of input or a usable session.
    let missing = ingress(app.post("/admin/login"))
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", "")])
        .await;
    missing
        .assert_redirect_back_with_errors(&["password"])
        .assert_invalid_messages(&[("password", "These credentials do not match our records.")])
        .assert_session_missing_input("password")
        .assert_guest();

    let malformed = ingress(app.post("/admin/login"))
        .header("origin", ORIGIN)
        .json(json!({ "password": { "nested": "value" } }))
        .await;
    malformed
        .assert_status(422)
        .assert_invalid(&["password"])
        .assert_guest();
    assert!(!malformed.text().contains("nested"));

    // An oversized password is rejected by typed validation (422) before any
    // handler work, and does not consume the login budget.
    let oversized = "x".repeat(73);
    let over_ip = "198.51.100.50";
    for _ in 0..5 {
        ingress_from(app.post("/admin/login"), over_ip)
            .header("origin", ORIGIN)
            .json(json!({ "password": oversized }))
            .await
            .assert_status(422)
            .assert_invalid(&["password"]);
    }
    let wrong = "wrong horse battery staple";
    for _ in 0..5 {
        login_from_ip(&app, over_ip, wrong)
            .await
            .assert_redirect_back_with_errors(&["password"]);
    }

    // Unknown/disabled credentials produce the identical generic response as a
    // wrong password (no credential oracle).
    let wrong_response = ingress_from(app.post("/admin/login"), "198.51.100.51")
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", wrong)])
        .await;
    wrong_response
        .assert_redirect_back_with_errors(&["password"])
        .assert_invalid_messages(&[("password", "These credentials do not match our records.")]);

    let disabled = false;
    db::query!("UPDATE local_workspaces SET password_enabled = {disabled} WHERE id = 1")
        .update()
        .await?;
    let disabled_response = login_from_ip(&app, "198.51.100.52", PASSWORD).await;
    disabled_response
        .assert_redirect_back_with_errors(&["password"])
        .assert_invalid_messages(&[("password", "These credentials do not match our records.")]);
    assert_eq!(wrong_response.status(), disabled_response.status());
    assert_eq!(wrong_response.header("location"), disabled_response.header("location"));

    db::query!("DELETE FROM local_workspaces").delete().await?;
    let unknown_response = login_from_ip(&app, "198.51.100.53", PASSWORD).await;
    unknown_response
        .assert_redirect_back_with_errors(&["password"])
        .assert_invalid_messages(&[("password", "These credentials do not match our records.")]);
    assert_eq!(wrong_response.status(), unknown_response.status());
    assert_eq!(wrong_response.header("location"), unknown_response.header("location"));

    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_login_csrf_origin_and_cookie_policy(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;

    // Cross-origin mutation is refused before a session row or cookie exists.
    ingress(app.post("/admin/login"))
        .header("origin", "https://evil.example")
        .form([("password", PASSWORD)])
        .await
        .assert_status(403)
        .assert_header_missing("set-cookie");
    ingress(app.post("/admin/login"))
        .form([("password", PASSWORD)])
        .await
        .assert_status(403)
        .assert_header_missing("set-cookie");
    app.assert_database_count("sessions", 0).await;

    // Safe navigation still works without an Origin header.
    let login_page = ingress(app.get("/admin/login")).await;
    login_page.assert_ok().assert_inertia().component("admin/Login");
    let old_token = login_page.cookie("XSRF-TOKEN").expect("pre-login XSRF token");

    let response = ingress(app.post("/admin/login"))
        .header("origin", ORIGIN)
        .with_cookies_from(&login_page)
        .form([("password", PASSWORD)])
        .await;
    response.assert_redirect_to("/admin").assert_authenticated_as(&_owner);

    let cookie = session_cookie_header(&response);
    assert!(cookie.starts_with(&format!("{SESSION_COOKIE}=")), "{cookie}");
    for attribute in ["Secure", "HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(cookie.contains(attribute), "missing {attribute} in {cookie}");
    }
    assert!(!cookie.contains("Domain="), "cookie must be host-only: {cookie}");
    assert!(
        cookie.contains("Max-Age=86400"),
        "cookie must persist for 24 hours: {cookie}"
    );
    assert!(!cookie.contains(PASSWORD), "{cookie}");

    let session_config = laravel::config().session.clone();
    assert_eq!(session_config.driver, Driver::Database);
    assert_eq!(session_config.lifetime, 1440.minutes());
    assert!(!session_config.expire_on_close);
    assert_eq!(session_config.cookie, SESSION_COOKIE);
    assert!(session_config.cookie.starts_with("__Host-"));
    assert_eq!(session_config.path, "/");
    assert_eq!(session_config.domain, None);
    assert_eq!(session_config.secure, Some(true));
    assert!(session_config.http_only);
    assert_eq!(session_config.same_site, SameSite::Strict);

    let new_token = response.cookie("XSRF-TOKEN").expect("rotated XSRF token");
    assert_ne!(old_token, new_token, "login must rotate the CSRF token");

    // A stale token from before login is refused on a mutation...
    ingress(app.post("/admin/logout"))
        .header("origin", ORIGIN)
        .header("sec-fetch-site", "cross-site")
        .with_cookies_from(&response)
        .form([("_token", old_token.as_str())])
        .await
        .assert_status(403)
        .assert_header("x-csrf-error", "token-mismatch");
    ingress(app.get("/admin"))
        .with_cookies_from(&response)
        .await
        .assert_ok();

    // ...and the rotated token works, including sign-out from this session.
    let logout = ingress(app.post("/admin/logout"))
        .header("origin", ORIGIN)
        .header("sec-fetch-site", "cross-site")
        .with_cookies_from(&response)
        .form([("_token", new_token.as_str())])
        .await;
    logout.assert_redirect_to("/admin/login");
    ingress(app.get("/admin"))
        .with_cookies_from(&response)
        .await
        .assert_redirect_to("/admin/login");
    ingress(app.get("/admin"))
        .with_cookies_from(&logout)
        .await
        .assert_redirect_to("/admin/login");
    Ok(())
}

#[laravel::test(app = server_app)]
async fn session_idle_timeout_is_24_hours_and_refreshes_on_activity(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app, PASSWORD).await;
    session.assert_redirect_to("/admin");

    app.travel(1439.minutes());
    let refreshed = ingress(app.get("/admin")).with_cookies_from(&session).await;
    refreshed.assert_ok();
    app.travel(1439.minutes());
    let refreshed = ingress(app.get("/admin")).with_cookies_from(&refreshed).await;
    refreshed.assert_ok();
    app.travel(1441.minutes());
    ingress(app.get("/admin"))
        .with_cookies_from(&refreshed)
        .await
        .assert_redirect_to("/admin/login");

    Ok(())
}

#[laravel::test(app = server_app)]
async fn password_change_keeps_only_this_session(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let first = login(&app, PASSWORD).await;
    first.assert_redirect_to("/admin");
    let second = login(&app, PASSWORD).await;
    second.assert_redirect_to("/admin");
    ingress(app.get("/admin")).with_cookies_from(&first).await.assert_ok();
    ingress(app.get("/admin")).with_cookies_from(&second).await.assert_ok();
    assert_eq!(owner_session_count(owner.id).await, 2);
    let epoch_before = current_epoch().await;

    let changed = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&first)
        .from("/admin/settings")
        .form([
            ("current_password", PASSWORD),
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await;
    changed.assert_redirect_back();

    // The changing session is rotated and re-stamped under the new epoch.
    assert_eq!(current_epoch().await, epoch_before + 1);
    assert!(password_enabled().await);
    assert_eq!(owner_session_count(owner.id).await, 1);
    ingress(app.get("/admin")).with_cookies_from(&changed).await.assert_ok();
    // The other session was revoked.
    ingress(app.get("/admin"))
        .with_cookies_from(&second)
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(owner_session_count(owner.id).await, 1);
    // Old password no longer signs in; the new password does.
    login_from_ip(&app, "198.51.100.61", PASSWORD)
        .await
        .assert_redirect_back_with_errors(&["password"]);
    login_from_ip(&app, "198.51.100.61", NEW_PASSWORD)
        .await
        .assert_redirect_to("/admin");

    // A failure while rotating the workspace rolls back the password hash and
    // epoch together.
    db::query!(
        "CREATE TRIGGER reject_workspace_epoch BEFORE UPDATE OF session_epoch ON local_workspaces BEGIN SELECT RAISE(ABORT, 'forced failure'); END"
    )
    .statement()
    .await?;
    let epoch_frozen = current_epoch().await;
    ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&changed)
        .from("/admin/settings")
        .form([
            ("current_password", NEW_PASSWORD),
            ("password", "third correct horse battery"),
            ("password_confirmation", "third correct horse battery"),
        ])
        .await
        .assert_status(500);
    db::query!("DROP TRIGGER reject_workspace_epoch").statement().await?;
    assert_eq!(current_epoch().await, epoch_frozen);
    let stored = User::find_or_fail(owner.id).await?;
    assert!(hash::check(NEW_PASSWORD, &stored.password).await);
    assert!(!hash::check("third correct horse battery", &stored.password).await);
    ingress(app.get("/admin")).with_cookies_from(&changed).await.assert_ok();

    // Logout revokes the owner's remaining database session too.
    let logout = ingress(app.post("/admin/logout"))
        .header("origin", ORIGIN)
        .with_cookies_from(&changed)
        .await;
    logout.assert_redirect_to("/admin/login");
    ingress(app.get("/admin"))
        .with_cookies_from(&changed)
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(owner_session_count(owner.id).await, 0);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn confirmation_requires_current_password(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;

    // The shared server password policy: 6 Unicode characters, 72 bytes max.
    {
        use app::http::middleware::server_password::valid_password;
        assert!(!valid_password(&"x".repeat(5)));
        assert!(valid_password(&"x".repeat(6)));
        assert!(!valid_password(&"é".repeat(5)));
        assert!(valid_password(&"é".repeat(6)));
        assert!(valid_password(&"é".repeat(36)));
        assert!(!valid_password(&"é".repeat(37)));
        assert!(!valid_password(" trailing-whitespace-password"));
        assert!(!valid_password("trailing-whitespace-password "));
        assert!(!valid_password("six-six\0but-nul"));
        assert!(!valid_password("six-six\nbut-newline"));
    }

    let session = login(&app, PASSWORD).await;
    session.assert_redirect_to("/admin");

    let missing_current = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .from("/admin/settings")
        .form([("password", NEW_PASSWORD), ("password_confirmation", NEW_PASSWORD)])
        .await;
    missing_current
        .assert_redirect_back_with_errors(&["current_password"])
        .assert_session_missing_input("current_password")
        .assert_session_missing_input("password");

    let wrong_current = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .from("/admin/settings")
        .form([
            ("current_password", "wrong horse battery staple"),
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await;
    wrong_current.assert_redirect_back_with_errors(&["current_password"]);
    let before_epoch = current_epoch().await;
    let before = User::find_or_fail(owner.id).await?;
    assert!(hash::check(PASSWORD, &before.password).await);

    // Too-short and overlong replacements are refused before hashing.
    let short = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .from("/admin/settings")
        .form([
            ("current_password", PASSWORD),
            ("password", "short"),
            ("password_confirmation", "short"),
        ])
        .await;
    short.assert_redirect_back_with_errors(&["password"]);
    let long = "x".repeat(73);
    let overlong = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .json(json!({
            "current_password": PASSWORD,
            "password": long.as_str(),
            "password_confirmation": long.as_str(),
        }))
        .await;
    overlong.assert_status(422).assert_invalid(&["password"]);
    assert_eq!(current_epoch().await, before_epoch);

    // Confirmation quota is per owner: five wrong confirmations, then 429.
    for _ in 0..5 {
        ingress(app.put("/admin/settings/password"))
            .header("origin", ORIGIN)
            .with_cookies_from(&session)
            .from("/admin/settings")
            .form([
                ("current_password", "wrong horse battery staple"),
                ("password", NEW_PASSWORD),
                ("password_confirmation", NEW_PASSWORD),
            ])
            .await
            .assert_redirect_back_with_errors(&["current_password"]);
    }
    ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .from("/admin/settings")
        .form([
            ("current_password", PASSWORD),
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await
        .assert_too_many_requests();
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_password_cannot_be_disabled(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app, PASSWORD).await;
    session.assert_redirect_to("/admin");
    let epoch = current_epoch().await;

    let denied = ingress(app.delete("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .form([("current_password", PASSWORD)])
        .await;
    denied.assert_status(403);
    assert!(password_enabled().await);
    assert_eq!(current_epoch().await, epoch);
    assert!(!denied.text().contains(PASSWORD));

    // The existing password still works after the denied disable request.
    login_from_ip(&app, "198.51.100.70", PASSWORD)
        .await
        .assert_redirect_to("/admin");

    // A valid change always leaves protection enabled, even if the row was
    // tampered with to look disabled.
    let disabled = false;
    db::query!("UPDATE local_workspaces SET password_enabled = {disabled} WHERE id = 1")
        .update()
        .await?;
    let changed = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .from("/admin/settings")
        .form([
            ("current_password", PASSWORD),
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await;
    changed.assert_redirect_back();
    assert!(password_enabled().await);
    assert!(current_epoch().await > epoch);
    login_from_ip(&app, "198.51.100.71", NEW_PASSWORD)
        .await
        .assert_redirect_to("/admin");
    Ok(())
}

#[laravel::test(app = server_app)]
async fn login_sessions_receive_distinct_audiences(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let first = login(&app, PASSWORD).await;
    first.assert_redirect_to("/admin");
    let second = login(&app, PASSWORD).await;
    second.assert_redirect_to("/admin");

    let first_page = ingress(app.get("/admin")).with_cookies_from(&first).await;
    let first_inertia = first_page.assert_ok().assert_inertia();
    let first_audience = first_inertia.page().props["realtime_audience"]
        .as_str()
        .expect("realtime_audience prop")
        .to_owned();
    let second_page = ingress(app.get("/admin")).with_cookies_from(&second).await;
    let second_inertia = second_page.assert_ok().assert_inertia();
    let second_audience = second_inertia.page().props["realtime_audience"]
        .as_str()
        .expect("realtime_audience prop")
        .to_owned();

    assert_audience(&first_audience);
    assert_audience(&second_audience);
    assert_ne!(first_audience, second_audience);

    // The prop is an opaque revision, never a session ID, cookie, or password.
    let serialized = serde_json::to_string(&first_inertia.page().props)?;
    assert!(!serialized.contains(PASSWORD));
    assert!(!serialized.contains(&session_cookie_value(&first)));
    assert!(!serialized.contains(&session_cookie_value(&second)));
    for session_id in session_ids(owner.id).await? {
        assert!(!serialized.contains(&session_id), "session id leaked into props");
    }

    let mut active = LocalSession::active_audiences(owner.id).await?;
    active.sort();
    let mut expected = vec![first_audience.clone(), second_audience.clone()];
    expected.sort();
    assert_eq!(active, expected);

    let owner_id = owner.id;
    let payloads: Vec<String> = db::query!("SELECT payload FROM sessions WHERE user_id = {owner_id}")
        .select_as::<String>()
        .await?;
    assert_eq!(payloads.len(), 2);
    for payload in payloads {
        let value: serde_json::Value = serde_json::from_str(&payload)?;
        let audience = value[LOCAL_AUDIENCE_KEY].as_str().expect("persisted audience");
        assert_audience(audience);
        assert!(audience == first_audience || audience == second_audience);
        assert_eq!(value[SESSION_EPOCH_KEY].as_i64(), Some(current_epoch().await));
    }

    // Guest login and public CV responses never carry an audience.
    let guest = ingress(app.get("/admin/login")).await;
    let guest_page = guest.assert_ok().assert_inertia();
    assert!(!guest_page.page().props.contains_key("realtime_audience"));
    assert!(!guest.text().contains("realtime_audience"));

    let public_guest = ingress(app.get("/")).await;
    public_guest.assert_ok();
    let public_owner = ingress(app.get("/")).with_cookies_from(&first).await;
    public_owner.assert_ok();
    for response in [&public_guest, &public_owner] {
        assert!(!response.text().contains("realtime_audience"));
        assert!(!response.text().contains(&first_audience));
        assert!(!response.text().contains(&second_audience));
        assert!(!response.text().contains(&session_cookie_value(&first)));
    }

    Ok(())
}

#[laravel::test(app = server_app)]
async fn password_change_and_logout_end_old_audiences(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let first = login(&app, PASSWORD).await;
    first.assert_redirect_to("/admin");
    let second = login(&app, PASSWORD).await;
    second.assert_redirect_to("/admin");
    let first_audience = admin_page_audience(&app, &first).await;
    let second_audience = admin_page_audience(&app, &second).await;
    assert_ne!(first_audience, second_audience);

    let changed = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&first)
        .from("/admin/settings")
        .form([
            ("current_password", PASSWORD),
            ("password", NEW_PASSWORD),
            ("password_confirmation", NEW_PASSWORD),
        ])
        .await;
    changed.assert_redirect_back();
    let rotated_audience = admin_page_audience(&app, &changed).await;
    assert_audience(&rotated_audience);
    assert_ne!(rotated_audience, first_audience);
    assert_ne!(rotated_audience, second_audience);
    assert_eq!(
        LocalSession::active_audiences(owner.id).await?,
        vec![rotated_audience.clone()]
    );
    ingress(app.get("/admin"))
        .with_cookies_from(&second)
        .await
        .assert_redirect_to("/admin/login");

    let logout = ingress(app.post("/admin/logout"))
        .header("origin", ORIGIN)
        .with_cookies_from(&changed)
        .await;
    logout.assert_redirect_to("/admin/login");
    assert!(LocalSession::active_audiences(owner.id).await?.is_empty());
    ingress(app.get("/admin"))
        .with_cookies_from(&changed)
        .await
        .assert_redirect_to("/admin/login");

    let locked = login(&app, NEW_PASSWORD).await;
    locked.assert_redirect_to("/admin");
    let locked_audience = admin_page_audience(&app, &locked).await;
    assert!(LocalSession::active_audiences(owner.id).await? == vec![locked_audience.clone()]);
    LocalWorkspace::lock_owner().await?;
    assert!(LocalSession::active_audiences(owner.id).await?.is_empty());
    ingress(app.get("/admin"))
        .with_cookies_from(&locked)
        .await
        .assert_redirect_to("/admin/login");

    // A plain epoch change invalidates old payload audiences even when the rows linger.
    let shifted = login(&app, NEW_PASSWORD).await;
    shifted.assert_redirect_to("/admin");
    let shifted_audience = admin_page_audience(&app, &shifted).await;
    db::query!("UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1")
        .update()
        .await?;
    let active = LocalSession::active_audiences(owner.id).await?;
    assert!(!active.contains(&shifted_audience));
    assert!(active.is_empty());

    // Offline reset deletes every owner session and closes every old audience.
    let reset_session = login(&app, NEW_PASSWORD).await;
    reset_session.assert_redirect_to("/admin");
    let _reset_audience = admin_page_audience(&app, &reset_session).await;
    LocalWorkspace::set_server_password(&Password::from("offline correct horse battery")).await?;
    assert!(LocalSession::active_audiences(owner.id).await?.is_empty());
    assert_eq!(owner_session_count(owner.id).await, 0);
    ingress(app.get("/admin"))
        .with_cookies_from(&reset_session)
        .await
        .assert_redirect_to("/admin/login");

    Ok(())
}

#[laravel::test(app = server_app)]
async fn audience_query_fails_closed(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let foreign = User::factory().create().await?;
    let valid = login(&app, PASSWORD).await;
    valid.assert_redirect_to("/admin");
    let valid_audience = admin_page_audience(&app, &valid).await;
    assert_audience(&valid_audience);

    let epoch = current_epoch().await;
    let now = laravel::now().timestamp();
    let expired_at = laravel::now()
        .checked_sub(1441.minutes())
        .expect("expired time")
        .timestamp();
    let missing_audience = format!(r#"{{"{SESSION_EPOCH_KEY}":{epoch}}}"#);
    let missing_epoch = format!(r#"{{"{LOCAL_AUDIENCE_KEY}":"{}"}}"#, LocalSession::mint());
    let future = format!(
        r#"{{"{SESSION_EPOCH_KEY}":{},"{LOCAL_AUDIENCE_KEY}":"{}"}}"#,
        epoch + 1,
        LocalSession::mint()
    );
    let expired = format!(
        r#"{{"{SESSION_EPOCH_KEY}":{epoch},"{LOCAL_AUDIENCE_KEY}":"{}"}}"#,
        LocalSession::mint()
    );
    let foreign_payload = format!(
        r#"{{"{SESSION_EPOCH_KEY}":{epoch},"{LOCAL_AUDIENCE_KEY}":"{}"}}"#,
        LocalSession::mint()
    );
    let invalid_audience = format!(r#"{{"{SESSION_EPOCH_KEY}":{epoch},"{LOCAL_AUDIENCE_KEY}":"NOT-HEX"}}"#);

    insert_session("malformed", owner.id, "{not json", now).await?;
    insert_session("missing-audience", owner.id, &missing_audience, now).await?;
    insert_session("missing-epoch", owner.id, &missing_epoch, now).await?;
    insert_session("expired", owner.id, &expired, expired_at).await?;
    insert_session("foreign", foreign.id, &foreign_payload, now).await?;
    insert_session("future", owner.id, &future, now).await?;
    insert_session("invalid-audience", owner.id, &invalid_audience, now).await?;
    insert_session("empty-payload", owner.id, "", now).await?;

    assert_eq!(
        LocalSession::active_audiences(owner.id).await?,
        vec![valid_audience.clone()]
    );
    assert!(LocalSession::active_audiences(foreign.id).await?.is_empty());

    // App time drives the configured 24-hour lifetime.
    app.travel(1441.minutes());
    assert!(LocalSession::active_audiences(owner.id).await?.is_empty());
    app.travel_back();

    // Missing owner state and schema errors fail closed instead of returning audiences.
    db::query!("DELETE FROM local_workspaces").delete().await?;
    assert!(LocalSession::active_audiences(owner.id).await.is_err());
    workspace(owner.id, true).await?;
    db::query!("DROP TABLE sessions").statement().await?;
    assert!(LocalSession::active_audiences(owner.id).await.is_err());

    Ok(())
}

#[laravel::test(app = server_app)]
async fn audience_query_excludes_revocation_committed_between_reads(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let first = login(&app, PASSWORD).await;
    first.assert_redirect_to("/admin");
    let second = login(&app, PASSWORD).await;
    second.assert_redirect_to("/admin");
    let first_audience = admin_page_audience(&app, &first).await;
    let second_audience = admin_page_audience(&app, &second).await;
    assert_ne!(first_audience, second_audience);
    let current_id = session_id_for_audience(owner.id, &first_audience).await?;
    let epoch_before = current_epoch().await;

    let owner_id = owner.id;
    let hook_session = current_id.clone();
    let active = app::testing::active_audiences_with_hook(owner_id, move || async move {
        // Simulate the password-change transaction commit atomically: bump the
        // epoch and delete other owner sessions, leaving the current row's old
        // payload in place until the response finishes.
        db::transaction(async move |_| {
            db::query!("UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1")
                .update()
                .await?;
            db::query!("DELETE FROM sessions WHERE user_id = {owner_id} AND id != {hook_session}")
                .delete()
                .await?;
            Ok(())
        })
        .await
    })
    .await?;

    assert_eq!(current_epoch().await, epoch_before + 1);
    assert!(
        active.is_empty(),
        "revocation committed between reads leaked an old audience: {active:?}"
    );

    // Prove the straddle actually left only the pre-change current session row.
    let remaining = stored_sessions(owner_id).await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, current_id);
    let payload: serde_json::Value = serde_json::from_str(&remaining[0].payload)?;
    assert_eq!(payload[LOCAL_AUDIENCE_KEY].as_str(), Some(first_audience.as_str()));
    assert_eq!(payload[SESSION_EPOCH_KEY].as_i64(), Some(epoch_before));
    assert!(LocalSession::active_audiences(owner_id).await?.is_empty());

    Ok(())
}

#[laravel::test(app = server_app)]
async fn logout_fails_closed_when_revocation_fails(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let session = login(&app, PASSWORD).await;
    session.assert_redirect_to("/admin");
    let audience = admin_page_audience(&app, &session).await;
    let epoch = current_epoch().await;

    db::query!(
        "CREATE TRIGGER reject_workspace_epoch BEFORE UPDATE OF session_epoch ON local_workspaces BEGIN SELECT RAISE(ABORT, 'forced failure'); END"
    )
    .statement()
    .await?;
    let failed = ingress(app.post("/admin/logout"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .await;
    failed.assert_status(500);
    assert!(!failed.text().contains("Signed out"));
    db::query!("DROP TRIGGER reject_workspace_epoch").statement().await?;

    assert_eq!(current_epoch().await, epoch);
    assert_eq!(owner_session_count(owner.id).await, 1);
    assert_eq!(LocalSession::active_audiences(owner.id).await?, vec![audience]);
    ingress(app.get("/admin")).with_cookies_from(&session).await.assert_ok();

    ingress(app.post("/admin/logout"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .await
        .assert_redirect_to("/admin/login");
    assert!(LocalSession::active_audiences(owner.id).await?.is_empty());

    Ok(())
}
