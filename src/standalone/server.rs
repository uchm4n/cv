use std::ffi::OsString;
use std::fs;
use std::fs::OpenOptions;
use std::io::{self, Read as _};
use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::OpenFlags;
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use super::{Paths, StandaloneError, settings};

const USAGE: &str = "usage: cv [--login-startup | --server [--set-password | --recover-update [--restore-data]]]";

pub const MAINTENANCE_LOCK_FILE: &str = "server-maintenance.lock";
pub const MAINTENANCE_OPERATION_FILE: &str = "server-maintenance-operation.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MaintenanceOperation {
    Restore,
    Update,
}

impl MaintenanceOperation {
    pub fn key(self) -> &'static str {
        match self {
            Self::Restore => "restore",
            Self::Update => "update",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaintenanceError {
    Busy,
    Unavailable,
}

impl MaintenanceError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Busy => "maintenance_busy",
            Self::Unavailable => "maintenance_unavailable",
        }
    }
}

impl std::fmt::Display for MaintenanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for MaintenanceError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintenanceOperationFile {
    version: u32,
    operation: MaintenanceOperation,
}

/// Exclusive maintenance gate for server mode, separate from the short
/// TransferStore metadata lock: an OS file lock serializes live operations
/// and a persisted operation marker keeps claimed restore/update work
/// blocking across process death or restart until its journal resolves.
pub struct MaintenanceLock {
    _file: fs::File,
    config: std::path::PathBuf,
    operation: Option<MaintenanceOperation>,
    marker_owned: bool,
}

impl MaintenanceLock {
    /// Short exclusive section (settings apply, transfer begin, browser
    /// profile updates): never held across request network waits.
    pub fn try_acquire(config: &Path) -> Result<Self, MaintenanceError> {
        if super::restore::journal_present(config) || super::server_update::journal_present(config) {
            return Err(MaintenanceError::Busy);
        }
        let file = open_maintenance_lock_file(config)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(MaintenanceError::Busy),
            Err(std::fs::TryLockError::Error(_)) => return Err(MaintenanceError::Unavailable),
        }
        if super::restore::journal_present(config)
            || super::server_update::journal_present(config)
            || read_operation_marker(config)?.is_some()
        {
            return Err(MaintenanceError::Busy);
        }
        Ok(Self {
            _file: file,
            config: config.to_path_buf(),
            operation: None,
            marker_owned: false,
        })
    }

    /// Begin a claimed long operation from the HTTP process: persist the
    /// marker and keep it after the guard is persisted, releasing only the
    /// OS lock for the supervisor to take over.
    pub fn try_begin_operation(config: &Path, operation: MaintenanceOperation) -> Result<Self, MaintenanceError> {
        let mut guard = Self::try_acquire(config)?;
        write_operation_marker(config, operation)?;
        guard.operation = Some(operation);
        guard.marker_owned = true;
        Ok(guard)
    }

    /// Supervisor takeover for a claimed restore/update. A transient HTTP
    /// short lock may still be unwinding after writing the marker, so wait
    /// only briefly for it; conflicting markers fail closed.
    pub fn acquire_operation(config: &Path, operation: MaintenanceOperation) -> Result<Self, MaintenanceError> {
        if super::restore::journal_present(config) || super::server_update::journal_present(config) {
            return Err(MaintenanceError::Busy);
        }
        let file = open_maintenance_lock_file(config)?;
        let deadline = Instant::now() + Duration::from_millis(750);
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(std::fs::TryLockError::WouldBlock) => return Err(MaintenanceError::Busy),
                Err(std::fs::TryLockError::Error(_)) => return Err(MaintenanceError::Unavailable),
            }
        }
        match read_operation_marker(config)? {
            Some(existing) if existing != operation => return Err(MaintenanceError::Busy),
            Some(_) => {}
            None => {
                if super::restore::journal_present(config) || super::server_update::journal_present(config) {
                    return Err(MaintenanceError::Busy);
                }
                write_operation_marker(config, operation)?;
            }
        }
        Ok(Self {
            _file: file,
            config: config.to_path_buf(),
            operation: Some(operation),
            marker_owned: true,
        })
    }

    /// Non-blocking availability check for early request validation.
    pub fn check_idle(config: &Path) -> Result<(), MaintenanceError> {
        if super::restore::journal_present(config) || super::server_update::journal_present(config) {
            return Err(MaintenanceError::Busy);
        }
        if read_operation_marker(config)?.is_some() {
            return Err(MaintenanceError::Busy);
        }
        Ok(())
    }

    pub fn operation(&self) -> Option<MaintenanceOperation> {
        self.operation
    }

    /// Hand ownership to the supervisor: drop the OS lock but leave the
    /// persisted operation marker in place for journal resolution.
    pub fn persist_marker(mut self) {
        self.marker_owned = false;
    }

    pub fn read_operation_marker(config: &Path) -> Result<Option<MaintenanceOperation>, MaintenanceError> {
        read_operation_marker(config)
    }

    pub fn clear_marker_if(config: &Path, operation: MaintenanceOperation) {
        if read_operation_marker(config).ok().flatten() == Some(operation) {
            let _ = clear_operation_marker_file(config);
        }
    }
}

impl Drop for MaintenanceLock {
    fn drop(&mut self) {
        if self.marker_owned {
            let _ = clear_operation_marker_file(&self.config);
        }
    }
}

fn open_maintenance_lock_file(config: &Path) -> Result<fs::File, MaintenanceError> {
    settings::ensure_private_dir(config).map_err(|_| MaintenanceError::Unavailable)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options
        .open(config.join(MAINTENANCE_LOCK_FILE))
        .map_err(|_| MaintenanceError::Unavailable)
}

fn read_operation_marker(config: &Path) -> Result<Option<MaintenanceOperation>, MaintenanceError> {
    let Some(file) = read_private_json::<MaintenanceOperationFile>(config, MAINTENANCE_OPERATION_FILE)
        .map_err(|_| MaintenanceError::Unavailable)?
    else {
        return Ok(None);
    };
    if file.version != SERVER_MARKER_VERSION {
        return Err(MaintenanceError::Unavailable);
    }
    Ok(Some(file.operation))
}

fn write_operation_marker(config: &Path, operation: MaintenanceOperation) -> Result<(), MaintenanceError> {
    settings::ensure_private_dir(config).map_err(|_| MaintenanceError::Unavailable)?;
    let file = MaintenanceOperationFile {
        version: SERVER_MARKER_VERSION,
        operation,
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(|_| MaintenanceError::Unavailable)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&config.join(MAINTENANCE_OPERATION_FILE), &bytes)
        .map_err(|_| MaintenanceError::Unavailable)
}

fn clear_operation_marker_file(config: &Path) -> io::Result<()> {
    match fs::remove_file(config.join(MAINTENANCE_OPERATION_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(config) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Register SIGINT/SIGTERM to set one atomic flag before any boot work.
/// signal-hook's flag handler performs only an atomic store: no logging,
/// allocation or filesystem I/O runs in signal context.
#[cfg(target_os = "linux")]
pub(super) fn install_signal_flags() -> Result<std::sync::Arc<std::sync::atomic::AtomicBool>, StandaloneError> {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let flag = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::signal::SIGINT,
        signal_hook::consts::signal::SIGTERM,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&flag)).map_err(StandaloneError::Io)?;
    }
    Ok(flag)
}

pub(super) const ENROLLING_FILE: &str = "server-enrolling.json";
pub(super) const OWNER_FILE: &str = "server-owner.json";
const SERVER_MARKER_VERSION: u32 = 1;
const MAX_MARKER_BYTES: u64 = 4096;

/// Server-mode password policy: 6 Unicode characters minimum, bcrypt's
/// 72-byte ceiling, no NUL/newline, and no leading/trailing whitespace or
/// NUL that framework input normalization would silently change.
pub fn valid_password(value: &str) -> bool {
    value.chars().count() >= 6
        && value.len() <= 72
        && !value.contains(['\0', '\n', '\r'])
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\0') == value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EnrollingIntent {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnerMarker {
    pub version: u32,
    pub installation_id: String,
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

pub(super) fn enrolling_marker_present(config: &Path) -> bool {
    fs::symlink_metadata(config.join(ENROLLING_FILE)).is_ok()
}

pub(super) fn server_root_marked(config: &Path) -> bool {
    fs::symlink_metadata(config.join(OWNER_FILE)).is_ok() || enrolling_marker_present(config)
}

fn read_private_json<T: serde::de::DeserializeOwned>(config: &Path, name: &str) -> Result<Option<T>, StandaloneError> {
    let path = config.join(name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_MARKER_BYTES {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .map_err(StandaloneError::Io)?
        .take(MAX_MARKER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(StandaloneError::Io)?;
    if bytes.len() as u64 > MAX_MARKER_BYTES {
        return Err(StandaloneError::InvalidServerConfig);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| StandaloneError::InvalidServerConfig)
}

pub(super) fn read_enrolling(config: &Path) -> Result<Option<EnrollingIntent>, StandaloneError> {
    let Some(intent) = read_private_json::<EnrollingIntent>(config, ENROLLING_FILE)? else {
        return Ok(None);
    };
    if intent.version != SERVER_MARKER_VERSION
        || intent
            .installation_id
            .as_deref()
            .is_some_and(|id| !valid_identifier(id))
    {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(Some(intent))
}

pub(super) fn write_enrolling(config: &Path, installation_id: Option<&str>) -> Result<(), StandaloneError> {
    if installation_id.is_some_and(|id| !valid_identifier(id)) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let intent = EnrollingIntent {
        version: SERVER_MARKER_VERSION,
        installation_id: installation_id.map(str::to_owned),
    };
    let mut bytes = serde_json::to_vec_pretty(&intent).map_err(|_| StandaloneError::InvalidServerConfig)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&config.join(ENROLLING_FILE), &bytes).map_err(StandaloneError::Io)
}

pub(super) fn remove_enrolling(config: &Path) -> Result<(), StandaloneError> {
    match fs::remove_file(config.join(ENROLLING_FILE)) {
        Ok(()) => {
            #[cfg(unix)]
            if let Ok(dir) = fs::File::open(config) {
                let _ = dir.sync_all();
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

pub(super) fn read_owner(config: &Path) -> Result<Option<OwnerMarker>, StandaloneError> {
    let Some(marker) = read_private_json::<OwnerMarker>(config, OWNER_FILE)? else {
        return Ok(None);
    };
    if marker.version != SERVER_MARKER_VERSION || !valid_identifier(&marker.installation_id) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(Some(marker))
}

pub(super) fn write_owner(config: &Path, installation_id: &str) -> Result<(), StandaloneError> {
    if !valid_identifier(installation_id) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let marker = OwnerMarker {
        version: SERVER_MARKER_VERSION,
        installation_id: installation_id.to_owned(),
    };
    let mut bytes = serde_json::to_vec_pretty(&marker).map_err(|_| StandaloneError::InvalidServerConfig)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&config.join(OWNER_FILE), &bytes).map_err(StandaloneError::Io)
}

fn map_installation_error(error: io::Error) -> StandaloneError {
    match error.kind() {
        io::ErrorKind::NotFound => StandaloneError::MissingSecrets,
        io::ErrorKind::InvalidData => StandaloneError::InvalidSettings(Box::new(error)),
        _ => StandaloneError::Io(error),
    }
}

fn valid_stored_hash(hash: &str) -> bool {
    hash.len() == 60 && ["$2y$", "$2b$", "$2a$"].iter().any(|prefix| hash.starts_with(prefix))
}

/// Read-only serving gate: the owner marker, installation identity and
/// secrets must agree, and the database must contain exactly the
/// singleton workspace whose admin credential is enabled and usable.
/// Nothing is created, migrated or regenerated here.
pub fn require_owner(paths: &Paths, installation_id: &str) -> Result<(), StandaloneError> {
    if !valid_identifier(installation_id) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let marker = read_owner(&paths.config)?.ok_or(StandaloneError::InvalidServerConfig)?;
    if marker.installation_id != installation_id {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let state = settings::installation_state(&paths.config).map_err(map_installation_error)?;
    if state != settings::InstallationState::Ready {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let installed_id = settings::installation_id(&paths.config).map_err(map_installation_error)?;
    if installed_id != installation_id {
        return Err(StandaloneError::InvalidServerConfig);
    }
    settings::InstallationSecrets::load(&paths.config).map_err(map_installation_error)?;

    let metadata = match fs::symlink_metadata(&paths.database) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(StandaloneError::DatabaseMissing);
        }
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StandaloneError::InvalidDatabase);
    }
    let connection = rusqlite::Connection::open_with_flags(
        &paths.database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    connection
        .busy_timeout(Duration::from_millis(5000))
        .map_err(|_| StandaloneError::InvalidDatabase)?;

    let integrity: String = connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    if integrity != "ok" {
        return Err(StandaloneError::InvalidDatabase);
    }
    {
        let mut statement = connection
            .prepare("PRAGMA foreign_key_check")
            .map_err(|_| StandaloneError::InvalidDatabase)?;
        let mut rows = statement.query([]).map_err(|_| StandaloneError::InvalidDatabase)?;
        if rows.next().map_err(|_| StandaloneError::InvalidDatabase)?.is_some() {
            return Err(StandaloneError::InvalidDatabase);
        }
    }

    let workspaces: i64 = connection
        .query_row("SELECT COUNT(*) FROM local_workspaces", [], |row| row.get(0))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    if workspaces != 1 {
        return Err(StandaloneError::InvalidDatabase);
    }
    let (user_id, password_enabled): (i64, i64) = connection
        .query_row(
            "SELECT user_id, password_enabled FROM local_workspaces WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    if password_enabled != 1 || user_id <= 0 {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let owner: Option<(String, String)> = {
        use rusqlite::OptionalExtension as _;
        connection
            .query_row("SELECT role, password FROM users WHERE id = ?1", [user_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()
            .map_err(|_| StandaloneError::InvalidDatabase)?
    };
    let Some((role, hash)) = owner else {
        return Err(StandaloneError::InvalidServerConfig);
    };
    if role != "admin" || !valid_stored_hash(&hash) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(())
}

/// Validated external launcher invocation. Marked child and updater
/// entry points are dispatched before this parser ever runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    Desktop { login_startup: bool },
    Server,
    SetPassword,
    RecoverServerUpdate { restore_data: bool },
}

/// CLI grammar for the unmarked standalone binary. Server invocations
/// are Linux-only; every other exact argument list is desktop or invalid.
pub fn parse(args: &[OsString]) -> Result<Launch, StandaloneError> {
    parse_on(args, cfg!(target_os = "linux"))
}

fn parse_on(args: &[OsString], server_supported: bool) -> Result<Launch, StandaloneError> {
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        values.push(arg.to_str().ok_or(StandaloneError::InvalidLaunch)?);
    }
    match values.as_slice() {
        [] => Ok(Launch::Desktop { login_startup: false }),
        ["--login-startup"] => Ok(Launch::Desktop { login_startup: true }),
        ["--server"] if server_supported => Ok(Launch::Server),
        ["--server", "--set-password"] if server_supported => Ok(Launch::SetPassword),
        ["--server", "--recover-update"] if server_supported => Ok(Launch::RecoverServerUpdate { restore_data: false }),
        ["--server", "--recover-update", "--restore-data"] if server_supported => {
            Ok(Launch::RecoverServerUpdate { restore_data: true })
        }
        _ => Err(StandaloneError::InvalidLaunch),
    }
}

pub fn usage() -> &'static str {
    USAGE
}

/// Where server-mode AI provider credentials come from. The choice is
/// explicit at startup; there is no silent fallback between backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Os,
    File,
}

/// Validated server launch configuration. Origins are canonical HTTPS
/// DNS origins on default port 443 with no path, query, fragment or
/// userinfo; the canonical string comes from `origin().ascii_serialization()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    pub origin: Url,
    pub remote_browser: Option<Url>,
    pub credentials: Backend,
    pub session_lifetime_minutes: u64,
}

impl ServerConfig {
    pub fn parse(public: &str, browser: Option<&str>, credentials: Option<&str>) -> Result<Self, StandaloneError> {
        let origin = parse_origin(public)?;
        let remote_browser = match browser {
            Some(raw) => {
                let url = parse_origin(raw)?;
                if url.host_str() == origin.host_str() {
                    return Err(StandaloneError::InvalidServerConfig);
                }
                Some(url)
            }
            None => None,
        };
        let credentials = match credentials {
            None | Some("os") => Backend::Os,
            Some("file") => Backend::File,
            Some(_) => return Err(StandaloneError::InvalidServerConfig),
        };
        Ok(Self {
            origin,
            remote_browser,
            credentials,
            session_lifetime_minutes: crate::config::session::DEFAULT_SESSION_LIFETIME_MINUTES,
        })
    }

    pub fn with_session_lifetime(mut self, minutes: u64) -> Self {
        self.session_lifetime_minutes = minutes;
        self
    }

    pub(crate) fn session_lifetime_secs(&self) -> i64 {
        i64::try_from(self.session_lifetime_minutes.saturating_mul(60)).unwrap_or(i64::MAX)
    }
}

fn parse_origin(raw: &str) -> Result<Url, StandaloneError> {
    let host = validate_origin_raw(raw)?;
    let url = Url::parse(raw).map_err(|_| StandaloneError::InvalidServerConfig)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let Some(Host::Domain(domain)) = url.host() else {
        return Err(StandaloneError::InvalidServerConfig);
    };
    if domain != host {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let canonical = url.origin().ascii_serialization();
    if canonical != format!("https://{host}") {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Url::parse(&canonical).map_err(|_| StandaloneError::InvalidServerConfig)
}

/// Reject raw authority/path delimiters before URL normalization can
/// erase them (e.g. `/a/..`, backslash paths, percent-escaped hosts).
fn validate_origin_raw(raw: &str) -> Result<String, StandaloneError> {
    if raw.is_empty() || !raw.is_ascii() {
        return Err(StandaloneError::InvalidServerConfig);
    }
    if raw.bytes().any(|byte| !(0x21..=0x7e).contains(&byte)) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    if raw.bytes().any(|byte| b"?#@\\%[]".contains(&byte)) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(StandaloneError::InvalidServerConfig);
    };
    if !scheme.eq_ignore_ascii_case("https") || rest.is_empty() {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains('/') {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let host = match authority.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err(StandaloneError::InvalidServerConfig),
        None => authority,
    };
    if host.is_empty() || host.contains(':') {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let host = host.to_ascii_lowercase();
    if host.len() > 253 || !valid_dns_host(&host) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(host)
}

fn valid_dns_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return false;
        }
    }
    labels
        .last()
        .is_some_and(|tld| !tld.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn os_args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[cfg(any(unix, windows))]
    fn non_utf8_arg() -> OsString {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            OsString::from_vec(vec![0xff])
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt as _;
            OsString::from_wide(&[0xd800])
        }
    }

    #[test]
    fn server_password_boundaries() {
        assert!(!valid_password(&"x".repeat(5)));
        assert!(valid_password(&"x".repeat(6)));
        assert!(!valid_password(&"é".repeat(5)));
        assert!(valid_password(&"é".repeat(6)));
        assert!(valid_password(&"é".repeat(36)));
        assert!(!valid_password(&"é".repeat(37)));
        assert!(!valid_password(" trailing space "));
        assert!(!valid_password(" leading-whitespace-password"));
        assert!(!valid_password("trailing-whitespace-password "));
        assert!(!valid_password("six-six\0but-nul"));
        assert!(!valid_password("six-six\nbut-newline"));
        assert!(!valid_password("six-six\rbut-cr"));
        assert!(valid_password("six-six"));
        assert!(!valid_password(""));
        assert!(!valid_password(&"x".repeat(73)));
    }

    #[test]
    fn server_launch_matrix() {
        assert_eq!(parse(&[]).unwrap(), Launch::Desktop { login_startup: false });
        assert_eq!(
            parse(&["--login-startup".into()]).unwrap(),
            Launch::Desktop { login_startup: true }
        );
        assert_eq!(parse(&os_args(&["--server"])).is_ok(), cfg!(target_os = "linux"));
        assert_eq!(
            parse(&os_args(&["--server", "--set-password"])).is_ok(),
            cfg!(target_os = "linux")
        );

        // The Linux-only grammar exercised independently of the host OS.
        assert_eq!(parse_on(&os_args(&["--server"]), true).unwrap(), Launch::Server);
        assert_eq!(
            parse_on(&os_args(&["--server", "--set-password"]), true).unwrap(),
            Launch::SetPassword
        );
        assert_eq!(
            parse_on(&os_args(&["--server", "--recover-update"]), true).unwrap(),
            Launch::RecoverServerUpdate { restore_data: false }
        );
        assert_eq!(
            parse_on(&os_args(&["--server", "--recover-update", "--restore-data"]), true).unwrap(),
            Launch::RecoverServerUpdate { restore_data: true }
        );
        assert!(parse_on(&os_args(&["--server"]), false).is_err());
        assert!(parse_on(&os_args(&["--server", "--set-password"]), false).is_err());
        assert!(parse_on(&os_args(&["--server", "--recover-update"]), false).is_err());
        assert!(parse_on(&os_args(&["--server", "--recover-update", "--restore-data"]), false).is_err());

        #[cfg(target_os = "linux")]
        {
            assert_eq!(parse(&["--server".into()]).unwrap(), Launch::Server);
            assert_eq!(
                parse(&["--server".into(), "--set-password".into()]).unwrap(),
                Launch::SetPassword
            );
            assert_eq!(
                parse(&["--server".into(), "--recover-update".into()]).unwrap(),
                Launch::RecoverServerUpdate { restore_data: false }
            );
            assert_eq!(
                parse(&["--server".into(), "--recover-update".into(), "--restore-data".into()]).unwrap(),
                Launch::RecoverServerUpdate { restore_data: true }
            );
            assert!(parse(&["--server".into(), "--login-startup".into()]).is_err());
        }

        for bad in [
            &["--set-password"][..],
            &["--set-password", "--server"][..],
            &["--server", "--server"][..],
            &["--server", "--set-password", "--set-password"][..],
            &["--server", "--set-password", "--server"][..],
            &["--server", "--server", "--set-password"][..],
            &["--login-startup", "--login-startup"][..],
            &["--set-password", "--set-password"][..],
            &["--server", "--login-startup"][..],
            &["--login-startup", "--server"][..],
            &["--login-startup", "--server", "--set-password"][..],
            &["serve"][..],
            &["migrate"][..],
            &["--login-startup", "serve"][..],
            &["--server", "serve"][..],
            &["--server", "--set-password", "serve"][..],
            &["--server", "--recover-update", "--restore-data", "--restore-data"][..],
            &["--server", "--recover-update", "--set-password"][..],
            &["--server", "--restore-data"][..],
            &["--recover-update"][..],
            &["--server", "--recover-update", "serve"][..],
            &["--server=1"][..],
            &["--login-startup=true"][..],
            &[""][..],
        ] {
            let args = os_args(bad);
            assert!(parse_on(&args, true).is_err(), "Linux rejects {bad:?}");
            assert!(parse_on(&args, false).is_err(), "unsupported OS rejects {bad:?}");
            assert!(parse(&args).is_err(), "host rejects {bad:?}");
        }

        #[cfg(any(unix, windows))]
        {
            let bad = non_utf8_arg();
            assert!(parse(std::slice::from_ref(&bad)).is_err());
            assert!(parse(&[OsString::from("--server"), bad.clone()]).is_err());
            assert!(parse(&[OsString::from("--login-startup"), bad]).is_err());
        }
    }

    #[test]
    fn server_origin_is_exact() {
        let cfg = ServerConfig::parse("https://CV.example.com:443/", None, None).unwrap();
        assert_eq!(cfg.origin.origin().ascii_serialization(), "https://cv.example.com");
        assert_eq!(cfg.credentials, Backend::Os);
        assert_eq!(cfg.origin.as_str(), "https://cv.example.com/");
        assert!(cfg.remote_browser.is_none());

        for good in [
            "https://cv.example.com",
            "https://cv.example.com/",
            "https://cv.example.com:443",
        ] {
            let cfg = ServerConfig::parse(good, None, None).unwrap();
            assert_eq!(cfg.origin.origin().ascii_serialization(), "https://cv.example.com");
            assert_eq!(cfg.origin.as_str(), "https://cv.example.com/");
        }

        for bad in [
            "http://cv.example.com",
            "https://cv.example.com/a/..",
            "https://a@b.example",
            "https://cv.example.com:8443",
            "https://*.example.com",
            "https://127.0.0.1",
            "https://cv.example.com?x",
            "https://cv.example.com#x",
            "https://cv.example.com\\x",
            "",
            "cv.example.com",
            "ftp://cv.example.com",
            "//cv.example.com",
            "https://",
            "https:///cv.example.com",
            "https://cv.example.com//",
            "https://cv.example.com/.",
            "https://cv.example.com:443/a",
            "https://cv.example.com:443//",
            "https://cv.example.com:443?",
            "https://cv.example.com:443#",
            "https://cv.example.com:0443",
            "https://cv.example.com:",
            "https://cv.example.com:0",
            "https://user:pass@cv.example.com",
            "https://cv.example.com/%2e",
            "https://cv.example.com%2e",
            "https://cv.example.com\n",
            "https://cv.example.com ",
            " https://cv.example.com",
            "https://cv..example.com",
            "https://.cv.example.com",
            "https://cv.example.com.",
            "https://-cv.example.com",
            "https://cv-.example.com",
            "https://cv_example.com",
            "https://localhost",
            "https://0.0.0.0",
            "https://[::1]",
            "https://éxample.com",
        ] {
            assert!(
                ServerConfig::parse(bad, None, None).is_err(),
                "origin must be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn server_config_defaults_session_lifetime_and_accepts_override() {
        let cfg = ServerConfig::parse("https://cv.example.com", None, None).unwrap();
        assert_eq!(cfg.session_lifetime_minutes, 1440);
        assert_eq!(cfg.session_lifetime_secs(), 1440 * 60);
        assert_eq!(cfg.with_session_lifetime(45).session_lifetime_secs(), 45 * 60);
    }

    #[test]
    fn server_remote_browser_and_credentials() {
        let cfg = ServerConfig::parse(
            "https://cv.example.com",
            Some("https://Browser.Example.com:443/"),
            Some("file"),
        )
        .unwrap();
        assert_eq!(cfg.origin.origin().ascii_serialization(), "https://cv.example.com");
        assert_eq!(
            cfg.remote_browser.as_ref().unwrap().origin().ascii_serialization(),
            "https://browser.example.com"
        );
        assert_eq!(cfg.credentials, Backend::File);

        assert_eq!(
            ServerConfig::parse("https://cv.example.com", None, Some("os"))
                .unwrap()
                .credentials,
            Backend::Os
        );
        assert_eq!(
            ServerConfig::parse("https://cv.example.com", None, Some("file"))
                .unwrap()
                .credentials,
            Backend::File
        );
        for bad in ["", "OS", "File", "session", " keyring", "os "] {
            assert!(
                ServerConfig::parse("https://cv.example.com", None, Some(bad)).is_err(),
                "credentials value must be rejected: {bad:?}"
            );
        }

        for same in [
            "https://cv.example.com",
            "https://CV.EXAMPLE.COM/",
            "https://cv.example.com:443/",
        ] {
            assert!(
                ServerConfig::parse("https://cv.example.com", Some(same), None).is_err(),
                "remote browser must be a distinct DNS origin: {same}"
            );
        }
        for bad_browser in [
            "http://browser.example.com",
            "https://browser.example.com/path",
            "https://127.0.0.1",
            "https://*.example.com",
            "https://browser.example.com:8443",
        ] {
            assert!(
                ServerConfig::parse("https://cv.example.com", Some(bad_browser), None).is_err(),
                "remote browser origin must be rejected: {bad_browser}"
            );
        }
        let sub = ServerConfig::parse("https://cv.example.com", Some("https://browser.cv.example.com"), None).unwrap();
        assert_eq!(
            sub.remote_browser.unwrap().origin().ascii_serialization(),
            "https://browser.cv.example.com"
        );
    }

    #[test]
    #[ignore = "helper process for stale_lock_after_process_kill_follows_journal_not_lock_presence_alone"]
    fn maintenance_lock_child_process_helper() {
        let Ok(config) = std::env::var("CV_TEST_MAINTENANCE_LOCK_CONFIG") else {
            return;
        };
        let ready = std::env::var("CV_TEST_MAINTENANCE_LOCK_READY").expect("ready file env");
        let guard = MaintenanceLock::try_begin_operation(Path::new(&config), MaintenanceOperation::Restore)
            .expect("child lock");
        fs::write(&ready, b"ready").expect("ready marker");
        loop {
            std::hint::black_box(&guard);
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    #[test]
    fn stale_lock_after_process_kill_follows_journal_not_lock_presence_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        fs::create_dir_all(&config).expect("config dir");
        let ready = dir.path().join("child-ready");
        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--ignored",
                "--exact",
                "standalone::server::tests::maintenance_lock_child_process_helper",
            ])
            .env("CV_TEST_MAINTENANCE_LOCK_CONFIG", &config)
            .env("CV_TEST_MAINTENANCE_LOCK_READY", &ready)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn lock holder");
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "lock holder became ready");
            assert!(
                child.try_wait().expect("child status").is_none(),
                "lock holder exited before signaling"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            MaintenanceLock::try_acquire(&config),
            Err(MaintenanceError::Busy)
        ));
        child.kill().expect("kill lock holder");
        child.wait().expect("reap lock holder");
        assert!(config.join(MAINTENANCE_LOCK_FILE).exists(), "stale lock file remains");
        assert_eq!(
            read_operation_marker(&config).expect("marker readable"),
            Some(MaintenanceOperation::Restore)
        );
        assert!(
            matches!(MaintenanceLock::try_acquire(&config), Err(MaintenanceError::Busy)),
            "persisted marker blocks after OS lock release"
        );
        MaintenanceLock::clear_marker_if(&config, MaintenanceOperation::Restore);
        assert!(
            MaintenanceLock::try_acquire(&config).is_ok(),
            "a stale lock file alone does not block traffic"
        );
        let journal = config.join(super::super::restore::JOURNAL_FILE);
        fs::write(&journal, b"{}").expect("journal fixture");
        assert!(
            matches!(MaintenanceLock::try_acquire(&config), Err(MaintenanceError::Busy)),
            "persisted journal blocks after process death"
        );
        fs::remove_file(&journal).expect("remove journal");
        let guard = MaintenanceLock::try_acquire(&config).expect("resolved journal clears gate");
        drop(guard);
    }
}
