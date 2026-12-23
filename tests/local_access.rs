#![cfg(feature = "standalone")]

use std::path::PathBuf;

use app::models::{
    ChapterKind, ChapterState, KnowledgeCategory, KnowledgeChapter, KnowledgeTopic, KnowledgeTopicAlias, TopicStatus,
    User,
};
use app::standalone::handoff::{Destination, issue_at};
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use sha2::{Digest as _, Sha256};

const AUTHORITY: &str = "127.0.0.1:7000";
const ORIGIN: &str = "http://127.0.0.1:7000";
const GENERATION: &str = "test-generation-0001";

fn config_dir() -> PathBuf {
    // A fresh fixture dir per app instance: lock/password transitions
    // purge the generation's tickets, so parallel tests must not share
    // one. `ticket_for` reads the dir back from the ambient test app.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-local-access-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("local access fixture config dir");
    dir
}

fn local_app() -> Application {
    app::testing::configure()
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", config_dir().to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("CV_DISABLE_STARTUP_REGISTRATION", "1")
        .with_env("SESSION_COOKIE", "cv_local_testfixture")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

fn supervised_app() -> Application {
    app::testing::configure()
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", config_dir().to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("STANDALONE_BOOT_NONCE", "test")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

fn server_app() -> Application {
    app::testing::configure()
        .with_env("APP_URL", "https://cv.example.com")
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", "https://cv.example.com")
        .with_env("STANDALONE_REMOTE_BROWSER_URL", "https://browser.example.com")
        .with_env("STANDALONE_CONFIG_DIR", config_dir().to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("STANDALONE_BOOT_NONCE", "server-test-nonce")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

fn server_app_without_nonce() -> Application {
    app::testing::configure()
        .with_env("APP_URL", "https://cv.example.com")
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", "https://cv.example.com")
        .with_env("STANDALONE_CONFIG_DIR", config_dir().to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

fn production_server_app() -> Application {
    app::configure()
        .replace_env(laravel::config::Env::from_iter([
            ("APP_ENV", "production"),
            ("APP_DEBUG", "false"),
            ("APP_URL", "https://cv.example.com"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("STANDALONE_SERVER", "true"),
            ("STANDALONE_SERVER_ORIGIN", "https://cv.example.com"),
            ("STANDALONE_ATTEMPT", "1"),
            ("STANDALONE_BOOT_NONCE", "trust-host-nonce"),
            ("SESSION_DRIVER", "database"),
        ]))
        .create()
}

#[laravel::test(app = production_server_app)]
async fn server_app_trusts_only_configured_canonical_host(app: Application) -> laravel::Result<()> {
    assert!(app::config::services::server_mode());
    app.get("/local/boot-proof")
        .header("host", "evil.example")
        .await
        .assert_status(400);
    app.get("/local/boot-proof")
        .header("host", "sub.cv.example.com")
        .await
        .assert_status(400);
    app.get("/local/boot-proof").await.assert_ok();
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_proof_before_admission_only(app: Application) -> laravel::Result<()> {
    let dir = app::config::services::local_config_dir().unwrap();
    let generation = dir.join("generations").join(GENERATION);
    std::fs::create_dir_all(&generation).unwrap();
    std::fs::write(dir.join("active-generation"), GENERATION).unwrap();

    let digest = Sha256::digest(b"server-test-nonce")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    app.get("/local/boot-proof")
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store")
        .assert_see(&digest);

    app.get("/local/boot-proof")
        .header("host", "evil.example")
        .await
        .assert_status(503)
        .assert_header("cache-control", "private, no-store");
    for (name, value) in [
        ("x-forwarded-host", "cv.example.com"),
        ("x-forwarded-proto", "https"),
        ("x-forwarded-for", "203.0.113.7"),
        ("x-forwarded-port", "443"),
        ("x-forwarded-prefix", "/"),
        ("forwarded", "for=203.0.113.7"),
    ] {
        app.get("/local/boot-proof")
            .header(name, value)
            .await
            .assert_status(503)
            .assert_header("cache-control", "private, no-store");
    }
    app.get("/local/boot-proof")
        .with_ip([203, 0, 113, 7])
        .await
        .assert_status(503)
        .assert_header("cache-control", "private, no-store");

    // The server ingress stays closed before admission.
    for path in ["/", "/admin/login", "/up", "/api/version", "/local/launch"] {
        app.get(path)
            .await
            .assert_status(503)
            .assert_header("cache-control", "private, no-store");
    }
    app.post("/local/session")
        .json(json!({"ticket": "bogus"}))
        .await
        .assert_status(503)
        .assert_header("cache-control", "private, no-store");
    app.assert_database_count("sessions", 0).await;

    // Proof is only valid before this generation is admitted; after
    // publication the exact loopback proof is gone and ordinary traffic
    // without the canonical Nginx ingress is rejected before sessions.
    std::fs::write(generation.join("active-attempt"), "1").unwrap();
    app.get("/local/boot-proof")
        .await
        .assert_status(404)
        .assert_header("cache-control", "no-store")
        .assert_header_missing("set-cookie")
        .assert_dont_see(&digest);
    // Once admitted, neither the exact loopback probe nor canonical Nginx
    // traffic can obtain (or re-obtain) the proof.
    app.get("/local/boot-proof")
        .header("host", "cv.example.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", "203.0.113.7")
        .await
        .assert_status(404)
        .assert_header("cache-control", "private, no-store")
        .assert_header_missing("set-cookie")
        .assert_dont_see(&digest);
    app.get("/admin/login")
        .await
        .assert_status(400)
        .assert_header("cache-control", "private, no-store");
    app.post("/local/session")
        .json(json!({"ticket": "bogus"}))
        .await
        .assert_status(400)
        .assert_header("cache-control", "private, no-store");
    app.assert_database_count("sessions", 0).await;
    Ok(())
}

#[laravel::test(app = server_app_without_nonce)]
async fn server_proof_requires_active_boot_nonce(app: Application) -> laravel::Result<()> {
    let dir = app::config::services::local_config_dir().unwrap();
    let generation = dir.join("generations").join(GENERATION);
    std::fs::create_dir_all(&generation).unwrap();
    std::fs::write(dir.join("active-generation"), GENERATION).unwrap();

    app.get("/local/boot-proof")
        .await
        .assert_status(404)
        .assert_header("cache-control", "no-store");
    app.get("/admin/login")
        .await
        .assert_status(503)
        .assert_header("cache-control", "private, no-store");
    app.assert_database_count("sessions", 0).await;
    Ok(())
}

#[laravel::test(app = supervised_app)]
async fn provisional_and_draining_web_reject_concurrent_admissions(app: Application) -> laravel::Result<()> {
    let dir = app::config::services::local_config_dir().unwrap();
    let generation = dir.join("generations").join(GENERATION);
    std::fs::create_dir_all(&generation).unwrap();
    std::fs::write(dir.join("active-generation"), GENERATION).unwrap();
    let marker = generation.join("active-attempt");
    let _owner = owner(false).await?;
    let ticket = ticket_for(Destination::Dashboard);
    app.get("/local/boot-proof").await.assert_ok();
    let (a, b) = tokio::join!(redeem(&app, &ticket), app.get("/admin/login"));
    a.assert_status(503).assert_header("cache-control", "no-store");
    b.assert_status(503).assert_header("cache-control", "no-store");
    std::fs::write(&marker, "0").unwrap();
    redeem(&app, &ticket)
        .await
        .assert_status(503)
        .assert_header("cache-control", "no-store");
    app.assert_database_count("sessions", 0).await;
    std::fs::write(&marker, "1").unwrap();
    redeem(&app, &ticket).await.assert_ok();
    std::fs::remove_file(marker).unwrap();
    app.get("/admin/login")
        .await
        .assert_status(503)
        .assert_header("cache-control", "no-store");
    Ok(())
}

#[laravel::test(app = supervised_app)]
async fn revoked_attempt_releases_queued_job_without_running_it(app: Application) -> laravel::Result<()> {
    use laravel::model::create;
    use laravel::testing::RunsJobs;
    use laravel::time::ToSpan;

    let dir = app::config::services::local_config_dir().unwrap();
    let generation = dir.join("generations").join(GENERATION);
    std::fs::create_dir_all(&generation).unwrap();
    std::fs::write(dir.join("active-generation"), GENERATION).unwrap();
    let user = owner(false).await?;
    let source = create!(app::models::ScanSource {
        user_id: user.id,
        url: "http://127.0.0.1:1/feed",
        enabled: true,
    })
    .await?;
    let job = || app::jobs::FetchScanSource {
        scan_source_id: source.id,
        force_favicon: false,
        scheduled: false,
        ai_revision: None,
        claim_token: None,
    };

    // Attempt marker revoked (drain): the job is released back to the
    // queue unstarted — handle never runs, so no source writes occur.
    app.job(job()).await.assert_released_after(2.seconds());
    let source = app::models::ScanSource::find_or_fail(source.id).await?;
    assert!(
        source.last_error.is_none() && source.last_fetched_at.is_none(),
        "revoked attempt must not run the job"
    );

    // Attempt published: the same job runs (loopback port refuses, and
    // the failure is recorded on the source).
    std::fs::write(generation.join("active-attempt"), "1").unwrap();
    app.job(job()).await.assert_succeeded();
    let source = app::models::ScanSource::find_or_fail(source.id).await?;
    assert!(
        source.last_error.is_some(),
        "admitted job runs and records its fetch failure"
    );
    Ok(())
}

async fn workspace(user_id: u64, password_enabled: bool) -> laravel::Result<()> {
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, {password_enabled}, 0, 'welcome', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(())
}

async fn owner(password_enabled: bool) -> laravel::Result<User> {
    let owner = User::factory().admin().create().await?;
    workspace(owner.id, password_enabled).await?;
    Ok(owner)
}

async fn set_step(step: &str) -> laravel::Result<()> {
    let now = laravel::now();
    db::query!("UPDATE local_workspaces SET onboarding_step = {step}, updated_at = {now} WHERE id = 1")
        .update()
        .await?;
    Ok(())
}

fn ticket_for(target: Destination) -> String {
    let binding = laravel::config();
    let paths = binding.section::<app::config::services::RuntimePaths>();
    let dir = paths
        .standalone_config_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(config_dir);
    let generation = paths
        .standalone_generation
        .as_deref()
        .filter(|generation| !generation.is_empty())
        .unwrap_or(GENERATION);
    let url = issue_at(&dir, AUTHORITY, target, generation).expect("issue ticket");
    assert_eq!(url.path(), "/local/launch");
    assert!(url.query().is_none(), "ticket must never travel in the query string");
    url.fragment().expect("fragment ticket").to_owned()
}

fn redeem(app: &Application, ticket: &str) -> laravel::testing::TestRequest {
    app.post("/local/session")
        .header("origin", ORIGIN)
        .json(json!({ "ticket": ticket }))
}

fn csrf_token(html: &str) -> String {
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("csrf meta") + marker.len();
    html[start..].split('"').next().expect("csrf token value").to_owned()
}

async fn current_epoch() -> i64 {
    db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
        .scalar()
        .await
        .expect("epoch")
        .expect("workspace")
}

async fn password_enabled() -> bool {
    db::query!("SELECT password_enabled FROM local_workspaces WHERE id = 1")
        .scalar()
        .await
        .expect("flag")
        .expect("workspace")
}

async fn password_login(app: &Application, _user: &User, password: &str) -> laravel::testing::TestResponse {
    app.post("/admin/login")
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", password)])
        .await
}

fn session_cookie(response: &laravel::testing::TestResponse) -> String {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|cookie| cookie.starts_with("cv_local_testfixture="))
        .expect("installation session cookie")
        .to_owned()
}

#[laravel::test(app = local_app)]
async fn ticket_is_single_use(app: Application) -> laravel::Result<()> {
    let owner = owner(false).await?;
    let launch_request_uri = "/local/launch";
    let raw_ticket = ticket_for(Destination::Dashboard);
    assert!(!launch_request_uri.contains(&raw_ticket));

    let launch = app.get("/local/launch").await;
    launch
        .assert_ok()
        .assert_header_contains("cache-control", "no-store")
        .assert_header("referrer-policy", "no-referrer")
        .assert_header_contains("content-security-policy", "frame-ancestors 'none'")
        .assert_see("name=\"csrf-token\"")
        .assert_dont_see(&raw_ticket);
    let token = csrf_token(&launch.text());

    let first = redeem(&app, &raw_ticket)
        .with_cookies_from(&launch)
        .header("x-csrf-token", &token)
        .header("sec-fetch-site", "cross-site")
        .await;
    // The seeded baseline profile already exists, so even at the
    // welcome checkpoint the Dashboard destination is the dashboard.
    first
        .assert_ok()
        .assert_json_path("to", "/admin")
        .assert_authenticated_as(&owner);

    let cookie = session_cookie(&first);
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Strict"), "{cookie}");
    assert!(!cookie.contains("Expires="), "{cookie}");
    assert!(!cookie.contains("Max-Age="), "{cookie}");

    // The ticket is burned: a second redemption from a fresh guest session fails.
    let second_launch = app.get("/local/launch").await;
    second_launch.assert_ok();
    redeem(&app, &raw_ticket)
        .with_cookies_from(&second_launch)
        .await
        .assert_status(403)
        .assert_guest();

    // Session rotation: the pre-login cookie no longer authenticates.
    app.get("/admin")
        .with_cookies_from(&launch)
        .await
        .assert_redirect_to("/admin/login");
    app.get("/admin").with_cookies_from(&first).await.assert_ok();

    Ok(())
}

#[laravel::test(app = local_app)]
async fn bad_host_or_origin_cannot_redeem(app: Application) -> laravel::Result<()> {
    owner(false).await?;

    let ticket = ticket_for(Destination::Dashboard);
    redeem(&app, &ticket)
        .header("host", "evil.example:7000")
        .await
        .assert_status(400)
        .assert_guest();
    // Rejected before consumption: the same ticket still works from the real authority.
    redeem(&app, &ticket).await.assert_ok();

    let ticket = ticket_for(Destination::Cv);
    app.post("/local/session")
        .header("origin", "https://evil.example")
        .json(json!({ "ticket": ticket }))
        .await
        .assert_status(403)
        .assert_guest();
    app.post("/local/session")
        .json(json!({ "ticket": ticket }))
        .await
        .assert_status(403)
        .assert_guest();
    // Forwarded headers carry no authority locally (no proxy is trusted,
    // so the kernel strips them): they can neither override the real
    // Host nor rescue a bad one.
    let forwarded_ticket = ticket_for(Destination::Cv);
    app.post("/local/session")
        .header("host", "evil.example:7000")
        .header("x-forwarded-host", AUTHORITY)
        .header("origin", ORIGIN)
        .json(json!({ "ticket": forwarded_ticket }))
        .await
        .assert_status(400)
        .assert_guest();
    redeem(&app, &ticket).await.assert_ok().assert_json_path("to", "/");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn public_cv_is_hosted_only(app: Application) -> laravel::Result<()> {
    let owner = owner(false).await?;
    let other = User::factory().create().await?;

    app.get("/").await.assert_redirect_to("/admin/login");
    app.get("/cv.pdf").await.assert_redirect_to("/admin/login");
    app.get("/intro.mp3").await.assert_redirect_to("/admin/login");
    app.get("/intro.mp4").await.assert_redirect_to("/admin/login");

    app.get("/").acting_as(&owner).await.assert_ok();
    app.get("/cv.pdf").acting_as(&owner).await.assert_ok();
    app.get("/").acting_as(&other).await.assert_status(403);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn anonymous_browser_cannot_mint_access(app: Application) -> laravel::Result<()> {
    owner(false).await?;

    let launch = app.get("/local/launch").await;
    launch.assert_ok();
    app.get("/admin")
        .with_cookies_from(&launch)
        .await
        .assert_redirect_to("/admin/login");

    redeem(&app, "bogus-ticket-value")
        .await
        .assert_status(403)
        .assert_guest();
    app.get("/").await.assert_redirect_to("/admin/login");

    app.post("/local/session")
        .header("origin", ORIGIN)
        .json(json!({}))
        .await
        .assert_invalid(&["ticket"]);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn password_protected_exchange_is_refused(app: Application) -> laravel::Result<()> {
    owner(true).await?;
    let ticket = ticket_for(Destination::Dashboard);

    redeem(&app, &ticket).await.assert_status(403).assert_guest();

    let enabled = false;
    db::query!("UPDATE local_workspaces SET password_enabled = {enabled} WHERE id = 1")
        .update()
        .await?;

    // The refused exchange consumed the ticket: it cannot be replayed after disabling.
    redeem(&app, &ticket).await.assert_status(403).assert_guest();

    Ok(())
}

#[laravel::test(app = local_app)]
async fn redemption_is_rate_limited(app: Application) -> laravel::Result<()> {
    owner(false).await?;

    for _ in 0..5 {
        redeem(&app, "bogus-ticket-value").await.assert_status(403);
    }

    redeem(&app, "bogus-ticket-value").await.assert_too_many_requests();

    Ok(())
}

#[laravel::test(app = local_app)]
async fn destinations_are_fixed_paths(app: Application) -> laravel::Result<()> {
    owner(false).await?;
    // Fresh-user state: the seeded baseline CV would count as an
    // existing profile, so clear it before asserting destinations.
    db::query!("DELETE FROM cvs").delete().await?;

    for (destination, to) in [
        (Destination::Dashboard, "/admin/onboarding"),
        (Destination::Cv, "/"),
        (Destination::Settings, "/admin/settings"),
    ] {
        let ticket = ticket_for(destination);
        redeem(&app, &ticket).await.assert_ok().assert_json_path("to", to);
    }

    Ok(())
}

#[laravel::test(app = local_app)]
async fn dashboard_ticket_with_active_cv_skips_onboarding(app: Application) -> laravel::Result<()> {
    // Welcome checkpoint but a profile already exists (seeded baseline):
    // relaunch lands on the dashboard, not back in the wizard.
    owner(false).await?;

    let ticket = ticket_for(Destination::Dashboard);
    redeem(&app, &ticket).await.assert_ok().assert_json_path("to", "/admin");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn dashboard_ticket_landing_matrix(app: Application) -> laravel::Result<()> {
    // Unified rule: complete OR any active CV lands on the dashboard;
    // incomplete with no active CV resumes the wizard checkpoint.
    owner(false).await?;

    // Phase 1: the seeded baseline CV is active, so every step —
    // including mid-wizard checkpoints — lands on the dashboard.
    for step in ["welcome", "profile", "ai", "browser", "preferences", "complete"] {
        set_step(step).await?;
        let ticket = ticket_for(Destination::Dashboard);
        redeem(&app, &ticket).await.assert_ok().assert_json_path("to", "/admin");
    }

    // Phase 2: no active CV — incomplete steps resume the wizard,
    // complete still lands on the dashboard.
    db::query!("DELETE FROM cvs").delete().await?;
    for step in ["welcome", "profile", "ai", "browser", "preferences"] {
        set_step(step).await?;
        let ticket = ticket_for(Destination::Dashboard);
        redeem(&app, &ticket)
            .await
            .assert_ok()
            .assert_json_path("to", "/admin/onboarding");
    }
    set_step("complete").await?;
    let ticket = ticket_for(Destination::Dashboard);
    redeem(&app, &ticket).await.assert_ok().assert_json_path("to", "/admin");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn standalone_root_without_active_cv_redirects_by_step(app: Application) -> laravel::Result<()> {
    let owner = owner(false).await?;
    db::query!("DELETE FROM cvs").delete().await?;

    app.get("/")
        .acting_as(&owner)
        .await
        .assert_redirect_to("/admin/onboarding");

    let now = laravel::now();
    db::query!("UPDATE local_workspaces SET onboarding_step = 'complete', updated_at = {now} WHERE id = 1")
        .update()
        .await?;
    app.get("/").acting_as(&owner).await.assert_redirect_to("/admin");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn standalone_password_only_login(app: Application) -> laravel::Result<()> {
    let owner = owner(true).await?;

    // Wrong password: rejected on the password field, still a guest.
    app.post("/admin/login")
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", "not-the-password")])
        .await
        .assert_invalid(&["password"])
        .assert_guest();

    // Correct password alone (no email field) signs the owner in.
    app.post("/admin/login")
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", "password")])
        .await
        .assert_redirect_to("/admin")
        .assert_authenticated_as(&owner);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn standalone_password_login_lands_by_workspace_rule(app: Application) -> laravel::Result<()> {
    let owner = owner(true).await?;

    // Incomplete at a mid-wizard checkpoint but with an active CV
    // (the seeded baseline): straight to the dashboard.
    set_step("profile").await?;
    password_login(&app, &owner, "password")
        .await
        .assert_redirect_to("/admin")
        .assert_authenticated_as(&owner);

    // Incomplete with no active CV: the wizard checkpoint.
    db::query!("DELETE FROM cvs").delete().await?;
    set_step("ai").await?;
    password_login(&app, &owner, "password")
        .await
        .assert_redirect_to("/admin/onboarding");

    // Complete with no active CV: the dashboard.
    set_step("complete").await?;
    password_login(&app, &owner, "password")
        .await
        .assert_redirect_to("/admin");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn standalone_password_login_preserves_intended_destination(app: Application) -> laravel::Result<()> {
    let owner = owner(true).await?;
    // The fallback default would be the wizard (incomplete, no
    // active CV) — but a deep link captured while logged out wins.
    db::query!("DELETE FROM cvs").delete().await?;

    let guest = app.get("/admin/settings").await;
    guest.assert_redirect_to("/admin/login");

    app.post("/admin/login")
        .header("origin", ORIGIN)
        .with_cookies_from(&guest)
        .from("/admin/login")
        .form([("password", "password")])
        .await
        .assert_redirect_to("/admin/settings")
        .assert_authenticated_as(&owner);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn standalone_password_login_refused_while_protection_off(app: Application) -> laravel::Result<()> {
    owner(false).await?;

    app.post("/admin/login")
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", "password")])
        .await
        .assert_invalid(&["password"])
        .assert_guest();

    Ok(())
}

#[laravel::test(app = local_app)]
async fn enabled_password_rejects_handoff(app: Application) -> laravel::Result<()> {
    let owner = owner(false).await?;
    let old_epoch = current_epoch().await;

    // Enter through a ticket while protection is off, then enable it.
    let ticket = ticket_for(Destination::Dashboard);
    let entered = redeem(&app, &ticket).await;
    entered.assert_ok();
    let enabled = app
        .put("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([
            ("password", "password-canary-123"),
            ("password_confirmation", "password-canary-123"),
        ])
        .await;
    enabled.assert_redirect();
    assert!(password_enabled().await);
    let new_epoch = current_epoch().await;
    assert!(new_epoch > old_epoch);

    // The enabling tab stays signed in (on the rotated session cookie
    // the PUT response issued), and its page never carries the canary.
    let page = app.get("/admin").with_cookies_from(&enabled).await;
    page.assert_ok();
    assert!(!page.text().contains("password-canary"));

    // A fresh launch ticket cannot mint a session once protection is on,
    // and the refused exchange burns the ticket.
    let fresh = ticket_for(Destination::Dashboard);
    redeem(&app, &fresh).await.assert_status(403).assert_guest();
    redeem(&app, &fresh).await.assert_status(403).assert_guest();

    // The login page advertises password mode without leaking the secret.
    let login = app.get("/admin/login").await;
    login
        .assert_ok()
        .assert_inertia()
        .component("admin/Login")
        .equals("local_password", true);
    assert!(!login.text().contains("password-canary"));

    // Password login works, and a second launch may reuse that valid
    // browser session until it is locked.
    let logged_in = password_login(&app, &owner, "password-canary-123").await;
    logged_in.assert_redirect_to("/admin").assert_authenticated_as(&owner);
    let second = ticket_for(Destination::Cv);
    app.post("/local/session")
        .header("origin", ORIGIN)
        .with_cookies_from(&logged_in)
        .json(json!({ "ticket": second }))
        .await
        .assert_ok()
        .assert_json_path("to", "/");

    // Failed ticket attempts are throttled per owner/IP: the sixth fails soft.
    // (The successful reuse above cleared the earlier refused attempts.)
    for _ in 0..5 {
        redeem(&app, "bogus-ticket-value").await.assert_status(403);
    }
    let failed_attempt_six = redeem(&app, "bogus-ticket-value").await;
    failed_attempt_six.assert_too_many_requests();

    Ok(())
}

#[laravel::test(app = local_app)]
async fn disable_requires_current_password(app: Application) -> laravel::Result<()> {
    let owner = owner(true).await?;
    let old_epoch = current_epoch().await;
    let logged_in = password_login(&app, &owner, "password").await;
    logged_in.assert_redirect_to("/admin");

    // Changing the password also requires the current one.
    app.put("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&logged_in)
        .form([
            ("current_password", "wrong-password"),
            ("password", "new-password-canary-2"),
            ("password_confirmation", "new-password-canary-2"),
        ])
        .await
        .assert_invalid(&["current_password"]);

    let changed = app
        .put("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&logged_in)
        .form([
            ("current_password", "password"),
            ("password", "new-password-canary-2"),
            ("password_confirmation", "new-password-canary-2"),
        ])
        .await;
    changed.assert_redirect();
    assert!(password_enabled().await);
    assert!(current_epoch().await > old_epoch);
    let page = app.get("/admin").with_cookies_from(&changed).await;
    assert!(!page.text().contains("new-password-canary-2"));

    // Disabling requires the (new) current password.
    app.delete("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&changed)
        .form([("current_password", "password")])
        .await
        .assert_invalid(&["current_password"]);
    app.delete("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&changed)
        .form([("current_password", "")])
        .await
        .assert_invalid(&["current_password"]);
    assert!(password_enabled().await);

    app.delete("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&changed)
        .form([("current_password", "new-password-canary-2")])
        .await
        .assert_redirect();
    assert!(!password_enabled().await);

    // Ordinary login is disabled for the owner while protection is off:
    // the fresh random credential cannot be guessed.
    password_login(&app, &owner, "new-password-canary-2")
        .await
        .assert_redirect_back_with_errors(&["password"]);

    // The ticket handoff is the way back in.
    let ticket = ticket_for(Destination::Dashboard);
    redeem(&app, &ticket).await.assert_ok().assert_authenticated_as(&owner);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn password_must_be_6_to_72_bytes_and_confirmed(app: Application) -> laravel::Result<()> {
    owner(false).await?;
    let entered = redeem(&app, &ticket_for(Destination::Dashboard)).await;
    entered.assert_ok();

    app.put("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("password", "short"), ("password_confirmation", "short")])
        .await
        .assert_invalid(&["password"]);

    let long = "x".repeat(73);
    app.put("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("password", long.as_str()), ("password_confirmation", long.as_str())])
        .await
        .assert_invalid(&["password"]);

    app.put("/admin/settings/password")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([
            ("password", "password-canary-123"),
            ("password_confirmation", "password-canary-999"),
        ])
        .await
        .assert_invalid(&["password"]);

    assert!(!password_enabled().await);

    // The 6-byte floor itself is accepted.
    app.put("/admin/settings/password")
        .header("origin", ORIGIN)
        .from("/admin/settings")
        .with_cookies_from(&entered)
        .form([("password", "sixchr"), ("password_confirmation", "sixchr")])
        .await
        .assert_redirect_back();

    assert!(password_enabled().await);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn logout_revokes_all_tabs_and_tickets(app: Application) -> laravel::Result<()> {
    let owner = owner(true).await?;
    let old_epoch = current_epoch().await;

    let tab_one = password_login(&app, &owner, "password").await;
    tab_one.assert_redirect_to("/admin");
    let tab_two = password_login(&app, &owner, "password").await;
    tab_two.assert_redirect_to("/admin");
    app.get("/admin").with_cookies_from(&tab_two).await.assert_ok();

    app.post("/admin/logout")
        .header("origin", ORIGIN)
        .with_cookies_from(&tab_one)
        .await
        .assert_redirect_to("/admin/login");

    let new_epoch = current_epoch().await;
    assert!(new_epoch > old_epoch);

    // Both the signing-out tab and the sleeping second tab lose access.
    app.get("/admin")
        .with_cookies_from(&tab_one)
        .await
        .assert_redirect_to("/admin/login");
    app.get("/admin")
        .with_cookies_from(&tab_two)
        .await
        .assert_redirect_to("/admin/login");
    app.get("/")
        .with_cookies_from(&tab_two)
        .await
        .assert_redirect_to("/admin/login");

    // The removed manual lock endpoint stays gone; guests still cannot sign out.
    app.post("/admin/lock")
        .header("origin", ORIGIN)
        .with_cookies_from(&tab_one)
        .await
        .assert_status(404);
    app.post("/admin/logout")
        .header("origin", ORIGIN)
        .await
        .assert_redirect_to("/admin/login");

    // With protection off, logout still revokes tabs and outstanding tickets,
    // and a fresh ticket (a relaunch) is the way back in.
    let disabled = false;
    let zero: i64 = 0;
    db::query!("UPDATE local_workspaces SET password_enabled = {disabled}, session_epoch = {zero} WHERE id = 1")
        .update()
        .await?;
    let tab_one = redeem(&app, &ticket_for(Destination::Dashboard)).await;
    tab_one.assert_ok();
    let tab_two = redeem(&app, &ticket_for(Destination::Dashboard)).await;
    tab_two.assert_ok();
    let outstanding = ticket_for(Destination::Cv);

    app.post("/admin/logout")
        .header("origin", ORIGIN)
        .with_cookies_from(&tab_one)
        .await
        .assert_redirect_to("/admin/login");

    redeem(&app, &outstanding).await.assert_status(403).assert_guest();
    app.get("/admin")
        .with_cookies_from(&tab_two)
        .await
        .assert_redirect_to("/admin/login");
    redeem(&app, &ticket_for(Destination::Dashboard))
        .await
        .assert_ok()
        .assert_authenticated_as(&owner);

    Ok(())
}

fn local_lesson_content(solution: &str) -> app::services::knowledge::handbook::Content {
    app::services::knowledge::handbook::Content::Lesson(app::services::knowledge::handbook::Lesson {
        explanation: "Local lesson explanation.".into(),
        examples: vec![app::services::knowledge::handbook::Example {
            explanation: "Local example.".into(),
            code: None,
        }],
        exercise: "Local exercise.".into(),
        solution: solution.into(),
    })
}

fn local_lesson_form(
    topic_id: i64,
    title: &str,
    objective: Option<&str>,
    revision: Option<i64>,
    solution: &str,
) -> std::collections::HashMap<String, String> {
    let mut form = std::collections::HashMap::new();
    form.insert("topic_id".to_string(), topic_id.to_string());
    form.insert("title".to_string(), title.to_string());
    if let Some(objective) = objective {
        form.insert("objective".to_string(), objective.to_string());
    }
    if let Some(revision) = revision {
        form.insert("revision".to_string(), revision.to_string());
    }
    form.insert(
        "vault_lesson[explanation]".to_string(),
        "Local explanation.".to_string(),
    );
    form.insert(
        "vault_lesson[examples][0][explanation]".to_string(),
        "Local example.".to_string(),
    );
    form.insert(
        "vault_lesson[examples][0][code]".to_string(),
        "    let x = 1;\n".to_string(),
    );
    form.insert("vault_lesson[exercise]".to_string(), "Local exercise.".to_string());
    form.insert("vault_lesson[solution]".to_string(), solution.to_string());
    form
}

#[laravel::test(app = local_app)]
async fn knowledge_review_locked_workspace(app: Application) -> laravel::Result<()> {
    let _owner = owner(false).await?;
    let infrastructure = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Infrastructure"))
        .await?
        .expect("seeded Infrastructure category");
    let suggestion = create!(KnowledgeTopic {
        name: "Kube",
        category_id: infrastructure.id,
        status: TopicStatus::Pending,
    })
    .await?;
    let before_status = suggestion.status;
    let local_subject = create!(KnowledgeTopic {
        name: "Local Locked Subject",
        category_id: infrastructure.id,
        status: TopicStatus::Accepted,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "local locked subject",
        topic_id: local_subject.id,
        spelling: "Local Locked Subject",
    })
    .await?;
    let dismissed = create!(KnowledgeTopic {
        name: "Local Dismissed",
        category_id: infrastructure.id,
        status: TopicStatus::Dismissed,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "local dismissed",
        topic_id: dismissed.id,
        spelling: "Local Dismissed",
    })
    .await?;
    let archived_subject = create!(KnowledgeTopic {
        name: "Local Archived Subject",
        category_id: infrastructure.id,
        status: TopicStatus::Accepted,
        archived_at: Some(laravel::now()),
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "local archived subject",
        topic_id: archived_subject.id,
        spelling: "Local Archived Subject",
    })
    .await?;
    let local_lesson = create!(KnowledgeChapter {
        topic_id: local_subject.id,
        kind: ChapterKind::Lesson,
        objective: "Local active lesson",
        objective_key: app::services::knowledge::key("Local active lesson"),
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(local_lesson_content("LOCAL_ACTIVE_CANARY"))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: Some("Local active lesson".to_string()),
        edited_at: None,
        archived_at: None,
    })
    .await?;
    let archived_lesson = create!(KnowledgeChapter {
        topic_id: local_subject.id,
        kind: ChapterKind::Lesson,
        objective: "Local archived lesson",
        objective_key: app::services::knowledge::key("Local archived lesson"),
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(local_lesson_content("LOCAL_ARCHIVED_CANARY"))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: Some("Local archived lesson".to_string()),
        edited_at: None,
        archived_at: Some(laravel::now()),
    })
    .await?;

    let entered = redeem(&app, &ticket_for(Destination::Dashboard)).await;
    entered.assert_ok();
    app.get("/admin/knowledge-vault/settings?section=categories")
        .with_cookies_from(&entered)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("section", "categories");
    app.get("/admin/knowledge-vault/settings?section=subjects")
        .with_cookies_from(&entered)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("section", "subjects");
    app.get("/admin/knowledge-vault/settings?section=archive")
        .with_cookies_from(&entered)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("section", "archive");

    let revision: i64 = db::query!("SELECT revision FROM knowledge_catalog_state WHERE id = 1")
        .scalar()
        .await?
        .unwrap_or_default();
    app.post("/admin/knowledge-vault/categories")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .json(json!({"name": "Local Empty", "make_fallback": false, "revision": revision}))
        .await
        .assert_redirect();
    let local_category = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Local Empty"))
        .await?
        .expect("local category");
    let revision = revision + 1;

    let reindex_before: (i64, i64, Option<i64>, Option<i64>, i64) = db::table("knowledge_catalog_state")
        .filter(db::col("id").eq(1))
        .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
        .first()
        .await?
        .expect("catalog state");
    app.post("/admin/knowledge-vault/reindexes")
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"revision": revision}))
        .await
        .assert_status(403);
    assert_eq!(
        db::table("knowledge_catalog_state")
            .filter(db::col("id").eq(1))
            .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
            .first::<(i64, i64, Option<i64>, Option<i64>, i64)>()
            .await?,
        Some(reindex_before)
    );
    app.patch("/admin/knowledge-vault/reindexes/1")
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"after_id": 0}))
        .await
        .assert_status(403);
    assert_eq!(
        db::table("knowledge_catalog_state")
            .filter(db::col("id").eq(1))
            .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
            .first::<(i64, i64, Option<i64>, Option<i64>, i64)>()
            .await?,
        Some(reindex_before)
    );
    app.post("/admin/knowledge-vault/reindexes")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    let reindex_started: (i64, i64, Option<i64>, Option<i64>, i64) = db::table("knowledge_catalog_state")
        .filter(db::col("id").eq(1))
        .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
        .first()
        .await?
        .expect("catalog state");
    let reindex_run = reindex_started.0;
    assert_eq!(reindex_started.0, reindex_before.0 + 1);
    assert_eq!(reindex_started.1, 0);
    assert_eq!(reindex_started.2, None);
    assert_eq!(reindex_started.3, Some(revision));
    assert_eq!(reindex_started.4, revision);
    app.patch(format!("/admin/knowledge-vault/reindexes/{reindex_run}"))
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"after_id": 0}))
        .await
        .assert_status(403);
    assert_eq!(
        db::table("knowledge_catalog_state")
            .filter(db::col("id").eq(1))
            .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
            .first::<(i64, i64, Option<i64>, Option<i64>, i64)>()
            .await?,
        Some(reindex_started)
    );

    app.post("/admin/knowledge-vault/categories")
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"name": "Evil Origin", "make_fallback": false, "revision": revision}))
        .await
        .assert_status(403);
    assert!(
        KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Evil Origin"))
            .await?
            .is_none()
    );
    let subject_url = format!("/admin/knowledge-vault/subjects/{}", local_subject.id);
    let reclaim_url = format!("/admin/knowledge-vault/reclaims/{}", dismissed.id);
    app.post("/admin/knowledge-vault/subjects")
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({
            "name": "Evil Subject",
            "category_id": infrastructure.id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": revision,
        }))
        .await
        .assert_status(403);
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Evil Subject"))
            .await?
            .is_none()
    );
    app.patch(&subject_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({
            "name": "Evil Rename",
            "category_id": infrastructure.id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": revision,
        }))
        .await
        .assert_status(403);
    assert_eq!(
        KnowledgeTopic::find_or_fail(local_subject.id).await?.name,
        "Local Locked Subject"
    );
    app.post(&reclaim_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"target_id": null, "revision": revision}))
        .await
        .assert_status(403);
    assert_eq!(
        KnowledgeTopic::find_or_fail(dismissed.id).await?.status,
        TopicStatus::Dismissed
    );
    let archive_subject_url = format!("/admin/knowledge-vault/archives/subject/{}", local_subject.id);
    let restore_subject_url = format!("/admin/knowledge-vault/archives/subject/{}", archived_subject.id);
    let archive_chapter_url = format!("/admin/knowledge-vault/archives/chapter/{}", local_lesson.id);
    let restore_chapter_url = format!("/admin/knowledge-vault/archives/chapter/{}", archived_lesson.id);
    app.post(&archive_subject_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"revision": revision}))
        .await
        .assert_status(403);
    assert!(
        KnowledgeTopic::find_or_fail(local_subject.id)
            .await?
            .archived_at
            .is_none()
    );
    app.patch(&restore_subject_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"revision": revision}))
        .await
        .assert_status(403);
    assert!(
        KnowledgeTopic::find_or_fail(archived_subject.id)
            .await?
            .archived_at
            .is_some()
    );
    app.delete(&restore_subject_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({
            "revision": revision,
            "confirmed": true,
            "impact": {"aliases": 1, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 0},
        }))
        .await
        .assert_status(403);
    assert!(KnowledgeTopic::find(archived_subject.id).await?.is_some());
    app.post(&archive_chapter_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"revision": 1}))
        .await
        .assert_status(403);
    assert!(
        KnowledgeChapter::find_or_fail(local_lesson.id)
            .await?
            .archived_at
            .is_none()
    );
    app.patch(&restore_chapter_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"revision": 1}))
        .await
        .assert_status(403);
    assert!(
        KnowledgeChapter::find_or_fail(archived_lesson.id)
            .await?
            .archived_at
            .is_some()
    );
    app.delete(&restore_chapter_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({
            "revision": 1,
            "confirmed": true,
            "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 1},
        }))
        .await
        .assert_status(403);
    assert!(KnowledgeChapter::find(archived_lesson.id).await?.is_some());

    let lesson_create_url = "/admin/knowledge-vault/lessons";
    let lesson_update_url = format!("/admin/knowledge-vault/lessons/{}", local_lesson.id);
    let local_lesson_before = KnowledgeChapter::find_or_fail(local_lesson.id).await?;
    let local_lesson_payload = |title: &str, objective: &str, revision: Option<i64>, solution: &str| {
        let mut payload = json!({
            "topic_id": local_subject.id,
            "title": title,
            "objective": objective,
            "vault_lesson": {
                "explanation": "Local explanation.",
                "examples": [{"explanation": "Local example.", "code": "    let x = 1;\n"}],
                "exercise": "Local exercise.",
                "solution": solution,
            },
        });
        if let Some(revision) = revision {
            payload["revision"] = json!(revision);
        }
        payload
    };
    app.post(lesson_create_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(local_lesson_payload(
            "Local wrong origin",
            "Local wrong origin objective",
            None,
            "WRONG_ORIGIN",
        ))
        .await
        .assert_status(403);
    app.patch(&lesson_update_url)
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(local_lesson_payload(
            "Local wrong origin edit",
            "Local active lesson",
            Some(local_lesson_before.revision),
            "WRONG_ORIGIN_EDIT",
        ))
        .await
        .assert_status(403);
    assert!(
        KnowledgeChapter::first_where(KnowledgeChapter::objective.eq("Local wrong origin objective"))
            .await?
            .is_none()
    );
    let local_lesson_after = KnowledgeChapter::find_or_fail(local_lesson.id).await?;
    assert_eq!(local_lesson_after.title, local_lesson_before.title);
    assert_eq!(local_lesson_after.authorship, local_lesson_before.authorship);
    assert_eq!(local_lesson_after.revision, local_lesson_before.revision);
    assert_eq!(
        local_lesson_after.content.as_ref().map(|content| content.0.clone()),
        local_lesson_before.content.as_ref().map(|content| content.0.clone())
    );

    app.delete("/admin/knowledge-vault/suggestions")
        .header("origin", "https://evil.example")
        .with_cookies_from(&entered)
        .json(json!({"confirmed": true, "snapshot": "0123456789abcdef"}))
        .await
        .assert_status(403);

    let epoch = current_epoch().await + 1;
    db::query!("UPDATE local_workspaces SET session_epoch = {epoch} WHERE id = 1")
        .update()
        .await?;

    app.get("/admin/knowledge-vault/settings?section=categories")
        .with_cookies_from(&entered)
        .await
        .assert_redirect_to("/admin/login");
    let revision_value = revision.to_string();
    app.post("/admin/knowledge-vault/reindexes")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", revision_value.as_str())])
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(
        db::table("knowledge_catalog_state")
            .filter(db::col("id").eq(1))
            .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
            .first::<(i64, i64, Option<i64>, Option<i64>, i64)>()
            .await?,
        Some(reindex_started)
    );
    app.patch(format!("/admin/knowledge-vault/reindexes/{reindex_run}"))
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("after_id", "0")])
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(
        db::table("knowledge_catalog_state")
            .filter(db::col("id").eq(1))
            .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
            .first::<(i64, i64, Option<i64>, Option<i64>, i64)>()
            .await?,
        Some(reindex_started)
    );
    app.post("/admin/knowledge-vault/categories")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([
            ("name", "Locked Category"),
            ("make_fallback", "false"),
            ("revision", revision_value.as_str()),
        ])
        .await
        .assert_redirect_to("/admin/login");
    assert!(
        KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Locked Category"))
            .await?
            .is_none()
    );
    app.patch(format!("/admin/knowledge-vault/categories/{}", local_category.id))
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([
            ("name", "Locked Rename"),
            ("make_fallback", "false"),
            ("revision", revision_value.as_str()),
        ])
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(
        KnowledgeCategory::find_or_fail(local_category.id).await?.name,
        "Local Empty"
    );
    app.delete(format!("/admin/knowledge-vault/categories/{}", local_category.id))
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", revision_value.as_str()), ("confirmed", "true")])
        .await
        .assert_redirect_to("/admin/login");
    assert!(KnowledgeCategory::find(local_category.id).await?.is_some());
    let infrastructure_value = infrastructure.id.to_string();
    app.post("/admin/knowledge-vault/subjects")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([
            ("name", "Locked Subject"),
            ("category_id", infrastructure_value.as_str()),
            ("revision", revision_value.as_str()),
        ])
        .await
        .assert_redirect_to("/admin/login");
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Locked Subject"))
            .await?
            .is_none()
    );
    app.patch(&subject_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([
            ("name", "Locked Rename"),
            ("category_id", infrastructure_value.as_str()),
            ("revision", revision_value.as_str()),
        ])
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(
        KnowledgeTopic::find_or_fail(local_subject.id).await?.name,
        "Local Locked Subject"
    );
    app.post(&reclaim_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("target_id", ""), ("revision", revision_value.as_str())])
        .await
        .assert_redirect_to("/admin/login");
    assert_eq!(
        KnowledgeTopic::find_or_fail(dismissed.id).await?.status,
        TopicStatus::Dismissed
    );
    app.get("/admin/knowledge-vault/settings?section=archive")
        .with_cookies_from(&entered)
        .await
        .assert_redirect_to("/admin/login");
    app.post(&archive_subject_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", revision_value.as_str())])
        .await
        .assert_redirect_to("/admin/login");
    assert!(
        KnowledgeTopic::find_or_fail(local_subject.id)
            .await?
            .archived_at
            .is_none()
    );
    app.patch(&restore_subject_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", revision_value.as_str())])
        .await
        .assert_redirect_to("/admin/login");
    assert!(
        KnowledgeTopic::find_or_fail(archived_subject.id)
            .await?
            .archived_at
            .is_some()
    );
    app.delete(&restore_subject_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", revision_value.as_str()), ("confirmed", "true")])
        .await
        .assert_redirect_to("/admin/login");
    assert!(KnowledgeTopic::find(archived_subject.id).await?.is_some());
    app.post(&archive_chapter_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    assert!(
        KnowledgeChapter::find_or_fail(local_lesson.id)
            .await?
            .archived_at
            .is_none()
    );
    app.patch(&restore_chapter_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    assert!(
        KnowledgeChapter::find_or_fail(archived_lesson.id)
            .await?
            .archived_at
            .is_some()
    );
    app.delete(&restore_chapter_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("revision", "1"), ("confirmed", "true")])
        .await
        .assert_redirect_to("/admin/login");
    assert!(KnowledgeChapter::find(archived_lesson.id).await?.is_some());
    app.post(lesson_create_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form(local_lesson_form(
            local_subject.id,
            "Locked lesson",
            Some("Locked lesson objective"),
            None,
            "LOCKED_CREATE",
        ))
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&lesson_update_url)
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form(local_lesson_form(
            local_subject.id,
            "Locked lesson edit",
            Some("Local active lesson"),
            Some(local_lesson_before.revision),
            "LOCKED_EDIT",
        ))
        .await
        .assert_redirect_to("/admin/login");
    assert!(
        KnowledgeChapter::first_where(KnowledgeChapter::objective.eq("Locked lesson objective"))
            .await?
            .is_none()
    );
    let locked_lesson = KnowledgeChapter::find_or_fail(local_lesson.id).await?;
    assert_eq!(locked_lesson.title, local_lesson_before.title);
    assert_eq!(locked_lesson.revision, local_lesson_before.revision);
    assert_eq!(
        locked_lesson.content.as_ref().map(|content| content.0.clone()),
        local_lesson_before.content.as_ref().map(|content| content.0.clone())
    );

    app.delete("/admin/knowledge-vault/suggestions")
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .form([("confirmed", "true"), ("snapshot", "0123456789abcdef")])
        .await
        .assert_redirect_to("/admin/login");

    app.patch(format!("/admin/knowledge-vault/suggestions/{}", suggestion.id))
        .header("origin", ORIGIN)
        .with_cookies_from(&entered)
        .from("/admin/knowledge-vault/suggestions")
        .form([("action", "dismiss")])
        .await
        .assert_redirect_to("/admin/login");

    let after = KnowledgeTopic::find_or_fail(suggestion.id).await?;
    let after_status = after.status;
    assert_eq!(after_status, before_status);
    assert_eq!(after_status, TopicStatus::Pending);
    Ok(())
}
