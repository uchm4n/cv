use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ConnectOptions, GenericFilePath, ListenerNonblockingMode, ListenerOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::config::services::{
    AiProvider, DEFAULT_EVALUATION_TIMEOUT_SECONDS, MAX_EVALUATION_TIMEOUT_SECONDS, MIN_EVALUATION_TIMEOUT_SECONDS,
    RuntimePaths, validate_standalone_endpoint,
};

use super::server::Backend;
use super::settings::{AiPreferences, Settings};
use super::supervisor::Role;

const SERVICE: &str = "cv-rust-standalone-ai";
const IPC_VERSION: u32 = 1;
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_SECRET_BYTES: usize = 16 * 1024;
const MAX_MARKER_BYTES: usize = 4096;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const SERVER_CREDENTIALS_FILE: &str = "server-credentials.json";
const RECOVERY_MISMATCH: &str = "Credential storage is unavailable because the selected backend differs from the saved backend. Restore the original backend selection, remove the old credential, and only then select the other backend.";
const RECOVERY_MARKER: &str = "Credential storage is unavailable because the saved backend marker cannot be read. Restore the original backend selection, remove the old credential, and only then select the other backend.";
const RECOVERY_FILE_ROOT: &str = "Credential storage is unavailable because the server credential directory is not private or cannot be used. Restore owner-only directory permissions or remove the invalid entry, then retry.";

/// Where a stored AI key actually lives. Serializes as `os`, `session`,
/// `file` or `none` — the only storage facts the UI ever sees, never the key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyStorage {
    Os,
    Session,
    File,
    #[default]
    None,
}

/// Safe credential status for the settings UI: presence and storage
/// kind only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialState {
    pub has_key: bool,
    pub storage: KeyStorage,
    /// The store could not be read (locked/unavailable): presence is
    /// unknown, so the UI must show a retryable state, never "no key".
    #[serde(default)]
    pub unavailable: bool,
    /// Owner-facing recovery instruction for a mismatched or unreadable
    /// server backend marker; never contains a path or secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
}

impl CredentialState {
    pub const EMPTY: Self = Self {
        has_key: false,
        storage: KeyStorage::None,
        unavailable: false,
        recovery: None,
    };

    pub const UNAVAILABLE: Self = Self {
        has_key: false,
        storage: KeyStorage::None,
        unavailable: true,
        recovery: None,
    };
}

/// Credential failures. Messages are static: they never contain the
/// submitted endpoint (which may carry userinfo), account strings or
/// any key material.
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("invalid AI endpoint: {0}")]
    Endpoint(String),
    #[error("invalid AI credential")]
    InvalidKey,
    #[error("invalid AI preferences: {0}")]
    Validation(String),
    #[error("settings revision conflict")]
    RevisionConflict,
    #[error("credential store is unavailable")]
    Unavailable,
    #[error("session credential storage is not available in server mode")]
    SessionForbidden,
    #[error("credential store operation failed")]
    Store,
    #[error("standalone settings operation failed")]
    Io(#[from] io::Error),
}

/// A secure-storage backend. Production uses [`OsBackend`] and
/// [`FileBackend`]; tests use [`FakeBackend`] only.
pub trait CredentialBackend: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError>;
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError>;
    fn delete(&self, account: &str) -> Result<(), CredentialError>;
    fn available(&self) -> bool {
        true
    }
    /// Validated storage kind reported to the UI when this backend
    /// holds the credential.
    fn storage(&self) -> KeyStorage {
        KeyStorage::Os
    }
    /// Whether the backend provably contains no stored credentials.
    /// `None` means the backend cannot be enumerated safely.
    fn is_empty(&self) -> Option<bool> {
        None
    }
}

/// In-memory fake credential backend for tests only. Never constructed
/// by production paths: [`CredentialStore::new_os`] is the only store
/// the supervisor builds.
pub struct FakeBackend {
    map: Mutex<HashMap<String, String>>,
    available: AtomicBool,
    gets: AtomicUsize,
}

impl FakeBackend {
    pub fn new() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
            available: AtomicBool::new(true),
            gets: AtomicUsize::new(0),
        }
    }

    pub fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::SeqCst);
    }

    pub fn len(&self) -> usize {
        self.map.lock().expect("fake backend lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get_calls(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
    }
}

impl Default for FakeBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialBackend for FakeBackend {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        if !self.available() {
            return Err(CredentialError::Unavailable);
        }
        Ok(self.map.lock().expect("fake backend lock").get(account).cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        if !self.available() {
            return Err(CredentialError::Unavailable);
        }
        self.map
            .lock()
            .expect("fake backend lock")
            .insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        if !self.available() {
            return Err(CredentialError::Unavailable);
        }
        self.map.lock().expect("fake backend lock").remove(account);
        Ok(())
    }

    fn available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }

    fn is_empty(&self) -> Option<bool> {
        Some(self.map.lock().expect("fake backend lock").is_empty())
    }
}

/// The OS credential store via the `keyring` crate with platform
/// backends enabled in Cargo.toml: macOS Keychain (`apple-native`),
/// Windows Credential Manager (`windows-native`), Linux Secret Service
/// (`linux-native-sync-persistent`, keyutils + sync-secret-service with
/// the pure-Rust crypto backend). On any other target no real backend
/// is compiled in and construction fails closed to session storage —
/// the crate's mock store is never silently used as a real store.
pub struct OsBackend {
    available: bool,
}

impl OsBackend {
    pub fn connect() -> Option<Arc<dyn CredentialBackend>> {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios"))]
        {
            let available = Self::probe();
            available.then_some(Arc::new(Self { available }) as Arc<dyn CredentialBackend>)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios")))]
        {
            None
        }
    }

    fn entry(account: &str) -> Result<keyring::Entry, CredentialError> {
        keyring::Entry::new(SERVICE, account).map_err(|_| CredentialError::Store)
    }

    fn probe() -> bool {
        // A missing entry proves the store answered; any other error
        // (locked, no Secret Service) fails closed.
        let Ok(entry) = Self::entry("cv-rust-availability-probe") else {
            return false;
        };
        matches!(entry.get_password(), Ok(_) | Err(keyring::Error::NoEntry))
    }
}

impl CredentialBackend for OsBackend {
    fn available(&self) -> bool {
        self.available
    }

    fn get(&self, account: &str) -> Result<Option<String>, CredentialError> {
        match Self::entry(account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(CredentialError::Unavailable),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        Self::entry(account)?
            .set_password(secret)
            .map_err(|_| CredentialError::Unavailable)
    }

    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(CredentialError::Store),
        }
    }
}

fn validated_dir_metadata(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o777 == 0o700
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn validated_file_metadata(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o777 == 0o600 && metadata.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn ensure_private_root(root: &Path) -> Result<(), CredentialError> {
    if let Some(parent) = root.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        match fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(CredentialError::Store);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(CredentialError::Store),
        }
    }
    match fs::symlink_metadata(root) {
        Ok(metadata) => {
            if validated_dir_metadata(&metadata) {
                Ok(())
            } else {
                Err(CredentialError::Store)
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(root).map_err(|_| CredentialError::Store)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(root, fs::Permissions::from_mode(0o700)).map_err(|_| CredentialError::Store)?;
            }
            let metadata = fs::symlink_metadata(root).map_err(|_| CredentialError::Store)?;
            if validated_dir_metadata(&metadata) {
                Ok(())
            } else {
                Err(CredentialError::Store)
            }
        }
        Err(_) => Err(CredentialError::Store),
    }
}

fn validate_private_root(root: &Path) -> Result<(), CredentialError> {
    let metadata = fs::symlink_metadata(root).map_err(|_| CredentialError::Unavailable)?;
    if validated_dir_metadata(&metadata) {
        Ok(())
    } else {
        Err(CredentialError::Store)
    }
}

fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = fs::File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn account_filename(account: &str) -> String {
    Sha256::digest(account.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn write_secret_atomic(
    root: &Path,
    target: &Path,
    secret: &str,
    before_rename: impl FnOnce() -> Result<(), CredentialError>,
) -> Result<(), CredentialError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = root.join(format!(
        ".credentials-tmp-{}-{nanos}-{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let result = (|| -> Result<(), CredentialError> {
        let mut file = options.open(&temp).map_err(|_| CredentialError::Store)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| CredentialError::Store)?;
        }
        file.write_all(secret.as_bytes()).map_err(|_| CredentialError::Store)?;
        file.sync_all().map_err(|_| CredentialError::Store)?;
        drop(file);
        before_rename()?;
        fs::rename(&temp, target).map_err(|_| CredentialError::Store)?;
        sync_directory(root);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Owner-only plaintext file backend for explicit server mode. The root
/// and every credential file are private, symlinks are never followed,
/// account strings never appear in file names, and writes replace the
/// target atomically from a synchronized same-directory temporary file.
pub struct FileBackend {
    root: PathBuf,
    lock: Mutex<()>,
}

impl FileBackend {
    pub fn new(root: PathBuf) -> Result<Self, CredentialError> {
        ensure_private_root(&root)?;
        Ok(Self {
            root,
            lock: Mutex::new(()),
        })
    }

    fn path_for(&self, account: &str) -> PathBuf {
        self.root.join(account_filename(account))
    }

    fn validate_existing_target(&self, path: &Path) -> Result<(), CredentialError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if validated_file_metadata(&metadata) => Ok(()),
            Ok(_) => Err(CredentialError::Store),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(CredentialError::Unavailable),
        }
    }
}

impl CredentialBackend for FileBackend {
    fn storage(&self) -> KeyStorage {
        KeyStorage::File
    }

    fn available(&self) -> bool {
        validate_private_root(&self.root).is_ok()
    }

    fn get(&self, account: &str) -> Result<Option<String>, CredentialError> {
        let _guard = self.lock.lock().map_err(|_| CredentialError::Store)?;
        validate_private_root(&self.root)?;
        let path = self.path_for(account);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(CredentialError::Unavailable),
        };
        if !validated_file_metadata(&metadata) {
            return Err(CredentialError::Store);
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(CredentialError::Unavailable),
        };
        let opened = file.metadata().map_err(|_| CredentialError::Unavailable)?;
        if !validated_file_metadata(&opened) {
            return Err(CredentialError::Store);
        }
        let mut bytes = Vec::new();
        file.take((MAX_SECRET_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| CredentialError::Unavailable)?;
        if bytes.len() > MAX_SECRET_BYTES {
            return Err(CredentialError::Store);
        }
        String::from_utf8(bytes).map(Some).map_err(|_| CredentialError::Store)
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        if secret.len() > MAX_SECRET_BYTES {
            return Err(CredentialError::InvalidKey);
        }
        let _guard = self.lock.lock().map_err(|_| CredentialError::Store)?;
        validate_private_root(&self.root)?;
        let target = self.path_for(account);
        self.validate_existing_target(&target)?;
        write_secret_atomic(&self.root, &target, secret, || Ok(()))
    }

    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        let _guard = self.lock.lock().map_err(|_| CredentialError::Store)?;
        validate_private_root(&self.root)?;
        let path = self.path_for(account);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(CredentialError::Unavailable),
        };
        if !validated_file_metadata(&metadata) {
            return Err(CredentialError::Store);
        }
        fs::remove_file(&path).map_err(|_| CredentialError::Unavailable)?;
        sync_directory(&self.root);
        Ok(())
    }

    fn is_empty(&self) -> Option<bool> {
        let _guard = self.lock.lock().ok()?;
        validate_private_root(&self.root).ok()?;
        let entries = fs::read_dir(&self.root).ok()?;
        Some(entries.filter_map(Result::ok).next().is_none())
    }
}

/// Credential operations, implemented by the supervisor-owned
/// [`CredentialStore`] and by [`IpcClient`] (which forwards to the
/// supervisor over the private local socket). Settings handlers only
/// ever see this trait — OS storage operations stay in the supervisor.
pub trait CredentialOps: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError>;
    fn set(&self, account: &str, secret: &str, allow_session: bool) -> Result<KeyStorage, CredentialError>;
    fn delete(&self, account: &str) -> Result<(), CredentialError>;
    fn state(&self, account: &str) -> Result<CredentialState, CredentialError>;
    /// Whether the legacy session-only fallback may be accepted.
    fn session_fallback_allowed(&self) -> bool {
        true
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerMarker {
    version: u32,
    backend: Backend,
}

fn read_server_marker(config: &Path) -> Result<Option<ServerMarker>, CredentialError> {
    let path = config.join(SERVER_CREDENTIALS_FILE);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(CredentialError::Store),
    };
    if metadata.len() > MAX_MARKER_BYTES as u64 || !validated_file_metadata(&metadata) {
        return Err(CredentialError::Store);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path).map_err(|_| CredentialError::Store)?;
    let opened = file.metadata().map_err(|_| CredentialError::Store)?;
    if !validated_file_metadata(&opened) {
        return Err(CredentialError::Store);
    }
    let mut bytes = Vec::new();
    file.take((MAX_MARKER_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| CredentialError::Store)?;
    if bytes.len() > MAX_MARKER_BYTES {
        return Err(CredentialError::Store);
    }
    let marker: ServerMarker = serde_json::from_slice(&bytes).map_err(|_| CredentialError::Store)?;
    if marker.version != 1 {
        return Err(CredentialError::Store);
    }
    Ok(Some(marker))
}

fn write_server_marker(config: &Path, selected: Backend) -> Result<(), CredentialError> {
    let marker = ServerMarker {
        version: 1,
        backend: selected,
    };
    let mut bytes = serde_json::to_vec_pretty(&marker).map_err(|_| CredentialError::Store)?;
    bytes.push(b'\n');
    super::settings::write_private_atomic(&config.join(SERVER_CREDENTIALS_FILE), &bytes)
        .map_err(|_| CredentialError::Store)
}

fn remove_server_marker(config: &Path) -> Result<(), CredentialError> {
    match fs::remove_file(config.join(SERVER_CREDENTIALS_FILE)) {
        Ok(()) => {
            sync_directory(config);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(CredentialError::Store),
    }
}

struct ServerUnavailable {
    mismatch: bool,
    recovery: Option<&'static str>,
}

struct ServerStore {
    config: PathBuf,
    selected: Backend,
    unavailable: Option<ServerUnavailable>,
    marker_present: Mutex<bool>,
}

/// Supervisor-owned credential store: the OS backend when available,
/// plus session-only material kept in supervisor memory until quit.
/// Session storage is used only on desktop when the caller explicitly
/// allows it. Server mode uses one explicitly selected persistent
/// backend and never accepts session fallback.
pub struct CredentialStore {
    backend: Option<Arc<dyn CredentialBackend>>,
    session: Mutex<HashMap<String, String>>,
    server: Option<ServerStore>,
}

fn build_server_backend(config: &Path, selected: Backend) -> Result<Arc<dyn CredentialBackend>, CredentialError> {
    match selected {
        Backend::Os => OsBackend::connect().ok_or(CredentialError::Unavailable),
        Backend::File => {
            FileBackend::new(config.join("credentials")).map(|backend| Arc::new(backend) as Arc<dyn CredentialBackend>)
        }
    }
}

impl CredentialStore {
    pub fn new_os() -> Self {
        match OsBackend::connect() {
            Some(backend) => Self::with_backend(backend),
            None => Self::session_only(),
        }
    }

    pub fn with_backend(backend: Arc<dyn CredentialBackend>) -> Self {
        Self {
            backend: Some(backend),
            session: Mutex::new(HashMap::new()),
            server: None,
        }
    }

    pub fn session_only() -> Self {
        Self {
            backend: None,
            session: Mutex::new(HashMap::new()),
            server: None,
        }
    }

    fn server_ready_store(
        config: &Path,
        selected: Backend,
        backend: Arc<dyn CredentialBackend>,
        marker_present: bool,
    ) -> Self {
        Self {
            backend: Some(backend),
            session: Mutex::new(HashMap::new()),
            server: Some(ServerStore {
                config: config.to_path_buf(),
                selected,
                unavailable: None,
                marker_present: Mutex::new(marker_present),
            }),
        }
    }

    fn server_unavailable_store(
        config: &Path,
        selected: Backend,
        mismatch: bool,
        recovery: Option<&'static str>,
    ) -> Self {
        Self {
            backend: None,
            session: Mutex::new(HashMap::new()),
            server: Some(ServerStore {
                config: config.to_path_buf(),
                selected,
                unavailable: Some(ServerUnavailable { mismatch, recovery }),
                marker_present: Mutex::new(false),
            }),
        }
    }

    /// Open the explicit server credential store. A persisted marker is
    /// checked before either backend is constructed: a different
    /// selection yields an unavailable store with recovery guidance and
    /// never reads or writes the unselected backend.
    pub fn open_server(config: &Path, selected: Backend) -> Self {
        match read_server_marker(config) {
            Err(_) => Self::server_unavailable_store(config, selected, true, Some(RECOVERY_MARKER)),
            Ok(Some(marker)) if marker.backend != selected => {
                Self::server_unavailable_store(config, selected, true, Some(RECOVERY_MISMATCH))
            }
            Ok(marker) => {
                let marker_present = marker.is_some();
                match build_server_backend(config, selected) {
                    Ok(backend) => Self::server_ready_store(config, selected, backend, marker_present),
                    Err(_) if selected == Backend::File => {
                        // A private-root validation/create failure is serving-unavailable:
                        // keep the CV online and the stored reference intact.
                        Self::server_unavailable_store(config, selected, false, Some(RECOVERY_FILE_ROOT))
                    }
                    Err(_) => Self::server_unavailable_store(config, selected, false, None),
                }
            }
        }
    }

    /// Test-only construction seam for synthesizing failing or
    /// unavailable server backends without touching production stores.
    pub fn with_server_backend(config: &Path, selected: Backend, backend: Arc<dyn CredentialBackend>) -> Self {
        match read_server_marker(config) {
            Err(_) => Self::server_unavailable_store(config, selected, true, Some(RECOVERY_MARKER)),
            Ok(Some(marker)) if marker.backend != selected => {
                Self::server_unavailable_store(config, selected, true, Some(RECOVERY_MISMATCH))
            }
            Ok(marker) => Self::server_ready_store(config, selected, backend, marker.is_some()),
        }
    }

    pub fn is_server_ready(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(|server| server.unavailable.is_none() && self.backend.is_some())
    }

    pub fn is_server_mismatch(&self) -> bool {
        self.server.as_ref().is_some_and(|server| {
            server
                .unavailable
                .as_ref()
                .is_some_and(|unavailable| unavailable.mismatch)
        })
    }

    /// Whether server boot must abort because the explicitly selected OS
    /// backend is unavailable. Marker mismatches and selected file-backend
    /// root failures stay serving with credentials unavailable instead.
    pub fn server_startup_fatal(&self) -> bool {
        self.server.as_ref().is_some_and(|server| {
            server.selected == Backend::Os
                && server
                    .unavailable
                    .as_ref()
                    .is_some_and(|unavailable| !unavailable.mismatch)
        })
    }

    /// Remove a marker left behind without a retired credential reference
    /// (for example a crash between marker write and secret write). Only a
    /// ready selected backend that proves itself empty and settings with no
    /// credential reference qualify; errors stay retryable and carry no path.
    pub fn cleanup_orphan_marker(&self) -> Result<(), CredentialError> {
        let Some(server) = &self.server else {
            return Ok(());
        };
        if server.unavailable.is_some() {
            return Ok(());
        }
        let Some(backend) = self.backend.as_ref() else {
            return Ok(());
        };
        if !backend.available() {
            return Ok(());
        }
        let mut marker_present = server.marker_present.lock().map_err(|_| CredentialError::Store)?;
        if !*marker_present || backend.is_empty() != Some(true) {
            return Ok(());
        }
        if settings_references_credential(&server.config) {
            return Ok(());
        }
        remove_server_marker(&server.config)?;
        *marker_present = false;
        Ok(())
    }

    fn os_available(&self) -> bool {
        self.backend.as_ref().is_some_and(|backend| backend.available())
    }
}

fn settings_references_credential(config: &Path) -> bool {
    match Settings::load(config) {
        Ok(settings) => settings
            .ai
            .and_then(|ai| ai.credential_ref)
            .is_some_and(|reference| !reference.is_empty()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        // Unreadable settings must never drop a possibly referenced marker.
        Err(_) => true,
    }
}

impl CredentialOps for CredentialStore {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError> {
        if let Some(server) = &self.server {
            if server.unavailable.is_some() {
                return Err(CredentialError::Unavailable);
            }
            let backend = self.backend.as_ref().ok_or(CredentialError::Unavailable)?;
            if !backend.available() {
                return Err(CredentialError::Unavailable);
            }
            // Any retrieval failure is unavailable, never a confirmed absence.
            return backend.get(account).map_err(|_| CredentialError::Unavailable);
        }
        if let Some(secret) = self.session.lock().expect("session store lock").get(account) {
            return Ok(Some(secret.clone()));
        }
        match &self.backend {
            Some(backend) if backend.available() => backend.get(account),
            // A present-but-unavailable OS store (locked, no Secret
            // Service) is an error, not a confirmed absence: callers
            // must never mistake "unreadable" for "no such credential".
            Some(_) => Err(CredentialError::Unavailable),
            None => Ok(None),
        }
    }

    fn set(&self, account: &str, secret: &str, allow_session: bool) -> Result<KeyStorage, CredentialError> {
        if secret.len() > MAX_SECRET_BYTES {
            return Err(CredentialError::InvalidKey);
        }
        if let Some(server) = &self.server {
            if allow_session {
                return Err(CredentialError::SessionForbidden);
            }
            if server.unavailable.is_some() {
                return Err(CredentialError::Unavailable);
            }
            let mut marker_present = server.marker_present.lock().map_err(|_| CredentialError::Store)?;
            let backend = self.backend.as_ref().ok_or(CredentialError::Unavailable)?;
            if !backend.available() {
                return Err(CredentialError::Unavailable);
            }
            // Marker-then-secret on first save avoids writing plaintext
            // when the marker cannot be persisted. A failed backend write
            // rolls the marker back; a crash between the two steps leaves
            // only a marker with no plaintext (safe to retry).
            let wrote_marker = if !*marker_present {
                write_server_marker(&server.config, server.selected)?;
                true
            } else {
                false
            };
            match backend.set(account, secret) {
                Ok(()) => {
                    if wrote_marker {
                        *marker_present = true;
                    }
                    Ok(backend.storage())
                }
                Err(error) => {
                    if wrote_marker {
                        match remove_server_marker(&server.config) {
                            Ok(()) => *marker_present = false,
                            Err(_) => *marker_present = true,
                        }
                    }
                    Err(error)
                }
            }
        } else {
            if self.os_available() {
                match self.backend.as_ref().expect("checked").set(account, secret) {
                    Ok(()) => {
                        self.session.lock().expect("session store lock").remove(account);
                        return Ok(self.backend.as_ref().expect("checked").storage());
                    }
                    Err(error) => {
                        if !allow_session {
                            return Err(error);
                        }
                    }
                }
            } else if !allow_session {
                return Err(CredentialError::Unavailable);
            }
            self.session
                .lock()
                .expect("session store lock")
                .insert(account.to_string(), secret.to_string());
            Ok(KeyStorage::Session)
        }
    }

    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        if let Some(server) = &self.server {
            if server.unavailable.is_some() {
                return Err(CredentialError::Unavailable);
            }
            let mut marker_present = server.marker_present.lock().map_err(|_| CredentialError::Store)?;
            let backend = self.backend.as_ref().ok_or(CredentialError::Unavailable)?;
            if !backend.available() {
                return Err(CredentialError::Unavailable);
            }
            backend.delete(account)?;
            let retire = match backend.is_empty() {
                Some(empty) => empty,
                None => match Settings::load(&server.config) {
                    Ok(settings) => settings.ai.and_then(|ai| ai.credential_ref).is_none(),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                    Err(_) => false,
                },
            };
            if retire && *marker_present {
                remove_server_marker(&server.config)?;
                *marker_present = false;
            }
            return Ok(());
        }
        self.session.lock().expect("session store lock").remove(account);
        if self.os_available() {
            self.backend.as_ref().expect("checked").delete(account)?;
        }
        Ok(())
    }

    fn state(&self, account: &str) -> Result<CredentialState, CredentialError> {
        if let Some(server) = &self.server {
            if let Some(unavailable) = &server.unavailable {
                return Ok(CredentialState {
                    has_key: false,
                    storage: KeyStorage::None,
                    unavailable: true,
                    recovery: unavailable.recovery.map(str::to_string),
                });
            }
            if self.cleanup_orphan_marker().is_err() {
                tracing::warn!("orphan credential marker cleanup failed; will retry");
                return Err(CredentialError::Store);
            }
            let backend = self.backend.as_ref().ok_or(CredentialError::Unavailable)?;
            if !backend.available() {
                return Err(CredentialError::Unavailable);
            }
            return match backend.get(account).map_err(|_| CredentialError::Unavailable)? {
                Some(_) => Ok(CredentialState {
                    has_key: true,
                    storage: backend.storage(),
                    unavailable: false,
                    recovery: None,
                }),
                None => Ok(CredentialState::EMPTY),
            };
        }
        if self.session.lock().expect("session store lock").contains_key(account) {
            return Ok(CredentialState {
                has_key: true,
                storage: KeyStorage::Session,
                unavailable: false,
                recovery: None,
            });
        }
        match &self.backend {
            Some(backend) if backend.available() => {
                if backend.get(account)?.is_some() {
                    return Ok(CredentialState {
                        has_key: true,
                        storage: backend.storage(),
                        unavailable: false,
                        recovery: None,
                    });
                }
                Ok(CredentialState::EMPTY)
            }
            // A present-but-unavailable store leaves presence unknown:
            // propagate, never report a confirmed absence.
            Some(_) => Err(CredentialError::Unavailable),
            None => Ok(CredentialState::EMPTY),
        }
    }

    fn session_fallback_allowed(&self) -> bool {
        self.server.is_none()
    }
}

/// The store account a credential is bound to: installation, canonical
/// provider slug, normalized endpoint, and opaque revision. Model is
/// deliberately not part of the binding. A key saved for one origin is
/// therefore never resolvable under another.
pub fn account_for(installation: &str, provider: AiProvider, endpoint: &str, credential_ref: &str) -> String {
    format!("cv-rust:{installation}:{}:{endpoint}:{credential_ref}", provider.slug())
}

/// IPC locator for the supervisor credential channel: a per-installation
/// named pipe on Windows; on Unix a socket file under a per-user
/// runtime/temp directory. Unix socket paths are length-capped
/// (~104 bytes on macOS) and account config roots can be deep (a
/// reproduced 121-byte config path made `serve` fail to bind), so the
/// socket never lives under the config path. The file name is 16 hex
/// chars of sha256(config || installation) — scoped to the config
/// path because the account lock is per config dir while installations
/// can be cloned with the config: an installation identifier, not a
/// secret. Access still requires the 0600 socket, the client-side
/// owner/mode check, and the per-boot token.
pub fn locator_for(config: &Path, installation: &str) -> String {
    #[cfg(windows)]
    {
        let _ = config;
        let short: String = installation.chars().take(16).collect();
        format!("\\\\.\\pipe\\cv-rust-cred-{short}")
    }
    #[cfg(not(windows))]
    {
        use sha2::{Digest as _, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(config.to_string_lossy().as_bytes());
        hasher.update([0u8]);
        hasher.update(installation.as_bytes());
        let short: String = hasher.finalize()[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let name = format!("cvcred-{short}.sock");
        let mut dirs = Vec::new();
        if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR")
            && !runtime.is_empty()
        {
            dirs.push(std::path::PathBuf::from(runtime));
        }
        dirs.push(std::env::temp_dir());
        dirs.push(std::path::PathBuf::from("/tmp"));
        locator_path_in(&dirs, &name)
    }
}

/// First candidate dir whose full socket path fits the Unix limit
/// (measured on the lossy string, as before); the last candidate when
/// none fit. Pure so the fallback branch is unit-testable.
#[cfg(not(windows))]
fn locator_path_in(dirs: &[std::path::PathBuf], name: &str) -> String {
    let mut fallback = None;
    for dir in dirs {
        let candidate = dir.join(name).to_string_lossy().into_owned();
        if candidate.len() <= 100 {
            return candidate;
        }
        fallback = Some(candidate);
    }
    fallback.unwrap_or_else(|| name.to_owned())
}

#[cfg(all(test, not(windows)))]
mod locator_tests {
    use super::locator_path_in;
    use std::path::PathBuf;

    #[test]
    fn chooses_first_fitting_dir() {
        let dirs = [PathBuf::from("/run/user/1000"), PathBuf::from("/tmp")];
        assert_eq!(
            locator_path_in(&dirs, "cvcred-0123456789abcdef.sock"),
            "/run/user/1000/cvcred-0123456789abcdef.sock"
        );
    }

    #[test]
    fn skips_dir_that_would_exceed_limit() {
        let deep = PathBuf::from(format!("/{}", "a".repeat(90)));
        let dirs = [deep, PathBuf::from("/tmp")];
        assert_eq!(
            locator_path_in(&dirs, "cvcred-0123456789abcdef.sock"),
            "/tmp/cvcred-0123456789abcdef.sock"
        );
    }

    #[test]
    fn falls_back_to_last_dir_when_none_fit() {
        let deep = PathBuf::from(format!("/{}", "a".repeat(90)));
        let deeper = PathBuf::from(format!("/{}", "b".repeat(95)));
        let dirs = [deep, deeper];
        assert_eq!(
            locator_path_in(&dirs, "cvcred-0123456789abcdef.sock"),
            format!("/{}/cvcred-0123456789abcdef.sock", "b".repeat(95))
        );
    }
}

fn socket_name(locator: &str) -> Result<interprocess::local_socket::Name<'_>, CredentialError> {
    Path::new(locator)
        .to_fs_name::<GenericFilePath>()
        .map_err(|_| CredentialError::Store)
}

#[derive(Serialize, Deserialize)]
struct Request {
    version: u32,
    token: String,
    op: String,
    account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret: Option<String>,
    #[serde(default)]
    allow_session: bool,
}

#[derive(Serialize, Deserialize)]
struct Response {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret: Option<String>,
    has_key: bool,
    storage: KeyStorage,
    #[serde(default)]
    unavailable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<String>,
}

impl Response {
    fn failure() -> Self {
        Self {
            ok: false,
            secret: None,
            has_key: false,
            storage: KeyStorage::None,
            unavailable: false,
            recovery: None,
        }
    }
}

fn read_line_bounded(reader: &mut dyn Read, max: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read]);
        if buf.contains(&b'\n') || buf.len() > max {
            break;
        }
    }
    Ok(buf)
}

/// Handle for the supervisor's credential IPC server thread.
pub struct ServerHandle {
    stop: Arc<AtomicBool>,
}

impl ServerHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Serve credential operations for one supervisor lifetime on the
/// private local socket at `locator`. Unix sockets are chmodded 0600
/// after bind; every request must carry the per-boot token handed
/// only to the web child.
pub fn serve(store: Arc<CredentialStore>, token: String, locator: String) -> Result<ServerHandle, CredentialError> {
    if let Some(parent) = Path::new(&locator).parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    // A crashed supervisor leaves its socket file behind and the next
    // bind would fail on it. Safe to clear best-effort: `serve` runs
    // once per supervisor lifetime under the account lock, and the
    // per-boot token is still required per connection. Only a socket,
    // regular file, or symlink at the locator is removed — never a
    // directory, and never recursively.
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        if let Ok(metadata) = std::fs::symlink_metadata(&locator) {
            let kind = metadata.file_type();
            if kind.is_socket() || kind.is_file() || kind.is_symlink() {
                let _ = std::fs::remove_file(&locator);
            }
        }
    }
    let options = ListenerOptions::new()
        .name(socket_name(&locator)?)
        .nonblocking(ListenerNonblockingMode::Accept);
    let listener = options.create_sync().map_err(|_| CredentialError::Store)?;
    // Owner-only socket file where the platform allows it; the
    // per-boot token is the second factor (the socket may live in a
    // shared temp directory). macOS rejects fchmod on sockets, hence
    // chmod by path after bind, best-effort.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&locator, std::fs::Permissions::from_mode(0o600));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    std::thread::spawn(move || {
        loop {
            if thread_stop.load(Ordering::SeqCst) {
                break;
            }
            match listener.accept() {
                Ok(mut stream) => {
                    // Accepted streams inherit the listener's
                    // nonblocking mode on Unix; without this the first
                    // read races the client's write and fails WouldBlock.
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_recv_timeout(Some(IO_TIMEOUT));
                    handle_connection(&mut stream, &store, &token);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    });
    Ok(ServerHandle { stop })
}

fn handle_connection(stream: &mut interprocess::local_socket::Stream, store: &CredentialStore, token: &str) {
    let response = match read_line_bounded(stream, MAX_REQUEST_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Request>(&bytes).ok())
    {
        Some(request) if request.version == IPC_VERSION && request.token == token => dispatch(store, &request),
        _ => Response::failure(),
    };
    if let Ok(mut bytes) = serde_json::to_vec(&response) {
        bytes.push(b'\n');
        let _ = stream.write_all(&bytes);
        let _ = stream.flush();
    }
}

fn dispatch(store: &CredentialStore, request: &Request) -> Response {
    let outcome = match request.op.as_str() {
        "get" => store.get(&request.account).map(|secret| Response {
            ok: true,
            secret,
            has_key: false,
            storage: KeyStorage::None,
            unavailable: false,
            recovery: None,
        }),
        "set" => match &request.secret {
            Some(secret) => store
                .set(&request.account, secret, request.allow_session)
                .map(|storage| Response {
                    ok: true,
                    secret: None,
                    has_key: true,
                    storage,
                    unavailable: false,
                    recovery: None,
                }),
            None => Err(CredentialError::InvalidKey),
        },
        "delete" => store.delete(&request.account).map(|()| Response {
            ok: true,
            secret: None,
            has_key: false,
            storage: KeyStorage::None,
            unavailable: false,
            recovery: None,
        }),
        "state" => store.state(&request.account).map(|state| Response {
            ok: true,
            secret: None,
            has_key: state.has_key,
            storage: state.storage,
            unavailable: state.unavailable,
            recovery: state.recovery,
        }),
        _ => Err(CredentialError::Store),
    };
    outcome.unwrap_or_else(|error| Response {
        unavailable: matches!(error, CredentialError::Unavailable),
        ..Response::failure()
    })
}

#[cfg(unix)]
fn verify_socket_owner(locator: &str) -> Result<(), CredentialError> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    let metadata = std::fs::symlink_metadata(locator).map_err(|_| CredentialError::Unavailable)?;
    if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0
    {
        return Err(CredentialError::Store);
    }
    Ok(())
}

/// Client side of the credential channel, used by the web child (and
/// tests). Carries no OS-store access of its own. On Unix it refuses
/// to write the token-bearing request to any locator that is not a
/// socket owned by this uid with no group/other permission bits:
/// the socket name is predictable and may live in a shared temp dir,
/// so a foreign user's planted listener must never receive the token
/// or a submitted key.
pub struct IpcClient {
    locator: String,
    token: String,
}

impl IpcClient {
    pub fn new(locator: String, token: String) -> Self {
        Self { locator, token }
    }

    fn request(
        &self,
        op: &str,
        account: &str,
        secret: Option<&str>,
        allow_session: bool,
    ) -> Result<Response, CredentialError> {
        #[cfg(unix)]
        verify_socket_owner(&self.locator)?;
        let mut stream = ConnectOptions::new()
            .name(socket_name(&self.locator)?)
            .connect_sync()
            .map_err(|_| CredentialError::Unavailable)?;
        let _ = stream.set_recv_timeout(Some(IO_TIMEOUT));
        let request = Request {
            version: IPC_VERSION,
            token: self.token.clone(),
            op: op.to_string(),
            account: account.to_string(),
            secret: secret.map(str::to_string),
            allow_session,
        };
        let mut bytes = serde_json::to_vec(&request).map_err(|_| CredentialError::Store)?;
        bytes.push(b'\n');
        stream.write_all(&bytes).map_err(|_| CredentialError::Store)?;
        stream.flush().map_err(|_| CredentialError::Store)?;
        let line = read_line_bounded(&mut stream, MAX_RESPONSE_BYTES).map_err(|_| CredentialError::Store)?;
        let response: Response = serde_json::from_slice(&line).map_err(|_| CredentialError::Store)?;
        if response.ok {
            Ok(response)
        } else if response.unavailable {
            Err(CredentialError::Unavailable)
        } else {
            Err(CredentialError::Store)
        }
    }
}

impl CredentialOps for IpcClient {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError> {
        Ok(self.request("get", account, None, false)?.secret)
    }

    fn set(&self, account: &str, secret: &str, allow_session: bool) -> Result<KeyStorage, CredentialError> {
        Ok(self.request("set", account, Some(secret), allow_session)?.storage)
    }

    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        self.request("delete", account, None, false)?;
        Ok(())
    }

    fn state(&self, account: &str) -> Result<CredentialState, CredentialError> {
        let response = self.request("state", account, None, false)?;
        Ok(CredentialState {
            has_key: response.has_key,
            storage: response.storage,
            unavailable: response.unavailable,
            recovery: response.recovery,
        })
    }

    fn session_fallback_allowed(&self) -> bool {
        !crate::config::services::server_mode()
    }
}

/// A typed AI settings submission. `api_key: None` means "retain the
/// stored key" (same destination only); `clear_key` removes it; a
/// present key replaces it. `expected_revision` is the settings
/// revision the caller last saw.
pub struct AiSubmission {
    pub provider: AiProvider,
    pub model: String,
    pub endpoint: Option<String>,
    pub effort: Option<String>,
    pub session_id: Option<String>,
    pub evaluation_timeout_seconds: Option<u32>,
    pub api_key: Option<String>,
    pub clear_key: bool,
    pub allow_session: bool,
    pub expected_revision: u64,
}

/// Outcome of a committed submission. Contains no key material.
#[derive(Debug)]
pub struct AiChangeOutcome {
    pub preferences: AiPreferences,
    pub credential: CredentialState,
    pub ai_revision: u64,
    pub ai_revision_changed: bool,
    pub revision: u64,
    pub restart_required: bool,
    /// Superseded-key cleanup did not complete; the settings commit stands
    /// and cleanup is retried on the next state/startup pass.
    pub cleanup_pending: bool,
}

fn header_safe(value: &str, max_chars: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max_chars && value.is_ascii() && !value.chars().any(char::is_control)
}

fn opaque_ref() -> Result<String, CredentialError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| CredentialError::Store)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn load_current(config: &Path) -> Result<Settings, CredentialError> {
    match Settings::load(config) {
        Ok(settings) => Ok(settings),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error.into()),
    }
}

/// Apply one AI submission: validate the endpoint first (before any
/// stored key is resolved or staged), stage a replacement key, commit
/// settings under the revision precondition, and only then delete the
/// superseded credential. A failed commit rolls the staged key back.
pub fn apply_submission(
    config: &Path,
    installation: &str,
    ops: &dyn CredentialOps,
    input: AiSubmission,
) -> Result<AiChangeOutcome, CredentialError> {
    if input.allow_session && !ops.session_fallback_allowed() {
        return Err(CredentialError::SessionForbidden);
    }

    let current = load_current(config)?;
    if current.revision != input.expected_revision {
        return Err(CredentialError::RevisionConflict);
    }

    // Absent endpoint preserves the current destination only for the same
    // provider; a provider switch resolves against the new provider policy.
    let old = current.ai.clone();
    let endpoint_input = input
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let preserved_endpoint = old
        .as_ref()
        .filter(|old| old.provider == input.provider)
        .and_then(|old| old.endpoint.as_deref());
    // Endpoint policy runs before resolving or storing any key.
    let endpoint = validate_standalone_endpoint(input.provider, endpoint_input.or(preserved_endpoint))
        .map_err(CredentialError::Endpoint)?;

    let model = input.model.trim().to_string();
    if model.is_empty() || model.chars().count() > 200 {
        return Err(CredentialError::Validation("AI model is invalid".into()));
    }
    if input.provider.protocol() == crate::config::services::AiProtocol::Gemini
        && (!model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            || model.contains(".."))
    {
        return Err(CredentialError::Validation("AI model is invalid".into()));
    }

    let effort = input.effort.as_deref().map(str::trim).filter(|value| !value.is_empty());
    if let Some(effort) = effort {
        let parsed = crate::services::ai::AiEffort::parse(effort)
            .map_err(|_| CredentialError::Validation("AI reasoning effort is invalid".into()))?;
        let legacy = matches!(
            input.provider,
            AiProvider::OpenRouter | AiProvider::OpenAi | AiProvider::OpenCode | AiProvider::OpenCodeGo
        );
        if parsed != crate::services::ai::AiEffort::None && !legacy {
            return Err(CredentialError::Validation(
                "AI reasoning effort is not supported for this provider".into(),
            ));
        }
    }

    let session_id = input
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(session_id) = session_id
        && !header_safe(session_id, 256)
    {
        return Err(CredentialError::Validation("AI session is invalid".into()));
    }

    let evaluation_timeout_seconds = input
        .evaluation_timeout_seconds
        .or(old.as_ref().map(|ai| ai.evaluation_timeout_seconds))
        .unwrap_or(DEFAULT_EVALUATION_TIMEOUT_SECONDS);
    if !(MIN_EVALUATION_TIMEOUT_SECONDS..=MAX_EVALUATION_TIMEOUT_SECONDS).contains(&evaluation_timeout_seconds) {
        return Err(CredentialError::Validation(
            "AI evaluation time limit is invalid".into(),
        ));
    }

    let replacement = match &input.api_key {
        Some(key) => {
            let key = key.trim();
            if !header_safe(key, 4096) {
                return Err(CredentialError::InvalidKey);
            }
            Some(key.to_string())
        }
        None => None,
    };

    let destination_changed = old
        .as_ref()
        .is_none_or(|old| old.provider != input.provider || old.endpoint.as_deref() != Some(endpoint.as_str()));
    let model_changed = old.as_ref().is_none_or(|old| old.model != model);

    let old_account = old.as_ref().and_then(|old| {
        old.credential_ref.as_deref().map(|reference| {
            account_for(
                installation,
                old.provider,
                old.endpoint.as_deref().unwrap_or_default(),
                reference,
            )
        })
    });

    let (credential_ref, key_changed, staged_account) = if input.clear_key {
        // Explicit clear still requires a readable store so an
        // unavailable/mismatched backend never silently drops the reference.
        if let Some(account) = &old_account {
            let _ = ops.get(account)?;
        }
        (None, old_account.is_some(), None)
    } else if let Some(key) = &replacement {
        let reference = opaque_ref()?;
        let account = account_for(installation, input.provider, &endpoint, &reference);
        ops.set(&account, key, input.allow_session)?;
        (Some(reference), true, Some(account))
    } else if !destination_changed && let Some(old) = &old {
        // Key omission retains only for the same destination, and only
        // while the stored credential still resolves. A store error is
        // transient until proven otherwise: propagate it and write
        // nothing — only a confirmed `Ok(None)` may drop the reference.
        let retained = match (&old.credential_ref, &old_account) {
            (Some(reference), Some(account)) => ops.get(account)?.map(|_| reference.clone()),
            _ => None,
        };
        let changed = old.credential_ref.is_some() && retained.is_none();
        (retained, changed, None)
    } else {
        // Dropping a reference for a new destination also requires a
        // readable store; never treat an unavailable backend as absence.
        if let Some(account) = &old_account {
            let _ = ops.get(account)?;
        }
        (None, old_account.is_some(), None)
    };

    let preferences = AiPreferences {
        provider: input.provider,
        model: model.clone(),
        endpoint: Some(endpoint),
        effort: effort.map(str::to_string),
        session_id: session_id.map(str::to_string),
        evaluation_timeout_seconds,
        credential_ref: credential_ref.clone(),
    };
    let ai_revision_changed = destination_changed || model_changed || key_changed;
    let restart_required = ai_revision_changed || old.as_ref() != Some(&preferences);

    let mut next = current.clone();
    next.ai = Some(preferences.clone());
    if ai_revision_changed {
        next.ai_revision = current
            .ai_revision
            .checked_add(1)
            .ok_or(CredentialError::Validation("AI revision overflow".into()))?;
    }

    let mut cleanup_pending = false;
    if let Err(error) = next.write(config, input.expected_revision) {
        if let Some(staged) = &staged_account
            && Some(staged) != old_account.as_ref()
            && ops.delete(staged).is_err()
        {
            tracing::warn!("staged credential rollback cleanup failed; will retry on next launch");
        }
        return Err(if error.kind() == io::ErrorKind::InvalidInput {
            CredentialError::RevisionConflict
        } else {
            error.into()
        });
    }

    // Delete the superseded credential only after the settings commit.
    let new_account = credential_ref.as_deref().map(|reference| {
        account_for(
            installation,
            preferences.provider,
            preferences.endpoint.as_deref().unwrap_or_default(),
            reference,
        )
    });
    if let Some(old_account) = &old_account
        && new_account.as_ref() != Some(old_account)
        && ops.delete(old_account).is_err()
    {
        cleanup_pending = true;
        tracing::warn!("superseded credential cleanup failed; will retry on next launch");
    }

    let credential = match &credential_ref {
        Some(reference) => ops
            .state(&account_for(
                installation,
                preferences.provider,
                preferences.endpoint.as_deref().unwrap_or_default(),
                reference,
            ))
            .unwrap_or(CredentialState::UNAVAILABLE),
        None => CredentialState::EMPTY,
    };

    Ok(AiChangeOutcome {
        preferences,
        credential,
        ai_revision: next.ai_revision,
        ai_revision_changed,
        revision: input.expected_revision + 1,
        restart_required,
        cleanup_pending,
    })
}

/// Environment overrides for one child role, re-derived from current
/// settings and the credential store on every spawn/respawn so a
/// provider switch can never leak the previous key into a child.
/// Only roles that call providers receive a key; the standalone
/// endpoint policy is re-checked before any stored key is resolved.
pub fn ai_child_env(
    settings: &Settings,
    ops: &dyn CredentialOps,
    installation: &str,
    role: Role,
) -> Vec<(String, String)> {
    if !matches!(role, Role::Http | Role::Queue) {
        return Vec::new();
    }
    // Spawn-time revision this child's AI env was derived from. Jobs
    // pinned to any other revision fail closed in this worker even if
    // the settings file has since moved to match them. Emitted even
    // with no preferences saved yet: dispatch pins Some(0) in the
    // fresh-install state, and a missing spawn revision would block
    // those jobs with a restart remedy that cannot cure it.
    let mut env = vec![("STANDALONE_AI_REVISION".to_string(), settings.ai_revision.to_string())];
    let Some(preferences) = &settings.ai else {
        return env;
    };
    let Ok(endpoint) = validate_standalone_endpoint(preferences.provider, preferences.endpoint.as_deref()) else {
        return env;
    };
    env.push(("AI_PROVIDER".to_string(), preferences.provider.slug().to_string()));
    env.push(("AI_MODEL".to_string(), preferences.model.clone()));
    env.push(("AI_BASE_URL".to_string(), endpoint.clone()));
    if let Some(effort) = &preferences.effort {
        env.push(("AI_REASONING_EFFORT".to_string(), effort.clone()));
    }
    if let Some(session_id) = &preferences.session_id {
        env.push(("AI_SESSION_ID".to_string(), session_id.clone()));
    }
    env.push((
        "AI_EVALUATION_TIMEOUT_SECONDS".to_string(),
        preferences.evaluation_timeout_seconds.to_string(),
    ));
    if let Some(reference) = &preferences.credential_ref
        && let Ok(Some(secret)) = ops.get(&account_for(installation, preferences.provider, &endpoint, reference))
    {
        env.push(("AI_API_KEY".to_string(), secret));
    }
    env
}

/// The current standalone `ai_revision`, when this process runs under
/// a standalone config root. Hosted processes return `None`.
pub fn current_ai_revision() -> Option<u64> {
    let dir = laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .filter(|dir| !dir.trim().is_empty())?;
    Some(
        Settings::load(Path::new(&dir))
            .map(|settings| settings.ai_revision)
            .unwrap_or_default(),
    )
}

/// Human-actionable stop for a job pinned to a superseded destination.
/// The `ai_revision` this process was spawned with, from its child
/// environment. `None` outside a supervisor-spawned AI child.
pub fn spawn_ai_revision() -> Option<u64> {
    laravel::config()
        .section::<RuntimePaths>()
        .standalone_ai_revision
        .as_deref()
        .and_then(|value| value.trim().parse().ok())
}

/// A pinned job may only call a provider when both the committed
/// settings and *this worker's own spawn-time environment* are still
/// at the pinned revision. The env half is what stops a job queued
/// after a settings commit from silently executing on a not-yet-
/// restarted worker holding the previous destination/key: the pin
/// matches the file, but this process would call the old endpoint.
pub fn pin_mismatch(pinned: Option<u64>) -> Option<String> {
    let pinned = pinned?;
    let blocked = || {
        Some(
            "The AI destination changed since this task was queued; restart the task to use the new destination."
                .to_string(),
        )
    };
    match current_ai_revision() {
        // Hosted process: pins are never set there.
        None => None,
        Some(current) if current != pinned => blocked(),
        Some(_) if spawn_ai_revision() != Some(pinned) => blocked(),
        Some(_) => None,
    }
}

#[cfg(all(test, unix))]
mod file_atomic_tests {
    use super::{CredentialBackend as _, CredentialError, FileBackend, write_secret_atomic};

    #[test]
    fn atomic_write_interruption_after_temp_write_preserves_old_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("credentials");
        let backend = FileBackend::new(root.clone()).expect("file backend");
        backend.set("account", "old-secret").expect("old credential");
        let target = root.join(super::account_filename("account"));
        let error = write_secret_atomic(&root, &target, "new-secret", || Err(CredentialError::Store))
            .expect_err("interruption must fail");
        assert!(matches!(error, CredentialError::Store), "{error}");
        assert_eq!(
            std::fs::read_to_string(&target).expect("old credential bytes"),
            "old-secret"
        );
        let names: Vec<String> = std::fs::read_dir(&root)
            .expect("root entries")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![super::account_filename("account")]);
        assert!(names.iter().all(|name| !name.starts_with(".credentials-tmp")));
    }
}

#[cfg(test)]
mod server_store_startup_tests {
    use super::*;

    #[test]
    fn startup_fatal_only_for_unavailable_os_backend() {
        let config = Path::new("/tmp/cv-credential-startup-test");
        let os_unavailable = CredentialStore::server_unavailable_store(config, Backend::Os, false, None);
        assert!(os_unavailable.server_startup_fatal());
        let file_root_failure =
            CredentialStore::server_unavailable_store(config, Backend::File, false, Some(RECOVERY_FILE_ROOT));
        assert!(!file_root_failure.server_startup_fatal());
        let mismatch = CredentialStore::server_unavailable_store(config, Backend::Os, true, Some(RECOVERY_MISMATCH));
        assert!(!mismatch.server_startup_fatal());
        let state = file_root_failure.state("test").expect("unavailable state");
        assert!(state.unavailable);
        assert!(state.recovery.as_deref().is_some_and(|copy| copy.contains("directory")));
    }
}
