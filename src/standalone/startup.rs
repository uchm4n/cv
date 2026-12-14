use std::path::Path;

use super::StandaloneError;
use super::settings::{Settings, SettingsApplyError};

/// Per-user login-startup registration. The production backend drives
/// the OS mechanism (LaunchAgent on macOS, the per-user Run key on
/// Windows, XDG autostart on Linux) with `--login-startup` as the only
/// argument; tests substitute a recording backend and never touch the
/// real OS startup configuration.
pub trait StartupBackend {
    fn set_enabled(&self, enabled: bool, executable: &Path) -> Result<(), StandaloneError>;
}

pub struct AutoLaunchBackend;

impl StartupBackend for AutoLaunchBackend {
    fn set_enabled(&self, enabled: bool, executable: &Path) -> Result<(), StandaloneError> {
        let auto = auto_launch::AutoLaunchBuilder::new()
            .set_app_name("CV")
            .set_app_path(&executable.to_string_lossy())
            .set_args(&["--login-startup"])
            .build()
            .map_err(|_| StandaloneError::BootFailed)?;
        if enabled { auto.enable() } else { auto.disable() }.map_err(|_| StandaloneError::BootFailed)
    }
}

pub fn set_enabled(enabled: bool, executable: &Path) -> Result<(), StandaloneError> {
    set_enabled_with(&AutoLaunchBackend, enabled, executable)
}

pub fn set_enabled_with<B: StartupBackend>(
    backend: &B,
    enabled: bool,
    executable: &Path,
) -> Result<(), StandaloneError> {
    backend.set_enabled(enabled, executable)
}

/// Register a preference transition with the OS, for callers that
/// commit settings themselves afterwards (the web handler). Returns
/// whether a registration call was made; unchanged intent registers
/// nothing. On `Err` the caller must not commit the preference.
pub fn register_transition_with<B: StartupBackend>(
    backend: &B,
    executable: &Path,
    previous: bool,
    target: bool,
) -> Result<bool, StandaloneError> {
    if previous == target {
        return Ok(false);
    }
    backend.set_enabled(target, executable)?;
    Ok(true)
}

/// Best-effort inverse of `register_transition_with`, used when the
/// settings commit that followed a transition fails.
pub fn rollback_transition_with<B: StartupBackend>(backend: &B, executable: &Path, previous: bool) {
    let _ = backend.set_enabled(previous, executable);
}

/// Re-register the current executable path (the application may have
/// been moved since registration). Callers invoke this at boot only
/// when the preference is already on.
pub fn refresh_with<B: StartupBackend>(backend: &B, executable: &Path) -> Result<(), StandaloneError> {
    backend.set_enabled(true, executable)
}

pub fn refresh_registration(config: &Path, executable: &Path) -> Result<bool, StandaloneError> {
    refresh_registration_with(&AutoLaunchBackend, config, executable)
}

/// Boot refresh under the shared transition lock: the preference is
/// re-read fresh inside the lock, so a concurrent browser disable
/// that landed after any stale snapshot is never overwritten back
/// on. Returns whether a registration call was made.
pub fn refresh_registration_with<B: StartupBackend>(
    backend: &B,
    config: &Path,
    executable: &Path,
) -> Result<bool, StandaloneError> {
    let _guard = transition_guard(config)?;
    let current = load_or_default(config)?;
    if current.login_startup {
        backend.set_enabled(true, executable)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn load_or_default(config: &Path) -> Result<Settings, StandaloneError> {
    match Settings::load(config) {
        Ok(settings) => Ok(settings),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

fn apply_error(error: SettingsApplyError) -> StandaloneError {
    error.into()
}

/// Serialize every login-startup transition (tray toggle, web save,
/// reset, rollback) on one lock file in the config root. The guard is
/// held across register → settings commit (whose write rechecks the
/// revision under the settings lock) → rollback, so a losing
/// concurrent save can never roll back the winner's registration.
/// Dropping the guard releases the lock.
pub fn transition_guard(config: &Path) -> Result<std::fs::File, StandaloneError> {
    super::settings::ensure_private_dir(config).map_err(StandaloneError::Io)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let lock = options.open(config.join("startup.lock")).map_err(StandaloneError::Io)?;
    lock.lock().map_err(StandaloneError::Io)?;
    Ok(lock)
}

/// Checked transition shared by the web handler (general + reset):
/// under the transition lock, reload the current preference, register
/// the target with the OS, then run the caller's revision-checked
/// commit. On commit failure the registration rolls back to the
/// preference reloaded *inside* the lock — i.e. the current winner's
/// intent, never a stale snapshot's.
pub fn with_startup_transition_with<B, F>(
    backend: &B,
    config: &Path,
    executable: &Path,
    target: bool,
    commit: F,
) -> Result<Settings, StandaloneError>
where
    B: StartupBackend,
    F: FnOnce() -> Result<Settings, SettingsApplyError>,
{
    let _guard = transition_guard(config)?;
    let current = load_or_default(config)?;
    let registered = register_transition_with(backend, executable, current.login_startup, target)?;
    match commit() {
        Ok(settings) => Ok(settings),
        Err(error) => {
            if registered {
                rollback_transition_with(backend, executable, current.login_startup);
            }
            Err(error.into())
        }
    }
}

pub fn toggle_startup(config: &Path, executable: &Path) -> Result<Settings, StandaloneError> {
    toggle_startup_with(&AutoLaunchBackend, config, executable)
}

/// Registration success is checked before committing state: the OS
/// registration flips first, then the preference commits through the
/// same revision-guarded write as the web handler. A failed commit
/// rolls the registration back to the prior intent.
pub fn toggle_startup_with<B: StartupBackend>(
    backend: &B,
    config: &Path,
    executable: &Path,
) -> Result<Settings, StandaloneError> {
    // Hold the transition lock across register/commit/rollback so a
    // concurrent web save serializes behind the tray toggle instead
    // of racing its registration.
    let _guard = transition_guard(config)?;
    for attempt in 0..2 {
        let current = load_or_default(config)?;
        let target = !current.login_startup;
        register_transition_with(backend, executable, current.login_startup, target)?;
        let committed = Settings::apply_general(config, |settings| settings.login_startup = target);
        match committed {
            Ok(settings) => return Ok(settings),
            Err(SettingsApplyError::RevisionConflict) if attempt == 0 => {
                rollback_transition_with(backend, executable, current.login_startup);
            }
            Err(error) => {
                rollback_transition_with(backend, executable, current.login_startup);
                return Err(apply_error(error));
            }
        }
    }
    Err(StandaloneError::RevisionConflict)
}
