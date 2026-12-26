use std::path::{Path, PathBuf};

use laravel::inertia::{self, Page};
use laravel::prelude::*;
use laravel::validation::InvalidInput;
use serde::Serialize;

use crate::config::services::{
    AiProtocol, AiProvider, DEFAULT_EVALUATION_TIMEOUT_SECONDS, RuntimePaths, validate_standalone_endpoint,
};
use crate::http::handlers::admin::requests::settings::UpdateSettings;
use crate::http::handlers::admin::service_actions::maintenance_http_error;
use crate::http::middleware::confirm_owner_password;
use crate::models::{LocalWorkspace, User};
use crate::standalone::control::{Action, BrowserCheck, BrowserState, Control, RuntimeStatus, ServiceStatus};
use crate::standalone::credentials::{self, CredentialError, CredentialOps, CredentialState};
use crate::standalone::paths::{Paths, Roots};
use crate::standalone::server::MaintenanceLock;
use crate::standalone::settings::{
    BrowserMode, BrowserWindowPref, Settings, SettingsApplyError, SettingsChange, port_field_error,
};
use crate::standalone::updates::Failure;

/// Explicit allowlist view of standalone settings for the browser.
/// Actual configuration and installation secrets are never serialized:
/// no credential reference, no secrets file, no environment dump.
#[derive(Serialize)]
pub struct SettingsView {
    pub revision: u64,
    pub ai_revision: u64,
    pub general: GeneralView,
    pub ai: Option<AiView>,
    pub browser: BrowserView,
    pub network: NetworkView,
    pub defaults: DefaultsView,
    pub update: UpdateView,
}

/// Sanitized About/update surface: installed version, check status, the
/// opt-out flag, and at most one visible notice (version + the locally
/// built notes/download links). No repository slug, titles, or other
/// server-supplied release text ever reaches this view.
#[derive(Serialize)]
pub struct UpdateView {
    pub installed_version: String,
    pub enabled: bool,
    pub configured: bool,
    pub status: String,
    pub last_checked_at: Option<i64>,
    pub update: Option<crate::standalone::updates::UpdateNotice>,
    pub phase: String,
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub failure: Option<Failure>,
    pub can_update: bool,
    pub show_toast: bool,
    pub outcome: Option<crate::standalone::restore::MaintenanceOutcome>,
}

pub(super) fn update_view(settings: &Settings, config: &Path, runtime: &RuntimePaths) -> UpdateView {
    use crate::standalone::updates::{self, Phase, Target};

    let state = updates::load_state(config);
    let slug = updates::configured_repository(runtime.release_repository.as_deref());
    let configured = slug.is_some();
    let target = Target::current();
    let available = if settings.update_checks_enabled && !matches!(state.phase, Phase::Installed { .. }) {
        match (slug.as_deref(), updates::current_version(), target) {
            (Some(slug), Some(current), Some(target)) => updates::available_notice(&state, slug, &current, target),
            _ => None,
        }
    } else {
        None
    };
    let visible_toast = updates::visible_notice(&state)
        .zip(available.as_ref())
        .is_some_and(|(visible, notice)| visible.version == notice.version);
    let installed_phase = matches!(state.phase, Phase::Installed { .. });
    let (phase, received_bytes, total_bytes, failure) = match &state.phase {
        Phase::Idle => ("idle", 0, None, None),
        Phase::Checking => ("checking", 0, None, None),
        Phase::Downloading { received, total, .. } => ("downloading", *received, *total, None),
        Phase::Ready(stage) => {
            let matches_notice = available.as_ref().is_some_and(|notice| {
                stage.version == notice.version && target.is_some_and(|target| stage.asset == target.asset_name())
            });
            if matches_notice {
                ("ready", 0, None, None)
            } else {
                ("idle", 0, None, None)
            }
        }
        Phase::Installing { .. } => ("installing", 0, None, None),
        Phase::Installed { .. } => ("installed", 0, None, None),
        Phase::Failed(failure) => ("failed", 0, None, Some(*failure)),
    };
    let status = if !settings.update_checks_enabled {
        "disabled"
    } else if !configured {
        "unavailable"
    } else if available.is_some() {
        "update_available"
    } else if state.last_success.is_some() || installed_phase {
        "up_to_date"
    } else {
        "not_checked"
    };
    let can_update = settings.update_checks_enabled && updates::compiled_repository().is_some() && target.is_some();
    let show_toast = settings.update_checks_enabled && (installed_phase || (available.is_some() && visible_toast));
    let outcome = crate::standalone::restore::load_maintenance_outcome(config)
        .ok()
        .flatten();
    UpdateView {
        installed_version: env!("CARGO_PKG_VERSION").to_string(),
        enabled: settings.update_checks_enabled,
        configured,
        status: status.to_string(),
        last_checked_at: state.last_success,
        update: available,
        phase: phase.to_string(),
        received_bytes,
        total_bytes,
        failure,
        can_update,
        show_toast,
        outcome,
    }
}

#[derive(Serialize)]
pub struct GeneralView {
    pub contact_name: Option<String>,
    pub contact_email: Option<String>,
    pub contact_phone: Option<String>,
    pub open_browser_on_launch: bool,
    pub login_startup: bool,
    pub notifications: bool,
    pub scheduled_scans: bool,
    pub update_checks_enabled: bool,
}

#[derive(Serialize)]
pub struct AiView {
    pub provider: String,
    pub model: String,
    pub endpoint: Option<String>,
    pub effort: Option<String>,
    pub session_id: Option<String>,
    pub evaluation_timeout_seconds: u32,
}

#[derive(Serialize)]
pub struct BrowserView {
    pub mode: String,
    pub window: String,
    pub timeout_seconds: u32,
    pub settle_ms: u32,
    pub executable: Option<String>,
    pub detected_executable: Option<String>,
    pub state: Option<String>,
    pub display: Option<String>,
}

#[derive(Serialize)]
pub struct NetworkView {
    pub http_port: u16,
    pub reverb_port: u16,
    pub chrome_port: u16,
    pub port_fallback: bool,
    pub worker_concurrency: u32,
}

#[derive(Serialize)]
pub struct DefaultsView {
    pub http_port: u16,
    pub reverb_port: u16,
    pub chrome_port: u16,
    pub port_fallback: bool,
    pub worker_concurrency: u32,
    pub browser_mode: String,
    pub browser_window: String,
    pub browser_timeout_seconds: u32,
    pub browser_settle_ms: u32,
    pub open_browser_on_launch: bool,
    pub login_startup: bool,
    pub notifications: bool,
    pub scheduled_scans: bool,
    pub update_checks_enabled: bool,
    pub evaluation_timeout_seconds: u32,
}

#[derive(Serialize)]
pub struct ProviderView {
    pub slug: String,
    pub label: String,
    pub preset_url: Option<String>,
    pub protocol: String,
}

#[derive(Serialize)]
pub struct PathView {
    pub kind: String,
    pub label: String,
    pub path: String,
    pub exists: bool,
    pub byte_size: u64,
}

#[derive(Serialize)]
pub struct SecurityView {
    pub password_enabled: bool,
}

/// The sanitized settings slices the onboarding wizard reuses: exactly
/// what the Settings page serializes for its AI, browser, and security
/// panels, and nothing more.
#[derive(Serialize)]
pub(crate) struct PanelsView {
    pub settings: SettingsView,
    pub providers: Vec<ProviderView>,
    pub credential: CredentialState,
    pub security: SecurityView,
    #[serde(rename = "runtimeStatus")]
    pub runtime_status: RuntimeStatus,
}

fn server_browser_state(settings: &Settings, display: Option<&str>) -> &'static str {
    let executable = match &settings.browser_executable {
        Some(path) if path.is_absolute() => path.is_file(),
        _ => detected_executable().is_some(),
    };
    if !executable {
        "missing"
    } else if display.is_none() {
        "unavailable"
    } else {
        "ready"
    }
}

fn browser_state_name(state: BrowserState) -> &'static str {
    match state {
        BrowserState::Ready => "ready",
        BrowserState::Missing => "missing",
        BrowserState::Unavailable => "unavailable",
    }
}

fn settings_view(
    workspace: &LocalWorkspace,
    settings: &Settings,
    update: UpdateView,
    live_browser: Option<&BrowserCheck>,
) -> SettingsView {
    let defaults = Settings::default();
    let server = crate::config::services::server_mode();
    let server_display = server.then(crate::config::services::server_display).flatten();
    let fixed_ports = crate::standalone::ports::Ports::default();
    let browser_state = server.then(|| match live_browser {
        Some(check) => browser_state_name(check.state).to_owned(),
        None => server_browser_state(settings, server_display.as_deref()).to_owned(),
    });
    let browser_display = if server {
        match live_browser {
            Some(check) => check.display.clone(),
            None => server_display,
        }
    } else {
        None
    };

    SettingsView {
        revision: settings.revision,
        ai_revision: settings.ai_revision,
        general: GeneralView {
            contact_name: workspace.contact_name.clone(),
            contact_email: workspace.contact_email.clone(),
            contact_phone: workspace.contact_phone.clone(),
            open_browser_on_launch: if server { false } else { settings.open_browser_on_launch },
            login_startup: if server { false } else { settings.login_startup },
            notifications: if server { false } else { settings.notifications },
            scheduled_scans: settings.scheduled_scans,
            update_checks_enabled: settings.update_checks_enabled,
        },
        ai: settings.ai.as_ref().map(|ai| AiView {
            provider: ai.provider.slug().to_string(),
            model: ai.model.clone(),
            endpoint: ai.endpoint.clone(),
            effort: ai.effort.clone(),
            session_id: if server { None } else { ai.session_id.clone() },
            evaluation_timeout_seconds: ai.evaluation_timeout_seconds,
        }),
        browser: BrowserView {
            mode: settings.browser_mode.as_str().to_string(),
            window: if server {
                "visible".to_string()
            } else {
                settings.browser_window.as_str().to_string()
            },
            timeout_seconds: settings.browser_timeout_seconds,
            settle_ms: settings.browser_settle_ms,
            executable: if server {
                None
            } else {
                settings
                    .browser_executable
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
            },
            detected_executable: if server {
                None
            } else {
                detected_executable().map(|path| path.to_string_lossy().into_owned())
            },
            state: browser_state,
            display: browser_display,
        },
        network: NetworkView {
            http_port: if server { fixed_ports.http } else { settings.ports.http },
            reverb_port: if server {
                fixed_ports.reverb
            } else {
                settings.ports.reverb
            },
            chrome_port: if server {
                fixed_ports.chrome
            } else {
                settings.ports.chrome
            },
            port_fallback: if server { false } else { settings.port_fallback },
            worker_concurrency: settings.worker_concurrency,
        },
        defaults: DefaultsView {
            http_port: defaults.ports.http,
            reverb_port: defaults.ports.reverb,
            chrome_port: defaults.ports.chrome,
            port_fallback: defaults.port_fallback,
            worker_concurrency: defaults.worker_concurrency,
            browser_mode: defaults.browser_mode.as_str().to_string(),
            browser_window: defaults.browser_window.as_str().to_string(),
            browser_timeout_seconds: defaults.browser_timeout_seconds,
            browser_settle_ms: defaults.browser_settle_ms,
            open_browser_on_launch: defaults.open_browser_on_launch,
            login_startup: defaults.login_startup,
            notifications: defaults.notifications,
            scheduled_scans: defaults.scheduled_scans,
            update_checks_enabled: defaults.update_checks_enabled,
            evaluation_timeout_seconds: DEFAULT_EVALUATION_TIMEOUT_SECONDS,
        },
        update,
    }
}

fn all_providers() -> Vec<ProviderView> {
    AiProvider::ALL
        .iter()
        .map(|provider| ProviderView {
            slug: provider.slug().to_string(),
            label: provider.label().to_string(),
            preset_url: provider.preset_url().map(str::to_string),
            protocol: match provider.protocol() {
                AiProtocol::Compatible => "compatible",
                AiProtocol::Messages => "messages",
                AiProtocol::Gemini => "gemini",
            }
            .to_string(),
        })
        .collect()
}

/// Load the wizard's sanitized panels for the workspace owner.
pub(crate) async fn panels_for(user: &User) -> laravel::Result<PanelsView> {
    let workspace = owner_workspace(user).await?;
    let config = config_dir()?;
    let settings = load_settings(&config)?;
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    let (runtime_status, live_browser) = runtime_status_snapshot(&settings, &runtime);

    Ok(PanelsView {
        settings: settings_view(
            &workspace,
            &settings,
            update_view(&settings, &config, &runtime),
            live_browser.as_ref(),
        ),
        providers: all_providers(),
        credential: credential_view(&settings, &config, &runtime),
        security: SecurityView {
            password_enabled: workspace.password_enabled,
        },
        runtime_status,
    })
}

pub(super) async fn owner_workspace(user: &User) -> laravel::Result<LocalWorkspace> {
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }
    Ok(workspace)
}

pub(super) fn config_dir() -> laravel::Result<PathBuf> {
    crate::config::services::local_config_dir().ok_or_else(|| laravel::abort(404))
}

pub(super) fn load_settings(config: &Path) -> laravel::Result<Settings> {
    match Settings::load(config) {
        Ok(settings) => Ok(settings),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(laravel::Error::new(500, error)),
    }
}

/// Effective paths for display: supervisor-handed env locations win
/// over rediscovered roots, settings path overrides win over both.
pub(crate) fn resolved_paths(settings: &Settings, runtime: &RuntimePaths) -> Paths {
    let config = runtime
        .standalone_config_dir
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("config"));
    let mut paths = Roots::discover()
        .and_then(|roots| Paths::resolve(&roots, settings))
        .unwrap_or_else(|_| Paths {
            config: config.clone(),
            data: settings
                .paths
                .data
                .clone()
                .unwrap_or_else(|| config.parent().unwrap_or(Path::new(".")).join("data")),
            cache: settings
                .paths
                .cache
                .clone()
                .unwrap_or_else(|| config.parent().unwrap_or(Path::new(".")).join("cache")),
            logs: settings
                .paths
                .logs
                .clone()
                .unwrap_or_else(|| config.parent().unwrap_or(Path::new(".")).join("logs")),
            database: settings
                .paths
                .database
                .clone()
                .unwrap_or_else(|| config.parent().unwrap_or(Path::new(".")).join("data/database.sqlite")),
            browser_profile: settings
                .paths
                .browser_profile
                .clone()
                .unwrap_or(PathBuf::from("browser-profile")),
            documents: settings.paths.documents.clone().unwrap_or(PathBuf::from("documents")),
            media: settings.paths.media.clone().unwrap_or(PathBuf::from("intro_media")),
            backups: settings.paths.backups.clone().unwrap_or(PathBuf::from("backups")),
        });
    paths.config = config;
    if settings.paths.data.is_none()
        && let Some(dir) = &runtime.standalone_data_dir
    {
        paths.data = PathBuf::from(dir);
    }
    if settings.paths.logs.is_none()
        && let Some(dir) = &runtime.standalone_logs_dir
    {
        paths.logs = PathBuf::from(dir);
    }
    if settings.paths.database.is_none()
        && let Some(path) = &runtime.standalone_database_path
    {
        paths.database = PathBuf::from(path);
    }
    if settings.paths.cache.is_none()
        && let Some(dir) = &runtime.cache_dir
    {
        paths.cache = PathBuf::from(dir);
    }
    if settings.paths.documents.is_none()
        && let Some(dir) = &runtime.documents_dir
    {
        paths.documents = PathBuf::from(dir);
    }
    if settings.paths.browser_profile.is_none() {
        let scan = laravel::config().section::<crate::config::services::Scan>().clone();
        let profile = PathBuf::from(&scan.profile_dir);
        if profile.is_absolute() {
            paths.browser_profile = profile;
        }
    }
    if settings.paths.media.is_none() {
        let cv = laravel::config().section::<crate::config::services::Cv>().clone();
        let media = PathBuf::from(&cv.media_path);
        if media.is_absolute() {
            paths.media = media;
        }
    }
    if settings.paths.backups.is_none() && settings.paths.data.is_none() {
        paths.backups = paths.data.join("backups");
    }
    paths
}

fn byte_size(path: &Path) -> u64 {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if metadata.is_file() {
        return metadata.len();
    }
    if !metadata.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        visited += 1;
        if visited > 2000 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn paths_view(paths: &Paths) -> Vec<PathView> {
    let entries = [
        ("config", "Configuration", &paths.config),
        ("data", "Data", &paths.data),
        ("database", "Database file", &paths.database),
        ("cache", "Cache", &paths.cache),
        ("browser_profile", "Browser profile", &paths.browser_profile),
        ("documents", "Documents", &paths.documents),
        ("media", "Media", &paths.media),
        ("backups", "Backups", &paths.backups),
        ("logs", "Logs", &paths.logs),
    ];
    entries
        .iter()
        .map(|(kind, label, path)| PathView {
            kind: (*kind).to_string(),
            label: (*label).to_string(),
            exists: path.exists(),
            path: path.to_string_lossy().into_owned(),
            byte_size: byte_size(path),
        })
        .collect()
}

fn stored_runtime_status(runtime: &RuntimePaths) -> Option<RuntimeStatus> {
    let (Some(config), Some(generation)) = (
        runtime.standalone_config_dir.as_deref(),
        runtime.standalone_generation.as_deref(),
    ) else {
        return None;
    };
    let status_path = Path::new(config)
        .join("generations")
        .join(generation)
        .join(crate::standalone::control::STATUS_FILE);
    let text = std::fs::read_to_string(&status_path).ok()?;
    serde_json::from_str::<RuntimeStatus>(&text).ok()
}

fn fallback_runtime_status(settings: &Settings, runtime: &RuntimePaths) -> RuntimeStatus {
    RuntimeStatus {
        generation: runtime.standalone_generation.clone().unwrap_or_default(),
        ports: settings.ports.clone(),
        services: Vec::<ServiceStatus>::new(),
        revision: settings.revision,
        locked: false,
        busy: false,
        scheduled_scans: settings.scheduled_scans,
        login_startup: settings.login_startup,
        update_version: None,
        last_scan_checked_at: None,
        browser: BrowserCheck {
            display: crate::config::services::server_display(),
            ..Default::default()
        },
    }
}

fn runtime_status_snapshot(settings: &Settings, runtime: &RuntimePaths) -> (RuntimeStatus, Option<BrowserCheck>) {
    match stored_runtime_status(runtime) {
        Some(status) => {
            let live_browser = Some(status.browser.clone());
            (status, live_browser)
        }
        None => (fallback_runtime_status(settings, runtime), None),
    }
}

fn credential_view(settings: &Settings, config: &Path, runtime: &RuntimePaths) -> CredentialState {
    let preferences = settings.ai.as_ref();
    let reference = preferences.and_then(|preferences| preferences.credential_ref.as_deref());
    // Desktop with no saved reference has no managed key; do not probe the
    // keyring or credential IPC for a dummy store-status account.
    if reference.is_none() && !crate::config::services::server_mode() {
        return CredentialState::EMPTY;
    }
    let (Some(locator), Some(token)) = (
        runtime.standalone_credential_locator.clone(),
        runtime.standalone_credential_token.clone(),
    ) else {
        return if reference.is_some() || crate::config::services::server_mode() {
            CredentialState::UNAVAILABLE
        } else {
            CredentialState::EMPTY
        };
    };
    let client = credentials::IpcClient::new(locator, token);
    let Some(reference) = reference else {
        // Even without a saved reference, surface server backend mismatch or
        // unavailable state (with recovery copy) rather than claiming empty.
        return client
            .state("cv-rust:store-status")
            .unwrap_or(CredentialState::UNAVAILABLE);
    };
    let Ok(installation) = crate::standalone::settings::installation_id(config) else {
        return CredentialState::UNAVAILABLE;
    };
    let Some(preferences) = preferences else {
        return CredentialState::EMPTY;
    };
    let endpoint = preferences.endpoint.clone().unwrap_or_default();
    let account = credentials::account_for(installation.as_str(), preferences.provider, &endpoint, reference);
    // A store/channel error is retryable-unavailable, never "no key".
    client.state(&account).unwrap_or(CredentialState::UNAVAILABLE)
}

fn detected_executable() -> Option<PathBuf> {
    chromiumoxide::detection::default_executable(Default::default()).ok()
}

pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<Page> {
    let workspace = owner_workspace(&user).await?;
    let config = config_dir()?;
    let settings = load_settings(&config)?;
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    let paths = resolved_paths(&settings, &runtime);
    let (runtime_status, live_browser) = runtime_status_snapshot(&settings, &runtime);
    let view = settings_view(
        &workspace,
        &settings,
        update_view(&settings, &config, &runtime),
        live_browser.as_ref(),
    );
    let onboarding_step = workspace.onboarding_step;
    let paths = if crate::config::services::server_mode() {
        Vec::new()
    } else {
        paths_view(&paths)
    };

    Ok(inertia::render(
        "admin/Settings",
        inertia::props! {
            settings => view,
            runtimeStatus => runtime_status,
            paths => paths,
            providers => all_providers(),
            credential => credential_view(&settings, &config, &runtime),
            security => SecurityView { password_enabled: workspace.password_enabled },
            version => env!("CARGO_PKG_VERSION"),
            onboarding_step,
        },
    ))
}

fn field_error(field: &str, message: &str) -> laravel::Error {
    let mut errors = InvalidInput::new();
    errors.add(field, message);
    errors.into()
}

fn apply_error(error: SettingsApplyError) -> laravel::Error {
    match error {
        SettingsApplyError::RevisionConflict => laravel::Error::new(
            409,
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "settings revision conflict"),
        ),
        SettingsApplyError::InvalidField(field) => field_error(field, "This value is invalid."),
        SettingsApplyError::Io(source) => laravel::Error::new(500, source),
    }
}

/// Browser-path login-startup sync runs only in a real
/// generation-bound correspondent (never framework tests, which set
/// the disable seam). The transition (register → revision-checked
/// commit → rollback) is serialized with the tray path on the shared
/// transition lock inside `with_startup_transition_with`, so a losing
/// concurrent save rolls back to the winner's intent reloaded under
/// that lock — never to its own stale snapshot.
fn startup_sync_bound() -> bool {
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    !runtime
        .standalone_generation
        .as_deref()
        .is_none_or(|generation| generation.is_empty())
        && runtime.disable_startup_registration.is_none()
}

fn startup_transition_error(error: crate::standalone::StandaloneError) -> laravel::Error {
    match error {
        crate::standalone::StandaloneError::RevisionConflict => apply_error(SettingsApplyError::RevisionConflict),
        crate::standalone::StandaloneError::Io(source) => apply_error(SettingsApplyError::Io(source)),
        crate::standalone::StandaloneError::InvalidSettings(_) => {
            apply_error(SettingsApplyError::InvalidField("revision"))
        }
        _ => field_error("login_startup", "Could not update launch at startup."),
    }
}

fn trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Queue a supervisor restart after a committed change. Returns
/// whether the restart was actually queued. Delivery failure is
/// logged (the control error is a static message carrying no paths or
/// secrets) and reported to the caller so the flash stays honest: the
/// committed settings stay saved either way, worker pins fail closed
/// on the stale generation, and the user is told to restart the app
/// when queueing failed.
fn sequence_restart(config: &Path) -> bool {
    match Control::new(config.to_path_buf()).send(Action::Restart) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, "failed to queue supervisor restart after AI settings save");
            false
        }
    }
}

/// Server-mode confirmation policy for AI credential changes: provider,
/// endpoint destination, key replacement and key removal all require the
/// current owner password. Model, effort and session-only changes do not.
pub async fn confirm_change(
    user: &User,
    current: &Settings,
    input: &UpdateSettings,
    provider: AiProvider,
    endpoint: &str,
    replacement_key: Option<&str>,
    clear_key: bool,
) -> laravel::Result<()> {
    if !crate::config::services::server_mode() {
        return Ok(());
    }
    let destination_changed = current
        .ai
        .as_ref()
        .is_none_or(|old| old.provider != provider || old.endpoint.as_deref() != Some(endpoint));
    let key_changed = replacement_key.is_some() || clear_key;
    if !destination_changed && !key_changed {
        return Ok(());
    }
    let Some(password) = input.current_password.as_ref() else {
        return Err(field_error(
            "current_password",
            "Enter your current password to change the AI provider, endpoint, or key.",
        ));
    };
    confirm_owner_password(user, password).await
}

async fn update_ai(
    user: &User,
    config: &Path,
    current: &Settings,
    input: &UpdateSettings,
    expected_revision: u64,
) -> laravel::Result<Redirect> {
    let _ = owner_workspace(user).await?;
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    let (Some(locator), Some(token)) = (
        runtime.standalone_credential_locator.clone(),
        runtime.standalone_credential_token.clone(),
    ) else {
        laravel::abort!(503);
    };
    let installation = crate::standalone::settings::installation_id(config)
        .map_err(|_| laravel::Error::new(503, std::io::Error::other("credential store unavailable")))?;

    if crate::config::services::server_mode() && input.allow_session.unwrap_or(false) {
        laravel::abort!(403);
    }

    let provider = match input.provider.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        Some(raw) => match raw.parse::<AiProvider>() {
            Ok(provider) => provider,
            Err(_) => return Err(field_error("provider", "Select a known AI provider.")),
        },
        None => current
            .ai
            .as_ref()
            .map(|ai| ai.provider)
            .unwrap_or(AiProvider::OpenRouter),
    };
    let model = input
        .model
        .clone()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| current.ai.as_ref().map(|ai| ai.model.clone()))
        .unwrap_or_default();

    // Missing/empty endpoint preserves the saved destination for the same
    // provider; a provider switch resolves against the new provider preset.
    let saved_endpoint = current
        .ai
        .as_ref()
        .filter(|ai| ai.provider == provider)
        .and_then(|ai| ai.endpoint.as_deref());
    let endpoint =
        validate_standalone_endpoint(provider, trimmed(input.endpoint.clone()).as_deref().or(saved_endpoint))
            .map_err(|message| field_error("endpoint", &message))?;
    let replacement = trimmed(input.api_key.clone());
    let clear_key = input.clear_key.unwrap_or(false);
    confirm_change(
        user,
        current,
        input,
        provider,
        &endpoint,
        replacement.as_deref(),
        clear_key,
    )
    .await?;

    let client = credentials::IpcClient::new(locator, token);
    let submission = credentials::AiSubmission {
        provider,
        model,
        endpoint: Some(endpoint),
        effort: trimmed(input.effort.clone()),
        session_id: trimmed(input.session_id.clone()),
        evaluation_timeout_seconds: input.evaluation_timeout_seconds,
        api_key: replacement,
        clear_key,
        allow_session: input.allow_session.unwrap_or(false),
        expected_revision,
    };

    let outcome = match credentials::apply_submission(config, &installation, &client, submission) {
        Ok(outcome) => outcome,
        Err(CredentialError::RevisionConflict) => laravel::abort!(409),
        Err(CredentialError::Endpoint(message)) => return Err(field_error("endpoint", &message)),
        Err(CredentialError::InvalidKey) => {
            return Err(field_error("api_key", "The API key is invalid."));
        }
        Err(CredentialError::Validation(message)) => {
            let field = if message.contains("model") {
                "model"
            } else if message.contains("effort") {
                "effort"
            } else if message.contains("evaluation") {
                "evaluation_timeout_seconds"
            } else if message.contains("session") {
                "session_id"
            } else {
                "provider"
            };
            return Err(field_error(field, &message));
        }
        Err(CredentialError::SessionForbidden) => {
            return Err(field_error(
                "allow_session",
                "Session-only credential storage is not available on this server.",
            ));
        }
        Err(CredentialError::Unavailable | CredentialError::Store) => {
            let message = client
                .state("cv-rust:store-status")
                .ok()
                .and_then(|state| state.recovery)
                .unwrap_or_else(|| "Credential store is unavailable.".to_string());
            return Err(laravel::abort_with(503, message));
        }
        Err(CredentialError::Io(source)) => return Err(laravel::Error::new(500, source)),
    };

    let mut status = if outcome.restart_required {
        // Sequence the restart after submission so the new generation
        // re-derives the AI child env. Until it lands, pinned jobs fail
        // closed on the stale worker instead of calling either origin.
        let queued = sequence_restart(config);
        if queued {
            "AI settings saved. Restarting services to activate the new AI destination.".to_string()
        } else {
            "AI settings saved. Restart the app to apply the new AI destination.".to_string()
        }
    } else {
        "AI settings saved.".to_string()
    };
    if outcome.cleanup_pending {
        tracing::warn!("AI settings saved but superseded credential cleanup is pending");
        status.push_str(" Credential cleanup is pending and will be retried on next launch.");
    }
    Ok(Redirect::to("/admin/settings").status(303).with("status", status))
}

fn server_mutation_forbidden(section: &str, input: &UpdateSettings) -> bool {
    match section {
        "reset" => true,
        "general" => {
            input.open_browser_on_launch.is_some() || input.login_startup.is_some() || input.notifications.is_some()
        }
        "browser" => {
            input.browser_window.is_some()
                || input
                    .browser_mode
                    .as_deref()
                    .is_some_and(|value| BrowserMode::parse(value).is_err() && BrowserWindowPref::parse(value).is_ok())
        }
        "network" => {
            input.http_port.is_some()
                || input.reverb_port.is_some()
                || input.chrome_port.is_some()
                || input.port_fallback.is_some()
        }
        "ai" => {
            input.allow_session == Some(true)
                || input
                    .session_id
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
        }
        _ => false,
    }
}

pub async fn update(
    Params(section): Params<String>,
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<UpdateSettings>,
) -> laravel::Result<Redirect> {
    let workspace = owner_workspace(&user).await?;
    let config = config_dir()?;
    if crate::config::services::server_mode() && server_mutation_forbidden(&section, &input) {
        laravel::abort!(403);
    }
    let _maintenance = if crate::config::services::server_mode() {
        Some(MaintenanceLock::try_acquire(&config).map_err(maintenance_http_error)?)
    } else {
        None
    };
    let current = load_settings(&config)?;
    let expected_revision = match input.revision {
        Some(revision) => revision,
        None => return Err(field_error("revision", "The settings revision is required.")),
    };
    if current.revision != expected_revision {
        laravel::abort!(409);
    }

    match section.as_str() {
        "general" => {
            let target_startup = input.login_startup.unwrap_or(current.login_startup);
            let change = SettingsChange::General {
                open_browser_on_launch: input.open_browser_on_launch.unwrap_or(current.open_browser_on_launch),
                login_startup: target_startup,
                notifications: input.notifications.unwrap_or(current.notifications),
                scheduled_scans: input.scheduled_scans.unwrap_or(current.scheduled_scans),
                update_checks_enabled: input.update_checks_enabled.unwrap_or(current.update_checks_enabled),
            };
            if startup_sync_bound() {
                let executable = std::env::current_exe()
                    .map_err(|_| field_error("login_startup", "Could not update launch at startup."))?;
                crate::standalone::startup::with_startup_transition_with(
                    &crate::standalone::startup::AutoLaunchBackend,
                    &config,
                    &executable,
                    target_startup,
                    || Settings::apply_change(&config, change, expected_revision),
                )
                .map_err(startup_transition_error)?;
            } else {
                Settings::apply_change(&config, change, expected_revision).map_err(apply_error)?;
            }

            let contact_name = trimmed(input.contact_name.clone());
            let contact_email = trimmed(input.contact_email.clone());
            let contact_phone = trimmed(input.contact_phone.clone());
            laravel::db::query!(
                "UPDATE local_workspaces SET contact_name = {contact_name}, contact_email = {contact_email}, contact_phone = {contact_phone} WHERE id = 1"
            )
            .update()
            .await?;
            let _ = workspace;
            Ok(Redirect::to("/admin/settings").with("status", "General settings saved."))
        }
        "ai" => update_ai(&user, &config, &current, &input, expected_revision).await,
        "browser" => {
            let mode = match input.browser_mode.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                Some(raw) => match BrowserMode::parse(raw) {
                    Ok(mode) => mode,
                    Err(message) => return Err(field_error("browser_mode", &message)),
                },
                None => current.browser_mode,
            };
            let window = match input.browser_window.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                Some(raw) => match BrowserWindowPref::parse(raw) {
                    Ok(window) => window,
                    Err(message) => return Err(field_error("browser_window", &message)),
                },
                None => current.browser_window,
            };
            let change = SettingsChange::Browser {
                mode,
                window,
                timeout_seconds: input.browser_timeout_seconds.unwrap_or(current.browser_timeout_seconds),
                settle_ms: input.browser_settle_ms.unwrap_or(current.browser_settle_ms),
            };
            Settings::apply_change(&config, change, expected_revision).map_err(apply_error)?;
            Ok(Redirect::to("/admin/settings")
                .with("status", "Browser settings saved. Restart required to apply them."))
        }
        "network" => {
            let ports = crate::standalone::ports::Ports {
                http: input.http_port.unwrap_or(current.ports.http),
                reverb: input.reverb_port.unwrap_or(current.ports.reverb),
                chrome: input.chrome_port.unwrap_or(current.ports.chrome),
            };
            if let Some(field) = port_field_error(&ports) {
                return Err(field_error(field, "Ports must be distinct and within 49152-65535."));
            }
            let change = SettingsChange::Network {
                ports,
                port_fallback: input.port_fallback.unwrap_or(current.port_fallback),
                worker_concurrency: input.worker_concurrency.unwrap_or(current.worker_concurrency),
            };
            Settings::apply_change(&config, change, expected_revision).map_err(apply_error)?;
            Ok(Redirect::to("/admin/settings")
                .with("status", "Network settings saved. Restart required to apply them."))
        }
        "reset" => {
            // Reset restores login_startup=false through the same
            // serialized transition (register → commit → rollback).
            if startup_sync_bound() {
                let executable = std::env::current_exe()
                    .map_err(|_| field_error("login_startup", "Could not update launch at startup."))?;
                crate::standalone::startup::with_startup_transition_with(
                    &crate::standalone::startup::AutoLaunchBackend,
                    &config,
                    &executable,
                    false,
                    || Settings::apply_change(&config, SettingsChange::ResetPreferences, expected_revision),
                )
                .map_err(startup_transition_error)?;
            } else {
                Settings::apply_change(&config, SettingsChange::ResetPreferences, expected_revision)
                    .map_err(apply_error)?;
            }
            Ok(Redirect::to("/admin/settings").with("status", "Preferences reset. Restart required to apply them."))
        }
        _ => laravel::abort!(404),
    }
}
