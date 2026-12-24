use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::backup;
use super::child;
use super::control;
use super::database;
use super::handoff;
use super::settings::{self, Settings};
use super::storage;
use super::supervisor::{self, ProcessState};
use super::tray;
use super::update_download;
use super::updates::{self, Phase, Stage, Target};
use super::{Paths, Roots, StandaloneError};
use crate::services::cv_import::{self, ProfileFile};

const UPDATER_ENV: &str = "CV_STANDALONE_UPDATER";
pub(super) const UPDATE_ATTEMPT_ENV: &str = "CV_UPDATE_ATTEMPT";
const MAX_ID_BYTES: u64 = 32;
const HELPER_NAME: &str = if cfg!(windows) { "helper.exe" } else { "helper" };
const SERVICE_MARKERS: [&str; 6] = [
    child::CHILD_MARKER_ENV,
    child::CHILD_CONFIG_ENV,
    child::LIVENESS_FD_ENV,
    child::LEASE_FILE_ENV,
    child::GENERATION_ENV,
    child::READY_FILE_ENV,
];

/// Validated private handoff from a stopped installation to its temporary helper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Install {
    pub stage: Stage,
    pub executable: PathBuf,
    pub installation_id: String,
    pub database: PathBuf,
    pub backups: PathBuf,
    pub owner_pid: u32,
    pub owner_started: u64,
}

/// Copy the running executable into the staged release's helper location and
/// hand the validated attempt to it over stdin.
pub(super) fn launch(paths: &Paths, install: &Install) -> Result<(), StandaloneError> {
    let target = Target::current().ok_or(StandaloneError::BootFailed)?;
    validate_installation(&paths.config, &install.installation_id)?;
    if !update_download::valid_id(&install.stage.id)
        || install.stage.asset != target.asset_name()
        || install.owner_pid == 0
        || install.owner_started == 0
        || install.database != paths.database
        || install.backups != paths.backups
    {
        return Err(StandaloneError::BootFailed);
    }
    let owner_pid = std::process::id();
    let owner_started = supervisor::process_started(owner_pid);
    if owner_started == 0 || install.owner_pid != owner_pid || install.owner_started != owner_started {
        return Err(StandaloneError::BootFailed);
    }
    let state = updates::load_state(&paths.config);
    if state.phase != Phase::Ready(install.stage.clone()) {
        return Err(StandaloneError::BootFailed);
    }
    update_download::verify_staged(&install.executable, target, &install.stage)
        .map_err(|_| StandaloneError::BootFailed)?;
    let stage = update_download::stage_dir(&install.executable, target, &install.stage.id)
        .map_err(|_| StandaloneError::BootFailed)?;
    let stage = storage::checked(&stage).map_err(|_| StandaloneError::BootFailed)?;
    let current = std::env::current_exe().map_err(StandaloneError::Io)?;
    let helper = stage.join(HELPER_NAME);
    copy_helper(&current, &helper)?;
    let helper_guard = StagedHelper::new(helper.clone());
    let installed = storage::checked(&install.executable).map_err(|_| StandaloneError::BootFailed)?;
    let installed_meta = fs::symlink_metadata(&installed).map_err(StandaloneError::Io)?;
    if !installed_meta.is_file() || !same_binary(&helper, &installed)? {
        return Err(StandaloneError::BootFailed);
    }

    let mut command = Command::new(&helper);
    strip_markers(&mut command);
    command.env(UPDATER_ENV, "1").stdin(Stdio::piped());
    let mut child = command.spawn().map_err(StandaloneError::Io)?;
    let helper_pid = child.id();
    let helper_started = supervisor::process_started(helper_pid);
    if helper_started == 0 {
        stop_child(&mut child);
        return Err(StandaloneError::BootFailed);
    }

    let mut next = state.clone();
    next.phase = Phase::Installing {
        install: install.clone(),
        helper_pid,
        helper_started,
    };
    if let Err(error) = updates::save_state(&paths.config, &next) {
        stop_child(&mut child);
        return Err(StandaloneError::Io(error));
    }
    let sent = match child.stdin.take() {
        Some(mut stdin) => {
            let result = stdin.write_all(install.stage.id.as_bytes());
            drop(stdin);
            result
        }
        None => Err(io::Error::other("helper stdin unavailable")),
    };
    if let Err(error) = sent {
        return Err(abort_launch(paths, &state, &mut child, helper_guard, error));
    }
    helper_guard.keep();
    Ok(())
}

/// Removes the staged helper on every failure path until the handoff is sent.
struct StagedHelper {
    path: PathBuf,
    remove_on_drop: bool,
}

impl StagedHelper {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            remove_on_drop: true,
        }
    }

    fn keep(mut self) {
        self.remove_on_drop = false;
    }
}

impl Drop for StagedHelper {
    fn drop(&mut self) {
        if self.remove_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn stop_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn abort_launch(
    paths: &Paths,
    previous: &updates::UpdateState,
    child: &mut std::process::Child,
    helper: StagedHelper,
    cause: io::Error,
) -> StandaloneError {
    stop_child(child);
    drop(helper);
    match updates::save_state(&paths.config, previous) {
        Ok(()) => StandaloneError::Io(cause),
        // On-disk Installing with a dead helper is convertible by the boot
        // guard into Failed(Install) with the recovery retained; return the
        // revert failure instead of hiding it.
        Err(error) => StandaloneError::Io(error),
    }
}

/// Binary entry point for the private updater helper mode.
pub fn try_main() -> Option<ExitCode> {
    let marker = std::env::var_os(UPDATER_ENV)?;
    let result = if marker.as_os_str() == std::ffi::OsStr::new("1") && helper_invocation_clean() {
        helper_main()
    } else {
        Err(StandaloneError::BootFailed)
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("standalone update helper failed");
            ExitCode::from(1)
        }
    })
}

fn helper_invocation_clean() -> bool {
    std::env::args_os().nth(1).is_none()
        && std::env::var_os(UPDATE_ATTEMPT_ENV).is_none()
        && SERVICE_MARKERS.iter().all(|marker| std::env::var_os(marker).is_none())
}

fn helper_main() -> Result<(), StandaloneError> {
    let id = read_helper_id()?;
    let roots = Roots::discover().map_err(StandaloneError::Io)?;
    let state = updates::load_state(&roots.config);
    let (install, helper_pid, helper_started) = match state.phase {
        Phase::Installing {
            install,
            helper_pid,
            helper_started,
        } => (install, helper_pid, helper_started),
        _ => return Err(StandaloneError::BootFailed),
    };
    if install.stage.id != id {
        return Err(StandaloneError::BootFailed);
    }
    validate_helper(&roots, &install, helper_pid, helper_started, &id)?;
    wait_for_owner(&install)?;

    let lock = supervisor::acquire_account_lock(&roots.config)?;
    let fresh = updates::load_state(&roots.config);
    match fresh.phase {
        Phase::Installing {
            install: current,
            helper_pid: current_pid,
            helper_started: current_started,
        } if current == install && current_pid == helper_pid && current_started == helper_started => {}
        _ => return Err(StandaloneError::BootFailed),
    }
    validate_helper(&roots, &install, helper_pid, helper_started, &id)?;
    let prepared = (|| -> Result<(PathBuf, PathBuf, Target), StandaloneError> {
        let target = Target::current().ok_or(StandaloneError::BootFailed)?;
        let current =
            update_download::install_unit(&install.executable, target).map_err(|_| StandaloneError::BootFailed)?;
        let candidate = update_download::verify_staged(&install.executable, target, &install.stage)
            .map_err(|_| StandaloneError::BootFailed)?;
        Ok((current, candidate, target))
    })();
    let (current, candidate, target) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            drop(lock);
            report_failure(&roots, &install);
            return Err(error);
        }
    };
    if let Err(error) = replace_unit(&current, &candidate, target) {
        drop(lock);
        report_failure(&roots, &install);
        return Err(StandaloneError::Io(error));
    }
    drop(lock);
    let mut child = match relaunch(&install.executable, &install.stage.id) {
        Ok(child) => child,
        Err(error) => {
            report_failure(&roots, &install);
            return Err(error);
        }
    };
    match watch_installed(&roots.config, &install, &mut child) {
        WatchOutcome::Installed => Ok(()),
        WatchOutcome::ChildExited => {
            report_failure(&roots, &install);
            Err(StandaloneError::BootFailed)
        }
    }
}

fn validate_helper(
    roots: &Roots,
    install: &Install,
    helper_pid: u32,
    helper_started: u64,
    id: &str,
) -> Result<(), StandaloneError> {
    if !update_download::valid_id(id)
        || install.stage.id != id
        || helper_pid == 0
        || helper_started == 0
        || install.owner_pid == 0
        || install.owner_started == 0
    {
        return Err(StandaloneError::BootFailed);
    }
    let pid = std::process::id();
    if helper_pid != pid || install.owner_pid == pid {
        return Err(StandaloneError::BootFailed);
    }
    let self_started = supervisor::process_started(pid);
    if self_started == 0
        || self_started != helper_started
        || supervisor::process_state(pid, helper_started) != ProcessState::Alive
    {
        return Err(StandaloneError::BootFailed);
    }
    let target = Target::current().ok_or(StandaloneError::BootFailed)?;
    let expected = update_download::stage_dir(&install.executable, target, id)
        .map_err(|_| StandaloneError::BootFailed)?
        .join(HELPER_NAME);
    let current_exe = std::env::current_exe().map_err(StandaloneError::Io)?;
    let actual = storage::checked(&current_exe).map_err(|_| StandaloneError::BootFailed)?;
    let expected = storage::checked(&expected).map_err(|_| StandaloneError::BootFailed)?;
    if actual != expected {
        return Err(StandaloneError::BootFailed);
    }
    validate_installation(&roots.config, &install.installation_id)?;
    let settings = Settings::load(&roots.config).map_err(|_| StandaloneError::BootFailed)?;
    let resolved = Paths::resolve(roots, &settings).map_err(|_| StandaloneError::BootFailed)?;
    if resolved.database != install.database || resolved.backups != install.backups {
        return Err(StandaloneError::BootFailed);
    }
    update_download::verify_staged(&install.executable, target, &install.stage)
        .map_err(|_| StandaloneError::BootFailed)?;
    recovery_snapshot(install)?;
    let installed = storage::checked(&install.executable).map_err(|_| StandaloneError::BootFailed)?;
    if !same_binary(&expected, &installed)? {
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

fn validate_installation(config: &Path, expected_id: &str) -> Result<(), StandaloneError> {
    let id = settings::installation_id(config).map_err(|_| StandaloneError::BootFailed)?;
    if id != expected_id {
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

fn recovery_snapshot(install: &Install) -> Result<PathBuf, StandaloneError> {
    let root = install.backups.join("update");
    storage::checked(&root).map_err(|_| StandaloneError::BootFailed)?;
    let dir = root.join(&install.stage.id);
    storage::checked(&dir).map_err(|_| StandaloneError::BootFailed)?;
    let snapshot = dir.join("database.sqlite");
    let checked = storage::checked(&snapshot).map_err(|_| StandaloneError::BootFailed)?;
    let meta = fs::symlink_metadata(&checked).map_err(|_| StandaloneError::BootFailed)?;
    if !meta.is_file() {
        return Err(StandaloneError::BootFailed);
    }
    database::verify_snapshot(&checked).map_err(|_| StandaloneError::BootFailed)?;
    Ok(checked)
}

fn read_helper_id() -> Result<String, StandaloneError> {
    let mut bytes = Vec::new();
    let stdin = io::stdin();
    stdin
        .lock()
        .take(MAX_ID_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(StandaloneError::Io)?;
    if bytes.len() != MAX_ID_BYTES as usize
        || !update_download::valid_id(std::str::from_utf8(&bytes).map_err(|_| StandaloneError::BootFailed)?)
    {
        return Err(StandaloneError::BootFailed);
    }
    String::from_utf8(bytes).map_err(|_| StandaloneError::BootFailed)
}

fn wait_for_owner(install: &Install) -> Result<(), StandaloneError> {
    loop {
        match supervisor::process_state(install.owner_pid, install.owner_started) {
            ProcessState::Dead => return Ok(()),
            ProcessState::Alive => std::thread::sleep(Duration::from_millis(50)),
            ProcessState::Unknown => return Err(StandaloneError::BootFailed),
        }
    }
}

fn relaunch(executable: &Path, id: &str) -> Result<Child, StandaloneError> {
    let mut command = Command::new(executable);
    strip_markers(&mut command);
    command
        .env(UPDATE_ATTEMPT_ENV, id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().map_err(StandaloneError::Io)
}

fn strip_markers(command: &mut Command) {
    command.env_remove(UPDATER_ENV).env_remove(UPDATE_ATTEMPT_ENV);
    for marker in SERVICE_MARKERS {
        command.env_remove(marker);
    }
}

fn same_binary(first: &Path, second: &Path) -> Result<bool, StandaloneError> {
    let first_meta = fs::symlink_metadata(first).map_err(StandaloneError::Io)?;
    let second_meta = fs::symlink_metadata(second).map_err(StandaloneError::Io)?;
    if !first_meta.is_file() || !second_meta.is_file() || first_meta.len() != second_meta.len() {
        return Ok(false);
    }
    let mut first_file = File::open(first).map_err(StandaloneError::Io)?;
    let mut second_file = File::open(second).map_err(StandaloneError::Io)?;
    let mut first_buffer = [0u8; 64 * 1024];
    let mut second_buffer = [0u8; 64 * 1024];
    let mut remaining = first_meta.len();
    while remaining > 0 {
        let count =
            usize::try_from(remaining.min(first_buffer.len() as u64)).map_err(|_| StandaloneError::BootFailed)?;
        first_file
            .read_exact(&mut first_buffer[..count])
            .map_err(StandaloneError::Io)?;
        second_file
            .read_exact(&mut second_buffer[..count])
            .map_err(StandaloneError::Io)?;
        if first_buffer[..count] != second_buffer[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}

fn copy_helper(source: &Path, destination: &Path) -> Result<(), StandaloneError> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut output = options.open(destination).map_err(StandaloneError::Io)?;
    let copied = (|| -> io::Result<()> {
        let mut input = File::open(source)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all()
    })();
    if let Err(error) = copied {
        drop(output);
        let _ = fs::remove_file(destination);
        return Err(StandaloneError::Io(error));
    }
    drop(output);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(error) = fs::set_permissions(destination, fs::Permissions::from_mode(0o755)) {
            let _ = fs::remove_file(destination);
            return Err(StandaloneError::Io(error));
        }
    }
    Ok(())
}

fn replace_unit(current: &Path, candidate: &Path, target: Target) -> io::Result<()> {
    if target.is_mac() {
        require_directory(current)?;
        require_directory(candidate)?;
        #[cfg(target_os = "macos")]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt as _;
            let current = CString::new(current.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid installation path"))?;
            let candidate = CString::new(candidate.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid candidate path"))?;
            // SAFETY: both paths are valid NUL-terminated strings and RENAME_SWAP swaps two existing directories.
            let result = unsafe { libc::renamex_np(current.as_ptr(), candidate.as_ptr(), libc::RENAME_SWAP) };
            if result != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "bundle replacement requires macOS",
            ))
        }
    } else {
        require_file(current)?;
        require_file(candidate)?;
        fs::rename(candidate, current)
    }
}

fn require_file(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "replacement target is not a regular file",
        ));
    }
    Ok(())
}

fn require_directory(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bundle replacement target is not a directory",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchOutcome {
    Installed,
    ChildExited,
}

fn installed_matches(config: &Path, install: &Install) -> bool {
    match updates::load_state(config).phase {
        Phase::Installed { id, version } => id == install.stage.id && version == install.stage.version,
        _ => false,
    }
}

fn watch_installed(config: &Path, install: &Install, child: &mut Child) -> WatchOutcome {
    loop {
        if installed_matches(config, install) {
            return WatchOutcome::Installed;
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                return if installed_matches(config, install) {
                    WatchOutcome::Installed
                } else {
                    WatchOutcome::ChildExited
                };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return WatchOutcome::ChildExited,
        }
    }
}

const FAILURE_OPEN: &str = "Open recovery folder";
const FAILURE_DOWNLOAD: &str = "Download CV";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureAction {
    OpenRecovery,
    Download,
}

fn failure_recovery_dir(install: &Install) -> PathBuf {
    install.backups.join("update").join(&install.stage.id)
}

fn failure_link(state: &updates::UpdateState, stage: &Stage) -> String {
    updates::release_page_for(state, &stage.version).unwrap_or_else(|| "https://github.com".to_owned())
}

fn failure_text(recovery_dir: &Path, link: &str) -> String {
    format!(
        "Update could not be completed.\n\nYour recovery files were kept at:\n{}\n\nDownload CV from:\n{link}\n\nReinstall CV from that page if needed. Your saved CV profiles and a database copy are in the recovery folder.",
        recovery_dir.display()
    )
}

fn failure_redirect_generation(config: &Path) -> Option<String> {
    let generations = config.join(control::GENERATIONS_DIR);
    let mut candidates: Vec<String> = fs::read_dir(&generations)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !control::valid_generation_id(&name) {
                return None;
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).ok()?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return None;
            }
            let marker = fs::symlink_metadata(path.join(control::GENERATION_FILE)).ok()?;
            if marker.file_type().is_symlink() || !marker.is_file() {
                return None;
            }
            Some(name)
        })
        .collect();
    candidates.sort();
    candidates.pop()
}

fn random_suffix() -> Result<String, StandaloneError> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|_| StandaloneError::BootFailed)?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn handle_failure_action(
    action: FailureAction,
    config: &Path,
    recovery_dir: &Path,
    link: &str,
    dispatch: &dyn Fn(&Path) -> Result<(), StandaloneError>,
) -> Result<(), StandaloneError> {
    match action {
        FailureAction::OpenRecovery => dispatch(recovery_dir),
        FailureAction::Download => {
            let generation = failure_redirect_generation(config).ok_or(StandaloneError::BootFailed)?;
            let stem = format!("update-download-{}", random_suffix()?);
            let path = handoff::write_redirect_html(config, &generation, link, &stem)?;
            dispatch(&path)
        }
    }
}

fn report_failure(roots: &Roots, install: &Install) {
    let state = updates::load_state(&roots.config);
    let link = failure_link(&state, &install.stage);
    let recovery_dir = failure_recovery_dir(install);
    let text = failure_text(&recovery_dir, &link);
    supervisor::append_log(
        &roots.logs,
        &[],
        &format!(
            "Update could not be completed. Recovery folder: {} Download CV: {}",
            recovery_dir.display(),
            link
        ),
    );
    if std::env::var_os("CV_SUPPRESS_BROWSER_OPEN").is_some() {
        eprintln!("{text}");
        return;
    }
    let result = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("Update could not be completed.")
        .set_description(&text)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(
            FAILURE_OPEN.to_owned(),
            FAILURE_DOWNLOAD.to_owned(),
        ))
        .show();
    let action = match result {
        rfd::MessageDialogResult::Custom(label) if label == FAILURE_OPEN => Some(FailureAction::OpenRecovery),
        rfd::MessageDialogResult::Custom(label) if label == FAILURE_DOWNLOAD => Some(FailureAction::Download),
        // rfd's native Windows fallback without common-controls-v6 returns
        // standard button results for OkCancelCustom.
        #[cfg(windows)]
        rfd::MessageDialogResult::Ok => Some(FailureAction::OpenRecovery),
        #[cfg(windows)]
        rfd::MessageDialogResult::Cancel => Some(FailureAction::Download),
        _ => None,
    };
    if let Some(action) = action {
        let dispatch = |path: &Path| -> Result<(), StandaloneError> { tray::open_path(path) };
        let _ = handle_failure_action(action, &roots.config, &recovery_dir, &link, &dispatch);
    }
}

fn invalid_update_path(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn linked_metadata(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn metadata_if_present(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if linked_metadata(&metadata) => Err(invalid_update_path("update path is a link")),
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn validate_install_ownership(paths: &Paths, install: &Install) -> io::Result<()> {
    let target = Target::current().ok_or_else(|| invalid_update_path("unsupported update target"))?;
    if !update_download::valid_id(&install.stage.id)
        || install.stage.asset != target.asset_name()
        || install.database != paths.database
        || install.backups != paths.backups
    {
        return Err(invalid_update_path("update install does not match this workspace"));
    }
    let installation_id = settings::installation_id(&paths.config)?;
    if installation_id != install.installation_id {
        return Err(invalid_update_path("update installation identity mismatch"));
    }
    metadata_if_present(&install.executable)?
        .filter(fs::Metadata::is_file)
        .ok_or_else(|| invalid_update_path("installed executable is missing"))?;
    update_download::install_unit(&install.executable, target)
        .map_err(|_| invalid_update_path("invalid installation unit"))?;
    Ok(())
}

struct RecoveryPlan {
    files: Vec<PathBuf>,
    profile_files: Vec<PathBuf>,
    profiles_dir: Option<PathBuf>,
}

fn profile_file_name(name: &str) -> bool {
    let Some(stem) = name
        .strip_prefix("profile-")
        .and_then(|rest| rest.strip_suffix(".json"))
    else {
        return false;
    };
    !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit()) && stem.parse::<u64>().is_ok()
}

fn validate_recovery_dir(recovery_dir: &Path) -> io::Result<RecoveryPlan> {
    let Some(root) = metadata_if_present(recovery_dir)? else {
        return Ok(RecoveryPlan {
            files: Vec::new(),
            profile_files: Vec::new(),
            profiles_dir: None,
        });
    };
    if !root.is_dir() {
        return Err(invalid_update_path("recovery root is not a directory"));
    }
    let mut files = Vec::new();
    let mut profile_files = Vec::new();
    let mut profiles_dir = None;
    for entry in fs::read_dir(recovery_dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid_update_path("non-UTF8 recovery entry"))?;
        let path = entry.path();
        let metadata = metadata_if_present(&path)?.ok_or_else(|| invalid_update_path("recovery entry disappeared"))?;
        match name.as_str() {
            "database.sqlite" | "database.sqlite-wal" | "database.sqlite-shm" | "database.sqlite-journal" => {
                if !metadata.is_file() {
                    return Err(invalid_update_path("recovery snapshot path is not a file"));
                }
                files.push(path);
            }
            "profiles" => {
                if !metadata.is_dir() {
                    return Err(invalid_update_path("recovery profiles path is not a directory"));
                }
                profiles_dir = Some(path);
            }
            _ => return Err(invalid_update_path("foreign contents in update recovery folder")),
        }
    }
    if let Some(profiles) = &profiles_dir {
        for entry in fs::read_dir(profiles)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid_update_path("non-UTF8 profile entry"))?;
            if !profile_file_name(&name) {
                return Err(invalid_update_path("foreign contents in update profiles folder"));
            }
            let path = entry.path();
            let metadata =
                metadata_if_present(&path)?.ok_or_else(|| invalid_update_path("profile entry disappeared"))?;
            if !metadata.is_file() {
                return Err(invalid_update_path("profile recovery path is not a file"));
            }
            profile_files.push(path);
        }
    }
    Ok(RecoveryPlan {
        files,
        profile_files,
        profiles_dir,
    })
}

fn validate_tree_no_links(path: &Path) -> io::Result<()> {
    let metadata = metadata_if_present(path)?.ok_or_else(|| invalid_update_path("bundle entry disappeared"))?;
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            validate_tree_no_links(&entry?.path())?;
        }
    } else if !metadata.is_file() {
        return Err(invalid_update_path("unexpected bundle entry"));
    }
    Ok(())
}

struct StagePlan {
    files: Vec<PathBuf>,
    bundle: Option<PathBuf>,
}

fn validate_stage_dir_with_previous(stage_dir: &Path, target: Target, allow_previous: bool) -> io::Result<StagePlan> {
    let Some(root) = metadata_if_present(stage_dir)? else {
        return Ok(StagePlan {
            files: Vec::new(),
            bundle: None,
        });
    };
    if !root.is_dir() {
        return Err(invalid_update_path("update staging root is not a directory"));
    }
    let mut files = Vec::new();
    let mut bundle = None;
    for entry in fs::read_dir(stage_dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid_update_path("non-UTF8 staging entry"))?;
        let path = entry.path();
        let metadata = metadata_if_present(&path)?.ok_or_else(|| invalid_update_path("staging entry disappeared"))?;
        match name.as_str() {
            "asset" | HELPER_NAME => {
                if !metadata.is_file() {
                    return Err(invalid_update_path("staged update path is not a file"));
                }
                files.push(path);
            }
            "previous" | "candidate" if allow_previous => {
                if !metadata.is_file() {
                    return Err(invalid_update_path("staged update path is not a file"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    use std::os::unix::fs::PermissionsExt as _;
                    if metadata.nlink() != 1 || metadata.permissions().mode() & 0o077 != 0 {
                        return Err(invalid_update_path("staged update path is not private"));
                    }
                }
                files.push(path);
            }
            "CV.app" if target.is_mac() => {
                if !metadata.is_dir() {
                    return Err(invalid_update_path("exchanged bundle path is not a directory"));
                }
                validate_tree_no_links(&path)?;
                bundle = Some(path);
            }
            _ => return Err(invalid_update_path("foreign contents in update staging folder")),
        }
    }
    Ok(StagePlan { files, bundle })
}

fn record_error(first: &mut Option<io::Error>, error: io::Error) {
    if first.is_none() {
        *first = Some(error);
    }
}

fn remove_file_if_present(path: &Path, first_error: &mut Option<io::Error>) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => record_error(first_error, error),
    }
}

fn remove_dir_if_present(path: &Path, first_error: &mut Option<io::Error>) {
    match fs::remove_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => record_error(first_error, error),
    }
}

fn remove_tree_if_present(path: &Path, first_error: &mut Option<io::Error>) {
    match fs::remove_dir_all(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => record_error(first_error, error),
    }
}

/// Remove only the generated files of one confirmed update attempt: its
/// profiles, snapshot and sidecars, staged asset/helper, exchanged old macOS
/// bundle, and the attempt directories. Ownership and derived roots are
/// verified first; links, foreign contents and root mismatches are rejected.
/// The matching completed snapshot reference is released before any deletion.
/// Repeated removals tolerate missing files.
pub fn cleanup(paths: &Paths, install: &Install) -> io::Result<()> {
    cleanup_inner(paths, install, false)
}

/// Server-mode cleanup: the preserved previous executable and the staged
/// candidate copy live in the same private `.cv-update-<id>` directory, so
/// they are verified and removed with the rest of the confirmed attempt.
pub(crate) fn cleanup_server(paths: &Paths, install: &Install) -> io::Result<()> {
    cleanup_inner(paths, install, true)
}

fn cleanup_inner(paths: &Paths, install: &Install, allow_previous: bool) -> io::Result<()> {
    validate_install_ownership(paths, install)?;
    let target = Target::current().ok_or_else(|| invalid_update_path("unsupported update target"))?;
    let update_root = paths.backups.join("update");
    if let Some(metadata) = metadata_if_present(&update_root)?
        && !metadata.is_dir()
    {
        return Err(invalid_update_path("update recovery root is not a directory"));
    }
    let recovery_dir = update_root.join(&install.stage.id);
    let recovery = validate_recovery_dir(&recovery_dir)?;
    let stage_dir = update_download::stage_dir(&install.executable, target, &install.stage.id)
        .map_err(|_| invalid_update_path("invalid staging root"))?;
    let stage = validate_stage_dir_with_previous(&stage_dir, target, allow_previous)?;

    let snapshot = recovery_dir.join("database.sqlite");
    database::forget_update_snapshot(paths, &snapshot).map_err(io::Error::from)?;

    let mut first_error = None;
    for file in recovery.files {
        remove_file_if_present(&file, &mut first_error);
    }
    for file in recovery.profile_files {
        remove_file_if_present(&file, &mut first_error);
    }
    if let Some(profiles) = recovery.profiles_dir {
        remove_dir_if_present(&profiles, &mut first_error);
    }
    remove_dir_if_present(&recovery_dir, &mut first_error);
    let _ = fs::remove_dir(&update_root);

    for file in stage.files {
        remove_file_if_present(&file, &mut first_error);
    }
    if let Some(bundle) = stage.bundle {
        remove_tree_if_present(&bundle, &mut first_error);
    }
    remove_dir_if_present(&stage_dir, &mut first_error);

    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn finish_cleanup_record(paths: &Paths, install: &Install) -> Result<(), StandaloneError> {
    let mut state = updates::load_state(&paths.config);
    let matches = matches!(
        &state.phase,
        Phase::Installed { id, version } if *id == install.stage.id && *version == install.stage.version
    );
    if matches && state.cleanup.as_ref() == Some(install) {
        state.cleanup = None;
        updates::save_state(&paths.config, &state).map_err(StandaloneError::Io)?;
    }
    Ok(())
}

/// Confirm a successfully started update on its matched handoff boot:
/// atomically record `Installed`, clear the obsolete notice and persist the
/// cleanup record before deleting anything, then run cleanup and clear the
/// record on success. Cleanup errors leave the confirmed `Installed` state
/// and record intact for the next launch's retry; they never trigger a
/// reinstall or failure recovery.
pub fn complete(paths: &Paths, install: &Install) -> Result<(), StandaloneError> {
    validate_install_ownership(paths, install).map_err(StandaloneError::Io)?;
    let mut state = updates::load_state(&paths.config);
    let matches = matches!(
        &state.phase,
        Phase::Installing { install: active, .. } if active == install
    );
    if !matches {
        return Err(StandaloneError::BootFailed);
    }
    state.phase = Phase::Installed {
        id: install.stage.id.clone(),
        version: install.stage.version.clone(),
    };
    state.notice = None;
    state.cleanup = Some(install.clone());
    updates::save_state(&paths.config, &state).map_err(StandaloneError::Io)?;
    cleanup(paths, install).map_err(StandaloneError::Io)?;
    finish_cleanup_record(paths, install)
}

/// Retry a confirmed install's leftover cleanup on the next launch before a
/// new transfer may start. A cleanup error keeps the record and returns the
/// error to the caller (which only logs it); success clears the record while
/// leaving the confirmed `Installed` phase checkable again.
pub(super) fn retry_pending_cleanup(paths: &Paths) -> Result<bool, StandaloneError> {
    let state = updates::load_state(&paths.config);
    if !matches!(state.phase, Phase::Installed { .. }) {
        return Ok(false);
    }
    let Some(install) = state.cleanup.clone() else {
        return Ok(false);
    };
    validate_install_ownership(paths, &install).map_err(StandaloneError::Io)?;
    cleanup(paths, &install).map_err(StandaloneError::Io)?;
    finish_cleanup_record(paths, &install)?;
    Ok(true)
}

/// Snapshot the live database once into a fresh private attempt directory and
/// write one importable `cv.profile` file per saved CV.
pub async fn save_recovery(paths: &Paths, id: &str) -> Result<PathBuf, StandaloneError> {
    if !update_download::valid_id(id) {
        return Err(StandaloneError::ExportFailed);
    }
    let root = paths.backups.join("update");
    let dir = root.join(id);
    storage::checked(&root).map_err(|_| StandaloneError::ExportFailed)?;
    storage::checked(&dir).map_err(|_| StandaloneError::ExportFailed)?;
    create_update_root(&root)?;
    storage::private_dir(&dir).map_err(|_| StandaloneError::ExportFailed)?;

    let snapshot = dir.join("database.sqlite");
    database::snapshot(&paths.database, &snapshot)?;

    let conn = Connection::open_with_flags(
        &snapshot,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::ExportFailed)?;
    let profiles = backup::read_profiles(&conn)?;
    drop(conn);

    let profiles_dir = dir.join("profiles");
    storage::private_dir(&profiles_dir).map_err(|_| StandaloneError::ExportFailed)?;
    for record in profiles {
        let path = profiles_dir.join(format!("profile-{}.json", record.id));
        if fs::symlink_metadata(&path).is_ok() {
            return Err(StandaloneError::ExportFailed);
        }
        let bytes = serde_json::to_vec_pretty(&ProfileFile::from_draft(record.profile))
            .map_err(|_| StandaloneError::ExportFailed)?;
        if bytes.len() > cv_import::MAX_BYTES {
            return Err(StandaloneError::ExportFailed);
        }
        settings::write_private_atomic(&path, &bytes).map_err(StandaloneError::Io)?;
        let saved = fs::read(&path).map_err(StandaloneError::Io)?;
        cv_import::parse_profile(&saved)
            .await
            .map_err(|_| StandaloneError::ExportFailed)?;
    }
    Ok(snapshot)
}

fn create_update_root(root: &Path) -> Result<(), StandaloneError> {
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(StandaloneError::ExportFailed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = root.parent() {
                settings::ensure_private_dir(parent).map_err(|_| StandaloneError::ExportFailed)?;
            }
            storage::private_dir(root).map_err(|_| StandaloneError::ExportFailed)
        }
        Err(_) => Err(StandaloneError::ExportFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standalone::updates::Target;
    #[cfg(unix)]
    use sha2::{Digest as _, Sha256};
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    #[cfg(unix)]
    struct LaunchCase {
        _dir: tempfile::TempDir,
        paths: Paths,
        install: Install,
        helper: PathBuf,
    }

    #[cfg(unix)]
    fn launch_case() -> io::Result<LaunchCase> {
        let target = Target::current().ok_or_else(|| io::Error::other("unsupported target"))?;
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("config");
        settings::ensure_installation(&config)?;
        settings::mark_installation_ready(&config)?;
        let installation_id = settings::installation_id(&config)?;
        let roots = Roots {
            config: config.clone(),
            data: dir.path().join("data"),
            cache: dir.path().join("cache"),
            logs: dir.path().join("logs"),
        };
        let paths = Paths::resolve(&roots, &Settings::default())?;
        let id = "0123456789abcdef0123456789abcdef";
        let install_root = dir.path().join("Applications").join("CV Ünïcode #1");
        fs::create_dir_all(&install_root)?;
        let current = std::env::current_exe()?;
        let new_bytes = b"#!/bin/sh\nexit 0\n";
        let stage_dir = install_root.join(format!(".cv-update-{id}"));
        let (installed, stage) = if target.is_mac() {
            use std::io::Write as _;

            let installed = install_root.join("CV.app/Contents/MacOS/cv-rust");
            fs::create_dir_all(installed.parent().unwrap())?;
            fs::copy(&current, &installed)?;
            fs::create_dir(&stage_dir)?;
            fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700))?;
            let files = [
                ("CV.app/Contents/MacOS/cv-rust", new_bytes.as_slice(), 0o755),
                ("CV.app/Contents/Info.plist", b"<plist>new</plist>".as_slice(), 0o644),
                ("CV.app/Contents/Resources/CV.icns", b"icon".as_slice(), 0o644),
                ("CV.app/Contents/Resources/LICENSE.md", b"license".as_slice(), 0o644),
                (
                    "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md",
                    b"notices".as_slice(),
                    0o644,
                ),
            ];
            let mut archive = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
            for (name, contents, mode) in files {
                archive.start_file(name, zip::write::SimpleFileOptions::default().unix_permissions(mode))?;
                archive.write_all(contents)?;
                let path = stage_dir.join(name);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(&path, contents)?;
                fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
            }
            let mut asset_bytes = archive.finish()?.into_inner();
            for i in 0..asset_bytes.len().saturating_sub(4) {
                if &asset_bytes[i..i + 4] == b"PK\x01\x02" {
                    asset_bytes[i + 41] &= 0x0f;
                }
            }
            fs::write(stage_dir.join("asset"), &asset_bytes)?;
            let stage = Stage {
                id: id.to_owned(),
                version: "999.0.0".to_owned(),
                asset: target.asset_name().to_owned(),
                sha256: Sha256::digest(&asset_bytes).into(),
            };
            (installed, stage)
        } else {
            let installed = install_root.join("CV renamed ünïcode file");
            fs::copy(&current, &installed)?;
            fs::create_dir(&stage_dir)?;
            fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700))?;
            fs::write(stage_dir.join("asset"), new_bytes)?;
            fs::set_permissions(stage_dir.join("asset"), fs::Permissions::from_mode(0o755))?;
            let stage = Stage {
                id: id.to_owned(),
                version: "999.0.0".to_owned(),
                asset: target.asset_name().to_owned(),
                sha256: Sha256::digest(new_bytes).into(),
            };
            (installed, stage)
        };
        let owner_pid = std::process::id();
        let owner_started = supervisor::process_started(owner_pid);
        if owner_started == 0 {
            return Err(io::Error::other("process start time unavailable"));
        }
        let install = Install {
            stage: stage.clone(),
            executable: installed,
            installation_id,
            database: paths.database.clone(),
            backups: paths.backups.clone(),
            owner_pid,
            owner_started,
        };
        updates::save_state(
            &paths.config,
            &updates::UpdateState {
                version: 1,
                phase: Phase::Ready(stage),
                ..Default::default()
            },
        )?;
        let helper = stage_dir.join(HELPER_NAME);
        Ok(LaunchCase {
            _dir: dir,
            paths,
            install,
            helper,
        })
    }

    #[cfg(unix)]
    #[test]
    fn failed_launch_removes_helper_and_retry_reaches_same_check() -> Result<(), Box<dyn std::error::Error>> {
        let case = launch_case()?;
        let expected = updates::load_state(&case.paths.config).phase;
        fs::set_permissions(&case.install.executable, fs::Permissions::from_mode(0o000))?;

        let first = launch(&case.paths, &case.install);
        assert!(
            matches!(first, Err(StandaloneError::Io(ref error)) if error.kind() == io::ErrorKind::PermissionDenied),
            "post-copy unreadable installed binary fails: {first:?}"
        );
        assert!(!case.helper.exists(), "failed launch removes staged helper");
        assert_eq!(updates::load_state(&case.paths.config).phase, expected);

        let retry = launch(&case.paths, &case.install);
        assert!(
            matches!(retry, Err(StandaloneError::Io(ref error)) if error.kind() == io::ErrorKind::PermissionDenied),
            "retry must recreate helper and reach the same post-copy check, not AlreadyExists: {retry:?}"
        );
        assert!(!case.helper.exists());
        assert_eq!(updates::load_state(&case.paths.config).phase, expected);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn launch_rejects_state_not_matching_ready_stage() -> Result<(), Box<dyn std::error::Error>> {
        let case = launch_case()?;
        let mut other = case.install.stage.clone();
        other.id = "f".repeat(32);
        for phase in [
            Phase::Idle,
            Phase::Failed(updates::Failure::Network),
            Phase::Ready(other),
        ] {
            let state = updates::UpdateState {
                phase: phase.clone(),
                ..updates::load_state(&case.paths.config)
            };
            updates::save_state(&case.paths.config, &state)?;
            assert!(matches!(
                launch(&case.paths, &case.install),
                Err(StandaloneError::BootFailed)
            ));
            assert!(!case.helper.exists());
            assert_eq!(updates::load_state(&case.paths.config).phase, phase);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn failed_send_removes_helper_and_restores_ready_state() -> Result<(), Box<dyn std::error::Error>> {
        let case = launch_case()?;
        let ready = updates::load_state(&case.paths.config);
        let installing = updates::UpdateState {
            phase: Phase::Installing {
                install: case.install.clone(),
                helper_pid: 999_999,
                helper_started: 1,
            },
            ..ready.clone()
        };
        updates::save_state(&case.paths.config, &installing)?;
        fs::write(&case.helper, b"staged helper")?;
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let helper = StagedHelper::new(case.helper.clone());
        let result = abort_launch(
            &case.paths,
            &ready,
            &mut child,
            helper,
            io::Error::new(io::ErrorKind::BrokenPipe, "send failed"),
        );
        assert!(matches!(result, StandaloneError::Io(ref error) if error.kind() == io::ErrorKind::BrokenPipe));
        assert!(!case.helper.exists(), "failed send removes staged helper");
        assert_eq!(updates::load_state(&case.paths.config).phase, ready.phase);
        assert!(child.try_wait()?.is_some(), "failed send stops the helper child");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn failed_revert_keeps_installing_state_without_helper() -> Result<(), Box<dyn std::error::Error>> {
        let case = launch_case()?;
        let ready = updates::load_state(&case.paths.config);
        let installing = updates::UpdateState {
            phase: Phase::Installing {
                install: case.install.clone(),
                helper_pid: 999_999,
                helper_started: 1,
            },
            ..ready.clone()
        };
        updates::save_state(&case.paths.config, &installing)?;
        fs::write(&case.helper, b"staged helper")?;
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;

        let saved = case.paths.config.with_file_name("config-saved");
        fs::rename(&case.paths.config, &saved)?;
        fs::write(&case.paths.config, b"not a directory")?;
        let helper = StagedHelper::new(case.helper.clone());
        let result = abort_launch(
            &case.paths,
            &ready,
            &mut child,
            helper,
            io::Error::new(io::ErrorKind::BrokenPipe, "send failed"),
        );
        fs::remove_file(&case.paths.config)?;
        fs::rename(&saved, &case.paths.config)?;

        assert!(
            matches!(result, StandaloneError::Io(ref error) if error.kind() != io::ErrorKind::BrokenPipe),
            "revert save failure is returned explicitly: {result:?}"
        );
        assert!(!case.helper.exists(), "failed revert still removes staged helper");
        assert_eq!(updates::load_state(&case.paths.config).phase, installing.phase);
        assert!(
            child.try_wait()?.is_some(),
            "failed revert still stops the helper child"
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn write_bundle(root: &Path, executable: &[u8], plist: &[u8], marker: &[u8]) -> io::Result<()> {
        for (relative, bytes, mode) in [
            ("Contents/MacOS/cv-rust", executable, 0o755),
            ("Contents/Info.plist", plist, 0o644),
            ("Contents/Resources/marker", marker, 0o644),
        ] {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, bytes)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    }

    #[test]
    fn replacement_preserves_install_path() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("CV ünïcode folder #1");
        fs::create_dir_all(&root)?;
        let old_bytes = b"old executable bytes".to_vec();
        let new_bytes = b"new executable bytes".to_vec();

        let installed_executable = root.join("CV renamed ünïcode file with spaces");
        fs::write(&installed_executable, &old_bytes)?;
        let stage = root.join(".cv-update-0123456789abcdef0123456789abcdef");
        fs::create_dir_all(&stage)?;
        let candidate = stage.join("asset");
        fs::write(&candidate, &new_bytes)?;

        let rejected = replace_unit(&installed_executable, &stage.join("missing"), Target::LinuxX64);
        assert!(rejected.is_err());
        let bytes_after_rejected_swap = fs::read(&installed_executable)?;
        assert_eq!(bytes_after_rejected_swap, old_bytes);

        replace_unit(&installed_executable, &candidate, Target::LinuxX64)?;
        assert_eq!(std::fs::read(&installed_executable)?, new_bytes);
        assert_eq!(
            installed_executable.file_name(),
            Some(OsStr::new("CV renamed ünïcode file with spaces"))
        );

        #[cfg(target_os = "macos")]
        {
            let apps = root.join("Applications CV ünïcode #2");
            let installed_bundle = apps.join("CV.app");
            let stage_dir = apps.join(".cv-update-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
            let candidate_bundle = stage_dir.join("CV.app");
            let old_plist = b"<plist>old profile</plist>".to_vec();
            let new_plist = b"<plist>new profile</plist>".to_vec();
            write_bundle(&installed_bundle, &old_bytes, &old_plist, b"old resource")?;
            write_bundle(&candidate_bundle, &new_bytes, &new_plist, b"new resource")?;
            let installed_executable = installed_bundle.join("Contents/MacOS/cv-rust");
            let installed_plist = installed_bundle.join("Contents/Info.plist");

            let rejected = replace_unit(&installed_bundle, &stage_dir.join("missing"), Target::MacArm64);
            assert!(rejected.is_err());
            let bytes_after_rejected_swap = fs::read(&installed_executable)?;
            assert_eq!(bytes_after_rejected_swap, old_bytes);
            assert_eq!(std::fs::read(&installed_plist)?, old_plist);

            replace_unit(&installed_bundle, &candidate_bundle, Target::MacArm64)?;
            assert_eq!(std::fs::read(&installed_executable)?, new_bytes);
            assert_eq!(std::fs::read(&installed_plist)?, new_plist);
            assert_eq!(std::fs::read(candidate_bundle.join("Contents/Info.plist"))?, old_plist);
            assert_eq!(
                std::fs::read(candidate_bundle.join("Contents/MacOS/cv-rust"))?,
                old_bytes
            );
            assert_eq!(
                std::fs::read(candidate_bundle.join("Contents/Resources/marker"))?,
                b"old resource"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    fn cleanup_fixture() -> io::Result<(tempfile::TempDir, Paths, Install, PathBuf, PathBuf)> {
        let target = Target::current().ok_or_else(|| io::Error::other("unsupported target"))?;
        let dir = tempfile::tempdir()?;
        let roots = Roots {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
            cache: dir.path().join("cache"),
            logs: dir.path().join("logs"),
        };
        let paths = Paths::resolve(&roots, &Settings::default())?;
        settings::ensure_installation(&paths.config)?;
        let installation_id = settings::installation_id(&paths.config)?;
        std::fs::create_dir_all(&paths.backups)?;
        let installed = if target.is_mac() {
            let path = dir.path().join("Applications/CV.app/Contents/MacOS/cv-rust");
            std::fs::create_dir_all(path.parent().expect("bundle parent"))?;
            path
        } else {
            let parent = dir.path().join("Applications");
            std::fs::create_dir_all(&parent)?;
            parent.join("CV")
        };
        fs::write(&installed, b"installed fixture")?;
        let id = "cd".repeat(16);
        let stage_dir = update_download::stage_dir(&installed, target, &id).map_err(io::Error::other)?;
        fs::create_dir_all(&stage_dir)?;
        fs::write(stage_dir.join("asset"), b"asset")?;
        fs::write(stage_dir.join("helper"), b"helper")?;
        let recovery_dir = paths.backups.join("update").join(&id);
        let profiles = recovery_dir.join("profiles");
        fs::create_dir_all(&profiles)?;
        fs::write(recovery_dir.join("database.sqlite"), b"snapshot")?;
        fs::write(recovery_dir.join("database.sqlite-wal"), b"wal")?;
        fs::write(profiles.join("profile-1.json"), b"{}")?;
        let install = Install {
            stage: Stage {
                id,
                version: "1.10.0".to_owned(),
                asset: target.asset_name().to_owned(),
                sha256: [0; 32],
            },
            executable: installed,
            installation_id,
            database: paths.database.clone(),
            backups: paths.backups.clone(),
            owner_pid: 1,
            owner_started: 1,
        };
        Ok((dir, paths, install, stage_dir, recovery_dir))
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_rejects_foreign_linked_and_mismatched_roots() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let (_dir, paths, install, stage_dir, recovery_dir) = cleanup_fixture()?;
        let manual_backup = paths.backups.join("manual-backup.sqlite");
        let manual_json = paths.backups.join("manual-export.json");
        let sentinel = paths.data.join("sentinel.txt");
        fs::create_dir_all(&paths.data)?;
        fs::write(&manual_backup, b"manual backup")?;
        fs::write(&manual_json, b"manual json")?;
        fs::write(&sentinel, b"precious")?;

        let mut mismatched = install.clone();
        mismatched.backups = paths.data.join("other-backups");
        assert!(cleanup(&paths, &mismatched).is_err());
        assert!(recovery_dir.join("profiles/profile-1.json").is_file());
        assert!(stage_dir.join("asset").is_file());

        let foreign = recovery_dir.join("foreign.txt");
        fs::write(&foreign, b"foreign")?;
        assert!(cleanup(&paths, &install).is_err());
        assert!(foreign.is_file(), "foreign contents rejected, not deleted");
        assert!(recovery_dir.join("database.sqlite").is_file());
        fs::remove_file(&foreign)?;

        let linked_profile = recovery_dir.join("profiles/profile-2.json");
        symlink(&sentinel, &linked_profile)?;
        assert!(cleanup(&paths, &install).is_err(), "links are rejected");
        assert_eq!(fs::read(&sentinel)?, b"precious");
        assert!(fs::symlink_metadata(&linked_profile)?.file_type().is_symlink());
        fs::remove_file(&linked_profile)?;

        cleanup(&paths, &install)?;
        assert!(!stage_dir.exists() && !recovery_dir.exists());
        assert!(!paths.backups.join("update").exists());
        assert!(!recovery_dir.join("database.sqlite-wal").exists());
        assert!(manual_backup.is_file() && manual_json.is_file() && sentinel.is_file());
        cleanup(&paths, &install)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn failed_update_ui_has_recovery_link_and_local_redirect() -> io::Result<()> {
        let (_dir, paths, install, _stage_dir, recovery_dir) = cleanup_fixture()?;
        let state = updates::UpdateState {
            version: 1,
            notice: Some(updates::UpdateNotice {
                version: "1.10.0".to_owned(),
                notes_url: "https://github.com/owner/cv/releases/tag/v1.10.0".to_owned(),
                download_url: "https://github.com/owner/cv/releases/download/v1.10.0/asset".to_owned(),
            }),
            ..Default::default()
        };
        let link = failure_link(&state, &install.stage);
        assert_eq!(link, "https://github.com/owner/cv/releases/tag/v1.10.0");
        let text = failure_text(&recovery_dir, &link);
        assert!(text.contains("Update could not be completed."));
        assert!(text.contains(&recovery_dir.display().to_string()));
        assert!(text.contains(&link));

        let generation = "dddddddddddddddddddddddddddddddd";
        let generation_dir = paths.config.join("generations").join(generation);
        fs::create_dir_all(&generation_dir)?;
        fs::write(
            generation_dir.join(crate::standalone::control::GENERATION_FILE),
            serde_json::json!({"version": 1, "generation": generation}).to_string(),
        )?;

        let dispatched = std::cell::RefCell::new(Vec::new());
        let recorder = |path: &Path| -> Result<(), StandaloneError> {
            dispatched.borrow_mut().push(path.to_path_buf());
            Ok(())
        };
        handle_failure_action(
            FailureAction::OpenRecovery,
            &paths.config,
            &recovery_dir,
            &link,
            &recorder,
        )
        .map_err(io::Error::from)?;
        assert_eq!(dispatched.borrow().as_slice(), std::slice::from_ref(&recovery_dir));
        handle_failure_action(FailureAction::Download, &paths.config, &recovery_dir, &link, &recorder)
            .map_err(io::Error::from)?;
        let recorded = dispatched.borrow().clone();
        assert_eq!(recorded.len(), 2);
        let redirect = &recorded[1];
        assert_ne!(redirect, &Path::new(&link));
        assert!(redirect.is_file(), "redirect document is local");
        let html = fs::read_to_string(redirect)?;
        assert!(html.contains("http-equiv=\"refresh\""), "{html}");
        assert!(html.contains(&link), "{html}");
        assert!(!html.contains("<script"), "{html}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn helper_watch_requires_matching_installed_or_reports_child_exit() -> io::Result<()> {
        let target = Target::current().ok_or_else(|| io::Error::other("unsupported target"))?;
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("config");
        fs::create_dir_all(&config)?;
        let stage = Stage {
            id: "ef".repeat(16),
            version: "1.10.0".to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: [0; 32],
        };
        let install = Install {
            stage: stage.clone(),
            executable: dir.path().join("installed"),
            installation_id: "id".to_owned(),
            database: dir.path().join("database.sqlite"),
            backups: dir.path().join("backups"),
            owner_pid: 1,
            owner_started: 1,
        };
        updates::save_state(
            &config,
            &updates::UpdateState {
                version: 1,
                phase: Phase::Installed {
                    id: stage.id.clone(),
                    version: stage.version.clone(),
                },
                ..Default::default()
            },
        )?;
        let mut sleeper = Command::new("/bin/sleep").arg("30").stdin(Stdio::null()).spawn()?;
        assert_eq!(
            watch_installed(&config, &install, &mut sleeper),
            WatchOutcome::Installed
        );
        let _ = sleeper.kill();
        let _ = sleeper.wait();

        let wrong_config = dir.path().join("wrong-config");
        fs::create_dir_all(&wrong_config)?;
        updates::save_state(
            &wrong_config,
            &updates::UpdateState {
                version: 1,
                phase: Phase::Installed {
                    id: "ab".repeat(16),
                    version: stage.version.clone(),
                },
                ..Default::default()
            },
        )?;
        let mut exiting = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .spawn()?;
        assert_eq!(
            watch_installed(&wrong_config, &install, &mut exiting),
            WatchOutcome::ChildExited
        );
        let mut early = Command::new("/bin/sh")
            .args(["-c", "exit 1"])
            .stdin(Stdio::null())
            .spawn()?;
        let empty_config = dir.path().join("empty-config");
        fs::create_dir_all(&empty_config)?;
        assert_eq!(
            watch_installed(&empty_config, &install, &mut early),
            WatchOutcome::ChildExited
        );
        Ok(())
    }
}
