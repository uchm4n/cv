#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use serde::{Deserialize, Serialize};

use super::child;
use super::database;
use super::restore;
use super::server::{MaintenanceLock, MaintenanceOperation};
use super::settings;
use super::storage;
use super::supervisor::{self, ProcessState};
use super::update_download;
use super::update_install::{self, Install};
use super::updates::{self, Phase, Target};
use super::{Paths, Roots, StandaloneError};

pub const SERVER_UPDATE_FILE: &str = "server-update.json";
pub const RECOVERY_JOURNAL_FILE: &str = "server-update-recovery.json";
pub const RECOVERY_LOCK_FILE: &str = "server-update-recovery.lock";
const RESUME_FILE: &str = "server-update-resume.json";
const FAILED_MARKER_FILE: &str = "server-update-failed.json";
const RECOVERY_FAILED_MARKER: &str = ".server-update-failed";
const STAGE_FAILED_MARKER: &str = ".cv-update-failed";
const JOURNAL_VERSION: u32 = 1;
const RECOVERY_JOURNAL_VERSION: u32 = 1;
const MAX_JOURNAL_BYTES: u64 = 64 * 1024;
const MAX_RESUME_BYTES: u64 = 4096;
#[cfg(debug_assertions)]
const RECOVERY_DEBUG_ENV: &str = "CV_DEBUG_SERVER_RECOVERY_BOUNDARY";
const WAL_SUFFIX: &str = "-wal";
const SHM_SUFFIX: &str = "-shm";
const JOURNAL_SUFFIX: &str = "-journal";
const ATTEMPT_ENV: &str = update_install::UPDATE_ATTEMPT_ENV;
const SERVER_SETTINGS_ENV: [&str; 4] = [
    "CV_SERVER_URL",
    "CV_REMOTE_BROWSER_URL",
    "CV_SERVER_CREDENTIALS",
    "SESSION_LIFETIME",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerUpdateStep {
    Prepared,
    Replaced,
    Migrating,
    Starting,
    Admitting,
    Installed,
    Failed,
}

/// Versioned private handoff journal for a Linux server update. Kept
/// separate from desktop `updates.json`; only the exact serialized fields
/// below are accepted on read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerUpdateJournal {
    pub version: u32,
    pub install: Install,
    pub previous_digest: String,
    pub candidate_digest: String,
    pub step: ServerUpdateStep,
    pub attempt: String,
}

/// Result of a server update attempt. A successful Linux `exec` never
/// returns; this type exists for the signature and non-unix/platform
/// rejection paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerInstallOutcome {
    ExecInstalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootDecision {
    RunNormal,
    ExecInstalled,
    RollBackAndExecPrevious,
}

/// Public-safe offline recovery preview. Carries only the recorded step and
/// whether migration/admission may already have happened; never paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecoveryPreview {
    pub step: ServerUpdateStep,
    pub migration_recorded: bool,
    pub admission_possible: bool,
    pub restore_data_required: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ServerRecoveryStep {
    Prepared,
    ImageStaged,
    FailedDatabaseMoved,
    FailedWalMoved,
    FailedShmMoved,
    PreviousDatabaseInstalled,
    PreviousImageRestored,
}

impl ServerRecoveryStep {
    #[cfg(debug_assertions)]
    fn name(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::ImageStaged => "image_staged",
            Self::FailedDatabaseMoved => "failed_database_moved",
            Self::FailedWalMoved => "failed_wal_moved",
            Self::FailedShmMoved => "failed_shm_moved",
            Self::PreviousDatabaseInstalled => "previous_database_installed",
            Self::PreviousImageRestored => "previous_image_restored",
        }
    }

    fn is_data(self) -> bool {
        matches!(
            self,
            Self::FailedDatabaseMoved | Self::FailedWalMoved | Self::FailedShmMoved | Self::PreviousDatabaseInstalled
        )
    }
}

/// Private in-progress recovery journal, separate from the update journal
/// and desktop update state. Every live rename records a step here so an
/// interrupted recovery converges or refuses without mixing image and DB.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerRecoveryJournal {
    version: u32,
    install: Install,
    attempt: String,
    previous_digest: String,
    candidate_digest: String,
    restore_data: bool,
    evidence_id: String,
    preserved_candidate: bool,
    snapshot_digest: Option<String>,
    step: ServerRecoveryStep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryMode {
    OfflineCli,
    AutomaticRollback,
}

struct RecoveryState {
    paths: Paths,
    install: Install,
    server_journal: Option<ServerUpdateJournal>,
    recovery_journal: Option<ServerRecoveryJournal>,
    previous_digest: String,
    candidate_digest: String,
    installed_digest: String,
    migration_recorded: bool,
    admission_possible: bool,
    step: ServerUpdateStep,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResumeState {
    version: u32,
    attempt: String,
}

pub fn journal_path(config: &Path) -> PathBuf {
    config.join(SERVER_UPDATE_FILE)
}

pub fn journal_present(config: &Path) -> bool {
    fs::symlink_metadata(journal_path(config)).is_ok()
}

/// Refuse a desktop launcher or any non-`--server` invocation while a
/// server-update journal exists, before normal launcher/config hardening
/// or account state is touched.
pub fn early_guard() -> Option<ExitCode> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--server" {
        return None;
    }
    let recovery_invocation = matches!(
        args.as_slice(),
        [first, second]
            if first == "--server" && second == "--recover-update"
    ) || matches!(
        args.as_slice(),
        [first, second, third]
            if first == "--server" && second == "--recover-update" && third == "--restore-data"
    );
    if recovery_invocation {
        return None;
    }
    let roots = Roots::discover().ok()?;
    let journal = journal_present(&roots.config) || recovery_journal_present(&roots.config);
    let server_attempt = std::env::var_os(ATTEMPT_ENV).is_some() && args.len() == 1 && args[0] == "--server";
    if !journal || server_attempt {
        return None;
    }
    eprintln!("standalone server update cannot start from this invocation");
    Some(ExitCode::from(1))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

fn step_name(step: ServerUpdateStep) -> &'static str {
    match step {
        ServerUpdateStep::Prepared => "prepared",
        ServerUpdateStep::Replaced => "replaced",
        ServerUpdateStep::Migrating => "migrating",
        ServerUpdateStep::Starting => "starting",
        ServerUpdateStep::Admitting => "admitting",
        ServerUpdateStep::Installed => "installed",
        ServerUpdateStep::Failed => "failed",
    }
}

/// Debug-only test boundary pause. Compiled out of release builds; lets
/// external process tests observe and SIGKILL the real production commit
/// path after a journal boundary is durable.
fn debug_boundary_pause(step: ServerUpdateStep) {
    #[cfg(debug_assertions)]
    if std::env::var("CV_DEBUG_SERVER_UPDATE_BOUNDARY").ok().as_deref() == Some(step_name(step)) {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = step;
}

fn sha256_hex(path: &Path) -> Result<String, StandaloneError> {
    let digest = storage::digest(path).map_err(StandaloneError::Io)?;
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

fn private_regular(path: &Path) -> Result<fs::Metadata, StandaloneError> {
    let metadata = fs::symlink_metadata(path).map_err(StandaloneError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StandaloneError::BootFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.uid() != current_uid() || metadata.nlink() != 1 || metadata.permissions().mode() & 0o077 != 0 {
            return Err(StandaloneError::BootFailed);
        }
    }
    Ok(metadata)
}

fn private_dir(path: &Path) -> Result<fs::Metadata, StandaloneError> {
    let metadata = fs::symlink_metadata(path).map_err(StandaloneError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StandaloneError::BootFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.uid() != current_uid() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(StandaloneError::BootFailed);
        }
    }
    Ok(metadata)
}

fn same_device(first: &Path, second: &Path) -> Result<bool, StandaloneError> {
    let first = fs::symlink_metadata(first).map_err(StandaloneError::Io)?;
    let second = fs::symlink_metadata(second).map_err(StandaloneError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(first.dev() == second.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = (first, second);
        Ok(true)
    }
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn validate_install_paths(paths: &Paths, install: &Install) -> Result<(), StandaloneError> {
    if install.database != paths.database
        || install.backups != paths.backups
        || install.executable == Path::new("")
        || !valid_path(&install.executable)
        || !valid_path(&install.database)
        || !valid_path(&install.backups)
    {
        return Err(StandaloneError::BootFailed);
    }
    let install_dir = install.executable.parent().ok_or(StandaloneError::BootFailed)?;
    if install_dir
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

fn validate_install_against_config(config: &Path, install: &Install) -> Result<Paths, StandaloneError> {
    let settings = settings::Settings::load(config).map_err(StandaloneError::Io)?;
    let install_paths = synthetic_paths(config, install);
    validate_install_paths(&install_paths, install)?;
    if let Ok(roots) = Roots::discover()
        && let Ok(resolved) = Paths::resolve(&roots, &settings)
        && same_path(&resolved.config, config)
    {
        if resolved.database != install.database || resolved.backups != install.backups {
            return Err(StandaloneError::BootFailed);
        }
    } else {
        if let Some(database) = &settings.paths.database
            && database != &install.database
        {
            return Err(StandaloneError::BootFailed);
        }
        if let Some(backups) = &settings.paths.backups
            && backups != &install.backups
        {
            return Err(StandaloneError::BootFailed);
        }
        if settings.paths.database.is_none() && settings.paths.backups.is_none() {
            let data = install.database.parent().ok_or(StandaloneError::BootFailed)?;
            if install.database.file_name().and_then(|name| name.to_str()) != Some("database.sqlite")
                || install.backups != data.join("backups")
            {
                return Err(StandaloneError::BootFailed);
            }
        }
    }
    Ok(install_paths)
}

fn same_path(first: &Path, second: &Path) -> bool {
    match (fs::canonicalize(first), fs::canonicalize(second)) {
        (Ok(first), Ok(second)) => first == second,
        _ => first == second,
    }
}

fn synthetic_paths(config: &Path, install: &Install) -> Paths {
    let data = install
        .database
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| install.database.clone());
    Paths {
        config: config.to_path_buf(),
        data: data.clone(),
        cache: data.clone(),
        logs: data.clone(),
        database: install.database.clone(),
        browser_profile: data.join("browser-profile"),
        documents: data.join("documents"),
        media: data.join("intro_media"),
        backups: install.backups.clone(),
    }
}

fn validate_update_identity(
    install: &Install,
    previous_digest: &str,
    candidate_digest: &str,
    attempt: &str,
) -> Result<(), StandaloneError> {
    if !valid_identifier(&install.installation_id)
        || install.owner_pid == 0
        || install.owner_started == 0
        || !valid_id(&install.stage.id)
        || !valid_id(attempt)
        || !valid_digest(previous_digest)
        || !valid_digest(candidate_digest)
        || previous_digest == candidate_digest
        || !valid_path(&install.executable)
        || !valid_path(&install.database)
        || !valid_path(&install.backups)
    {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let target = Target::current().ok_or(StandaloneError::InvalidServerConfig)?;
    let stage = &install.stage;
    let expected_candidate = hex_bytes(&stage.sha256);
    if stage.asset != target.asset_name()
        || updates::release_key(&stage.version).is_none()
        || expected_candidate != candidate_digest
    {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(())
}

fn validate_journal(journal: &ServerUpdateJournal) -> Result<(), StandaloneError> {
    if journal.version != JOURNAL_VERSION {
        return Err(StandaloneError::InvalidServerConfig);
    }
    validate_update_identity(
        &journal.install,
        &journal.previous_digest,
        &journal.candidate_digest,
        &journal.attempt,
    )
}

fn validate_recovery_journal(journal: &ServerRecoveryJournal) -> Result<(), StandaloneError> {
    if journal.version != RECOVERY_JOURNAL_VERSION || !valid_id(&journal.evidence_id) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    validate_update_identity(
        &journal.install,
        &journal.previous_digest,
        &journal.candidate_digest,
        &journal.attempt,
    )?;
    if journal
        .snapshot_digest
        .as_deref()
        .is_some_and(|digest| !valid_digest(digest))
    {
        return Err(StandaloneError::InvalidServerConfig);
    }
    if journal.step.is_data() && journal.snapshot_digest.is_none() {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(())
}

#[cfg(unix)]
fn private_metadata_ok(mode: u32, uid: u32, nlink: u64, expected_uid: u32) -> bool {
    mode & 0o077 == 0 && uid == expected_uid && nlink == 1
}

fn read_bounded_private(path: &Path, max: u64) -> Result<Option<Vec<u8>>, StandaloneError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > max {
        return Err(StandaloneError::InvalidServerConfig);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        if !private_metadata_ok(
            metadata.permissions().mode(),
            metadata.uid(),
            metadata.nlink(),
            current_uid(),
        ) {
            return Err(StandaloneError::InvalidServerConfig);
        }
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(StandaloneError::Io)?
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(StandaloneError::Io)?;
    if bytes.len() as u64 > max {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(Some(bytes))
}

impl ServerUpdateJournal {
    /// Strict read of `server-update.json`. A malformed, unknown-version,
    /// unknown-field, linked or oversized record is an error, never an
    /// absent idle state.
    pub fn load_strict(config: &Path) -> Result<Option<Self>, StandaloneError> {
        let Some(bytes) = read_bounded_private(&journal_path(config), MAX_JOURNAL_BYTES)? else {
            return Ok(None);
        };
        let journal: ServerUpdateJournal =
            serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidServerConfig)?;
        validate_journal(&journal)?;
        Ok(Some(journal))
    }

    fn save(&self, config: &Path) -> Result<(), StandaloneError> {
        validate_journal(self)?;
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|_| StandaloneError::InvalidServerConfig)?;
        bytes.push(b'\n');
        settings::write_private_atomic(&journal_path(config), &bytes).map_err(StandaloneError::Io)
    }
}

fn recovery_journal_path(config: &Path) -> PathBuf {
    config.join(RECOVERY_JOURNAL_FILE)
}

fn recovery_journal_present(config: &Path) -> bool {
    fs::symlink_metadata(recovery_journal_path(config)).is_ok()
}

fn load_recovery_journal(config: &Path) -> Result<Option<ServerRecoveryJournal>, StandaloneError> {
    let Some(bytes) = read_bounded_private(&recovery_journal_path(config), MAX_JOURNAL_BYTES)? else {
        return Ok(None);
    };
    let journal: ServerRecoveryJournal =
        serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidServerConfig)?;
    validate_recovery_journal(&journal)?;
    Ok(Some(journal))
}

impl ServerRecoveryJournal {
    fn save(&self, config: &Path) -> Result<(), StandaloneError> {
        validate_recovery_journal(self)?;
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|_| StandaloneError::InvalidServerConfig)?;
        bytes.push(b'\n');
        settings::write_private_atomic(&recovery_journal_path(config), &bytes).map_err(StandaloneError::Io)
    }
}

fn remove_recovery_journal(config: &Path) -> Result<(), StandaloneError> {
    match fs::remove_file(recovery_journal_path(config)) {
        Ok(()) => {
            sync_dir(config);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

fn recovery_lock_path(config: &Path) -> PathBuf {
    config.join(RECOVERY_LOCK_FILE)
}

fn check_recovery_lock_available(config: &Path) -> Result<(), StandaloneError> {
    let path = recovery_lock_path(config);
    let file = match OpenOptions::new().read(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    private_regular(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(StandaloneError::AlreadyRunning),
        Err(std::fs::TryLockError::Error(_)) => Err(StandaloneError::BootFailed),
    }
}

fn acquire_recovery_lock(config: &Path) -> Result<File, StandaloneError> {
    let path = recovery_lock_path(config);
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            private_regular(&path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(StandaloneError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(StandaloneError::Io)?;
    }
    private_regular(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(StandaloneError::AlreadyRunning),
        Err(std::fs::TryLockError::Error(_)) => Err(StandaloneError::BootFailed),
    }
}

fn read_resume(config: &Path, attempt: &str) -> Result<bool, StandaloneError> {
    let path = config.join(RESUME_FILE);
    let Some(bytes) = read_bounded_private(&path, MAX_RESUME_BYTES)? else {
        return Ok(false);
    };
    let state: ResumeState = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidServerConfig)?;
    if state.version != JOURNAL_VERSION || state.attempt != attempt {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(true)
}

fn mark_resumed(config: &Path, attempt: &str) -> Result<(), StandaloneError> {
    let state = ResumeState {
        version: JOURNAL_VERSION,
        attempt: attempt.to_owned(),
    };
    let mut bytes = serde_json::to_vec_pretty(&state).map_err(|_| StandaloneError::InvalidServerConfig)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&config.join(RESUME_FILE), &bytes).map_err(StandaloneError::Io)
}

fn clear_resume(config: &Path) {
    let path = config.join(RESUME_FILE);
    if fs::remove_file(&path).is_ok() {
        sync_dir(config);
    }
}

fn fail_marker_path(config: &Path) -> PathBuf {
    config.join(FAILED_MARKER_FILE)
}

fn recovery_failed_marker_path(install: &Install) -> PathBuf {
    install
        .backups
        .join("update")
        .join(&install.stage.id)
        .join(RECOVERY_FAILED_MARKER)
}

fn stage_failed_marker_path(install: &Install) -> Option<PathBuf> {
    install.executable.parent().map(|parent| {
        parent
            .join(format!(".cv-update-{}", install.stage.id))
            .join(STAGE_FAILED_MARKER)
    })
}

fn private_marker_present(path: &Path) -> Result<bool, StandaloneError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(StandaloneError::InvalidServerConfig);
            }
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

fn fail_marker_present(config: &Path) -> Result<bool, StandaloneError> {
    let path = fail_marker_path(config);
    match read_bounded_private(&path, MAX_RESUME_BYTES)? {
        Some(bytes) => {
            let state: ResumeState =
                serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidServerConfig)?;
            if state.version != JOURNAL_VERSION || !valid_id(&state.attempt) {
                return Err(StandaloneError::InvalidServerConfig);
            }
            Ok(true)
        }
        None => Ok(false),
    }
}

fn write_fail_marker(config: &Path, attempt: &str) -> Result<(), StandaloneError> {
    let state = ResumeState {
        version: JOURNAL_VERSION,
        attempt: attempt.to_owned(),
    };
    let mut bytes = serde_json::to_vec_pretty(&state).map_err(|_| StandaloneError::InvalidServerConfig)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&fail_marker_path(config), &bytes).map_err(StandaloneError::Io)
}

fn write_failure_markers(config: &Path, install: &Install, attempt: &str) {
    let _ = write_fail_marker(config, attempt);
    let _ = settings::write_private_atomic(&recovery_failed_marker_path(install), b"failed\n");
    if let Some(stage) = stage_failed_marker_path(install) {
        let _ = settings::write_private_atomic(&stage, b"failed\n");
    }
}

fn failure_marker_present(config: &Path, install: &Install) -> Result<bool, StandaloneError> {
    if fail_marker_present(config)? || private_marker_present(&recovery_failed_marker_path(install))? {
        return Ok(true);
    }
    if let Some(stage) = stage_failed_marker_path(install)
        && private_marker_present(&stage)?
    {
        return Ok(true);
    }
    Ok(false)
}

fn clear_failure_markers(config: &Path, install: Option<&Install>) {
    let _ = fs::remove_file(fail_marker_path(config));
    if let Some(install) = install {
        let _ = fs::remove_file(recovery_failed_marker_path(install));
        if let Some(stage) = stage_failed_marker_path(install) {
            let _ = fs::remove_file(stage);
        }
    }
}

fn remove_journal(config: &Path) -> Result<(), StandaloneError> {
    match fs::remove_file(journal_path(config)) {
        Ok(()) => {
            sync_dir(config);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

pub(crate) fn update_installed_outcome(version: &str) -> restore::MaintenanceOutcome {
    restore::MaintenanceOutcome {
        key: "update_installed".to_owned(),
        message: format!("CV has been updated to {version}."),
    }
}

pub(crate) fn update_failed_outcome() -> restore::MaintenanceOutcome {
    restore::MaintenanceOutcome {
        key: "update_failed".to_owned(),
        message: "The CV update did not finish. The previous version remains available.".to_owned(),
    }
}

pub(crate) fn update_recovered_outcome() -> restore::MaintenanceOutcome {
    restore::MaintenanceOutcome {
        key: "update_recovered".to_owned(),
        message: "CV was restored to the previous version after a failed update. The failed update data and executable were kept in private recovery storage."
            .to_owned(),
    }
}

fn record_failed_outcome(config: &Path) {
    if config.is_dir() {
        let _ = restore::store_maintenance_outcome(config, &update_failed_outcome());
    }
}

pub(crate) fn store_failed_outcome(config: &Path) {
    record_failed_outcome(config);
}

pub(crate) fn recovery_snapshot_path(install: &Install) -> PathBuf {
    install
        .backups
        .join("update")
        .join(&install.stage.id)
        .join("database.sqlite")
}

pub(crate) fn recovery_profiles_dir(install: &Install) -> PathBuf {
    install.backups.join("update").join(&install.stage.id).join("profiles")
}

fn verify_recovery_artifacts(paths: &Paths, install: &Install) -> Result<PathBuf, StandaloneError> {
    validate_install_paths(paths, install)?;
    let root = paths.backups.join("update");
    let dir = root.join(&install.stage.id);
    let checked_dir = storage::checked(&dir).map_err(|_| StandaloneError::BootFailed)?;
    if checked_dir != dir {
        return Err(StandaloneError::BootFailed);
    }
    private_dir(&dir)?;
    let snapshot = recovery_snapshot_path(install);
    let checked_snapshot = storage::checked(&snapshot).map_err(|_| StandaloneError::BootFailed)?;
    if checked_snapshot != snapshot {
        return Err(StandaloneError::BootFailed);
    }
    let metadata = private_regular(&snapshot)?;
    if metadata.len() == 0 {
        return Err(StandaloneError::BootFailed);
    }
    if !same_device(&snapshot, &install.executable)? {
        return Err(StandaloneError::BootFailed);
    }
    database::verify_recovery_database(&snapshot).map_err(|_| StandaloneError::BootFailed)?;
    let profiles = recovery_profiles_dir(install);
    if fs::symlink_metadata(&profiles).is_ok() {
        let checked_profiles = storage::checked(&profiles).map_err(|_| StandaloneError::BootFailed)?;
        if checked_profiles != profiles {
            return Err(StandaloneError::BootFailed);
        }
        private_dir(&profiles)?;
        for entry in fs::read_dir(&profiles).map_err(StandaloneError::Io)? {
            let entry = entry.map_err(StandaloneError::Io)?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| StandaloneError::BootFailed)?;
            if !valid_profile_name(&name) {
                return Err(StandaloneError::BootFailed);
            }
            let path = entry.path();
            let checked = storage::checked(&path).map_err(|_| StandaloneError::BootFailed)?;
            if checked != path {
                return Err(StandaloneError::BootFailed);
            }
            private_regular(&path)?;
        }
    }
    Ok(snapshot)
}

fn valid_profile_name(name: &str) -> bool {
    let Some(stem) = name
        .strip_prefix("profile-")
        .and_then(|rest| rest.strip_suffix(".json"))
    else {
        return false;
    };
    !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit())
}

fn stage_dir(install: &Install) -> Result<PathBuf, StandaloneError> {
    let dir = install
        .executable
        .parent()
        .ok_or(StandaloneError::BootFailed)?
        .join(format!(".cv-update-{}", install.stage.id));
    let checked = storage::checked(&dir).map_err(|_| StandaloneError::BootFailed)?;
    if checked != dir {
        return Err(StandaloneError::BootFailed);
    }
    private_dir(&dir)?;
    let install_parent = install.executable.parent().ok_or(StandaloneError::BootFailed)?;
    if !same_device(&dir, install_parent)? {
        return Err(StandaloneError::BootFailed);
    }
    Ok(dir)
}

fn previous_path(install: &Install) -> Result<PathBuf, StandaloneError> {
    Ok(stage_dir(install)?.join("previous"))
}

fn copy_private_executable(source: &Path, destination: &Path, expected_digest: &str) -> Result<(), StandaloneError> {
    let checked_source = storage::checked(source).map_err(|_| StandaloneError::BootFailed)?;
    if checked_source != source {
        return Err(StandaloneError::BootFailed);
    }
    let source_meta = private_or_executable_regular(source)?;
    let source_len = source_meta.len();
    if sha256_hex(source)? != expected_digest {
        return Err(StandaloneError::BootFailed);
    }
    let parent = destination.parent().ok_or(StandaloneError::BootFailed)?;
    let free = restore::free_bytes(parent)?;
    if free < source_len.saturating_add(64 * 1024) {
        return Err(StandaloneError::BootFailed);
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o700);
    }
    let mut output = options.open(destination).map_err(StandaloneError::Io)?;
    let copied = (|| -> io::Result<u64> {
        let mut input = File::open(source)?;
        let copied = io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        Ok(copied)
    })();
    let copied = match copied {
        Ok(copied) => copied,
        Err(error) => {
            drop(output);
            let _ = fs::remove_file(destination);
            return Err(StandaloneError::Io(error));
        }
    };
    drop(output);
    if copied != source_len {
        let _ = fs::remove_file(destination);
        return Err(StandaloneError::BootFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(error) = fs::set_permissions(destination, fs::Permissions::from_mode(0o700)) {
            let _ = fs::remove_file(destination);
            return Err(StandaloneError::Io(error));
        }
    }
    let meta = private_regular(destination)?;
    if meta.len() != source_len || sha256_hex(destination)? != expected_digest {
        let _ = fs::remove_file(destination);
        return Err(StandaloneError::BootFailed);
    }
    if !same_device(source, destination)? {
        let _ = fs::remove_file(destination);
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

fn private_or_executable_regular(path: &Path) -> Result<fs::Metadata, StandaloneError> {
    let metadata = fs::symlink_metadata(path).map_err(StandaloneError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StandaloneError::BootFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.uid() != current_uid()
            || metadata.nlink() != 1
            || metadata.permissions().mode() & 0o111 == 0
            || metadata.permissions().mode() & 0o022 != 0
        {
            return Err(StandaloneError::BootFailed);
        }
    }
    Ok(metadata)
}

fn validate_current_identity(paths: &Paths, install: &Install) -> Result<String, StandaloneError> {
    let pid = std::process::id();
    let started = supervisor::process_started(pid);
    if started == 0
        || install.owner_pid != pid
        || install.owner_started != started
        || install.database != paths.database
        || install.backups != paths.backups
    {
        return Err(StandaloneError::BootFailed);
    }
    let current = std::env::current_exe().map_err(StandaloneError::Io)?;
    let current = storage::checked(&current).map_err(|_| StandaloneError::BootFailed)?;
    let installed = storage::checked(&install.executable).map_err(|_| StandaloneError::BootFailed)?;
    if current != installed || installed != install.executable {
        return Err(StandaloneError::BootFailed);
    }
    private_or_executable_regular(&installed)?;
    sha256_hex(&installed)
}

fn random_attempt_id(stage_id: &str) -> Result<String, StandaloneError> {
    loop {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| StandaloneError::BootFailed)?;
        let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        if id != stage_id && valid_id(&id) {
            return Ok(id);
        }
    }
}

fn stage_for_install(paths: &Paths, install: &Install, target: Target) -> Result<PathBuf, StandaloneError> {
    validate_install_paths(paths, install)?;
    let settings = settings::Settings::load(&paths.config).map_err(|_| StandaloneError::BootFailed)?;
    if settings
        .paths
        .database
        .as_ref()
        .is_some_and(|path| path != &paths.database)
        || settings
            .paths
            .backups
            .as_ref()
            .is_some_and(|path| path != &paths.backups)
    {
        return Err(StandaloneError::BootFailed);
    }
    let installation_id = settings::installation_id(&paths.config).map_err(|_| StandaloneError::BootFailed)?;
    if installation_id != install.installation_id {
        return Err(StandaloneError::BootFailed);
    }
    let state = super::server::read_enrolling(&paths.config)?;
    if state.is_some() {
        return Err(StandaloneError::BootFailed);
    }
    let owner = super::server::read_owner(&paths.config)?;
    if owner.is_none_or(|owner| owner.installation_id != installation_id) {
        return Err(StandaloneError::BootFailed);
    }
    if !update_download::valid_id(&install.stage.id)
        || install.stage.asset != target.asset_name()
        || install.owner_pid == 0
        || install.owner_started == 0
        || install.database != paths.database
        || install.backups != paths.backups
    {
        return Err(StandaloneError::BootFailed);
    }
    let state = updates::load_state(&paths.config);
    if !matches!(&state.phase, Phase::Ready(stage) if stage == &install.stage) {
        return Err(StandaloneError::BootFailed);
    }
    let candidate = update_download::verify_staged(&install.executable, target, &install.stage)
        .map_err(|_| StandaloneError::BootFailed)?;
    Ok(candidate)
}

fn same_binary(first: &Path, second: &Path) -> bool {
    match (sha256_hex(first), sha256_hex(second)) {
        (Ok(first), Ok(second)) => first == second,
        _ => false,
    }
}

fn install_command(executable: &Path, attempt: Option<&str>) -> Command {
    let mut command = Command::new(executable);
    command.env_clear();
    for (key, value) in child::server_launcher_env() {
        command.env(key, value);
    }
    for key in SERVER_SETTINGS_ENV {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if let Some(attempt) = attempt {
        command.env(ATTEMPT_ENV, attempt);
    } else {
        command.env_remove(ATTEMPT_ENV);
    }
    #[cfg(debug_assertions)]
    if let Some(value) = std::env::var_os("CV_DEBUG_SERVER_UPDATE_BOUNDARY") {
        command.env("CV_DEBUG_SERVER_UPDATE_BOUNDARY", value);
    }
    #[cfg(debug_assertions)]
    if let Some(value) = std::env::var_os(RECOVERY_DEBUG_ENV) {
        command.env(RECOVERY_DEBUG_ENV, value);
    }
    command.arg("--server");
    command.current_dir(std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
    command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    command
}

fn exec_replacement(executable: &Path, attempt: Option<&str>) -> Result<(), StandaloneError> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        let error = install_command(executable, attempt).exec();
        Err(StandaloneError::Io(error))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (executable, attempt);
        Err(StandaloneError::BootFailed)
    }
}

fn verify_previous_copy(install: &Install, previous_digest: &str) -> Result<PathBuf, StandaloneError> {
    let previous = previous_path(install)?;
    let checked = storage::checked(&previous).map_err(|_| StandaloneError::BootFailed)?;
    if checked != previous {
        return Err(StandaloneError::BootFailed);
    }
    let meta = private_regular(&previous)?;
    if meta.len() == 0 || sha256_hex(&previous)? != previous_digest {
        return Err(StandaloneError::BootFailed);
    }
    if !same_device(&previous, &install.executable)? {
        return Err(StandaloneError::BootFailed);
    }
    Ok(previous)
}

fn verify_boot_recovery(paths: &Paths, journal: &ServerUpdateJournal) -> Result<PathBuf, StandaloneError> {
    let snapshot = verify_recovery_artifacts(paths, &journal.install)?;
    if !same_device(&snapshot, &journal.install.executable)? {
        return Err(StandaloneError::BootFailed);
    }
    verify_previous_copy(&journal.install, &journal.previous_digest)?;
    Ok(snapshot)
}

fn restore_previous(paths: &Paths, install: &Install, previous_digest: &str) -> Result<(), StandaloneError> {
    validate_install_paths(paths, install)?;
    let installed = storage::checked(&install.executable).map_err(|_| StandaloneError::BootFailed)?;
    if installed != install.executable {
        return Err(StandaloneError::BootFailed);
    }
    let current_digest = sha256_hex(&install.executable)?;
    if current_digest == previous_digest {
        return Ok(());
    }
    let previous = verify_previous_copy(install, previous_digest)?;
    let dir = stage_dir(install)?;
    let staged = dir.join(format!(".restore-{}", std::process::id()));
    let _ = fs::remove_file(&staged);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o700);
    }
    let mut output = options.open(&staged).map_err(StandaloneError::Io)?;
    let result = (|| -> Result<(), StandaloneError> {
        let mut input = File::open(&previous).map_err(StandaloneError::Io)?;
        io::copy(&mut input, &mut output).map_err(StandaloneError::Io)?;
        output.sync_all().map_err(StandaloneError::Io)?;
        drop(output);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o700)).map_err(StandaloneError::Io)?;
        }
        private_regular(&staged)?;
        if sha256_hex(&staged)? != previous_digest {
            return Err(StandaloneError::BootFailed);
        }
        if sha256_hex(&install.executable)? == previous_digest {
            return Ok(());
        }
        fs::rename(&staged, &install.executable).map_err(StandaloneError::Io)?;
        sync_dir(install.executable.parent().ok_or(StandaloneError::BootFailed)?);
        sync_dir(&dir);
        if sha256_hex(&install.executable)? != previous_digest {
            return Err(StandaloneError::BootFailed);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

fn cleanup_attempt(paths: &Paths, install: &Install) {
    let _ = update_install::cleanup_server(paths, install);
}

pub(crate) fn recovery_save(
    paths: &Paths,
    install: &Install,
    http_config: &child::ChildConfig,
) -> Result<PathBuf, StandaloneError> {
    let env = http_config.overrides.iter().cloned().collect();
    let app = crate::configure()
        .replace_env(env)
        .with_env("APP_BASE_PATH", http_config.runtime.to_string_lossy().into_owned())
        .create();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| StandaloneError::BootFailed)?;
    let paths = paths.clone();
    let id = install.stage.id.clone();
    runtime.block_on(app.scope(async move || update_install::save_recovery(&paths, &id).await))
}

fn commit_replaced(
    paths: &Paths,
    install: &Install,
    journal: &mut ServerUpdateJournal,
    previous_digest: &str,
    save: &mut dyn FnMut(&ServerUpdateJournal) -> Result<(), StandaloneError>,
) -> Result<(), StandaloneError> {
    journal.step = ServerUpdateStep::Replaced;
    match save(journal) {
        Ok(()) => {
            debug_boundary_pause(ServerUpdateStep::Replaced);
            Ok(())
        }
        Err(error) => match restore_previous(paths, install, previous_digest) {
            Ok(()) => {
                if sha256_hex(&install.executable).ok().as_deref() != Some(previous_digest) {
                    return Err(StandaloneError::BootFailed);
                }
                if remove_journal(&paths.config).is_err() {
                    // Cannot leave cleanup orphaned from a still-present
                    // Prepared journal; fail closed and preserve evidence.
                    return Err(StandaloneError::BootFailed);
                }
                cleanup_attempt(paths, install);
                Err(error)
            }
            Err(_) => {
                // Restore failed while the candidate may remain installed.
                // Persist Failed or fallback fail markers so the next boot
                // cannot auto-resume the failed candidate; preserve journal,
                // previous copy and recovery for CLI recovery.
                journal.step = ServerUpdateStep::Failed;
                let saved = journal.save(&paths.config).is_ok();
                if !saved {
                    write_failure_markers(&paths.config, install, &journal.attempt);
                }
                Err(StandaloneError::BootFailed)
            }
        },
    }
}

/// Install a verified staged Linux server release in place and hand off to
/// the exact installed executable with `exec` in the same process.
pub fn install(
    paths: &Paths,
    install: &Install,
    http_config: &child::ChildConfig,
) -> Result<ServerInstallOutcome, StandaloneError> {
    let target = Target::current().ok_or(StandaloneError::BootFailed)?;
    if target.is_mac() {
        return Err(StandaloneError::BootFailed);
    }
    if ServerUpdateJournal::load_strict(&paths.config)?.is_some() || fail_marker_present(&paths.config)? {
        return Err(StandaloneError::BootFailed);
    }
    if restore::journal_present(&paths.config) {
        return Err(StandaloneError::BootFailed);
    }
    match MaintenanceLock::read_operation_marker(&paths.config) {
        Ok(Some(MaintenanceOperation::Update)) | Ok(None) => {}
        _ => return Err(StandaloneError::BootFailed),
    }
    let candidate = stage_for_install(paths, install, target)?;
    let candidate_digest = hex_bytes(&install.stage.sha256);
    let current_digest = validate_current_identity(paths, install)?;
    if current_digest == candidate_digest {
        return Err(StandaloneError::BootFailed);
    }
    if let Err(error) = recovery_save(paths, install, http_config) {
        cleanup_attempt(paths, install);
        return Err(error);
    }
    let prepared = (|| -> Result<(PathBuf, PathBuf, PathBuf), StandaloneError> {
        let snapshot = verify_recovery_artifacts(paths, install)?;
        let dir = stage_dir(install)?;
        if !same_device(&snapshot, &dir)? {
            return Err(StandaloneError::BootFailed);
        }
        let free = restore::free_bytes(&dir)?;
        let candidate_len = fs::symlink_metadata(&candidate).map_err(StandaloneError::Io)?.len();
        let install_len = fs::symlink_metadata(&install.executable)
            .map_err(StandaloneError::Io)?
            .len();
        if free < install_len.saturating_add(candidate_len).saturating_add(64 * 1024) {
            return Err(StandaloneError::BootFailed);
        }
        let previous = dir.join("previous");
        let candidate_copy = dir.join("candidate");
        if fs::symlink_metadata(&previous).is_ok() || fs::symlink_metadata(&candidate_copy).is_ok() {
            return Err(StandaloneError::BootFailed);
        }
        copy_private_executable(&install.executable, &previous, &current_digest)?;
        if sha256_hex(&install.executable)? != current_digest {
            return Err(StandaloneError::BootFailed);
        }
        copy_private_executable(&candidate, &candidate_copy, &candidate_digest)?;
        if !same_binary(&candidate, &candidate_copy) {
            return Err(StandaloneError::BootFailed);
        }
        sync_dir(&dir);
        Ok((previous, candidate_copy, snapshot))
    })();
    let (_previous, candidate_copy, _snapshot) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            cleanup_attempt(paths, install);
            return Err(error);
        }
    };
    let attempt = random_attempt_id(&install.stage.id)?;
    let mut journal = ServerUpdateJournal {
        version: JOURNAL_VERSION,
        install: install.clone(),
        previous_digest: current_digest.clone(),
        candidate_digest: candidate_digest.clone(),
        step: ServerUpdateStep::Prepared,
        attempt: attempt.clone(),
    };
    if let Err(error) = journal.save(&paths.config) {
        cleanup_attempt(paths, install);
        return Err(error);
    }
    clear_resume(&paths.config);
    debug_boundary_pause(ServerUpdateStep::Prepared);
    // Recheck the installed file immediately before the atomic rename.
    let rechecked = match sha256_hex(&install.executable) {
        Ok(digest) => digest,
        Err(error) => {
            let _ = remove_journal(&paths.config);
            cleanup_attempt(paths, install);
            return Err(error);
        }
    };
    if rechecked != current_digest {
        let _ = remove_journal(&paths.config);
        cleanup_attempt(paths, install);
        return Err(StandaloneError::BootFailed);
    }
    if let Err(error) = fs::rename(&candidate_copy, &install.executable) {
        let _ = remove_journal(&paths.config);
        cleanup_attempt(paths, install);
        return Err(StandaloneError::Io(error));
    }
    sync_dir(install.executable.parent().ok_or(StandaloneError::BootFailed)?);
    if let Ok(dir) = stage_dir(install) {
        sync_dir(&dir);
    }
    {
        let mut save = |journal: &ServerUpdateJournal| journal.save(&paths.config);
        commit_replaced(paths, install, &mut journal, &current_digest, &mut save)?;
    }
    // After Replaced only a successful exec continues. Any returned error
    // attempts a verified local restore before recording failure.
    if let Err(error) = exec_replacement(&install.executable, Some(&attempt)) {
        let restored = restore_previous(paths, install, &current_digest).is_ok();
        journal.step = ServerUpdateStep::Failed;
        let _ = journal.save(&paths.config);
        if restored {
            return Err(error);
        }
        record_failed_outcome(&paths.config);
        return Err(StandaloneError::BootFailed);
    }
    Ok(ServerInstallOutcome::ExecInstalled)
}

fn digest_of(path: &Path) -> Result<String, StandaloneError> {
    let current = std::env::current_exe().map_err(StandaloneError::Io)?;
    let current = storage::checked(&current).map_err(|_| StandaloneError::BootFailed)?;
    let installed = storage::checked(path).map_err(|_| StandaloneError::BootFailed)?;
    if current != installed {
        return Err(StandaloneError::BootFailed);
    }
    private_or_executable_regular(&installed)?;
    sha256_hex(&installed)
}

fn verify_boot_basics(config: &Path, journal: &ServerUpdateJournal) -> Result<(Paths, String), StandaloneError> {
    if settings::installation_state(config).map_err(|_| StandaloneError::BootFailed)?
        != settings::InstallationState::Ready
    {
        return Err(StandaloneError::BootFailed);
    }
    let paths = validate_install_against_config(config, &journal.install)?;
    let installation_id = settings::installation_id(config).map_err(|_| StandaloneError::BootFailed)?;
    if installation_id != journal.install.installation_id {
        return Err(StandaloneError::BootFailed);
    }
    let owner = super::server::read_owner(config)?;
    if owner.is_none_or(|owner| owner.installation_id != installation_id) {
        return Err(StandaloneError::BootFailed);
    }
    let current = digest_of(&journal.install.executable)?;
    Ok((paths, current))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerationRecord {
    version: u32,
    generation: String,
    owner_pid: u32,
    owner_started: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChildRecord {
    role: String,
    pid: u32,
    started: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PidsRecord {
    version: u32,
    generation: String,
    owner_pid: u32,
    owner_started: u64,
    children: Vec<ChildRecord>,
}

/// Drop a stale active-generation descriptor only after positively proving
/// its owner and recorded role children are gone; any live or unreadable
/// ownership evidence refuses the boot before any new service starts.
fn ensure_clean_generation_state(config: &Path) -> Result<(), StandaloneError> {
    let active_path = config.join(super::control::ACTIVE_GENERATION_FILE);
    match fs::symlink_metadata(&active_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 256 {
                return Err(StandaloneError::BootFailed);
            }
            let generation = fs::read_to_string(&active_path)
                .map_err(|_| StandaloneError::BootFailed)?
                .trim()
                .to_owned();
            if !super::control::valid_generation_id(&generation) {
                return Err(StandaloneError::BootFailed);
            }
            let gen_dir = config.join(super::control::GENERATIONS_DIR).join(&generation);
            let gen_meta = fs::symlink_metadata(&gen_dir).map_err(|_| StandaloneError::BootFailed)?;
            if gen_meta.file_type().is_symlink() || !gen_meta.is_dir() {
                return Err(StandaloneError::BootFailed);
            }
            let marker_text = fs::read_to_string(gen_dir.join(super::control::GENERATION_FILE))
                .map_err(|_| StandaloneError::BootFailed)?;
            let marker: GenerationRecord =
                serde_json::from_str(&marker_text).map_err(|_| StandaloneError::BootFailed)?;
            if marker.version != 1
                || marker.generation != generation
                || marker.owner_pid == 0
                || marker.owner_started == 0
            {
                return Err(StandaloneError::BootFailed);
            }
            let pids_path = gen_dir.join(super::control::PIDS_FILE);
            let pids_text = fs::read_to_string(&pids_path).map_err(|_| StandaloneError::BootFailed)?;
            let pids: PidsRecord = serde_json::from_str(&pids_text).map_err(|_| StandaloneError::BootFailed)?;
            if pids.version != 1
                || pids.generation != generation
                || pids.owner_pid != marker.owner_pid
                || pids.owner_started != marker.owner_started
                || pids
                    .children
                    .iter()
                    .any(|child| child.role.is_empty() || child.pid == 0 || child.started == 0)
            {
                return Err(StandaloneError::BootFailed);
            }
            if supervisor::process_state(marker.owner_pid, marker.owner_started) != ProcessState::Dead
                || pids
                    .children
                    .iter()
                    .any(|child| supervisor::process_state(child.pid, child.started) != ProcessState::Dead)
            {
                return Err(StandaloneError::BootFailed);
            }
            fs::remove_file(&active_path).map_err(StandaloneError::Io)?;
            sync_dir(config);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    supervisor::verify_previous_generation_exited(config, "", std::time::Duration::from_millis(0))
        .map_err(|_| StandaloneError::BootFailed)?;
    cleanup_stale_active_attempt_markers(config)
}

fn cleanup_stale_active_attempt_markers(config: &Path) -> Result<(), StandaloneError> {
    let generations = config.join(super::control::GENERATIONS_DIR);
    let entries = match fs::read_dir(&generations) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    for entry in entries {
        let entry = entry.map_err(StandaloneError::Io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !super::control::valid_generation_id(&name) {
            continue;
        }
        let gen_dir = entry.path();
        let marker = gen_dir.join(super::control::ACTIVE_ATTEMPT_FILE);
        match fs::symlink_metadata(&marker) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(StandaloneError::BootFailed);
                }
                fs::remove_file(&marker).map_err(StandaloneError::Io)?;
                sync_dir(&gen_dir);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StandaloneError::Io(error)),
        }
    }
    Ok(())
}

fn active_attempt_marker_present(config: &Path) -> Result<bool, StandaloneError> {
    let generations = config.join(super::control::GENERATIONS_DIR);
    let metadata = match fs::symlink_metadata(&generations) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StandaloneError::BootFailed);
    }
    let entries = fs::read_dir(&generations).map_err(|_| StandaloneError::BootFailed)?;
    for entry in entries {
        let entry = entry.map_err(|_| StandaloneError::BootFailed)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !super::control::valid_generation_id(&name) {
            continue;
        }
        let generation_meta = fs::symlink_metadata(entry.path()).map_err(|_| StandaloneError::BootFailed)?;
        if generation_meta.file_type().is_symlink() || !generation_meta.is_dir() {
            return Err(StandaloneError::BootFailed);
        }
        let path = entry.path().join(super::control::ACTIVE_ATTEMPT_FILE);
        match fs::symlink_metadata(&path) {
            Ok(marker) => {
                if marker.file_type().is_symlink() || !marker.is_file() {
                    return Err(StandaloneError::BootFailed);
                }
                return Ok(true);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StandaloneError::Io(error)),
        }
    }
    Ok(false)
}

fn prepare_candidate_step(
    config: &Path,
    paths: &Paths,
    journal: &mut ServerUpdateJournal,
) -> Result<(), StandaloneError> {
    let migration = database::migration_required(paths).map_err(|_| StandaloneError::BootFailed)?;
    if migration {
        journal.step = ServerUpdateStep::Migrating;
        journal.save(config)?;
        debug_boundary_pause(ServerUpdateStep::Migrating);
    } else {
        journal.step = ServerUpdateStep::Starting;
        journal.save(config)?;
        clear_resume(config);
        debug_boundary_pause(ServerUpdateStep::Starting);
    }
    Ok(())
}

fn boot_guard(
    config: &Path,
    _cfg: &super::ServerConfig,
    attempt_env: Option<&std::ffi::OsStr>,
) -> Result<BootDecision, StandaloneError> {
    let mut journal = ServerUpdateJournal::load_strict(config)?.ok_or(StandaloneError::BootFailed)?;
    validate_journal(&journal)?;
    let lock = supervisor::acquire_account_lock(config).map_err(|_| StandaloneError::BootFailed)?;
    let result = (|| -> Result<BootDecision, StandaloneError> {
        let (paths, current_digest) = verify_boot_basics(config, &journal)?;
        let installed_is_candidate = current_digest == journal.candidate_digest;
        let installed_is_previous = current_digest == journal.previous_digest;
        if failure_marker_present(config, &journal.install)? {
            return Err(StandaloneError::BootFailed);
        }
        if matches!(
            journal.step,
            ServerUpdateStep::Prepared | ServerUpdateStep::Replaced | ServerUpdateStep::Starting
        ) && active_attempt_marker_present(config)?
        {
            // An active-attempt marker means admission may have happened;
            // never take an automatic rollback across possible writes.
            return Err(StandaloneError::BootFailed);
        }
        ensure_clean_generation_state(config)?;

        if let Some(raw) = attempt_env {
            let attempt = raw.to_str().ok_or(StandaloneError::BootFailed)?;
            if !valid_id(attempt)
                || attempt != journal.attempt
                || std::process::id() != journal.install.owner_pid
                || supervisor::process_started(std::process::id()) != journal.install.owner_started
                || !installed_is_candidate
                || updates::current_version().map(|version| version.to_string()).as_deref()
                    != Some(journal.install.stage.version.as_str())
            {
                return Err(StandaloneError::BootFailed);
            }
            verify_boot_recovery(&paths, &journal)?;
            match journal.step {
                ServerUpdateStep::Prepared | ServerUpdateStep::Replaced => {
                    prepare_candidate_step(config, &paths, &mut journal)?;
                    Ok(BootDecision::RunNormal)
                }
                ServerUpdateStep::Starting => Ok(BootDecision::RunNormal),
                _ => Err(StandaloneError::BootFailed),
            }
        } else {
            // A Supervisor restart has no one-use attempt environment.
            // The recorded installing owner must be positively gone.
            if supervisor::process_state(journal.install.owner_pid, journal.install.owner_started) != ProcessState::Dead
            {
                return Err(StandaloneError::BootFailed);
            }
            match journal.step {
                ServerUpdateStep::Prepared if installed_is_candidate => {
                    verify_boot_recovery(&paths, &journal)?;
                    verify_candidate_version(&journal)?;
                    // Crash after rename before Replaced was recorded.
                    let migration = database::migration_required(&paths).map_err(|_| StandaloneError::BootFailed)?;
                    if migration {
                        journal.step = ServerUpdateStep::Migrating;
                        journal.save(config)?;
                        debug_boundary_pause(ServerUpdateStep::Migrating);
                        Ok(BootDecision::RunNormal)
                    } else {
                        journal.step = ServerUpdateStep::Starting;
                        journal.save(config)?;
                        clear_resume(config);
                        debug_boundary_pause(ServerUpdateStep::Starting);
                        Ok(BootDecision::ExecInstalled)
                    }
                }
                ServerUpdateStep::Prepared => {
                    if !installed_is_previous {
                        return Err(StandaloneError::BootFailed);
                    }
                    verify_boot_recovery(&paths, &journal)?;
                    Ok(BootDecision::RollBackAndExecPrevious)
                }
                ServerUpdateStep::Replaced => {
                    if !installed_is_candidate {
                        return Err(StandaloneError::BootFailed);
                    }
                    verify_boot_recovery(&paths, &journal)?;
                    verify_candidate_version(&journal)?;
                    let migration = database::migration_required(&paths).map_err(|_| StandaloneError::BootFailed)?;
                    if migration {
                        journal.step = ServerUpdateStep::Migrating;
                        journal.save(config)?;
                        debug_boundary_pause(ServerUpdateStep::Migrating);
                        Ok(BootDecision::RunNormal)
                    } else {
                        journal.step = ServerUpdateStep::Starting;
                        journal.save(config)?;
                        clear_resume(config);
                        debug_boundary_pause(ServerUpdateStep::Starting);
                        Ok(BootDecision::ExecInstalled)
                    }
                }
                ServerUpdateStep::Starting => {
                    if !installed_is_candidate {
                        return Err(StandaloneError::BootFailed);
                    }
                    verify_boot_recovery(&paths, &journal)?;
                    verify_candidate_version(&journal)?;
                    if database::migration_required(&paths).map_err(|_| StandaloneError::BootFailed)? {
                        return Err(StandaloneError::BootFailed);
                    }
                    if read_resume(config, &journal.attempt)? {
                        // One resume was already granted; consume the single
                        // rollback decision in the journal before exec.
                        journal.step = ServerUpdateStep::Failed;
                        journal.save(config)?;
                        Ok(BootDecision::RollBackAndExecPrevious)
                    } else {
                        mark_resumed(config, &journal.attempt)?;
                        Ok(BootDecision::RunNormal)
                    }
                }
                ServerUpdateStep::Migrating | ServerUpdateStep::Admitting => Err(StandaloneError::BootFailed),
                ServerUpdateStep::Installed => {
                    if installed_is_candidate {
                        verify_candidate_version(&journal)?;
                        Ok(BootDecision::RunNormal)
                    } else {
                        Err(StandaloneError::BootFailed)
                    }
                }
                ServerUpdateStep::Failed => {
                    if installed_is_previous {
                        Ok(BootDecision::RunNormal)
                    } else {
                        Err(StandaloneError::BootFailed)
                    }
                }
            }
        }
    })();
    drop(lock);
    result
}

fn verify_candidate_version(journal: &ServerUpdateJournal) -> Result<(), StandaloneError> {
    let current = updates::current_version().ok_or(StandaloneError::BootFailed)?;
    if current.to_string() != journal.install.stage.version {
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

/// Inspect the private server-update journal before normal boot. `None`
/// means no journal (ordinary server startup). On refusal the caller exits
/// nonzero without opening the database or replacing anything.
pub fn try_boot(config: &Path, cfg: &super::ServerConfig) -> Option<Result<BootDecision, StandaloneError>> {
    let attempt = std::env::var_os(ATTEMPT_ENV);
    if recovery_journal_present(config) {
        let invalid = load_recovery_journal(config).is_err();
        return Some(Err(if invalid {
            StandaloneError::InvalidServerConfig
        } else {
            StandaloneError::BootFailed
        }));
    }
    if !journal_present(config) {
        if attempt.is_some() {
            record_failed_outcome(config);
            return Some(Err(StandaloneError::BootFailed));
        }
        return None;
    }
    let outcome = boot_guard(config, cfg, attempt.as_deref());
    if outcome.is_err() {
        record_failed_outcome(config);
    }
    Some(outcome)
}

pub(crate) fn apply_boot_decision(config: &Path, decision: BootDecision) -> Result<(), StandaloneError> {
    let _lock = supervisor::acquire_account_lock(config).map_err(|_| StandaloneError::BootFailed)?;
    match decision {
        BootDecision::RunNormal => Ok(()),
        BootDecision::ExecInstalled => {
            let Some(journal) = ServerUpdateJournal::load_strict(config)? else {
                return Err(StandaloneError::BootFailed);
            };
            if let Err(_error) = exec_replacement(&journal.install.executable, None) {
                rollback_and_exec(config, &journal)
            } else {
                Ok(())
            }
        }
        BootDecision::RollBackAndExecPrevious => {
            let Some(journal) = ServerUpdateJournal::load_strict(config)? else {
                return Err(StandaloneError::BootFailed);
            };
            rollback_and_exec(config, &journal)
        }
    }
}

fn rollback_and_exec(config: &Path, journal: &ServerUpdateJournal) -> Result<(), StandaloneError> {
    let running = std::env::current_exe().map_err(StandaloneError::Io)?;
    recover_automatic_locked(config, &running)?;
    if sha256_hex(&journal.install.executable)? != journal.previous_digest {
        return Err(StandaloneError::BootFailed);
    }
    exec_replacement(&journal.install.executable, None)
}

pub(crate) fn record_migrating(config: &Path) -> Result<(), StandaloneError> {
    let Some(mut journal) = ServerUpdateJournal::load_strict(config)? else {
        return Ok(());
    };
    if matches!(
        journal.step,
        ServerUpdateStep::Prepared
            | ServerUpdateStep::Replaced
            | ServerUpdateStep::Starting
            | ServerUpdateStep::Migrating
    ) {
        journal.step = ServerUpdateStep::Migrating;
        journal.save(config)?;
    }
    Ok(())
}

pub(crate) fn record_admitting(config: &Path) -> Result<(), StandaloneError> {
    let Some(mut journal) = ServerUpdateJournal::load_strict(config)? else {
        return Ok(());
    };
    match journal.step {
        ServerUpdateStep::Prepared
        | ServerUpdateStep::Replaced
        | ServerUpdateStep::Starting
        | ServerUpdateStep::Migrating => {
            journal.step = ServerUpdateStep::Admitting;
            journal.save(config)?;
            debug_boundary_pause(ServerUpdateStep::Admitting);
        }
        ServerUpdateStep::Admitting | ServerUpdateStep::Installed | ServerUpdateStep::Failed => {}
    }
    Ok(())
}

pub(crate) fn mark_installed(config: &Path) -> Result<(), StandaloneError> {
    let Some(mut journal) = ServerUpdateJournal::load_strict(config)? else {
        return Ok(());
    };
    if journal.step == ServerUpdateStep::Admitting {
        journal.step = ServerUpdateStep::Installed;
        journal.save(config)?;
    }
    Ok(())
}

fn installed_matches(paths: &Paths, journal: &ServerUpdateJournal) -> Result<bool, StandaloneError> {
    let _ = paths;
    let installed = storage::checked(&journal.install.executable).map_err(|_| StandaloneError::BootFailed)?;
    let digest = sha256_hex(&installed)?;
    Ok(digest == journal.candidate_digest
        && updates::current_version().map(|version| version.to_string()).as_deref()
            == Some(journal.install.stage.version.as_str()))
}

fn save_installed_state(paths: &Paths, journal: &ServerUpdateJournal) -> Result<(), StandaloneError> {
    let mut state = updates::load_state(&paths.config);
    state.phase = Phase::Installed {
        id: journal.install.stage.id.clone(),
        version: journal.install.stage.version.clone(),
    };
    state.notice = None;
    state.cleanup = None;
    updates::save_state(&paths.config, &state).map_err(StandaloneError::Io)
}

fn save_failed_state(paths: &Paths, journal: &ServerUpdateJournal) -> Result<(), StandaloneError> {
    let mut state = updates::load_state(&paths.config);
    state.phase = Phase::Failed(updates::Failure::Install);
    state.cleanup = None;
    let _ = journal;
    updates::save_state(&paths.config, &state).map_err(StandaloneError::Io)
}

/// Finalize a verified server update after the new generation has passed
/// proof, worker, recovery and admission checks. Cleanup happens first;
/// the sanitized outcome and journal clear are persisted only after safe
/// cleanup succeeds.
pub(crate) fn complete(paths: &Paths) -> Result<(), StandaloneError> {
    let Some(journal) = ServerUpdateJournal::load_strict(&paths.config)? else {
        clear_resume(&paths.config);
        return Ok(());
    };
    match journal.step {
        ServerUpdateStep::Installed => {
            if !installed_matches(paths, &journal)? {
                return Err(StandaloneError::BootFailed);
            }
            update_install::cleanup_server(paths, &journal.install).map_err(StandaloneError::Io)?;
            save_installed_state(paths, &journal)?;
            restore::store_maintenance_outcome(
                &paths.config,
                &update_installed_outcome(&journal.install.stage.version),
            )?;
            remove_journal(&paths.config)?;
            clear_resume(&paths.config);
            clear_failure_markers(&paths.config, Some(&journal.install));
            MaintenanceLock::clear_marker_if(&paths.config, MaintenanceOperation::Update);
            Ok(())
        }
        ServerUpdateStep::Failed => {
            let installed = storage::checked(&journal.install.executable).map_err(|_| StandaloneError::BootFailed)?;
            if sha256_hex(&installed)? != journal.previous_digest {
                return Err(StandaloneError::BootFailed);
            }
            update_install::cleanup_server(paths, &journal.install).map_err(StandaloneError::Io)?;
            save_failed_state(paths, &journal)?;
            restore::store_maintenance_outcome(&paths.config, &update_failed_outcome())?;
            remove_journal(&paths.config)?;
            clear_resume(&paths.config);
            clear_failure_markers(&paths.config, Some(&journal.install));
            MaintenanceLock::clear_marker_if(&paths.config, MaintenanceOperation::Update);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Settle a failed pre-replacement/exec install in the still-running old
/// supervisor. Returns Err when the installed path still holds the failed
/// candidate (no automatic resume allowed).
pub(crate) fn settle_failed_install(paths: &Paths) -> Result<(), StandaloneError> {
    let Some(journal) = ServerUpdateJournal::load_strict(&paths.config)? else {
        return Ok(());
    };
    if journal.step != ServerUpdateStep::Failed {
        // An unresolved Prepared/Replaced/... journal after install returned
        // an error may still name the failed candidate at the installed path;
        // fail closed and preserve every recovery file for CLI recovery.
        return Err(StandaloneError::BootFailed);
    }
    let installed = storage::checked(&journal.install.executable).map_err(|_| StandaloneError::BootFailed)?;
    if sha256_hex(&installed)? != journal.previous_digest {
        return Err(StandaloneError::BootFailed);
    }
    update_install::cleanup_server(paths, &journal.install).map_err(StandaloneError::Io)?;
    save_failed_state(paths, &journal)?;
    restore::store_maintenance_outcome(&paths.config, &update_failed_outcome())?;
    remove_journal(&paths.config)?;
    clear_resume(&paths.config);
    MaintenanceLock::clear_marker_if(&paths.config, MaintenanceOperation::Update);
    Ok(())
}

// ---- offline and verified automatic recovery ----

fn recovery_step_pause(step: ServerRecoveryStep) {
    #[cfg(debug_assertions)]
    if std::env::var(RECOVERY_DEBUG_ENV).ok().as_deref() == Some(step.name()) {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = step;
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn optional_metadata(path: &Path) -> Result<Option<fs::Metadata>, StandaloneError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(StandaloneError::BootFailed);
            }
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

fn owned_regular(path: &Path) -> Result<fs::Metadata, StandaloneError> {
    let metadata = optional_metadata(path)?.ok_or(StandaloneError::BootFailed)?;
    if !metadata.is_file() {
        return Err(StandaloneError::BootFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != current_uid() || metadata.nlink() != 1 {
            return Err(StandaloneError::BootFailed);
        }
    }
    Ok(metadata)
}

fn validate_live_database(paths: &Paths) -> Result<(), StandaloneError> {
    owned_regular(&paths.database)?;
    for suffix in [WAL_SUFFIX, SHM_SUFFIX, JOURNAL_SUFFIX] {
        let sidecar = sidecar(&paths.database, suffix);
        if let Some(metadata) = optional_metadata(&sidecar)? {
            if !metadata.is_file() {
                return Err(StandaloneError::BootFailed);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if metadata.uid() != current_uid() || metadata.nlink() != 1 {
                    return Err(StandaloneError::BootFailed);
                }
            }
        }
    }
    Ok(())
}

fn writable_private_dir(path: &Path) -> Result<(), StandaloneError> {
    let metadata = fs::symlink_metadata(path).map_err(StandaloneError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StandaloneError::BootFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.uid() != current_uid() || metadata.permissions().mode() & 0o200 == 0 {
            return Err(StandaloneError::BootFailed);
        }
    }
    Ok(())
}

fn recovery_root(paths: &Paths, install: &Install) -> PathBuf {
    paths.backups.join("update").join(&install.stage.id).join("recovery")
}

fn evidence_dir(paths: &Paths, install: &Install, evidence_id: &str) -> PathBuf {
    recovery_root(paths, install).join(evidence_id)
}

fn create_evidence_dir(paths: &Paths, install: &Install, evidence_id: &str) -> Result<PathBuf, StandaloneError> {
    if !valid_id(evidence_id) {
        return Err(StandaloneError::BootFailed);
    }
    let recovery_parent = paths.backups.join("update").join(&install.stage.id);
    let checked = storage::checked(&recovery_parent).map_err(|_| StandaloneError::BootFailed)?;
    if checked != recovery_parent {
        return Err(StandaloneError::BootFailed);
    }
    private_dir(&recovery_parent)?;
    writable_private_dir(&recovery_parent)?;
    let root = recovery_root(paths, install);
    match fs::symlink_metadata(&root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(StandaloneError::BootFailed);
            }
            private_dir(&root)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&root).map_err(StandaloneError::Io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).map_err(StandaloneError::Io)?;
            }
            private_dir(&root)?;
        }
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    if !same_device(&root, paths.database.parent().unwrap_or(&paths.data))?
        || !same_device(&root, install.executable.parent().ok_or(StandaloneError::BootFailed)?)?
    {
        return Err(StandaloneError::BootFailed);
    }
    let dir = root.join(evidence_id);
    match fs::symlink_metadata(&dir) {
        Ok(_) => return Err(StandaloneError::BootFailed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    fs::create_dir(&dir).map_err(StandaloneError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(StandaloneError::Io)?;
    }
    private_dir(&dir)?;
    sync_dir(&root);
    Ok(dir)
}

fn remove_evidence_dir(paths: &Paths, install: &Install, evidence_id: &str) {
    let dir = evidence_dir(paths, install, evidence_id);
    let _ = fs::remove_dir_all(&dir);
    if let Some(parent) = dir.parent() {
        let _ = fs::remove_dir(parent);
    }
}

fn verify_private_digest(path: &Path, expected: &str) -> Result<(), StandaloneError> {
    let metadata = private_regular(path)?;
    if metadata.len() == 0 || sha256_hex(path)? != expected {
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

fn copy_private_database(source: &Path, destination: &Path, expected_digest: &str) -> Result<(), StandaloneError> {
    if fs::symlink_metadata(destination).is_ok() {
        return Err(StandaloneError::BootFailed);
    }
    let source_meta = private_regular(source)?;
    if source_meta.len() == 0 {
        return Err(StandaloneError::BootFailed);
    }
    let parent = destination.parent().ok_or(StandaloneError::BootFailed)?;
    if !same_device(source, parent)? {
        return Err(StandaloneError::BootFailed);
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut output = options.open(destination).map_err(StandaloneError::Io)?;
    let copied = (|| -> io::Result<u64> {
        let mut input = File::open(source)?;
        let copied = io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        Ok(copied)
    })();
    let copied = match copied {
        Ok(copied) => copied,
        Err(error) => {
            drop(output);
            let _ = fs::remove_file(destination);
            return Err(StandaloneError::Io(error));
        }
    };
    drop(output);
    if copied != source_meta.len() {
        let _ = fs::remove_file(destination);
        return Err(StandaloneError::BootFailed);
    }
    let result = (|| -> Result<(), StandaloneError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(destination, fs::Permissions::from_mode(0o600)).map_err(StandaloneError::Io)?;
        }
        verify_private_digest(destination, expected_digest)?;
        database::verify_recovery_database(destination)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(destination);
    }
    result
}

fn load_recovery_state(config: &Path, running: &Path, mode: RecoveryMode) -> Result<RecoveryState, StandaloneError> {
    if settings::installation_state(config).map_err(|_| StandaloneError::BootFailed)?
        != settings::InstallationState::Ready
    {
        return Err(StandaloneError::BootFailed);
    }
    if restore::journal_present(config) {
        return Err(StandaloneError::BootFailed);
    }
    let server_journal = ServerUpdateJournal::load_strict(config)?;
    let recovery_journal = load_recovery_journal(config)?;
    if server_journal.is_none() && recovery_journal.is_none() {
        return Err(StandaloneError::BootFailed);
    }
    if let (Some(server), Some(recovery)) = (&server_journal, &recovery_journal)
        && (recovery.attempt != server.attempt
            || recovery.install != server.install
            || recovery.previous_digest != server.previous_digest
            || recovery.candidate_digest != server.candidate_digest)
    {
        return Err(StandaloneError::BootFailed);
    }
    if let Some(recovery) = &recovery_journal
        && server_journal.is_none()
        && recovery.step != ServerRecoveryStep::PreviousImageRestored
    {
        return Err(StandaloneError::BootFailed);
    }
    let install = server_journal
        .as_ref()
        .map(|journal| journal.install.clone())
        .or_else(|| recovery_journal.as_ref().map(|journal| journal.install.clone()))
        .ok_or(StandaloneError::BootFailed)?;
    let previous_digest = server_journal
        .as_ref()
        .map(|journal| journal.previous_digest.clone())
        .or_else(|| recovery_journal.as_ref().map(|journal| journal.previous_digest.clone()))
        .ok_or(StandaloneError::BootFailed)?;
    let candidate_digest = server_journal
        .as_ref()
        .map(|journal| journal.candidate_digest.clone())
        .or_else(|| {
            recovery_journal
                .as_ref()
                .map(|journal| journal.candidate_digest.clone())
        })
        .ok_or(StandaloneError::BootFailed)?;
    let attempt = server_journal
        .as_ref()
        .map(|journal| journal.attempt.clone())
        .or_else(|| recovery_journal.as_ref().map(|journal| journal.attempt.clone()))
        .ok_or(StandaloneError::BootFailed)?;
    validate_update_identity(&install, &previous_digest, &candidate_digest, &attempt)?;
    let paths = validate_install_against_config(config, &install)?;
    database::validate_update_recovery(&paths).map_err(|_| StandaloneError::BootFailed)?;
    let installation_id = settings::installation_id(config).map_err(|_| StandaloneError::BootFailed)?;
    if installation_id != install.installation_id {
        return Err(StandaloneError::BootFailed);
    }
    let owner = super::server::read_owner(config)?;
    if owner.is_none_or(|owner| owner.installation_id != installation_id) {
        return Err(StandaloneError::BootFailed);
    }
    let previous = verify_previous_copy(&install, &previous_digest)?;
    match mode {
        RecoveryMode::OfflineCli => {
            let metadata = fs::symlink_metadata(running).map_err(StandaloneError::Io)?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(StandaloneError::BootFailed);
            }
            let checked_running = storage::checked(running).map_err(|_| StandaloneError::BootFailed)?;
            if checked_running != running || !same_path(running, &previous) {
                return Err(StandaloneError::BootFailed);
            }
            verify_private_digest(running, &previous_digest)?;
        }
        RecoveryMode::AutomaticRollback => {
            let checked_running = storage::checked(running).map_err(|_| StandaloneError::BootFailed)?;
            let checked_installed = storage::checked(&install.executable).map_err(|_| StandaloneError::BootFailed)?;
            if checked_running != checked_installed || checked_installed != install.executable {
                return Err(StandaloneError::BootFailed);
            }
        }
    }
    let installed_meta = optional_metadata(&install.executable)?.ok_or(StandaloneError::BootFailed)?;
    if !installed_meta.is_file() {
        return Err(StandaloneError::BootFailed);
    }
    private_or_executable_regular(&install.executable)?;
    let installed_digest = sha256_hex(&install.executable)?;
    if installed_digest != previous_digest && installed_digest != candidate_digest {
        return Err(StandaloneError::BootFailed);
    }
    let admission_possible = server_journal
        .as_ref()
        .is_some_and(|journal| matches!(journal.step, ServerUpdateStep::Admitting | ServerUpdateStep::Installed))
        || active_attempt_marker_present(config)?;
    let migration_recorded = recovery_journal
        .as_ref()
        .is_some_and(|recovery| recovery.step.is_data() || recovery.snapshot_digest.is_some())
        || server_journal
            .as_ref()
            .is_some_and(|journal| journal.step == ServerUpdateStep::Migrating)
        || database::migration_recorded(&paths).map_err(|_| StandaloneError::BootFailed)?;
    let step = server_journal
        .as_ref()
        .map(|journal| journal.step)
        .unwrap_or(ServerUpdateStep::Failed);
    Ok(RecoveryState {
        paths,
        install,
        server_journal,
        recovery_journal,
        previous_digest,
        candidate_digest,
        installed_digest,
        migration_recorded,
        admission_possible,
        step,
    })
}

/// Safe offline preview using the preserved previous executable. Never
/// creates or mutates files, lock files, journals, database sidecars or state.
pub fn recover_preview(roots: &Roots, running: &Path) -> Result<RecoveryPreview, StandaloneError> {
    let config = &roots.config;
    if fs::symlink_metadata(config).is_err() {
        return Err(StandaloneError::BootFailed);
    }
    supervisor::check_account_lock_available(config)?;
    check_recovery_lock_available(config)?;
    let state = load_recovery_state(config, running, RecoveryMode::OfflineCli)?;
    Ok(RecoveryPreview {
        step: state.step,
        migration_recorded: state.migration_recorded,
        admission_possible: state.admission_possible,
        restore_data_required: state.migration_recorded,
    })
}

fn check_data_step_staging(
    state: &RecoveryState,
    evidence: &Path,
    recovery: &ServerRecoveryJournal,
) -> Result<(), StandaloneError> {
    let snapshot_digest = recovery.snapshot_digest.as_deref().ok_or(StandaloneError::BootFailed)?;
    let staged_db = evidence.join("staged.sqlite");
    match optional_metadata(&staged_db)? {
        Some(_) => verify_private_digest(&staged_db, snapshot_digest)?,
        None => {
            let live_digest = sha256_hex(&state.paths.database)?;
            if live_digest != snapshot_digest {
                return Err(StandaloneError::BootFailed);
            }
        }
    }
    let staged_image = evidence.join("staged-image");
    if optional_metadata(&staged_image)?.is_some() {
        verify_private_digest(&staged_image, &recovery.previous_digest)?;
    }
    if recovery.preserved_candidate {
        verify_private_digest(&evidence.join("candidate"), &recovery.candidate_digest)?;
    }
    Ok(())
}

fn require_recovery_space(base: &Path, needed: u64) -> Result<(), StandaloneError> {
    if restore::free_bytes(base)? < needed {
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

fn stage_new_recovery(
    state: &RecoveryState,
    restore_data: bool,
    data_path: bool,
    _mode: RecoveryMode,
) -> Result<(ServerRecoveryJournal, PathBuf), StandaloneError> {
    let install = &state.install;
    let previous = verify_previous_copy(install, &state.previous_digest)?;
    let preserved_candidate = state.installed_digest == state.candidate_digest;
    let evidence_id = random_attempt_id(&install.stage.id)?;
    let evidence = evidence_dir(&state.paths, install, &evidence_id);
    if !data_path && !preserved_candidate {
        let recovery = ServerRecoveryJournal {
            version: RECOVERY_JOURNAL_VERSION,
            install: install.clone(),
            attempt: state
                .server_journal
                .as_ref()
                .map(|journal| journal.attempt.clone())
                .ok_or(StandaloneError::BootFailed)?,
            previous_digest: state.previous_digest.clone(),
            candidate_digest: state.candidate_digest.clone(),
            restore_data,
            evidence_id,
            preserved_candidate: false,
            snapshot_digest: None,
            step: ServerRecoveryStep::Prepared,
        };
        recovery.save(&state.paths.config)?;
        recovery_step_pause(ServerRecoveryStep::Prepared);
        return Ok((recovery, evidence));
    }
    let recovery_parent = paths_recovery_parent(&state.paths, install)?;
    let recovery_root = recovery_root(&state.paths, install);
    let database_parent = state.paths.database.parent().ok_or(StandaloneError::BootFailed)?;
    writable_private_dir(&recovery_parent)?;
    let free_base = if optional_metadata(&recovery_root)?.is_some() {
        writable_private_dir(&recovery_root)?;
        recovery_root.clone()
    } else {
        recovery_parent.clone()
    };
    writable_private_dir(database_parent)?;
    writable_private_dir(install.executable.parent().ok_or(StandaloneError::BootFailed)?)?;
    let mut needed: u64 = fs::symlink_metadata(&previous)
        .map_err(StandaloneError::Io)?
        .len()
        .saturating_add(256 * 1024);
    if preserved_candidate {
        needed = needed.saturating_add(
            fs::symlink_metadata(&install.executable)
                .map_err(StandaloneError::Io)?
                .len(),
        );
    }
    let snapshot_digest = if data_path {
        validate_live_database(&state.paths)?;
        let snapshot = verify_recovery_artifacts(&state.paths, install)?;
        database::verify_recovery_database(&snapshot).map_err(|_| StandaloneError::BootFailed)?;
        if !same_device(&snapshot, &state.paths.database)?
            || !same_device(&snapshot, database_parent)?
            || !same_device(&state.paths.backups, &state.paths.database)?
        {
            return Err(StandaloneError::BootFailed);
        }
        needed = needed.saturating_add(fs::symlink_metadata(&snapshot).map_err(StandaloneError::Io)?.len());
        let digest = sha256_hex(&snapshot)?;
        Some((snapshot, digest))
    } else {
        if !same_device(
            &state.paths.backups,
            install.executable.parent().ok_or(StandaloneError::BootFailed)?,
        )? {
            return Err(StandaloneError::BootFailed);
        }
        None
    };
    require_recovery_space(&free_base, needed)?;
    let created = create_evidence_dir(&state.paths, install, &evidence_id);
    let evidence = match created {
        Ok(_) => evidence,
        Err(error) => return Err(error),
    };
    let staged = (|| -> Result<Option<String>, StandaloneError> {
        let mut staged_snapshot_digest = None;
        if let Some((snapshot, digest)) = snapshot_digest {
            let staged_db = evidence.join("staged.sqlite");
            copy_private_database(&snapshot, &staged_db, &digest)?;
            staged_snapshot_digest = Some(digest);
        }
        if preserved_candidate {
            copy_private_executable(
                &install.executable,
                &evidence.join("candidate"),
                &state.candidate_digest,
            )?;
            if sha256_hex(&install.executable)? != state.installed_digest {
                return Err(StandaloneError::BootFailed);
            }
        }
        copy_private_executable(&previous, &evidence.join("staged-image"), &state.previous_digest)?;
        sync_dir(&evidence);
        Ok(staged_snapshot_digest)
    })();
    let snapshot_digest = match staged {
        Ok(digest) => digest,
        Err(error) => {
            remove_evidence_dir(&state.paths, install, &evidence_id);
            return Err(error);
        }
    };
    let recovery = ServerRecoveryJournal {
        version: RECOVERY_JOURNAL_VERSION,
        install: install.clone(),
        attempt: state
            .server_journal
            .as_ref()
            .map(|journal| journal.attempt.clone())
            .ok_or(StandaloneError::BootFailed)?,
        previous_digest: state.previous_digest.clone(),
        candidate_digest: state.candidate_digest.clone(),
        restore_data,
        evidence_id,
        preserved_candidate,
        snapshot_digest,
        step: ServerRecoveryStep::Prepared,
    };
    if let Err(error) = recovery.save(&state.paths.config) {
        remove_evidence_dir(&state.paths, install, &recovery.evidence_id);
        return Err(error);
    }
    recovery_step_pause(ServerRecoveryStep::Prepared);
    Ok((recovery, evidence))
}

fn paths_recovery_parent(paths: &Paths, install: &Install) -> Result<PathBuf, StandaloneError> {
    let parent = paths.backups.join("update").join(&install.stage.id);
    let checked = storage::checked(&parent).map_err(|_| StandaloneError::BootFailed)?;
    if checked != parent {
        return Err(StandaloneError::BootFailed);
    }
    private_dir(&parent)?;
    Ok(parent)
}

fn save_recovery_step(
    config: &Path,
    recovery: &mut ServerRecoveryJournal,
    step: ServerRecoveryStep,
) -> Result<(), StandaloneError> {
    recovery.step = step;
    recovery.save(config)?;
    recovery_step_pause(step);
    Ok(())
}

fn restore_previous_image(
    state: &RecoveryState,
    recovery: &mut ServerRecoveryJournal,
    evidence: &Path,
) -> Result<(), StandaloneError> {
    let install = &state.install;
    let installed_digest = sha256_hex(&install.executable)?;
    if installed_digest == state.candidate_digest {
        let staged_image = evidence.join("staged-image");
        verify_private_digest(&staged_image, &state.previous_digest)?;
        if !same_device(&staged_image, &install.executable)? {
            return Err(StandaloneError::BootFailed);
        }
        if sha256_hex(&install.executable)? != state.candidate_digest {
            return Err(StandaloneError::BootFailed);
        }
        fs::rename(&staged_image, &install.executable).map_err(StandaloneError::Io)?;
        sync_dir(install.executable.parent().ok_or(StandaloneError::BootFailed)?);
        sync_dir(evidence);
    } else if installed_digest != state.previous_digest {
        return Err(StandaloneError::BootFailed);
    } else {
        let staged_image = evidence.join("staged-image");
        if optional_metadata(&staged_image)?.is_some() {
            verify_private_digest(&staged_image, &state.previous_digest)?;
            let _ = fs::remove_file(&staged_image);
            sync_dir(evidence);
        }
    }
    if sha256_hex(&install.executable)? != state.previous_digest {
        return Err(StandaloneError::BootFailed);
    }
    save_recovery_step(&state.paths.config, recovery, ServerRecoveryStep::PreviousImageRestored)
}

fn execute_image_recovery(
    state: &RecoveryState,
    recovery: &mut ServerRecoveryJournal,
    evidence: &Path,
    mode: RecoveryMode,
) -> Result<(), StandaloneError> {
    if recovery.preserved_candidate {
        let dir_meta = optional_metadata(evidence)?.ok_or(StandaloneError::BootFailed)?;
        if !dir_meta.is_dir() {
            return Err(StandaloneError::BootFailed);
        }
        private_dir(evidence)?;
        verify_private_digest(&evidence.join("candidate"), &recovery.candidate_digest)?;
    }
    if recovery.step == ServerRecoveryStep::Prepared {
        save_recovery_step(&state.paths.config, recovery, ServerRecoveryStep::ImageStaged)?;
    }
    if recovery.step == ServerRecoveryStep::ImageStaged {
        restore_previous_image(state, recovery, evidence)?;
    }
    if recovery.step != ServerRecoveryStep::PreviousImageRestored
        && recovery.step != ServerRecoveryStep::PreviousDatabaseInstalled
    {
        return Err(StandaloneError::BootFailed);
    }
    if sha256_hex(&state.install.executable)? != state.previous_digest {
        return Err(StandaloneError::BootFailed);
    }
    finish_recovery_reset(state, recovery, evidence, mode)
}

fn normalize_recovery_file(path: &Path) -> Result<(), StandaloneError> {
    owned_regular(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(StandaloneError::Io)?;
    }
    private_regular(path)?;
    Ok(())
}

fn execute_data_recovery(
    state: &RecoveryState,
    recovery: &mut ServerRecoveryJournal,
    evidence: &Path,
    mode: RecoveryMode,
) -> Result<(), StandaloneError> {
    let paths = &state.paths;
    let install = &state.install;
    if !same_device(evidence, paths.database.parent().unwrap_or(&paths.data))? {
        return Err(StandaloneError::BootFailed);
    }
    let dir_meta = optional_metadata(evidence)?.ok_or(StandaloneError::BootFailed)?;
    if !dir_meta.is_dir() {
        return Err(StandaloneError::BootFailed);
    }
    private_dir(evidence)?;
    let snapshot_digest = recovery
        .snapshot_digest
        .as_deref()
        .ok_or(StandaloneError::BootFailed)?
        .to_owned();
    if recovery.preserved_candidate {
        verify_private_digest(&evidence.join("candidate"), &recovery.candidate_digest)?;
    }
    let live_db = &paths.database;
    let failed_db = evidence.join("database.sqlite");
    let staged_db = evidence.join("staged.sqlite");
    let failed_wal = evidence.join("database.sqlite-wal");
    let failed_shm = evidence.join("database.sqlite-shm");
    let failed_journal = evidence.join("database.sqlite-journal");
    let live_wal = sidecar(live_db, WAL_SUFFIX);
    let live_shm = sidecar(live_db, SHM_SUFFIX);
    let live_journal = sidecar(live_db, JOURNAL_SUFFIX);

    if recovery.step == ServerRecoveryStep::Prepared {
        let live_exists = optional_metadata(live_db)?.is_some();
        let failed_exists = optional_metadata(&failed_db)?.is_some();
        match (live_exists, failed_exists) {
            (true, false) => {
                validate_live_database(paths)?;
                if optional_metadata(&failed_wal)?.is_some()
                    || optional_metadata(&failed_shm)?.is_some()
                    || optional_metadata(&failed_journal)?.is_some()
                {
                    return Err(StandaloneError::BootFailed);
                }
                verify_private_digest(&staged_db, &snapshot_digest)?;
                database::verify_recovery_database(&staged_db).map_err(|_| StandaloneError::BootFailed)?;
                fs::rename(live_db, &failed_db).map_err(StandaloneError::Io)?;
                sync_dir(paths.database.parent().unwrap_or(&paths.data));
                sync_dir(evidence);
            }
            (false, true) => {
                verify_private_digest(&staged_db, &snapshot_digest)?;
                database::verify_recovery_database(&staged_db).map_err(|_| StandaloneError::BootFailed)?;
            }
            _ => return Err(StandaloneError::BootFailed),
        }
        normalize_recovery_file(&failed_db)?;
        if optional_metadata(&failed_journal)?.is_some() {
            normalize_recovery_file(&failed_journal)?;
        }
        if optional_metadata(&live_journal)?.is_some() {
            if optional_metadata(&failed_journal)?.is_some() {
                return Err(StandaloneError::BootFailed);
            }
            owned_regular(&live_journal)?;
            fs::rename(&live_journal, &failed_journal).map_err(StandaloneError::Io)?;
            sync_dir(paths.database.parent().unwrap_or(&paths.data));
            sync_dir(evidence);
            normalize_recovery_file(&failed_journal)?;
        }
        save_recovery_step(&paths.config, recovery, ServerRecoveryStep::FailedDatabaseMoved)?;
    }

    if recovery.step == ServerRecoveryStep::FailedDatabaseMoved {
        owned_regular(&failed_db)?;
        let live_wal_meta = optional_metadata(&live_wal)?;
        let failed_wal_meta = optional_metadata(&failed_wal)?;
        match (live_wal_meta, failed_wal_meta) {
            (Some(_), None) => {
                owned_regular(&live_wal)?;
                fs::rename(&live_wal, &failed_wal).map_err(StandaloneError::Io)?;
                sync_dir(paths.database.parent().unwrap_or(&paths.data));
                sync_dir(evidence);
            }
            (None, Some(_)) => {}
            (None, None) => {}
            (Some(_), Some(_)) => return Err(StandaloneError::BootFailed),
        }
        if optional_metadata(&failed_wal)?.is_some() {
            normalize_recovery_file(&failed_wal)?;
        }
        save_recovery_step(&paths.config, recovery, ServerRecoveryStep::FailedWalMoved)?;
    }

    if recovery.step == ServerRecoveryStep::FailedWalMoved {
        if optional_metadata(&live_wal)?.is_some() {
            return Err(StandaloneError::BootFailed);
        }
        let live_shm_meta = optional_metadata(&live_shm)?;
        let failed_shm_meta = optional_metadata(&failed_shm)?;
        match (live_shm_meta, failed_shm_meta) {
            (Some(_), None) => {
                owned_regular(&live_shm)?;
                fs::rename(&live_shm, &failed_shm).map_err(StandaloneError::Io)?;
                sync_dir(paths.database.parent().unwrap_or(&paths.data));
                sync_dir(evidence);
            }
            (None, Some(_)) => {}
            (None, None) => {}
            (Some(_), Some(_)) => return Err(StandaloneError::BootFailed),
        }
        if optional_metadata(&failed_shm)?.is_some() {
            normalize_recovery_file(&failed_shm)?;
        }
        save_recovery_step(&paths.config, recovery, ServerRecoveryStep::FailedShmMoved)?;
    }

    if recovery.step == ServerRecoveryStep::FailedShmMoved {
        if optional_metadata(&live_wal)?.is_some()
            || optional_metadata(&live_shm)?.is_some()
            || optional_metadata(&live_journal)?.is_some()
        {
            return Err(StandaloneError::BootFailed);
        }
        let live_exists = optional_metadata(live_db)?.is_some();
        let staged_exists = optional_metadata(&staged_db)?.is_some();
        match (live_exists, staged_exists) {
            (false, true) => {
                verify_private_digest(&staged_db, &snapshot_digest)?;
                fs::rename(&staged_db, live_db).map_err(StandaloneError::Io)?;
                sync_dir(paths.database.parent().unwrap_or(&paths.data));
                sync_dir(evidence);
            }
            (true, false) => {
                verify_private_digest(live_db, &snapshot_digest)?;
            }
            _ => return Err(StandaloneError::BootFailed),
        }
        database::verify_recovery_database(live_db).map_err(|_| StandaloneError::BootFailed)?;
        save_recovery_step(&paths.config, recovery, ServerRecoveryStep::PreviousDatabaseInstalled)?;
    }

    if recovery.step == ServerRecoveryStep::PreviousDatabaseInstalled {
        if optional_metadata(&staged_db)?.is_some()
            || optional_metadata(&live_wal)?.is_some()
            || optional_metadata(&live_shm)?.is_some()
            || optional_metadata(&live_journal)?.is_some()
        {
            return Err(StandaloneError::BootFailed);
        }
        verify_private_digest(live_db, &snapshot_digest)?;
        database::verify_recovery_database(live_db).map_err(|_| StandaloneError::BootFailed)?;
        owned_regular(&failed_db)?;
        let staged_image = evidence.join("staged-image");
        if sha256_hex(&install.executable)? == state.candidate_digest {
            verify_private_digest(&staged_image, &state.previous_digest)?;
            if !same_device(&staged_image, &install.executable)? {
                return Err(StandaloneError::BootFailed);
            }
            fs::rename(&staged_image, &install.executable).map_err(StandaloneError::Io)?;
            sync_dir(install.executable.parent().ok_or(StandaloneError::BootFailed)?);
            sync_dir(evidence);
        } else if sha256_hex(&install.executable)? != state.previous_digest {
            return Err(StandaloneError::BootFailed);
        } else if optional_metadata(&staged_image)?.is_some() {
            verify_private_digest(&staged_image, &state.previous_digest)?;
            let _ = fs::remove_file(&staged_image);
            sync_dir(evidence);
        }
        if sha256_hex(&install.executable)? != state.previous_digest {
            return Err(StandaloneError::BootFailed);
        }
        save_recovery_step(&paths.config, recovery, ServerRecoveryStep::PreviousImageRestored)?;
    }

    if recovery.step == ServerRecoveryStep::PreviousImageRestored {
        verify_private_digest(live_db, &snapshot_digest)?;
        database::verify_recovery_database(live_db).map_err(|_| StandaloneError::BootFailed)?;
        owned_regular(&failed_db)?;
        if sha256_hex(&install.executable)? != state.previous_digest {
            return Err(StandaloneError::BootFailed);
        }
        finish_recovery_reset(state, recovery, evidence, mode)
    } else {
        Err(StandaloneError::BootFailed)
    }
}

fn finish_recovery_reset(
    state: &RecoveryState,
    recovery: &ServerRecoveryJournal,
    evidence: &Path,
    mode: RecoveryMode,
) -> Result<(), StandaloneError> {
    let config = &state.paths.config;
    let outcome = match mode {
        RecoveryMode::OfflineCli => update_recovered_outcome(),
        RecoveryMode::AutomaticRollback => update_failed_outcome(),
    };
    if !valid_outcome_for_recovery(&outcome) {
        return Err(StandaloneError::BootFailed);
    }
    if recovery.snapshot_digest.is_some() {
        database::reset_update_recovery(&state.paths)?;
    }
    restore::store_maintenance_outcome(config, &outcome)?;
    let mut update_state = updates::load_state(config);
    update_state.phase = Phase::Failed(updates::Failure::Install);
    update_state.cleanup = None;
    updates::save_state(config, &update_state).map_err(StandaloneError::Io)?;
    clear_resume(config);
    clear_failure_markers(config, Some(&state.install));
    MaintenanceLock::clear_marker_if(config, MaintenanceOperation::Update);
    remove_journal(config)?;
    remove_recovery_journal(config)?;
    if mode == RecoveryMode::AutomaticRollback {
        remove_evidence_dir(&state.paths, &state.install, &recovery.evidence_id);
        let _ = update_install::cleanup_server(&state.paths, &state.install);
        let _ = evidence;
    } else {
        sync_dir(evidence);
    }
    Ok(())
}

fn valid_outcome_for_recovery(outcome: &restore::MaintenanceOutcome) -> bool {
    !outcome.key.is_empty()
        && !outcome.message.is_empty()
        && !outcome.message.chars().any(char::is_control)
        && !outcome.message.contains('/')
}

fn execute_recovery(state: &RecoveryState, restore_data: bool, mode: RecoveryMode) -> Result<(), StandaloneError> {
    if state.admission_possible {
        return Err(StandaloneError::RecoveryRefused);
    }
    if mode == RecoveryMode::OfflineCli && !restore_data {
        return Err(StandaloneError::BootFailed);
    }
    if mode == RecoveryMode::AutomaticRollback && state.migration_recorded {
        return Err(StandaloneError::BootFailed);
    }
    if matches!(state.step, ServerUpdateStep::Installed | ServerUpdateStep::Admitting) {
        return Err(StandaloneError::RecoveryRefused);
    }
    let (mut recovery, evidence) = if let Some(existing) = &state.recovery_journal {
        let data_path = existing.step.is_data() || existing.snapshot_digest.is_some();
        if data_path && !restore_data && mode == RecoveryMode::OfflineCli {
            return Err(StandaloneError::BootFailed);
        }
        let evidence = evidence_dir(&state.paths, &state.install, &existing.evidence_id);
        if existing.preserved_candidate || existing.snapshot_digest.is_some() {
            let dir_meta = optional_metadata(&evidence)?.ok_or(StandaloneError::BootFailed)?;
            if !dir_meta.is_dir() {
                return Err(StandaloneError::BootFailed);
            }
            private_dir(&evidence)?;
            if existing.snapshot_digest.is_some() {
                check_data_step_staging(state, &evidence, existing)?;
            } else if existing.preserved_candidate {
                verify_private_digest(&evidence.join("candidate"), &existing.candidate_digest)?;
            }
        }
        (existing.clone(), evidence)
    } else {
        let data_path = state.migration_recorded;
        if data_path && !restore_data {
            return Err(StandaloneError::BootFailed);
        }
        let server_step = state.server_journal.as_ref().map(|journal| journal.step);
        if data_path
            && !matches!(
                server_step,
                Some(ServerUpdateStep::Migrating | ServerUpdateStep::Failed)
            )
        {
            return Err(StandaloneError::BootFailed);
        }
        if !data_path
            && !matches!(
                server_step,
                Some(
                    ServerUpdateStep::Prepared
                        | ServerUpdateStep::Replaced
                        | ServerUpdateStep::Starting
                        | ServerUpdateStep::Failed
                )
            )
        {
            return Err(StandaloneError::BootFailed);
        }
        stage_new_recovery(state, restore_data, data_path, mode)?
    };
    let data_path = recovery.step.is_data() || recovery.snapshot_digest.is_some() || state.migration_recorded;
    if data_path && !restore_data && mode == RecoveryMode::OfflineCli {
        return Err(StandaloneError::BootFailed);
    }
    if data_path {
        execute_data_recovery(state, &mut recovery, &evidence, mode)
    } else {
        execute_image_recovery(state, &mut recovery, &evidence, mode)
    }
}

fn preflight_staging(state: &RecoveryState, data_path: bool, preserved_candidate: bool) -> Result<(), StandaloneError> {
    let install = &state.install;
    let previous = verify_previous_copy(install, &state.previous_digest)?;
    if !data_path && !preserved_candidate {
        return Ok(());
    }
    let recovery_parent = paths_recovery_parent(&state.paths, install)?;
    let recovery_root = recovery_root(&state.paths, install);
    let database_parent = state.paths.database.parent().ok_or(StandaloneError::BootFailed)?;
    writable_private_dir(&recovery_parent)?;
    let free_base = if optional_metadata(&recovery_root)?.is_some() {
        writable_private_dir(&recovery_root)?;
        recovery_root.clone()
    } else {
        recovery_parent.clone()
    };
    writable_private_dir(database_parent)?;
    writable_private_dir(install.executable.parent().ok_or(StandaloneError::BootFailed)?)?;
    let mut needed: u64 = fs::symlink_metadata(&previous)
        .map_err(StandaloneError::Io)?
        .len()
        .saturating_add(256 * 1024);
    if preserved_candidate {
        needed = needed.saturating_add(
            fs::symlink_metadata(&install.executable)
                .map_err(StandaloneError::Io)?
                .len(),
        );
    }
    if data_path {
        validate_live_database(&state.paths)?;
        let snapshot = verify_recovery_artifacts(&state.paths, install)?;
        database::verify_recovery_database(&snapshot).map_err(|_| StandaloneError::BootFailed)?;
        if !same_device(&snapshot, &state.paths.database)?
            || !same_device(&snapshot, database_parent)?
            || !same_device(&state.paths.backups, &state.paths.database)?
        {
            return Err(StandaloneError::BootFailed);
        }
        needed = needed.saturating_add(fs::symlink_metadata(&snapshot).map_err(StandaloneError::Io)?.len());
    } else if !same_device(
        &state.paths.backups,
        install.executable.parent().ok_or(StandaloneError::BootFailed)?,
    )? {
        return Err(StandaloneError::BootFailed);
    }
    require_recovery_space(&free_base, needed)?;
    Ok(())
}

fn preflight_recovery(state: &RecoveryState, restore_data: bool, mode: RecoveryMode) -> Result<(), StandaloneError> {
    if state.admission_possible {
        return Err(StandaloneError::RecoveryRefused);
    }
    if mode == RecoveryMode::OfflineCli && !restore_data {
        return Err(StandaloneError::BootFailed);
    }
    if mode == RecoveryMode::AutomaticRollback && state.migration_recorded {
        return Err(StandaloneError::BootFailed);
    }
    if matches!(state.step, ServerUpdateStep::Installed | ServerUpdateStep::Admitting) {
        return Err(StandaloneError::RecoveryRefused);
    }
    if let Some(existing) = &state.recovery_journal {
        let data_path = existing.step.is_data() || existing.snapshot_digest.is_some();
        if data_path && !restore_data && mode == RecoveryMode::OfflineCli {
            return Err(StandaloneError::BootFailed);
        }
        if existing.preserved_candidate || existing.snapshot_digest.is_some() {
            let evidence = evidence_dir(&state.paths, &state.install, &existing.evidence_id);
            let dir_meta = optional_metadata(&evidence)?.ok_or(StandaloneError::BootFailed)?;
            if !dir_meta.is_dir() {
                return Err(StandaloneError::BootFailed);
            }
            private_dir(&evidence)?;
            if existing.snapshot_digest.is_some() {
                check_data_step_staging(state, &evidence, existing)?;
            } else if existing.preserved_candidate {
                verify_private_digest(&evidence.join("candidate"), &existing.candidate_digest)?;
            }
        }
        return Ok(());
    }
    let data_path = state.migration_recorded;
    if data_path && !restore_data {
        return Err(StandaloneError::BootFailed);
    }
    let server_step = state.server_journal.as_ref().map(|journal| journal.step);
    if data_path
        && !matches!(
            server_step,
            Some(ServerUpdateStep::Migrating | ServerUpdateStep::Failed)
        )
    {
        return Err(StandaloneError::BootFailed);
    }
    if !data_path
        && !matches!(
            server_step,
            Some(
                ServerUpdateStep::Prepared
                    | ServerUpdateStep::Replaced
                    | ServerUpdateStep::Starting
                    | ServerUpdateStep::Failed
            )
        )
    {
        return Err(StandaloneError::BootFailed);
    }
    preflight_staging(state, data_path, state.installed_digest == state.candidate_digest)
}

fn recover_locked(
    config: &Path,
    running: &Path,
    restore_data: bool,
    mode: RecoveryMode,
) -> Result<(), StandaloneError> {
    let state = load_recovery_state(config, running, mode)?;
    if state.admission_possible {
        return Err(StandaloneError::RecoveryRefused);
    }
    execute_recovery(&state, restore_data, mode)
}

/// Offline recovery requires the CV Supervisor program stopped (account lock
/// free), the preserved previous executable at its journal path and digest,
/// and an exclusive recovery lock. `--restore-data` authorizes data restore.
pub fn recover(roots: &Roots, running: &Path, restore_data: bool) -> Result<(), StandaloneError> {
    let config = &roots.config;
    if fs::symlink_metadata(config).is_err() {
        return Err(StandaloneError::BootFailed);
    }
    supervisor::check_account_lock_available(config)?;
    check_recovery_lock_available(config)?;
    let preflight = load_recovery_state(config, running, RecoveryMode::OfflineCli)?;
    if preflight.admission_possible {
        return Err(StandaloneError::RecoveryRefused);
    }
    if matches!(
        preflight.step,
        ServerUpdateStep::Installed | ServerUpdateStep::Admitting
    ) {
        return Err(StandaloneError::RecoveryRefused);
    }
    preflight_recovery(&preflight, restore_data, RecoveryMode::OfflineCli)?;
    let account_lock = supervisor::acquire_account_lock(config)?;
    let recovery_lock = match acquire_recovery_lock(config) {
        Ok(lock) => lock,
        Err(error) => {
            drop(account_lock);
            return Err(error);
        }
    };
    let result = recover_locked(config, running, restore_data, RecoveryMode::OfflineCli);
    drop(recovery_lock);
    drop(account_lock);
    result
}

/// Automatic pre-migration rollback uses the same verified recovery primitive
/// while the caller already holds the account lock.
fn recover_automatic_locked(config: &Path, running: &Path) -> Result<(), StandaloneError> {
    let recovery_lock = acquire_recovery_lock(config)?;
    let result = recover_locked(config, running, false, RecoveryMode::AutomaticRollback);
    drop(recovery_lock);
    result
}

pub fn run_recovery_cli(roots: Roots, restore_data: bool) -> ExitCode {
    let running = match std::env::current_exe() {
        Ok(running) => running,
        Err(_) => {
            eprintln!("standalone server update recovery failed");
            return ExitCode::from(1);
        }
    };
    if restore_data {
        return match recover(&roots, &running, true) {
            Ok(()) => {
                println!("Server update recovered. The previous version is ready to start.");
                ExitCode::SUCCESS
            }
            Err(StandaloneError::RecoveryRefused) => {
                eprintln!("{}", StandaloneError::RecoveryRefused);
                ExitCode::from(1)
            }
            Err(error) => {
                let _ = error;
                eprintln!(
                    "Server update recovery failed. Stop the CV Supervisor program and run the preserved previous executable with --server --recover-update to inspect."
                );
                ExitCode::from(1)
            }
        };
    }
    match recover_preview(&roots, &running) {
        Ok(preview) => {
            println!("Server update recovery preview");
            println!("Step: {}", step_name(preview.step));
            println!(
                "Migration recorded: {}",
                if preview.migration_recorded { "yes" } else { "no" }
            );
            println!(
                "Admission may have occurred: {}",
                if preview.admission_possible { "yes" } else { "no" }
            );
            if preview.admission_possible {
                println!("{}", StandaloneError::RecoveryRefused);
            } else if preview.restore_data_required {
                println!("Run with --restore-data to restore the previous database snapshot and executable.");
            } else {
                println!("Run with --restore-data to restore the previous executable.");
            }
            ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!(
                "Server update recovery preview failed. Stop the CV Supervisor program and run the preserved previous executable with --server --recover-update."
            );
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::updates::Stage;
    use super::*;
    use sha2::{Digest as _, Sha256};

    fn bytes_digest_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn server_update_env_allowlist_keeps_configured_session_lifetime() {
        assert!(SERVER_SETTINGS_ENV.contains(&"SESSION_LIFETIME"));
    }

    #[test]
    fn journal_round_trip_rejects_unknown_fields_and_versions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        fs::create_dir_all(&config).expect("config");
        let target = Target::current().expect("target");
        let digest = [7u8; 32];
        let stage = Stage {
            id: "a".repeat(32),
            version: "9.9.9".to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: digest,
        };
        let journal = ServerUpdateJournal {
            version: JOURNAL_VERSION,
            install: Install {
                stage,
                executable: dir.path().join("cv"),
                installation_id: "installation".to_owned(),
                database: dir.path().join("database.sqlite"),
                backups: dir.path().join("backups"),
                owner_pid: 1,
                owner_started: 1,
            },
            previous_digest: "1".repeat(64),
            candidate_digest: hex_bytes(&digest),
            step: ServerUpdateStep::Prepared,
            attempt: "b".repeat(32),
        };
        journal.save(&config).expect("save");
        assert_eq!(ServerUpdateJournal::load_strict(&config).expect("load"), Some(journal));
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(journal_path(&config)).expect("journal")).expect("json");
        value["unknown"] = serde_json::Value::Bool(true);
        fs::write(journal_path(&config), serde_json::to_vec(&value).expect("json")).expect("write");
        assert!(ServerUpdateJournal::load_strict(&config).is_err());
    }
    #[test]
    fn private_metadata_rules_reject_owner_mode_and_hardlink_violations() {
        assert!(private_metadata_ok(0o600, 1000, 1, 1000));
        assert!(private_metadata_ok(0o700, 1000, 1, 1000));
        assert!(!private_metadata_ok(0o644, 1000, 1, 1000));
        assert!(!private_metadata_ok(0o640, 1000, 1, 1000));
        assert!(!private_metadata_ok(0o604, 1000, 1, 1000));
        assert!(!private_metadata_ok(0o600, 1001, 1, 1000));
        assert!(!private_metadata_ok(0o600, 1000, 2, 1000));
    }

    #[test]
    fn recovery_space_refusal_leaves_evidence_untouched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let evidence = dir.path().join("recovery-marker");
        fs::write(&evidence, b"untouched").expect("marker");
        assert!(require_recovery_space(dir.path(), u64::MAX).is_err());
        assert_eq!(fs::read(&evidence).expect("marker bytes"), b"untouched");
        assert!(require_recovery_space(dir.path(), 1).is_ok());
    }

    fn replaced_fixture(
        journal_written: bool,
        previous_matches: bool,
    ) -> (tempfile::TempDir, Paths, Install, ServerUpdateJournal, String) {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical tempdir");
        let config = root.join("config");
        let data = root.join("data");
        fs::create_dir_all(&config).expect("config");
        fs::create_dir_all(&data).expect("data");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o700)).expect("config mode");
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).expect("data mode");
        let paths = Paths {
            config: config.clone(),
            data: data.clone(),
            cache: data.clone(),
            logs: data.clone(),
            database: data.join("database.sqlite"),
            browser_profile: data.join("browser-profile"),
            documents: data.join("documents"),
            media: data.join("intro_media"),
            backups: data.join("backups"),
        };
        settings::ensure_installation(&config).expect("installation fixture");
        let installation_id = settings::installation_id(&config).expect("installation id");
        let target = Target::current().expect("target");
        let stage_id = "c".repeat(32);
        let old_bytes = b"previous-verified-bytes";
        let candidate_bytes = b"candidate-installed-bytes";
        let install = Install {
            stage: Stage {
                id: stage_id.clone(),
                version: "9.9.9".to_owned(),
                asset: target.asset_name().to_owned(),
                sha256: Sha256::digest(b"candidate-installed-bytes").into(),
            },
            executable: data.join("cv"),
            installation_id,
            database: paths.database.clone(),
            backups: paths.backups.clone(),
            owner_pid: 1,
            owner_started: 1,
        };
        fs::write(&install.executable, candidate_bytes).expect("installed candidate");
        fs::set_permissions(&install.executable, fs::Permissions::from_mode(0o700)).expect("exe mode");
        let stage_dir = data.join(format!(".cv-update-{stage_id}"));
        fs::create_dir_all(&stage_dir).expect("stage dir");
        fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700)).expect("stage mode");
        let previous_bytes = if previous_matches {
            old_bytes.as_slice()
        } else {
            b"wrong-previous-bytes".as_slice()
        };
        fs::write(stage_dir.join("previous"), previous_bytes).expect("previous");
        fs::set_permissions(stage_dir.join("previous"), fs::Permissions::from_mode(0o700)).expect("prev mode");
        fs::write(stage_dir.join("asset"), b"asset").expect("asset");
        fs::set_permissions(stage_dir.join("asset"), fs::Permissions::from_mode(0o755)).expect("asset mode");
        let recovery = paths.backups.join("update").join(&stage_id);
        fs::create_dir_all(&recovery).expect("recovery");
        fs::set_permissions(&recovery, fs::Permissions::from_mode(0o700)).expect("recovery mode");
        fs::write(recovery.join("database.sqlite"), b"recovery marker").expect("recovery marker");
        let previous_digest = bytes_digest_hex(b"previous-verified-bytes");
        let journal = ServerUpdateJournal {
            version: JOURNAL_VERSION,
            install,
            previous_digest: previous_digest.clone(),
            candidate_digest: bytes_digest_hex(b"candidate-installed-bytes"),
            step: ServerUpdateStep::Prepared,
            attempt: "d".repeat(32),
        };
        if journal_written {
            journal.save(&config).expect("journal write");
        }
        (dir, paths, journal.install.clone(), journal, previous_digest)
    }

    #[test]
    fn replaced_journal_save_failure_restores_old_and_cleans_when_restore_succeeds() {
        let (_dir, paths, install, mut journal, previous_digest) = replaced_fixture(true, true);
        assert_eq!(
            ServerUpdateJournal::load_strict(&paths.config)
                .expect("journal readable")
                .expect("journal present")
                .step,
            ServerUpdateStep::Prepared
        );
        let mut save = |_: &ServerUpdateJournal| Err(StandaloneError::Io(io::Error::other("journal save failed")));
        let result = commit_replaced(&paths, &install, &mut journal, &previous_digest, &mut save);
        assert!(result.is_err());
        assert_eq!(
            fs::read(&install.executable).expect("installed"),
            b"previous-verified-bytes"
        );
        assert!(
            !journal_path(&paths.config).exists(),
            "journal cleared after verified restore"
        );
        #[cfg(target_os = "linux")]
        {
            let stage_dir = paths.data.join(format!(".cv-update-{}", install.stage.id));
            assert!(!stage_dir.exists(), "stage cleaned after verified restore");
            let recovery = paths.backups.join("update").join(&install.stage.id);
            assert!(!recovery.exists(), "recovery cleaned after verified restore");
        }
    }

    #[test]
    fn replaced_journal_save_failure_preserves_recovery_when_restore_fails() {
        let (_dir, paths, install, mut journal, previous_digest) = replaced_fixture(true, false);
        let mut save = |_: &ServerUpdateJournal| Err(StandaloneError::Io(io::Error::other("journal save failed")));
        let result = commit_replaced(&paths, &install, &mut journal, &previous_digest, &mut save);
        assert!(result.is_err());
        assert_eq!(
            fs::read(&install.executable).expect("installed"),
            b"candidate-installed-bytes"
        );
        assert_eq!(
            ServerUpdateJournal::load_strict(&paths.config)
                .expect("journal readable")
                .expect("journal present")
                .step,
            ServerUpdateStep::Failed,
            "restore failure persists Failed so next boot cannot auto-resume candidate"
        );
        let stage_dir = paths.data.join(format!(".cv-update-{}", install.stage.id));
        assert!(stage_dir.join("previous").is_file(), "previous preserved");
        let recovery = paths.backups.join("update").join(&install.stage.id);
        assert!(recovery.join("database.sqlite").is_file(), "recovery preserved");
    }

    #[test]
    fn removed_journal_failure_preserves_stage_and_recovery() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_dir, paths, install, mut journal, previous_digest) = replaced_fixture(true, true);
        fs::set_permissions(&paths.config, fs::Permissions::from_mode(0o500)).expect("lock config dir");
        let mut save = |_: &ServerUpdateJournal| Err(StandaloneError::Io(io::Error::other("journal save failed")));
        let result = commit_replaced(&paths, &install, &mut journal, &previous_digest, &mut save);
        fs::set_permissions(&paths.config, fs::Permissions::from_mode(0o700)).expect("unlock config dir");
        assert!(result.is_err());
        assert_eq!(
            fs::read(&install.executable).expect("installed"),
            b"previous-verified-bytes"
        );
        assert_eq!(
            ServerUpdateJournal::load_strict(&paths.config)
                .expect("journal readable")
                .expect("journal present")
                .step,
            ServerUpdateStep::Prepared,
            "journal remains when removal fails"
        );
        let stage_dir = paths.data.join(format!(".cv-update-{}", install.stage.id));
        assert!(
            stage_dir.join("previous").is_file(),
            "stage preserved on journal removal failure"
        );
        let recovery = paths.backups.join("update").join(&install.stage.id);
        assert!(
            recovery.join("database.sqlite").is_file(),
            "recovery preserved on journal removal failure"
        );
    }

    #[test]
    fn restore_failure_marker_fallback_blocks_candidate_resume() {
        let (_dir, paths, install, journal, _digest) = replaced_fixture(true, false);
        write_failure_markers(&paths.config, &install, &journal.attempt);
        assert!(
            recovery_failed_marker_path(&install).is_file(),
            "fallback failure marker persisted in recovery dir"
        );
        assert!(fail_marker_path(&paths.config).is_file());
        assert!(failure_marker_present(&paths.config, &install).expect("marker check"));
        assert_eq!(
            ServerUpdateJournal::load_strict(&paths.config)
                .expect("journal readable")
                .expect("journal present")
                .step,
            ServerUpdateStep::Prepared,
            "journal stayed Prepared while fallback marker blocks auto-resume"
        );
    }

    #[test]
    fn apply_boot_decision_requires_account_lock_before_mutation() {
        let (_dir, paths, _install, journal, _digest) = replaced_fixture(true, true);
        let journal_path = journal_path(&paths.config);
        let before = fs::read(&journal_path).expect("journal before");
        assert_eq!(
            ServerUpdateJournal::load_strict(&paths.config)
                .expect("journal valid")
                .expect("journal present"),
            journal
        );
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(paths.config.join("supervisor.lock"))
            .expect("lock file");
        lock_file.lock().expect("hold account lock");
        let result = apply_boot_decision(&paths.config, BootDecision::RollBackAndExecPrevious);
        assert!(result.is_err(), "held account lock refuses decision application");
        assert_eq!(fs::read(&journal_path).expect("journal untouched"), before);
        drop(lock_file);
        apply_boot_decision(&paths.config, BootDecision::RunNormal)
            .expect("valid decision succeeds once account lock is available");
    }
    #[test]
    fn settle_failed_install_halts_resolved_steps_without_cleanup() {
        let (_dir, paths, _install, journal, _digest) = replaced_fixture(true, true);
        assert_eq!(journal.step, ServerUpdateStep::Prepared);
        assert!(settle_failed_install(&paths).is_err(), "unresolved journal halts");
        assert!(journal_path(&paths.config).exists(), "journal preserved");
        let recovery = paths.backups.join("update").join(&journal.install.stage.id);
        assert!(recovery.join("database.sqlite").is_file(), "recovery preserved");
    }
}
