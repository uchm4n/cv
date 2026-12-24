use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::StandaloneError;
use super::ports::Ports;
use super::settings;

pub const ACTIVE_GENERATION_FILE: &str = "active-generation";
pub(crate) const ACTIVE_ATTEMPT_FILE: &str = "active-attempt";
pub const GENERATIONS_DIR: &str = "generations";
pub const GENERATION_FILE: &str = "generation.json";
pub const INBOX_DIR: &str = "inbox";
// Retained name for the inbox directory contract in `supervisor.rs`.
pub const CONTROL_FILE: &str = "control.json";
pub const STATUS_FILE: &str = "status.json";
pub const PIDS_FILE: &str = "pids.json";
const MAX_MESSAGE_BYTES: usize = 4096;
const MAX_GENERATION_BYTES: usize = 128;
const MESSAGE_VERSION: u32 = 1;
const MESSAGE_SUFFIX: &str = ".msg";

/// A tray or launcher action for the serving generation. The payload is a
/// fixed enum: control messages never carry commands or paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    OpenDashboard,
    OpenCv,
    OpenSettings,
    /// Flip the scheduled-scans preference through the settings
    /// revision API (tray check item; the scheduler reads the file).
    ToggleScheduled,
    /// Open the dedicated automation browser profile.
    OpenBrowser,
    Restart,
    OpenData,
    OpenLogs,
    OpenStorage(super::storage::StorageKind),
    Relocate(super::storage::StorageKind),
    ClearCache,
    /// Flip login-startup registration + preference atomically from
    /// the supervisor (registration success precedes the write).
    ToggleStartup,
    /// Show update information in Settings (the About surface).
    ShowUpdate,
    /// Run an update check now. The supervisor owns the request; a
    /// manual check bypasses the 24 h interval but never the opt-out
    /// or a server retry deadline, and never downloads anything.
    CheckUpdates,
    /// Download the displayed stable release in the background. The
    /// supervisor binds the version to its own fresh notice and owns
    /// the only transfer.
    DownloadUpdate(super::updates::ReleaseKey),
    /// Explicit owner authorization to install the prepared release of
    /// this version. The supervisor rechecks Ready, key, repository,
    /// settings, staged bytes, write access and the unlocked owner before
    /// draining and handing off to the temporary helper. Ordinary
    /// restarts and quits never install.
    InstallUpdate(super::updates::ReleaseKey),
    /// Dismiss the currently selected update version until a newer
    /// stable release appears.
    DismissUpdate(super::updates::ReleaseKey),
    /// Export a portable workspace archive. The supervisor owns the
    /// native Save dialog; the message itself carries no path.
    ExportWorkspace,
    /// Choose a workspace archive natively and validate + preview it
    /// (read-only). The supervisor owns the file dialog and the
    /// resulting pending-preview record; the message carries no path.
    InspectWorkspace,
    /// Confirm replacement from the stored preview. The supervisor
    /// re-verifies owner, archive digest, and settings revision from
    /// its own pending record before acting; the message carries no
    /// path, digest, or revision of its own.
    ConfirmRestore,
    /// Respawn any service that is not currently running.
    Retry,
    Quit,
    /// Deliberate force-quit of an in-progress drain.
    ForceQuit,
}

impl Action {
    /// Whether the action stays available while the workspace is
    /// locked. Dashboard reopen is the reauthentication path (ticket
    /// exchange or the login page mints the replacement session), so
    /// it — plus lifecycle recovery and exit — stays reachable; every
    /// other destination, OS-open, and preference action is privileged
    /// and blocked until a valid session exists again.
    pub fn allowed_when_locked(self) -> bool {
        matches!(
            self,
            Action::OpenDashboard | Action::Retry | Action::Restart | Action::Quit | Action::ForceQuit
        )
    }

    /// Server foreground inbox allowlist, also enforced by HTTP service
    /// actions before anything is enqueued. Only internal retry, graceful
    /// service restart, update metadata checks, downloads and dismissal
    /// are accepted; every GUI, filesystem, workspace-transfer,
    /// installation and exit action is denied by default. Process
    /// signals bypass this user-action gate.
    pub fn allowed_on_server(self) -> bool {
        matches!(
            self,
            Action::Retry
                | Action::Restart
                | Action::CheckUpdates
                | Action::DownloadUpdate(_)
                | Action::InstallUpdate(_)
                | Action::DismissUpdate(_)
                | Action::ConfirmRestore
        )
    }
}

/// One managed service in the public status. Names and liveness only: no
/// pids, paths, or secrets ever reach this type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub name: String,
    pub running: bool,
}

/// Serialized browser health category reported by the supervisor probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserState {
    Ready,
    Missing,
    #[default]
    Unavailable,
}

/// Public-safe live browser health: liveness, category and canonical display
/// name only. Never PIDs, paths, profile locations or CDP endpoints.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserCheck {
    pub running: bool,
    pub state: BrowserState,
    pub display: Option<String>,
}

/// Public-safe runtime snapshot. Generation and revision are configuration
/// identity, ports are the effective loopback ports, services are names
/// and liveness flags only.
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub generation: String,
    pub ports: Ports,
    pub services: Vec<ServiceStatus>,
    pub revision: u64,
    /// The workspace is locked (password on with no owner session).
    /// Drives tray menu gating; never carries credential material.
    #[serde(default)]
    pub locked: bool,
    /// A drain (quit/restart in progress) is in flight.
    #[serde(default)]
    pub busy: bool,
    /// Authoritative preference mirrors for tray check state, read
    /// fresh from settings on every supervisor status publication.
    #[serde(default = "default_true")]
    pub scheduled_scans: bool,
    #[serde(default)]
    pub login_startup: bool,
    /// Version of a visible (non-dismissed) update notice, if any.
    /// Version string only: no URLs or titles reach the tray surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_version: Option<String>,
    /// Unix seconds of the newest fetch across enabled scan sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_checked_at: Option<i64>,
    /// Latest supervised browser health, independent of owner session state.
    #[serde(default)]
    pub browser: BrowserCheck,
}

#[derive(Serialize, Deserialize)]
struct Message {
    version: u32,
    generation: String,
    action: Action,
}

/// Messages claimed from the inbox during one receive pass.
pub(crate) struct Received {
    pub actions: Vec<Action>,
    pub rejected: usize,
}

/// Sends actions to the serving supervisor through the private control
/// inbox of the active generation. Every message is a uniquely named
/// atomic file, so an `Open` can never overwrite a `Quit`/`Restart` (or
/// the reverse), and a receiver claims files by rename so it can never
/// delete a message written after its listing.
pub struct Control {
    config: PathBuf,
}

impl Control {
    pub fn new(config: PathBuf) -> Self {
        Self { config }
    }

    pub fn send(&self, action: Action) -> Result<(), StandaloneError> {
        let generation = active_generation(&self.config)?;
        let dir = generation_dir(&self.config, &generation)?;
        // Delivery requires a live owner for exactly this generation: a
        // marker left by a crashed supervisor is not a delivery target.
        validate_live_owner(&dir, &generation)?;
        let inbox = dir.join(INBOX_DIR);
        settings::ensure_private_dir(&inbox).map_err(StandaloneError::Io)?;
        let message = Message {
            version: MESSAGE_VERSION,
            generation,
            action,
        };
        let mut bytes = serde_json::to_vec(&message).map_err(|_| StandaloneError::InvalidControl)?;
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(StandaloneError::InvalidControl);
        }
        bytes.push(b'\n');
        settings::write_private_atomic(&inbox.join(message_name()), &bytes).map_err(StandaloneError::Io)
    }

    /// Bounded publication handshake for a second launcher: retry until
    /// the owner publishes its generation marker or the deadline passes.
    pub fn send_wait(&self, action: Action, timeout: std::time::Duration) -> Result<(), StandaloneError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.send(action) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(error);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }
}

fn validate_live_owner(dir: &Path, generation: &str) -> Result<(), StandaloneError> {
    #[derive(Deserialize)]
    struct Marker {
        version: u32,
        generation: String,
        owner_pid: u32,
        owner_started: u64,
    }
    let path = dir.join(GENERATION_FILE);
    reject_link(&path)?;
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .map_err(|_| StandaloneError::InvalidControl)?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| StandaloneError::InvalidControl)?;
    if bytes.len() > 64 * 1024 {
        return Err(StandaloneError::InvalidControl);
    }
    let marker: Marker = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidControl)?;
    if marker.version != 1 || marker.generation != generation || marker.owner_started == 0 {
        return Err(StandaloneError::InvalidControl);
    }
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .map_err(|_| StandaloneError::InvalidControl)?;
    let alive = system
        .process(sysinfo::Pid::from(marker.owner_pid as usize))
        .is_some_and(|process| process.start_time() == marker.owner_started);
    if !alive {
        return Err(StandaloneError::InvalidControl);
    }
    Ok(())
}

fn message_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let mut random = [0u8; 8];
    let _ = getrandom::fill(&mut random);
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{nanos:020}-{suffix}{MESSAGE_SUFFIX}")
}

/// The generation a second launcher should signal: the contents of the
/// stable active marker, validated as a plain generation id.
pub(crate) fn active_generation(config: &Path) -> Result<String, StandaloneError> {
    let path = config.join(ACTIVE_GENERATION_FILE);
    reject_link(&path)?;
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .map_err(|_| StandaloneError::InvalidControl)?
        .take((MAX_GENERATION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| StandaloneError::InvalidControl)?;
    if bytes.len() > MAX_GENERATION_BYTES {
        return Err(StandaloneError::InvalidControl);
    }
    let generation = String::from_utf8(bytes).map_err(|_| StandaloneError::InvalidControl)?;
    let generation = generation.trim();
    if !valid_generation_id(generation) {
        return Err(StandaloneError::InvalidControl);
    }
    Ok(generation.to_owned())
}

pub(crate) fn generation_dir(config: &Path, generation: &str) -> Result<PathBuf, StandaloneError> {
    if !valid_generation_id(generation) {
        return Err(StandaloneError::InvalidControl);
    }
    let dir = config.join(GENERATIONS_DIR).join(generation);
    reject_link(&dir)?;
    if !dir.is_dir() {
        return Err(StandaloneError::InvalidControl);
    }
    Ok(dir)
}

pub(crate) fn valid_generation_id(generation: &str) -> bool {
    !generation.is_empty()
        && generation.len() <= 64
        && generation
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub(crate) fn admitted(config: &Path, generation: &str, attempt: &str) -> bool {
    active_generation(config).is_ok_and(|active| active == generation)
        && generation_dir(config, generation).is_ok_and(|dir| {
            let marker = dir.join(ACTIVE_ATTEMPT_FILE);
            marker
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() <= 20)
                && std::fs::read_to_string(marker).is_ok_and(|active| active == attempt)
        })
}

pub(crate) fn web_admitted() -> bool {
    use crate::config::services::{StandaloneBoot, local_config_dir, local_generation};
    let config = laravel::config();
    let Some(attempt) = &config.section::<StandaloneBoot>().attempt else {
        return true;
    };
    local_config_dir()
        .zip(local_generation())
        .is_some_and(|(path, generation)| admitted(&path, &generation, attempt))
}

/// Claim and consume every pending message for `generation`, in name
/// (arrival) order. Claiming is an atomic rename to a unique claimed
/// name: only the claimed file is read and deleted, so a message that
/// arrives after listing is never touched. Linked or malformed claimed
/// files are deleted without being followed or opened.
pub(crate) fn receive_all(dir: &Path, generation: &str) -> Result<Received, StandaloneError> {
    let inbox = dir.join(INBOX_DIR);
    let mut names: Vec<String> = match std::fs::read_dir(&inbox) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(MESSAGE_SUFFIX))
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    names.sort();

    let mut received = Received {
        actions: Vec::new(),
        rejected: 0,
    };
    for name in names {
        let claimed = inbox.join(format!("{name}.claimed-{}", claim_suffix()));
        if std::fs::rename(inbox.join(&name), &claimed).is_err() {
            continue;
        }
        match read_claimed(&claimed, generation) {
            Some(action) => received.actions.push(action),
            None => received.rejected += 1,
        }
        let _ = std::fs::remove_file(&claimed);
    }
    Ok(received)
}

fn read_claimed(path: &Path, generation: &str) -> Option<Action> {
    // A claimed symlink is deleted by the caller without ever opening it.
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take((MAX_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_MESSAGE_BYTES {
        return None;
    }
    let message: Message = serde_json::from_slice(&bytes).ok()?;
    if message.version != MESSAGE_VERSION || message.generation != generation {
        return None;
    }
    Some(message.action)
}

fn claim_suffix() -> String {
    let mut random = [0u8; 8];
    let _ = getrandom::fill(&mut random);
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn reject_link(path: &Path) -> Result<(), StandaloneError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(StandaloneError::InvalidControl),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(StandaloneError::InvalidControl),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let generation = "a".repeat(32);
        let gen_dir = config.join(GENERATIONS_DIR).join(&generation);
        std::fs::create_dir_all(gen_dir.join(INBOX_DIR)).expect("inbox");
        std::fs::write(config.join(ACTIVE_GENERATION_FILE), format!("{generation}\n")).expect("marker");
        let system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
        )
        .expect("sysinfo");
        let started = system
            .process(sysinfo::Pid::from(std::process::id() as usize))
            .expect("own process")
            .start_time();
        std::fs::write(
            gen_dir.join(GENERATION_FILE),
            serde_json::json!({
                "version": 1, "generation": generation,
                "owner_pid": std::process::id(), "owner_started": started,
            })
            .to_string(),
        )
        .expect("generation marker");
        (dir, config, generation)
    }

    #[test]
    fn send_to_dead_owner_generation_is_not_delivery() {
        let (dir, config, generation) = fixture();
        let gen_dir = config.join(GENERATIONS_DIR).join(&generation);
        std::fs::write(
            gen_dir.join(GENERATION_FILE),
            serde_json::json!({
                "version": 1, "generation": generation,
                "owner_pid": 4_000_000_000u64, "owner_started": 1,
            })
            .to_string(),
        )
        .expect("dead marker");
        let result = Control::new(config.clone()).send(Action::OpenDashboard);
        assert!(matches!(result, Err(StandaloneError::InvalidControl)));
        assert_eq!(
            std::fs::read_dir(gen_dir.join(INBOX_DIR)).expect("inbox").count(),
            0,
            "nothing written into a crashed generation's inbox"
        );
        drop(dir);
    }

    #[test]
    fn unique_messages_preserve_order_and_never_overwrite() {
        let (_dir, config, generation) = fixture();
        let control = Control::new(config.clone());
        control.send(Action::OpenDashboard).expect("open");
        control.send(Action::Quit).expect("quit");
        control.send(Action::Restart).expect("restart");

        let gen_dir = generation_dir(&config, &generation).expect("gen dir");
        let received = receive_all(&gen_dir, &generation).expect("receive");
        assert_eq!(received.actions, [Action::OpenDashboard, Action::Quit, Action::Restart]);
        assert_eq!(received.rejected, 0);
        assert_eq!(std::fs::read_dir(gen_dir.join(INBOX_DIR)).expect("inbox").count(), 0);
    }

    #[test]
    fn linked_message_is_consumed_without_following_it() {
        let (_dir, config, generation) = fixture();
        let victim = config.join("victim.txt");
        std::fs::write(&victim, b"precious").expect("victim");
        let inbox = config.join(GENERATIONS_DIR).join(&generation).join(INBOX_DIR);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&victim, inbox.join("00000000000000000001-00.msg")).expect("link");
        Control::new(config.clone()).send(Action::OpenDashboard).expect("open");

        let gen_dir = generation_dir(&config, &generation).expect("gen dir");
        let received = receive_all(&gen_dir, &generation).expect("receive");
        assert_eq!(received.actions, [Action::OpenDashboard]);
        assert_eq!(std::fs::read(&victim).expect("victim intact"), b"precious");
        assert_eq!(std::fs::read_dir(gen_dir.join(INBOX_DIR)).expect("inbox").count(), 0);
    }

    #[test]
    fn server_action_allowlist_is_minimal() {
        let key = [1, 10, 0];
        for allowed in [
            Action::Retry,
            Action::Restart,
            Action::CheckUpdates,
            Action::DownloadUpdate(key),
            Action::InstallUpdate(key),
            Action::DismissUpdate(key),
            Action::ConfirmRestore,
        ] {
            assert!(allowed.allowed_on_server(), "{allowed:?} stays allowed");
        }
        for denied in [
            Action::OpenDashboard,
            Action::OpenCv,
            Action::OpenSettings,
            Action::ToggleScheduled,
            Action::OpenBrowser,
            Action::OpenData,
            Action::OpenLogs,
            Action::OpenStorage(super::super::storage::StorageKind::Data),
            Action::Relocate(super::super::storage::StorageKind::Data),
            Action::ClearCache,
            Action::ToggleStartup,
            Action::ShowUpdate,
            Action::ExportWorkspace,
            Action::InspectWorkspace,
            Action::Quit,
            Action::ForceQuit,
        ] {
            assert!(!denied.allowed_on_server(), "{denied:?} is denied in server mode");
        }
    }

    #[test]
    fn stale_generation_message_is_rejected_and_consumed() {
        let (_dir, config, generation) = fixture();
        let inbox = config.join(GENERATIONS_DIR).join(&generation).join(INBOX_DIR);
        let stale = Message {
            version: MESSAGE_VERSION,
            generation: "b".repeat(32),
            action: Action::Quit,
        };
        std::fs::write(
            inbox.join("00000000000000000001-00.msg"),
            serde_json::to_vec(&stale).expect("msg"),
        )
        .expect("write stale");

        let gen_dir = generation_dir(&config, &generation).expect("gen dir");
        let received = receive_all(&gen_dir, &generation).expect("receive");
        assert!(received.actions.is_empty());
        assert_eq!(received.rejected, 1);
        assert_eq!(std::fs::read_dir(gen_dir.join(INBOX_DIR)).expect("inbox").count(), 0);
    }
}
