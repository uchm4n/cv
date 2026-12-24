use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub mod fixtures;

/// Create a fresh application for tests, reading `.env.testing` or `.env` with the overrides below.
pub fn create() -> Application {
    configure().create()
}

pub fn configure() -> ApplicationBuilder {
    unseeded().seed_once(fixtures::cv)
}

pub fn unseeded() -> ApplicationBuilder {
    let builder = crate::configure().for_testing(env!("CARGO_MANIFEST_DIR")).with_envs([
        ("APP_ENV", "testing"),
        ("APP_DEBUG", "true"),
        ("BCRYPT_ROUNDS", "4"),
        ("BROADCAST_CONNECTION", "discard"),
        ("CACHE_STORE", "memory"),
        ("CV_TYPE", "full_stack_developer"),
        ("CV_SEED_DIR", ""),
        ("FEATURE_STORE", "memory"),
        ("INERTIA_SSR", "false"),
        ("MAIL_MAILER", "log"),
        ("OTEL_SDK_DISABLED", "true"),
        ("QUEUE_CONNECTION", "sync"),
        ("DATABASE_URL", "sqlite::memory:"),
        ("SEARCH_ENGINE", "database"),
        ("SESSION_DRIVER", "memory"),
        ("SMS_SENDER", "log"),
        ("WORKFLOW_STORE", "memory"),
    ]);
    match postgres_url() {
        Some(url) => builder.with_env("DATABASE_URL", url.to_string()),
        None => builder,
    }
    .refresh_database()
}

/// Test-only seam for exercising a revocation that commits between the
/// session-row read and the workspace-epoch read in `active_audiences`.
#[cfg(feature = "standalone")]
pub async fn active_audiences_with_hook<F, Fut>(user_id: u64, between_reads: F) -> laravel::Result<Vec<String>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = laravel::Result<()>>,
{
    crate::models::LocalSession::active_audiences_with_hook(user_id, between_reads).await
}

#[cfg(debug_assertions)]
static APPLY_TABS_OVERRIDE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<i64, Vec<crate::services::application::tabs::TabInfo>>>,
> = std::sync::OnceLock::new();

#[cfg(debug_assertions)]
fn apply_tabs_overrides()
-> &'static std::sync::Mutex<std::collections::HashMap<i64, Vec<crate::services::application::tabs::TabInfo>>> {
    APPLY_TABS_OVERRIDE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(debug_assertions)]
pub struct ApplyTabsOverrideGuard {
    run_id: i64,
}

#[cfg(debug_assertions)]
impl Drop for ApplyTabsOverrideGuard {
    fn drop(&mut self) {
        clear_apply_tabs_override(self.run_id);
    }
}

/// Test-only verified tabs for one Apply run (debug builds only), cleaned up
/// on drop even when an assertion panics.
#[cfg(debug_assertions)]
pub fn apply_tabs_override_for(
    run_id: i64,
    tabs: Vec<crate::services::application::tabs::TabInfo>,
) -> ApplyTabsOverrideGuard {
    if let Ok(mut overrides) = apply_tabs_overrides().lock() {
        overrides.insert(run_id, tabs);
    }
    ApplyTabsOverrideGuard { run_id }
}

#[cfg(debug_assertions)]
fn clear_apply_tabs_override(run_id: i64) {
    if let Ok(mut overrides) = apply_tabs_overrides().lock() {
        overrides.remove(&run_id);
    }
}

#[cfg(debug_assertions)]
pub(crate) fn apply_tabs_override(run_id: i64) -> Option<Vec<crate::services::application::tabs::TabInfo>> {
    apply_tabs_overrides().lock().ok()?.get(&run_id).cloned()
}

pub fn postgres_url() -> Option<url::Url> {
    let value = std::env::var("CV_TEST_POSTGRES_URL").ok()?;
    let url = url::Url::parse(&value).expect("Invalid CV_TEST_POSTGRES_URL");
    let name = url.path().strip_prefix('/').unwrap_or_default();
    assert!(
        matches!(url.scheme(), "postgres" | "postgresql")
            && url.host().is_some()
            && url.query().is_none()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && (name == "test" || name.ends_with("_test")),
        "CV_TEST_POSTGRES_URL must name a PostgreSQL test database ending in _test"
    );
    Some(url)
}
