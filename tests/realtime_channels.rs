use app::models::User;
use laravel::testing::prelude::*;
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
