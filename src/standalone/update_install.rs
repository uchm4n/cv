use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::backup;
use super::child;
use super::database;
use super::settings::{self, Settings};
use super::storage;
use super::supervisor::{self, ProcessState};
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
pub struct Install {
    pub(super) stage: Stage,
    pub(super) executable: PathBuf,
    pub(super) installation_id: String,
    pub(super) database: PathBuf,
    pub(super) backups: PathBuf,
    pub(super) owner_pid: u32,
    pub(super) owner_started: u64,
}

/// Copy the running executable into the staged release's helper location and
/// hand the validated attempt to it over stdin.
#[allow(dead_code)]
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
    let target = Target::current().ok_or(StandaloneError::BootFailed)?;
    let current =
        update_download::install_unit(&install.executable, target).map_err(|_| StandaloneError::BootFailed)?;
    let candidate = update_download::verify_staged(&install.executable, target, &install.stage)
        .map_err(|_| StandaloneError::BootFailed)?;
    replace_unit(&current, &candidate, target).map_err(StandaloneError::Io)?;
    drop(lock);
    relaunch(&install.executable, &install.stage.id)?;
    Ok(())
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

fn relaunch(executable: &Path, id: &str) -> Result<(), StandaloneError> {
    let mut command = Command::new(executable);
    strip_markers(&mut command);
    command
        .env(UPDATE_ATTEMPT_ENV, id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().map_err(StandaloneError::Io)?;
    Ok(())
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

#[allow(dead_code)]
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
}
