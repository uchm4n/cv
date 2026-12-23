#[cfg(feature = "standalone")]
use app::models::LocalSession;
use app::models::User;
#[cfg(feature = "standalone")]
use laravel::db;
#[cfg(feature = "standalone")]
use laravel::model::update;
use laravel::testing::prelude::*;
#[cfg(feature = "standalone")]
use laravel::testing::{TestRequest, TestResponse};
use serde_json::json;

fn reverb_app() -> Application {
    app::testing::configure()
        .with_env("APP_URL", "http://127.0.0.1:7000")
        .with_env("BROADCAST_CONNECTION", "reverb")
        .with_env("REVERB_APP_ID", "test-app")
        .with_env("REVERB_APP_KEY", "test-key")
        .with_env("REVERB_APP_SECRET", "test-secret")
        .with_env("REVERB_HOST", "127.0.0.1")
        .with_env("REVERB_PORT", "7012")
        .with_env("REVERB_SCHEME", "http")
        .create()
}

/// Standalone only: the root view carries the public Reverb fields (key,
/// host, port, scheme) as escaped metas for the runtime Echo config, and
/// never the app secret. Hosted builds share empty values and keep the
/// regular `VITE_*` Echo defaults.
#[cfg(feature = "standalone")]
#[laravel::test(app = reverb_app)]
async fn runtime_reverb_fields_reach_the_root_view_without_the_secret(app: Application) {
    app.get("/admin/login")
        .await
        .assert_ok()
        .assert_see("name=\"cv-reverb-key\" content=\"test-key\"")
        .assert_see("name=\"cv-reverb-host\" content=\"127.0.0.1\"")
        .assert_see("name=\"cv-reverb-port\" content=\"7012\"")
        .assert_see("name=\"cv-reverb-scheme\" content=\"http\"")
        .assert_dont_see("test-secret");
}

/// Under the standalone feature the local-owner guard only lets the
/// workspace owner act, so own-channel fixtures register their user.
#[cfg(feature = "standalone")]
async fn register_local_owner(user: &User) -> laravel::Result<()> {
    let user_id = user.id;
    let now = laravel::now();
    laravel::db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, false, 0, 'welcome', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(())
}

#[laravel::test(app = reverb_app)]
async fn a_user_can_subscribe_to_their_own_scan_runs(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    #[cfg(feature = "standalone")]
    register_local_owner(&user).await?;

    app.post("/broadcasting/auth")
        .acting_as(&user)
        .header("origin", "http://127.0.0.1:7000")
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-scan-runs.{}", user.id),
        }))
        .await
        .assert_ok();

    Ok(())
}

#[laravel::test(app = reverb_app)]
async fn a_user_cannot_subscribe_to_another_users_scan_runs(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;

    app.post("/broadcasting/auth")
        .acting_as(&user)
        .header("origin", "http://127.0.0.1:7000")
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-scan-runs.{}", other.id),
        }))
        .await
        .assert_status(403);

    Ok(())
}

#[laravel::test(app = reverb_app)]
async fn a_user_can_subscribe_to_their_own_apply_runs(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    #[cfg(feature = "standalone")]
    register_local_owner(&user).await?;

    app.post("/broadcasting/auth")
        .acting_as(&user)
        .header("origin", "http://127.0.0.1:7000")
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-apply-runs.{}", user.id),
        }))
        .await
        .assert_ok();

    Ok(())
}

#[laravel::test(app = reverb_app)]
async fn a_user_cannot_subscribe_to_another_users_apply_runs(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;

    app.post("/broadcasting/auth")
        .acting_as(&user)
        .header("origin", "http://127.0.0.1:7000")
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-apply-runs.{}", other.id),
        }))
        .await
        .assert_status(403);

    Ok(())
}

#[laravel::test(app = reverb_app)]
async fn a_user_can_subscribe_to_their_own_assistant(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    #[cfg(feature = "standalone")]
    register_local_owner(&user).await?;

    app.post("/broadcasting/auth")
        .acting_as(&user)
        .header("origin", "http://127.0.0.1:7000")
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-assistant.{}", user.id),
        }))
        .await
        .assert_ok();

    Ok(())
}

#[cfg(feature = "standalone")]
fn standalone_lock_config_dir() -> std::path::PathBuf {
    use std::sync::OnceLock;

    static CONFIG: OnceLock<std::path::PathBuf> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!(
                "cv-realtime-lock-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or_default()
            ));
            std::fs::create_dir_all(&dir).expect("realtime lock fixture config dir");
            dir
        })
        .clone()
}

#[cfg(feature = "standalone")]
fn standalone_lock_app() -> Application {
    app::testing::configure()
        .with_env("APP_URL", "http://127.0.0.1:7000")
        .with_env(
            "STANDALONE_CONFIG_DIR",
            standalone_lock_config_dir().to_string_lossy().into_owned(),
        )
        .with_env("STANDALONE_GENERATION", "test-generation-0001")
        .with_env("SESSION_COOKIE", "cv_local_testfixture")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("BROADCAST_CONNECTION", "reverb")
        .with_env("REVERB_APP_ID", "test-app")
        .with_env("REVERB_APP_KEY", "test-key")
        .with_env("REVERB_APP_SECRET", "test-secret")
        .with_env("REVERB_HOST", "127.0.0.1")
        .with_env("REVERB_PORT", "7012")
        .with_env("REVERB_SCHEME", "http")
        .create()
}

/// Standalone lock: the pre-lock session may subscribe, the lock
/// broadcast carries only a non-sensitive instruction, the old session
/// cannot re-authenticate afterwards, and access resumes only after a
/// fresh password login.
#[cfg(feature = "standalone")]
#[laravel::test(app = standalone_lock_app)]
async fn old_websocket_stops_receiving(app: Application) -> laravel::Result<()> {
    use laravel::broadcast;
    use laravel::db;

    let owner = User::factory().admin().create().await?;
    let owner_id = owner.id;
    let enabled = true;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {owner_id}, {enabled}, 0, 'welcome', {now}, {now})"
    )
    .insert()
    .await?;
    let old_epoch: i64 = db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?
        .expect("workspace");

    let broadcasts = broadcast::fake();

    let logged_in = app
        .post("/admin/login")
        .header("origin", "http://127.0.0.1:7000")
        .form([("password", "password")])
        .await;
    logged_in.assert_redirect_to("/admin");

    // A private frame flows before the lock (the fake is really recording).
    broadcast::private(format!("scan-runs.{}", owner.id))
        .send_now("ScanRunStream", json!({ "type": "started" }))
        .await?;
    assert_eq!(broadcasts.broadcast_named("ScanRunStream").len(), 1);

    // The pre-lock session may subscribe to its private channel.
    app.post("/broadcasting/auth")
        .header("origin", "http://127.0.0.1:7000")
        .with_cookies_from(&logged_in)
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-scan-runs.{}", owner.id),
        }))
        .await
        .assert_ok();

    app.post("/admin/logout")
        .header("origin", "http://127.0.0.1:7000")
        .with_cookies_from(&logged_in)
        .await
        .assert_redirect_to("/admin/login");

    let new_epoch: i64 = db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?
        .expect("workspace");
    assert!(new_epoch > old_epoch);

    // The lock instruction is non-sensitive and reaches every private channel.
    let locks = broadcasts.broadcast_named("LocalLock");
    assert_eq!(locks.len(), 3);
    for record in &locks {
        assert_eq!(record.payload, json!({ "locked": true }));
    }

    // The old session cannot re-authenticate: no delivery path remains.
    let reauth = app
        .post("/broadcasting/auth")
        .header("origin", "http://127.0.0.1:7000")
        .with_cookies_from(&logged_in)
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-scan-runs.{}", owner.id),
        }))
        .await;
    reauth.assert_status(403);
    let frames_after_lock = broadcasts
        .broadcast_named("ScanRunStream")
        .iter()
        .filter(|record| record.payload != json!({ "type": "started" }))
        .count();
    let private_frames_after_lock = frames_after_lock;
    assert_eq!(private_frames_after_lock, 0);

    // Access resumes only after authentication with the owner password.
    let resumed = app
        .post("/admin/login")
        .header("origin", "http://127.0.0.1:7000")
        .form([("password", "password")])
        .await;
    resumed.assert_redirect_to("/admin");
    app.post("/broadcasting/auth")
        .header("origin", "http://127.0.0.1:7000")
        .with_cookies_from(&resumed)
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-scan-runs.{}", owner.id),
        }))
        .await
        .assert_ok();

    Ok(())
}

#[laravel::test(app = reverb_app)]
async fn a_user_cannot_subscribe_to_another_users_assistant(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;

    app.post("/broadcasting/auth")
        .acting_as(&user)
        .header("origin", "http://127.0.0.1:7000")
        .json(json!({
            "socket_id": "3.97",
            "channel_name": format!("private-assistant.{}", other.id),
        }))
        .await
        .assert_status(403);

    Ok(())
}

#[laravel::test(app = reverb_app)]
async fn non_server_pages_never_share_realtime_audience(app: Application) -> laravel::Result<()> {
    let user = User::factory().admin().create().await?;
    #[cfg(feature = "standalone")]
    register_local_owner(&user).await?;

    let response = app.get("/admin").acting_as(&user).await;
    let page = response.assert_ok().assert_inertia();
    assert!(!page.page().props.contains_key("realtime_audience"));
    assert!(!response.text().contains("realtime_audience"));

    Ok(())
}

#[cfg(feature = "standalone")]
const RACE_HOST: &str = "cv.example.com";
#[cfg(feature = "standalone")]
const RACE_ORIGIN: &str = "https://cv.example.com";
#[cfg(feature = "standalone")]
const RACE_CLIENT_IP: &str = "203.0.113.9";
#[cfg(feature = "standalone")]
const RACE_GENERATION: &str = "realtime-race-generation-0001";
#[cfg(feature = "standalone")]
const RACE_COOKIE: &str = "__Host-cv_racetestfixture";
#[cfg(feature = "standalone")]
const RACE_PASSWORD: &str = "correct horse battery staple";
#[cfg(feature = "standalone")]
const RACE_NEW_PASSWORD: &str = "new correct horse battery staple";

#[cfg(feature = "standalone")]
fn race_server_app() -> Application {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-realtime-race-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    let cache = dir.join("cache");
    std::fs::create_dir_all(&cache).expect("race cache dir");
    let generation = dir.join("generations").join(RACE_GENERATION);
    std::fs::create_dir_all(&generation).expect("race generation dir");
    std::fs::write(dir.join("active-generation"), RACE_GENERATION).expect("race active generation");
    std::fs::write(generation.join("active-attempt"), "1").expect("race active attempt");
    app::testing::configure()
        .with_env("APP_URL", RACE_ORIGIN)
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", RACE_ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_CACHE_DIR", cache.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", RACE_GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("SESSION_DRIVER", "database")
        .with_env("SESSION_LIFETIME", "120")
        .with_env("SESSION_COOKIE", RACE_COOKIE)
        .with_env("SESSION_SECURE_COOKIE", "true")
        .with_env("SESSION_HTTP_ONLY", "true")
        .with_env("SESSION_PATH", "/")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("BROADCAST_CONNECTION", "reverb")
        .with_env("REVERB_APP_ID", "test-app")
        .with_env("REVERB_APP_KEY", "test-key")
        .with_env("REVERB_APP_SECRET", "test-secret")
        .with_env("REVERB_HOST", "127.0.0.1")
        .with_env("REVERB_PORT", "7012")
        .with_env("REVERB_SCHEME", "http")
        .create()
}

#[cfg(feature = "standalone")]
fn race_ingress(request: TestRequest) -> TestRequest {
    request
        .header("host", RACE_HOST)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", RACE_CLIENT_IP)
}

#[cfg(feature = "standalone")]
async fn race_owner() -> laravel::Result<User> {
    let mut owner = User::factory().admin().create().await?;
    let password = laravel::hash::make(RACE_PASSWORD).await?;
    update!(owner { password }).await?;
    let now = laravel::now();
    let owner_id = owner.id;
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {owner_id}, true, 0, 'complete', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(owner)
}

#[cfg(feature = "standalone")]
async fn race_login(app: &Application) -> TestResponse {
    let response = race_ingress(app.post("/admin/login"))
        .header("origin", RACE_ORIGIN)
        .form([("password", RACE_PASSWORD)])
        .await;
    response.assert_redirect_to("/admin");
    response
}

#[cfg(feature = "standalone")]
async fn race_admin_audience(app: &Application, session: &TestResponse) -> String {
    let response = race_ingress(app.get("/admin")).with_cookies_from(session).await;
    let page = response.assert_ok().assert_inertia();
    page.page().props["realtime_audience"]
        .as_str()
        .expect("realtime_audience prop")
        .to_owned()
}

#[cfg(feature = "standalone")]
async fn publish_to_audiences(audiences: &[String], event: &str) -> laravel::Result<()> {
    use laravel::broadcast;

    for audience in audiences {
        broadcast::private(format!("server.scan-runs.{audience}"))
            .send_now(event, json!({ "type": "published" }))
            .await?;
    }
    Ok(())
}

#[cfg(feature = "standalone")]
async fn publish_to_active_audiences(user_id: u64, event: &str) -> laravel::Result<()> {
    let audiences = LocalSession::active_audiences(user_id).await?;
    publish_to_audiences(&audiences, event).await
}

/// A publication racing a password change or logout must never address an
/// old login audience once the epoch/session revocation has committed. The
/// controlled hook pauses `active_audiences` between its row and epoch reads
/// while the real HTTP revocation runs, replacing timing-based polling.
#[cfg(feature = "standalone")]
#[laravel::test(app = race_server_app)]
async fn concurrent_password_change_and_logout_publish_without_old_audiences(app: Application) -> laravel::Result<()> {
    use std::sync::{Arc, Mutex};

    use laravel::broadcast;

    let owner = race_owner().await?;
    let owner_id = owner.id;
    let broadcasts = broadcast::fake();

    let first = race_login(&app).await;
    let second = race_login(&app).await;
    let first_audience = race_admin_audience(&app, &first).await;
    let second_audience = race_admin_audience(&app, &second).await;
    assert_ne!(first_audience, second_audience);

    let changed_slot = Arc::new(Mutex::new(None::<TestResponse>));
    let slot = Arc::clone(&changed_slot);
    let app_ref = &app;
    let first_ref = &first;
    let during_change = app::testing::active_audiences_with_hook(owner_id, move || async move {
        let changed = race_ingress(app_ref.put("/admin/settings/password"))
            .header("origin", RACE_ORIGIN)
            .with_cookies_from(first_ref)
            .from("/admin/settings")
            .form([
                ("current_password", RACE_PASSWORD),
                ("password", RACE_NEW_PASSWORD),
                ("password_confirmation", RACE_NEW_PASSWORD),
            ])
            .await;
        changed.assert_redirect_back();
        *slot.lock().expect("changed slot") = Some(changed);
        Ok(())
    })
    .await?;
    assert!(
        during_change.is_empty(),
        "publication racing password change saw revoked audiences: {during_change:?}"
    );
    publish_to_audiences(&during_change, "DuringPasswordChange").await?;
    let changed = changed_slot
        .lock()
        .expect("changed slot")
        .take()
        .expect("password change response");

    let rotated_audience = race_admin_audience(&app, &changed).await;
    assert_ne!(rotated_audience, first_audience);
    assert_ne!(rotated_audience, second_audience);
    assert_eq!(
        LocalSession::active_audiences(owner_id).await?,
        vec![rotated_audience.clone()]
    );
    publish_to_active_audiences(owner_id, "AfterPasswordChange").await?;
    for event in ["DuringPasswordChange", "AfterPasswordChange"] {
        for record in broadcasts.broadcast_named(event) {
            assert!(
                !record
                    .channels
                    .iter()
                    .any(|channel| channel.contains(&first_audience) || channel.contains(&second_audience)),
                "{event} reached an old audience: {:?}",
                record.channels
            );
        }
    }
    let after = broadcasts.broadcast_named("AfterPasswordChange");
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].channels,
        vec![format!("private-server.scan-runs.{rotated_audience}")]
    );

    let logged_out_slot = Arc::new(Mutex::new(None::<TestResponse>));
    let slot = Arc::clone(&logged_out_slot);
    let app_ref = &app;
    let changed_ref = &changed;
    let during_logout = app::testing::active_audiences_with_hook(owner_id, move || async move {
        let logged_out = race_ingress(app_ref.post("/admin/logout"))
            .header("origin", RACE_ORIGIN)
            .with_cookies_from(changed_ref)
            .await;
        logged_out.assert_redirect_to("/admin/login");
        *slot.lock().expect("logged out slot") = Some(logged_out);
        Ok(())
    })
    .await?;
    assert!(
        during_logout.is_empty(),
        "publication racing logout saw revoked audiences: {during_logout:?}"
    );
    publish_to_audiences(&during_logout, "DuringLogout").await?;
    let logged_out = logged_out_slot
        .lock()
        .expect("logged out slot")
        .take()
        .expect("logout response");
    logged_out.assert_redirect_to("/admin/login");
    assert!(LocalSession::active_audiences(owner_id).await?.is_empty());
    publish_to_active_audiences(owner_id, "AfterLogout").await?;
    for event in ["DuringLogout", "AfterLogout"] {
        for record in broadcasts.broadcast_named(event) {
            assert!(
                !record.channels.iter().any(|channel| {
                    channel.contains(&rotated_audience)
                        || channel.contains(&first_audience)
                        || channel.contains(&second_audience)
                }),
                "{event} reached a revoked audience: {:?}",
                record.channels
            );
        }
    }

    Ok(())
}
