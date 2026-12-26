#![cfg(feature = "standalone")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use app::config::services::{AiProvider, RuntimePaths};

use app::models::{ApplyRun, ApplyRunStatus, Confidence, Cv, CvType, Decision, Pipeline, PipelineStatus, Scan, User};
use app::standalone::Backend;
use app::standalone::credentials::{CredentialOps, CredentialStore, FakeBackend};
use app::standalone::settings::{InstallationSecrets, Settings};
use laravel::db;
use laravel::hash;
use laravel::model::{create, update};
use laravel::testing::TestRequest;
use laravel::testing::prelude::*;
use serde_json::json;

const ORIGIN: &str = "http://127.0.0.1:7000";
const GENERATION: &str = "test-generation-0001";

fn config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-local-settings-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("settings fixture config dir");
    dir
}

/// Per-fixture credential socket: production locators are scoped to
/// the installation (one supervisor per installation under the account
/// lock), but parallel tests would share one installation while
/// each owns a unique config dir — seed the locator from it instead.
fn fixture_locator(dir: &Path) -> String {
    // Hex seed from the unique tail of the fixture name: the Windows
    // pipe branch uses seed characters verbatim, so a raw path would
    // make an invalid pipe name there.
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.to_string_lossy().into_owned());
    let start = name.len().saturating_sub(16);
    let seed: String = name.as_bytes()[start..]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    app::standalone::credentials::locator_for(dir, &seed)
}

fn local_app() -> Application {
    local_app_at(config_dir())
}

fn local_app_at(dir: PathBuf) -> Application {
    Settings::default().write(&dir, 0).expect("initial settings");
    app::standalone::settings::ensure_installation(&dir).expect("installation marker fixture");
    let locator = fixture_locator(&dir);
    let apply_dir = dir.join("apply-fixture");
    std::fs::create_dir_all(&apply_dir).expect("apply fixture dir");
    app::testing::configure()
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("CV_RELEASE_REPOSITORY", "owner/cv")
        .with_env("CV_DISABLE_STARTUP_REGISTRATION", "1")
        .with_env("STANDALONE_CREDENTIAL_LOCATOR", locator)
        .with_env("STANDALONE_CREDENTIAL_TOKEN", "http-token")
        .with_env("STANDALONE_APPLY_DIR", apply_dir.to_string_lossy().into_owned())
        .with_env("SESSION_COOKIE", "cv_local_testfixture")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

async fn owner() -> laravel::Result<User> {
    let owner = User::factory().admin().create().await?;
    let user_id = owner.id;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, true, 0, 'welcome', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(owner)
}

fn dir_of() -> PathBuf {
    laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .map(PathBuf::from)
        .expect("config dir env")
}

fn settings() -> Settings {
    Settings::load(&dir_of()).expect("load settings")
}

fn settings_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("settings.json")).expect("settings json")
}

fn plant_generation(dir: &Path) {
    let gen_dir = dir.join("generations").join(GENERATION);
    std::fs::create_dir_all(gen_dir.join("inbox")).expect("generation inbox");
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .expect("sysinfo");
    let started = system
        .process(sysinfo::Pid::from(std::process::id() as usize))
        .expect("own process")
        .start_time();
    std::fs::write(
        gen_dir.join("generation.json"),
        serde_json::json!({
            "version": 1, "generation": GENERATION,
            "owner_pid": std::process::id(), "owner_started": started,
        })
        .to_string(),
    )
    .expect("generation marker");
    std::fs::write(dir.join("active-generation"), format!("{GENERATION}\n")).expect("active marker");
}

fn inbox_actions(dir: &Path) -> Vec<String> {
    inbox_actions_for(dir, GENERATION)
}

fn inbox_actions_for(dir: &Path, generation: &str) -> Vec<String> {
    let inbox = dir.join("generations").join(generation).join("inbox");
    let mut names: Vec<_> = std::fs::read_dir(&inbox)
        .expect("inbox")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|name| std::fs::read_to_string(inbox.join(name)).ok())
        .collect()
}

fn plant_server_generation(dir: &Path) {
    let gen_dir = dir.join("generations").join(SERVER_GENERATION);
    std::fs::create_dir_all(gen_dir.join("inbox")).expect("server generation inbox");
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .expect("sysinfo");
    let started = system
        .process(sysinfo::Pid::from(std::process::id() as usize))
        .expect("own process")
        .start_time();
    std::fs::write(
        gen_dir.join("generation.json"),
        serde_json::json!({
            "version": 1, "generation": SERVER_GENERATION,
            "owner_pid": std::process::id(), "owner_started": started,
        })
        .to_string(),
    )
    .expect("server generation marker");
    std::fs::write(dir.join("active-generation"), SERVER_GENERATION).expect("active server marker");
}

fn server_inbox_actions(dir: &Path) -> Vec<String> {
    inbox_actions_for(dir, SERVER_GENERATION)
}

fn start_credentials(backend: Arc<FakeBackend>) -> app::standalone::credentials::ServerHandle {
    let dir = dir_of();
    let store = Arc::new(CredentialStore::with_backend(backend));
    let locator = fixture_locator(&dir);
    app::standalone::credentials::serve(store, "http-token".into(), locator).expect("credential server")
}

const SERVER_HOST: &str = "cv.example.com";
const SERVER_ORIGIN: &str = "https://cv.example.com";
const SERVER_CLIENT_IP: &str = "203.0.113.7";
const SERVER_GENERATION: &str = "server-settings-generation-0001";
const SERVER_PASSWORD: &str = "correct horse battery staple";

fn server_config_dir() -> PathBuf {
    let dir = config_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("private server config dir");
    }
    dir
}

fn server_app() -> Application {
    server_app_at(server_config_dir())
}

fn server_app_at(dir: PathBuf) -> Application {
    Settings::default().write(&dir, 0).expect("initial settings");
    server_app_env(dir, None, None, None)
}

fn server_app_env(
    dir: PathBuf,
    remote_browser: Option<&str>,
    display: Option<&str>,
    profile_dir: Option<&Path>,
) -> Application {
    server_app_env_with(dir, remote_browser, display, profile_dir, None)
}

fn server_app_env_with(
    dir: PathBuf,
    remote_browser: Option<&str>,
    display: Option<&str>,
    profile_dir: Option<&Path>,
    browser_debug_port: Option<&str>,
) -> Application {
    server_app_env_extra(dir, remote_browser, display, profile_dir, browser_debug_port, &[])
}

fn server_app_env_extra(
    dir: PathBuf,
    remote_browser: Option<&str>,
    display: Option<&str>,
    profile_dir: Option<&Path>,
    browser_debug_port: Option<&str>,
    extra_env: &[(&str, &str)],
) -> Application {
    app::standalone::settings::ensure_installation(&dir).expect("installation marker fixture");
    let generation = dir.join("generations").join(SERVER_GENERATION);
    std::fs::create_dir_all(&generation).expect("server generation dir");
    std::fs::write(dir.join("active-generation"), SERVER_GENERATION).expect("active server generation");
    std::fs::write(generation.join("active-attempt"), "1").expect("active server attempt");
    let locator = fixture_locator(&dir);
    let apply_dir = dir.join("apply-fixture");
    std::fs::create_dir_all(&apply_dir).expect("apply fixture dir");
    let mut builder = app::testing::configure()
        .with_env("APP_URL", SERVER_ORIGIN)
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", SERVER_ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", SERVER_GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("CV_DISABLE_STARTUP_REGISTRATION", "1")
        .with_env("STANDALONE_CREDENTIAL_LOCATOR", locator)
        .with_env("STANDALONE_CREDENTIAL_TOKEN", "http-token")
        .with_env("STANDALONE_APPLY_DIR", apply_dir.to_string_lossy().into_owned())
        .with_env("SESSION_COOKIE", "__Host-cv_testfixture")
        .with_env("SESSION_SECURE_COOKIE", "true")
        .with_env("SESSION_HTTP_ONLY", "true")
        .with_env("SESSION_PATH", "/")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("SESSION_DRIVER", "database")
        .with_env("DISPLAY", display.unwrap_or(""));
    if let Some(remote_browser) = remote_browser {
        builder = builder.with_env("STANDALONE_REMOTE_BROWSER_URL", remote_browser);
    }
    if let Some(profile_dir) = profile_dir {
        builder = builder.with_env("BROWSER_PROFILE_DIR", profile_dir.to_string_lossy().into_owned());
    }
    if let Some(browser_debug_port) = browser_debug_port {
        builder = builder.with_env("BROWSER_DEBUG_PORT", browser_debug_port);
    }
    for &(key, value) in extra_env {
        builder = builder.with_env(key, value);
    }
    builder.create()
}

fn server_surface_app() -> Application {
    let dir = server_config_dir();
    let mut settings = Settings::default();
    settings.browser_window = app::standalone::settings::BrowserWindowPref::Headless;
    settings.browser_executable = Some(dir.join("secret-chrome-canary"));
    settings.ports = app::standalone::ports::Ports {
        http: 51234,
        reverb: 51235,
        chrome: 51236,
    };
    settings.port_fallback = true;
    settings.worker_concurrency = 3;
    settings.open_browser_on_launch = true;
    settings.login_startup = true;
    settings.notifications = true;
    settings.write(&dir, 0).expect("surface settings");
    server_app_env(dir, Some("https://browser.example.com"), Some(":1"), None)
}

fn server_invalid_remote_app() -> Application {
    let dir = server_config_dir();
    Settings::default().write(&dir, 0).expect("initial settings");
    server_app_env(dir, Some("http://browser.example.com"), None, None)
}

fn server_query_remote_app() -> Application {
    let dir = server_config_dir();
    Settings::default().write(&dir, 0).expect("initial settings");
    server_app_env(
        dir,
        Some("https://browser.example.com/?token=secret-viewer-token"),
        None,
        None,
    )
}

struct LoginWallSource;

impl app::services::job_scan::source::JobSource for LoginWallSource {
    async fn fetch(
        &self,
        _url: &url::Url,
    ) -> Result<app::services::job_scan::fetch::FetchedPage, app::services::job_scan::fetch::FetchError> {
        Err(app::services::job_scan::fetch::FetchError::RenderedTooLittle(
            "Sign in to continue".into(),
        ))
    }

    async fn extract(
        &self,
        _text: &str,
        _source_url: &str,
    ) -> Result<app::services::job_scan::ai::PageExtraction, app::services::job_scan::ai::AiError> {
        unreachable!("auth wall is skipped before extraction")
    }

    async fn score(
        &self,
        _cv: &Cv,
        _job: &app::models::JobPayload,
        _mode: &app::services::job_scan::ai::ScoreMode,
    ) -> Result<app::services::job_scan::ai::ScoredJob, app::services::job_scan::ai::AiError> {
        unreachable!("auth wall is skipped before scoring")
    }

    fn model_id(&self) -> &str {
        "test/model"
    }
}

#[cfg(unix)]
fn server_browser_app_with_display(display: Option<&str>) -> Application {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = server_config_dir();
    let profile = dir.join("browser-profile");
    let script = dir.join("stub-chrome.sh");
    let log = dir.join("browser-launch.log");
    let pid = dir.join("browser-launch.pid");
    let body = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho $$ > '{}'\nsleep 30\n",
        log.display(),
        pid.display()
    );
    std::fs::write(&script, body).expect("stub chrome");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("stub chrome mode");
    let mut settings = Settings::default();
    settings.browser_executable = Some(script);
    settings.browser_window = app::standalone::settings::BrowserWindowPref::Headless;
    settings.browser_timeout_seconds = 1;
    settings.ports = app::standalone::ports::Ports {
        http: 51234,
        reverb: 51235,
        chrome: 51236,
    };
    settings.port_fallback = true;
    settings.write(&dir, 0).expect("browser settings");
    server_app_env_with(dir, None, display, Some(&profile), Some("51234"))
}

#[cfg(unix)]
fn server_browser_app() -> Application {
    server_browser_app_with_display(Some(":1"))
}

#[cfg(unix)]
fn server_browser_no_display_app() -> Application {
    server_browser_app_with_display(None)
}

fn server_ingress(request: TestRequest) -> TestRequest {
    request
        .header("host", SERVER_HOST)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", SERVER_CLIENT_IP)
}

async fn server_owner() -> laravel::Result<User> {
    let mut owner = User::factory().admin().create().await?;
    let password_hash = hash::make(SERVER_PASSWORD).await?;
    update!(owner {
        password: password_hash
    })
    .await?;
    let user_id = owner.id;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, true, 0, 'welcome', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(owner)
}

fn start_server_file_credentials(dir: &Path) -> app::standalone::credentials::ServerHandle {
    let store = Arc::new(CredentialStore::open_server(dir, Backend::File));
    let locator = fixture_locator(dir);
    app::standalone::credentials::serve(store, "http-token".into(), locator).expect("server credential channel")
}

fn write_private_server_marker(dir: &Path, backend: &str) {
    let path = dir.join("server-credentials.json");
    let mut bytes = serde_json::to_vec_pretty(&json!({ "version": 1, "backend": backend })).expect("marker json");
    bytes.push(b'\n');
    std::fs::write(&path, bytes).expect("marker write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("marker mode");
    }
}

#[laravel::test(app = local_app)]
async fn settings_are_private_and_revisioned(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let dir = dir_of();
    // Plant installation secrets with canaries: the settings page must
    // never serialize them (or any actual config) into props.
    InstallationSecrets {
        app_key: "base64:YXBwLWtleS1jYW5hcnk=".into(),
        reverb_app_id: "reverb-id-canary".into(),
        reverb_app_key: "reverb-key-canary".into(),
        reverb_app_secret: "REVERB_APP_SECRET-canary".into(),
    }
    .write(&dir)
    .expect("secrets fixture");

    app.get("/admin/settings").await.assert_redirect_to("/admin/login");
    let other = User::factory().create().await?;
    app.get("/admin/settings").acting_as(&other).await.assert_status(403);

    let prefs = settings();
    let revision = prefs.revision;
    let page = app.get("/admin/settings").acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .has("settings")
        .has("runtimeStatus")
        .equals("runtimeStatus.generation", GENERATION)
        .equals("runtimeStatus.ports.http", prefs.ports.http)
        .equals("runtimeStatus.ports.reverb", prefs.ports.reverb)
        .equals("runtimeStatus.ports.chrome", prefs.ports.chrome)
        .equals("runtimeStatus.revision", revision)
        .equals("runtimeStatus.locked", false)
        .equals("runtimeStatus.busy", false)
        .equals("runtimeStatus.scheduled_scans", prefs.scheduled_scans)
        .equals("runtimeStatus.login_startup", prefs.login_startup)
        .has_count("runtimeStatus.services", 0)
        .equals("status", json!(null))
        .has("paths")
        .missing("secrets")
        .missing("config");
    for canary in ["REVERB_APP_SECRET-canary", "reverb-key-canary", "YXBwLWtleS1jYW5hcnk"] {
        assert!(!page.text().contains(canary), "settings page leaked {canary}");
    }

    let previous = settings().revision;
    app.patch("/admin/settings/general")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", previous.to_string().as_str()),
            ("contact_name", "Real Applicant"),
            ("contact_email", "applicant@example.org"),
            ("contact_phone", "+1 555 0100"),
            ("open_browser_on_launch", "true"),
            ("login_startup", "false"),
            ("notifications", "true"),
            ("scheduled_scans", "false"),
        ])
        .await
        .assert_redirect();

    let current = settings();
    assert_eq!(current.revision, previous + 1);
    assert!(!current.scheduled_scans);

    let workspace = app::models::LocalWorkspace::find_or_fail(1).await?;
    assert_eq!(workspace.contact_name.as_deref(), Some("Real Applicant"));
    assert_eq!(workspace.contact_email.as_deref(), Some("applicant@example.org"));
    assert_eq!(workspace.contact_phone.as_deref(), Some("+1 555 0100"));

    // Invalid contact email is a field error and writes nothing.
    app.patch("/admin/settings/general")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", current.revision.to_string().as_str()),
            ("contact_email", "not-an-email"),
        ])
        .await
        .assert_invalid(&["contact_email"]);
    assert_eq!(settings().revision, current.revision);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn browser_login_startup_change_persists_through_checked_path(app: Application) -> laravel::Result<()> {
    // The fixture disables real OS registration; the handler still
    // runs its generation-bound transition check before committing.
    let owner = owner().await?;
    let revision = settings().revision;
    app.patch("/admin/settings/general")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([("revision", revision.to_string().as_str()), ("login_startup", "true")])
        .await
        .assert_redirect();
    let enabled = settings();
    assert!(enabled.login_startup);
    assert_eq!(enabled.revision, revision + 1);

    app.patch("/admin/settings/general")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", enabled.revision.to_string().as_str()),
            ("login_startup", "false"),
        ])
        .await
        .assert_redirect();
    let disabled = settings();
    assert!(!disabled.login_startup);
    assert_eq!(disabled.revision, enabled.revision + 1);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn settings_validate_distinct_ports(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let revision = settings().revision;

    let invalid = app
        .patch("/admin/settings/network")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", revision.to_string().as_str()),
            ("http_port", "50100"),
            ("reverb_port", "50101"),
            ("chrome_port", "50100"),
            ("port_fallback", "true"),
            ("worker_concurrency", "2"),
        ])
        .await;
    invalid.assert_invalid(&["chrome_port"]);
    assert_eq!(settings().revision, revision, "invalid ports write nothing");

    app.patch("/admin/settings/network")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", revision.to_string().as_str()),
            ("http_port", "50100"),
            ("reverb_port", "50101"),
            ("chrome_port", "7003"),
            ("port_fallback", "true"),
            ("worker_concurrency", "2"),
        ])
        .await
        .assert_invalid(&["chrome_port"]);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn stale_settings_do_not_overwrite(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let previous = settings().revision;

    app.patch("/admin/settings/network")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", previous.to_string().as_str()),
            ("http_port", "50100"),
            ("reverb_port", "50101"),
            ("chrome_port", "50102"),
            ("port_fallback", "false"),
            ("worker_concurrency", "3"),
        ])
        .await
        .assert_redirect();
    assert_eq!(settings().revision, previous + 1);
    assert_eq!(settings().ports.http, 50100);

    // Replaying the same payload with the old revision conflicts and
    // leaves the committed settings untouched.
    let stale = app
        .patch("/admin/settings/network")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", previous.to_string().as_str()),
            ("http_port", "50200"),
            ("reverb_port", "50201"),
            ("chrome_port", "50202"),
            ("port_fallback", "true"),
            ("worker_concurrency", "2"),
        ])
        .await;
    stale.assert_conflict();
    let current = settings();
    assert_eq!(current.revision, previous + 1);
    assert_eq!(current.ports.http, 50100);
    assert_eq!(current.worker_concurrency, 3);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn provider_change_clears_draft(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let backend = Arc::new(FakeBackend::new());
    let server = start_credentials(backend.clone());

    let revision = settings().revision;
    app.patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", revision.to_string().as_str()),
            ("provider", "openrouter"),
            ("model", "openai/gpt-4o-mini"),
            ("endpoint", ""),
            ("api_key", "secret-canary"),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
        ])
        .await
        .assert_redirect();
    let saved = settings();
    assert_eq!(saved.revision, revision + 1);
    assert!(saved.ai.is_some());
    assert!(
        !std::fs::read_to_string(dir_of().join("settings.json"))
            .expect("settings json")
            .contains("secret-canary"),
        "key material never persists in settings.json"
    );

    // Switching provider with the draft key omitted clears the stored
    // key for the new destination (never offers the old key to it).
    app.patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", saved.revision.to_string().as_str()),
            ("provider", "anthropic"),
            ("model", "claude-test"),
            ("endpoint", ""),
            ("api_key", ""),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
        ])
        .await
        .assert_redirect();

    let page = app.get("/admin/settings").acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("credential.has_key", false)
        .equals("credential.unavailable", false);
    assert!(!page.text().contains("secret-canary"));
    assert_eq!(backend.len(), 0, "superseded credential removed after commit");
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn ai_save_sequences_supervisor_restart(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let dir = dir_of();
    plant_generation(&dir);
    let backend = Arc::new(FakeBackend::new());
    let server = start_credentials(backend);

    let revision = settings().revision;
    let saved_response = app
        .patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", revision.to_string().as_str()),
            ("provider", "openrouter"),
            ("model", "openai/gpt-4o-mini"),
            ("endpoint", ""),
            ("api_key", "secret-canary"),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
        ])
        .await;
    saved_response
        .assert_status(303)
        .assert_redirect_to("/admin/settings")
        .assert_session_has(
            "status",
            "AI settings saved. Restarting services to activate the new AI destination.",
        );

    // AI save must sequence a supervisor Restart so the next generation
    // re-derives the child env (worker pin is fail-closed meanwhile).
    let actions = inbox_actions(&dir);
    assert!(
        actions.iter().any(|message| message.contains("\"restart\"")),
        "expected a restart control message, got {actions:?}"
    );
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn ai_evaluation_timeout_save_and_invalid_value(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let backend = Arc::new(FakeBackend::new());
    let server = start_credentials(backend);

    let revision = settings().revision;
    app.patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", revision.to_string().as_str()),
            ("provider", "openrouter"),
            ("model", "openai/gpt-4o-mini"),
            ("endpoint", ""),
            ("api_key", "secret-canary"),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
            ("evaluation_timeout_seconds", "600"),
        ])
        .await
        .assert_redirect();
    let saved = settings();
    assert_eq!(saved.ai.as_ref().expect("ai").evaluation_timeout_seconds, 600);

    let invalid = app
        .patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .form([
            ("revision", saved.revision.to_string().as_str()),
            ("provider", "openrouter"),
            ("model", "openai/gpt-4o-mini"),
            ("endpoint", ""),
            ("api_key", ""),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
            ("evaluation_timeout_seconds", "59"),
        ])
        .await;
    invalid
        .assert_status(422)
        .assert_invalid(&["evaluation_timeout_seconds"]);
    assert_eq!(settings().ai.as_ref().expect("ai").evaluation_timeout_seconds, 600);

    let page = app.get("/admin/settings").acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("settings.ai.evaluation_timeout_seconds", 600);
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn ai_save_json_patch_returns_see_other(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let backend = Arc::new(FakeBackend::new());
    let server = start_credentials(backend);

    let response = app
        .patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": settings().revision,
            "provider": "openrouter",
            "model": "openai/gpt-4o-mini",
            "endpoint": "",
            "effort": "",
            "session_id": "",
            "api_key": "secret-canary",
            "clear_key": false,
            "allow_session": false,
        }))
        .await;
    response.assert_status(303).assert_redirect_to("/admin/settings");
    assert!(settings().ai.is_some());
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn ai_save_without_live_supervisor_says_restart_app(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let backend = Arc::new(FakeBackend::new());
    let server = start_credentials(backend);

    // No generation is planted: the restart cannot be queued, so the
    // flash must honestly say to restart the app — settings are still
    // saved (the worker pin fails closed until the restart).
    let response = app
        .patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", settings().revision.to_string().as_str()),
            ("provider", "openrouter"),
            ("model", "openai/gpt-4o-mini"),
            ("endpoint", ""),
            ("api_key", "secret-canary"),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
        ])
        .await;
    response
        .assert_status(303)
        .assert_redirect_to("/admin/settings")
        .assert_session_has(
            "status",
            "AI settings saved. Restart the app to apply the new AI destination.",
        );
    assert!(settings().ai.is_some(), "settings commit stands despite queue failure");
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn credential_unavailable_surfaces_as_retryable(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend.clone());
    let server = start_credentials(backend.clone());

    app.patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", settings().revision.to_string().as_str()),
            ("provider", "openrouter"),
            ("model", "model-a"),
            ("endpoint", ""),
            ("api_key", "secret-canary"),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
        ])
        .await
        .assert_redirect();

    // Store goes down: the settings page must surface a retryable
    // unavailable state, never a plain "no key" claim.
    backend.set_available(false);
    assert!(
        store.state("any-account").is_err(),
        "unavailable store is an error state"
    );
    let page = app.get("/admin/settings").acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("credential.unavailable", true)
        .equals("credential.has_key", false);
    assert!(!page.text().contains("secret-canary"));

    backend.set_available(true);
    let page = app.get("/admin/settings").acting_as(&owner).await;
    page.assert_inertia()
        .component("admin/Settings")
        .equals("credential.unavailable", false)
        .equals("credential.has_key", true);
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn service_actions_are_allowlisted(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let dir = dir_of();
    plant_generation(&dir);

    let accepted = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "restart" }))
        .await;
    accepted.assert_ok().assert_json_path("action", "restart");
    assert!(
        !accepted.text().is_empty() && accepted.text().contains("\"id\""),
        "accepted operation carries an id: {}",
        accepted.text()
    );
    assert!(inbox_actions(&dir).iter().any(|m| m.contains("\"restart\"")));

    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "move-data", "destination": "/attacker" }))
        .await
        .assert_ok();
    let messages = inbox_actions(&dir);
    assert!(messages.iter().any(|m| m.contains("\"relocate\":\"data\"")));
    assert!(messages.iter().all(|m| !m.contains("attacker")));

    // Unknown actions (including arbitrary commands) are rejected.
    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "migrate" }))
        .await
        .assert_status(422);

    // Desktop behavior stays unchanged: force-quit is not an HTTP action and
    // an oversized current_password keeps the original 256-character limit.
    let before_invalid = inbox_actions(&dir).len();
    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "force-quit" }))
        .await
        .assert_status(422);
    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "restart", "current_password": "x".repeat(257) }))
        .await
        .assert_status(422)
        .assert_invalid(&["current_password"]);
    assert_eq!(
        inbox_actions(&dir).len(),
        before_invalid,
        "invalid desktop actions never enqueue"
    );

    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .json(json!({ "action": "restart" }))
        .await
        .assert_status(401);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn dismiss_update_is_version_bound_and_delegated_to_supervisor(app: Application) -> laravel::Result<()> {
    use app::standalone::updates::{self, UpdateNotice, UpdateState};

    let owner = owner().await?;
    let dir = dir_of();
    let notice = UpdateNotice {
        version: "1.10.0".into(),
        notes_url: "https://github.com/owner/cv/releases/tag/v1.10.0".into(),
        download_url: "https://github.com/owner/cv/releases/download/v1.10.0/cv-linux-x64".into(),
    };
    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(notice),
            ..Default::default()
        },
    )?;

    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "dismiss-update" }))
        .await
        .assert_status(422)
        .assert_invalid(&["update_version"]);
    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "dismiss-update", "update_version": "v1.10" }))
        .await
        .assert_status(422)
        .assert_invalid(&["update_version"]);

    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "dismiss-update", "update_version": "1.10.0" }))
        .await
        .assert_status(503);
    assert_eq!(updates::load_state(&dir).dismissed_version, None);

    plant_generation(&dir);

    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "dismiss-update", "update_version": "1.9.0" }))
        .await
        .assert_ok()
        .assert_json_path("status", "accepted");
    assert_eq!(
        updates::load_state(&dir).dismissed_version,
        None,
        "a stale version must not dismiss the current notice from the HTTP child"
    );
    assert!(
        inbox_actions(&dir)
            .iter()
            .any(|message| message.contains("\"dismiss_update\":[1,9,0]")),
        "stale dismissal is left for the supervisor to ignore"
    );

    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({ "action": "dismiss-update", "update_version": "1.10.0" }))
        .await
        .assert_ok()
        .assert_json_path("status", "accepted");
    assert_eq!(
        updates::load_state(&dir).dismissed_version,
        None,
        "the HTTP child never writes dismissed_version itself"
    );
    assert!(
        inbox_actions(&dir)
            .iter()
            .any(|message| message.contains("\"dismiss_update\":[1,10,0]")),
        "current dismissal reaches the supervisor through the inbox"
    );
    Ok(())
}

#[laravel::test(app = local_app)]
async fn owner_can_stage_and_finish_only_the_shown_release(app: Application) -> laravel::Result<()> {
    use app::standalone::updates::{self, Failure, Phase, Stage, Target, UpdateNotice, UpdateState};

    let owner = owner().await?;
    let other_user = User::factory().create().await?;
    let dir = dir_of();
    let target = Target::current().expect("supported test target");
    let packaged = updates::compiled_repository().is_some();
    let stage = Stage {
        id: "stage-id-canary-0123456789abcdef".into(),
        version: "1.10.0".into(),
        asset: target.asset_name().into(),
        sha256: [0xab; 32],
    };
    let notice = UpdateNotice {
        version: "1.10.0".into(),
        notes_url: "https://attacker.example/notes".into(),
        download_url: "https://attacker.example/download".into(),
    };
    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(notice.clone()),
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;

    app.get("/admin/update")
        .header("accept", "application/json")
        .await
        .assert_status(401);
    app.get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&other_user)
        .await
        .assert_forbidden();

    let view = app
        .get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await;
    view.assert_ok()
        .assert_json_path("installed_version", env!("CARGO_PKG_VERSION"))
        .assert_json_path("configured", true)
        .assert_json_path("enabled", true)
        .assert_json_path("status", "update_available")
        .assert_json_path("phase", "idle")
        .assert_json_path("received_bytes", 0)
        .assert_json_path("total_bytes", serde_json::Value::Null)
        .assert_json_path("failure", serde_json::Value::Null)
        .assert_json_path("can_update", packaged)
        .assert_json_path("show_toast", true)
        .assert_json_path("update.version", "1.10.0")
        .assert_json_path("update.notes_url", "https://github.com/owner/cv/releases/tag/v1.10.0")
        .assert_json_path(
            "update.download_url",
            format!(
                "https://github.com/owner/cv/releases/download/v1.10.0/{}",
                target.asset_name()
            ),
        )
        .assert_json_missing_path("stage")
        .assert_json_missing_path("id");
    assert!(!view.text().contains("attacker"));
    assert!(!view.text().contains("stage-id-canary"));
    assert!(!view.text().contains(&"ab".repeat(32)));
    if !packaged {
        assert_eq!(view.json()["can_update"], false, "no-slug builds stay manual-only");
    }

    let guest = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .json(json!({ "action": "download-update", "update_version": "1.10.0" }))
        .await;
    guest.assert_status(401);

    let other = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&other_user)
        .json(json!({ "action": "download-update", "update_version": "1.10.0" }))
        .await;
    other.assert_forbidden();

    let malformed = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "download-update" }))
        .await;
    malformed.assert_status(422).assert_invalid(&["update_version"]);
    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "install-update", "update_version": "v1.10.0" }))
        .await
        .assert_status(422)
        .assert_invalid(&["update_version"]);

    let stale = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "download-update", "update_version": "1.9.0" }))
        .await;
    stale.assert_status(409);
    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "install-update", "update_version": "1.9.0" }))
        .await
        .assert_status(409);

    let not_ready = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "install-update", "update_version": "1.10.0" }))
        .await;
    not_ready.assert_status(409);
    assert!(
        !dir.join("generations").join(GENERATION).join("inbox").exists(),
        "rejected actions never reach the inbox"
    );

    let mut mismatched = stage.clone();
    mismatched.version = "1.9.0".into();
    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(notice.clone()),
            phase: Phase::Ready(mismatched),
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;
    app.get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_json_path("phase", "idle");
    app.post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "install-update", "update_version": "1.10.0" }))
        .await
        .assert_status(409);

    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(notice.clone()),
            phase: Phase::Ready(stage.clone()),
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;
    let unavailable_supervisor = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "install-update", "update_version": "1.10.0" }))
        .await;
    unavailable_supervisor.assert_status(503);

    plant_generation(&dir);

    let staged = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "action": "download-update",
            "update_version": "1.10.0",
            "url": "https://attacker.example/payload",
            "path": "/attacker/path",
            "command": "attacker"
        }))
        .await;
    staged.assert_ok().assert_json_path("status", "accepted");
    assert!(
        inbox_actions(&dir)
            .iter()
            .any(|message| message.contains("\"download_update\":[1,10,0]")),
        "download command names the shown release"
    );
    assert!(inbox_actions(&dir).iter().all(|message| !message.contains("attacker")));

    let accepted = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "action": "install-update",
            "update_version": "1.10.0",
            "url": "https://attacker.example/payload",
            "path": "/attacker/path",
            "command": "attacker"
        }))
        .await;
    accepted.assert_ok().assert_json_path("status", "accepted");
    assert!(
        inbox_actions(&dir)
            .iter()
            .any(|m| m.contains("\"install_update\":[1,10,0]"))
    );
    assert!(inbox_actions(&dir).iter().all(|m| !m.contains("attacker")));
    assert_eq!(
        updates::load_state(&dir).phase,
        Phase::Ready(stage),
        "the HTTP child never performs the transition itself"
    );

    let ready_view = app
        .get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await;
    ready_view
        .assert_ok()
        .assert_json_path("phase", "ready")
        .assert_json_path("show_toast", true)
        .assert_json_missing_path("stage");
    assert!(!ready_view.text().contains("stage-id-canary"));
    assert!(!ready_view.text().contains(&"ab".repeat(32)));

    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(notice.clone()),
            phase: Phase::Downloading {
                id: "download-id-canary".into(),
                received: 68,
                total: Some(100),
            },
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;
    let downloading = app
        .get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await;
    downloading
        .assert_ok()
        .assert_json_path("phase", "downloading")
        .assert_json_path("received_bytes", 68)
        .assert_json_path("total_bytes", 100)
        .assert_json_path("failure", serde_json::Value::Null)
        .assert_json_missing_path("id");
    assert!(!downloading.text().contains("download-id-canary"));

    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(notice),
            phase: Phase::Failed(Failure::Package),
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;
    app.get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_json_path("phase", "failed")
        .assert_json_path("failure", "package")
        .assert_json_path("received_bytes", 0)
        .assert_json_path("total_bytes", serde_json::Value::Null);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn later_leaves_settings_action_available(app: Application) -> laravel::Result<()> {
    use app::standalone::updates::{self, Phase, Stage, Target, UpdateNotice, UpdateState};

    let owner = owner().await?;
    let dir = dir_of();
    let target = Target::current().expect("supported test target");
    let stage = Stage {
        id: "stage-id-canary-0123456789abcdef".into(),
        version: "1.10.0".into(),
        asset: target.asset_name().into(),
        sha256: [0xcd; 32],
    };
    let notice = UpdateNotice {
        version: "1.10.0".into(),
        notes_url: "https://attacker.example/notes".into(),
        download_url: "https://attacker.example/download".into(),
    };
    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(notice),
            phase: Phase::Ready(stage),
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;
    plant_generation(&dir);

    let dismissed = app
        .post("/admin/service-actions")
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "action": "dismiss-update",
            "update_version": "1.10.0",
            "url": "https://attacker.example",
            "path": "/attacker/path"
        }))
        .await;
    dismissed.assert_ok().assert_json_path("status", "accepted");
    assert!(
        inbox_actions(&dir)
            .iter()
            .any(|message| message.contains("\"dismiss_update\":[1,10,0]")),
        "Later is delegated to the supervisor with the version"
    );
    assert!(inbox_actions(&dir).iter().all(|message| !message.contains("attacker")));
    assert_eq!(
        updates::load_state(&dir).dismissed_version,
        None,
        "the web child never writes dismissal itself"
    );

    let mut state = updates::load_state(&dir);
    state.dismissed_version = Some("1.10.0".into());
    updates::save_state(&dir, &state)?;

    let later = app
        .get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await;
    later.assert_ok();
    later
        .assert_json_path("show_toast", false)
        .assert_json_path("status", "update_available")
        .assert_json_path("update.version", "1.10.0")
        .assert_json_missing_path("stage");
    later
        .assert_json_path("phase", "ready")
        .assert_json_path("update.notes_url", "https://github.com/owner/cv/releases/tag/v1.10.0")
        .assert_json_path(
            "update.download_url",
            format!(
                "https://github.com/owner/cv/releases/download/v1.10.0/{}",
                target.asset_name()
            ),
        )
        .assert_json_path("can_update", updates::compiled_repository().is_some());
    assert!(!later.text().contains("stage-id-canary"));
    assert!(!later.text().contains(&"cd".repeat(32)));
    assert!(!later.text().contains("attacker"));

    app.get("/admin/settings")
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("settings.update.status", "update_available")
        .equals("settings.update.show_toast", false)
        .equals("settings.update.update.version", "1.10.0");

    Settings::apply_general(&dir, |settings| settings.update_checks_enabled = false).expect("opt out");
    let opted_out = app
        .get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await;
    opted_out
        .assert_ok()
        .assert_json_path("enabled", false)
        .assert_json_path("status", "disabled")
        .assert_json_path("phase", "idle")
        .assert_json_path("update", serde_json::Value::Null)
        .assert_json_path("show_toast", false)
        .assert_json_path("can_update", false);
    Settings::apply_general(&dir, |settings| settings.update_checks_enabled = true).expect("opt in");

    updates::save_state(
        &dir,
        &UpdateState {
            notice: Some(UpdateNotice {
                version: env!("CARGO_PKG_VERSION").into(),
                notes_url: "https://github.com/owner/cv/releases/tag/v0.1.3".into(),
                download_url: "https://github.com/owner/cv/releases/download/v0.1.3/cv".into(),
            }),
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;
    app.get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_json_path("status", "up_to_date")
        .assert_json_path("phase", "idle")
        .assert_json_path("update", serde_json::Value::Null)
        .assert_json_path("show_toast", false);

    updates::save_state(
        &dir,
        &UpdateState {
            phase: Phase::Installed {
                id: "installed-id-canary".into(),
                version: "9.9.9".into(),
            },
            last_success: Some(1_700_000_000),
            ..Default::default()
        },
    )?;
    let installed = app
        .get("/admin/update")
        .header("accept", "application/json")
        .acting_as(&owner)
        .await;
    installed
        .assert_ok()
        .assert_json_path("phase", "installed")
        .assert_json_path("installed_version", env!("CARGO_PKG_VERSION"))
        .assert_json_path("status", "up_to_date")
        .assert_json_path("update", serde_json::Value::Null)
        .assert_json_path("show_toast", true)
        .assert_json_missing_path("stage");
    assert!(!installed.text().contains("installed-id-canary"));
    assert!(!installed.text().contains("9.9.9"));

    Ok(())
}

#[laravel::test(app = local_app)]
async fn reset_preserves_security_data_and_credentials(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let backend = Arc::new(FakeBackend::new());
    let server = start_credentials(backend.clone());

    app.patch("/admin/settings/ai")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", settings().revision.to_string().as_str()),
            ("provider", "openrouter"),
            ("model", "model-a"),
            ("endpoint", ""),
            ("api_key", "secret-canary"),
            ("effort", ""),
            ("session_id", ""),
            ("clear_key", "false"),
            ("allow_session", "false"),
        ])
        .await
        .assert_redirect();
    let before = settings();

    app.patch("/admin/settings/reset")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .form([("revision", before.revision.to_string().as_str())])
        .await
        .assert_redirect();

    let after = settings();
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(after.ai, before.ai, "reset preserves AI preferences and credential ref");
    assert_eq!(after.ai_revision, before.ai_revision);
    assert_eq!(after.paths, before.paths, "reset preserves data paths");
    let enabled: bool = db::query!("SELECT password_enabled FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?
        .expect("workspace");
    assert!(enabled, "reset preserves security state");
    server.stop();
    Ok(())
}

async fn evaluated_cv() -> laravel::Result<Cv> {
    Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await
}

#[laravel::test(app = server_app)]
async fn key_change_requires_owner_password(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    let credential_server = start_server_file_credentials(&dir);
    let endpoint_one = "https://provider-one.example/v1";
    let endpoint_two = "https://provider-two.example/v1";
    let revision = settings().revision;

    // First key save is a provider/key change and requires the owner password.
    let response = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint_one,
            "api_key": "secret-file-one",
            "clear_key": false,
            "allow_session": false
        }))
        .await;
    response.assert_status(422).assert_invalid(&["current_password"]);
    assert_eq!(settings().revision, revision);
    assert!(settings().ai.is_none());
    assert!(!dir.join("server-credentials.json").exists());
    assert!(!dir.join("credentials").exists() || std::fs::read_dir(dir.join("credentials")).unwrap().next().is_none());
    assert!(!response.text().contains("secret-file-one"));

    let wrong = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint_one,
            "api_key": "secret-file-one",
            "clear_key": false,
            "allow_session": false,
            "current_password": "wrong horse battery staple"
        }))
        .await;
    wrong.assert_status(422).assert_invalid(&["current_password"]);
    assert_eq!(settings().revision, revision);
    assert!(settings().ai.is_none());
    assert!(!wrong.text().contains("secret-file-one"));

    let saved_response = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint_one,
            "api_key": "secret-file-one",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    saved_response.assert_status(303).assert_redirect_to("/admin/settings");
    let saved = settings();
    assert_eq!(saved.revision, revision + 1);
    let saved_ai = saved.ai.clone().expect("ai saved");
    assert_eq!(saved_ai.provider, AiProvider::Custom);
    assert_eq!(saved_ai.model, "model-a");
    assert_eq!(saved_ai.endpoint.as_deref(), Some(endpoint_one));
    let first_ref = saved_ai.credential_ref.clone().expect("credential reference");
    assert!(!settings_text(&dir).contains("secret-file-one"));
    assert!(!settings_text(&dir).contains(SERVER_PASSWORD));
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("server-credentials.json")).expect("backend marker"))
            .expect("backend marker json");
    assert_eq!(marker["version"], 1);
    assert_eq!(marker["backend"], "file");
    let credential_files: Vec<PathBuf> = std::fs::read_dir(dir.join("credentials"))
        .expect("credentials dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert_eq!(credential_files.len(), 1);
    assert_eq!(
        std::fs::read_to_string(&credential_files[0]).expect("stored credential"),
        "secret-file-one"
    );

    let page = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("credential.has_key", true)
        .equals("credential.storage", "file")
        .equals("credential.unavailable", false);
    assert!(!page.text().contains("secret-file-one"));
    let onboarding = server_ingress(app.get("/admin/onboarding")).acting_as(&owner).await;
    onboarding
        .assert_ok()
        .assert_inertia()
        .component("admin/Onboarding")
        .equals("panels.credential.storage", "file");

    // Absent endpoint preserves the saved endpoint, and an omitted key keeps
    // the saved key only at that same destination (a model-only change).
    let retained_response = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": saved.revision,
            "provider": "custom",
            "model": "model-b",
            "effort": "",
            "session_id": "",
            "clear_key": false,
            "allow_session": false
        }))
        .await;
    retained_response.assert_status(303);
    let retained = settings();
    assert_eq!(retained.revision, saved.revision + 1);
    let retained_ai = retained.ai.clone().expect("ai retained");
    assert_eq!(retained_ai.model, "model-b");
    assert_eq!(
        retained_ai.endpoint.as_deref(),
        Some(endpoint_one),
        "absent endpoint must preserve the saved endpoint"
    );
    assert_eq!(retained_ai.credential_ref.as_deref(), Some(first_ref.as_str()));

    // Replacing the key at the same destination requires the password.
    let before_key_change = settings_text(&dir);
    let key_change_without_password = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": retained.revision,
            "provider": "custom",
            "model": "model-b",
            "endpoint": endpoint_one,
            "api_key": "secret-file-two",
            "clear_key": false,
            "allow_session": false
        }))
        .await;
    key_change_without_password
        .assert_status(422)
        .assert_invalid(&["current_password"]);
    assert_eq!(settings_text(&dir), before_key_change);
    assert_eq!(std::fs::read_dir(dir.join("credentials")).unwrap().count(), 1);
    let key_change = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": retained.revision,
            "provider": "custom",
            "model": "model-b",
            "endpoint": endpoint_one,
            "api_key": "secret-file-two",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    key_change.assert_status(303);
    let replaced = settings();
    let replaced_ai = replaced.ai.clone().expect("replaced ai");
    assert_eq!(replaced_ai.model, "model-b");
    assert_ne!(replaced_ai.credential_ref.as_deref(), Some(first_ref.as_str()));
    let files: Vec<PathBuf> = std::fs::read_dir(dir.join("credentials"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert_eq!(files.len(), 1, "superseded credential cleared after commit");
    assert_eq!(
        std::fs::read_to_string(&files[0]).expect("replacement credential"),
        "secret-file-two"
    );
    assert!(!settings_text(&dir).contains("secret-file-two"));
    assert!(!settings_text(&dir).contains("secret-file-one"));

    // Session fallback is refused in server mode without mutating anything.
    let before_session_refusal = settings_text(&dir);
    let session_fallback = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": replaced.revision,
            "provider": "custom",
            "model": "model-b",
            "endpoint": endpoint_one,
            "api_key": "secret-session-canary",
            "clear_key": false,
            "allow_session": true,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    session_fallback.assert_status(403);
    assert_eq!(settings_text(&dir), before_session_refusal);
    assert_eq!(
        std::fs::read_to_string(&files[0]).expect("credential unchanged"),
        "secret-file-two"
    );
    assert!(!session_fallback.text().contains("secret-session-canary"));

    // A same-provider model change with a new endpoint requires the password;
    // an empty key never carries the old credential to the new destination.
    let before_endpoint = settings_text(&dir);
    let endpoint_without_password = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": replaced.revision,
            "provider": "custom",
            "model": "model-c",
            "endpoint": endpoint_two,
            "api_key": "",
            "clear_key": false,
            "allow_session": false
        }))
        .await;
    endpoint_without_password
        .assert_status(422)
        .assert_invalid(&["current_password"]);
    assert_eq!(settings_text(&dir), before_endpoint);
    let endpoint_with_wrong_password = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": replaced.revision,
            "provider": "custom",
            "model": "model-c",
            "endpoint": endpoint_two,
            "api_key": "",
            "clear_key": false,
            "allow_session": false,
            "current_password": "wrong horse battery staple"
        }))
        .await;
    endpoint_with_wrong_password
        .assert_status(422)
        .assert_invalid(&["current_password"]);
    assert_eq!(settings_text(&dir), before_endpoint);
    let endpoint_with_password = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": replaced.revision,
            "provider": "custom",
            "model": "model-c",
            "endpoint": endpoint_two,
            "api_key": "",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    endpoint_with_password.assert_status(303);
    let moved = settings();
    let moved_ai = moved.ai.expect("moved ai");
    assert_eq!(moved_ai.model, "model-c");
    assert_eq!(moved_ai.endpoint.as_deref(), Some(endpoint_two));
    assert_eq!(
        moved_ai.credential_ref, None,
        "empty key retains only the same destination"
    );
    assert!(
        std::fs::read_dir(dir.join("credentials"))
            .expect("credentials dir")
            .next()
            .is_none(),
        "superseded credential removed after destination commit"
    );
    assert!(
        !dir.join("server-credentials.json").exists(),
        "marker retired when the last credential is removed"
    );

    // Saving a new key after retirement works and records the marker again.
    let saved_again = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": moved.revision,
            "provider": "custom",
            "model": "model-d",
            "endpoint": endpoint_two,
            "api_key": "secret-file-three",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    saved_again.assert_status(303);
    let with_key = settings();
    let with_key_ai = with_key.ai.clone().expect("ai with new key");
    assert_eq!(with_key_ai.model, "model-d");
    assert_eq!(with_key_ai.endpoint.as_deref(), Some(endpoint_two));
    assert!(with_key_ai.credential_ref.is_some());
    assert!(dir.join("server-credentials.json").exists());
    let new_files: Vec<PathBuf> = std::fs::read_dir(dir.join("credentials"))
        .expect("credentials dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert_eq!(new_files.len(), 1);
    assert_eq!(
        std::fs::read_to_string(&new_files[0]).expect("new credential"),
        "secret-file-three"
    );

    // Explicit key removal requires the owner password and retires the marker.
    let before_clear = settings_text(&dir);
    let clear_without_password = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": with_key.revision,
            "provider": "custom",
            "model": "model-d",
            "endpoint": endpoint_two,
            "clear_key": true,
            "allow_session": false
        }))
        .await;
    clear_without_password
        .assert_status(422)
        .assert_invalid(&["current_password"]);
    assert_eq!(settings_text(&dir), before_clear);
    assert_eq!(
        std::fs::read_to_string(&new_files[0]).expect("credential unchanged"),
        "secret-file-three"
    );
    let clear_with_wrong_password = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": with_key.revision,
            "provider": "custom",
            "model": "model-d",
            "endpoint": endpoint_two,
            "clear_key": true,
            "allow_session": false,
            "current_password": "wrong horse battery staple"
        }))
        .await;
    clear_with_wrong_password
        .assert_status(422)
        .assert_invalid(&["current_password"]);
    assert_eq!(settings_text(&dir), before_clear);
    let clear_with_password = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": with_key.revision,
            "provider": "custom",
            "model": "model-d",
            "endpoint": endpoint_two,
            "clear_key": true,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    clear_with_password.assert_status(303);
    let cleared = settings();
    let cleared_ai = cleared.ai.expect("ai after clear");
    assert_eq!(cleared_ai.credential_ref, None);
    assert!(
        std::fs::read_dir(dir.join("credentials"))
            .expect("credentials dir")
            .next()
            .is_none(),
        "cleared credential removed"
    );
    assert!(
        !dir.join("server-credentials.json").exists(),
        "clear_key retires the backend marker"
    );
    let cleared_page = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    cleared_page
        .assert_ok()
        .assert_inertia()
        .equals("credential.has_key", false)
        .equals("credential.unavailable", false)
        .equals("credential.storage", "none");

    credential_server.stop();
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_backend_mismatch_keeps_reference_and_shows_recovery(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    let credential_server = start_server_file_credentials(&dir);
    let endpoint = "https://provider-one.example/v1";
    let revision = settings().revision;
    let saved = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint,
            "api_key": "secret-mismatch-canary",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    saved.assert_status(303);
    let before_settings = settings_text(&dir);
    let before_marker = std::fs::read(dir.join("server-credentials.json")).expect("marker");
    let credential_paths: Vec<PathBuf> = std::fs::read_dir(dir.join("credentials"))
        .expect("credentials")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert_eq!(credential_paths.len(), 1);
    let before_credential = std::fs::read(&credential_paths[0]).expect("credential bytes");
    credential_server.stop();
    drop(credential_server);
    std::thread::sleep(std::time::Duration::from_millis(100));

    // The process restarts with the other backend selection.
    let mismatched = Arc::new(CredentialStore::open_server(&dir, Backend::Os));
    let mismatch_server = app::standalone::credentials::serve(mismatched, "http-token".into(), fixture_locator(&dir))
        .expect("mismatched credential channel");

    let page_response = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    let ok = page_response.assert_ok();
    let inertia = ok.assert_inertia();
    let page = inertia.component("admin/Settings");
    page.equals("credential.unavailable", true)
        .equals("credential.has_key", false)
        .equals("credential.storage", "none");
    let recovery = page.page().props["credential"]["recovery"]
        .as_str()
        .expect("recovery instruction");
    assert!(recovery.to_ascii_lowercase().contains("restore"), "{recovery}");
    assert!(recovery.to_ascii_lowercase().contains("remove"), "{recovery}");

    let current = settings();
    let model_change = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": current.revision,
            "provider": "custom",
            "model": "model-b",
            "endpoint": endpoint,
            "clear_key": false,
            "allow_session": false
        }))
        .await;
    model_change.assert_status(503);
    let failure_text = model_change.text();
    assert!(failure_text.to_ascii_lowercase().contains("restore"), "{failure_text}");
    assert!(failure_text.to_ascii_lowercase().contains("remove"), "{failure_text}");
    assert!(!failure_text.contains("secret-mismatch-canary"));
    assert_eq!(settings_text(&dir), before_settings);
    assert_eq!(
        Settings::load(&dir)
            .expect("settings")
            .ai
            .and_then(|ai| ai.credential_ref),
        current.ai.and_then(|ai| ai.credential_ref)
    );
    assert_eq!(
        std::fs::read(&credential_paths[0]).expect("credential untouched"),
        before_credential
    );
    assert_eq!(
        std::fs::read(dir.join("server-credentials.json")).expect("marker untouched"),
        before_marker
    );
    mismatch_server.stop();
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_backend_mismatch_without_reference_is_visible_and_save_reports_recovery(
    app: Application,
) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    // A saved marker exists without any saved AI preferences or reference.
    write_private_server_marker(&dir, "file");
    let marker_bytes = std::fs::read(dir.join("server-credentials.json")).expect("marker");
    let mismatched = Arc::new(CredentialStore::open_server(&dir, Backend::Os));
    let locator = fixture_locator(&dir);
    let mismatch_server = app::standalone::credentials::serve(mismatched, "http-token".into(), locator)
        .expect("mismatched credential channel");

    let page_response = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    let ok = page_response.assert_ok();
    let inertia = ok.assert_inertia();
    let page = inertia.component("admin/Settings");
    page.equals("credential.unavailable", true)
        .equals("credential.has_key", false)
        .equals("credential.storage", "none");
    let recovery = page.page().props["credential"]["recovery"]
        .as_str()
        .expect("recovery copy without reference");
    assert!(recovery.to_ascii_lowercase().contains("restore"), "{recovery}");
    assert!(recovery.to_ascii_lowercase().contains("remove"), "{recovery}");

    let onboarding_response = server_ingress(app.get("/admin/onboarding")).acting_as(&owner).await;
    onboarding_response
        .assert_ok()
        .assert_inertia()
        .component("admin/Onboarding")
        .equals("panels.credential.unavailable", true);

    let before_settings = settings_text(&dir);
    let revision = settings().revision;
    let save = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": "https://provider-two.example/v1",
            "api_key": "secret-mismatch-canary",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    save.assert_status(503);
    let failure = save.text();
    assert!(failure.to_ascii_lowercase().contains("restore"), "{failure}");
    assert!(failure.to_ascii_lowercase().contains("remove"), "{failure}");
    assert!(!failure.contains("secret-mismatch-canary"), "{failure}");
    assert!(!failure.contains(&dir.to_string_lossy().into_owned()), "{failure}");
    assert_eq!(settings_text(&dir), before_settings);
    assert!(settings().ai.is_none(), "failed save writes no preferences");
    assert_eq!(
        std::fs::read(dir.join("server-credentials.json")).expect("marker unchanged"),
        marker_bytes
    );
    assert!(!dir.join("credentials").exists(), "mismatched backend never touched");

    let after_response = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    let after_ok = after_response.assert_ok();
    let after_inertia = after_ok.assert_inertia();
    let after_page = after_inertia.component("admin/Settings");
    after_page
        .equals("credential.unavailable", true)
        .equals("credential.has_key", false);
    let after_recovery = after_page.page().props["credential"]["recovery"]
        .as_str()
        .expect("recovery copy remains visible");
    assert!(
        after_recovery.to_ascii_lowercase().contains("restore"),
        "{after_recovery}"
    );
    mismatch_server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn local_applicant_has_no_placeholder_identity(app: Application) -> laravel::Result<()> {
    let internal_email = "owner@local.invalid";
    let contact_email = "applicant@example.org";
    let owner_user = User::factory().admin().create().await?;
    let user_id = owner_user.id;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, contact_email, contact_phone, created_at, updated_at) VALUES (1, {user_id}, false, 0, 'welcome', {contact_email}, '+1 555 0100', {now}, {now})"
    )
    .insert()
    .await?;
    let _ = internal_email;

    let cv = evaluated_cv().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/local-applicant",
        original_url: "https://example.com/jobs/local-applicant",
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: None,
        error: None::<String>,
        fetched_at: None,
    })
    .await?;
    create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 3.0,
        decision: Decision::Consider,
        archetype: "ai",
        confidence: Confidence::Medium,
        summary: "Strong fit",
        evaluation: laravel::db::Json(serde_json::from_value(json!({
            "score": 3.0, "decision": "consider", "archetype": "ai",
            "confidence": "medium", "summary": "Strong fit",
            "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: laravel::now().timestamp(),
    })
    .await?;
    let run = create!(ApplyRun {
        user_id: owner_user.id,
        pipeline_id: pipeline.id,
        status: ApplyRunStatus::Queued,
        phase: 1,
        steps: laravel::db::Json(Vec::<app::models::ApplyRunStep>::new()),
    })
    .await?;

    let session = app::actions::application::prepare(&run)
        .await?
        .expect("prepared session");
    assert!(
        !session.system.contains(&owner_user.email),
        "login identity must not become the applicant identity"
    );
    assert!(
        session.system.contains(contact_email),
        "applicant contact email comes from the standalone contact fields"
    );
    assert!(session.system.contains(&cv.full_name), "evaluated CV name is retained");
    let _ = app;
    let _ = AiProvider::OpenRouter;
    Ok(())
}

#[laravel::test(app = server_surface_app)]
async fn server_settings_show_controls_and_hide_desktop_only(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    db::query!("UPDATE local_workspaces SET onboarding_step = 'browser' WHERE id = 1")
        .update()
        .await?;

    let page = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("serverMode", true)
        .equals("remoteBrowserUrl", "https://browser.example.com")
        .equals("serverOriginUrl", SERVER_ORIGIN)
        .equals("settings.general.open_browser_on_launch", false)
        .equals("settings.general.login_startup", false)
        .equals("settings.general.notifications", false)
        .equals("settings.browser.window", "visible")
        .equals("settings.browser.display", ":1")
        .equals("settings.browser.state", "missing")
        .equals("settings.browser.executable", json!(null))
        .equals("settings.browser.detected_executable", json!(null))
        .equals("settings.network.http_port", 49737)
        .equals("settings.network.reverb_port", 49738)
        .equals("settings.network.chrome_port", 49739)
        .equals("settings.network.port_fallback", false)
        .equals("settings.network.worker_concurrency", 3)
        .has_count("paths", 0);
    let text = page.text();
    assert!(
        !text.contains("secret-chrome-canary"),
        "server props leaked executable path: {text}"
    );
    assert!(
        !text.contains(&dir.to_string_lossy().into_owned()),
        "server props leaked config path: {text}"
    );

    let onboarding = server_ingress(app.get("/admin/onboarding")).acting_as(&owner).await;
    onboarding
        .assert_ok()
        .assert_inertia()
        .component("admin/Onboarding")
        .equals("serverMode", true)
        .equals("remoteBrowserUrl", "https://browser.example.com")
        .equals("serverOriginUrl", SERVER_ORIGIN)
        .equals("step", "browser")
        .equals("browserDetected", false)
        .equals("panels.settings.browser.display", ":1")
        .equals("panels.settings.browser.window", "visible")
        .equals("panels.settings.browser.executable", json!(null));

    server_ingress(app.get("/admin/settings"))
        .await
        .assert_redirect_to("/admin/login");
    server_ingress(app.get("/admin/onboarding"))
        .await
        .assert_redirect_to("/admin/login");
    Ok(())
}

#[laravel::test(app = server_invalid_remote_app)]
async fn server_remote_browser_url_requires_validated_launch_config(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let page = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("serverMode", true)
        .equals("remoteBrowserUrl", json!(null))
        .equals("serverOriginUrl", SERVER_ORIGIN);
    assert!(!page.text().contains("browser.example.com"));
    Ok(())
}

#[laravel::test(app = server_surface_app)]
async fn remote_browser_link_appears_only_with_configured_https_origin(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    for path in ["/admin", "/admin/scheduled-scans"] {
        let page = server_ingress(app.get(path)).acting_as(&owner).await;
        page.assert_ok()
            .assert_inertia()
            .equals("serverMode", true)
            .equals("remoteBrowserUrl", "https://browser.example.com");
        let text = page.text();
        assert!(!text.contains("token"), "{path} shared a query token: {text}");
    }
    Ok(())
}

#[laravel::test(app = server_query_remote_app)]
async fn remote_browser_url_rejects_query_and_token_in_props(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let page = server_ingress(app.get("/admin/scheduled-scans"))
        .acting_as(&owner)
        .await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/ScheduledScans")
        .equals("serverMode", true)
        .equals("remoteBrowserUrl", json!(null));
    let text = page.text();
    assert!(
        !text.contains("browser.example.com"),
        "invalid remote URL leaked: {text}"
    );
    assert!(
        !text.contains("secret-viewer-token"),
        "remote query token leaked: {text}"
    );
    Ok(())
}

#[laravel::test(app = server_surface_app)]
async fn job_finishing_with_no_listener_stays_successful_and_error_is_readable_after_reconnect(
    app: Application,
) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let cv = Cv::query().first_or_fail().await?;
    assert!(
        app::models::LocalSession::active_audiences(owner.id).await?.is_empty(),
        "no owner session is listening"
    );
    let run = create!(app::models::ScanRun {
        user_id: owner.id,
        cv_id: cv.id,
        input: laravel::db::Json(vec!["https://example.com/jobs/login-wall".into()]),
    })
    .await?;
    let broadcasts = laravel::broadcast::fake();

    let run = app::services::job_scan::runs::execute_scan_run(run, &LoginWallSource, &cv).await?;

    assert_eq!(run.status, app::models::ScanRunStatus::Completed);
    assert_eq!(run.skipped, 1);
    let expected = app::services::human_help::manual_sign_in_message();
    assert_eq!(run.error.as_deref(), Some(expected.as_str()));
    broadcasts.assert_nothing_broadcasted();

    let response = server_ingress(app.get("/admin")).acting_as(&owner).await;
    let ok = response.assert_ok();
    let page = ok.assert_inertia();
    page.component("admin/Dashboard");
    let runs = page.page().props["scan_runs"].as_array().expect("scan_runs prop");
    assert_eq!(runs[0]["status"], "completed");
    assert_eq!(runs[0]["error"].as_str(), Some(expected.as_str()));
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_rejects_desktop_mutations_even_when_submitted_directly(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    plant_server_generation(&dir);
    let before_text = settings_text(&dir);
    let before_bytes = std::fs::read(dir.join("settings.json")).expect("settings bytes");
    let before_revision = settings().revision;

    // Mixed general form: forbidden desktop field rejects allowed contact fields too.
    server_ingress(app.patch("/admin/settings/general"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": before_revision,
            "contact_name": "Should Not Save",
            "open_browser_on_launch": false
        }))
        .await
        .assert_status(403);
    server_ingress(app.patch("/admin/settings/general"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", before_revision.to_string().as_str()),
            ("login_startup", "true"),
        ])
        .await
        .assert_status(403);
    server_ingress(app.patch("/admin/settings/general"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", before_revision.to_string().as_str()),
            ("notifications", "false"),
        ])
        .await
        .assert_status(403);

    // Fixed server ports and fallback are rejected even when mixed with allowed fields.
    server_ingress(app.patch("/admin/settings/network"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": before_revision,
            "http_port": 50100,
            "worker_concurrency": 4
        }))
        .await
        .assert_status(403);
    server_ingress(app.patch("/admin/settings/network"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", before_revision.to_string().as_str()),
            ("port_fallback", "false"),
        ])
        .await
        .assert_status(403);

    server_ingress(app.patch("/admin/settings/reset"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .form([("revision", before_revision.to_string().as_str())])
        .await
        .assert_status(403);

    server_ingress(app.patch("/admin/settings/browser"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": before_revision,
            "browser_window": "headless",
            "browser_timeout_seconds": 40
        }))
        .await
        .assert_status(403);
    server_ingress(app.patch("/admin/settings/browser"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .form([
            ("revision", before_revision.to_string().as_str()),
            ("browser_window", "visible"),
        ])
        .await
        .assert_status(403);

    server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": before_revision,
            "provider": "openrouter",
            "model": "openai/gpt-4o-mini",
            "session_id": "session-override-canary"
        }))
        .await
        .assert_status(403);
    server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": before_revision,
            "provider": "openrouter",
            "model": "openai/gpt-4o-mini",
            "allow_session": true
        }))
        .await
        .assert_status(403);

    for action in [
        "move-data",
        "open-data",
        "export-workspace",
        "inspect-workspace",
        "clear-cache",
        "quit",
        "force-quit",
        "open-dashboard",
        "open-logs",
    ] {
        let response = server_ingress(app.post("/admin/service-actions"))
            .header("origin", SERVER_ORIGIN)
            .header("accept", "application/json")
            .acting_as(&owner)
            .json(json!({
                "action": action,
                "destination": "/attacker",
                "current_password": SERVER_PASSWORD
            }))
            .await;
        response.assert_status(403);
        assert!(!response.text().contains(SERVER_PASSWORD));
    }

    // Restore confirmation is no longer blanket-denied in server mode, but
    // without a bound preview/transfer it is refused before enqueueing.
    server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "action": "confirm-restore",
            "destination": "/attacker",
            "current_password": SERVER_PASSWORD
        }))
        .await
        .assert_status(422);
    assert!(
        server_inbox_actions(&dir).is_empty(),
        "unbound restore confirmation must not enqueue work"
    );

    server_ingress(app.delete("/admin/settings/password"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .form([("current_password", SERVER_PASSWORD)])
        .await
        .assert_status(403);

    assert_eq!(settings().revision, before_revision);
    assert_eq!(
        std::fs::read(dir.join("settings.json")).expect("settings bytes after"),
        before_bytes
    );
    assert_eq!(settings_text(&dir), before_text);
    assert!(
        server_inbox_actions(&dir).is_empty(),
        "rejected actions must not enqueue work"
    );
    let workspace = app::models::LocalWorkspace::find_or_fail(1).await?;
    assert_eq!(
        workspace.contact_name, None,
        "mixed forbidden general form wrote nothing"
    );
    let password_enabled: bool = db::query!("SELECT password_enabled FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?
        .expect("workspace");
    assert!(password_enabled);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_keeps_ordinary_preferences_usable(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let revision = settings().revision;

    server_ingress(app.patch("/admin/settings/general"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": revision,
            "contact_name": "Server Applicant",
            "contact_email": "server@example.org",
            "contact_phone": "+1 555 0101",
            "scheduled_scans": false,
            "update_checks_enabled": false
        }))
        .await
        .assert_redirect();
    let after_general = settings();
    assert_eq!(after_general.revision, revision + 1);
    assert!(!after_general.scheduled_scans);
    assert!(!after_general.update_checks_enabled);
    let workspace = app::models::LocalWorkspace::find_or_fail(1).await?;
    assert_eq!(workspace.contact_name.as_deref(), Some("Server Applicant"));

    server_ingress(app.patch("/admin/settings/browser"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": after_general.revision,
            "browser_mode": "http",
            "browser_timeout_seconds": 45,
            "browser_settle_ms": 500
        }))
        .await
        .assert_redirect();
    let after_browser = settings();
    assert_eq!(after_browser.revision, after_general.revision + 1);
    assert_eq!(after_browser.browser_mode, app::standalone::settings::BrowserMode::Http);
    assert_eq!(after_browser.browser_timeout_seconds, 45);
    assert_eq!(after_browser.browser_settle_ms, 500);

    server_ingress(app.patch("/admin/settings/network"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({
            "revision": after_browser.revision,
            "worker_concurrency": 5
        }))
        .await
        .assert_redirect();
    let after_network = settings();
    assert_eq!(after_network.revision, after_browser.revision + 1);
    assert_eq!(after_network.worker_concurrency, 5);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_service_restart_requires_password(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let other = User::factory().create().await?;
    let dir = dir_of();
    plant_server_generation(&dir);

    server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .json(json!({ "action": "restart" }))
        .await
        .assert_status(401);

    server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&other)
        .json(json!({ "action": "restart", "current_password": SERVER_PASSWORD }))
        .await
        .assert_status(403);
    assert!(server_inbox_actions(&dir).is_empty());

    server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "restart" }))
        .await
        .assert_status(422)
        .assert_invalid(&["current_password"]);
    assert!(server_inbox_actions(&dir).is_empty());

    let wrong = server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "restart", "current_password": "wrong horse battery staple" }))
        .await;
    wrong.assert_status(422).assert_invalid(&["current_password"]);
    assert!(server_inbox_actions(&dir).is_empty());

    let accepted = server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "restart", "current_password": SERVER_PASSWORD }))
        .await;
    accepted
        .assert_ok()
        .assert_json_path("action", "restart")
        .assert_json_path("status", "accepted");
    assert!(!accepted.text().contains(SERVER_PASSWORD));
    let messages = server_inbox_actions(&dir);
    assert!(messages.iter().any(|message| message.contains("\"restart\"")));
    assert!(messages.iter().all(|message| !message.contains(SERVER_PASSWORD)));
    Ok(())
}

#[cfg(unix)]
#[laravel::test(app = server_browser_app)]
async fn browser_actions_use_fixed_server_profile(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    let profile = dir.join("browser-profile");

    let detect = server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "detect-browser" }))
        .await;
    detect.assert_ok().assert_json_path("status", "detected");
    assert!(!detect.text().contains(&dir.to_string_lossy().into_owned()));
    assert!(!detect.text().contains("stub-chrome"));
    assert!(!detect.text().contains("\"executable\""));
    assert!(!detect.text().contains("\"detected_executable\""));

    let served = app::standalone::settings::automation_browser_settings(&settings(), profile.clone(), 51236)
        .expect("server browser settings");
    assert_eq!(served.debug_port, 49739);
    assert_eq!(served.profile_dir, profile);
    assert_eq!(served.window, app::services::browser::BrowserWindow::Visible);
    assert!(served.ws_url.is_none());
    assert!(!served.no_sandbox);
    let loopback_free = std::net::TcpListener::bind(("127.0.0.1", 49739)).is_ok();
    let wildcard_free = std::net::TcpListener::bind(("0.0.0.0", 49739)).is_ok();
    let port_free = loopback_free && wildcard_free;

    let response = server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "test-browser" }))
        .await;
    response.assert_ok();
    let body = response.json();
    assert_ne!(body["status"], "ok");
    let message = body["message"].as_str().unwrap_or_default().to_ascii_lowercase();
    assert!(
        message.contains("unavailable") || message.contains("display"),
        "recoverable browser message expected: {message}"
    );
    assert!(!response.text().contains(&dir.to_string_lossy().into_owned()));
    assert!(!response.text().contains("stub-chrome"));
    assert!(!response.text().contains("49739"));

    if port_free {
        let args = std::fs::read_to_string(dir.join("browser-launch.log"))
            .unwrap_or_else(|error| panic!("browser launch args: {error}; response: {}", response.text()));
        assert!(
            args.lines().any(|line| line == "--remote-debugging-port=49739"),
            "server browser must use pinned port 49739: {args}"
        );
        assert!(
            args.lines()
                .any(|line| line == format!("--user-data-dir={}", profile.display())),
            "server browser must use the configured server profile: {args}"
        );
        assert!(!args.contains("--headless"), "server browser stays visible: {args}");
        assert!(!args.contains("--no-sandbox"), "server browser keeps sandbox: {args}");
        assert!(!args.contains("51234") && !args.contains("51236"));
        if let Ok(pid) = std::fs::read_to_string(dir.join("browser-launch.pid"))
            && let Ok(pid) = pid.trim().parse::<u32>()
        {
            let _ = std::process::Command::new("kill").arg(pid.to_string()).status();
        }
    } else {
        assert!(
            !dir.join("browser-launch.log").exists(),
            "occupied pinned port must not launch a fallback browser"
        );
    }
    Ok(())
}

#[cfg(unix)]
#[laravel::test(app = server_browser_no_display_app)]
async fn browser_actions_absent_display_returns_recoverable_status(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    let onboarding = server_ingress(app.get("/admin/onboarding")).acting_as(&owner).await;
    onboarding
        .assert_ok()
        .assert_inertia()
        .component("admin/Onboarding")
        .equals("serverMode", true)
        .equals("browserDetected", false)
        .equals("panels.settings.browser.display", json!(null))
        .equals("panels.settings.browser.state", "unavailable");
    for action in ["detect-browser", "test-browser", "open-browser"] {
        let response = server_ingress(app.post("/admin/service-actions"))
            .header("origin", SERVER_ORIGIN)
            .header("accept", "application/json")
            .acting_as(&owner)
            .json(json!({ "action": action }))
            .await;
        response.assert_ok().assert_json_path("status", "unavailable");
        let message = response.json()["message"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(message.contains("display"), "{action}: {message}");
        assert!(message.contains("retry"), "{action}: {message}");
    }
    assert!(
        !dir.join("browser-launch.log").exists(),
        "absent display must not launch the browser"
    );
    Ok(())
}

#[laravel::test(app = server_surface_app)]
async fn server_runtime_status_browser_is_live_and_safe_in_props(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    plant_server_generation(&dir);
    let generation = dir.join("generations").join(SERVER_GENERATION);
    std::fs::create_dir_all(&generation).expect("generation dir");
    let status = json!({
        "generation": SERVER_GENERATION,
        "ports": { "http": 49737, "reverb": 49738, "chrome": 49739 },
        "services": [],
        "revision": settings().revision,
        "browser": { "running": true, "state": "ready", "display": ":1" },
        "pid": 424242,
        "debug_url": "ws://127.0.0.1:49739/devtools/browser/secret-canary",
        "profile": "/secret/browser-profile"
    });
    std::fs::write(generation.join("status.json"), status.to_string()).expect("status json");

    let page = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("runtimeStatus.browser.running", true)
        .equals("runtimeStatus.browser.state", "ready")
        .equals("runtimeStatus.browser.display", ":1")
        .equals("settings.browser.state", "ready")
        .equals("settings.browser.display", ":1");
    let text = page.text();
    for forbidden in ["424242", "secret-canary", "ws://", "/secret/browser-profile"] {
        assert!(!text.contains(forbidden), "runtime props leaked {forbidden}: {text}");
    }
    let onboarding = server_ingress(app.get("/admin/onboarding")).acting_as(&owner).await;
    onboarding
        .assert_ok()
        .assert_inertia()
        .component("admin/Onboarding")
        .equals("panels.runtimeStatus.browser.running", true)
        .equals("panels.runtimeStatus.browser.state", "ready")
        .equals("panels.runtimeStatus.browser.display", ":1")
        .equals("panels.settings.browser.state", "ready");
    let text = onboarding.text();
    for forbidden in ["424242", "secret-canary", "ws://", "/secret/browser-profile"] {
        assert!(!text.contains(forbidden), "onboarding props leaked {forbidden}: {text}");
    }
    Ok(())
}

#[cfg(unix)]
#[laravel::test(app = server_browser_app)]
async fn server_live_browser_status_overrides_static_detection(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    plant_server_generation(&dir);
    let generation = dir.join("generations").join(SERVER_GENERATION);
    std::fs::create_dir_all(&generation).expect("generation dir");
    let status = json!({
        "generation": SERVER_GENERATION,
        "ports": { "http": 49737, "reverb": 49738, "chrome": 49739 },
        "services": [],
        "revision": settings().revision,
        "browser": { "running": false, "state": "unavailable", "display": ":1" }
    });
    std::fs::write(generation.join("status.json"), status.to_string()).expect("status json");

    let page = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("settings.browser.state", "unavailable")
        .equals("settings.browser.display", ":1")
        .equals("runtimeStatus.browser.running", false)
        .equals("runtimeStatus.browser.state", "unavailable")
        .equals("runtimeStatus.browser.display", ":1");
    let text = page.text();
    let config_root = dir.to_string_lossy().into_owned();
    for forbidden in [
        "stub-chrome",
        "browser-launch.log",
        "browser-launch.pid",
        config_root.as_str(),
    ] {
        assert!(
            !text.contains(forbidden),
            "live server props leaked {forbidden}: {text}"
        );
    }

    let onboarding = server_ingress(app.get("/admin/onboarding")).acting_as(&owner).await;
    onboarding
        .assert_ok()
        .assert_inertia()
        .component("admin/Onboarding")
        .equals("browserDetected", false)
        .equals("panels.settings.browser.state", "unavailable")
        .equals("panels.runtimeStatus.browser.running", false)
        .equals("panels.runtimeStatus.browser.state", "unavailable")
        .equals("panels.runtimeStatus.browser.display", ":1");
    Ok(())
}

#[cfg(unix)]
#[laravel::test(app = server_browser_no_display_app)]
async fn server_test_browser_resets_supervisor_browser_backoff(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    plant_server_generation(&dir);
    let response = server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "test-browser" }))
        .await;
    response.assert_ok().assert_json_path("status", "unavailable");
    let actions = server_inbox_actions(&dir);
    assert!(
        actions.iter().any(|message| message.contains("\"retry\"")),
        "explicit Test browser resets supervisor browser backoff: {actions:?}"
    );
    assert!(actions.iter().all(|message| !message.contains("49739")));
    Ok(())
}

#[laravel::test(app = local_app)]
async fn desktop_credential_view_without_reference_skips_store_probe(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let backend = Arc::new(FakeBackend::new());
    let server = start_credentials(backend.clone());
    let page = app.get("/admin/settings").acting_as(&owner).await;
    page.assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("credential.has_key", false)
        .equals("credential.unavailable", false)
        .equals("credential.storage", "none");
    assert_eq!(
        backend.get_calls(),
        0,
        "desktop without a saved reference must not probe a dummy store account"
    );
    server.stop();
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_file_credentials_root_failure_serves_with_recovery_and_keeps_reference(
    app: Application,
) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    let endpoint = "https://provider-one.example/v1";
    let mut prefs = Settings::load(&dir).expect("settings");
    prefs.ai = Some(app::standalone::settings::AiPreferences {
        provider: AiProvider::Custom,
        model: "model-a".into(),
        endpoint: Some(endpoint.into()),
        effort: None,
        session_id: None,
        evaluation_timeout_seconds: 300,
        credential_ref: Some("kept-reference".into()),
    });
    prefs.write(&dir, prefs.revision).expect("settings write");
    let before_settings = settings_text(&dir);
    let credentials = dir.join("credentials");
    std::fs::create_dir(&credentials).expect("credentials root");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o755)).expect("loose root");
    }
    let store = Arc::new(CredentialStore::open_server(&dir, Backend::File));
    assert!(!store.is_server_ready());
    assert!(
        !store.server_startup_fatal(),
        "selected file backend root failure must keep the server serving"
    );
    let credential_server = app::standalone::credentials::serve(store, "http-token".into(), fixture_locator(&dir))
        .expect("credential channel");

    // Public CV and admin routes keep serving while credentials are unavailable.
    server_ingress(app.get("/")).await.assert_ok();
    server_ingress(app.get("/admin/login")).await.assert_ok();
    let page_response = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    let ok = page_response.assert_ok();
    let inertia = ok.assert_inertia();
    let page = inertia.component("admin/Settings");
    page.equals("credential.unavailable", true)
        .equals("credential.has_key", false)
        .equals("credential.storage", "none");
    let recovery = page.page().props["credential"]["recovery"]
        .as_str()
        .expect("recovery instruction")
        .to_owned();
    let lower = recovery.to_ascii_lowercase();
    assert!(lower.contains("directory"), "{recovery}");
    assert!(lower.contains("permissions"), "{recovery}");
    assert!(!recovery.contains(&dir.to_string_lossy().into_owned()), "{recovery}");
    assert!(!recovery.contains("kept-reference"), "{recovery}");

    // A write fails cleanly without dropping the stored reference or writing plaintext.
    let revision = settings().revision;
    let failed = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint,
            "api_key": "secret-write-canary",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    failed.assert_status(503);
    let body = failed.text();
    assert!(!body.contains("secret-write-canary"), "{body}");
    assert!(!body.contains(&dir.to_string_lossy().into_owned()), "{body}");
    assert!(body.to_ascii_lowercase().contains("directory"), "{body}");
    assert_eq!(settings_text(&dir), before_settings);
    assert_eq!(
        settings().ai.and_then(|ai| ai.credential_ref).as_deref(),
        Some("kept-reference")
    );
    assert!(
        std::fs::read_dir(&credentials)
            .expect("credentials root")
            .next()
            .is_none(),
        "failed write creates no credential file"
    );
    credential_server.stop();
    Ok(())
}

#[cfg(unix)]
#[laravel::test(app = server_browser_app)]
async fn server_profile_preparation_errors_are_generic_and_pathless(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    let profile = dir.join("browser-profile");
    std::fs::write(&profile, b"blocked profile path").expect("block profile path");
    let response = server_ingress(app.post("/admin/service-actions"))
        .header("origin", SERVER_ORIGIN)
        .header("accept", "application/json")
        .acting_as(&owner)
        .json(json!({ "action": "test-browser" }))
        .await;
    response.assert_ok().assert_json_path("status", "unavailable");
    let body = response.text();
    assert!(
        body.contains("automation browser is unavailable"),
        "generic browser failure expected: {body}"
    );
    assert!(!body.contains(&dir.to_string_lossy().into_owned()), "{body}");
    assert!(!body.contains("browser-profile"), "{body}");
    Ok(())
}

#[cfg(debug_assertions)]
#[laravel::test(app = server_app)]
async fn server_apply_conflict_messages_avoid_hidden_resume_instruction(app: Application) -> laravel::Result<()> {
    use app::services::application::tabs::TabInfo;

    let owner = server_owner().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/1",
        original_url: "https://example.com/jobs/1",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None,
        error: None::<String>,
        fetched_at: None,
    })
    .await?;
    let run = create!(ApplyRun {
        user_id: owner.id,
        pipeline_id: pipeline.id,
        status: ApplyRunStatus::NeedsHuman,
        phase: 1,
        target_id: Some("gone-tab".to_string()),
        current_url: Some("https://example.com/jobs/1/apply".to_string()),
        message: Some("Needs you.".to_string()),
        steps: laravel::db::Json(Vec::<app::models::ApplyRunStep>::new()),
    })
    .await?;
    let _tabs = app::testing::apply_tabs_override_for(
        run.id,
        vec![
            TabInfo {
                target_id: "child-1".into(),
                opener_id: Some("gone-tab".into()),
                url: Some("https://example.com/apply/1".into()),
            },
            TabInfo {
                target_id: "child-2".into(),
                opener_id: Some("gone-tab".into()),
                url: Some("https://example.com/apply/2".into()),
            },
        ],
    );

    server_ingress(app.get(format!("/admin/pipelines/{}", pipeline.id)))
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_json_path("apply_run_tab", "ambiguous");
    let response = server_ingress(app.post(format!("/admin/apply-runs/{}/resume", run.id)))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .await;
    response
        .assert_conflict()
        .assert_json_path("tab_state", "ambiguous")
        .assert_json_path("message", app::services::application::AMBIGUOUS_TABS_SERVER_MESSAGE);
    assert!(
        !response.text().to_ascii_lowercase().contains("click resume"),
        "server conflict must not point at a hidden Resume button"
    );
    assert_eq!(
        ApplyRun::find_or_fail(run.id).await?.message.as_deref(),
        Some(app::services::application::AMBIGUOUS_TABS_SERVER_MESSAGE)
    );
    Ok(())
}

#[laravel::test(app = server_app)]
async fn server_credential_cleanup_failure_is_reported_and_retried(app: Application) -> laravel::Result<()> {
    let owner = server_owner().await?;
    let dir = dir_of();
    plant_server_generation(&dir);
    let credential_server = start_server_file_credentials(&dir);
    let endpoint = "https://provider-one.example/v1";
    let saved = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": settings().revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint,
            "api_key": "secret-cleanup-canary",
            "clear_key": false,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    saved.assert_status(303);
    let current = settings();
    assert!(current.ai.as_ref().and_then(|ai| ai.credential_ref.as_ref()).is_some());
    let marker = dir.join("server-credentials.json");
    assert!(marker.exists());
    std::fs::remove_file(&marker).expect("remove marker file");
    std::fs::create_dir(&marker).expect("block marker retirement");

    let clear = server_ingress(app.patch("/admin/settings/ai"))
        .header("origin", SERVER_ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "revision": current.revision,
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint,
            "clear_key": true,
            "allow_session": false,
            "current_password": SERVER_PASSWORD
        }))
        .await;
    clear
        .assert_status(303)
        .assert_redirect_to("/admin/settings")
        .assert_session_has(
            "status",
            "AI settings saved. Restarting services to activate the new AI destination. Credential cleanup is pending and will be retried on next launch.",
        );
    let cleared = settings();
    assert_eq!(cleared.ai.as_ref().and_then(|ai| ai.credential_ref.as_ref()), None);
    assert!(marker.is_dir(), "failed marker retirement stays for retry");

    // Retrying cleanup still fails visibly without claiming a clean empty state.
    let failed_cleanup = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    failed_cleanup
        .assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("credential.unavailable", true)
        .equals("credential.has_key", false);

    // Removing the obstacle lets the next state pass retire the marker.
    std::fs::remove_dir(&marker).expect("unblock marker retirement");
    let recovered = server_ingress(app.get("/admin/settings")).acting_as(&owner).await;
    recovered
        .assert_ok()
        .assert_inertia()
        .component("admin/Settings")
        .equals("credential.unavailable", false)
        .equals("credential.has_key", false)
        .equals("credential.storage", "none");
    assert!(!marker.exists(), "state retry retires the orphan marker");
    credential_server.stop();
    Ok(())
}
