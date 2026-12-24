use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use ::url::Url;
use chromiumoxide::cdp::browser_protocol::browser::{
    Bounds, GetWindowForTargetParams, SetWindowBoundsParams, WindowState,
};
use chromiumoxide::cdp::browser_protocol::target::GetTargetsParams;
use chromiumoxide::handler::{Handler, HandlerConfig};
use chromiumoxide::{Browser, Page};
use futures::StreamExt;
use laravel::http::client::reqwest;
use tokio::sync::Mutex;

use crate::config::services::Scan as ScanConfig;
use crate::services::job_scan::url::is_public_host;

const LAUNCH_ARGS: &[&str] = &[
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-component-extensions-with-background-pages",
    "--disable-default-apps",
    "--disable-dev-shm-usage",
    "--disable-features=TranslateUI",
    "--disable-hang-monitor",
    "--disable-ipc-flooding-protection",
    "--disable-popup-blocking",
    "--disable-prompt-on-repost",
    "--disable-renderer-backgrounding",
    "--disable-sync",
    "--force-color-profile=srgb",
    "--metrics-recording-only",
    "--no-default-browser-check",
    "--no-first-run",
];

/// Fixed local CDP port in standalone server mode.
pub const SERVER_DEBUG_PORT: u16 = 49_739;

const SERVER_BROWSER_UNAVAILABLE: &str = "the automation browser is unavailable; check the server display and retry";

/// The only ambient variables Chrome receives. Page content is untrusted,
/// so app keys, credentials, IPC/config markers, session cookies and other
/// secret-bearing environment never enter its process.
const CHROME_ENV: &[&str] = &[
    // Portable essentials (locale, user, temp).
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    // Display servers and desktop session paths.
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    // macOS desktop values needed by Chrome's desktop build.
    "__CF_USER_TEXT_ENCODING",
    "__CFBundleIdentifier",
    "SECURITYSESSIONID",
    "LaunchInstanceID",
    "XPC_FLAGS",
    "XPC_SERVICE_NAME",
    // Windows system and known-folder environment.
    "SystemRoot",
    "SYSTEMROOT",
    "WINDIR",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "COMPUTERNAME",
    "COMSPEC",
    "PATHEXT",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "PUBLIC",
    "USERNAME",
];

/// The allowlisted Chrome environment, resolved through `base` so tests can
/// inspect it without mutating the process environment or launching Chrome.
pub fn chrome_environment(base: impl Fn(&str) -> Option<OsString>) -> Vec<(OsString, OsString)> {
    CHROME_ENV
        .iter()
        .filter_map(|key| base(key).map(|value| (OsString::from(*key), value)))
        .collect()
}

fn server_browser_unavailable() -> String {
    SERVER_BROWSER_UNAVAILABLE.to_owned()
}

fn browser_error(server: bool, message: String) -> String {
    if server { server_browser_unavailable() } else { message }
}

/// Server-built settings may be used outside a Laravel context (the
/// supervisor owns browser health without an application scope), so the
/// profile marks its server origin in addition to `server_mode()`. The
/// marker is only honored while the settings still have the server shape;
/// a desktop-shaped setting for the same path evicts it so modes cannot
/// bleed across reused profile paths.
static SERVER_PROFILES: OnceLock<StdMutex<HashSet<PathBuf>>> = OnceLock::new();

fn mark_server_profile(profile_dir: &Path) {
    if let Ok(mut profiles) = SERVER_PROFILES.get_or_init(|| StdMutex::new(HashSet::new())).lock() {
        profiles.insert(profile_dir.to_path_buf());
    }
}

fn is_server_browser(settings: &BrowserSettings) -> bool {
    if crate::config::services::server_mode() {
        return true;
    }
    let Ok(mut profiles) = SERVER_PROFILES.get_or_init(|| StdMutex::new(HashSet::new())).lock() else {
        return false;
    };
    if !profiles.contains(&settings.profile_dir) {
        return false;
    }
    let server_shaped = settings.window == BrowserWindow::Visible
        && settings.debug_port == SERVER_DEBUG_PORT
        && settings.ws_url.is_none()
        && !settings.no_sandbox;
    if server_shaped {
        true
    } else {
        profiles.remove(&settings.profile_dir);
        false
    }
}

/// Chrome flags that do not advertise automation or use a mock keychain.
///
/// Chromiumoxide's defaults include `--enable-automation`, which sets
/// `navigator.webdriver`. Cloudflare treats that as a bot signal. We keep the
/// useful background/CI flags and drop the automation/keychain ones.
pub fn launch_args() -> &'static [&'static str] {
    LAUNCH_ARGS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserWindow {
    Minimized,
    Headless,
    Visible,
}

impl BrowserWindow {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "minimized" | "minimize" | "minimised" | "minimise" => Ok(Self::Minimized),
            "headless" => Ok(Self::Headless),
            "visible" | "headed" => Ok(Self::Visible),
            _ => Err(format!(
                "unknown BROWSER_WINDOW `{value}`; use minimized, headless, or visible"
            )),
        }
    }

    pub const fn is_headless(self) -> bool {
        matches!(self, Self::Headless)
    }
}

#[derive(Clone)]
pub struct BrowserSettings {
    pub window: BrowserWindow,
    pub profile_dir: PathBuf,
    pub executable: Option<PathBuf>,
    pub ws_url: Option<String>,
    pub debug_port: u16,
    pub timeout: Duration,
    pub settle: Duration,
    pub no_sandbox: bool,
    pub user_agent: Option<String>,
}

impl BrowserSettings {
    /// The single server-mode browser constructor: visible on the server
    /// display, local CDP pinned to `SERVER_DEBUG_PORT`, sandbox enabled
    /// and never an external browser endpoint.
    pub fn for_server(
        profile_dir: PathBuf,
        executable: Option<PathBuf>,
        timeout: Duration,
        settle: Duration,
        user_agent: Option<String>,
    ) -> Self {
        mark_server_profile(&profile_dir);
        Self {
            window: BrowserWindow::Visible,
            profile_dir,
            executable,
            ws_url: None,
            debug_port: SERVER_DEBUG_PORT,
            timeout,
            settle,
            no_sandbox: false,
            user_agent,
        }
    }

    pub fn from_config(config: &ScanConfig, base_path: &Path) -> Result<Self, String> {
        Self::from_config_with(config, base_path, true)
    }

    /// Builds settings for read-only browser checks without creating or
    /// changing the profile directory.
    pub fn existing_from_config(config: &ScanConfig, base_path: &Path) -> Result<Self, String> {
        Self::from_config_with(config, base_path, false)
    }

    fn from_config_with(config: &ScanConfig, base_path: &Path, prepare_profile: bool) -> Result<Self, String> {
        let server = crate::config::services::server_mode();
        let profile_dir = resolve_path(base_path, &config.profile_dir);
        let executable = config.executable.as_deref().map(|path| resolve_path(base_path, path));
        let timeout = Duration::from_secs(config.timeout_seconds.max(1));
        let settle = Duration::from_millis(config.settle_ms);

        if server {
            if prepare_profile {
                Self::prepare_profile_dir(&profile_dir).map_err(|_| server_browser_unavailable())?;
            }
            return Ok(Self::for_server(
                profile_dir,
                executable,
                timeout,
                settle,
                config.user_agent.clone(),
            ));
        }

        let window = BrowserWindow::parse(&config.window)?;
        if prepare_profile && config.ws_url.is_none() {
            Self::prepare_profile_dir(&profile_dir)?;
        }

        Ok(Self {
            window,
            profile_dir,
            executable,
            ws_url: config.ws_url.clone(),
            debug_port: config.debug_port,
            timeout,
            settle,
            no_sandbox: config.no_sandbox,
            user_agent: config.user_agent.clone(),
        })
    }

    pub(crate) fn prepare_profile_dir(profile_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(profile_dir).map_err(|error| {
            format!(
                "could not create browser profile directory {}: {error}",
                profile_dir.display()
            )
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(profile_dir, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
                format!(
                    "could not restrict browser profile directory {}: {error}",
                    profile_dir.display()
                )
            })?;
        }
        Ok(())
    }
}

const POLL_INTERVAL: Duration = Duration::from_millis(200);

const UNCERTAIN_BROWSER: &str = "the dedicated automation browser could not be verified as the browser this app launched; \
     close and reopen the dedicated browser window, then retry. Nothing was attached to or closed by this attempt.";

/// A Chrome process this app launched for one dedicated profile, recorded
/// outside the profile so other local workers can recognize it. The CDP
/// listener alone proves nothing: a stale or foreign listener on the port
/// is never mistaken for this session.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct BrowserIdentity {
    pub pid: u32,
    pub started: u64,
    pub port: u16,
    pub profile: PathBuf,
    pub browser_id: String,
}

pub(crate) fn identity_path(profile_dir: &Path) -> PathBuf {
    let name = profile_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "browser-profile".to_owned());
    let parent = profile_dir.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{name}.browser-identity.json"))
}

pub(crate) fn identity_lock_path(profile_dir: &Path) -> PathBuf {
    let name = profile_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "browser-profile".to_owned());
    let parent = profile_dir.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{name}.browser-identity.lock"))
}

const UNRESPONSIVE_BROWSER: &str = "the automation browser process is running but its debugging endpoint did not respond; close and reopen it, then retry";

/// The verified owned browser for `settings`, if one is running. An
/// explicit `BROWSER_WS_URL` browser is external, never owned, so it
/// reports `None`. Missing record or stale pid/start is verified absence
/// (`None`); corrupt/unreadable records and a live matching process whose
/// debugging endpoint does not respond are errors (unavailable). Processes
/// are never killed here.
pub async fn owned_browser(settings: &BrowserSettings) -> Result<Option<BrowserIdentity>, String> {
    if settings.ws_url.is_some() {
        return Ok(None);
    }

    let server = is_server_browser(settings);
    let Some(identity) = load_identity(&settings.profile_dir).map_err(|error| browser_error(server, error))? else {
        return Ok(None);
    };
    if server && identity.port != SERVER_DEBUG_PORT {
        return Err(server_browser_unavailable());
    }

    Ok(match check_identity(settings, &identity).await {
        OwnedState::Verified(identity) => Some(identity),
        OwnedState::Stale => None,
        OwnedState::Unresponsive => return Err(browser_error(server, UNRESPONSIVE_BROWSER.to_owned())),
        OwnedState::Uncertain(message) => return Err(browser_error(server, message)),
    })
}

enum OwnedState {
    Verified(BrowserIdentity),
    Unresponsive,
    Stale,
    Uncertain(String),
}

async fn check_identity(settings: &BrowserSettings, identity: &BrowserIdentity) -> OwnedState {
    if !path_matches(&identity.profile, &settings.profile_dir) {
        return OwnedState::Uncertain(UNCERTAIN_BROWSER.to_owned());
    }

    let Some(process) = process_info(identity.pid) else {
        return OwnedState::Stale;
    };

    // A different start time proves this is not the recorded process
    // (the pid was reused or the record is stale), never uncertainty
    // about a browser that is still the recorded one.
    if process.started != identity.started {
        return OwnedState::Stale;
    }

    if !process_matches(settings, &process, identity.port) {
        return OwnedState::Uncertain(UNCERTAIN_BROWSER.to_owned());
    }

    match observed_browser_id(identity.port).await {
        Some(browser_id) if browser_id == identity.browser_id => OwnedState::Verified(identity.clone()),
        Some(_) => OwnedState::Uncertain(UNCERTAIN_BROWSER.to_owned()),
        None => OwnedState::Unresponsive,
    }
}

/// Strict identity read for verification: a missing record is verified
/// absence, while unreadable/corrupt records are unavailable errors.
fn load_identity(profile_dir: &Path) -> Result<Option<BrowserIdentity>, String> {
    let path = identity_path(profile_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read browser identity record: {error}")),
    };

    let identity = serde_json::from_str(&text).map_err(|_| "browser identity record is corrupt".to_owned())?;
    Ok(Some(identity))
}

/// Launch recovery path: a missing/corrupt record is overwritten under the
/// identity lock after verifying any discovered process, never attaching to
/// a foreign listener.
fn load_identity_for_launch(profile_dir: &Path) -> Option<BrowserIdentity> {
    let path = identity_path(profile_dir);
    let text = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&text).ok()
}

fn store_identity(identity: &BrowserIdentity) -> Result<(), String> {
    let path = identity_path(&identity.profile);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| format!("could not create browser identity directory: {error}"))?;

    let mut bytes = serde_json::to_vec_pretty(identity).map_err(|_| "browser identity is invalid".to_owned())?;
    bytes.push(b'\n');
    write_private_atomic(&path, &bytes)
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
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

    let result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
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
        std::fs::rename(&temp, path)?;
        #[cfg(unix)]
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(|error| format!("could not store browser identity: {error}"))
}

pub(crate) fn lock_identity_file(profile_dir: &Path) -> Result<std::fs::File, String> {
    let path = identity_lock_path(profile_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create browser lock directory: {error}"))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options
        .open(&path)
        .map_err(|error| format!("could not open browser lock: {error}"))?;
    lock.lock()
        .map_err(|error| format!("could not lock browser launch: {error}"))?;
    Ok(lock)
}

struct ProcessInfo {
    started: u64,
    executable: Option<PathBuf>,
    args: Vec<String>,
}

fn process_info(pid: u32) -> Option<ProcessInfo> {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .ok()?;
    let process = system.process(sysinfo::Pid::from(pid as usize))?;

    Some(ProcessInfo {
        started: process.start_time(),
        executable: process.exe().map(Path::to_path_buf),
        args: process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
    })
}

fn all_processes() -> Result<Vec<(u32, ProcessInfo)>, String> {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .map_err(|error| format!("could not check whether Chrome is running: {error}"))?;

    Ok(system
        .processes()
        .iter()
        .map(|(pid, process)| {
            (
                pid.as_u32(),
                ProcessInfo {
                    started: process.start_time(),
                    executable: process.exe().map(Path::to_path_buf),
                    args: process
                        .cmd()
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect(),
                },
            )
        })
        .collect())
}

fn expected_executable(settings: &BrowserSettings) -> Option<PathBuf> {
    settings
        .executable
        .clone()
        .or_else(|| chromiumoxide::detection::default_executable(Default::default()).ok())
}

fn chrome_named(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy().to_ascii_lowercase();
        name.contains("chrome") || name.contains("chromium")
    })
}

fn executable_name_matches(process: &ProcessInfo) -> bool {
    process.executable.as_deref().is_some_and(chrome_named)
        || process.args.first().is_some_and(|arg| chrome_named(Path::new(arg)))
}

fn debug_port_arg(process: &ProcessInfo) -> Option<u16> {
    process.args.iter().find_map(|arg| {
        arg.strip_prefix("--remote-debugging-port=")
            .and_then(|value| value.parse().ok())
    })
}

fn profile_and_executable_match(settings: &BrowserSettings, process: &ProcessInfo) -> bool {
    // Chrome's renderers and utility processes inherit the profile and CDP flags.
    if process.args.iter().any(|arg| arg.starts_with("--type="))
        || !process.args.iter().any(|arg| {
            arg.strip_prefix("--user-data-dir=")
                .is_some_and(|value| path_matches(Path::new(value), &settings.profile_dir))
        })
    {
        return false;
    }

    // Exact-path match, or a chrome/chromium-named executable: Debian
    // detection resolves a shell wrapper (`google-chrome-stable`) that
    // execs the real binary elsewhere, so the running exe/argv[0] need
    // not equal the configured path. Pid + start + profile/port argv +
    // observed browser ID already bind the record.
    match expected_executable(settings) {
        Some(expected) => {
            process
                .executable
                .as_deref()
                .is_some_and(|exe| path_matches(exe, &expected))
                || process.args.iter().any(|arg| path_matches(Path::new(arg), &expected))
                || executable_name_matches(process)
        }
        None => executable_name_matches(process),
    }
}

fn process_matches(settings: &BrowserSettings, process: &ProcessInfo, port: u16) -> bool {
    debug_port_arg(process) == Some(port) && profile_and_executable_match(settings, process)
}

fn path_matches(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Chrome frames /json/version with Content-Length and keeps the socket open.
async fn observed_browser_id(port: u16) -> Option<String> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()
        .ok()?
        .get(format!("http://127.0.0.1:{port}/json/version"))
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK || response.content_length()? > 64 * 1024 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;
    let url = Url::parse(value.get("webSocketDebuggerUrl")?.as_str()?).ok()?;
    if url.scheme() != "ws"
        || !matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        || url.port() != Some(port)
    {
        return None;
    }
    let id = url.path().strip_prefix("/devtools/browser/")?;
    (!id.is_empty() && !id.contains('/')).then(|| id.to_owned())
}

async fn observed_browser_id_waiting(port: u16, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;

    loop {
        if let Some(observed) = observed_browser_id(port).await {
            return Some(observed);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

// The standalone managed range (mirrors standalone::ports): a conflicted
// managed preference retries only free ports inside it. Hosted/ephemeral
// preferences stay as configured; only a busy one falls back to a fresh
// ephemeral port.
const MANAGED_FIRST: u16 = 49152;
const MANAGED_LAST: u16 = 65535;

fn port_available(port: u16) -> bool {
    let loopback_ok = TcpListener::bind(("127.0.0.1", port)).is_ok();
    let wildcard_ok = TcpListener::bind(("0.0.0.0", port)).is_ok();
    loopback_ok && wildcard_ok
}

fn choose_free_port(preferred: u16) -> Option<u16> {
    let managed = (MANAGED_FIRST..=MANAGED_LAST).contains(&preferred);
    let mut candidates = vec![preferred];

    if managed {
        candidates.extend((MANAGED_FIRST..=MANAGED_LAST).filter(|port| *port != preferred));
    }

    if let Some(port) = candidates.into_iter().find(|port| port_available(*port)) {
        return Some(port);
    }

    if managed {
        None
    } else {
        TcpListener::bind(("127.0.0.1", 0))
            .ok()
            .and_then(|listener| listener.local_addr().ok())
            .map(|address| address.port())
    }
}

/// Server mode pins Chrome to its one CDP port. A busy port is never
/// replaced with another port, and the free-port chooser is never called.
fn server_browser_port() -> Option<u16> {
    port_available(SERVER_DEBUG_PORT).then_some(SERVER_DEBUG_PORT)
}

fn launch_port(settings: &BrowserSettings, server: bool) -> Option<u16> {
    if server {
        server_browser_port()
    } else {
        choose_free_port(settings.debug_port)
    }
}

/// Records a dedicated browser already serving this profile (for example
/// one opened by hand or left over from a previous app generation). The
/// process's actual debug port is adopted even when the new generation's
/// effective port differs, so an orphaned logged-in Chrome is reused and
/// never duplicated. A listener whose process does not carry this profile,
/// port, and executable is foreign and is never adopted. Server mode also
/// requires the pinned port and any recorded browser ID to match.
async fn adopt_running_browser(
    settings: &BrowserSettings,
    server: bool,
    recorded: Option<&BrowserIdentity>,
) -> Result<Option<BrowserIdentity>, String> {
    let mut matching = all_processes()?.into_iter().filter(|(pid, process)| {
        *pid != std::process::id()
            && profile_and_executable_match(settings, process)
            && (!server || debug_port_arg(process) == Some(SERVER_DEBUG_PORT))
    });
    let Some((pid, process)) = matching.next() else {
        return Ok(None);
    };
    if matching.next().is_some() {
        return Err(if server {
            server_browser_unavailable()
        } else {
            UNCERTAIN_BROWSER.to_owned()
        });
    }
    // Starting Chrome again with an occupied profile opens another window,
    // even when the original browser is not answering CDP yet.
    let port = debug_port_arg(&process).ok_or_else(|| {
        if server {
            server_browser_unavailable()
        } else {
            UNCERTAIN_BROWSER.to_owned()
        }
    })?;
    if server && port != SERVER_DEBUG_PORT {
        return Ok(None);
    }
    let Some(browser_id) = observed_browser_id(port).await else {
        return Err(if server {
            server_browser_unavailable()
        } else {
            UNCERTAIN_BROWSER.to_owned()
        });
    };
    if server
        && let Some(recorded) = recorded
        && recorded.browser_id != browser_id
    {
        return Err(server_browser_unavailable());
    }
    Ok(Some(BrowserIdentity {
        pid,
        started: process.started,
        port,
        profile: settings.profile_dir.clone(),
        browser_id,
    }))
}

async fn wait_process_start(pid: u32, timeout: Duration) -> Option<u64> {
    let deadline = Instant::now() + timeout;

    loop {
        if let Some(process) = process_info(pid) {
            return Some(process.started);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// The arguments for a Chrome that outlives the app and speaks CDP on `debug_port`.
pub fn detached_args(settings: &BrowserSettings) -> Vec<String> {
    detached_args_with_port(settings, settings.debug_port)
}

fn detached_args_with_port(settings: &BrowserSettings, port: u16) -> Vec<String> {
    let mut args: Vec<String> = launch_args().iter().map(|arg| (*arg).to_owned()).collect();
    let server = is_server_browser(settings);

    args.push(format!("--remote-debugging-port={port}"));
    args.push("--remote-debugging-address=127.0.0.1".into());
    args.push(format!("--user-data-dir={}", settings.profile_dir.display()));
    args.push("--window-size=1280,900".into());

    if settings.window.is_headless() && !server {
        args.push("--headless".into());
    }

    if settings.no_sandbox && !server {
        args.push("--no-sandbox".into());
        args.push("--disable-setuid-sandbox".into());
    }

    args
}

struct Host {
    browser: Arc<Mutex<Browser>>,
    handler: tokio::task::JoinHandle<()>,
    key: String,
}

fn existing_connect_error(settings: &BrowserSettings, error: String) -> String {
    if is_server_browser(settings) {
        server_browser_unavailable()
    } else {
        error
    }
}

fn existing_connect_timeout(settings: &BrowserSettings) -> String {
    if is_server_browser(settings) {
        server_browser_unavailable()
    } else {
        "browser connection timed out".to_string()
    }
}

fn host_key(settings: &BrowserSettings) -> String {
    match &settings.ws_url {
        Some(ws_url) => format!("ws:{ws_url}"),
        None => format!("profile:{}", settings.profile_dir.display()),
    }
}

async fn cached_host_alive(browser: &Arc<Mutex<Browser>>, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, async {
            let browser = browser.lock().await;
            if browser.pages().await.is_err() {
                return false;
            }
            // chromiumoxide's pages() reads the handler's cached targets and
            // does not touch the connection, so issue a real bounded CDP call.
            browser.execute(GetTargetsParams::default()).await.is_ok()
        })
        .await,
        Ok(true)
    )
}

static HOST: OnceLock<Mutex<Option<Host>>> = OnceLock::new();

fn host() -> &'static Mutex<Option<Host>> {
    HOST.get_or_init(|| Mutex::new(None))
}

/// A process-wide Chrome shared by scans and Apply.
#[derive(Clone)]
pub struct BrowserHandle {
    browser: Arc<Mutex<Browser>>,
}

impl BrowserHandle {
    pub async fn open(settings: &BrowserSettings) -> Result<Self, String> {
        let key = host_key(settings);
        loop {
            let cached = {
                let host_guard = host().lock().await;
                host_guard
                    .as_ref()
                    .filter(|existing| existing.key == key)
                    .map(|existing| existing.browser.clone())
            };
            if let Some(browser_arc) = cached {
                if cached_host_alive(&browser_arc, settings.timeout).await {
                    let host_guard = host().lock().await;
                    if host_guard
                        .as_ref()
                        .is_some_and(|existing| existing.key == key && Arc::ptr_eq(&existing.browser, &browser_arc))
                    {
                        return Ok(Self { browser: browser_arc });
                    }
                    continue;
                }
                let mut host_guard = host().lock().await;
                let same = host_guard
                    .as_ref()
                    .is_some_and(|existing| existing.key == key && Arc::ptr_eq(&existing.browser, &browser_arc));
                if !same {
                    drop(host_guard);
                    continue;
                }
                if let Some(stale) = host_guard.take() {
                    stale.handler.abort();
                }
                let (browser, handler) = open_browser(settings).await?;
                let handler = tokio::spawn(async move {
                    let mut handler = handler;
                    while handler.next().await.is_some() {}
                });
                let browser = Arc::new(Mutex::new(browser));
                *host_guard = Some(Host {
                    browser: browser.clone(),
                    handler,
                    key,
                });
                return Ok(Self { browser });
            }

            let mut host_guard = host().lock().await;
            if host_guard.as_ref().is_some_and(|existing| existing.key == key) {
                drop(host_guard);
                continue;
            }
            if let Some(stale) = host_guard.take() {
                stale.handler.abort();
            }
            let (browser, handler) = open_browser(settings).await?;
            let handler = tokio::spawn(async move {
                let mut handler = handler;
                while handler.next().await.is_some() {}
            });
            let browser = Arc::new(Mutex::new(browser));
            *host_guard = Some(Host {
                browser: browser.clone(),
                handler,
                key,
            });
            return Ok(Self { browser });
        }
    }

    /// Reuses an already-running browser without launching Chrome or touching
    /// a page. Returns `None` only when the browser is verified absent;
    /// connect/identity failures are errors (unavailable).
    pub async fn open_existing(settings: &BrowserSettings) -> Result<Option<Self>, String> {
        let key = host_key(settings);
        loop {
            let cached = {
                let host_guard = host().lock().await;
                host_guard
                    .as_ref()
                    .filter(|existing| existing.key == key)
                    .map(|existing| existing.browser.clone())
            };
            if let Some(browser_arc) = &cached
                && cached_host_alive(browser_arc, settings.timeout).await
            {
                let host_guard = host().lock().await;
                if host_guard
                    .as_ref()
                    .is_some_and(|existing| existing.key == key && Arc::ptr_eq(&existing.browser, browser_arc))
                {
                    return Ok(Some(Self {
                        browser: browser_arc.clone(),
                    }));
                }
                continue;
            }
            let mut host_guard = host().lock().await;
            let still_same = match (&cached, host_guard.as_ref()) {
                (Some(browser), Some(existing)) => existing.key == key && Arc::ptr_eq(&existing.browser, browser),
                (None, None) => true,
                (None, Some(existing)) => existing.key != key,
                (Some(_), None) => false,
            };
            if !still_same {
                drop(host_guard);
                continue;
            }
            if let Some(stale) = host_guard.take() {
                stale.handler.abort();
            }
            break;
        }

        let endpoint = if let Some(ws_url) = &settings.ws_url {
            if !ws_url.starts_with("ws://") && !ws_url.starts_with("wss://") {
                return Err(existing_connect_error(
                    settings,
                    "browser endpoint is not a WebSocket URL".to_string(),
                ));
            }
            ws_url.clone()
        } else {
            let Some(identity) = owned_browser(settings).await? else {
                return Ok(None);
            };
            ws_endpoint(identity.port, &identity.browser_id)
        };

        let (browser, handler) = match tokio::time::timeout(settings.timeout, connect(settings, endpoint)).await {
            Ok(Ok(parts)) => parts,
            Ok(Err(error)) => return Err(existing_connect_error(settings, error)),
            Err(_) => return Err(existing_connect_timeout(settings)),
        };
        let handler = tokio::spawn(async move {
            let mut handler = handler;
            while handler.next().await.is_some() {}
        });
        let browser = Arc::new(Mutex::new(browser));
        *host().lock().await = Some(Host {
            browser: browser.clone(),
            handler,
            key,
        });

        Ok(Some(Self { browser }))
    }

    /// Bounded, read-only tab snapshot for GET detail checks. Reuses an
    /// existing process connection without replacing/aborting it, and never
    /// launches Chrome or mutates the process-global host cache. Returns
    /// `None` only when no owned browser is verified present.
    pub async fn read_existing_tabs(
        settings: &BrowserSettings,
        timeout: Duration,
    ) -> Result<Option<Vec<crate::services::application::tabs::TabInfo>>, String> {
        let timeout = timeout.min(settings.timeout);
        let existing = {
            let host_guard = host().lock().await;
            host_guard
                .as_ref()
                .filter(|existing| existing.key == host_key(settings))
                .map(|existing| existing.browser.clone())
        };
        if let Some(browser) = existing {
            let handle = Self { browser };
            if let Ok(Ok(tabs)) = tokio::time::timeout(timeout, handle.tabs()).await {
                return Ok(Some(tabs));
            }
        }

        let endpoint = if let Some(ws_url) = &settings.ws_url {
            if !ws_url.starts_with("ws://") && !ws_url.starts_with("wss://") {
                return Err(existing_connect_error(
                    settings,
                    "browser endpoint is not a WebSocket URL".to_string(),
                ));
            }
            ws_url.clone()
        } else {
            let Some(identity) = owned_browser(settings).await? else {
                return Ok(None);
            };
            ws_endpoint(identity.port, &identity.browser_id)
        };

        let (browser, handler) = match tokio::time::timeout(timeout, connect(settings, endpoint)).await {
            Ok(Ok(parts)) => parts,
            Ok(Err(error)) => return Err(existing_connect_error(settings, error)),
            Err(_) => return Err(existing_connect_timeout(settings)),
        };
        let handler_task = tokio::spawn(async move {
            let mut handler = handler;
            while handler.next().await.is_some() {}
        });
        let handle = Self {
            browser: Arc::new(Mutex::new(browser)),
        };
        let result = match tokio::time::timeout(timeout, handle.tabs()).await {
            Ok(result) => result,
            Err(_) => Err(existing_connect_timeout(settings)),
        };
        drop(handle);
        handler_task.abort();

        result.map(Some)
    }

    #[cfg(debug_assertions)]
    pub fn has_cached_host(settings: &BrowserSettings) -> bool {
        host()
            .try_lock()
            .map(|guard| guard.as_ref().is_some_and(|host| host.key == host_key(settings)))
            .unwrap_or(false)
    }

    pub async fn new_page(&self, url: &str) -> Result<Page, String> {
        self.browser
            .lock()
            .await
            .new_page(url)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn pages(&self) -> Result<Vec<Page>, String> {
        let browser = self.browser.lock().await;
        let pages = browser.pages().await.map_err(|error| error.to_string())?;
        if !pages.is_empty() {
            return Ok(pages);
        }
        // On reconnect, discovery can see a tab before its page session attaches.
        let targets = browser
            .execute(GetTargetsParams::default())
            .await
            .map_err(|error| error.to_string())?;
        if !targets.result.target_infos.iter().any(|target| target.r#type == "page") {
            return Ok(pages);
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let pages = browser.pages().await.map_err(|error| error.to_string())?;
                if !pages.is_empty() {
                    return Ok(pages);
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| "Chrome did not attach to the existing tab".to_string())?
    }

    pub async fn show_existing_or_blank(&self) -> Result<(), String> {
        let page = match self.pages().await?.into_iter().next() {
            Some(page) => page,
            None => self.new_page("about:blank").await?,
        };
        self.show(&page).await
    }

    pub async fn minimize(&self, page: &Page) -> Result<(), String> {
        self.set_window_state(page, WindowState::Minimized).await
    }

    pub async fn show(&self, page: &Page) -> Result<(), String> {
        self.set_window_state(page, WindowState::Normal).await?;

        page.bring_to_front()
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    async fn set_window_state(&self, page: &Page, state: WindowState) -> Result<(), String> {
        let browser = self.browser.lock().await;
        let target = page.target_id().clone();
        let window = browser
            .execute(GetWindowForTargetParams::builder().target_id(target).build())
            .await
            .map_err(|error| error.to_string())?;

        let bounds = Bounds::builder().window_state(state).build();

        browser
            .execute(SetWindowBoundsParams::new(window.result.window_id, bounds))
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Closes the shared Chrome. Only ignored tests and explicit cleanup use this.
    pub async fn shutdown() -> Result<(), String> {
        let Some(Host { browser, handler, .. }) = host().lock().await.take() else {
            return Ok(());
        };

        let result = browser
            .lock()
            .await
            .close()
            .await
            .map(|_| ())
            .map_err(|error| error.to_string());

        handler.abort();

        result
    }
}

fn handler_config(settings: &BrowserSettings) -> HandlerConfig {
    HandlerConfig {
        ignore_https_errors: false,
        request_timeout: settings.timeout,
        ..Default::default()
    }
}

async fn connect(settings: &BrowserSettings, endpoint: impl Into<String>) -> Result<(Browser, Handler), String> {
    Browser::connect_with_config(endpoint, handler_config(settings))
        .await
        .map_err(|error| format!("could not connect to browser: {error}"))
}

async fn open_browser(settings: &BrowserSettings) -> Result<(Browser, Handler), String> {
    let server = is_server_browser(settings);
    open_browser_inner(settings)
        .await
        .map_err(|error| browser_error(server, error))
}

async fn open_browser_inner(settings: &BrowserSettings) -> Result<(Browser, Handler), String> {
    if let Some(ws_url) = &settings.ws_url {
        return tokio::time::timeout(settings.timeout, connect(settings, ws_url.clone()))
            .await
            .map_err(|_| "The automation browser timed out. Check BROWSER_WS_URL and retry.".to_string())?;
    }

    let endpoint = owned_endpoint(settings).await?;
    let port = Url::parse(&endpoint)
        .ok()
        .and_then(|url| url.port())
        .unwrap_or(settings.debug_port);

    tokio::time::timeout(settings.timeout, connect(settings, endpoint.clone()))
        .await
        .map_err(|_| launch_error(port, "timed out waiting for Chrome"))?
        .map_err(|error| launch_error(port, &error))
}

/// The websocket endpoint of the verified owned browser, launching and
/// recording one under the interprocess identity lock when none is
/// verified. Foreign listeners are never attached to and never killed.
async fn owned_endpoint(settings: &BrowserSettings) -> Result<String, String> {
    let server = is_server_browser(settings);
    let endpoint = {
        let profile = settings.profile_dir.clone();
        let _lock = tokio::task::spawn_blocking(move || lock_identity_file(&profile))
            .await
            .map_err(|error| browser_error(server, error.to_string()))?
            .map_err(|error| browser_error(server, error))?;
        let mut last_error: Option<String> = None;
        let mut recorded = None;

        let mut endpoint = None;
        for _attempt in 0..2 {
            if let Some(identity) = load_identity_for_launch(&settings.profile_dir) {
                recorded = Some(identity.clone());
                match check_identity(settings, &identity).await {
                    OwnedState::Verified(identity) => {
                        if server && identity.port != SERVER_DEBUG_PORT {
                            return Err(server_browser_unavailable());
                        }
                        endpoint = Some(ws_endpoint(identity.port, &identity.browser_id));
                        break;
                    }
                    OwnedState::Uncertain(message) => return Err(browser_error(server, message)),
                    OwnedState::Unresponsive => {
                        return Err(browser_error(server, UNRESPONSIVE_BROWSER.to_owned()));
                    }
                    OwnedState::Stale => {}
                }
            }

            let adopted = adopt_running_browser(settings, server, recorded.as_ref())
                .await
                .map_err(|message| browser_error(server, message))?;
            if let Some(identity) = adopted {
                let found = ws_endpoint(identity.port, &identity.browser_id);
                store_identity(&identity).map_err(|error| browser_error(server, error))?;
                endpoint = Some(found);
                break;
            }

            let Some(candidate) = launch_port(settings, server) else {
                return Err(if server {
                    server_browser_unavailable()
                } else {
                    launch_error(
                        settings.debug_port,
                        "no free managed port for the dedicated browser; close the conflicting application or choose another port",
                    )
                });
            };

            let pid = spawn_chrome(settings, candidate).map_err(|error| browser_error(server, error))?;
            let Some(browser_id) = observed_browser_id_waiting(candidate, settings.timeout).await else {
                last_error = Some(if server {
                    server_browser_unavailable()
                } else {
                    launch_error(candidate, "timed out waiting for Chrome")
                });
                // A still-starting Chrome holds the profile and debug port;
                // spawning a second instance on a fallback port only creates
                // duplicate browsers. Leave it adoptable by the next attempt.
                if process_info(pid).is_some() {
                    break;
                }
                continue;
            };
            let Some(started) = wait_process_start(pid, Duration::from_secs(2)).await else {
                last_error = Some(if server {
                    server_browser_unavailable()
                } else {
                    launch_error(candidate, "launched Chrome exited before it could be identified")
                });
                continue;
            };

            store_identity(&BrowserIdentity {
                pid,
                started,
                port: candidate,
                profile: settings.profile_dir.clone(),
                browser_id: browser_id.clone(),
            })
            .map_err(|error| browser_error(server, error))?;
            endpoint = Some(ws_endpoint(candidate, &browser_id));
            break;
        }

        match endpoint {
            Some(endpoint) => endpoint,
            None => {
                return Err(if server {
                    server_browser_unavailable()
                } else {
                    last_error.unwrap_or_else(|| launch_error(settings.debug_port, UNCERTAIN_BROWSER))
                });
            }
        }
    };

    Ok(endpoint)
}

fn ws_endpoint(port: u16, browser_id: &str) -> String {
    format!("ws://127.0.0.1:{port}/devtools/browser/{browser_id}")
}

fn launch_error(port: u16, reason: &str) -> String {
    format!(
        "could not start Chrome on port {port}: {reason}. Install Chrome/Chromium, set BROWSER_PATH, use BROWSER_WINDOW=headless on a display-less server, or set BROWSER_WS_URL. \
         If a dedicated browser window is open, close and reopen it, then retry."
    )
}

fn chrome_executable(settings: &BrowserSettings) -> Result<PathBuf, String> {
    match &settings.executable {
        Some(path) => Ok(path.clone()),
        None => chromiumoxide::detection::default_executable(Default::default())
            .map_err(|error| format!("could not find Chrome/Chromium: {error}")),
    }
}

fn chrome_command(
    settings: &BrowserSettings,
    port: u16,
    base: impl Fn(&str) -> Option<OsString>,
) -> Result<Command, String> {
    let executable = chrome_executable(settings)?;
    Ok(chrome_command_for(
        &executable,
        &detached_args_with_port(settings, port),
        base,
    ))
}

fn chrome_command_for(executable: &Path, args: &[String], base: impl Fn(&str) -> Option<OsString>) -> Command {
    let mut command = Command::new(executable);
    command
        .args(args)
        .env_clear()
        .envs(chrome_environment(base))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        // SAFETY: pre_exec runs in the forked child before exec. The helper
        // only makes async-signal-safe fcntl/close_range calls, marking every
        // inherited descriptor above stdio close-on-exec so liveness/IPC
        // descriptors never reach untrusted page content.
        unsafe {
            command.pre_exec(|| {
                close_inherited_descriptors_on_exec();
                Ok(())
            });
        }
    }

    command
}

#[cfg(unix)]
unsafe extern "C" {
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn getdtablesize() -> i32;
}

#[cfg(all(target_os = "linux", not(target_arch = "mips"), not(target_arch = "mips64")))]
unsafe extern "C" {
    fn syscall(num: std::os::raw::c_long, ...) -> std::os::raw::c_long;
}

#[cfg(unix)]
fn close_inherited_descriptors_on_exec() {
    #[cfg(all(target_os = "linux", not(target_arch = "mips"), not(target_arch = "mips64")))]
    {
        const CLOSE_RANGE_CLOEXEC: u32 = 1 << 2;
        const SYS_CLOSE_RANGE: std::os::raw::c_long = 436;
        // Use the raw syscall instead of the glibc close_range symbol so the
        // binary still starts on older glibc; older kernels fail the syscall
        // and fall through to fcntl below.
        // SAFETY: plain syscall wrapper on the numeric fd range; no memory
        // or Rust runtime state is touched in the forked child.
        let result = unsafe {
            syscall(
                SYS_CLOSE_RANGE,
                3 as std::os::raw::c_long,
                u32::MAX as std::os::raw::c_long,
                CLOSE_RANGE_CLOEXEC as std::os::raw::c_long,
            )
        };
        if result == 0 {
            return;
        }
    }

    const F_SETFD: i32 = 2;
    const FD_CLOEXEC: i32 = 1;
    // SAFETY: getdtablesize/fcntl take only integer arguments.
    let max = unsafe { getdtablesize() }.max(3);
    for fd in 3..max {
        // SAFETY: F_SETFD only sets the descriptor flag; EBADF is ignored.
        unsafe {
            fcntl(fd, F_SETFD, FD_CLOEXEC);
        }
    }
}

fn spawn_chrome(settings: &BrowserSettings, port: u16) -> Result<u32, String> {
    let mut command = chrome_command(settings, port, |key| std::env::var_os(key))?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not launch Chrome: {error}"))?;
    let pid = child.id();

    std::thread::spawn(move || {
        let _ = child.wait();
    });

    Ok(pid)
}

fn resolve_path(base_path: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value);

    if path.is_absolute() { path } else { base_path.join(path) }
}

pub fn public_http_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && is_public_host(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_settings(executable: Option<PathBuf>) -> BrowserSettings {
        BrowserSettings {
            window: BrowserWindow::Minimized,
            profile_dir: PathBuf::from("/tmp/cv-test-profile"),
            executable,
            ws_url: None,
            debug_port: 7002,
            timeout: Duration::from_secs(5),
            settle: Duration::from_millis(10),
            no_sandbox: false,
            user_agent: None,
        }
    }

    fn process(executable: &str, args: &[&str]) -> ProcessInfo {
        ProcessInfo {
            started: 1_700_000_000,
            executable: Some(PathBuf::from(executable)),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    // Debian-style detection resolves `google-chrome-stable`, a shell
    // wrapper that execs /opt/google/chrome/chrome: neither exe nor
    // argv[0] is the configured wrapper path, and no argv element is.
    #[test]
    fn wrapper_executable_matches_by_chrome_name() {
        let settings = test_settings(Some(PathBuf::from("/usr/bin/google-chrome-stable")));
        let process = process(
            "/opt/google/chrome/chrome",
            &[
                "/opt/google/chrome/chrome",
                "--user-data-dir=/tmp/cv-test-profile",
                "--remote-debugging-port=7002",
            ],
        );

        assert!(process_matches(&settings, &process, 7002));
    }

    #[test]
    fn unrelated_executable_does_not_match() {
        let settings = test_settings(Some(PathBuf::from("/usr/bin/google-chrome-stable")));
        let process = process(
            "/usr/bin/python3",
            &[
                "/usr/bin/python3",
                "/tmp/fake-chrome.py",
                "--user-data-dir=/tmp/cv-test-profile",
                "--remote-debugging-port=7002",
            ],
        );

        assert!(!process_matches(&settings, &process, 7002));
    }

    fn identity(pid: u32, started: u64) -> BrowserIdentity {
        BrowserIdentity {
            pid,
            started,
            port: 7002,
            profile: PathBuf::from("/tmp/cv-test-profile"),
            browser_id: "recorded".into(),
        }
    }

    #[tokio::test]
    async fn dead_pid_is_stale() {
        let settings = test_settings(None);

        assert!(matches!(
            check_identity(&settings, &identity(4_000_000_000, 1_700_000_000)).await,
            OwnedState::Stale
        ));
    }

    // A live pid whose start time differs is a different process reusing
    // the pid: the recorded instance is gone, so this is Stale.
    #[tokio::test]
    async fn start_mismatch_is_stale_not_uncertain() {
        let settings = test_settings(None);
        let pid = std::process::id();

        assert!(matches!(
            check_identity(&settings, &identity(pid, 1)).await,
            OwnedState::Stale
        ));
    }

    // Same pid and start, but the process facets do not match: uncertain.
    #[tokio::test]
    async fn same_start_facet_mismatch_is_uncertain() {
        let settings = test_settings(None);
        let pid = std::process::id();
        let started = process_info(pid).unwrap().started;

        assert!(matches!(
            check_identity(&settings, &identity(pid, started)).await,
            OwnedState::Uncertain(_)
        ));
    }

    #[test]
    fn chrome_receives_only_required_environment() {
        use std::collections::HashMap;
        use std::ffi::OsString;

        let seeded: HashMap<&str, &str> = HashMap::from([
            ("APP_KEY", "base64:synthetic-app-key"),
            ("AI_API_KEY", "synthetic-ai-key"),
            ("REVERB_APP_SECRET", "synthetic-reverb-secret"),
            ("STANDALONE_CREDENTIAL_TOKEN", "synthetic-token"),
            ("CV_STANDALONE_CONFIG_FILE", "/tmp/cv-child.json"),
            ("CV_STANDALONE_LIVENESS_FD", "3"),
            ("SESSION_COOKIE", "__Host-cv_secret"),
            ("CV_COOKIE", "session=secret"),
            ("DISPLAY", ":1"),
            ("XAUTHORITY", "/tmp/cv-xauthority"),
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/cv"),
            ("LANG", "C.UTF-8"),
            ("TMPDIR", "/tmp/cv"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("SystemRoot", "C:\\Windows"),
            ("LOCALAPPDATA", "C:\\Users\\cv\\AppData\\Local"),
            ("SECURITYSESSIONID", "synthetic-session"),
            ("__CF_USER_TEXT_ENCODING", "0x1F5:0:0"),
        ]);
        let base = |key: &str| seeded.get(key).map(|value| OsString::from(*value));

        let environment = chrome_environment(base);
        let names: Vec<String> = environment
            .iter()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        for forbidden in [
            "APP_KEY",
            "AI_API_KEY",
            "REVERB_APP_SECRET",
            "STANDALONE_CREDENTIAL_TOKEN",
            "CV_STANDALONE_CONFIG_FILE",
            "CV_STANDALONE_LIVENESS_FD",
            "SESSION_COOKIE",
            "CV_COOKIE",
        ] {
            assert!(!names.iter().any(|name| name == forbidden), "{forbidden} leaked");
        }

        let dir = tempfile::tempdir().unwrap();
        let settings = BrowserSettings::for_server(
            dir.path().join("profile"),
            Some(PathBuf::from("/usr/bin/chrome")),
            Duration::from_secs(5),
            Duration::from_millis(10),
            None,
        );
        assert_eq!(settings.window, BrowserWindow::Visible);
        assert!(!settings.window.is_headless());
        assert_eq!(settings.debug_port, 49_739);
        assert!(!settings.no_sandbox);

        let command = chrome_command(&settings, settings.debug_port, base).expect("command");
        let command_env: HashMap<OsString, OsString> = command
            .get_envs()
            .filter_map(|(key, value)| Some((key.to_os_string(), value?.to_os_string())))
            .collect();
        for forbidden in [
            "APP_KEY",
            "AI_API_KEY",
            "REVERB_APP_SECRET",
            "STANDALONE_CREDENTIAL_TOKEN",
            "CV_STANDALONE_CONFIG_FILE",
            "CV_STANDALONE_LIVENESS_FD",
            "SESSION_COOKIE",
            "CV_COOKIE",
        ] {
            assert!(
                !command_env.contains_key(&OsString::from(forbidden)),
                "{forbidden} reached Chrome"
            );
        }
        for (key, value) in [
            ("DISPLAY", ":1"),
            ("XAUTHORITY", "/tmp/cv-xauthority"),
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/cv"),
            ("LANG", "C.UTF-8"),
            ("TMPDIR", "/tmp/cv"),
            ("SystemRoot", "C:\\Windows"),
            ("SECURITYSESSIONID", "synthetic-session"),
        ] {
            assert_eq!(
                command_env.get(&OsString::from(key)),
                Some(&OsString::from(value)),
                "{key} missing from Chrome environment"
            );
        }
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|arg| arg == "--headless"));
        assert!(!args.iter().any(|arg| arg == "--no-sandbox"));
    }

    #[tokio::test]
    async fn server_identity_errors_are_generic_and_desktop_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("server-profile");
        std::fs::create_dir_all(&profile).unwrap();
        let started = process_info(std::process::id()).unwrap().started;
        store_identity(&BrowserIdentity {
            pid: std::process::id(),
            started,
            port: SERVER_DEBUG_PORT,
            profile: profile.clone(),
            browser_id: "recorded".into(),
        })
        .unwrap();
        let server =
            BrowserSettings::for_server(profile, None, Duration::from_secs(5), Duration::from_millis(10), None);
        let error = owned_browser(&server).await.unwrap_err();
        assert_eq!(error, SERVER_BROWSER_UNAVAILABLE);
        for forbidden in [
            "49739",
            "close",
            "reopen",
            "BROWSER_WS_URL",
            "headless",
            "could not",
            &dir.path().to_string_lossy(),
        ] {
            assert!(
                !error.contains(forbidden),
                "server identity error leaked {forbidden}: {error}"
            );
        }

        let desktop_profile = dir.path().join("desktop-profile");
        std::fs::create_dir_all(&desktop_profile).unwrap();
        store_identity(&BrowserIdentity {
            pid: std::process::id(),
            started,
            port: 7002,
            profile: desktop_profile.clone(),
            browser_id: "recorded".into(),
        })
        .unwrap();
        let desktop = BrowserSettings {
            window: BrowserWindow::Minimized,
            profile_dir: desktop_profile,
            executable: None,
            ws_url: None,
            debug_port: 7002,
            timeout: Duration::from_secs(5),
            settle: Duration::from_millis(10),
            no_sandbox: false,
            user_agent: None,
        };
        let error = owned_browser(&desktop).await.unwrap_err();
        assert_eq!(error, UNCERTAIN_BROWSER);
        assert!(error.contains("close and reopen"), "{error}");
    }

    #[test]
    fn server_profile_marker_does_not_bleed_to_desktop_shape() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("shared-profile");
        let server =
            BrowserSettings::for_server(profile, None, Duration::from_secs(5), Duration::from_millis(10), None);
        assert!(is_server_browser(&server));
        let desktop = BrowserSettings {
            window: BrowserWindow::Minimized,
            debug_port: 7002,
            ..server.clone()
        };
        assert!(
            !is_server_browser(&desktop),
            "desktop settings reusing a path must not inherit server mode"
        );
    }

    #[test]
    fn fallback_port_stays_in_managed_range() {
        let holder = (MANAGED_FIRST..=MANAGED_LAST)
            .find_map(|port| {
                TcpListener::bind(("127.0.0.1", port))
                    .ok()
                    .map(|listener| (port, listener))
            })
            .expect("a free managed port");
        let port = choose_free_port(holder.0).expect("a free managed port");
        assert_ne!(port, holder.0);
        assert!((MANAGED_FIRST..=MANAGED_LAST).contains(&port));
        drop(holder.1);
    }
}
