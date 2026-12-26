use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

pub use crate::services::browser::BrowserIdentity;
use crate::services::browser::{BrowserSettings, BrowserWindow};

use crate::config::services::{AiProvider, DEFAULT_EVALUATION_TIMEOUT_SECONDS};

use super::ports::Ports;

pub const SETTINGS_VERSION: u32 = 1;
pub const SETTINGS_FILE: &str = "settings.json";
pub const SECRETS_FILE: &str = "secrets.json";
pub const MARKER_FILE: &str = "installation.json";
const LOCK_FILE: &str = "settings.lock";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_profile: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backups: Option<PathBuf>,
}

fn default_ai_provider() -> AiProvider {
    AiProvider::OpenRouter
}

pub const DEFAULT_BROWSER_TIMEOUT_SECONDS: u32 = 30;
pub const DEFAULT_BROWSER_SETTLE_MS: u32 = 1200;
pub const DEFAULT_WORKER_CONCURRENCY: u32 = 2;

/// How scans fetch pages: automatic HTTP-then-browser fallback, HTTP
/// only, or the dedicated browser only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserMode {
    #[default]
    Auto,
    Http,
    Browser,
}

impl BrowserMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "http" => Ok(Self::Http),
            "browser" => Ok(Self::Browser),
            _ => Err("unknown browser mode; use auto, http, or browser".into()),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Http => "http",
            Self::Browser => "browser",
        }
    }
}

/// Dedicated-browser window preference. Headless is rejected for
/// interactive Apply by the existing browser gate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserWindowPref {
    #[default]
    Minimized,
    Visible,
    Headless,
}

impl BrowserWindowPref {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "minimized" | "minimised" => Ok(Self::Minimized),
            "visible" | "headed" => Ok(Self::Visible),
            "headless" => Ok(Self::Headless),
            _ => Err("unknown browser window; use minimized, visible, or headless".into()),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimized => "minimized",
            Self::Visible => "visible",
            Self::Headless => "headless",
        }
    }
}

fn default_browser_timeout() -> u32 {
    DEFAULT_BROWSER_TIMEOUT_SECONDS
}

fn default_browser_settle() -> u32 {
    DEFAULT_BROWSER_SETTLE_MS
}

fn default_worker_concurrency() -> u32 {
    DEFAULT_WORKER_CONCURRENCY
}

fn default_evaluation_timeout_seconds() -> u32 {
    DEFAULT_EVALUATION_TIMEOUT_SECONDS
}

/// Public AI preferences persisted in `settings.json`: canonical provider
/// slug, model, normalized endpoint and overrides. This type never
/// carries key material — `credential_ref` is an opaque reference into
/// the supervisor-owned credential store, bound to installation +
/// provider + endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiPreferences {
    #[serde(default = "default_ai_provider")]
    pub provider: AiProvider,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default = "default_evaluation_timeout_seconds")]
    pub evaluation_timeout_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub version: u32,
    #[serde(default)]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<AiPreferences>,
    /// Bumped only when the AI destination, model, or stored key changes.
    /// Newly queued standalone work pins it; effort/session-only edits do
    /// not move it.
    #[serde(default)]
    pub ai_revision: u64,
    #[serde(default)]
    pub paths: PathOverrides,
    /// Trusted rollback source until the replacement passes health checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_storage: Option<PathOverrides>,
    /// Preferred managed ports. Effective fallback ports chosen at boot are
    /// never stored back here.
    #[serde(default)]
    pub ports: Ports,
    /// Whether a busy preferred port may fall back to another managed port.
    #[serde(default = "enabled")]
    pub port_fallback: bool,
    #[serde(default = "enabled")]
    pub scheduled_scans: bool,
    /// Open the dashboard browser on a manual launch (tray policy in
    /// plan 04 task 5 reads the same value).
    #[serde(default = "enabled")]
    pub open_browser_on_launch: bool,
    #[serde(default)]
    pub login_startup: bool,
    #[serde(default = "enabled")]
    pub notifications: bool,
    /// Opt-out for the daily background release check. Disabled means
    /// the supervisor performs zero update requests.
    #[serde(default = "enabled")]
    pub update_checks_enabled: bool,
    #[serde(default)]
    pub browser_mode: BrowserMode,
    #[serde(default)]
    pub browser_window: BrowserWindowPref,
    #[serde(default = "default_browser_timeout")]
    pub browser_timeout_seconds: u32,
    #[serde(default = "default_browser_settle")]
    pub browser_settle_ms: u32,
    /// Administrator-selected native browser executable. Never settable
    /// from an arbitrary HTTP string; the detected executable is shown
    /// read-only and selection happens through native pickers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_executable: Option<PathBuf>,
    #[serde(default = "default_worker_concurrency")]
    pub worker_concurrency: u32,
}

fn enabled() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            revision: 0,
            ai: None,
            ai_revision: 0,
            paths: PathOverrides::default(),
            pending_storage: None,
            ports: Ports::default(),
            port_fallback: true,
            scheduled_scans: true,
            open_browser_on_launch: true,
            login_startup: false,
            notifications: true,
            update_checks_enabled: true,
            browser_mode: BrowserMode::Auto,
            browser_window: BrowserWindowPref::Minimized,
            browser_timeout_seconds: DEFAULT_BROWSER_TIMEOUT_SECONDS,
            browser_settle_ms: DEFAULT_BROWSER_SETTLE_MS,
            browser_executable: None,
            worker_concurrency: DEFAULT_WORKER_CONCURRENCY,
        }
    }
}

impl Settings {
    pub(crate) fn scheduled_scans_enabled() -> laravel::Result<bool> {
        super::Roots::discover()
            .and_then(|roots| Self::load(&roots.config))
            .map(|settings| settings.scheduled_scans)
            .map_err(|error| laravel::Error::new(500, error))
    }

    pub fn load(config: &Path) -> io::Result<Self> {
        read_settings(&config.join(SETTINGS_FILE))
    }

    /// Optimistic, monotonic write: the on-disk revision must still equal
    /// `expected_revision` (0 when no file exists yet); the replacement is
    /// written atomically at `expected_revision + 1` under the settings lock.
    /// A corrupt or newer-version file is never overwritten.
    pub fn write(&self, config: &Path, expected_revision: u64) -> io::Result<()> {
        ensure_private_dir(config)?;
        let _lock = lock_settings(config)?;

        let target = config.join(SETTINGS_FILE);
        let current = match read_settings(&target) {
            Ok(current) => Some(current.revision),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let matches = match current {
            Some(revision) => revision == expected_revision,
            None => expected_revision == 0,
        };
        if !matches {
            return Err(io::Error::new(ErrorKind::InvalidInput, "settings revision conflict"));
        }

        let mut next = self.clone();
        next.version = SETTINGS_VERSION;
        next.revision = expected_revision
            .checked_add(1)
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "settings revision overflow"))?;

        let mut bytes = serde_json::to_vec_pretty(&next)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "settings are invalid"))?;
        bytes.push(b'\n');
        write_private_atomic(&target, &bytes)
    }
}

/// One validated, section-scoped preference change. AI key/destination
/// changes go through `credentials::apply_submission` instead; every
/// other section lands here under the same revision precondition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsChange {
    General {
        open_browser_on_launch: bool,
        login_startup: bool,
        notifications: bool,
        scheduled_scans: bool,
        update_checks_enabled: bool,
    },
    Browser {
        mode: BrowserMode,
        window: BrowserWindowPref,
        timeout_seconds: u32,
        settle_ms: u32,
    },
    Network {
        ports: Ports,
        port_fallback: bool,
        worker_concurrency: u32,
    },
    /// Reset non-sensitive preferences to spec defaults. AI
    /// preferences (and their credential reference), data paths,
    /// secrets, and installation identity are preserved.
    ResetPreferences,
}

#[derive(Debug)]
pub enum SettingsApplyError {
    RevisionConflict,
    InvalidField(&'static str),
    Io(io::Error),
}

impl std::fmt::Display for SettingsApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RevisionConflict => formatter.write_str("settings revision conflict"),
            Self::InvalidField(field) => write!(formatter, "invalid settings field: {field}"),
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for SettingsApplyError {}

impl From<io::Error> for SettingsApplyError {
    fn from(error: io::Error) -> Self {
        if error.kind() == ErrorKind::InvalidInput {
            Self::RevisionConflict
        } else {
            Self::Io(error)
        }
    }
}

/// Tray/startup settings writes share the web handler's failure
/// surface, with static messages only (no field values or paths).
impl From<SettingsApplyError> for super::StandaloneError {
    fn from(error: SettingsApplyError) -> Self {
        match error {
            SettingsApplyError::RevisionConflict => super::StandaloneError::RevisionConflict,
            SettingsApplyError::InvalidField(field) => super::StandaloneError::InvalidSettings(Box::new(
                io::Error::new(ErrorKind::InvalidInput, format!("invalid settings field: {field}")),
            )),
            SettingsApplyError::Io(source) => super::StandaloneError::Io(source),
        }
    }
}

/// Browser settings for standalone automation, shared by the tray
/// automation-browser action and the web "open-browser" service action.
/// `debug_port` must be the effective Chrome debug port for the current
/// generation (including any fallback), not just the stored preference.
/// Server mode ignores the portable window preference and effective port
/// without mutating `settings`: Chrome stays visible on the pinned port.
pub fn automation_browser_settings(
    settings: &Settings,
    profile_dir: PathBuf,
    debug_port: u16,
) -> Result<BrowserSettings, String> {
    automation_browser_settings_for(
        settings,
        profile_dir,
        debug_port,
        crate::config::services::server_mode(),
    )
}

/// Like [`automation_browser_settings`] with the server-mode decision made
/// explicitly by a caller outside the web application context (the
/// supervisor owns browser health without a Laravel scope).
pub(crate) fn automation_browser_settings_for(
    settings: &Settings,
    profile_dir: PathBuf,
    debug_port: u16,
    server: bool,
) -> Result<BrowserSettings, String> {
    let executable = settings
        .browser_executable
        .clone()
        .filter(|path| path.is_absolute())
        .or_else(|| chromiumoxide::detection::default_executable(Default::default()).ok());
    let timeout = Duration::from_secs(settings.browser_timeout_seconds.max(1) as u64);
    let settle = Duration::from_millis(settings.browser_settle_ms as u64);

    if server {
        BrowserSettings::prepare_profile_dir(&profile_dir)
            .map_err(|_| "the automation browser is unavailable; check the server display and retry".to_string())?;
        return Ok(BrowserSettings::for_server(
            profile_dir,
            executable,
            timeout,
            settle,
            None,
        ));
    }

    let window = BrowserWindow::parse(settings.browser_window.as_str())?;
    Ok(BrowserSettings {
        window,
        profile_dir,
        executable,
        ws_url: None,
        debug_port,
        timeout,
        settle,
        no_sandbox: false,
        user_agent: None,
    })
}

/// The field a port preference set violates first: range in http, reverb,
/// chrome order, then duplicates (chrome wins ties so a chrome port
/// colliding with any other port blames `chrome_port`).
pub fn port_field_error(ports: &Ports) -> Option<&'static str> {
    let fields = [
        ("http_port", ports.http),
        ("reverb_port", ports.reverb),
        ("chrome_port", ports.chrome),
    ];
    for (field, port) in fields {
        if !(super::ports::FIRST..=super::ports::LAST).contains(&port) {
            return Some(field);
        }
    }
    if ports.chrome == ports.http || ports.chrome == ports.reverb {
        return Some("chrome_port");
    }
    if ports.http == ports.reverb {
        return Some("reverb_port");
    }
    None
}

impl Settings {
    /// Validate the numeric/enum invariants section writes must hold.
    /// Returns the offending public field name when invalid.
    pub fn invalid_field(&self) -> Option<&'static str> {
        if let Some(field) = port_field_error(&self.ports) {
            return Some(field);
        }
        if !(1..=8).contains(&self.worker_concurrency) {
            return Some("worker_concurrency");
        }
        if !(1..=120).contains(&self.browser_timeout_seconds) {
            return Some("browser_timeout_seconds");
        }
        if self.browser_settle_ms > 10_000 {
            return Some("browser_settle_ms");
        }
        None
    }

    /// Apply one section change under the revision precondition and
    /// return the reloaded settings at `expected_revision + 1`.
    pub fn apply_change(
        config: &Path,
        change: SettingsChange,
        expected_revision: u64,
    ) -> Result<Self, SettingsApplyError> {
        let current = match Self::load(config) {
            Ok(settings) => settings,
            Err(error) if error.kind() == ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.into()),
        };
        if current.revision != expected_revision {
            return Err(SettingsApplyError::RevisionConflict);
        }

        let mut next = current.clone();
        match change {
            SettingsChange::General {
                open_browser_on_launch,
                login_startup,
                notifications,
                scheduled_scans,
                update_checks_enabled,
            } => {
                next.open_browser_on_launch = open_browser_on_launch;
                next.login_startup = login_startup;
                next.notifications = notifications;
                next.scheduled_scans = scheduled_scans;
                next.update_checks_enabled = update_checks_enabled;
            }
            SettingsChange::Browser {
                mode,
                window,
                timeout_seconds,
                settle_ms,
            } => {
                next.browser_mode = mode;
                next.browser_window = window;
                next.browser_timeout_seconds = timeout_seconds;
                next.browser_settle_ms = settle_ms;
            }
            SettingsChange::Network {
                ports,
                port_fallback,
                worker_concurrency,
            } => {
                next.ports = ports;
                next.port_fallback = port_fallback;
                next.worker_concurrency = worker_concurrency;
            }
            SettingsChange::ResetPreferences => {
                let defaults = Self::default();
                next.open_browser_on_launch = defaults.open_browser_on_launch;
                next.login_startup = defaults.login_startup;
                next.notifications = defaults.notifications;
                next.scheduled_scans = defaults.scheduled_scans;
                next.update_checks_enabled = defaults.update_checks_enabled;
                next.browser_mode = defaults.browser_mode;
                next.browser_window = defaults.browser_window;
                next.browser_timeout_seconds = defaults.browser_timeout_seconds;
                next.browser_settle_ms = defaults.browser_settle_ms;
                next.browser_executable = None;
                next.ports = defaults.ports;
                next.port_fallback = defaults.port_fallback;
                next.worker_concurrency = defaults.worker_concurrency;
            }
        }

        if let Some(field) = next.invalid_field() {
            return Err(SettingsApplyError::InvalidField(field));
        }
        next.write(config, expected_revision)?;
        Self::load(config).map_err(SettingsApplyError::from)
    }

    /// Tray/startup convenience over [`Self::apply_change`]: load the
    /// current settings, mutate the general fields, and commit under
    /// the same lock-guarded revision write the web handler uses,
    /// reloading once when a concurrent save wins the race. The web
    /// handler keeps its strict single-attempt precondition.
    pub fn apply_general<F: Fn(&mut Settings)>(config: &Path, mutate: F) -> Result<Self, SettingsApplyError> {
        for attempt in 0..2 {
            let current = match Self::load(config) {
                Ok(settings) => settings,
                Err(error) if error.kind() == ErrorKind::NotFound => Self::default(),
                Err(error) => return Err(error.into()),
            };
            let mut next = current.clone();
            mutate(&mut next);
            let change = SettingsChange::General {
                open_browser_on_launch: next.open_browser_on_launch,
                login_startup: next.login_startup,
                notifications: next.notifications,
                scheduled_scans: next.scheduled_scans,
                update_checks_enabled: next.update_checks_enabled,
            };
            match Self::apply_change(config, change, current.revision) {
                Ok(settings) => return Ok(settings),
                Err(SettingsApplyError::RevisionConflict) if attempt == 0 => continue,
                Err(error) => return Err(error),
            }
        }
        Err(SettingsApplyError::RevisionConflict)
    }
}

fn read_settings(path: &Path) -> io::Result<Settings> {
    let text = fs::read_to_string(path)?;
    let mut settings: Settings =
        serde_json::from_str(&text).map_err(|_| io::Error::new(ErrorKind::InvalidData, "settings are invalid"))?;
    if settings.version != SETTINGS_VERSION {
        return Err(io::Error::new(ErrorKind::InvalidData, "unsupported settings version"));
    }
    settings.ports.migrate_legacy_defaults();
    Ok(settings)
}

#[derive(Clone, PartialEq, Eq)]
pub struct InstallationSecrets {
    pub app_key: String,
    pub reverb_app_id: String,
    pub reverb_app_key: String,
    pub reverb_app_secret: String,
}

impl std::fmt::Debug for InstallationSecrets {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InstallationSecrets")
            .field("app_key", &"[redacted]")
            .field("reverb_app_id", &"[redacted]")
            .field("reverb_app_key", &"[redacted]")
            .field("reverb_app_secret", &"[redacted]")
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct SecretsFile {
    version: u32,
    app_key: String,
    reverb_app_id: String,
    reverb_app_key: String,
    reverb_app_secret: String,
}

impl InstallationSecrets {
    pub fn generate() -> io::Result<Self> {
        Ok(Self {
            app_key: format!(
                "base64:{}",
                base64::engine::general_purpose::STANDARD.encode(random_bytes(32)?)
            ),
            // Reverb requires an ASCII alphanumeric/_/- application ID;
            // standard base64 (`+`, `/`, `=`) is rejected at boot.
            reverb_app_id: hex(&random_bytes(32)?),
            // pusher-js inserts the public key raw into `/app/{key}`;
            // keep it URL-path-safe so `/` can never split the route.
            reverb_app_key: hex(&random_bytes(32)?),
            reverb_app_secret: base64::engine::general_purpose::STANDARD.encode(random_bytes(32)?),
        })
    }

    pub fn load(config: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(config.join(SECRETS_FILE))?;
        let file: SecretsFile = serde_json::from_str(&text)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "installation secrets are invalid"))?;
        if file.version != SETTINGS_VERSION {
            return Err(io::Error::new(ErrorKind::InvalidData, "unsupported settings version"));
        }
        let encoded = file.app_key.strip_prefix("base64:").ok_or_else(invalid_secrets)?;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| invalid_secrets())?;
        if decoded.len() != 32
            || file.reverb_app_id.trim().is_empty()
            || file.reverb_app_key.trim().is_empty()
            || file.reverb_app_secret.trim().is_empty()
        {
            return Err(invalid_secrets());
        }
        Ok(Self {
            app_key: file.app_key,
            reverb_app_id: file.reverb_app_id,
            reverb_app_key: file.reverb_app_key,
            reverb_app_secret: file.reverb_app_secret,
        })
    }

    pub fn write(&self, config: &Path) -> io::Result<()> {
        let file = SecretsFile {
            version: SETTINGS_VERSION,
            app_key: self.app_key.clone(),
            reverb_app_id: self.reverb_app_id.clone(),
            reverb_app_key: self.reverb_app_key.clone(),
            reverb_app_secret: self.reverb_app_secret.clone(),
        };
        let mut bytes = serde_json::to_vec_pretty(&file)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "installation secrets are invalid"))?;
        bytes.push(b'\n');
        write_private_atomic(&config.join(SECRETS_FILE), &bytes)
    }
}

fn invalid_secrets() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "installation secrets are invalid")
}

fn url_safe_reverb_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn repair_reverb_key(config: &Path, secrets: &mut InstallationSecrets) -> io::Result<()> {
    if url_safe_reverb_key(&secrets.reverb_app_key) {
        return Ok(());
    }
    secrets.reverb_app_key = hex(&random_bytes(32)?);
    secrets.write(config)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallationState {
    New,
    Interrupted,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallationMarker {
    pub version: u32,
    pub installation_id: String,
    pub state: InstallationState,
}

#[derive(Serialize, Deserialize)]
struct MarkerFile {
    version: u32,
    installation_id: String,
    state: String,
}

pub fn installation_state(config: &Path) -> io::Result<InstallationState> {
    match read_marker(config) {
        Ok(marker) => Ok(marker.state),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let has_settings = fs::symlink_metadata(config.join(SETTINGS_FILE)).is_ok();
            let has_secrets = fs::symlink_metadata(config.join(SECRETS_FILE)).is_ok();
            if has_settings || has_secrets {
                Ok(InstallationState::Interrupted)
            } else {
                Ok(InstallationState::New)
            }
        }
        Err(error) => Err(error),
    }
}

/// Load (or, for a new/interrupted bootstrap, create) the installation
/// secrets and marker under account permissions. A ready install whose
/// secrets are missing or corrupt is an error, never a silent regeneration.
pub fn ensure_installation(config: &Path) -> io::Result<(InstallationMarker, InstallationSecrets)> {
    let state = installation_state(config)?;

    if state == InstallationState::Ready {
        // A ready install must load cleanly as-is: settings are recreated
        // only for new/interrupted bootstraps below, never silently here.
        // The one repair is rotating a legacy non-URL-safe Reverb key so
        // existing installs recover the `/app/{key}` websocket route.
        Settings::load(config)?;
        let marker = read_marker(config)?;
        let mut secrets = InstallationSecrets::load(config)?;
        repair_reverb_key(config, &mut secrets)?;
        return Ok((marker, secrets));
    }

    ensure_settings(config)?;

    let mut secrets = match InstallationSecrets::load(config) {
        Ok(secrets) => secrets,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let secrets = InstallationSecrets::generate()?;
            secrets.write(config)?;
            secrets
        }
        Err(error) => return Err(error),
    };
    repair_reverb_key(config, &mut secrets)?;

    let marker = match read_marker(config) {
        Ok(marker) => marker,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let marker = InstallationMarker {
                version: SETTINGS_VERSION,
                installation_id: hex(&random_bytes(32)?),
                state: InstallationState::Interrupted,
            };
            write_marker(config, &marker)?;
            marker
        }
        Err(error) => return Err(error),
    };

    Ok((marker, secrets))
}

/// The opaque installation identity new standalone settings are bound
/// to (never the secrets file contents).
pub fn installation_id(config: &Path) -> io::Result<String> {
    Ok(read_marker(config)?.installation_id)
}

pub fn mark_installation_ready(config: &Path) -> io::Result<()> {
    InstallationSecrets::load(config)?;
    let mut marker = read_marker(config)?;
    marker.state = InstallationState::Ready;
    write_marker(config, &marker)
}

fn ensure_settings(config: &Path) -> io::Result<()> {
    match Settings::load(config) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Settings::default().write(config, 0),
        Err(error) => Err(error),
    }
}

fn read_marker(config: &Path) -> io::Result<InstallationMarker> {
    let text = fs::read_to_string(config.join(MARKER_FILE))?;
    let file: MarkerFile = serde_json::from_str(&text)
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "installation marker is invalid"))?;
    if file.version != SETTINGS_VERSION {
        return Err(io::Error::new(ErrorKind::InvalidData, "unsupported settings version"));
    }
    let state = match file.state.as_str() {
        "initializing" => InstallationState::Interrupted,
        "ready" => InstallationState::Ready,
        _ => {
            return Err(io::Error::new(ErrorKind::InvalidData, "installation marker is invalid"));
        }
    };
    Ok(InstallationMarker {
        version: file.version,
        installation_id: file.installation_id,
        state,
    })
}

fn write_marker(config: &Path, marker: &InstallationMarker) -> io::Result<()> {
    let file = MarkerFile {
        version: SETTINGS_VERSION,
        installation_id: marker.installation_id.clone(),
        state: match marker.state {
            InstallationState::Ready => "ready",
            _ => "initializing",
        }
        .to_string(),
    };
    let mut bytes = serde_json::to_vec_pretty(&file)
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "installation marker is invalid"))?;
    bytes.push(b'\n');
    write_private_atomic(&config.join(MARKER_FILE), &bytes)
}

fn random_bytes(count: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; count];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::new(ErrorKind::InvalidData, "random generation failed"))?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn lock_settings(config: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(config.join(LOCK_FILE))?;
    lock.lock()?;
    Ok(lock)
}

pub(super) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    ensure_private_dir(parent)?;

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = parent.join(format!(
        ".{}.tmp-{}-{nanos}-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        rename_replacing(&temp, path)?;
        sync_dir(parent);
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

// std `fs::rename` already replaces an existing destination file on every
// platform (Windows: MoveFileExW with MOVEFILE_REPLACE_EXISTING), so the
// temp file swaps in as one atomic move with no rename-aside window.
fn rename_replacing(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}
