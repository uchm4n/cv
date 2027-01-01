use std::any::Any;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::StandaloneError;
use super::assets;
use super::child::{self, ChildConfig, Liveness};
use super::control::{self, Action, BrowserCheck, BrowserState, RuntimeStatus, ServiceStatus};
use super::credentials::{self, CredentialStore};
use super::database;
use super::handoff::Destination;
use super::paths::Paths;
use super::ports::Ports;
use super::server::{self, Launch, ServerConfig};
use super::settings::{self, InstallationSecrets};
use super::{Control, Roots, Settings, startup, storage, tray};
use crate::config::services::canonical_display;
use crate::services::browser::{BrowserHandle, BrowserSettings, BrowserWindow, owned_browser};

const ACCOUNT_LOCK_FILE: &str = "supervisor.lock";
const LOG_FILE: &str = "supervisor.log";
const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_GENERATION_ATTEMPTS: usize = 3;
const READINESS_TIMEOUT: Duration = Duration::from_secs(30);
const BROWSER_CHECK_INTERVAL: Duration = Duration::from_secs(30);
const BROWSER_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const TRANSFER_HELPER_TIMEOUT: Duration = Duration::from_secs(35 * 60);

/// One supervisor-owned one-shot archive helper (export or inspect).
/// Keep at most one: the monitor polls `try_wait` non-blockingly each tick.
struct PendingTransferJob {
    id: String,
    kind: super::transfer::TransferKind,
    child: Child,
    cleanup_paths: Vec<PathBuf>,
}

enum TransferJobStage {
    Export,
    Inspect,
    PreparePending {
        owner_id: u64,
        revision: u64,
        digest: String,
        archive_version: u16,
    },
}

fn sweep_transfers_at(config: &Path) -> Result<usize, super::transfer::TransferError> {
    let generation = control::active_generation(config).map_err(|_| super::transfer::TransferError::NotFound)?;
    let store = super::transfer::TransferStore::new(config, &generation)?;
    store
        .sweep_expired(std::time::SystemTime::now())
        .map(|removed| removed.len())
}

#[derive(Clone)]
struct BrowserProbeRequest {
    settings: Settings,
    profile: PathBuf,
    port: u16,
    display: Option<String>,
}

enum BrowserProbeCommand {
    Check(Box<BrowserProbeRequest>),
    Shutdown,
}

/// One background browser probe worker with a persistent current-thread
/// runtime and a small command/result channel. Dropping it closes the
/// command channel and joins the thread.
struct BrowserProbe {
    commands: Sender<BrowserProbeCommand>,
    results: Receiver<BrowserCheck>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl BrowserProbe {
    fn spawn() -> Option<Self> {
        let (commands_tx, commands_rx) = mpsc::channel::<BrowserProbeCommand>();
        let (results_tx, results_rx) = mpsc::channel::<BrowserCheck>();
        let handle = std::thread::Builder::new()
            .name("cv-browser-health".to_owned())
            .spawn(move || browser_probe_thread(commands_rx, results_tx))
            .ok()?;
        Some(Self {
            commands: commands_tx,
            results: results_rx,
            handle: Some(handle),
        })
    }

    fn submit(&self, request: BrowserProbeRequest) -> bool {
        self.commands
            .send(BrowserProbeCommand::Check(Box::new(request)))
            .is_ok()
    }
}

impl Drop for BrowserProbe {
    fn drop(&mut self) {
        let _ = self.commands.send(BrowserProbeCommand::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn browser_probe_thread(commands: Receiver<BrowserProbeCommand>, results: Sender<BrowserCheck>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok();
    while let Ok(command) = commands.recv() {
        match command {
            BrowserProbeCommand::Shutdown => break,
            BrowserProbeCommand::Check(request) => {
                let request = *request;
                let check = match &runtime {
                    Some(runtime) => runtime.block_on(run_browser_health_check(request)),
                    None => BrowserCheck {
                        running: false,
                        state: BrowserState::Unavailable,
                        display: request.display,
                    },
                };
                if results.send(check).is_err() {
                    break;
                }
            }
        }
    }
}

async fn run_browser_health_check(request: BrowserProbeRequest) -> BrowserCheck {
    let display = request.display;
    let outcome = |state, running| BrowserCheck {
        running,
        state,
        display: display.clone(),
    };
    let browser =
        match settings::automation_browser_settings_for(&request.settings, request.profile, request.port, true) {
            Ok(browser) => browser,
            Err(_) => return outcome(BrowserState::Unavailable, false),
        };
    if !browser.executable.as_ref().is_some_and(|path| path.is_file()) {
        return outcome(BrowserState::Missing, false);
    }
    if display.is_none() {
        return outcome(BrowserState::Unavailable, false);
    }
    match owned_browser(&browser).await {
        Ok(Some(_)) => outcome(BrowserState::Ready, true),
        Ok(None) => match BrowserHandle::open(&browser).await {
            Ok(_) => outcome(BrowserState::Ready, true),
            Err(_) => outcome(BrowserState::Unavailable, false),
        },
        Err(_) => outcome(BrowserState::Unavailable, false),
    }
}

fn browser_check_interval() -> Duration {
    #[cfg(debug_assertions)]
    if let Ok(value) = std::env::var("CV_TEST_BROWSER_CHECK_INTERVAL_MS")
        && let Ok(ms) = value.trim().parse::<u64>()
        && ms > 0
    {
        return Duration::from_millis(ms);
    }
    BROWSER_CHECK_INTERVAL
}

fn browser_retry_max() -> Duration {
    #[cfg(debug_assertions)]
    if let Ok(value) = std::env::var("CV_TEST_BROWSER_RETRY_MAX_MS")
        && let Ok(ms) = value.trim().parse::<u64>()
        && ms > 0
    {
        return Duration::from_millis(ms);
    }
    BROWSER_RETRY_MAX
}

fn browser_retry_delay(failures: u32) -> Duration {
    let base = browser_check_interval();
    let max = browser_retry_max();
    if failures == 0 {
        return base;
    }
    let exponent = failures.saturating_sub(1).min(4);
    let delay = base.saturating_mul(1_u32 << exponent).min(max);
    delay.max(Duration::from_millis(1))
}

fn browser_check_log_line(check: &BrowserCheck) -> &'static str {
    match check.state {
        BrowserState::Ready if check.running => "automation browser ready",
        BrowserState::Missing => "automation browser missing",
        _ => "automation browser unavailable",
    }
}

fn ensure_runtime_directories(paths: &Paths, server: bool) -> io::Result<()> {
    for dir in [&paths.cache, &paths.documents, &paths.browser_profile, &paths.media] {
        if server {
            settings::ensure_private_dir(dir)?;
        } else {
            std::fs::create_dir_all(dir)?;
        }
    }
    let apply_dir = paths.data.join("apply");
    if server {
        settings::ensure_private_dir(&apply_dir)
    } else {
        std::fs::create_dir_all(&apply_dir)
    }
}

fn configured_server_display(opts: &SupervisorOpts) -> Option<String> {
    #[cfg(test)]
    if let Some(display) = &opts.display {
        return display.as_deref().and_then(canonical_display);
    }
    let _ = opts;
    std::env::var("DISPLAY").ok().as_deref().and_then(canonical_display)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Reverb,
    Http,
    Queue,
    Scheduler,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Reverb => "reverb",
            Role::Http => "http",
            Role::Queue => "queue",
            Role::Scheduler => "scheduler",
        }
    }

    fn command(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Role::Reverb => ("reverb:start", &[]),
            Role::Http => ("serve", &[]),
            Role::Queue => (
                "queue:work",
                &["--queue=default,scans,assistant,apply", "--concurrency=2"],
            ),
            Role::Scheduler => ("schedule:work", &[]),
        }
    }

    const fn index(self) -> usize {
        match self {
            Role::Reverb => 0,
            Role::Http => 1,
            Role::Queue => 2,
            Role::Scheduler => 3,
        }
    }
}

const SPAWN_ORDER: [Role; 4] = [Role::Reverb, Role::Http, Role::Queue, Role::Scheduler];
const DRAIN_ORDER: [Role; 4] = [Role::Scheduler, Role::Queue, Role::Http, Role::Reverb];

/// Bounded restart policy for a failed long-running child: at most three
/// restarts per rolling 60 seconds, backing off 1s, 2s, then 4s.
#[derive(Debug, Default)]
pub struct RestartBudget {
    failures: Vec<Instant>,
}

impl RestartBudget {
    pub fn next_delay(&mut self, now: Instant) -> Option<Duration> {
        self.failures
            .retain(|failed| now.duration_since(*failed) < Duration::from_secs(60));
        if self.failures.len() >= 3 {
            return None;
        }
        let delay = Duration::from_secs([1, 2, 4][self.failures.len()]);
        self.failures.push(now);
        Some(delay)
    }
}

pub(crate) trait Launcher: Send + Any {
    fn spawn(
        &mut self,
        role: Role,
        config: &ChildConfig,
        liveness: Option<&Liveness>,
        register: &child::RegisterFn,
    ) -> Result<Child, StandaloneError>;
    /// Request cooperative termination. Returns whether the request
    /// was delivered; false means the drain waits in its observable
    /// waiting state until grace expiry or explicit force.
    fn terminate(&mut self, role: Role, child: &mut Child) -> bool {
        let _ = role;
        sigterm(child.id())
    }
    fn kill(&mut self, role: Role, child: &mut Child) {
        let _ = role;
        let _ = child.kill();
    }
    /// Reconcile interrupted work before new admissions. Generation
    /// spawns run this before opening the attempt; queue respawns run
    /// it before the replacement worker. The helper needs no queue
    /// child of its own.
    fn recover(
        &mut self,
        _config: &ChildConfig,
        _liveness: Option<&Liveness>,
        _register: &child::RegisterFn,
    ) -> Result<(), StandaloneError> {
        Ok(())
    }
}

/// Browser-open hook: destinations are fixed enum values, issued as
/// one-use tickets for the serving generation's effective origin (or
/// the login page while password protection is on). No browser is
/// ever launched by readiness or a hostile health response — only by
/// an explicit Open action after validated boot.
pub(crate) trait BrowserOpener: Send + Any {
    fn open_destination(
        &mut self,
        config: &Path,
        generation: &str,
        ports: &Ports,
        database: &Path,
        destination: Destination,
    );
}

struct HandoffOpener;

impl BrowserOpener for HandoffOpener {
    fn open_destination(
        &mut self,
        config: &Path,
        generation: &str,
        ports: &Ports,
        database: &Path,
        destination: Destination,
    ) {
        // Test seam: spawned test supervisors set this so dispatching
        // Open never launches a real browser on the developer's machine.
        if std::env::var_os("CV_SUPPRESS_BROWSER_OPEN").is_some() {
            return;
        }
        // Only the private redirect document's local path reaches OS
        // dispatch; the bearer ticket URL never leaves that file.
        let _ = tray::open_destination_file(config, generation, ports, database, destination, &tray::open_path);
    }
}

struct RealLauncher;

impl Launcher for RealLauncher {
    fn spawn(
        &mut self,
        role: Role,
        config: &ChildConfig,
        liveness: Option<&Liveness>,
        register: &child::RegisterFn,
    ) -> Result<Child, StandaloneError> {
        let (command, args): (&str, Vec<String>) = if role == Role::Queue {
            let concurrency = config
                .overrides
                .iter()
                .find(|(name, _)| name == "STANDALONE_WORKER_CONCURRENCY")
                .and_then(|(_, value)| value.parse::<u32>().ok())
                .unwrap_or(settings::DEFAULT_WORKER_CONCURRENCY)
                .clamp(1, 8);
            (
                "queue:work",
                vec![
                    "--queue=default,scans,assistant,apply".to_string(),
                    format!("--concurrency={concurrency}"),
                ],
            )
        } else {
            let (command, args) = role.command();
            (command, args.iter().map(|arg| (*arg).to_string()).collect())
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        child::run_with_liveness_registered(command, &args, config, liveness, register)
    }

    fn terminate(&mut self, role: Role, child: &mut Child) -> bool {
        // The framework scheduler runs its minute pass in a child process.
        // Snapshot its descendants before signalling the parent, then signal
        // both so schedule:work does not wait out its grace period and the
        // descendants cannot be reparented out of reach.
        let descendants = if role == Role::Scheduler {
            descendant_pids(child.id())
        } else {
            Vec::new()
        };
        let delivered = sigterm(child.id());
        for pid in descendants {
            let _ = sigterm(pid);
        }
        delivered
    }

    fn recover(
        &mut self,
        config: &ChildConfig,
        liveness: Option<&Liveness>,
        register: &child::RegisterFn,
    ) -> Result<(), StandaloneError> {
        let liveness = liveness.ok_or(StandaloneError::BootFailed)?;
        let helper = child::run_with_liveness_registered("standalone:recover", &[], config, Some(liveness), register)?;
        if helper_succeeded(helper) {
            Ok(())
        } else {
            Err(StandaloneError::BootFailed)
        }
    }
}

fn cleanup_transfer_paths(paths: &[PathBuf]) {
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

fn remove_transfer_output(path: &Path) -> Result<(), ()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() && !metadata.file_type().is_symlink() => {
            std::fs::remove_file(path).map_err(|_| ())
        }
        Ok(_) => Err(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(()),
    }
}

/// Remove only supervisor/helper snapshot artifacts from the private backups
/// root after the export helper has fully exited. `backup::export` creates
/// `export-snapshot-*.sqlite` (plus SQLite sidecars) and `database::snapshot`
/// stages `.export-snapshot-*.tmp-*`; older builds used `export-source-*`.
fn cleanup_export_snapshot_temps(backups: &Path) {
    let Ok(entries) = std::fs::read_dir(backups) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let snapshot_artifact = name.starts_with("export-snapshot-")
            || name.starts_with(".export-snapshot-")
            || name.starts_with("export-source-")
            || name.starts_with(".export-source-");
        if !snapshot_artifact {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Remove only known helper-created sibling temp files after the helper has
/// fully exited (backup::export's private archive temp and preview's atomic
/// write temp); unknown slot files stay untouched.
fn cleanup_slot_helper_temps(paths: &super::transfer::SlotPaths) {
    let Ok(entries) = std::fs::read_dir(&paths.dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let helper_temp = (name.starts_with(".cv-workspace-export-") && name.ends_with(".zip.tmp"))
            || name.starts_with(".preview.json.tmp-");
        if !helper_temp {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Wait for the export child with the same 35-minute ceiling as the
/// worker drain grace: large media archives are slow, a hung child is not.
fn wait_for_export(mut child: Child) -> Result<(), ()> {
    let deadline = Instant::now() + Duration::from_secs(35 * 60);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    }
}

fn helper_succeeded(mut helper: Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match helper.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = helper.kill();
                let _ = helper.wait();
                return false;
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct SupervisorOpts {
    readiness_timeout: Duration,
    poll_interval: Duration,
    drain: [Duration; 4],
    teardown_grace: Duration,
    descendant_grace: Duration,
    skip_network_readiness: bool,
    skip_database_initialize: bool,
    generation_attempts: usize,
    old_children_timeout: Duration,
    server: Option<ServerConfig>,
    shutdown_signal: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(test)]
    executable: Option<PathBuf>,
    #[cfg(test)]
    privileged: Option<bool>,
    #[cfg(test)]
    display: Option<Option<String>>,
    #[cfg(test)]
    browser_probe: bool,
}

impl SupervisorOpts {
    fn signal_requested(&self) -> bool {
        self.shutdown_signal
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
    }
}

pub(super) fn process_is_privileged() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn server_is_privileged(opts: &SupervisorOpts) -> bool {
    #[cfg(test)]
    if let Some(privileged) = opts.privileged {
        return privileged;
    }
    #[cfg(not(test))]
    let _ = opts;
    process_is_privileged()
}

/// Wait out a restart backoff unless a shutdown signal arrives; returns
/// true when the caller must skip the respawn.
fn wait_for_backoff_or_signal(opts: &SupervisorOpts, delay: Duration) -> bool {
    let deadline = Instant::now() + delay;
    loop {
        if opts.signal_requested() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}

impl Default for SupervisorOpts {
    fn default() -> Self {
        Self {
            readiness_timeout: READINESS_TIMEOUT,
            poll_interval: Duration::from_millis(100),
            // Indexed by Role: Reverb, Http, Queue, Scheduler. The worker
            // grace covers the longest application job (30 minutes) plus
            // its failed-hook window; force-quit stays a deliberate act.
            drain: [
                Duration::from_secs(5),
                Duration::from_secs(25),
                Duration::from_secs(35 * 60),
                Duration::from_secs(10),
            ],
            teardown_grace: Duration::from_secs(5),
            descendant_grace: Duration::from_secs(2),
            skip_network_readiness: false,
            skip_database_initialize: false,
            generation_attempts: MAX_GENERATION_ATTEMPTS,
            old_children_timeout: Duration::from_secs(10),
            server: None,
            shutdown_signal: None,
            #[cfg(test)]
            executable: None,
            #[cfg(test)]
            privileged: None,
            #[cfg(test)]
            display: None,
            #[cfg(test)]
            browser_probe: false,
        }
    }
}

#[cfg(unix)]
pub(crate) struct LivenessHandles {
    _pair: Option<(io::PipeReader, io::PipeWriter)>,
}

#[cfg(windows)]
pub(crate) struct LivenessHandles {
    lease: Option<File>,
}

#[cfg(not(any(unix, windows)))]
pub(crate) struct LivenessHandles {}

/// Create one generation's liveness channel. Failure is a startup
/// failure: a supervisor that cannot watch its children must not run
/// them unwatched.
#[cfg(unix)]
fn new_liveness(_generation_dir: &Path) -> Result<(Liveness, LivenessHandles), StandaloneError> {
    let (reader, writer) = io::pipe().map_err(|_| StandaloneError::BootFailed)?;
    use std::os::fd::AsFd as _;
    use std::os::fd::AsRawFd as _;
    let fd = reader.as_fd().as_raw_fd();
    Ok((
        Liveness { fd },
        LivenessHandles {
            _pair: Some((reader, writer)),
        },
    ))
}

#[cfg(windows)]
fn new_liveness(generation_dir: &Path) -> Result<(Liveness, LivenessHandles), StandaloneError> {
    let lease_path = generation_dir.join("lease.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lease_path)
        .map_err(|_| StandaloneError::BootFailed)?;
    file.try_lock().map_err(|_| StandaloneError::BootFailed)?;
    Ok((child::lease_liveness(lease_path), LivenessHandles { lease: Some(file) }))
}

#[cfg(not(any(unix, windows)))]
fn new_liveness(_generation_dir: &Path) -> Result<(Liveness, LivenessHandles), StandaloneError> {
    Err(StandaloneError::BootFailed)
}

fn empty_liveness_handles() -> LivenessHandles {
    #[cfg(unix)]
    {
        LivenessHandles { _pair: None }
    }
    #[cfg(windows)]
    {
        LivenessHandles { lease: None }
    }
    #[cfg(not(any(unix, windows)))]
    {
        LivenessHandles {}
    }
}

/// Owns the single serving generation for this account: the account lock,
/// the four service children, and the private generation directory.
pub struct Supervisor {
    roots: Roots,
    paths: Paths,
    preferred_ports: Ports,
    port_fallback: bool,
    _lock: File,
    generation: String,
    generation_dir: PathBuf,
    base_child: ChildConfig,
    ports: Ports,
    services: Vec<(Role, Child)>,
    role_configs: Vec<(Role, ChildConfig)>,
    pid_records: PidRecords,
    launcher: Box<dyn Launcher>,
    opener: Box<dyn BrowserOpener>,
    opts: SupervisorOpts,
    budgets: [RestartBudget; 4],
    secrets: Vec<String>,
    credentials: std::sync::Arc<CredentialStore>,
    credential_server: Option<credentials::ServerHandle>,
    credential_token: String,
    credential_locator: String,
    installation_id: String,
    stopped: bool,
    _pending_open: bool,
    generation_liveness: LivenessHandles,
    generation_liveness_fd: Option<Liveness>,
    drain: Option<Drain>,
    /// Set when a drain force-killed a role or finished before descendant
    /// exit was confirmed; preserved for Plan 05's update handoff gate.
    drain_incomplete: bool,
    pending_update: Option<super::updates::Stage>,
    pending_restart: bool,
    pending_storage: Option<StorageOperation>,
    pending_restore: bool,
    restore_transfer: Option<String>,
    gen_started: u64,
    /// Settings revision this generation was spawned with. Status
    /// reports exactly this (never a later on-disk edit) until the
    /// next restart reloads settings fresh.
    loaded_revision: u64,
    /// Last polled lock facts (see `poll_lock_state`): password
    /// protection on and whether any valid owner session exists.
    password_enabled: bool,
    locked: bool,
    last_scan_checked_at: Option<i64>,
    /// At most one update check or download runs at a time.
    update_check_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    browser_probe: Option<BrowserProbe>,
    browser_check: BrowserCheck,
    server_display: Option<String>,
    browser_check_running: bool,
    browser_failures: u32,
    browser_retry_at: Option<Instant>,
    browser_reset_pending: bool,
    browser_result_seen: bool,
    transfer_job: Option<PendingTransferJob>,
    transfer_stage: TransferJobStage,
    transfer_deadline: Option<Instant>,
    transfer_temp_swept: bool,
    maintenance_lock: Option<super::server::MaintenanceLock>,
    #[cfg(test)]
    test_update_app: Option<laravel::Application>,
}

enum StorageOperation {
    Move(storage::StorageKind, PathBuf),
    Clear,
}

impl StorageOperation {
    fn confirm(action: Action) -> Option<Self> {
        use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult};
        use storage::StorageKind;
        let (operation, prompt) = match action {
            Action::Relocate(kind) => {
                let name = match kind {
                    StorageKind::Data => "CV Data",
                    StorageKind::Database => "database.sqlite",
                    StorageKind::Cache => "CV Cache",
                    StorageKind::BrowserProfile => "CV Browser Profile",
                    StorageKind::Documents => "CV Documents",
                };
                let folder = FileDialog::new()
                    .set_title(format!("Choose parent folder for {name}"))
                    .pick_folder()?;
                let path = folder.join(name);
                let prompt = format!(
                    "Copy to {} and restart CV? Originals will be kept. Close the dedicated Chrome browser first.",
                    path.display()
                );
                (Self::Move(kind, path), prompt)
            }
            Action::ClearCache => (
                Self::Clear,
                "Clear generated PDFs, favicons and expired picker files and restart CV?".to_owned(),
            ),
            _ => return None,
        };
        (MessageDialog::new()
            .set_title("CV storage")
            .set_description(prompt)
            .set_buttons(MessageButtons::OkCancel)
            .show()
            == MessageDialogResult::Ok)
            .then_some(operation)
    }
}

/// Observable, interruptible drain progress. Roles are signalled one at
/// a time in drain order; the signalled role shows as not running in
/// status while its grace runs, and `ForceQuit` can end the wait
/// deliberately at any point.
struct Drain {
    admission: Option<File>,
    next: usize,
    current: Option<(Role, Instant)>,
    descendants_deadline: Option<Instant>,
    incomplete: bool,
}

impl Supervisor {
    pub fn start(roots: Roots) -> Result<Self, StandaloneError> {
        let launcher = Box::new(RealLauncher) as Box<dyn Launcher>;
        Self::start_inner(roots, launcher, Box::new(HandoffOpener), SupervisorOpts::default())
    }

    pub(crate) fn start_inner(
        roots: Roots,
        launcher: Box<dyn Launcher>,
        opener: Box<dyn BrowserOpener>,
        opts: SupervisorOpts,
    ) -> Result<Self, StandaloneError> {
        if opts.server.is_some() && server_is_privileged(&opts) {
            return Err(StandaloneError::PrivilegedServer);
        }
        if opts.server.is_none() && server::server_root_marked(&roots.config) {
            return Err(StandaloneError::InvalidServerConfig);
        }
        if opts.server.is_some() && server::read_owner(&roots.config)?.is_none() {
            // An unmarked server invocation must fail before creating any
            // account directory or lock state.
            return Err(StandaloneError::InvalidServerConfig);
        }
        settings::ensure_private_dir(&roots.config).map_err(StandaloneError::Io)?;
        let lock = acquire_account_lock(&roots.config)?;
        if opts.server.is_none() && server::server_root_marked(&roots.config) {
            return Err(StandaloneError::InvalidServerConfig);
        }
        if opts.server.is_none() {
            guard_update_handoff(&roots)?;
            if std::env::var_os(super::update_install::UPDATE_ATTEMPT_ENV).is_some() {
                let loaded = load_settings(&roots.config)?;
                let paths = Paths::resolve(&roots, &loaded).map_err(StandaloneError::Io)?;
                #[cfg(test)]
                let override_exe = opts.executable.clone();
                #[cfg(not(test))]
                let override_exe: Option<PathBuf> = None;
                let executable = match override_exe {
                    Some(executable) => executable,
                    None => std::env::current_exe().map_err(StandaloneError::Io)?,
                };
                update_boot_handoff(&paths, &executable)?;
            }
        } else if std::env::var_os(super::update_install::UPDATE_ATTEMPT_ENV).is_some()
            && super::server_update::ServerUpdateJournal::load_strict(&roots.config)?.is_none()
        {
            // The server update guard handles the attempt; a stray attempt
            // environment without a journal fails closed.
            return Err(StandaloneError::BootFailed);
        }
        Self::boot(roots, launcher, opener, opts, lock)
    }

    fn boot(
        roots: Roots,
        mut launcher: Box<dyn Launcher>,
        opener: Box<dyn BrowserOpener>,
        opts: SupervisorOpts,
        lock: File,
    ) -> Result<Self, StandaloneError> {
        // Publish this generation immediately after taking the lock, before
        // settings/path work or any lengthy preparation, so a concurrent
        // second launch can queue its Open through the bounded handshake
        // instead of failing or signalling a stale marker. Publication is
        // atomic: metadata is completed in a staging directory and renamed
        // into place, so a crash mid-creation leaves a provably unstarted
        // staging tree that verification ignores rather than a finalized
        // generation every later boot rejects.
        let generation = random_hex(16)?;
        let generation_dir = finalize_generation(&roots.config, &generation)?;
        // Verify previous owners BEFORE publishing the active marker or
        // modifying runtime assets: on failure the previous marker and
        // runtime tree are untouched (the finalized-but-inactive
        // generation is harmless evidence for the next boot).
        verify_previous_generation_exited(&roots.config, &generation, opts.old_children_timeout)?;
        activate_generation(&roots.config, &generation)?;
        // Crash-restart hygiene: bearer redirect documents from dead
        // generations can never be redeemed again; destroy them all.
        // (This generation's own handoff dir is still empty here.)
        super::handoff::purge_all_handoff_html(&roots.config);
        let fail = |error: StandaloneError| {
            clear_active_generation(&roots.config, &generation);
            error
        };
        // Interrupted restore switches converge before any path is
        // read or migration starts; storage rollback owns only its
        // own journal afterwards.
        let pre_recover_journal = super::restore::load_journal(&roots.config);
        super::restore::recover(&roots.config).map_err(fail)?;
        storage::rollback(&roots.config).map_err(fail)?;
        if opts.server.is_some()
            && std::env::var_os(super::update_install::UPDATE_ATTEMPT_ENV).is_none()
            && !super::server_update::journal_present(&roots.config)
        {
            let state = super::updates::load_state(&roots.config);
            if !matches!(state.phase, super::updates::Phase::Installing { .. }) {
                super::server::MaintenanceLock::clear_marker_if(
                    &roots.config,
                    super::server::MaintenanceOperation::Update,
                );
            }
        }
        let loaded = load_settings(&roots.config).map_err(fail)?;
        let paths = Paths::resolve(&roots, &loaded)
            .map_err(StandaloneError::Io)
            .map_err(fail)?;
        if opts.server.is_some() {
            let owner = server::read_owner(&paths.config).map_err(fail)?;
            let Some(owner) = owner else {
                return Err(fail(StandaloneError::InvalidServerConfig));
            };
            let state = settings::installation_state(&paths.config)
                .map_err(map_installation_error)
                .map_err(fail)?;
            if state != settings::InstallationState::Ready {
                return Err(fail(StandaloneError::InvalidServerConfig));
            }
            let installed_id = settings::installation_id(&paths.config)
                .map_err(map_installation_error)
                .map_err(fail)?;
            if installed_id != owner.installation_id {
                return Err(fail(StandaloneError::InvalidServerConfig));
            }
            server::require_owner(&paths, &installed_id).map_err(fail)?;
        }
        ensure_runtime_directories(&paths, opts.server.is_some())
            .map_err(StandaloneError::Io)
            .map_err(fail)?;
        let apply_dir = paths.data.join("apply");
        let (gen_liveness, gen_handles) = match new_liveness(&generation_dir) {
            Ok(pair) => pair,
            Err(error) => {
                clear_active_generation(&roots.config, &generation);
                return Err(error);
            }
        };

        // Preserved-but-unrestored runtime storage is surfaced in the
        // private log for manual recovery, never blind-pruned.
        for orphan in scan_orphaned_trash(&paths.data.join("runtime")) {
            append_log(
                &paths.logs,
                &[],
                &format!(
                    "orphaned runtime storage preserved at {}; manual recovery required",
                    orphan.display()
                ),
            );
        }

        // Asset preparation failure is a startup failure: never ignored.
        let runtime = match assets::prepare(&paths.data) {
            Ok(runtime) => runtime,
            Err(error) => {
                append_log(&paths.logs, &[], "runtime asset preparation failed; startup aborted");
                clear_active_generation(&roots.config, &generation);
                return Err(StandaloneError::Io(error));
            }
        };

        let (marker, secrets) = match settings::ensure_installation(&paths.config) {
            Ok(pair) => pair,
            Err(error) => {
                clear_active_generation(&roots.config, &generation);
                return Err(map_installation_error(error));
            }
        };
        let mut settings = load_settings(&paths.config).unwrap_or(loaded);
        let pre_journal_candidate = pre_recover_journal
            .as_ref()
            .ok()
            .and_then(|journal| journal.as_ref())
            .filter(|journal| {
                matches!(
                    journal.stage,
                    super::restore::RestoreStage::Healthy | super::restore::RestoreStage::Switched
                )
            })
            .map(|journal| &journal.candidate);
        let committed_marker = super::restore::committed_restore_candidate(&roots.config)
            .ok()
            .flatten();
        let restored_boot = settings.pending_storage.is_none()
            && (pre_journal_candidate.is_some_and(|candidate| settings.paths == *candidate)
                || committed_marker.is_some_and(|candidate| settings.paths == candidate));
        let paths = match Paths::resolve(&roots, &settings) {
            Ok(paths) => paths,
            Err(error) => {
                clear_active_generation(&roots.config, &generation);
                return Err(StandaloneError::Io(error));
            }
        };
        let mut secret_values = vec![
            secrets.app_key.clone(),
            secrets.reverb_app_secret.clone(),
            secrets.reverb_app_key.clone(),
        ];
        // The supervisor owns credential storage. Server mode selects the
        // explicit persistent backend before any child or credential IPC
        // starts; desktop keeps the OS store with optional session fallback.
        // Child AI environment is derived from current settings and this
        // store on every spawn/respawn, never cached into base child config.
        let credentials = match &opts.server {
            Some(server_cfg) => {
                let store = CredentialStore::open_server(&paths.config, server_cfg.credentials);
                // Marker mismatches and selected file-backend root failures
                // stay serving with credentials unavailable; only an
                // unavailable selected OS backend stops startup.
                if store.server_startup_fatal() {
                    append_log(
                        &paths.logs,
                        &secret_values,
                        "credential backend unavailable; startup aborted",
                    );
                    clear_active_generation(&roots.config, &generation);
                    return Err(StandaloneError::BootFailed);
                }
                if store.cleanup_orphan_marker().is_err() {
                    append_log(
                        &paths.logs,
                        &secret_values,
                        "orphan credential marker cleanup failed; will retry",
                    );
                }
                std::sync::Arc::new(store)
            }
            None => std::sync::Arc::new(CredentialStore::new_os()),
        };
        let ai_env = credentials::ai_child_env(&settings, &*credentials, &marker.installation_id, Role::Queue);
        if let Some((_, key)) = ai_env.iter().find(|(name, _)| name == "AI_API_KEY") {
            secret_values.push(key.clone());
        }
        let credential_token = random_hex(32)?;
        let credential_locator = credentials::locator_for(&paths.config, &marker.installation_id);
        let ipc_env = vec![
            ("STANDALONE_CREDENTIAL_LOCATOR".to_string(), credential_locator.clone()),
            ("STANDALONE_CREDENTIAL_TOKEN".to_string(), credential_token.clone()),
        ];

        #[cfg(test)]
        let override_exe = opts.executable.clone();
        #[cfg(not(test))]
        let override_exe: Option<PathBuf> = None;
        let executable = match override_exe {
            Some(executable) => executable,
            None => match std::env::current_exe() {
                Ok(executable) => executable,
                Err(error) => {
                    clear_active_generation(&roots.config, &generation);
                    return Err(StandaloneError::Io(error));
                }
            },
        };
        let server_update_journal = if opts.server.is_some() {
            super::server_update::ServerUpdateJournal::load_strict(&paths.config).map_err(fail)?
        } else {
            None
        };
        let update_snapshot = match &server_update_journal {
            Some(journal)
                if matches!(
                    journal.step,
                    super::server_update::ServerUpdateStep::Prepared
                        | super::server_update::ServerUpdateStep::Replaced
                        | super::server_update::ServerUpdateStep::Starting
                        | super::server_update::ServerUpdateStep::Migrating
                ) =>
            {
                let snapshot = super::server_update::recovery_snapshot_path(&journal.install);
                if !opts.skip_database_initialize && database::migration_required(&paths).map_err(fail)? {
                    super::server_update::record_migrating(&paths.config).map_err(fail)?;
                }
                Some(snapshot)
            }
            Some(_) if opts.server.is_some() => None,
            None if opts.server.is_some() => None,
            _ => update_boot_handoff(&paths, &executable).map_err(fail)?,
        };
        if server_update_journal.is_none() && super::updates::recover_on_boot(&paths.config, &executable).is_err() {
            append_log(
                &paths.logs,
                &secret_values,
                "update state could not be reconciled on startup",
            );
        }
        let mut base_child = ChildConfig {
            executable,
            runtime,
            config_file: generation_dir.join("child.json"),
            overrides: base_overrides(&secrets, &paths, &apply_dir, &marker.installation_id, &settings),
        };
        if let Some(server_cfg) = &opts.server {
            base_child = base_child.with_server(server_cfg, &marker.installation_id);
        }
        if let Err(error) = super::update_install::retry_pending_cleanup(&paths) {
            append_log(
                &paths.logs,
                &secret_values,
                &format!("update cleanup retry failed; will retry on next launch: {error}"),
            );
        }

        child::set_liveness(Some(gen_liveness.clone()));
        let pid_records: PidRecords = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        child::set_register_hook(Some(std::rc::Rc::new({
            let records = pid_records.clone();
            let dir = generation_dir.clone();
            let gen_id = generation.clone();
            move |child: &Child, command: &str| {
                records.lock().expect("pid records lock").push(PidRecord {
                    role: command.to_string(),
                    pid: child.id(),
                    started: process_started(child.id()),
                });
                let snapshot = records.lock().expect("pid records lock").clone();
                write_pid_records(&dir, &gen_id, &snapshot)
            }
        })));
        let initialized = if opts.skip_database_initialize {
            Ok(())
        } else if let Some(snapshot) = &update_snapshot {
            database::initialize_for_update(&paths, &base_child, snapshot)
        } else {
            database::initialize(&paths, &base_child)
        };
        if let Err(error) = initialized {
            if matches!(error, StandaloneError::UpgradeInterrupted) {
                let restore = match database::recorded_snapshot(&paths) {
                    Ok(Some(path)) if database::verify_snapshot(&path).is_ok() => {
                        format!("verified snapshot restore is available at {}", path.display())
                    }
                    _ => "no verified snapshot is recorded for restore".to_owned(),
                };
                append_log(
                    &paths.logs,
                    &secret_values,
                    &format!("database upgrade interrupted; {restore}"),
                );
            } else {
                append_log(
                    &paths.logs,
                    &secret_values,
                    "database initialization failed; startup aborted",
                );
            }
            clear_active_generation(&roots.config, &generation);
            child::set_liveness(None);
            child::set_register_hook(None);
            return Err(error);
        }
        child::set_register_hook(None);
        // Migration consumed the boot channel; serving attempts own
        // their per-attempt channels from here on.
        child::set_liveness(None);
        drop(gen_handles);

        let database_url = match database::url(&paths.database, false) {
            Ok(url) => url,
            Err(error) => {
                clear_active_generation(&roots.config, &generation);
                child::set_liveness(None);
                return Err(error);
            }
        };
        if opts.server.is_some() {
            server::require_owner(&paths, &marker.installation_id).map_err(fail)?;
        }
        let serving_child = base_child.clone().with_database_url(database_url);
        let deadline = Instant::now() + opts.readiness_timeout;
        let (ports, services, role_configs, att_handles, att_liveness) = match spawn_generation(
            &mut *launcher,
            &generation_dir,
            &serving_child,
            &mut settings,
            &paths,
            &opts,
            deadline,
            pid_records.clone(),
            &ai_env,
            &ipc_env,
            &marker.installation_id,
        ) {
            Ok(spawned) => spawned,
            Err(error) => {
                clear_active_generation(&roots.config, &generation);
                child::set_liveness(None);
                append_log(
                    &paths.logs,
                    &secret_values,
                    "service startup failed; earlier children torn down",
                );
                return Err(error);
            }
        };

        let credential_server = match credentials::serve(
            credentials.clone(),
            credential_token.clone(),
            credential_locator.clone(),
        ) {
            Ok(server) => Some(server),
            Err(_) => {
                append_log(
                    &paths.logs,
                    &secret_values,
                    "credential channel unavailable; stored AI keys cannot be managed",
                );
                None
            }
        };
        let server_display = opts.server.as_ref().and_then(|_| configured_server_display(&opts));
        let supervisor = Self {
            roots,
            paths,
            preferred_ports: settings.ports,
            port_fallback: settings.port_fallback,
            credentials,
            credential_server,
            credential_token,
            credential_locator,
            installation_id: marker.installation_id.clone(),
            _lock: lock,
            generation,
            generation_dir,
            base_child: serving_child,
            ports,
            services,
            role_configs,
            pid_records,
            launcher,
            opener,
            opts,
            budgets: std::array::from_fn(|_| RestartBudget::default()),
            secrets: secret_values,
            stopped: false,
            _pending_open: false,
            drain: None,
            drain_incomplete: false,
            pending_update: None,
            pending_restart: false,
            pending_storage: None,
            pending_restore: false,
            restore_transfer: None,
            gen_started: process_started(std::process::id()),
            loaded_revision: settings.revision,
            password_enabled: false,
            locked: false,
            last_scan_checked_at: None,
            update_check_running: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            browser_probe: None,
            browser_check: BrowserCheck {
                running: false,
                state: BrowserState::Unavailable,
                display: server_display.clone(),
            },
            server_display,
            browser_check_running: false,
            browser_failures: 0,
            browser_retry_at: None,
            browser_reset_pending: false,
            browser_result_seen: false,
            transfer_job: None,
            transfer_stage: TransferJobStage::Export,
            transfer_deadline: None,
            transfer_temp_swept: false,
            maintenance_lock: None,
            #[cfg(test)]
            test_update_app: None,
            generation_liveness: att_handles,
            generation_liveness_fd: Some(att_liveness),
        };
        let mut supervisor = supervisor;
        supervisor.reconcile_boot_restore(restored_boot);
        supervisor.poll_lock_state();
        supervisor.poll_scan_activity();
        supervisor.write_pids().map_err(|_| StandaloneError::BootFailed)?;
        supervisor.write_status().map_err(|_| StandaloneError::BootFailed)?;
        append_log(&supervisor.paths.logs, &supervisor.secrets, "serving generation ready");
        supervisor.start_browser_health();
        if supervisor.opts.server.is_some()
            && let Err(error) = super::server_update::mark_installed(&supervisor.paths.config)
        {
            let _ = supervisor.shutdown();
            return Err(error);
        }
        Ok(supervisor)
    }

    pub fn status(&self) -> RuntimeStatus {
        let prefs = self.loaded_settings();
        RuntimeStatus {
            generation: self.generation.clone(),
            ports: self.ports.clone(),
            services: SPAWN_ORDER
                .iter()
                .map(|role| ServiceStatus {
                    name: role.name().to_owned(),
                    running: self.services.iter().any(|(present, _)| present == role)
                        && self
                            .drain
                            .as_ref()
                            .and_then(|drain| drain.current.map(|(current, _)| current))
                            != Some(*role),
                })
                .collect(),
            revision: self.revision(),
            locked: self.locked,
            busy: self.drain.is_some() || self.pending_restart,
            scheduled_scans: prefs.scheduled_scans,
            login_startup: prefs.login_startup,
            update_version: super::updates::visible_notice(&super::updates::load_state(&self.paths.config))
                .map(|notice| notice.version),
            last_scan_checked_at: self.last_scan_checked_at,
            browser: self.browser_check.clone(),
        }
    }

    /// Current on-disk settings (authoritative for tray check state
    /// and auto-open policy); defaults when the file is absent.
    pub fn loaded_settings(&self) -> Settings {
        load_settings(&self.paths.config).unwrap_or_default()
    }

    fn session_lifetime_secs(&self) -> i64 {
        match &self.opts.server {
            Some(cfg) => cfg.session_lifetime_secs(),
            None => tray::session_lifetime_secs(),
        }
    }

    fn workspace_unlocked(&self, database: &Path) -> bool {
        workspace_unlocked_with_lifetime(database, self.session_lifetime_secs())
    }

    /// Refresh lock facts from the workspace DB: locked means no
    /// owner session exists while password protection is on. A failed
    /// read keeps the last known state.
    fn poll_lock_state(&mut self) {
        match tray::read_lock_state_with_lifetime(&self.paths.database, self.session_lifetime_secs()) {
            Some(state) => {
                self.password_enabled = state.password_enabled;
                self.locked = state.valid_owner_sessions == 0 && state.password_enabled;
            }
            // Fail closed: any unreadable workspace database —
            // missing included — means the lock state is unknown, so
            // privileged actions stay blocked. (Fake boots that skip
            // database initialization therefore start locked; the
            // dashboard reauth path remains available.)
            None => {
                self.locked = true;
            }
        }
    }

    fn poll_scan_activity(&mut self) {
        self.last_scan_checked_at = tray::read_last_scan_checked_at(&self.paths.database);
    }

    fn revision(&self) -> u64 {
        self.loaded_revision
    }

    pub fn dispatch(&mut self, action: Action) -> Result<(), StandaloneError> {
        if self.opts.server.is_some() && !action.allowed_on_server() {
            append_log(
                &self.paths.logs,
                &self.secrets,
                &format!("control action blocked in server mode: {action:?}"),
            );
            return Ok(());
        }
        // The lock state is persisted by the web child on login/logout, so
        // refresh it before evaluating whether this control action is allowed.
        self.poll_lock_state();
        // Privileged actions are refused while locked even if a stale
        // menu or inbox message asks for them; tray gating uses the
        // same predicate (`Action::allowed_when_locked`).
        if self.locked && !action.allowed_when_locked() {
            if self.opts.server.is_some() && action == Action::ConfirmRestore {
                self.reject_claimed_restore("locked");
            }
            append_log(
                &self.paths.logs,
                &self.secrets,
                "blocked privileged action while locked",
            );
            return Ok(());
        }
        if (self.pending_storage.is_some() || self.pending_restore) && !action.allowed_when_locked() {
            if self.opts.server.is_some() && action == Action::ConfirmRestore {
                self.reject_claimed_restore("restore busy");
            }
            return Ok(());
        }
        if self.pending_update.is_some()
            && matches!(
                action,
                Action::InstallUpdate(_)
                    | Action::Restart
                    | Action::OpenBrowser
                    | Action::ExportWorkspace
                    | Action::InspectWorkspace
                    | Action::ConfirmRestore
                    | Action::Relocate(_)
                    | Action::ClearCache
                    | Action::CheckUpdates
                    | Action::DownloadUpdate(_)
                    | Action::DismissUpdate(_)
            )
        {
            if self.opts.server.is_some() && action == Action::ConfirmRestore {
                self.reject_claimed_restore("update busy");
            }
            return Ok(());
        }
        match action {
            // Open actions issue a one-use ticket for the current
            // generation's effective origin (or the login page while
            // password-protected). Never an implicit launch: only an
            // explicit action reaches the opener after validated boot.
            Action::OpenDashboard | Action::OpenCv | Action::OpenSettings => {
                if !self.can_open_destination() {
                    return Ok(());
                }
                self._pending_open = true;
                let destination = match action {
                    Action::OpenDashboard => Destination::Dashboard,
                    Action::OpenCv => Destination::Cv,
                    Action::OpenSettings => Destination::Settings,
                    _ => unreachable!("handled open action"),
                };
                self.opener.open_destination(
                    &self.paths.config,
                    &self.generation,
                    &self.ports,
                    &self.paths.database,
                    destination,
                );
                Ok(())
            }
            Action::ToggleScheduled => {
                match tray::toggle_scheduled(&self.paths.config) {
                    Ok(_) => {
                        let _ = self.write_status();
                    }
                    Err(error) => append_log(
                        &self.paths.logs,
                        &self.secrets,
                        &format!("scheduled scans toggle failed: {error}"),
                    ),
                }
                Ok(())
            }
            Action::OpenBrowser => {
                self.open_automation_browser();
                Ok(())
            }
            Action::OpenData => {
                if tray::open_path(&self.paths.data).is_err() {
                    append_log(&self.paths.logs, &self.secrets, "data folder could not be opened");
                }
                Ok(())
            }
            Action::OpenStorage(kind) => {
                let path = kind.path(&self.paths);
                let folder = if kind == storage::StorageKind::Database {
                    path.parent().unwrap_or(path)
                } else {
                    path
                };
                if !folder.is_dir() || tray::open_path(folder).is_err() {
                    append_log(&self.paths.logs, &self.secrets, "storage folder could not be opened");
                }
                Ok(())
            }
            Action::Relocate(_) | Action::ClearCache => {
                if self.stopped || self.is_draining() || std::env::var_os("CV_SUPPRESS_BROWSER_OPEN").is_some() {
                    return Ok(());
                }
                let Some(operation) = StorageOperation::confirm(action) else {
                    return Ok(());
                };
                self.poll_lock_state();
                if !self.locked {
                    self.pending_storage = Some(operation);
                    self.pending_restart = true;
                    self.begin_drain();
                }
                Ok(())
            }
            Action::OpenLogs => {
                if tray::open_path(&self.paths.logs).is_err() {
                    append_log(&self.paths.logs, &self.secrets, "logs folder could not be opened");
                }
                Ok(())
            }
            Action::ToggleStartup => {
                let toggled = std::env::current_exe()
                    .ok()
                    .and_then(|exe| startup::toggle_startup(&self.paths.config, &exe).ok());
                match toggled {
                    Some(_) => {
                        let _ = self.write_status();
                    }
                    None => append_log(&self.paths.logs, &self.secrets, "login startup toggle failed"),
                }
                Ok(())
            }
            Action::ExportWorkspace => {
                self.export_workspace();
                Ok(())
            }
            Action::InspectWorkspace => {
                self.inspect_workspace();
                Ok(())
            }
            Action::ConfirmRestore => {
                self.confirm_restore_preview();
                Ok(())
            }
            Action::CheckUpdates => {
                self.start_update_check(true);
                Ok(())
            }
            Action::DownloadUpdate(key) => {
                self.start_download(key);
                Ok(())
            }
            Action::InstallUpdate(key) => {
                self.start_install(key);
                Ok(())
            }
            Action::DismissUpdate(key) => {
                if self.stopped
                    || self.is_draining()
                    || self.pending_restart
                    || !super::updates::settings_enabled(&self.paths.config)
                    || !self.workspace_unlocked(&self.paths.database)
                {
                    return Ok(());
                }
                match super::updates::dismiss_key(&self.paths.config, key) {
                    Ok(Some(_)) => append_log(&self.paths.logs, &self.secrets, "update notice dismissed"),
                    Ok(None) => {}
                    Err(_) => append_log(&self.paths.logs, &self.secrets, "update notice could not be dismissed"),
                }
                let _ = self.write_status();
                Ok(())
            }
            // Update details live on the Settings About surface; the
            // tray item and this action both open it. Nothing is ever
            // downloaded or executed from here.
            Action::ShowUpdate => {
                if !self.can_open_destination() {
                    return Ok(());
                }
                self.opener.open_destination(
                    &self.paths.config,
                    &self.generation,
                    &self.ports,
                    &self.paths.database,
                    Destination::Settings,
                );
                Ok(())
            }
            Action::Retry => {
                self.retry_failed();
                self.reset_browser_health();
                Ok(())
            }
            // Restart never force-kills: it queues a respawn behind the
            // graceful drain (or respawns immediately when stopped).
            Action::Restart => {
                if self.stopped && self.drain.is_none() {
                    self.spawn_next_generation().map(|_| ())
                } else {
                    self.pending_restart = true;
                    self.begin_drain();
                    Ok(())
                }
            }
            // Quit only begins the observable drain; the supervision
            // loop (or `shutdown`) drives it to completion, and an
            // explicit ForceQuit can interrupt the wait at any time.
            Action::Quit => {
                self.pending_storage = None;
                self.pending_restore = false;
                self.pending_restart = false;
                if self.pending_update.take().is_some() {
                    self.release_maintenance_operation(super::server::MaintenanceOperation::Update);
                    self.update_check_running
                        .store(false, std::sync::atomic::Ordering::SeqCst);
                }
                self.begin_drain();
                Ok(())
            }
            Action::ForceQuit => {
                self.pending_storage = None;
                self.pending_restore = false;
                self.pending_restart = false;
                if self.pending_update.take().is_some() {
                    self.release_maintenance_operation(super::server::MaintenanceOperation::Update);
                    self.update_check_running
                        .store(false, std::sync::atomic::Ordering::SeqCst);
                }
                self.force_quit();
                Ok(())
            }
        }
    }

    /// Sweep expired config-level transfer slots and retry unresolved
    /// restore/credential finalization on the one-minute cadence.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn poll_transfer_sweep(&mut self) {
        if self.opts.server.is_none() {
            return;
        }
        // Preserve every restore input while its journal is unresolved.
        if super::restore::journal_present(&self.paths.config) || self.loaded_settings().pending_storage.is_some() {
            return;
        }
        if self.retry_unresolved_restore_finalization() {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "workspace restore finalization retried and failed slot resolved",
            );
        }
        match self.retry_pending_credential_cleanup() {
            Ok(true) => append_log(
                &self.paths.logs,
                &self.secrets,
                "workspace restore retired the old destination credential",
            ),
            Ok(false) => {}
            Err(_) => append_log(
                &self.paths.logs,
                &self.secrets,
                "old workspace credential cleanup pending; will retry",
            ),
        }
        if let Err(error) = sweep_transfers_at(&self.paths.config)
            && !matches!(error, super::transfer::TransferError::NotFound)
        {
            append_log(
                &self.paths.logs,
                &self.secrets,
                &format!("transfer sweep skipped: {}", error.code()),
            );
        }
        if let Some(store) = self.transfer_store()
            && let Ok(Some(slot)) = store.last_restore_slot()
            && matches!(
                slot.state,
                super::transfer::TransferState::Committed | super::transfer::TransferState::Failed
            )
            && let Ok(paths) = store.slot_paths(&slot.id)
        {
            cleanup_slot_helper_temps(&paths);
            let _ = remove_transfer_output(&paths.preview_json);
            let _ = remove_transfer_output(&paths.upload_zip);
            let _ = remove_transfer_output(&paths.upload_part);
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn transfer_store(&self) -> Option<super::transfer::TransferStore> {
        super::transfer::TransferStore::new(&self.paths.config, &self.generation).ok()
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn helper_base_config(&self) -> ChildConfig {
        let mut config = self.base_child.clone();
        config.overrides.retain(|(key, _)| {
            matches!(
                key.as_str(),
                "APP_KEY"
                    | "STANDALONE_CONFIG_DIR"
                    | "STANDALONE_DATA_DIR"
                    | "STANDALONE_CACHE_DIR"
                    | "STANDALONE_LOGS_DIR"
                    | "STANDALONE_BACKUPS_DIR"
                    | "STANDALONE_DOCUMENTS_DIR"
                    | "BROWSER_PROFILE_DIR"
                    | "CV_MEDIA_PATH"
            )
        });
        config.with_database_url("sqlite::memory:".to_owned())
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn archive_helper_config(&self) -> ChildConfig {
        // Archive-only helpers get no live database path and no serving/session
        // overrides; the framework sees an in-memory SQLite database only.
        self.helper_base_config()
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn export_helper_config(&self) -> ChildConfig {
        // The export helper needs the live database path for its own bounded
        // SQLite snapshot, but its framework connection stays in-memory.
        self.helper_base_config()
            .with_env("STANDALONE_DATABASE_PATH", &self.paths.database.to_string_lossy())
            .with_env("STANDALONE_BACKUPS_DIR", &self.paths.backups.to_string_lossy())
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn transfer_binding_valid(&self, slot: &super::transfer::SupervisorSlot) -> Result<(), &'static str> {
        let settings = Settings::load(&self.paths.config).map_err(|_| "revision_conflict")?;
        if settings.revision != slot.revision {
            return Err("revision_conflict");
        }
        let connection =
            rusqlite::Connection::open_with_flags(&self.paths.database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| "owner_changed")?;
        connection
            .busy_timeout(Duration::from_millis(200))
            .map_err(|_| "owner_changed")?;
        let (user_id, epoch): (i64, i64) = connection
            .query_row(
                "SELECT user_id, session_epoch FROM local_workspaces WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|_| "owner_changed")?;
        if u64::try_from(user_id).ok() != Some(slot.owner_id) {
            return Err("owner_changed");
        }
        if epoch != slot.epoch {
            return Err("session_invalid");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        let cutoff = now.saturating_sub(self.session_lifetime_secs());
        let mut statement = connection
            .prepare("SELECT payload FROM sessions WHERE user_id = ?1 AND last_activity >= ?2")
            .map_err(|_| "session_invalid")?;
        let rows = statement
            .query_map(rusqlite::params![user_id, cutoff], |row| row.get::<_, String>(0))
            .map_err(|_| "session_invalid")?;
        let valid = rows.filter_map(Result::ok).any(|payload| {
            crate::models::parse_session_payload(&payload).is_some_and(|payload| {
                payload.epoch == epoch && payload.audience.as_deref() == Some(slot.audience.as_str())
            })
        });
        if !valid {
            return Err("session_invalid");
        }
        Ok(())
    }

    /// Non-blocking transfer helper monitor: spawn one tracked child when a
    /// Preparing export or Inspecting import awaits work (inspection and
    /// pending preparation are sequential tracked phases under one slot),
    /// poll `try_wait` each tick, and never hold the supervisor while the
    /// helper runs.
    fn retry_pending_credential_cleanup(&self) -> Result<bool, StandaloneError> {
        if super::restore::pending_credential_cleanup(&self.paths.config)?.is_none() {
            return Ok(false);
        }
        if super::restore::journal_present(&self.roots.config) || self.loaded_settings().pending_storage.is_some() {
            return Ok(false);
        }
        super::restore::retire_old_credential(&self.roots.config, self.credentials.as_ref())
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn poll_transfer_jobs(&mut self) {
        if self.opts.server.is_none() || self.stopped || self.drain.is_some() || self.pending_restore {
            return;
        }
        let Some(store) = self.transfer_store() else {
            return;
        };
        if self.transfer_job.is_none() && !self.transfer_temp_swept {
            cleanup_export_snapshot_temps(&self.paths.backups);
            super::restore::cleanup_pending_temps(&self.generation_dir);
            self.transfer_temp_swept = true;
        }
        if let Some(id) = self.transfer_job.as_ref().map(|job| job.id.clone()) {
            if store.cancel_requested(&id).unwrap_or(false) {
                self.cancel_transfer_job();
                return;
            }
            if self
                .transfer_deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                self.timeout_transfer_job();
                return;
            }
            let exited = match self.transfer_job.as_mut().expect("job checked").child.try_wait() {
                Ok(Some(status)) => Some(status.success()),
                Ok(None) => None,
                Err(_) => {
                    self.abort_transfer_job("helper_failed");
                    return;
                }
            };
            if let Some(success) = exited {
                let job = self.transfer_job.take().expect("job checked");
                let stage = std::mem::replace(&mut self.transfer_stage, TransferJobStage::Export);
                cleanup_transfer_paths(&job.cleanup_paths);
                self.finish_transfer_job(job, success, stage);
            }
            return;
        }
        let slot = match store.pending_job() {
            Ok(Some(slot)) => slot,
            Ok(None) | Err(_) => return,
        };
        if slot.cancel_requested {
            let _ = store.finish_cancel(&slot.id);
            if slot.kind == super::transfer::TransferKind::Import {
                let _ = super::restore::clear_pending(&self.generation_dir);
            }
            if let Ok(paths) = store.slot_paths(&slot.id) {
                cleanup_slot_helper_temps(&paths);
                match slot.kind {
                    super::transfer::TransferKind::Export => {
                        let _ = remove_transfer_output(&paths.export_zip_tmp);
                        let _ = remove_transfer_output(&paths.export_zip);
                    }
                    super::transfer::TransferKind::Import => {
                        let _ = remove_transfer_output(&paths.preview_json);
                    }
                }
            }
            return;
        }
        let valid_work = matches!(
            (slot.kind, slot.state),
            (
                super::transfer::TransferKind::Export,
                super::transfer::TransferState::Preparing
            ) | (
                super::transfer::TransferKind::Import,
                super::transfer::TransferState::Inspecting
            )
        );
        if !valid_work {
            let _ = store.fail_job(&slot.id, "invalid_state");
            return;
        }
        if let Err(code) = self.transfer_binding_valid(&slot) {
            let _ = store.fail_job(&slot.id, code);
            if slot.kind == super::transfer::TransferKind::Import {
                let _ = super::restore::clear_pending(&self.generation_dir);
            }
            if let Ok(paths) = store.slot_paths(&slot.id) {
                cleanup_slot_helper_temps(&paths);
                match slot.kind {
                    super::transfer::TransferKind::Export => {
                        let _ = remove_transfer_output(&paths.export_zip_tmp);
                        let _ = remove_transfer_output(&paths.export_zip);
                    }
                    super::transfer::TransferKind::Import => {
                        let _ = remove_transfer_output(&paths.preview_json);
                    }
                }
            }
            return;
        }
        let paths = match store.slot_paths(&slot.id) {
            Ok(paths) => paths,
            Err(_) => {
                let _ = store.fail_job(&slot.id, "unsafe_slot");
                return;
            }
        };
        let spawned = match slot.kind {
            super::transfer::TransferKind::Export => self.spawn_transfer_export_job(&slot, &paths),
            super::transfer::TransferKind::Import => self.spawn_transfer_inspect_job(&slot, &paths),
        };
        match spawned {
            Ok(job) => {
                self.transfer_stage = match job.kind {
                    super::transfer::TransferKind::Export => TransferJobStage::Export,
                    super::transfer::TransferKind::Import => TransferJobStage::Inspect,
                };
                self.transfer_deadline = Some(Instant::now() + TRANSFER_HELPER_TIMEOUT);
                self.transfer_temp_swept = false;
                self.transfer_job = Some(job);
            }
            Err(code) => {
                let _ = store.fail_job(&slot.id, code);
                if slot.kind == super::transfer::TransferKind::Import {
                    let _ = super::restore::clear_pending(&self.generation_dir);
                    let _ = remove_transfer_output(&paths.preview_json);
                } else {
                    cleanup_export_snapshot_temps(&self.paths.backups);
                    let _ = remove_transfer_output(&paths.export_zip_tmp);
                    let _ = remove_transfer_output(&paths.export_zip);
                }
            }
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn spawn_transfer_export_job(
        &self,
        slot: &super::transfer::SupervisorSlot,
        paths: &super::transfer::SlotPaths,
    ) -> Result<PendingTransferJob, &'static str> {
        cleanup_slot_helper_temps(paths);
        remove_transfer_output(&paths.export_zip_tmp).map_err(|()| "unsafe_slot")?;
        remove_transfer_output(&paths.export_zip).map_err(|()| "unsafe_slot")?;
        cleanup_export_snapshot_temps(&self.paths.backups);
        let config = self.export_helper_config();
        let register = record_closure(
            self.generation_dir.clone(),
            self.generation.clone(),
            self.pid_records.clone(),
            "workspace:export".to_string(),
        );
        let destination = paths.export_zip_tmp.to_string_lossy().into_owned();
        match child::run_with_liveness_registered(
            "workspace:export",
            &["--destination", &destination],
            &config,
            self.generation_liveness_fd.as_ref(),
            &register,
        ) {
            Ok(child) => Ok(PendingTransferJob {
                id: slot.id.clone(),
                kind: super::transfer::TransferKind::Export,
                child,
                cleanup_paths: Vec::new(),
            }),
            Err(_) => {
                cleanup_export_snapshot_temps(&self.paths.backups);
                let _ = remove_transfer_output(&paths.export_zip_tmp);
                let _ = remove_transfer_output(&paths.export_zip);
                Err("export_failed")
            }
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn spawn_transfer_inspect_job(
        &self,
        slot: &super::transfer::SupervisorSlot,
        paths: &super::transfer::SlotPaths,
    ) -> Result<PendingTransferJob, &'static str> {
        let metadata = std::fs::symlink_metadata(&paths.upload_zip).map_err(|_| "upload_invalid")?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() != slot.size {
            return Err("upload_invalid");
        }
        cleanup_slot_helper_temps(paths);
        remove_transfer_output(&paths.preview_json).map_err(|()| "unsafe_slot")?;
        let _ = super::restore::clear_pending(&self.generation_dir);
        let config = self.archive_helper_config();
        let register = record_closure(
            self.generation_dir.clone(),
            self.generation.clone(),
            self.pid_records.clone(),
            "workspace:inspect".to_string(),
        );
        let source = paths.upload_zip.to_string_lossy().into_owned();
        let result = paths.preview_json.to_string_lossy().into_owned();
        match child::run_with_liveness_registered(
            "workspace:inspect",
            &["--source", &source, "--result", &result],
            &config,
            self.generation_liveness_fd.as_ref(),
            &register,
        ) {
            Ok(child) => Ok(PendingTransferJob {
                id: slot.id.clone(),
                kind: super::transfer::TransferKind::Import,
                child,
                cleanup_paths: Vec::new(),
            }),
            Err(_) => {
                let _ = remove_transfer_output(&paths.preview_json);
                Err("inspection_failed")
            }
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn spawn_transfer_prepare_job(
        &self,
        slot: &super::transfer::SupervisorSlot,
        paths: &super::transfer::SlotPaths,
    ) -> Result<PendingTransferJob, &'static str> {
        let config = self.archive_helper_config();
        let register = record_closure(
            self.generation_dir.clone(),
            self.generation.clone(),
            self.pid_records.clone(),
            "workspace:prepare".to_string(),
        );
        let source = paths.upload_zip.to_string_lossy().into_owned();
        let owner = slot.owner_id.to_string();
        let revision = slot.revision.to_string();
        let generation = self.generation.clone();
        match child::run_with_liveness_registered(
            "workspace:prepare",
            &[
                "--source",
                &source,
                "--generation",
                &generation,
                "--owner",
                &owner,
                "--revision",
                &revision,
            ],
            &config,
            self.generation_liveness_fd.as_ref(),
            &register,
        ) {
            Ok(child) => Ok(PendingTransferJob {
                id: slot.id.clone(),
                kind: super::transfer::TransferKind::Import,
                child,
                cleanup_paths: Vec::new(),
            }),
            Err(_) => {
                let _ = super::restore::clear_pending(&self.generation_dir);
                let _ = remove_transfer_output(&paths.preview_json);
                Err("inspection_failed")
            }
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn cleanup_import_pending_for_source(&self, source: &Path, digest: Option<&str>, preview: Option<&Path>) {
        let owns_pending = super::restore::load_pending(&self.generation_dir)
            .ok()
            .flatten()
            .is_some_and(|pending| pending.source == source && digest.is_none_or(|digest| pending.digest == digest));
        if owns_pending {
            let _ = super::restore::clear_pending(&self.generation_dir);
        } else {
            super::restore::cleanup_pending_temps(&self.generation_dir);
        }
        if let Some(preview) = preview {
            let _ = remove_transfer_output(preview);
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn finish_transfer_job(&mut self, job: PendingTransferJob, success: bool, stage: TransferJobStage) {
        let Some(store) = self.transfer_store() else {
            self.transfer_deadline = None;
            if job.kind == super::transfer::TransferKind::Export {
                cleanup_export_snapshot_temps(&self.paths.backups);
            } else {
                let source = self.paths.config.join("transfers").join(&job.id).join("upload.zip");
                let preview = self.paths.config.join("transfers").join(&job.id).join("preview.json");
                self.cleanup_import_pending_for_source(&source, None, Some(&preview));
            }
            return;
        };
        let Ok(paths) = store.slot_paths(&job.id) else {
            self.transfer_deadline = None;
            if job.kind == super::transfer::TransferKind::Export {
                cleanup_export_snapshot_temps(&self.paths.backups);
            } else {
                let source = self.paths.config.join("transfers").join(&job.id).join("upload.zip");
                let preview = self.paths.config.join("transfers").join(&job.id).join("preview.json");
                self.cleanup_import_pending_for_source(&source, None, Some(&preview));
            }
            return;
        };
        cleanup_slot_helper_temps(&paths);
        if job.kind == super::transfer::TransferKind::Export {
            cleanup_export_snapshot_temps(&self.paths.backups);
        }
        match stage {
            TransferJobStage::Export => {
                self.transfer_deadline = None;
                if !success {
                    let _ = store.fail_job(&job.id, "export_failed");
                    let _ = remove_transfer_output(&paths.export_zip_tmp);
                    let _ = remove_transfer_output(&paths.export_zip);
                    return;
                }
                if let Ok(Some(slot)) = store.pending_job()
                    && slot.id == job.id
                    && let Err(code) = self.transfer_binding_valid(&slot)
                {
                    let _ = store.fail_job(&job.id, code);
                    let _ = remove_transfer_output(&paths.export_zip_tmp);
                    let _ = remove_transfer_output(&paths.export_zip);
                    return;
                }
                match store.complete_export(&job.id) {
                    Ok(view) if view.state == super::transfer::TransferState::Ready => {
                        append_log(&self.paths.logs, &self.secrets, "workspace transfer export ready");
                    }
                    Ok(_) => {
                        let _ = remove_transfer_output(&paths.export_zip_tmp);
                        let _ = remove_transfer_output(&paths.export_zip);
                    }
                    Err(error) => {
                        let code = match error {
                            super::transfer::TransferError::Unsafe => "unsafe_slot",
                            _ => "export_failed",
                        };
                        let _ = store.fail_job(&job.id, code);
                        let _ = remove_transfer_output(&paths.export_zip_tmp);
                        let _ = remove_transfer_output(&paths.export_zip);
                    }
                }
            }
            TransferJobStage::Inspect => {
                if !success {
                    self.transfer_deadline = None;
                    let _ = store.fail_job(&job.id, "inspection_failed");
                    let _ = super::restore::clear_pending(&self.generation_dir);
                    let _ = remove_transfer_output(&paths.preview_json);
                    return;
                }
                self.continue_transfer_inspect(&store, &paths, &job.id);
            }
            TransferJobStage::PreparePending {
                owner_id,
                revision,
                digest,
                archive_version,
            } => {
                self.transfer_deadline = None;
                if !success {
                    let _ = store.fail_job(&job.id, "inspection_failed");
                    let _ = super::restore::clear_pending(&self.generation_dir);
                    let _ = remove_transfer_output(&paths.preview_json);
                    return;
                }
                self.publish_prepared_import(&store, &paths, &job.id, owner_id, revision, &digest, archive_version);
            }
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn continue_transfer_inspect(
        &mut self,
        store: &super::transfer::TransferStore,
        paths: &super::transfer::SlotPaths,
        id: &str,
    ) {
        let slot = match store.pending_job() {
            Ok(Some(slot)) if slot.id == id => slot,
            _ => return,
        };
        if slot.cancel_requested {
            self.transfer_deadline = None;
            let _ = store.finish_cancel(id);
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        if let Err(code) = self.transfer_binding_valid(&slot) {
            self.transfer_deadline = None;
            let _ = store.fail_job(id, code);
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        let result =
            match super::restore::InspectionResult::load(&paths.preview_json, &paths.upload_zip, &paths.preview_json) {
                Ok(result) => result,
                Err(_) => {
                    self.transfer_deadline = None;
                    let _ = store.fail_job(id, "preview_invalid");
                    let _ = super::restore::clear_pending(&self.generation_dir);
                    let _ = remove_transfer_output(&paths.preview_json);
                    return;
                }
            };
        match self.spawn_transfer_prepare_job(&slot, paths) {
            Ok(job) => {
                self.transfer_stage = TransferJobStage::PreparePending {
                    owner_id: slot.owner_id,
                    revision: slot.revision,
                    digest: result.digest,
                    archive_version: result.archive_version,
                };
                if self.transfer_deadline.is_none() {
                    self.transfer_deadline = Some(Instant::now() + TRANSFER_HELPER_TIMEOUT);
                }
                self.transfer_job = Some(job);
            }
            Err(code) => {
                self.transfer_deadline = None;
                let _ = store.fail_job(id, code);
                let _ = super::restore::clear_pending(&self.generation_dir);
                let _ = remove_transfer_output(&paths.preview_json);
            }
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    fn publish_prepared_import(
        &self,
        store: &super::transfer::TransferStore,
        paths: &super::transfer::SlotPaths,
        id: &str,
        owner_id: u64,
        revision: u64,
        digest: &str,
        archive_version: u16,
    ) {
        let slot = match store.pending_job() {
            Ok(Some(slot)) if slot.id == id => slot,
            _ => {
                self.cleanup_import_pending_for_source(&paths.upload_zip, Some(digest), Some(&paths.preview_json));
                return;
            }
        };
        if slot.cancel_requested {
            let _ = store.finish_cancel(id);
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        let pending = match super::restore::load_pending(&self.generation_dir) {
            Ok(Some(pending)) => pending,
            _ => {
                let _ = store.fail_job(id, "preview_invalid");
                let _ = super::restore::clear_pending(&self.generation_dir);
                let _ = remove_transfer_output(&paths.preview_json);
                return;
            }
        };
        if pending.source != paths.upload_zip || pending.digest != digest || pending.archive_version != archive_version
        {
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = store.fail_job(id, "preview_mismatch");
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        if pending.owner_id != owner_id || pending.settings_revision != revision {
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = store.fail_job(id, "revision_conflict");
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        if super::restore::ensure_staging_space(&self.paths.backups, pending.uncompressed_size).is_err() {
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = store.fail_job(id, "insufficient_space");
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        // Re-read the binding immediately before publishing Ready, after all
        // helper/background work and preview validation are complete.
        let fresh = match store.pending_job() {
            Ok(Some(slot)) if slot.id == id => slot,
            _ => {
                self.cleanup_import_pending_for_source(&paths.upload_zip, Some(digest), Some(&paths.preview_json));
                return;
            }
        };
        if fresh.cancel_requested {
            let _ = store.finish_cancel(id);
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        if let Err(code) = self.transfer_binding_valid(&fresh) {
            let _ = super::restore::clear_pending(&self.generation_dir);
            let _ = store.fail_job(id, code);
            let _ = remove_transfer_output(&paths.preview_json);
            return;
        }
        match store.complete_import(id) {
            Ok(view) if view.state == super::transfer::TransferState::Ready => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace transfer import preview ready",
                );
            }
            Ok(_) => {
                let _ = super::restore::clear_pending(&self.generation_dir);
                let _ = remove_transfer_output(&paths.preview_json);
            }
            Err(_) => {
                let _ = super::restore::clear_pending(&self.generation_dir);
                let _ = store.fail_job(id, "storage_unavailable");
                let _ = remove_transfer_output(&paths.preview_json);
            }
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn take_transfer_job(&mut self) -> Option<PendingTransferJob> {
        self.transfer_deadline = None;
        self.transfer_job.take()
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn kill_transfer_job(job: &mut PendingTransferJob) {
        let _ = job.child.kill();
        let _ = job.child.wait();
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn cancel_transfer_job(&mut self) {
        let Some(mut job) = self.take_transfer_job() else {
            return;
        };
        Self::kill_transfer_job(&mut job);
        cleanup_transfer_paths(&job.cleanup_paths);
        if job.kind == super::transfer::TransferKind::Export {
            cleanup_export_snapshot_temps(&self.paths.backups);
        } else {
            let _ = super::restore::clear_pending(&self.generation_dir);
        }
        if let Some(store) = self.transfer_store() {
            let _ = store.finish_cancel(&job.id);
            if let Ok(paths) = store.slot_paths(&job.id) {
                cleanup_slot_helper_temps(&paths);
                match job.kind {
                    super::transfer::TransferKind::Export => {
                        let _ = remove_transfer_output(&paths.export_zip_tmp);
                        let _ = remove_transfer_output(&paths.export_zip);
                    }
                    super::transfer::TransferKind::Import => {
                        let _ = remove_transfer_output(&paths.preview_json);
                    }
                }
            }
        }
        append_log(&self.paths.logs, &self.secrets, "workspace transfer helper cancelled");
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn timeout_transfer_job(&mut self) {
        let Some(mut job) = self.take_transfer_job() else {
            return;
        };
        Self::kill_transfer_job(&mut job);
        cleanup_transfer_paths(&job.cleanup_paths);
        if job.kind == super::transfer::TransferKind::Export {
            cleanup_export_snapshot_temps(&self.paths.backups);
        } else {
            let _ = super::restore::clear_pending(&self.generation_dir);
        }
        if let Some(store) = self.transfer_store() {
            let code = match job.kind {
                super::transfer::TransferKind::Export => "export_timeout",
                super::transfer::TransferKind::Import => "inspect_timeout",
            };
            let _ = store.fail_job(&job.id, code);
            if let Ok(paths) = store.slot_paths(&job.id) {
                cleanup_slot_helper_temps(&paths);
                match job.kind {
                    super::transfer::TransferKind::Export => {
                        let _ = remove_transfer_output(&paths.export_zip_tmp);
                        let _ = remove_transfer_output(&paths.export_zip);
                    }
                    super::transfer::TransferKind::Import => {
                        let _ = remove_transfer_output(&paths.preview_json);
                    }
                }
            }
        }
        append_log(&self.paths.logs, &self.secrets, "workspace transfer helper timed out");
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn abort_transfer_job(&mut self, code: &'static str) {
        let Some(mut job) = self.take_transfer_job() else {
            return;
        };
        Self::kill_transfer_job(&mut job);
        cleanup_transfer_paths(&job.cleanup_paths);
        if job.kind == super::transfer::TransferKind::Export {
            cleanup_export_snapshot_temps(&self.paths.backups);
        } else {
            let _ = super::restore::clear_pending(&self.generation_dir);
        }
        if let Some(store) = self.transfer_store() {
            let _ = store.fail_job(&job.id, code);
            if let Ok(paths) = store.slot_paths(&job.id) {
                cleanup_slot_helper_temps(&paths);
                match job.kind {
                    super::transfer::TransferKind::Export => {
                        let _ = remove_transfer_output(&paths.export_zip_tmp);
                        let _ = remove_transfer_output(&paths.export_zip);
                    }
                    super::transfer::TransferKind::Import => {
                        let _ = remove_transfer_output(&paths.preview_json);
                    }
                }
            }
        }
    }

    /// Shutdown preserves the unresolved slot state for the next boot to
    /// retry safely after this owned helper has fully exited.
    fn stop_transfer_job_for_shutdown(&mut self) {
        let Some(mut job) = self.take_transfer_job() else {
            return;
        };
        Self::kill_transfer_job(&mut job);
        cleanup_transfer_paths(&job.cleanup_paths);
        if job.kind == super::transfer::TransferKind::Export {
            cleanup_export_snapshot_temps(&self.paths.backups);
        } else {
            let _ = super::restore::clear_pending(&self.generation_dir);
        }
        if let Some(store) = self.transfer_store()
            && let Ok(paths) = store.slot_paths(&job.id)
        {
            cleanup_slot_helper_temps(&paths);
            match job.kind {
                super::transfer::TransferKind::Export => {
                    let _ = remove_transfer_output(&paths.export_zip_tmp);
                    let _ = remove_transfer_output(&paths.export_zip);
                }
                super::transfer::TransferKind::Import => {
                    let _ = remove_transfer_output(&paths.preview_json);
                }
            }
        }
        append_log(
            &self.paths.logs,
            &self.secrets,
            "workspace transfer helper stopped for shutdown",
        );
    }

    /// Poll the background update gate (file reads only, no network).
    /// A due check is handed to [`Self::start_update_check`] on a side
    /// thread so supervision and startup are never blocked by it.
    fn poll_update_check(&mut self) {
        if self.stopped || self.drain.is_some() {
            return;
        }
        if super::updates::background_due(&self.paths.config, super::updates::now_secs()) {
            self.start_update_check(false);
        }
    }

    /// Start one update check on a side thread inside a short-lived
    /// framework scope built from the serving HTTP child's own
    /// environment (the same pattern as the tray-lock revocation), so
    /// the Laravel HTTP client (and its test fake) owns the request.
    /// Synchronous pre-gates (configured slug, opt-out, retry deadline,
    /// background interval) run before spawning: a declined check costs
    /// no application boot and no request. Returns whether a check was
    /// started. The check itself re-gates inside `updates::check`.
    fn start_update_check(&self, manual: bool) -> bool {
        use std::sync::atomic::Ordering;
        if self.stopped || self.is_draining() || self.pending_restart {
            return false;
        }
        if self.update_check_running.swap(true, Ordering::SeqCst) {
            return false;
        }
        let release = |running: &std::sync::Arc<std::sync::atomic::AtomicBool>| {
            running.store(false, Ordering::SeqCst);
        };
        let now = super::updates::now_secs();
        let config_dir = self.paths.config.clone();
        // Fail closed on any settings-load error (see
        // `updates::settings_enabled`): an unreadable preferences file
        // must never re-enable checks behind the opt-out.
        let update_enabled = super::updates::settings_enabled(&config_dir);
        let state = super::updates::load_state(&config_dir);
        let blocked = state.checks_blocked();
        let allowed = !blocked
            && super::updates::repository().is_some()
            && update_enabled
            && super::updates::retry_allows(&state, now)
            && (manual || super::updates::due(now, state.last_attempt, true));
        if !allowed {
            release(&self.update_check_running);
            return false;
        }
        let http_config = self
            .role_configs
            .iter()
            .find(|(role, _)| *role == Role::Http)
            .map(|(_, config)| config.clone())
            .unwrap_or_else(|| self.base_child.clone());
        let running = self.update_check_running.clone();
        let logs = self.paths.logs.clone();
        std::thread::spawn(move || {
            // RAII single-flight release: the flag resets when this
            // guard drops, including on unwind if the check panics —
            // a stuck flag would disable updates until restart.
            let _guard = UpdateCheckGuard(running);
            let outcome = run_update_check_via_app(&http_config, &config_dir, manual);
            match outcome {
                Some(super::updates::CheckOutcome::Checked(Some(_))) => {
                    append_log(&logs, &[], "update check found a newer stable release");
                }
                Some(super::updates::CheckOutcome::Checked(None)) => {
                    append_log(&logs, &[], "update check completed; no newer stable release");
                }
                Some(other) => {
                    append_log(
                        &logs,
                        &[],
                        &format!("update check finished without a notice: {other:?}"),
                    );
                }
                None => append_log(&logs, &[], "update check could not run"),
            }
        });
        true
    }

    /// Start one background download for the displayed release version.
    /// The synchronous gate binds the key to a freshly derived notice,
    /// the compiled release repository, the current target and settings,
    /// persists `Downloading` with a fresh ID, then hands transfer work
    /// to a side thread. Returns whether a download was started.
    pub fn start_download(&self, key: super::updates::ReleaseKey) -> bool {
        use std::sync::atomic::Ordering;
        if self.stopped
            || self.is_draining()
            || self.pending_restart
            || self.pending_storage.is_some()
            || self.pending_restore
        {
            return false;
        }
        if self.locked || !self.workspace_unlocked(&self.paths.database) {
            return false;
        }
        if self.update_check_running.swap(true, Ordering::SeqCst) {
            return false;
        }
        let release = |running: &std::sync::Arc<std::sync::atomic::AtomicBool>| {
            running.store(false, Ordering::SeqCst);
        };
        let config_dir = self.paths.config.clone();
        let id = match random_hex(16) {
            Ok(id) => id,
            Err(_) => {
                release(&self.update_check_running);
                return false;
            }
        };
        let job = match super::updates::begin_download(&config_dir, key, &id) {
            Ok(Some(job)) => job,
            Ok(None) | Err(_) => {
                release(&self.update_check_running);
                return false;
            }
        };
        let http_config = self
            .role_configs
            .iter()
            .find(|(role, _)| *role == Role::Http)
            .map(|(_, config)| config.clone())
            .unwrap_or_else(|| self.base_child.clone());
        let task = DownloadTask {
            config: config_dir,
            database: self.paths.database.clone(),
            session_lifetime_secs: self.session_lifetime_secs(),
            exe: self.base_child.executable.clone(),
            key,
            id,
            job,
        };
        let running = self.update_check_running.clone();
        let logs = self.paths.logs.clone();
        #[cfg(test)]
        let test_app = self.test_update_app.clone();
        std::thread::spawn(move || {
            let _guard = UpdateCheckGuard(running);
            let outcome = run_update_download_via_app(
                &http_config,
                task,
                #[cfg(test)]
                test_app,
            );
            match outcome {
                Some(DownloadOutcome::Ready) => append_log(&logs, &[], "update download ready"),
                Some(DownloadOutcome::Failed(failure)) => {
                    append_log(&logs, &[], &format!("update download failed: {failure}"));
                }
                Some(DownloadOutcome::Ignored) => {}
                None => append_log(&logs, &[], "update download could not run"),
            }
        });
        true
    }

    /// Explicit owner authorization to install the prepared release. Every
    /// readiness, identity, write-access, unlocked-owner and single-flight
    /// condition is rechecked here; only then does an update queued behind
    /// the normal graceful drain become installable. Ordinary restarts,
    /// quits, downloads and checks never set this pending stage.
    fn start_install(&mut self, key: super::updates::ReleaseKey) {
        if self.stopped
            || self.is_draining()
            || self.pending_restart
            || self.pending_update.is_some()
            || self.pending_storage.is_some()
            || self.pending_restore
        {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "update installation rejected: another operation is in progress",
            );
            return;
        }
        self.poll_lock_state();
        if self.locked || !self.workspace_unlocked(&self.paths.database) {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "update installation rejected: workspace owner is locked",
            );
            return;
        }
        if self.update_check_running.load(std::sync::atomic::Ordering::SeqCst) {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "update installation rejected: an update operation is already active",
            );
            return;
        }
        let stage = match self.check_install_prerequisites(Some(key), None) {
            Ok(stage) => stage,
            Err(reason) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("update installation rejected: {reason}"),
                );
                return;
            }
        };
        if self.opts.server.is_some() {
            if super::server_update::journal_present(&self.paths.config)
                || super::restore::journal_present(&self.paths.config)
                || self.loaded_settings().pending_storage.is_some()
                || super::server::require_owner(&self.paths, &self.installation_id).is_err()
            {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "update installation rejected: pending maintenance or unhealthy owner",
                );
                return;
            }
            if self.maintenance_lock.is_some() {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "update installation rejected: maintenance operation active",
                );
                return;
            }
            match super::server::MaintenanceLock::acquire_operation(
                &self.paths.config,
                super::server::MaintenanceOperation::Update,
            ) {
                Ok(lock) => self.maintenance_lock = Some(lock),
                Err(_) => {
                    append_log(
                        &self.paths.logs,
                        &self.secrets,
                        "update installation rejected: maintenance operation active",
                    );
                    return;
                }
            }
        }
        self.update_check_running
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.pending_update = Some(stage);
        self.pending_restart = true;
        self.begin_drain();
    }

    fn check_install_prerequisites(
        &self,
        key: Option<super::updates::ReleaseKey>,
        expected: Option<&super::updates::Stage>,
    ) -> Result<super::updates::Stage, String> {
        if !super::updates::settings_enabled(&self.paths.config) {
            return Err("update checks are disabled".to_owned());
        }
        let Some(slug) = super::updates::download_repository() else {
            return Err("release repository is unavailable".to_owned());
        };
        let state = super::updates::load_state(&self.paths.config);
        let ready = match &state.phase {
            super::updates::Phase::Ready(stage) => stage.clone(),
            _ => return Err("update is not ready".to_owned()),
        };
        if let Some(key) = key
            && super::updates::release_key(&ready.version) != Some(key)
        {
            return Err("update version does not match".to_owned());
        }
        if let Some(expected) = expected
            && &ready != expected
        {
            return Err("prepared update changed".to_owned());
        }
        if super::updates::release_key(&ready.version).is_none() {
            return Err("update version is invalid".to_owned());
        }
        let current = super::updates::current_version().ok_or_else(|| "current version is unavailable".to_owned())?;
        let target = super::updates::Target::current().ok_or_else(|| "unsupported update target".to_owned())?;
        let notice = super::updates::available_notice(&state, &slug, &current, target)
            .ok_or_else(|| "update notice is no longer current".to_owned())?;
        if notice.version != ready.version {
            return Err("update notice version changed".to_owned());
        }
        if super::update_download::verify_staged(&self.base_child.executable, target, &ready).is_err() {
            return Err("staged update bytes are invalid".to_owned());
        }
        let installation_id = settings::installation_id(&self.paths.config)
            .map_err(|_| "installation identity is unavailable".to_owned())?;
        if installation_id != self.installation_id {
            return Err("installation identity changed".to_owned());
        }
        probe_install_write_access(&self.base_child.executable, target, &ready.id)?;
        Ok(ready)
    }

    fn record_install_failure(&mut self, failure: super::updates::Failure, step: &str, reason: &str) {
        let mut state = super::updates::load_state(&self.paths.config);
        state.phase = super::updates::Phase::Failed(failure);
        let saved = super::updates::save_state(&self.paths.config, &state);
        append_log(
            &self.paths.logs,
            &self.secrets,
            &format!(
                "update install stopped before replacement during {step}: {reason}; recovery files preserved if any"
            ),
        );
        if saved.is_err() {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "update failure state could not be saved",
            );
        }
    }

    fn resume_after_failed_update(&mut self) -> Result<bool, StandaloneError> {
        self.pending_update = None;
        self.pending_restart = false;
        self.release_maintenance_operation(super::server::MaintenanceOperation::Update);
        self.update_check_running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.spawn_next_generation()?;
        Ok(false)
    }

    /// Execute the drained update handoff. `true` exits the supervisor for
    /// the waiting helper; `false` resumes the current install after a
    /// pre-replacement failure. Only explicit owner-authorized drains reach
    /// here.
    pub fn finish_update(&mut self, stage: super::updates::Stage) -> Result<bool, StandaloneError> {
        if self.drain_incomplete || !await_descendants_gone(self.gen_started, &[], self.opts.descendant_grace) {
            self.record_install_failure(
                super::updates::Failure::Install,
                "drain",
                "previous services did not exit",
            );
            self.pending_update = None;
            self.pending_restart = false;
            self.release_maintenance_operation(super::server::MaintenanceOperation::Update);
            self.update_check_running
                .store(false, std::sync::atomic::Ordering::SeqCst);
            return Err(StandaloneError::BootFailed);
        }
        self.poll_lock_state();
        if self.locked || !self.workspace_unlocked(&self.paths.database) {
            self.record_install_failure(super::updates::Failure::Install, "lock", "workspace owner is locked");
            return self.resume_after_failed_update();
        }
        if let Err(reason) = self.check_install_prerequisites(None, Some(&stage)) {
            self.record_install_failure(super::updates::Failure::Install, "preflight", &reason);
            return self.resume_after_failed_update();
        }
        let owner_pid = std::process::id();
        let owner_started = process_started(owner_pid);
        if owner_started == 0 {
            self.record_install_failure(
                super::updates::Failure::Install,
                "preflight",
                "owner process identity is unavailable",
            );
            return self.resume_after_failed_update();
        }
        let install = super::update_install::Install {
            stage: stage.clone(),
            executable: self.base_child.executable.clone(),
            installation_id: self.installation_id.clone(),
            database: self.paths.database.clone(),
            backups: self.paths.backups.clone(),
            owner_pid,
            owner_started,
        };
        let http_config = self
            .role_configs
            .iter()
            .find(|(role, _)| *role == Role::Http)
            .map(|(_, config)| config.clone())
            .unwrap_or_else(|| self.base_child.clone());
        if self.opts.server.is_some() {
            // Server mode replaces the executable in place and execs it in
            // this same supervised process; never use the detached helper.
            match super::server_update::install(&self.paths, &install, &http_config) {
                Ok(_) => {
                    self.record_install_failure(
                        super::updates::Failure::Install,
                        "handoff",
                        "server update exec returned unexpectedly",
                    );
                    if super::server_update::settle_failed_install(&self.paths).is_err() {
                        return Err(StandaloneError::BootFailed);
                    }
                    super::server_update::store_failed_outcome(&self.paths.config);
                    return self.resume_after_failed_update();
                }
                Err(error) => {
                    self.record_install_failure(super::updates::Failure::Install, "server install", &error.to_string());
                    if super::server_update::settle_failed_install(&self.paths).is_err() {
                        return Err(StandaloneError::BootFailed);
                    }
                    super::server_update::store_failed_outcome(&self.paths.config);
                    return self.resume_after_failed_update();
                }
            }
        }
        let backup = run_save_recovery_via_app(&http_config, &self.paths, &stage.id);
        if let Err(error) = backup {
            self.record_install_failure(super::updates::Failure::Backup, "backup", &error.to_string());
            return self.resume_after_failed_update();
        }
        match super::update_install::launch(&self.paths, &install) {
            Ok(()) => {
                if let Some(lock) = self.maintenance_lock.take() {
                    lock.persist_marker();
                }
                Ok(true)
            }
            Err(error) => {
                self.record_install_failure(super::updates::Failure::Install, "helper launch", &error.to_string());
                self.resume_after_failed_update()
            }
        }
    }

    /// Respawn every service that is not running (deliberate user
    /// retry resets that role's restart budget). Queue recovery runs
    /// inside `respawn` before a replacement worker starts.
    fn retry_failed(&mut self) {
        if self.stopped || self.drain.is_some() {
            return;
        }
        let mut retried = false;
        for role in SPAWN_ORDER {
            if self.services.iter().any(|(present, _)| *present == role) {
                continue;
            }
            self.budgets[role.index()].failures.clear();
            match self.respawn(role) {
                Ok(()) => {
                    retried = true;
                    append_log(
                        &self.paths.logs,
                        &self.secrets,
                        &format!("service {} restarted by retry", role.name()),
                    );
                }
                Err(_) => append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("service {} could not be restarted by retry", role.name()),
                ),
            }
        }
        if retried {
            let _ = self.write_pids();
            let _ = self.write_status();
        }
    }

    /// Export a portable workspace archive: the supervisor owns the
    /// native Save dialog (suggesting `cv-workspace-YYYY-MM-DD.zip`),
    /// then a private one-shot `workspace:export` child reads a
    /// read-only snapshot — no scheduler, no AI key, no live workers.
    /// Cancelling the dialog spawns nothing and leaves nothing behind.
    fn export_workspace(&mut self) {
        if self.stopped || self.drain.is_some() || std::env::var_os("CV_SUPPRESS_BROWSER_OPEN").is_some() {
            return;
        }
        let suggested = format!("cv-workspace-{}.zip", super::backup::today_stamp());
        let Some(destination) = rfd::FileDialog::new()
            .set_title("Export workspace archive")
            .set_file_name(&suggested)
            .add_filter("Workspace archive", &["zip"])
            .save_file()
        else {
            return;
        };
        match self.run_workspace_export(&destination) {
            Ok(()) => append_log(&self.paths.logs, &self.secrets, "workspace export completed"),
            Err(()) => append_log(&self.paths.logs, &self.secrets, "workspace export failed"),
        }
    }

    fn run_workspace_export(&mut self, destination: &Path) -> Result<(), ()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let snapshot = self
            .paths
            .backups
            .join(format!("export-source-{stamp}-{}.sqlite", std::process::id()));
        let staged = database::snapshot(&self.paths.database, &snapshot)
            .map_err(|_| ())
            .and_then(|()| {
                let read_only = database::read_only_url(&snapshot).map_err(|_| ())?;
                let config = self
                    .base_child
                    .clone()
                    .with_database_url(read_only)
                    .with_env("STANDALONE_DATABASE_PATH", &snapshot.to_string_lossy())
                    .with_env("STANDALONE_BACKUPS_DIR", &self.paths.backups.to_string_lossy());
                let register = record_closure(
                    self.generation_dir.clone(),
                    self.generation.clone(),
                    self.pid_records.clone(),
                    "workspace:export".to_string(),
                );
                let destination_arg = destination.to_string_lossy().into_owned();
                let child = child::run_with_liveness_registered(
                    "workspace:export",
                    &["--destination", &destination_arg],
                    &config,
                    self.generation_liveness_fd.as_ref(),
                    &register,
                )
                .map_err(|_| ())?;
                wait_for_export(child)
            });
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(PathBuf::from(format!("{}{suffix}", snapshot.display())));
        }
        staged
    }

    /// Choose a workspace archive natively, validate it read-only,
    /// and store the digest/revision-bound pending preview for the
    /// authenticated settings page. Cancelling or a rejected archive
    /// leaves no pending preview; nothing live is written either way.
    fn inspect_workspace(&mut self) {
        if self.stopped || self.drain.is_some() || std::env::var_os("CV_SUPPRESS_BROWSER_OPEN").is_some() {
            return;
        }
        let _ = super::restore::clear_pending(&self.generation_dir);
        let Some(source) = rfd::FileDialog::new()
            .set_title("Choose workspace archive to restore")
            .add_filter("Workspace archive", &["zip"])
            .pick_file()
        else {
            return;
        };
        let Some(owner_id) = self.owner_id() else {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "workspace restore preview failed: no owner",
            );
            return;
        };
        let pending = match super::restore::prepare_pending(
            &self.generation_dir,
            &source,
            owner_id,
            self.loaded_settings().revision,
        ) {
            Ok(pending) => pending,
            Err(error) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("workspace restore preview rejected: {error}"),
                );
                return;
            }
        };
        if super::restore::ensure_staging_space(&self.paths.backups, pending.uncompressed_size).is_err() {
            let _ = super::restore::clear_pending(&self.generation_dir);
            append_log(
                &self.paths.logs,
                &self.secrets,
                "workspace restore preview rejected: insufficient staging space",
            );
            return;
        }
        append_log(&self.paths.logs, &self.secrets, "workspace restore preview ready");
    }

    /// Confirmation re-verifies the stored preview end to end
    /// (owner, settings revision, recomputed archive digest), marks
    /// it approved, and queues the staged replacement behind a full
    /// drain: `restore_restart` re-verifies and consumes the record
    /// once every service has stopped (Plan 04 admission discipline).
    fn confirm_restore_preview(&mut self) {
        if self.stopped || self.drain.is_some() || self.pending_restore {
            if self.opts.server.is_some() {
                let reason = if self.stopped {
                    "stopped"
                } else if self.drain.is_some() {
                    "draining"
                } else {
                    "restore pending"
                };
                self.reject_claimed_restore(reason);
            }
            return;
        }
        self.poll_lock_state();
        if self.opts.server.is_some() {
            self.confirm_server_restore_preview();
            return;
        }
        if self.locked {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "workspace restore confirmation rejected while locked",
            );
            return;
        }
        let Some(owner_id) = self.owner_id() else {
            let _ = super::restore::clear_pending(&self.generation_dir);
            append_log(
                &self.paths.logs,
                &self.secrets,
                "workspace restore confirmation rejected: no owner",
            );
            return;
        };
        match super::restore::approve_pending(&self.generation_dir, owner_id, self.loaded_settings().revision) {
            Ok(_) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore confirmed for the exact archive and settings revision; draining to stage the replacement",
                );
                self.pending_restore = true;
                self.pending_restart = true;
                self.begin_drain();
            }
            Err(error) => {
                let _ = super::restore::clear_pending(&self.generation_dir);
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("workspace restore confirmation rejected: {error}"),
                );
            }
        }
    }

    fn confirm_server_restore_preview(&mut self) {
        if self.locked {
            self.reject_claimed_restore("locked");
            return;
        }
        let Some(owner_id) = self.owner_id() else {
            self.reject_claimed_restore("no owner");
            return;
        };
        if super::restore::pending_credential_cleanup(&self.roots.config)
            .ok()
            .flatten()
            .is_some()
        {
            self.reject_claimed_restore("credential cleanup pending");
            return;
        }
        let Some(store) = self.transfer_store() else {
            self.reject_claimed_restore("transfer store unavailable");
            return;
        };
        let slot = match store.restoring_import() {
            Ok(Some(slot)) => slot,
            Ok(None) => {
                // Never blindly clear a native pending preview when no
                // confirmed transfer exists for this server generation.
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore confirmation rejected: no confirmed transfer",
                );
                return;
            }
            Err(_) => {
                self.reject_claimed_restore("transfer unreadable");
                return;
            }
        };
        let pending = match super::restore::load_pending(&self.generation_dir) {
            Ok(Some(pending)) => pending,
            _ => {
                self.fail_restoring_slot(&store, &slot, "missing preview");
                return;
            }
        };
        let paths = match store.slot_paths(&slot.id) {
            Ok(paths) => paths,
            Err(_) => {
                self.fail_restoring_slot(&store, &slot, "unreadable transfer slot");
                return;
            }
        };
        if pending.owner_id != owner_id
            || pending.owner_id != slot.owner_id
            || pending.settings_revision != slot.revision
            || pending.source != paths.upload_zip
        {
            self.fail_restoring_slot(&store, &slot, "preview/transfer binding mismatch");
            return;
        }
        if self.transfer_binding_valid(&slot).is_err() {
            self.fail_restoring_slot(&store, &slot, "stale session or binding");
            return;
        }
        if self
            .maintenance_lock
            .as_ref()
            .and_then(super::server::MaintenanceLock::operation)
            != Some(super::server::MaintenanceOperation::Restore)
        {
            if self.maintenance_lock.is_some() {
                self.fail_restoring_slot(&store, &slot, "maintenance busy");
                return;
            }
            match super::server::MaintenanceLock::acquire_operation(
                &self.roots.config,
                super::server::MaintenanceOperation::Restore,
            ) {
                Ok(lock) => self.maintenance_lock = Some(lock),
                Err(_) => {
                    self.fail_restoring_slot(&store, &slot, "maintenance busy");
                    return;
                }
            }
        }
        match super::restore::approve_pending(&self.generation_dir, owner_id, self.loaded_settings().revision) {
            Ok(_) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore confirmed for the exact archive and settings revision; draining to stage the replacement",
                );
                self.restore_transfer = Some(slot.id);
                self.pending_restore = true;
                self.pending_restart = true;
                self.begin_drain();
            }
            Err(_) => {
                self.fail_restoring_slot(&store, &slot, "approval rejected");
            }
        }
    }

    fn claimed_restore_store(&self) -> Option<super::transfer::TransferStore> {
        self.transfer_store()
            .or_else(|| super::transfer::TransferStore::recovery(&self.paths.config).ok())
    }

    /// Every post-claim supervisor rejection must leave the transfer in a
    /// coherent terminal state: mark the Restoring slot Failed and only then
    /// publish the matching safe outcome. Ignore duplicate confirmations for
    /// the restore that is already actively draining.
    fn reject_claimed_restore(&mut self, reason: &'static str) -> bool {
        if self.opts.server.is_none() {
            return false;
        }
        let Some(store) = self.claimed_restore_store() else {
            append_log(
                &self.paths.logs,
                &self.secrets,
                &format!("workspace restore rejection could not open transfer store: {reason}"),
            );
            return false;
        };
        let slot = match store.restoring_import() {
            Ok(Some(slot)) => slot,
            Ok(None) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("workspace restore confirmation rejected: {reason}"),
                );
                return false;
            }
            Err(_) => {
                if let Some(id) = self.pending_restore_transfer_id() {
                    return self.fail_restoring_slot_by_id(&store, &id, reason);
                }
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("workspace restore rejection could not read transfer: {reason}"),
                );
                return false;
            }
        };
        if self.pending_restore && self.restore_transfer.as_deref() == Some(slot.id.as_str()) {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "duplicate restore confirmation ignored while restore is in progress",
            );
            return false;
        }
        self.fail_restoring_slot(&store, &slot, reason)
    }

    fn pending_restore_transfer_id(&self) -> Option<String> {
        let pending = super::restore::load_pending(&self.generation_dir).ok().flatten()?;
        if pending.source.file_name()?.to_str()? != "upload.zip" {
            return None;
        }
        let slot_dir = pending.source.parent()?;
        if slot_dir.parent()? != self.paths.config.join("transfers") {
            return None;
        }
        let id = slot_dir.file_name()?.to_str()?;
        valid_transfer_id(id).then(|| id.to_owned())
    }

    fn clear_owned_restore_pending(&self, id: &str, store: Option<&super::transfer::TransferStore>) {
        if !valid_transfer_id(id) {
            return;
        }
        let expected_upload = store
            .and_then(|store| store.slot_paths(id).ok())
            .map(|paths| paths.upload_zip)
            .unwrap_or_else(|| self.paths.config.join("transfers").join(id).join("upload.zip"));
        let owns_pending = match super::restore::load_pending(&self.generation_dir) {
            Ok(Some(pending)) => pending.source == expected_upload,
            Err(_) => true,
            Ok(None) => false,
        };
        if owns_pending {
            let _ = super::restore::clear_pending(&self.generation_dir);
        }
        if let Some(store) = store
            && let Ok(paths) = store.slot_paths(id)
        {
            let _ = remove_transfer_output(&paths.preview_json);
        }
    }

    fn fail_restoring_slot(
        &mut self,
        store: &super::transfer::TransferStore,
        slot: &super::transfer::SupervisorSlot,
        reason: &str,
    ) -> bool {
        self.fail_restoring_slot_by_id(store, &slot.id, reason)
    }

    fn fail_restoring_slot_by_id(&mut self, store: &super::transfer::TransferStore, id: &str, reason: &str) -> bool {
        if store.fail_restore(id, "restore_failed").is_err()
            && store.fail_restoring_unlocked(id, "restore_failed").is_err()
        {
            append_log(
                &self.paths.logs,
                &self.secrets,
                &format!("workspace restore rejection could not finalize transfer: {reason}"),
            );
            return false;
        }
        self.clear_owned_restore_pending(id, Some(store));
        if super::restore::store_maintenance_outcome(&self.roots.config, &super::restore::restore_failed_outcome())
            .is_err()
        {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "workspace restore failure outcome could not be recorded",
            );
        }
        self.release_maintenance_operation(super::server::MaintenanceOperation::Restore);
        append_log(
            &self.paths.logs,
            &self.secrets,
            &format!("workspace restore confirmation rejected: {reason}"),
        );
        true
    }

    /// Retry finalizing a Restoring slot left behind when a failed restore's
    /// terminal metadata update or store open failed transiently. Only runs
    /// after the supervisor already owned the Restore maintenance lock and
    /// no restore drain/journal/candidate handoff is active.
    fn retry_unresolved_restore_finalization(&mut self) -> bool {
        if self.opts.server.is_none() || self.pending_restore || self.drain.is_some() || self.stopped {
            return false;
        }
        let config = self.paths.config.clone();
        if super::restore::journal_present(&config) || self.loaded_settings().pending_storage.is_some() {
            return false;
        }
        if self
            .maintenance_lock
            .as_ref()
            .and_then(super::server::MaintenanceLock::operation)
            != Some(super::server::MaintenanceOperation::Restore)
        {
            return false;
        }
        if super::restore::committed_restore_candidate(&config)
            .ok()
            .flatten()
            .is_some()
        {
            return false;
        }
        let Some(store) = self.claimed_restore_store() else {
            return false;
        };
        let Ok(Some(slot)) = store.restoring_import() else {
            return false;
        };
        let id = slot.id.clone();
        self.fail_restoring_slot_by_id(&store, &id, "restore finalization retry")
    }

    fn finish_restore_transfer_state(&mut self, id: Option<String>, committed: bool, clear_credential_record: bool) {
        if self.opts.server.is_none() {
            return;
        }
        let transfer_id = id.or_else(|| self.restore_transfer.take());
        let mut finalized = true;
        if let Some(id) = transfer_id {
            match self.claimed_restore_store() {
                Some(store) => {
                    let result = if committed {
                        store.complete_restore(&id)
                    } else {
                        store.fail_restore(&id, "restore_failed")
                    };
                    if result.is_ok() {
                        if committed {
                            if let Ok(paths) = store.slot_paths(&id) {
                                let _ = remove_transfer_output(&paths.preview_json);
                            }
                        } else {
                            self.clear_owned_restore_pending(&id, Some(&store));
                        }
                    } else {
                        finalized = false;
                        append_log(
                            &self.paths.logs,
                            &self.secrets,
                            "workspace restore finalization could not update transfer",
                        );
                    }
                }
                None => {
                    finalized = false;
                    append_log(
                        &self.paths.logs,
                        &self.secrets,
                        "workspace restore finalization could not open transfer store",
                    );
                }
            }
        }
        if committed {
            if !finalized {
                return;
            }
            if super::restore::store_maintenance_outcome(
                &self.roots.config,
                &super::restore::restore_committed_outcome(),
            )
            .is_err()
            {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore outcome could not be recorded",
                );
            }
            match super::restore::retire_old_credential(&self.roots.config, self.credentials.as_ref()) {
                Ok(true) => append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore retired the old destination credential",
                ),
                Ok(false) => {}
                Err(_) => append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "old workspace credential cleanup pending; will retry",
                ),
            }
            if super::restore::clear_committed_candidate(&self.roots.config).is_err() {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore committed handoff could not be cleared",
                );
            }
            self.release_maintenance_operation(super::server::MaintenanceOperation::Restore);
        } else {
            if !finalized {
                return;
            }
            if super::restore::store_maintenance_outcome(&self.roots.config, &super::restore::restore_failed_outcome())
                .is_err()
            {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore outcome could not be recorded",
                );
            }
            if clear_credential_record && super::restore::clear_old_credential_record(&self.roots.config).is_err() {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore credential rollback record could not be cleared",
                );
            }
            self.release_maintenance_operation(super::server::MaintenanceOperation::Restore);
        }
    }

    fn release_maintenance_operation(&mut self, operation: super::server::MaintenanceOperation) {
        if self.opts.server.is_none() {
            self.maintenance_lock = None;
            return;
        }
        if self
            .maintenance_lock
            .as_ref()
            .and_then(super::server::MaintenanceLock::operation)
            == Some(operation)
        {
            self.maintenance_lock = None;
        } else {
            super::server::MaintenanceLock::clear_marker_if(&self.roots.config, operation);
        }
    }

    fn reconcile_boot_restore(&mut self, restored_boot: bool) {
        if self.opts.server.is_none() {
            return;
        }
        let Some(store) = self.transfer_store() else {
            return;
        };
        let restoring = store.restoring_import().ok().flatten();
        let last = store.last_restore_slot().ok().flatten();
        if restored_boot {
            let finalized_transfer = match &restoring {
                Some(slot) => store.complete_restore(&slot.id).is_ok(),
                None => true,
            };
            if !finalized_transfer {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "restored generation admitted but restore transfer finalization will retry",
                );
                return;
            }
            if let Some(slot) = &restoring {
                let _ = super::restore::store_maintenance_outcome(
                    &self.roots.config,
                    &super::restore::restore_committed_outcome(),
                );
                if let Ok(paths) = store.slot_paths(&slot.id) {
                    let _ = remove_transfer_output(&paths.preview_json);
                }
            } else if let Some(slot) = &last
                && slot.state == super::transfer::TransferState::Committed
            {
                let _ = super::restore::store_maintenance_outcome(
                    &self.roots.config,
                    &super::restore::restore_committed_outcome(),
                );
            }
            match super::restore::retire_old_credential(&self.roots.config, self.credentials.as_ref()) {
                Ok(true) => append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore retired the old destination credential",
                ),
                Ok(false) => {}
                Err(_) => append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "old workspace credential cleanup pending; will retry",
                ),
            }
            if super::restore::clear_committed_candidate(&self.roots.config).is_err() {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore committed handoff could not be cleared",
                );
            }
            self.release_maintenance_operation(super::server::MaintenanceOperation::Restore);
            return;
        }
        if let Some(slot) = &restoring {
            if store.fail_restore(&slot.id, "restore_failed").is_ok() {
                let _ = super::restore::store_maintenance_outcome(
                    &self.roots.config,
                    &super::restore::restore_failed_outcome(),
                );
                if let Ok(paths) = store.slot_paths(&slot.id) {
                    let _ = remove_transfer_output(&paths.preview_json);
                }
                let _ = super::restore::clear_old_credential_record(&self.roots.config);
            }
            append_log(
                &self.paths.logs,
                &self.secrets,
                "interrupted workspace restore marked failed; original workspace serves",
            );
        } else if let Some(slot) = &last {
            match slot.state {
                super::transfer::TransferState::Failed => {
                    let _ = super::restore::clear_old_credential_record(&self.roots.config);
                    if super::restore::load_maintenance_outcome(&self.roots.config)
                        .ok()
                        .flatten()
                        .is_none()
                    {
                        let _ = super::restore::store_maintenance_outcome(
                            &self.roots.config,
                            &super::restore::restore_failed_outcome(),
                        );
                    }
                }
                super::transfer::TransferState::Committed => {
                    if super::restore::load_maintenance_outcome(&self.roots.config)
                        .ok()
                        .flatten()
                        .is_none()
                    {
                        let _ = super::restore::store_maintenance_outcome(
                            &self.roots.config,
                            &super::restore::restore_committed_outcome(),
                        );
                    }
                    let _ = super::restore::retire_old_credential(&self.roots.config, self.credentials.as_ref());
                    let _ = super::restore::clear_committed_candidate(&self.roots.config);
                }
                _ => {}
            }
        } else if super::restore::pending_credential_cleanup(&self.roots.config)
            .ok()
            .flatten()
            .is_some()
        {
            let _ = super::restore::retire_old_credential(&self.roots.config, self.credentials.as_ref());
        }
        self.release_maintenance_operation(super::server::MaintenanceOperation::Restore);
    }

    fn owner_id(&self) -> Option<u64> {
        let connection =
            rusqlite::Connection::open_with_flags(&self.paths.database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()?;
        connection.busy_timeout(Duration::from_millis(200)).ok()?;
        let user_id: i64 = connection
            .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
                row.get(0)
            })
            .ok()?;
        u64::try_from(user_id).ok()
    }

    /// Consume every pending control message (including ones queued by a
    /// second launch during startup) in arrival order and dispatch them
    /// sequentially. Later messages apply to the state earlier ones
    /// created (Restart→Quit cancels the pending restart; Quit→ForceQuit
    /// forces the drain it just began) — nothing is discarded unseen.
    pub fn process_pending(&mut self) -> Result<Vec<Action>, StandaloneError> {
        let received = control::receive_all(&self.generation_dir, &self.generation)?;
        if received.rejected > 0 {
            append_log(
                &self.paths.logs,
                &self.secrets,
                &format!("rejected {} invalid or stale control message(s)", received.rejected),
            );
        }
        let batch_generation = self.generation.clone();
        let mut dispatched = Vec::new();
        let mut first_error: Option<StandaloneError> = None;
        for action in received.actions {
            // A batch belongs to the generation it was read for: once
            // that generation terminates or is replaced, later messages
            // in the same batch must not be applied to the successor.
            if !dispatched.is_empty() && (self.generation != batch_generation || (self.stopped && self.drain.is_none()))
            {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "discarding remaining control actions addressed to a terminated generation",
                );
                break;
            }
            match self.dispatch(action) {
                Ok(()) => dispatched.push(action),
                Err(error) => {
                    append_log(
                        &self.paths.logs,
                        &self.secrets,
                        &format!("control action {action:?} failed: {error}"),
                    );
                    // A spawned-generation failure (e.g. immediate
                    // Restart while stopped) must surface to `run` so
                    // the supervisor exits nonzero, never silently 0.
                    first_error.get_or_insert(error);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(dispatched),
        }
    }

    /// Monitor children after an unexpected exit: respawn within the
    /// bounded restart budget, otherwise report the service degraded.
    /// Returns the roles that are no longer running.
    pub fn monitor_children(&mut self) -> Result<Vec<Role>, StandaloneError> {
        if self.stopped || self.drain.is_some() || self.opts.signal_requested() {
            return Ok(Vec::new());
        }
        let mut degraded = Vec::new();
        let exited: Vec<Role> = self
            .services
            .iter_mut()
            .filter_map(|(role, child)| match child.try_wait() {
                Ok(Some(_)) => Some(*role),
                Ok(None) => None,
                Err(_) => Some(*role),
            })
            .collect();
        let had_exits = !exited.is_empty();
        for role in exited {
            self.services.retain(|(present, _)| *present != role);
            if self.opts.signal_requested() {
                continue;
            }
            match self.budgets[role.index()].next_delay(Instant::now()) {
                Some(delay) => {
                    if wait_for_backoff_or_signal(&self.opts, delay) || self.opts.signal_requested() {
                        continue;
                    }
                    match self.respawn(role) {
                        Ok(()) => append_log(
                            &self.paths.logs,
                            &self.secrets,
                            &format!("service {} restarted after failure", role.name()),
                        ),
                        Err(_) => {
                            degraded.push(role);
                            append_log(
                                &self.paths.logs,
                                &self.secrets,
                                &format!("service {} could not be restarted", role.name()),
                            );
                        }
                    }
                }
                None => {
                    degraded.push(role);
                    append_log(
                        &self.paths.logs,
                        &self.secrets,
                        &format!("service {} stopped; restart budget exhausted", role.name()),
                    );
                }
            }
        }
        if had_exits {
            // Ownership evidence is rewritten on every exit/respawn.
            let _ = self.write_pids();
            let _ = self.write_status();
        }
        Ok(degraded)
    }

    fn cancel_pending_restart(&mut self) {
        self.pending_storage = None;
        self.pending_restore = false;
        self.pending_restart = false;
        if self.pending_update.take().is_some() {
            self.release_maintenance_operation(super::server::MaintenanceOperation::Update);
            self.update_check_running
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn respawn(&mut self, role: Role) -> Result<(), StandaloneError> {
        if self.opts.server.is_some() {
            server::require_owner(&self.paths, &self.installation_id)?;
        }
        let stored = self
            .role_configs
            .iter()
            .find(|(candidate, _)| *candidate == role)
            .map(|(_, config)| config.clone())
            .ok_or(StandaloneError::BootFailed)?;
        // Re-derive the AI environment from current settings and the
        // credential store: a provider switch that landed while this
        // queue was running must not resurrect the previous key.
        let fresh = load_settings(&self.paths.config).unwrap_or_default();
        let env = credentials::ai_child_env(&fresh, &*self.credentials, &self.installation_id, role);
        let mut config = with_ai_env(&stored, &env);
        if let Some(server_cfg) = &self.opts.server {
            config = config.with_server(server_cfg, &self.installation_id);
        }
        if role == Role::Queue {
            // A replacement worker resumes durable work only after
            // interrupted work from the dead worker is reconciled.
            let recover_register = record_closure(
                self.generation_dir.clone(),
                self.generation.clone(),
                self.pid_records.clone(),
                "standalone:recover".to_string(),
            );
            // The recovery helper must not signal worker readiness or
            // hold for admission: `child::run_inner` strips the ready
            // env for one-shot commands at the shared seam.
            self.launcher
                .recover(&config, self.generation_liveness_fd.as_ref(), &recover_register)?;
        }
        let register = record_closure(
            self.generation_dir.clone(),
            self.generation.clone(),
            self.pid_records.clone(),
            role.name().to_string(),
        );
        let child = self
            .launcher
            .spawn(role, &config, self.generation_liveness_fd.as_ref(), &register)?;
        self.services.push((role, child));
        self.services.sort_by_key(|(present, _)| present.index());
        self.write_pids().map_err(|_| StandaloneError::BootFailed)?;
        Ok(())
    }

    /// Windows has no deliverable console signal for an unknown-console
    /// child (`GenerateConsoleCtrlEvent` to a nonzero process group
    /// succeeds without delivering). The framework's documented
    /// cooperative worker exit is `queue:restart`, which writes the
    /// restart signal to the shared (database) cache: the worker
    /// finishes its current job and exits. Other roles have no
    /// framework cooperative channel on Windows and report undelivered.
    #[cfg(any(windows, test))]
    fn restart_queue(&self) -> bool {
        let Some((_, config)) = self.role_configs.iter().find(|(role, _)| *role == Role::Queue) else {
            return false;
        };
        let Some(liveness) = self.generation_liveness_fd.as_ref() else {
            return false;
        };
        let register = record_closure(
            self.generation_dir.clone(),
            self.generation.clone(),
            self.pid_records.clone(),
            "queue:restart".to_owned(),
        );
        let Ok(restart) = child::run_with_liveness_registered("queue:restart", &[], config, Some(liveness), &register)
        else {
            return false;
        };
        helper_succeeded(restart)
    }

    pub fn is_draining(&self) -> bool {
        self.drain.is_some()
    }

    fn automation_browser_settings(&self) -> Result<BrowserSettings, String> {
        settings::automation_browser_settings_for(
            &self.loaded_settings(),
            self.paths.browser_profile.clone(),
            self.ports.chrome,
            self.opts.server.is_some(),
        )
    }

    #[cfg(test)]
    fn browser_probe_enabled(&self) -> bool {
        self.opts.browser_probe && self.opts.server.is_some()
    }

    #[cfg(all(not(test), target_os = "linux"))]
    fn browser_probe_enabled(&self) -> bool {
        self.opts.server.is_some()
    }

    #[cfg(all(not(test), not(target_os = "linux")))]
    fn browser_probe_enabled(&self) -> bool {
        false
    }

    fn stop_browser_health(&mut self) {
        self.browser_probe = None;
        self.browser_check_running = false;
        self.browser_reset_pending = false;
        self.browser_retry_at = None;
    }

    fn reset_browser_health_state(&mut self) {
        self.stop_browser_health();
        self.browser_check = BrowserCheck {
            running: false,
            state: BrowserState::Unavailable,
            display: self.server_display.clone(),
        };
        self.browser_failures = 0;
        self.browser_result_seen = false;
    }

    fn start_browser_health(&mut self) {
        self.reset_browser_health_state();
        if !self.browser_probe_enabled() {
            return;
        }
        let Some(probe) = BrowserProbe::spawn() else {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "automation browser health probe could not start",
            );
            self.browser_retry_at = Some(Instant::now() + browser_check_interval());
            return;
        };
        self.browser_probe = Some(probe);
        self.browser_retry_at = Some(Instant::now());
        self.poll_browser_health_at(Instant::now());
    }

    fn reset_browser_health(&mut self) {
        if self.browser_probe.is_none() {
            if !self.browser_probe_enabled() || self.stopped || self.is_draining() || self.pending_restart {
                return;
            }
            // Recreate a lost worker on explicit Test/Retry.
            self.start_browser_health();
            return;
        }
        self.browser_failures = 0;
        self.browser_reset_pending = true;
        if !self.browser_check_running {
            self.browser_retry_at = Some(Instant::now());
            self.poll_browser_health_at(Instant::now());
        }
    }

    fn poll_browser_health(&mut self) {
        self.poll_browser_health_at(Instant::now());
    }

    fn mark_browser_unavailable(&mut self) -> bool {
        let previous = self.browser_check.clone();
        self.browser_check = BrowserCheck {
            running: false,
            state: BrowserState::Unavailable,
            display: self.server_display.clone(),
        };
        previous != self.browser_check
    }

    fn stop_browser_probe_with_failure(&mut self, now: Instant) -> bool {
        self.browser_probe = None;
        self.browser_check_running = false;
        self.browser_reset_pending = false;
        self.browser_retry_at = Some(now + browser_check_interval());
        let changed = self.mark_browser_unavailable();
        append_log(
            &self.paths.logs,
            &self.secrets,
            "automation browser health probe stopped",
        );
        changed
    }

    fn poll_browser_health_at(&mut self, now: Instant) {
        if self.browser_probe.is_none() {
            if self.stopped
                || self.is_draining()
                || self.pending_restart
                || !self.browser_probe_enabled()
                || !self.browser_retry_at.is_some_and(|retry| retry <= now)
            {
                return;
            }
            match BrowserProbe::spawn() {
                Some(probe) => {
                    self.browser_probe = Some(probe);
                    self.browser_reset_pending = false;
                }
                None => {
                    self.browser_retry_at = Some(now + browser_check_interval());
                    append_log(
                        &self.paths.logs,
                        &self.secrets,
                        "automation browser health probe could not restart",
                    );
                    return;
                }
            }
        }
        let mut received = Vec::new();
        let mut disconnected = false;
        if let Some(probe) = self.browser_probe.as_ref() {
            loop {
                match probe.results.try_recv() {
                    Ok(check) => received.push(check),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        let mut status_changed = false;
        for check in received {
            let previous = self.browser_check.clone();
            self.browser_check = check;
            self.browser_check_running = false;
            let ready = self.browser_check.running && self.browser_check.state == BrowserState::Ready;
            if self.browser_reset_pending {
                self.browser_reset_pending = false;
                self.browser_failures = 0;
                self.browser_retry_at = Some(now);
            } else if ready {
                self.browser_failures = 0;
                self.browser_retry_at = Some(now + browser_check_interval());
            } else {
                self.browser_failures = self.browser_failures.saturating_add(1);
                self.browser_retry_at = Some(now + browser_retry_delay(self.browser_failures));
            }
            if !self.browser_result_seen || previous != self.browser_check {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    browser_check_log_line(&self.browser_check),
                );
                status_changed = true;
            }
            self.browser_result_seen = true;
        }
        if disconnected && self.browser_probe.is_some() {
            status_changed |= self.stop_browser_probe_with_failure(now);
        }
        if !self.stopped
            && !self.is_draining()
            && !self.pending_restart
            && self.browser_probe.is_some()
            && !self.browser_check_running
            && self.browser_retry_at.is_some_and(|retry| retry <= now)
        {
            let request = BrowserProbeRequest {
                settings: self.loaded_settings(),
                profile: self.paths.browser_profile.clone(),
                port: self.ports.chrome,
                display: self.server_display.clone(),
            };
            let sent = self.browser_probe.as_ref().is_some_and(|probe| probe.submit(request));
            if sent {
                self.browser_check_running = true;
                self.browser_reset_pending = false;
                self.browser_retry_at = None;
            } else {
                status_changed |= self.stop_browser_probe_with_failure(now);
            }
        }
        if status_changed {
            let _ = self.write_status();
        }
    }

    /// Open the dedicated automation browser on a side thread so supervision
    /// stays responsive: shared profile, effective Chrome debug port, and
    /// the app's configured browser executable/window. An existing owned
    /// browser is brought to front instead of spawning a second window.
    fn open_automation_browser(&mut self) {
        let browser = match self.automation_browser_settings() {
            Ok(browser) => browser,
            Err(error) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("automation browser settings unavailable: {error}"),
                );
                return;
            }
        };
        let logs = self.paths.logs.clone();
        let secrets = self.secrets.clone();
        let reveal_window = browser.window != BrowserWindow::Headless;
        std::thread::spawn(move || {
            let outcome: Result<(), String> = (|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| "browser runtime could not start".to_string())?;
                runtime.block_on(async {
                    let handle = BrowserHandle::open(&browser).await?;
                    if reveal_window {
                        handle.show_existing_or_blank().await?;
                    }
                    Ok(())
                })
            })();
            if let Err(error) = outcome {
                append_log(
                    &logs,
                    &secrets,
                    &format!("automation browser could not be opened: {error}"),
                );
            }
        });
    }

    fn can_open_destination(&self) -> bool {
        !self.stopped
            && self.drain.is_none()
            && !self.pending_restart
            && self.services.iter().any(|(role, _)| *role == Role::Http)
    }

    fn revoke_attempt(&self) {
        if let Err(error) = std::fs::remove_file(self.generation_dir.join(control::ACTIVE_ATTEMPT_FILE))
            && error.kind() != io::ErrorKind::NotFound
        {
            clear_active_generation(&self.roots.config, &self.generation);
        }
    }

    /// Begin draining scheduler → workers → web → Reverb without blocking.
    pub fn begin_drain(&mut self) {
        if self.stopped || self.drain.is_some() {
            return;
        }
        self.stop_transfer_job_for_shutdown();
        self.revoke_attempt();
        // Stop new intake at once, regardless of any in-flight Apply
        // admission holding the admission lock: the frameworks finish
        // in-flight work gracefully and take no new jobs or schedule
        // ticks after termination is requested. The drain machine
        // below still owns their exit deadlines and later roles.
        for role in [Role::Scheduler, Role::Queue] {
            if let Some(position) = self.services.iter().position(|(present, _)| *present == role) {
                self.launcher.terminate(role, &mut self.services[position].1);
            }
        }
        self.drain_incomplete = false;
        self.drain = Some(Drain {
            admission: try_admission(&self.paths).ok().flatten(),
            next: 0,
            current: None,
            descendants_deadline: None,
            incomplete: false,
        });
        let _ = self.write_status();
    }

    /// Advance the drain one step. Returns true once fully stopped.
    /// Cooperative termination is requested per role; a role that does
    /// not exit within its grace is force-killed (only that owned
    /// child), and after the direct children the generation liveness
    /// writer closes so descendants EOF-exit within their grace.
    pub fn poll_drain(&mut self) -> Result<bool, StandaloneError> {
        let Some(drain) = &mut self.drain else {
            return Ok(self.stopped);
        };
        // The Apply admission lock gates only web/Reverb signalling
        // (an in-flight admission linking durable work settles
        // first). Scheduler and queue were signalled at drain start
        // and never wait on it, so no new intake occurs while held.
        if drain.next >= 2 && drain.admission.is_none() {
            drain.admission = try_admission(&self.paths)?;
            if drain.admission.is_none() {
                return Ok(false);
            }
        }
        loop {
            let (next, current, descendants_deadline) = {
                let drain = self.drain.as_ref().expect("drain checked");
                (drain.next, drain.current, drain.descendants_deadline)
            };
            if let Some((role, deadline)) = current {
                let Some(position) = self.services.iter().position(|(present, _)| *present == role) else {
                    self.drain.as_mut().expect("drain").current = None;
                    self.drain.as_mut().expect("drain").next += 1;
                    continue;
                };
                match self.services[position].1.try_wait() {
                    Ok(Some(_)) => {
                        self.services.remove(position);
                        self.drain.as_mut().expect("drain").current = None;
                        self.drain.as_mut().expect("drain").next += 1;
                        let _ = self.write_status();
                        continue;
                    }
                    Ok(None) if Instant::now() < deadline => return Ok(false),
                    Ok(None) => {
                        let (_, mut child) = self.services.remove(position);
                        self.launcher.kill(role, &mut child);
                        let _ = child.wait();
                        self.drain.as_mut().expect("drain").incomplete = true;
                        self.drain.as_mut().expect("drain").current = None;
                        self.drain.as_mut().expect("drain").next += 1;
                        let _ = self.write_status();
                        continue;
                    }
                    Err(_) => {
                        self.services.remove(position);
                        self.drain.as_mut().expect("drain").current = None;
                        self.drain.as_mut().expect("drain").next += 1;
                        continue;
                    }
                }
            }
            if next < DRAIN_ORDER.len() {
                let role = DRAIN_ORDER[next];
                let Some(position) = self.services.iter().position(|(present, _)| *present == role) else {
                    self.drain.as_mut().expect("drain").next += 1;
                    continue;
                };
                #[cfg(windows)]
                let delivered = role == Role::Queue && self.restart_queue();
                #[cfg(not(windows))]
                let delivered = self.launcher.terminate(role, &mut self.services[position].1);
                if !delivered {
                    append_log(
                        &self.paths.logs,
                        &self.secrets,
                        &format!(
                            "service {} accepted no cooperative termination; waiting (force-quit remains available)",
                            role.name()
                        ),
                    );
                }
                self.drain.as_mut().expect("drain").current =
                    Some((role, Instant::now() + self.opts.drain[role.index()]));
                let _ = self.write_status();
                return Ok(false);
            }
            match descendants_deadline {
                None => {
                    self.generation_liveness = empty_liveness_handles();
                    self.generation_liveness_fd = None;
                    self.drain.as_mut().expect("drain").descendants_deadline =
                        Some(Instant::now() + self.opts.descendant_grace);
                    return Ok(false);
                }
                Some(deadline) if Instant::now() < deadline => {
                    // Confirm, don't assume: finish early once the scan
                    // proves no descendant of this generation remains.
                    if descendants_gone(self.gen_started, &[]) {
                        return self.finish_or_restart();
                    }
                    return Ok(false);
                }
                Some(_) => {
                    if !descendants_gone(self.gen_started, &[]) {
                        self.drain.as_mut().expect("drain").incomplete = true;
                    }
                    return self.finish_or_restart();
                }
            }
        }
    }

    /// Explicit force: kill every remaining owned child now, close the
    /// generation liveness channel, and stop. The only interruption
    /// path for long-running jobs besides grace expiry.
    pub fn force_quit(&mut self) {
        self.stop_transfer_job_for_shutdown();
        self.revoke_attempt();
        for (role, child) in &mut self.services {
            self.launcher.kill(*role, child);
            let _ = child.wait();
        }
        self.services.clear();
        self.drain_incomplete = true;
        self.finish_stop();
    }

    /// Whether the last drained generation was force-killed or stopped
    /// without confirmed descendant exit (Plan 05 refuses updates after
    /// an incomplete drain).
    pub fn drain_incomplete(&self) -> bool {
        self.drain_incomplete
    }

    /// Drain completion: stop, then respawn iff a Restart queued behind
    /// the drain. Returns true when fully stopped.
    fn finish_or_restart(&mut self) -> Result<bool, StandaloneError> {
        if self.opts.signal_requested() {
            self.cancel_pending_restart();
        }
        self.finish_stop();
        if self.opts.signal_requested() {
            self.cancel_pending_restart();
            return Ok(true);
        }
        if let Some(stage) = self.pending_update.take() {
            self.pending_restart = false;
            return self.finish_update(stage);
        }
        if self.pending_restart {
            self.pending_restart = false;
            if let Some(operation) = self.pending_storage.take() {
                self.poll_lock_state();
                if self.locked {
                    self.spawn_next_generation()?;
                } else {
                    let result = self.storage_restart(operation);
                    let message = match &result {
                        Ok(message) => message.as_str(),
                        Err(_) => "Restart failed. Original files were kept. Check the supervisor log.",
                    };
                    rfd::MessageDialog::new()
                        .set_title("CV storage")
                        .set_description(message)
                        .show();
                    result?;
                }
            } else if self.pending_restore {
                self.pending_restore = false;
                self.poll_lock_state();
                if self.locked {
                    if self.opts.server.is_some()
                        && let Some(id) = self.restore_transfer.take()
                    {
                        self.finish_restore_transfer_state(Some(id), false, false);
                    }
                    self.spawn_next_generation()?;
                } else {
                    let result = self.restore_restart();
                    if self.opts.server.is_none() {
                        let message = match &result {
                            Ok(message) => message.as_str(),
                            Err(_) => {
                                "The workspace restore failed. Your original workspace was kept. Check the supervisor log."
                            }
                        };
                        rfd::MessageDialog::new()
                            .set_title("CV workspace restore")
                            .set_description(message)
                            .show();
                    }
                    result?;
                }
            } else {
                self.spawn_next_generation()?;
            }
            Ok(self.stopped)
        } else {
            Ok(true)
        }
    }

    fn storage_restart(&mut self, request: StorageOperation) -> Result<String, StandaloneError> {
        if !self.stopped || !await_descendants_gone(self.gen_started, &[], self.opts.descendant_grace) {
            return Err(StandaloneError::BootFailed);
        }
        let original = Settings::load(&self.roots.config)?;
        let outcome = match &request {
            StorageOperation::Move(kind, destination) => {
                storage::relocate_at(*kind, destination, &self.paths, original.clone())
                    .map(|_| "Storage moved. Originals were kept. Reload Settings to see the new location.".to_owned())
            }
            StorageOperation::Clear => storage::clear_cache(&self.paths)
                .map(|bytes| format!("Cleared {bytes} bytes. Reload Settings to refresh usage.")),
        };
        let moved = matches!(request, StorageOperation::Move(..)) && outcome.is_ok();
        let message = outcome.unwrap_or_else(|error| {
            append_log(
                &self.paths.logs,
                &self.secrets,
                &format!("storage operation failed: {error}"),
            );
            "Storage operation failed. Close Chrome and check the location, permissions and free space.".to_owned()
        });
        match self.spawn_next_generation() {
            Ok(true) => Ok(message),
            Ok(false) => Err(StandaloneError::BootFailed),
            Err(error) => {
                if moved && self.stopped && storage::rollback(&self.roots.config)? && self.spawn_next_generation()? {
                    return Ok("Restart failed at the new location. Restored the original settings.".to_owned());
                }
                Err(error)
            }
        }
    }

    /// Staged restore behind the completed drain, mirroring
    /// `storage_restart`: apply builds and provisionally switches to
    /// the staged generation, the replacement generation must prove
    /// healthy before the restore journal clears, and any failure
    /// rolls the settings pointer back to the previous workspace and
    /// respawns it — old DB is never mixed with new documents.
    fn restore_restart(&mut self) -> Result<String, StandaloneError> {
        if !self.stopped || !await_descendants_gone(self.gen_started, &[], self.opts.descendant_grace) {
            return Err(StandaloneError::BootFailed);
        }
        let prior_cleanup = super::restore::pending_credential_cleanup(&self.roots.config)
            .ok()
            .flatten();
        if let Err(error) = super::restore::apply(&self.generation_dir, &self.paths, &self.base_child) {
            append_log(
                &self.paths.logs,
                &self.secrets,
                &format!("workspace restore staging failed: {error}; original workspace kept"),
            );
            // Retry convergence in-session before respawning (the
            // storage path retries its rollback the same way): apply
            // never deletes a candidate settings still point at, and
            // recover/rollback_pending restore the previous pointer
            // even when apply's own rollback attempt failed.
            super::restore::recover(&self.roots.config)?;
            super::restore::rollback_pending(&self.roots.config)?;
            if !self.spawn_next_generation()? {
                return Err(StandaloneError::BootFailed);
            }
            self.finish_restore_transfer_state(None, false, prior_cleanup.is_none());
            return Ok(
                "The restore could not be staged, so nothing changed. Choose the archive again to retry.".to_owned(),
            );
        }
        append_log(
            &self.paths.logs,
            &self.secrets,
            "workspace restore staged; starting the restored generation",
        );
        match self.spawn_next_generation() {
            Ok(true) => {
                self.finish_restore_transfer_state(None, true, false);
                super::restore::clear_journal(&self.roots.config)?;
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore completed; restored generation serving",
                );
                Ok(
                    "Workspace restored. Your sign-in password is unchanged; set up your AI key again, \
                     and scheduled sources are off until you enable them."
                        .to_owned(),
                )
            }
            Ok(false) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    "workspace restore start stopped by shutdown; restore journal preserved",
                );
                Err(StandaloneError::BootFailed)
            }
            Err(error) => {
                append_log(
                    &self.paths.logs,
                    &self.secrets,
                    &format!("restored generation failed to start: {error}; rolling back"),
                );
                super::restore::rollback_pending(&self.roots.config)?;
                match self.spawn_next_generation() {
                    Ok(true) => {
                        self.finish_restore_transfer_state(None, false, true);
                        Ok(
                            "The restored workspace failed to start, so your original workspace was restored. \
                             The staged copy was kept out of service."
                                .to_owned(),
                        )
                    }
                    Ok(false) => Err(error),
                    Err(_) => Err(error),
                }
            }
        }
    }

    fn finish_stop(&mut self) {
        self.stop_transfer_job_for_shutdown();
        if self.drain.as_ref().is_some_and(|drain| drain.incomplete) {
            self.drain_incomplete = true;
        }
        self.drain = None;
        self.stopped = true;
        self.stop_browser_health();
        self.generation_liveness = empty_liveness_handles();
        self.generation_liveness_fd = None;
        clear_active_generation(&self.roots.config, &self.generation);
        clear_inbox(&self.generation_dir);
        child::set_liveness(None);
        if self.opts.server.is_some()
            && !self.pending_restore
            && !super::restore::journal_present(&self.roots.config)
            && self.reject_claimed_restore("stopped")
        {
            self.restore_transfer = None;
        }
        let _ = self.write_status();
        if self.drain_incomplete {
            append_log(
                &self.paths.logs,
                &self.secrets,
                "serving generation stopped with a forced or incomplete drain",
            );
        }
        append_log(&self.paths.logs, &self.secrets, "serving generation stopped");
    }

    /// Blocking drain used by tests and embedders: drives `poll_drain`
    /// to completion. The supervision loop instead polls between
    /// control messages so ForceQuit stays responsive.
    pub fn shutdown(&mut self) -> Result<(), StandaloneError> {
        if self.stopped {
            return Ok(());
        }
        self.pending_restart = false;
        if self.opts.server.is_some() {
            self.pending_restore = false;
        }
        if self.pending_update.take().is_some() {
            self.release_maintenance_operation(super::server::MaintenanceOperation::Update);
            self.update_check_running
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        self.begin_drain();
        while !self.poll_drain()? {
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }

    /// Spawn the replacement generation. Callers guarantee the old
    /// generation is fully stopped (drain completed or already stopped);
    /// descendant exit is positively confirmed before publishing.
    fn spawn_next_generation(&mut self) -> Result<bool, StandaloneError> {
        if self.opts.signal_requested() {
            self.cancel_pending_restart();
            return Ok(false);
        }
        // Positive descendant-exit evidence before a replacement
        // generation may serve: no same-executable process started
        // since this supervisor may remain (the old channel is closed).
        if !await_descendants_gone(self.gen_started, &[], self.opts.descendant_grace) {
            return Err(restart_failed(
                &self.roots.config,
                &self.generation.clone(),
                &self.paths.logs.clone(),
                &self.secrets.clone(),
                StandaloneError::BootFailed,
            ));
        }
        if self.opts.signal_requested() {
            self.cancel_pending_restart();
            return Ok(false);
        }
        let generation = random_hex(16)?;
        let generation_dir = match publish_generation(&self.roots.config, &generation) {
            Ok(dir) => dir,
            Err(error) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &self.generation.clone(),
                    &self.paths.logs.clone(),
                    &self.secrets.clone(),
                    error,
                ));
            }
        };
        let pid_records: PidRecords = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

        // A restart activates whatever was committed while the old
        // generation drained: reload settings, paths, secrets, and
        // identity fresh — never boot-cached stale ports/paths/secrets.
        // Corrupt committed settings fail the restart (last-known-good
        // file is left exactly as written) instead of silently
        // resetting to defaults.
        let mut fresh = match load_settings(&self.roots.config) {
            Ok(settings) => settings,
            Err(error) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &self.paths.logs.clone(),
                    &self.secrets.clone(),
                    error,
                ));
            }
        };
        if let Some(field) = fresh.invalid_field() {
            return Err(restart_failed(
                &self.roots.config,
                &generation,
                &self.paths.logs.clone(),
                &self.secrets.clone(),
                StandaloneError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid settings field: {field}"),
                )),
            ));
        }
        if fresh.pending_storage.is_some() {
            // A restore switch validates through its own journal; a
            // storage relocation through the storage journal.
            let validated = if super::restore::journal_present(&self.roots.config) {
                super::restore::validate_provisional(&self.roots.config)
            } else {
                storage::recover(&self.roots.config)
            };
            validated.map_err(|error| {
                restart_failed(&self.roots.config, &generation, &self.paths.logs, &self.secrets, error)
            })?;
        }
        let fresh_paths = match Paths::resolve(&self.roots, &fresh) {
            Ok(paths) => paths,
            Err(error) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &self.paths.logs.clone(),
                    &self.secrets.clone(),
                    StandaloneError::Io(error),
                ));
            }
        };
        let fresh_secrets = match (
            settings::installation_id(&fresh_paths.config),
            InstallationSecrets::load(&fresh_paths.config),
        ) {
            (Ok(id), Ok(secrets)) => (id, secrets),
            (Err(error), _) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &fresh_paths.logs.clone(),
                    &self.secrets.clone(),
                    map_installation_error(error),
                ));
            }
            (_, Err(error)) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &fresh_paths.logs.clone(),
                    &self.secrets.clone(),
                    map_installation_error(error),
                ));
            }
        };
        let (fresh_installation, fresh_secret_values) = fresh_secrets;
        let mut secret_values = vec![
            fresh_secret_values.app_key.clone(),
            fresh_secret_values.reverb_app_secret.clone(),
            fresh_secret_values.reverb_app_key.clone(),
        ];
        if self.opts.server.is_some() {
            let fail_owner = |error: StandaloneError| {
                restart_failed(
                    &self.roots.config,
                    &generation,
                    &fresh_paths.logs,
                    &secret_values,
                    error,
                )
            };
            let state = settings::installation_state(&fresh_paths.config)
                .map_err(map_installation_error)
                .map_err(fail_owner)?;
            if state != settings::InstallationState::Ready {
                return Err(fail_owner(StandaloneError::InvalidServerConfig));
            }
            let owner = server::read_owner(&fresh_paths.config).map_err(fail_owner)?;
            if owner
                .as_ref()
                .is_none_or(|owner| owner.installation_id != fresh_installation)
            {
                return Err(fail_owner(StandaloneError::InvalidServerConfig));
            }
        }

        if let Err(error) = ensure_runtime_directories(&fresh_paths, self.opts.server.is_some()) {
            return Err(restart_failed(
                &self.roots.config,
                &generation,
                &fresh_paths.logs,
                &secret_values,
                StandaloneError::Io(error),
            ));
        }
        let apply_dir = fresh_paths.data.join("apply");
        let runtime = match assets::prepare(&fresh_paths.data) {
            Ok(runtime) => runtime,
            Err(error) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &fresh_paths.logs,
                    &secret_values,
                    StandaloneError::Io(error),
                ));
            }
        };

        let credential_locator = credentials::locator_for(&fresh_paths.config, &fresh_installation);
        let ai_env = credentials::ai_child_env(&fresh, &*self.credentials, &fresh_installation, Role::Queue);
        if let Some((_, key)) = ai_env.iter().find(|(name, _)| name == "AI_API_KEY") {
            secret_values.push(key.clone());
        }
        let ipc_env = vec![
            ("STANDALONE_CREDENTIAL_LOCATOR".to_string(), credential_locator.clone()),
            ("STANDALONE_CREDENTIAL_TOKEN".to_string(), self.credential_token.clone()),
        ];

        let mut child = ChildConfig {
            executable: self.base_child.executable.clone(),
            runtime,
            config_file: generation_dir.join("child.json"),
            overrides: base_overrides(
                &fresh_secret_values,
                &fresh_paths,
                &apply_dir,
                &fresh_installation,
                &fresh,
            ),
        };
        if let Some(server_cfg) = &self.opts.server {
            child = child.with_server(server_cfg, &fresh_installation);
        }
        // A relocated database is migrated/initialized before the new
        // generation serves it (production only; test doubles skip).
        if !self.opts.skip_database_initialize && fresh_paths.database != self.paths.database {
            let (gen_liveness, gen_handles) = match new_liveness(&generation_dir) {
                Ok(pair) => pair,
                Err(error) => {
                    return Err(restart_failed(
                        &self.roots.config,
                        &generation,
                        &fresh_paths.logs,
                        &secret_values,
                        error,
                    ));
                }
            };
            child::set_liveness(Some(gen_liveness));
            child::set_register_hook(Some(std::rc::Rc::new({
                let records = pid_records.clone();
                let dir = generation_dir.clone();
                let gen_id = generation.clone();
                move |child: &Child, command: &str| {
                    records.lock().expect("pid records lock").push(PidRecord {
                        role: command.to_string(),
                        pid: child.id(),
                        started: process_started(child.id()),
                    });
                    let snapshot = records.lock().expect("pid records lock").clone();
                    write_pid_records(&dir, &gen_id, &snapshot)
                }
            })));
            let initialized = database::initialize(&fresh_paths, &child);
            child::set_register_hook(None);
            child::set_liveness(None);
            drop(gen_handles);
            if let Err(error) = initialized {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &fresh_paths.logs,
                    &secret_values,
                    error,
                ));
            }
        }
        let database_url = match database::url(&fresh_paths.database, false) {
            Ok(url) => url,
            Err(error) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &fresh_paths.logs,
                    &secret_values,
                    error,
                ));
            }
        };
        child = child.with_database_url(database_url);
        child = with_ai_env(&child, &[]);
        if self.opts.server.is_some()
            && let Err(error) = server::require_owner(&fresh_paths, &fresh_installation)
        {
            return Err(restart_failed(
                &self.roots.config,
                &generation,
                &fresh_paths.logs,
                &secret_values,
                error,
            ));
        }

        let deadline = Instant::now() + self.opts.readiness_timeout;
        let spawned = spawn_generation(
            &mut *self.launcher,
            &generation_dir,
            &child,
            &mut fresh,
            &fresh_paths,
            &self.opts.clone(),
            deadline,
            pid_records.clone(),
            &ai_env,
            &ipc_env,
            &fresh_installation,
        );
        let (ports, services, role_configs, att_handles, att_liveness) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                return Err(restart_failed(
                    &self.roots.config,
                    &generation,
                    &fresh_paths.logs,
                    &secret_values,
                    error,
                ));
            }
        };
        child::set_liveness(Some(att_liveness.clone()));
        self.generation_liveness = att_handles;
        self.generation_liveness_fd = Some(att_liveness);
        self.generation = generation;
        self.generation_dir = generation_dir;
        self.paths = fresh_paths;
        self.preferred_ports = fresh.ports.clone();
        self.port_fallback = fresh.port_fallback;
        self.loaded_revision = fresh.revision;
        self.installation_id = fresh_installation;
        self.credential_locator = credential_locator;
        self.secrets = secret_values;
        self.base_child = child;
        self.ports = ports;
        self.services = services;
        self.role_configs = role_configs;
        self.pid_records = pid_records;
        self.budgets = std::array::from_fn(|_| RestartBudget::default());
        self.stopped = false;
        self.drain_incomplete = false;
        self.reset_browser_health_state();
        if let Err(error) = self.write_pids().map_err(|_| StandaloneError::BootFailed) {
            return Err(restart_failed(
                &self.roots.config,
                &self.generation.clone(),
                &self.paths.logs.clone(),
                &self.secrets.clone(),
                error,
            ));
        }
        if let Err(error) = self.write_status().map_err(|_| StandaloneError::BootFailed) {
            return Err(restart_failed(
                &self.roots.config,
                &self.generation.clone(),
                &self.paths.logs.clone(),
                &self.secrets.clone(),
                error,
            ));
        }
        append_log(&self.paths.logs, &self.secrets, "serving generation restarted");
        self.start_browser_health();
        Ok(true)
    }

    fn write_status(&self) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&self.status()).map_err(io::Error::other)?;
        bytes.push(b'\n');
        settings::write_private_atomic(&self.generation_dir.join(control::STATUS_FILE), &bytes)
    }

    fn write_pids(&self) -> io::Result<()> {
        let snapshot = self.pid_records.lock().expect("pid records lock").clone();
        write_pid_records(&self.generation_dir, &self.generation, &snapshot).map_err(io::Error::from)
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        // Stop and join the browser health thread before tearing down.
        self.stop_browser_health();
        // Quit ends the credential channel; session-only keys held by
        // the store die with this supervisor process.
        if let Some(server) = &self.credential_server {
            server.stop();
        }
        self.revoke_attempt();
        // Last-resort reaping only: graceful paths drain through
        // `shutdown`, which empties `services` first.
        for (role, child) in &mut self.services {
            self.launcher.kill(*role, child);
            let _ = child.wait();
        }
        self.services.clear();
    }
}

/// Blocking teardown used only for failed startup attempts (nothing is
/// serving yet, so no long-running job can be interrupted). Serving
/// generations drain through the observable `poll_drain` machine.
fn teardown_services(mut services: Vec<(Role, Child)>, launcher: &mut dyn Launcher, opts: &SupervisorOpts) {
    for role in DRAIN_ORDER {
        if let Some(position) = services.iter().position(|(present, _)| *present == role) {
            let (_, mut child) = services.remove(position);
            // Failed attempts never served work, so teardown grace is
            // short for every role (never the 35-minute worker drain).
            terminate_child(launcher, role, &mut child, opts.teardown_grace);
        }
    }
}

fn terminate_child(launcher: &mut dyn Launcher, role: Role, child: &mut Child, grace: Duration) {
    launcher.terminate(role, child);
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                launcher.kill(role, child);
                let _ = child.wait();
                return;
            }
            Err(_) => return,
        }
    }
}

/// Single-flight release guard for the update-check thread: dropping
/// it (normal completion or unwind) clears the running flag, so a
/// panicking check can never wedge updates until restart.
struct UpdateCheckGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for UpdateCheckGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

struct DownloadTask {
    config: PathBuf,
    database: PathBuf,
    session_lifetime_secs: i64,
    exe: PathBuf,
    key: super::updates::ReleaseKey,
    id: String,
    job: super::updates::DownloadJob,
}

enum DownloadOutcome {
    Ready,
    Failed(super::updates::Failure),
    Ignored,
}

fn workspace_unlocked_with_lifetime(database: &Path, lifetime_secs: i64) -> bool {
    tray::read_lock_state_with_lifetime(database, lifetime_secs)
        .is_some_and(|state| !state.password_enabled || state.valid_owner_sessions > 0)
}

fn probe_writable_dir(dir: &Path) -> Result<(), String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let probe = dir.join(format!(".cv-write-probe-{}-{nanos}", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options
        .open(&probe)
        .map_err(|_| "installation location is not writable".to_owned())?;
    drop(file);
    std::fs::remove_file(&probe).map_err(|_| "installation location is not writable".to_owned())
}

fn probe_install_write_access(executable: &Path, target: super::updates::Target, id: &str) -> Result<(), String> {
    let unit = super::update_download::install_unit(executable, target)
        .map_err(|_| "installation location is unavailable".to_owned())?;
    let parent = unit
        .parent()
        .ok_or_else(|| "installation location is unavailable".to_owned())?;
    probe_writable_dir(parent)?;
    let stage = super::update_download::stage_dir(executable, target, id)
        .map_err(|_| "staging location is unavailable".to_owned())?;
    probe_writable_dir(&stage)?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn set_server_password(roots: Roots) -> Result<(), StandaloneError> {
    set_server_password_inner(roots)
}

#[cfg(not(target_os = "linux"))]
pub fn set_server_password(roots: Roots) -> Result<(), StandaloneError> {
    let _ = roots;
    #[cfg(unix)]
    let _ = set_server_password_inner as fn(Roots) -> Result<(), StandaloneError>;
    Err(StandaloneError::InvalidServerConfig)
}

#[cfg(unix)]
struct SignalTermios(std::cell::UnsafeCell<std::mem::MaybeUninit<libc::termios>>);

#[cfg(unix)]
unsafe impl Sync for SignalTermios {}

#[cfg(unix)]
static SIGNAL_TERMIOS: SignalTermios = SignalTermios(std::cell::UnsafeCell::new(std::mem::MaybeUninit::uninit()));

#[cfg(unix)]
static SIGNAL_TERMIOS_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn restore_echo_and_exit(signal: libc::c_int) {
    use std::sync::atomic::Ordering;
    if SIGNAL_TERMIOS_ARMED.swap(false, Ordering::SeqCst) {
        let ptr = SIGNAL_TERMIOS.0.get().cast::<libc::termios>();
        // SAFETY: the termios value is written before the flag is armed.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, ptr);
        }
    }
    // SAFETY: _exit is async-signal-safe.
    unsafe {
        libc::_exit(128 + signal);
    }
}

#[cfg(unix)]
const TERMIOS_SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGQUIT, libc::SIGHUP];

#[cfg(unix)]
struct TermiosRestore {
    fd: libc::c_int,
    original: libc::termios,
    previous: [(libc::c_int, libc::sighandler_t); 4],
}

#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl TermiosRestore {
    fn restore_handlers(previous: &[(libc::c_int, libc::sighandler_t)]) {
        // SAFETY: restores handlers previously returned by libc::signal.
        unsafe {
            for &(signal, handler) in previous {
                libc::signal(signal, handler);
            }
        }
    }

    fn disable_echo() -> Result<Self, StandaloneError> {
        use std::sync::atomic::Ordering;
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0 {
            return Err(StandaloneError::Io(io::Error::last_os_error()));
        }
        unsafe {
            (*SIGNAL_TERMIOS.0.get()) = std::mem::MaybeUninit::new(original);
        }
        let handler = restore_echo_and_exit as extern "C" fn(libc::c_int) as usize as libc::sighandler_t;
        let mut previous = [(0, libc::SIG_DFL); 4];
        for (index, signal) in TERMIOS_SIGNALS.into_iter().enumerate() {
            let previous_handler = unsafe { libc::signal(signal, handler) };
            if previous_handler == libc::SIG_ERR {
                let error = io::Error::last_os_error();
                Self::restore_handlers(&previous[..index]);
                return Err(StandaloneError::Io(error));
            }
            previous[index] = (signal, previous_handler);
        }
        SIGNAL_TERMIOS_ARMED.store(true, Ordering::SeqCst);
        let mut noecho = original;
        noecho.c_lflag &= !(libc::ECHO | libc::ECHONL);
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &noecho) } != 0 {
            let error = io::Error::last_os_error();
            SIGNAL_TERMIOS_ARMED.store(false, Ordering::SeqCst);
            Self::restore_handlers(&previous);
            return Err(StandaloneError::Io(error));
        }
        Ok(Self {
            fd: libc::STDIN_FILENO,
            original,
            previous,
        })
    }
}

#[cfg(unix)]
impl Drop for TermiosRestore {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        // Restore the terminal while the restoring handlers are still
        // armed: no signal can kill the prompt with echo still disabled.
        // Only then disarm and restore the previous handlers.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
        }
        SIGNAL_TERMIOS_ARMED.store(false, Ordering::SeqCst);
        Self::restore_handlers(&self.previous);
    }
}

#[cfg(target_os = "linux")]
fn ensure_password_terminal() -> Result<(), StandaloneError> {
    use std::io::IsTerminal as _;
    if !std::io::stdin().is_terminal() || !console::Term::stderr().is_term() {
        return Err(StandaloneError::BootFailed);
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn ensure_password_terminal() -> Result<(), StandaloneError> {
    Err(StandaloneError::InvalidServerConfig)
}

#[cfg(target_os = "linux")]
fn prompt_server_password() -> Result<laravel::hash::Password, StandaloneError> {
    let term = console::Term::stderr();
    if !term.is_term() {
        return Err(StandaloneError::BootFailed);
    }
    let restore = TermiosRestore::disable_echo()?;
    let result = (|| -> Result<laravel::hash::Password, StandaloneError> {
        term.write_str("Server owner password: ").map_err(StandaloneError::Io)?;
        term.flush().map_err(StandaloneError::Io)?;
        let first = term.read_secure_line().map_err(StandaloneError::Io)?;
        if !server::valid_password(&first) {
            return Err(StandaloneError::BootFailed);
        }
        term.write_str("Confirm server owner password: ")
            .map_err(StandaloneError::Io)?;
        term.flush().map_err(StandaloneError::Io)?;
        let second = term.read_secure_line().map_err(StandaloneError::Io)?;
        if first != second {
            return Err(StandaloneError::BootFailed);
        }
        Ok(laravel::hash::Password::from(first))
    })();
    drop(restore);
    result
}

#[cfg(all(unix, not(target_os = "linux")))]
fn prompt_server_password() -> Result<laravel::hash::Password, StandaloneError> {
    Err(StandaloneError::InvalidServerConfig)
}

#[cfg(unix)]
fn optional_settings(config: &Path) -> Result<Option<Settings>, StandaloneError> {
    match Settings::load(config) {
        Ok(settings) => Ok(Some(settings)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StandaloneError::InvalidSettings(Box::new(error))),
    }
}

#[cfg(unix)]
fn refuse_unresolved_maintenance(
    config: &Path,
    paths: &Paths,
    settings: Option<&Settings>,
) -> Result<(), StandaloneError> {
    if super::restore::journal_present(config)
        || std::fs::symlink_metadata(config.join(storage::JOURNAL)).is_ok()
        || settings.is_some_and(|settings| settings.pending_storage.is_some())
        || database::recovery_pending(paths)?
        || !matches!(super::server::MaintenanceLock::read_operation_marker(config), Ok(None))
    {
        return Err(StandaloneError::BootFailed);
    }
    let updates_path = config.join(super::updates::UPDATES_FILE);
    if std::fs::symlink_metadata(&updates_path).is_ok() {
        let text = std::fs::read_to_string(&updates_path).map_err(StandaloneError::Io)?;
        let state: super::updates::UpdateState =
            serde_json::from_str(&text).map_err(|_| StandaloneError::BootFailed)?;
        if matches!(state.phase, super::updates::Phase::Installing { .. }) || state.cleanup.is_some() {
            return Err(StandaloneError::BootFailed);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_empty_or_missing_dir(dir: &Path) -> Result<(), StandaloneError> {
    match std::fs::symlink_metadata(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StandaloneError::Io(error)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => Err(StandaloneError::BootFailed),
        Ok(_) => {
            if std::fs::read_dir(dir).map_err(StandaloneError::Io)?.next().is_some() {
                return Err(StandaloneError::BootFailed);
            }
            Ok(())
        }
    }
}

#[cfg(unix)]
fn ensure_new_entries(config: &Path, paths: &Paths) -> Result<(), StandaloneError> {
    for entry in std::fs::read_dir(config).map_err(StandaloneError::Io)? {
        let entry = entry.map_err(StandaloneError::Io)?;
        if entry.file_name() != "supervisor.lock" {
            return Err(StandaloneError::BootFailed);
        }
    }
    ensure_empty_or_missing_dir(&paths.data)
}

#[cfg(unix)]
fn ensure_init_generations(dir: &Path) -> Result<(), StandaloneError> {
    let metadata = std::fs::symlink_metadata(dir).map_err(StandaloneError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StandaloneError::BootFailed);
    }
    for entry in std::fs::read_dir(dir).map_err(StandaloneError::Io)? {
        let entry = entry.map_err(StandaloneError::Io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let allowed = if let Some(staging) = name.strip_prefix(".staging-") {
            staging.starts_with("init-") && super::control::valid_generation_id(staging)
        } else {
            name.starts_with("init-") && super::control::valid_generation_id(&name)
        };
        if !allowed {
            return Err(StandaloneError::BootFailed);
        }
        let metadata = std::fs::symlink_metadata(entry.path()).map_err(StandaloneError::Io)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(StandaloneError::BootFailed);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_retry_entries(config: &Path, paths: &Paths) -> Result<(), StandaloneError> {
    let allowed = [
        "supervisor.lock",
        settings::SETTINGS_FILE,
        "settings.lock",
        settings::SECRETS_FILE,
        settings::MARKER_FILE,
        server::ENROLLING_FILE,
    ];
    for entry in std::fs::read_dir(config).map_err(StandaloneError::Io)? {
        let entry = entry.map_err(StandaloneError::Io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if allowed.contains(&name.as_str()) {
            continue;
        }
        if name == super::control::GENERATIONS_DIR {
            ensure_init_generations(&entry.path())?;
            continue;
        }
        return Err(StandaloneError::BootFailed);
    }

    let data = &paths.data;
    let metadata = match std::fs::symlink_metadata(data) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StandaloneError::BootFailed);
    }
    for entry in std::fs::read_dir(data).map_err(StandaloneError::Io)? {
        let entry = entry.map_err(StandaloneError::Io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path).map_err(StandaloneError::Io)?;
        match name.as_str() {
            "runtime" => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StandaloneError::BootFailed);
                }
            }
            "database.sqlite" | "database.sqlite-wal" | "database.sqlite-shm" | "database.sqlite-journal" => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(StandaloneError::BootFailed);
                }
            }
            "backups" => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StandaloneError::BootFailed);
                }
                for backup in std::fs::read_dir(&path).map_err(StandaloneError::Io)? {
                    let backup = backup.map_err(StandaloneError::Io)?;
                    if backup.file_name() != database::RECOVERY_FILE {
                        return Err(StandaloneError::BootFailed);
                    }
                    let metadata = std::fs::symlink_metadata(backup.path()).map_err(StandaloneError::Io)?;
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        return Err(StandaloneError::BootFailed);
                    }
                }
            }
            _ => return Err(StandaloneError::BootFailed),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn verify_empty_bootstrap_database(paths: &Paths) -> Result<(), StandaloneError> {
    use rusqlite::OpenFlags;
    let database_path = &paths.database;
    let metadata = match std::fs::symlink_metadata(database_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StandaloneError::InvalidDatabase);
    }
    let connection = rusqlite::Connection::open_with_flags(
        database_path,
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
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let tables: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .map_err(|_| StandaloneError::InvalidDatabase)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    drop(statement);
    for table in tables {
        match table.as_str() {
            "migrations" => {}
            "users" => {
                let count: i64 = connection
                    .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if count > 1 {
                    return Err(StandaloneError::InvalidDatabase);
                }
                if count == 1 {
                    let role: String = connection
                        .query_row("SELECT role FROM users LIMIT 1", [], |row| row.get(0))
                        .map_err(|_| StandaloneError::InvalidDatabase)?;
                    if role != "admin" {
                        return Err(StandaloneError::InvalidDatabase);
                    }
                }
            }
            "local_workspaces" => {
                let count: i64 = connection
                    .query_row("SELECT COUNT(*) FROM local_workspaces", [], |row| row.get(0))
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if count > 1 {
                    return Err(StandaloneError::InvalidDatabase);
                }
                if count == 1 {
                    let id: Option<i64> = connection
                        .query_row("SELECT id FROM local_workspaces LIMIT 1", [], |row| row.get(0))
                        .ok();
                    if id != Some(1) {
                        return Err(StandaloneError::InvalidDatabase);
                    }
                }
            }
            // The knowledge catalog seed is part of the migration itself,
            // not user application content. Only migration-owned rows count
            // as empty.
            "knowledge_topics" => {
                let extra: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM knowledge_topics WHERE seed_key IS NULL",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if extra != 0 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
            "knowledge_topic_aliases" => {
                let extra: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM knowledge_topic_aliases a LEFT JOIN knowledge_topics t ON t.id = a.topic_id \
                         WHERE t.id IS NULL OR t.seed_key IS NULL",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if extra != 0 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
            "knowledge_topic_relations" => {
                let extra: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM knowledge_topic_relations r \
                         LEFT JOIN knowledge_topics p ON p.id = r.parent_id \
                         LEFT JOIN knowledge_topics c ON c.id = r.child_id \
                         WHERE p.id IS NULL OR c.id IS NULL OR p.seed_key IS NULL OR c.seed_key IS NULL",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if extra != 0 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
            "knowledge_resources" => {
                let extra: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM knowledge_resources r LEFT JOIN knowledge_topics t ON t.id = r.topic_id \
                         WHERE t.id IS NULL OR t.seed_key IS NULL",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if extra != 0 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
            "knowledge_categories" => {
                let extra: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM knowledge_categories WHERE source_label IS NULL",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if extra != 0 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
            "knowledge_catalog_state" => {
                let count: i64 = connection
                    .query_row("SELECT COUNT(*) FROM knowledge_catalog_state", [], |row| row.get(0))
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if count > 1 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
            "cv_themes" => {
                let extra: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM cv_themes WHERE key NOT IN ('classic', 'column', 'editorial', 'notebook')",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if extra != 0 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
            _ => {
                let quoted = table.replace('"', "\"\"");
                let count: i64 = connection
                    .query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |row| row.get(0))
                    .map_err(|_| StandaloneError::InvalidDatabase)?;
                if count != 0 {
                    return Err(StandaloneError::InvalidDatabase);
                }
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn validate_new_preflight(roots: &Roots) -> Result<(), StandaloneError> {
    let paths = Paths::resolve(roots, &Settings::default()).map_err(StandaloneError::Io)?;
    let state = settings::installation_state(&paths.config).map_err(map_installation_error)?;
    if state != settings::InstallationState::New {
        return Err(StandaloneError::BootFailed);
    }
    refuse_unresolved_maintenance(&roots.config, &paths, None)?;
    ensure_new_entries(&paths.config, &paths)?;
    Ok(())
}

#[cfg(unix)]
fn validate_retry_preflight(roots: &Roots, intent: &server::EnrollingIntent) -> Result<(), StandaloneError> {
    let config = &roots.config;
    let state = settings::installation_state(config).map_err(map_installation_error)?;
    let settings = match (state, optional_settings(config)?) {
        (settings::InstallationState::New, None) => Settings::default(),
        (settings::InstallationState::New, Some(_)) => return Err(StandaloneError::BootFailed),
        (_, Some(settings)) => settings,
        (_, None) => return Err(StandaloneError::MissingSecrets),
    };
    if settings.paths != settings::PathOverrides::default() || settings.pending_storage.is_some() {
        return Err(StandaloneError::BootFailed);
    }
    let paths = Paths::resolve(roots, &settings).map_err(StandaloneError::Io)?;
    let defaults = Paths::resolve(roots, &Settings::default()).map_err(StandaloneError::Io)?;
    if paths != defaults {
        return Err(StandaloneError::BootFailed);
    }
    refuse_unresolved_maintenance(config, &paths, Some(&settings))?;
    ensure_retry_entries(config, &paths)?;
    let marker_id = match settings::installation_id(config) {
        Ok(id) => Some(id),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(map_installation_error(error)),
    };
    if state == settings::InstallationState::New && intent.installation_id.is_some() {
        return Err(StandaloneError::BootFailed);
    }
    if let Some(expected) = intent.installation_id.as_deref()
        && marker_id.as_deref() != Some(expected)
    {
        return Err(StandaloneError::BootFailed);
    }
    if marker_id.is_some() && std::fs::symlink_metadata(config.join(settings::SECRETS_FILE)).is_err() {
        return Err(StandaloneError::MissingSecrets);
    }
    verify_empty_bootstrap_database(&paths)
}

#[cfg(unix)]
fn validate_reset_preflight(roots: &Roots, marker: &server::OwnerMarker) -> Result<(), StandaloneError> {
    let config = &roots.config;
    let state = settings::installation_state(config).map_err(map_installation_error)?;
    if state != settings::InstallationState::Ready {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let settings = optional_settings(config)?.ok_or(StandaloneError::MissingSecrets)?;
    let paths = Paths::resolve(roots, &settings).map_err(StandaloneError::Io)?;
    let installed_id = settings::installation_id(config).map_err(map_installation_error)?;
    if installed_id != marker.installation_id {
        return Err(StandaloneError::InvalidServerConfig);
    }
    settings::InstallationSecrets::load(config).map_err(map_installation_error)?;
    refuse_unresolved_maintenance(config, &paths, Some(&settings))?;
    server::require_owner(&paths, &marker.installation_id)?;
    Ok(())
}

#[cfg(unix)]
fn purge_server_tickets(config: &Path) -> Result<(), StandaloneError> {
    let generations = config.join(super::control::GENERATIONS_DIR);
    if let Ok(entries) = std::fs::read_dir(&generations) {
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !super::control::valid_generation_id(&name) {
                continue;
            }
            super::handoff::revoke_all_at(config, &name)?;
            let handoff = entry.path().join(super::handoff::HANDOFF_DIR);
            if let Ok(files) = std::fs::read_dir(&handoff) {
                for file in files.filter_map(Result::ok) {
                    let path = file.path();
                    if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }
    super::handoff::purge_all_handoff_html(config);
    Ok(())
}

#[cfg(unix)]
fn bootstrap_and_set_password(
    roots: &Roots,
    paths: Paths,
    marker: &settings::InstallationMarker,
    secrets: &InstallationSecrets,
    password: laravel::hash::Password,
) -> Result<(), StandaloneError> {
    let generation = format!("init-{}", random_hex(16)?);
    verify_previous_generation_exited(&roots.config, &generation, Duration::from_secs(10))?;
    let generation_dir = finalize_generation(&roots.config, &generation)?;
    let (liveness, handles) = new_liveness(&generation_dir)?;
    child::set_liveness(Some(liveness));
    let pid_records: PidRecords = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    child::set_register_hook(Some(std::rc::Rc::new({
        let records = pid_records.clone();
        let dir = generation_dir.clone();
        let generation_id = generation.clone();
        move |child: &Child, command: &str| {
            records.lock().expect("pid records lock").push(PidRecord {
                role: command.to_string(),
                pid: child.id(),
                started: process_started(child.id()),
            });
            let snapshot = records.lock().expect("pid records lock").clone();
            write_pid_records(&dir, &generation_id, &snapshot)
        }
    })));
    struct OfflineChildGuard {
        _handles: LivenessHandles,
    }
    impl Drop for OfflineChildGuard {
        fn drop(&mut self) {
            child::set_liveness(None);
            child::set_register_hook(None);
        }
    }
    let guard = OfflineChildGuard { _handles: handles };
    let runtime = assets::prepare(&paths.data).map_err(StandaloneError::Io)?;
    let executable = std::env::current_exe().map_err(StandaloneError::Io)?;
    let settings = load_settings(&roots.config)?;
    let paths = Paths::resolve(roots, &settings).map_err(StandaloneError::Io)?;
    let base_child = ChildConfig {
        executable,
        runtime,
        config_file: generation_dir.join("child.json"),
        overrides: base_overrides(
            secrets,
            &paths,
            &paths.data.join("apply"),
            &marker.installation_id,
            &settings,
        ),
    };
    database::initialize(&paths, &base_child)?;
    drop(guard);

    let (marker, _secrets) = settings::ensure_installation(&paths.config).map_err(map_installation_error)?;
    let app_child = base_child
        .clone()
        .with_database_url(database::url(&paths.database, false)?);
    let app = update_app(&app_child);
    let runtime = update_runtime().ok_or(StandaloneError::BootFailed)?;
    runtime
        .block_on(app.scope(async move || crate::models::LocalWorkspace::set_server_password(&password).await))
        .map_err(|_| StandaloneError::MigrationFailed)?;
    purge_server_tickets(&paths.config)?;
    server::write_owner(&paths.config, &marker.installation_id)?;
    server::remove_enrolling(&paths.config)?;
    Ok(())
}

#[cfg(unix)]
fn enroll_after_prompt(
    roots: &Roots,
    intent: Option<server::EnrollingIntent>,
    password: laravel::hash::Password,
) -> Result<(), StandaloneError> {
    let config = &roots.config;
    if intent.is_none() {
        server::write_enrolling(config, None)?;
    }
    let state = settings::installation_state(config).map_err(map_installation_error)?;
    if state != settings::InstallationState::New
        && std::fs::symlink_metadata(config.join(settings::MARKER_FILE)).is_ok()
        && std::fs::symlink_metadata(config.join(settings::SECRETS_FILE)).is_err()
    {
        return Err(StandaloneError::MissingSecrets);
    }
    let (marker, secrets) = settings::ensure_installation(config).map_err(map_installation_error)?;
    if let Some(expected) = intent.as_ref().and_then(|intent| intent.installation_id.as_deref())
        && expected != marker.installation_id
    {
        return Err(StandaloneError::BootFailed);
    }
    server::write_enrolling(config, Some(&marker.installation_id))?;
    let settings = load_settings(config)?;
    let paths = Paths::resolve(roots, &settings).map_err(StandaloneError::Io)?;
    bootstrap_and_set_password(roots, paths, &marker, &secrets, password)
}

#[cfg(unix)]
fn reset_after_prompt(roots: &Roots, password: laravel::hash::Password) -> Result<(), StandaloneError> {
    let (marker, secrets) = settings::ensure_installation(&roots.config).map_err(map_installation_error)?;
    if marker.state != settings::InstallationState::Ready {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let settings = load_settings(&roots.config)?;
    let paths = Paths::resolve(roots, &settings).map_err(StandaloneError::Io)?;
    bootstrap_and_set_password(roots, paths, &marker, &secrets, password)
}

#[cfg(unix)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn set_server_password_inner(roots: Roots) -> Result<(), StandaloneError> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Err(StandaloneError::BootFailed);
    }
    ensure_password_terminal()?;
    settings::ensure_private_dir(&roots.config).map_err(StandaloneError::Io)?;
    let lock = acquire_account_lock(&roots.config)?;
    if let Some(marker) = server::read_owner(&roots.config)? {
        let stale_intent = server::enrolling_marker_present(&roots.config);
        validate_reset_preflight(&roots, &marker)?;
        if stale_intent {
            server::remove_enrolling(&roots.config)?;
        }
        let password = prompt_server_password()?;
        let result = reset_after_prompt(&roots, password);
        drop(lock);
        return result;
    }
    match server::read_enrolling(&roots.config)? {
        Some(intent) => {
            validate_retry_preflight(&roots, &intent)?;
            let password = prompt_server_password()?;
            enroll_after_prompt(&roots, Some(intent), password)
        }
        None => {
            validate_new_preflight(&roots)?;
            let password = prompt_server_password()?;
            enroll_after_prompt(&roots, None, password)
        }
    }
}

fn update_app(http_config: &ChildConfig) -> laravel::Application {
    let env = http_config.overrides.iter().cloned().collect();
    crate::configure()
        .replace_env(env)
        .with_env("APP_BASE_PATH", http_config.runtime.to_string_lossy().into_owned())
        .create()
}

fn update_runtime() -> Option<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().ok()
}

/// Run one update check in a short-lived framework scope built from a
/// serving child's environment (mirrors `lock_owner_via_app`). The
/// check performs at most one bounded metadata GET and writes only the
/// private update state file; failures yield `None` and never surface
/// beyond a generic log line.
fn run_update_check_via_app(
    http_config: &ChildConfig,
    config_dir: &Path,
    manual: bool,
) -> Option<super::updates::CheckOutcome> {
    let app = update_app(http_config);
    let runtime = update_runtime()?;
    let config_dir = config_dir.to_path_buf();
    Some(runtime.block_on(
        app.scope(async move || super::updates::check(&config_dir, manual, super::updates::now_secs()).await),
    ))
}

fn run_save_recovery_via_app(http_config: &ChildConfig, paths: &Paths, id: &str) -> Result<PathBuf, StandaloneError> {
    let app = update_app(http_config);
    let runtime = update_runtime().ok_or(StandaloneError::BootFailed)?;
    let paths = paths.clone();
    let id = id.to_owned();
    runtime.block_on(app.scope(async move || super::update_install::save_recovery(&paths, &id).await))
}

fn run_update_download_via_app(
    http_config: &ChildConfig,
    task: DownloadTask,
    #[cfg(test)] test_app: Option<laravel::Application>,
) -> Option<DownloadOutcome> {
    let runtime = update_runtime()?;
    #[cfg(test)]
    let app = test_app.unwrap_or_else(|| update_app(http_config));
    #[cfg(not(test))]
    let app = update_app(http_config);
    Some(runtime.block_on(app.scope(async move || download_update(task).await)))
}

async fn download_update(task: DownloadTask) -> DownloadOutcome {
    use super::updates::{self, Failure};

    if !workspace_unlocked_with_lifetime(&task.database, task.session_lifetime_secs)
        || !updates::download_authorized(&task.config, task.key, &task.id, &task.job.version)
    {
        let _ = updates::cancel_download(&task.config, &task.id);
        return DownloadOutcome::Ignored;
    }
    let mut last_progress: Option<(u64, Option<u64>)> = None;
    let prepared = super::update_download::prepare(
        &task.exe,
        &task.job.slug,
        task.job.target,
        &task.job.version,
        &task.id,
        |received, total| {
            if last_progress == Some((received, total)) {
                return Ok(());
            }
            last_progress = Some((received, total));
            // prepare already reports progress at most once per second plus completion.
            match updates::save_download_progress(&task.config, &task.id, received, total) {
                Ok(true) => Ok(()),
                Ok(false) => Err(Failure::Check),
                Err(_) => Err(Failure::Location),
            }
        },
    )
    .await;
    match prepared {
        Ok(stage) => {
            if let Err(failure) = super::update_download::verify_staged(&task.exe, task.job.target, &stage) {
                remove_stage_dir(&task.exe, task.job.target, &task.id);
                return fail_download_state(&task, failure);
            }
            match updates::finish_download(&task.config, &task.id, stage) {
                Ok(true) => DownloadOutcome::Ready,
                Ok(false) => DownloadOutcome::Ignored,
                Err(_) => {
                    remove_stage_dir(&task.exe, task.job.target, &task.id);
                    let _ = updates::fail_download(&task.config, &task.id, Failure::Location);
                    DownloadOutcome::Failed(Failure::Location)
                }
            }
        }
        Err(failure) => fail_download_state(&task, failure),
    }
}

fn fail_download_state(task: &DownloadTask, failure: super::updates::Failure) -> DownloadOutcome {
    match super::updates::fail_download(&task.config, &task.id, failure) {
        Ok(true) => DownloadOutcome::Failed(failure),
        Ok(false) => DownloadOutcome::Ignored,
        Err(_) => DownloadOutcome::Failed(failure),
    }
}

fn remove_stage_dir(exe: &Path, target: super::updates::Target, id: &str) {
    let Ok(dir) = super::update_download::stage_dir(exe, target, id) else {
        return;
    };
    let Ok(meta) = std::fs::symlink_metadata(&dir) else {
        return;
    };
    if meta.is_dir() && !meta.file_type().is_symlink() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn load_settings(config: &Path) -> Result<Settings, StandaloneError> {
    match Settings::load(config) {
        Ok(settings) => Ok(settings),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            Err(StandaloneError::InvalidSettings(Box::new(error)))
        }
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

fn map_installation_error(error: io::Error) -> StandaloneError {
    match error.kind() {
        io::ErrorKind::NotFound => StandaloneError::MissingSecrets,
        io::ErrorKind::InvalidData => StandaloneError::InvalidSettings(Box::new(error)),
        _ => StandaloneError::Io(error),
    }
}

/// Only an ID-matched Installing handoff launched with the expected target
/// version, executable path, installation identity and original database and
/// backups paths may reuse `initialize_for_update`. Everything else is
/// rejected before either database initializer runs.
fn update_boot_handoff(paths: &Paths, executable: &Path) -> Result<Option<PathBuf>, StandaloneError> {
    let Some(attempt) = std::env::var_os(super::update_install::UPDATE_ATTEMPT_ENV) else {
        return Ok(None);
    };
    let attempt = attempt.into_string().map_err(|_| StandaloneError::BootFailed)?;
    if !super::update_download::valid_id(&attempt) {
        return Err(StandaloneError::BootFailed);
    }
    let state = super::updates::load_state(&paths.config);
    let super::updates::Phase::Installing { install, .. } = state.phase else {
        return Err(StandaloneError::BootFailed);
    };
    if install.stage.id != attempt {
        return Err(StandaloneError::BootFailed);
    }
    let current = super::updates::current_version().ok_or(StandaloneError::BootFailed)?;
    if current.to_string() != install.stage.version {
        return Err(StandaloneError::BootFailed);
    }
    let target = super::updates::Target::current().ok_or(StandaloneError::BootFailed)?;
    if install.stage.asset != target.asset_name() {
        return Err(StandaloneError::BootFailed);
    }
    let expected_executable = storage::checked(executable).map_err(|_| StandaloneError::BootFailed)?;
    let installed_executable = storage::checked(&install.executable).map_err(|_| StandaloneError::BootFailed)?;
    if expected_executable != installed_executable {
        return Err(StandaloneError::BootFailed);
    }
    let installation_id = settings::installation_id(&paths.config).map_err(|_| StandaloneError::BootFailed)?;
    if installation_id != install.installation_id {
        return Err(StandaloneError::BootFailed);
    }
    if install.database != paths.database || install.backups != paths.backups {
        return Err(StandaloneError::BootFailed);
    }
    let snapshot = paths.backups.join("update").join(&attempt).join("database.sqlite");
    let checked = storage::checked(&snapshot).map_err(|_| StandaloneError::BootFailed)?;
    let metadata = std::fs::symlink_metadata(&checked).map_err(|_| StandaloneError::BootFailed)?;
    if !metadata.is_file() {
        return Err(StandaloneError::BootFailed);
    }
    Ok(Some(snapshot))
}

fn guard_update_handoff(roots: &Roots) -> Result<(), StandaloneError> {
    let attempt = std::env::var_os(super::update_install::UPDATE_ATTEMPT_ENV);
    let attempt_present = attempt.is_some();
    let attempt = attempt.and_then(|value| value.into_string().ok());
    let state = super::updates::load_state(&roots.config);
    match state.phase.clone() {
        super::updates::Phase::Installing {
            install,
            helper_pid,
            helper_started,
        } => {
            if helper_pid == 0 || helper_started == 0 {
                return Err(StandaloneError::BootFailed);
            }
            let helper = process_state(helper_pid, helper_started);
            if attempt_present {
                if !super::update_download::valid_id(&install.stage.id)
                    || attempt.as_deref() != Some(install.stage.id.as_str())
                    || helper == ProcessState::Unknown
                {
                    return Err(StandaloneError::BootFailed);
                }
                return Ok(());
            }
            match helper {
                ProcessState::Alive => Err(StandaloneError::AlreadyRunning),
                ProcessState::Unknown => Err(StandaloneError::BootFailed),
                ProcessState::Dead => {
                    let location = if super::update_download::valid_id(&install.stage.id) {
                        install.backups.join("update").join(&install.stage.id)
                    } else {
                        install.backups.join("update")
                    };
                    let mut failed = state;
                    failed.phase = super::updates::Phase::Failed(super::updates::Failure::Install);
                    super::updates::save_state(&roots.config, &failed).map_err(StandaloneError::Io)?;
                    append_log(
                        &roots.logs,
                        &[],
                        &format!("interrupted update recovery retained at {}", location.display()),
                    );
                    Ok(())
                }
            }
        }
        _ => {
            if attempt_present {
                Err(StandaloneError::BootFailed)
            } else {
                Ok(())
            }
        }
    }
}

/// Non-mutating preview check: whether the account lock is currently held.
/// Opens an existing lock read-only and never creates the lock file.
pub(super) fn check_account_lock_available(config: &Path) -> Result<(), StandaloneError> {
    let path = config.join(ACCOUNT_LOCK_FILE);
    let file = match OpenOptions::new().read(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    let metadata = std::fs::symlink_metadata(&path).map_err(StandaloneError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StandaloneError::BootFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: geteuid has no preconditions.
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(StandaloneError::BootFailed);
        }
    }
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(StandaloneError::AlreadyRunning),
        Err(std::fs::TryLockError::Error(_)) => Err(StandaloneError::BootFailed),
    }
}

pub(super) fn acquire_account_lock(config: &Path) -> Result<File, StandaloneError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options
        .open(config.join(ACCOUNT_LOCK_FILE))
        .map_err(StandaloneError::Io)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(StandaloneError::AlreadyRunning),
        Err(std::fs::TryLockError::Error(_)) => Err(StandaloneError::BootFailed),
    }
}

fn base_overrides(
    secrets: &InstallationSecrets,
    paths: &Paths,
    apply_dir: &Path,
    installation_id: &str,
    settings: &Settings,
) -> Vec<(String, String)> {
    let pair = |key: &str, value: &str| (key.to_owned(), value.to_owned());
    // The session cookie is unique to this installation and dies with
    // the browser session; it is never shared with a hosted deployment.
    let session_cookie = format!("cv_local_{}", &installation_id[..installation_id.len().min(16)]);
    let session_lifetime = std::env::var("SESSION_LIFETIME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| crate::config::session::DEFAULT_SESSION_LIFETIME_MINUTES.to_string());
    vec![
        pair("APP_KEY", &secrets.app_key),
        pair("SESSION_COOKIE", &session_cookie),
        pair("SESSION_SAME_SITE", "strict"),
        pair("SESSION_EXPIRE_ON_CLOSE", "true"),
        pair("SESSION_LIFETIME", &session_lifetime),
        pair("SESSION_SECURE_COOKIE", "false"),
        pair("STANDALONE_CONFIG_DIR", &paths.config.to_string_lossy()),
        pair("REVERB_APP_ID", &secrets.reverb_app_id),
        pair("REVERB_APP_KEY", &secrets.reverb_app_key),
        pair("REVERB_APP_SECRET", &secrets.reverb_app_secret),
        pair("SESSION_DRIVER", "database"),
        pair("CACHE_STORE", "database"),
        pair("QUEUE_CONNECTION", "database"),
        pair("WORKFLOW_STORE", "database"),
        pair("BROADCAST_CONNECTION", "reverb"),
        pair("INERTIA_SSR", "false"),
        pair("APP_DEBUG", "false"),
        pair("STANDALONE_CACHE_DIR", &paths.cache.to_string_lossy()),
        pair("STANDALONE_APPLY_DIR", &apply_dir.to_string_lossy()),
        pair("STANDALONE_DOCUMENTS_DIR", &paths.documents.to_string_lossy()),
        pair("BROWSER_PROFILE_DIR", &paths.browser_profile.to_string_lossy()),
        pair("CV_MEDIA_PATH", &paths.media.to_string_lossy()),
        pair("STANDALONE_DATA_DIR", &paths.data.to_string_lossy()),
        pair("STANDALONE_LOGS_DIR", &paths.logs.to_string_lossy()),
        pair("STANDALONE_DATABASE_PATH", &paths.database.to_string_lossy()),
        pair("SCAN_FETCHER", settings.browser_mode.as_str()),
        pair("BROWSER_WINDOW", settings.browser_window.as_str()),
        pair("BROWSER_TIMEOUT_SECONDS", &settings.browser_timeout_seconds.to_string()),
        pair("BROWSER_SETTLE_MS", &settings.browser_settle_ms.to_string()),
        pair(
            "STANDALONE_WORKER_CONCURRENCY",
            &settings.worker_concurrency.to_string(),
        ),
    ]
    .into_iter()
    .chain(
        settings
            .browser_executable
            .as_ref()
            .filter(|path| path.is_absolute())
            .map(|path| pair("BROWSER_PATH", &path.to_string_lossy())),
    )
    .chain(
        super::updates::repository()
            .as_ref()
            .map(|slug| pair("CV_RELEASE_REPOSITORY", slug)),
    )
    .collect()
}

type SpawnedGeneration = (
    Ports,
    Vec<(Role, Child)>,
    Vec<(Role, ChildConfig)>,
    LivenessHandles,
    Liveness,
);

/// Select ports for one attempt: the configured fallback policy is
/// preserved on every attempt, excluded (previously failed) ports stay
/// excluded, and all three ports are re-probed before binding.
fn select_attempt_ports(preferred: &Ports, fallback: bool, excluded: &BTreeSet<u16>) -> Result<Ports, StandaloneError> {
    use super::ports::probe_unavailable;

    let mut unavailable = excluded.clone();
    unavailable.extend(probe_unavailable(&preferred.all()));
    let mut selected = Ports::select(preferred.clone(), fallback, &unavailable)?;
    loop {
        let raced: BTreeSet<u16> = probe_unavailable(&selected.all())
            .difference(&unavailable)
            .copied()
            .collect();
        if raced.is_empty() {
            return Ok(selected);
        }
        unavailable.extend(raced);
        selected = Ports::select(preferred.clone(), fallback, &unavailable)?;
    }
}

/// Server mode probes and re-probes only HTTP 49737 and Reverb 49738.
/// Chrome 49739 is preserved for later verified adoption and never blocks
/// service startup or triggers a port fallback. `probe` is false only for
/// socketless test doubles, which use deterministic exclusions.
fn select_server_attempt_ports(excluded: &BTreeSet<u16>, probe: bool) -> Result<Ports, StandaloneError> {
    use super::ports::{probe_unavailable, select_server_ports};

    if !probe {
        return select_server_ports(excluded);
    }
    select_server_attempt_ports_with(excluded, probe_unavailable)
}

fn select_server_attempt_ports_with(
    excluded: &BTreeSet<u16>,
    mut probe: impl FnMut(&[u16]) -> BTreeSet<u16>,
) -> Result<Ports, StandaloneError> {
    use super::ports::select_server_ports;

    let fixed = Ports::default();
    let mut unavailable = excluded.clone();
    unavailable.extend(probe(&[fixed.http, fixed.reverb]));
    let mut selected = select_server_ports(&unavailable)?;
    loop {
        let raced: BTreeSet<u16> = probe(&[selected.http, selected.reverb])
            .difference(&unavailable)
            .copied()
            .collect();
        if raced.is_empty() {
            return Ok(selected);
        }
        unavailable.extend(raced);
        selected = select_server_ports(&unavailable)?;
    }
}

/// Spawn one generation with bounded bind-conflict retries under one
/// absolute post-migration readiness deadline shared by all attempts: a
/// failed attempt is fully torn down before the next, with its
/// HTTP/Reverb ports excluded from re-selection.
/// This config with every `AI_*` override replaced by `env`. Roles
/// that never call providers get an empty replacement, so no AI key
/// can reach Reverb, the scheduler, or their descendants.
fn with_ai_env(config: &ChildConfig, env: &[(String, String)]) -> ChildConfig {
    let mut config = config.clone();
    config.overrides.retain(|(name, _)| !name.starts_with("AI_"));
    for (name, value) in env {
        config = config.with_env(name, value);
    }
    config
}

fn try_admission(paths: &Paths) -> Result<Option<File>, StandaloneError> {
    let gate = crate::support::apply_runs::admission_at(&paths.data.join("apply"))?;
    match gate.try_lock() {
        Ok(()) => Ok(Some(gate)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_generation(
    launcher: &mut dyn Launcher,
    generation_dir: &Path,
    base: &ChildConfig,
    settings: &mut Settings,
    paths: &Paths,
    opts: &SupervisorOpts,
    deadline: Instant,
    records: PidRecords,
    ai_env: &[(String, String)],
    ipc_env: &[(String, String)],
    installation_id: &str,
) -> Result<SpawnedGeneration, StandaloneError> {
    let mut excluded: BTreeSet<u16> = BTreeSet::new();
    let attempts = opts.generation_attempts.max(1);
    let supervisor_started = process_started(std::process::id());
    let generation = generation_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for attempt in 0..attempts {
        if Instant::now() >= deadline || opts.signal_requested() {
            break;
        }
        let ports = if opts.server.is_some() {
            select_server_attempt_ports(&excluded, !opts.skip_network_readiness)?
        } else {
            select_attempt_ports(&settings.ports, settings.port_fallback, &excluded)?
        };
        // Per-attempt identity: a failed attempt keeps its own locator
        // directory and liveness channel, revoked on failure. Nothing
        // from a failed attempt is overwritten by its replacement.
        let attempt_dir = generation_dir.join("attempts").join(attempt.to_string());
        settings::ensure_private_dir(&attempt_dir).map_err(StandaloneError::Io)?;
        let (att_liveness, att_handles) = new_liveness(&attempt_dir)?;
        let mut att_base = base.clone();
        att_base.config_file = attempt_dir.join("child.json");
        let mut config = att_base.try_with_ports(&ports)?;
        if let Some(server_cfg) = &opts.server {
            config = config.with_server(server_cfg, installation_id);
        }
        let config = config
            .with_env("STANDALONE_GENERATION", &generation)
            .with_env("STANDALONE_ATTEMPT", &attempt.to_string());
        // Only the web and queue children receive the derived AI
        // environment (and, for web, the credential-channel locator);
        // Reverb/scheduler configs are stripped of every AI override.
        let ai_config = with_ai_env(&config, ai_env);
        let nonce = random_hex(32)?;
        let expected_digest = sha256_hex(nonce.as_bytes());
        let mut web_config = ai_config.clone().with_env("STANDALONE_BOOT_NONCE", &nonce);
        for (name, value) in ipc_env {
            web_config = web_config.with_env(name, value);
        }
        web_config.config_file = attempt_dir.join("web-child.json");

        let mut services: Vec<(Role, Child)> = Vec::new();
        let mut failed = false;
        let admission = try_admission(paths)?.ok_or(StandaloneError::AlreadyRunning)?;
        // Queue/scheduler children signal genuine post-boot readiness
        // on per-role files, then hold intake in their `booted` hook
        // until this attempt is published below. A child still waiting
        // outside framework initialization is never "healthy", and no
        // scheduler descendant can pass locator validation before the
        // attempt marker exists.
        let queue_ready = attempt_dir.join("queue.ready");
        let scheduler_ready = attempt_dir.join("scheduler.ready");
        let queue_config = ai_config
            .clone()
            .with_env(child::READY_FILE_ENV, queue_ready.to_string_lossy().as_ref());
        let scheduler_config = config
            .clone()
            .with_env(child::READY_FILE_ENV, scheduler_ready.to_string_lossy().as_ref());
        for role in SPAWN_ORDER {
            if failed {
                break;
            }
            let role_config = match role {
                Role::Http => &web_config,
                Role::Queue => &queue_config,
                Role::Scheduler => &scheduler_config,
                Role::Reverb => &config,
            };
            let register = record_closure(
                generation_dir.to_path_buf(),
                generation.clone(),
                records.clone(),
                role.name().to_string(),
            );
            match launcher.spawn(role, role_config, Some(&att_liveness), &register) {
                Ok(child) => services.push((role, child)),
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        let ready_files = [&queue_ready, &scheduler_ready];
        let boot_authority = match &opts.server {
            Some(server_cfg) => server_cfg.origin.authority().to_owned(),
            None => format!("127.0.0.1:{}", ports.http),
        };
        if !failed && !opts.skip_network_readiness {
            failed = !await_readiness(
                &mut services,
                &ports,
                &boot_authority,
                &expected_digest,
                &ready_files,
                opts,
                deadline,
            );
        } else if !failed {
            failed = !stability_ok(&mut services, opts, deadline)
                || !await_ready_files(&mut services, &ready_files, opts, deadline);
        }
        if !failed
            && services
                .iter_mut()
                .any(|(_, child)| !matches!(child.try_wait(), Ok(None)))
        {
            failed = true;
        }

        if !failed && Instant::now() < deadline && !opts.signal_requested() {
            // Recovery first, durable cutover second, admission last:
            // a recovery or worker-init failure leaves rollback intact.
            // Workers are framework-booted but still holding intake in
            // their booted hook, and the attempt marker is unpublished,
            // so no session, queue job, or scheduler descendant can
            // write yet. The supervisor's own admission lock drops
            // first so the recovery helper can take it (no deadlock).
            drop(admission);
            let register = record_closure(
                generation_dir.to_path_buf(),
                generation.clone(),
                records.clone(),
                "standalone:recover".to_string(),
            );
            if let Err(error) = launcher.recover(&config, Some(&att_liveness), &register) {
                teardown_services(services, launcher, opts);
                return Err(error);
            }
            // A worker that died during recovery fails the attempt
            // before cutover (teardown tail below), rollback intact.
            let workers_alive = !services
                .iter_mut()
                .any(|(_, child)| !matches!(child.try_wait(), Ok(None)));
            if workers_alive && !opts.signal_requested() {
                let cutover = if super::restore::journal_present(&paths.config) {
                    super::restore::cutover(&paths.config, settings)
                } else {
                    storage::cutover(&paths.config, settings)
                };
                if let Err(error) = cutover {
                    teardown_services(services, launcher, opts);
                    return Err(error);
                }
                if opts.server.is_some()
                    && let Err(error) = super::server_update::record_admitting(&paths.config)
                {
                    teardown_services(services, launcher, opts);
                    return Err(error);
                }
                if let Err(error) = settings::write_private_atomic(
                    &generation_dir.join(control::ACTIVE_ATTEMPT_FILE),
                    attempt.to_string().as_bytes(),
                ) {
                    teardown_services(services, launcher, opts);
                    return Err(StandaloneError::Io(error));
                }
                let role_configs: Vec<(Role, ChildConfig)> = SPAWN_ORDER
                    .iter()
                    .map(|role| {
                        (
                            *role,
                            match role {
                                Role::Http => web_config.clone(),
                                Role::Queue => queue_config.clone(),
                                Role::Scheduler => scheduler_config.clone(),
                                Role::Reverb => config.clone(),
                            },
                        )
                    })
                    .collect();
                services.sort_by_key(|(role, _)| role.index());
                return Ok((ports, services, role_configs, att_handles, att_liveness));
            }
        }

        teardown_services(services, launcher, opts);
        // Revoke this attempt's liveness channel, then positively
        // confirm no descendant survives before any retry may spawn
        // replacement configuration. Unconfirmed exit aborts startup.
        drop(att_handles);
        if !await_descendants_gone(supervisor_started, &[], opts.descendant_grace) {
            return Err(StandaloneError::BootFailed);
        }
        if opts.server.is_none() {
            excluded.insert(ports.http);
            excluded.insert(ports.reverb);
        }
    }
    Err(StandaloneError::BootFailed)
}

fn stability_ok(services: &mut [(Role, Child)], opts: &SupervisorOpts, deadline: Instant) -> bool {
    // Test doubles have no sockets: readiness is a short stability
    // window in which no child exits, bounded by the shared deadline.
    let stability = Instant::now() + Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now()));
    loop {
        if opts.signal_requested()
            || services
                .iter_mut()
                .any(|(_, child)| matches!(child.try_wait(), Ok(Some(_))))
        {
            return false;
        }
        if Instant::now() >= stability {
            return true;
        }
        std::thread::sleep(opts.poll_interval);
    }
}

/// Poll until both workers have signalled post-boot readiness (or a
/// child exits / the deadline passes). Used for test doubles without
/// sockets; real readiness additionally requires the network proofs.
fn await_ready_files(
    services: &mut [(Role, Child)],
    ready_files: &[&PathBuf],
    opts: &SupervisorOpts,
    deadline: Instant,
) -> bool {
    loop {
        if opts.signal_requested()
            || services
                .iter_mut()
                .any(|(_, child)| matches!(child.try_wait(), Ok(Some(_)) | Err(_)))
        {
            return false;
        }
        if ready_files.iter().all(|file| file.is_file()) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(
            opts.poll_interval
                .min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn await_readiness(
    services: &mut [(Role, Child)],
    ports: &Ports,
    boot_authority: &str,
    expected_digest: &str,
    ready_files: &[&PathBuf],
    opts: &SupervisorOpts,
    deadline: Instant,
) -> bool {
    loop {
        if opts.signal_requested()
            || services
                .iter_mut()
                .any(|(_, child)| matches!(child.try_wait(), Ok(Some(_)) | Err(_)))
        {
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        if ready_files.iter().all(|file| file.is_file())
            && boot_proof_matches_at(ports.http, boot_authority, expected_digest, deadline)
        {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() && TcpStream::connect_timeout(&port_deadline(ports.reverb), remaining).is_ok() {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(
            opts.poll_interval
                .min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn port_deadline(port: u16) -> std::net::SocketAddr {
    (std::net::Ipv4Addr::LOCALHOST, port).into()
}

/// True only when the loopback boot-proof route returns exactly the
/// digest of this generation's web-child nonce. A hostile or foreign
/// listener answering garbage can never satisfy this. All network
/// operations are bounded by `deadline`.
pub fn boot_proof_matches(port: u16, expected_digest: &str) -> bool {
    boot_proof_matches_at(
        port,
        &format!("127.0.0.1:{port}"),
        expected_digest,
        Instant::now() + Duration::from_secs(2),
    )
}

fn boot_proof_matches_at(port: u16, authority: &str, expected_digest: &str, deadline: Instant) -> bool {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return false;
    }
    let Ok(mut stream) = TcpStream::connect_timeout(&port_deadline(port), remaining) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(remaining));
    let _ = stream.set_write_timeout(Some(remaining));
    let request = format!("GET /local/boot-proof HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    // Absolute deadline across the whole read: per-read timeouts alone
    // would let a slow-drip response stretch past it indefinitely, so
    // remaining time is recomputed before every read.
    let mut response = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                response.extend_from_slice(&chunk[..read]);
                if response.len() > 16 * 1024 {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    let text = String::from_utf8_lossy(&response);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let status = head.lines().next().and_then(|line| line.split_whitespace().nth(1));
    if status != Some("200") {
        return false;
    }
    body.trim() == expected_digest
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random_hex(bytes: usize) -> Result<String, StandaloneError> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).map_err(|_| StandaloneError::BootFailed)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Runtime trees named `.trash-*` that still contain a `storage/` tree:
/// preserved user state from an interrupted asset heal. Reported for
/// manual recovery; never removed by the supervisor.
fn scan_orphaned_trash(runtime_parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(runtime_parent) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".trash-"))
                && !path.is_symlink()
                && path.join("storage").is_dir()
        })
        .collect();
    found.sort();
    found
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct PidEntry {
    role: String,
    pid: u32,
    started: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PidRecord {
    role: String,
    pid: u32,
    started: u64,
}

type PidRecords = std::sync::Arc<std::sync::Mutex<Vec<PidRecord>>>;

/// Recording closure factory: pushes the child's record and persists
/// the evidence file. Invoked by the launcher after spawn but before
/// the child's startup configuration is delivered.
fn record_closure(
    generation_dir: PathBuf,
    generation: String,
    records: PidRecords,
    role: String,
) -> impl Fn(&Child, &str) -> Result<(), StandaloneError> + Send + Sync {
    move |child: &Child, command: &str| {
        records.lock().expect("pid records lock").push(PidRecord {
            role: if command == "standalone:recover" {
                command.to_owned()
            } else {
                role.clone()
            },
            pid: child.id(),
            started: process_started(child.id()),
        });
        let snapshot = records.lock().expect("pid records lock").clone();
        write_pid_records(&generation_dir, &generation.clone(), &snapshot)
    }
}

/// Persist the generation's ownership evidence (supervisor owner pid/start
/// plus every child spawned for it) before the child can do any work, so
/// a later boot can positively prove these processes are gone.
fn write_pid_records(generation_dir: &Path, generation: &str, records: &[PidRecord]) -> Result<(), StandaloneError> {
    #[derive(Serialize)]
    struct PidsFile<'a> {
        version: u32,
        generation: &'a str,
        owner_pid: u32,
        owner_started: u64,
        children: Vec<PidEntry>,
    }
    let file = PidsFile {
        version: 1,
        generation,
        owner_pid: std::process::id(),
        owner_started: process_started(std::process::id()),
        children: records
            .iter()
            .map(|record| PidEntry {
                role: record.role.clone(),
                pid: record.pid,
                started: record.started,
            })
            .collect(),
    };
    let mut bytes = serde_json::to_vec(&file).map_err(|_| StandaloneError::BootFailed)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&generation_dir.join(control::PIDS_FILE), &bytes).map_err(StandaloneError::Io)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProcessState {
    Dead,
    Alive,
    Unknown,
}

pub(super) fn process_state(pid: u32, started: u64) -> ProcessState {
    match process_started_result(pid) {
        Err(()) => ProcessState::Unknown,
        Ok(None) => ProcessState::Dead,
        Ok(Some(current)) if started == 0 || current == started => ProcessState::Alive,
        Ok(Some(_)) => ProcessState::Dead,
    }
}

/// After a crash the account lock frees immediately; every previous
/// generation's owner and children must be *positively* confirmed exited
/// (pid + start time) before migration. Unreadable or malformed records,
/// linked paths, and failed process inspections are startup failures —
/// never treated as absence of owners.
pub(super) fn verify_previous_generation_exited(
    config: &Path,
    exclude_generation: &str,
    timeout: Duration,
) -> Result<(), StandaloneError> {
    #[derive(serde::Deserialize)]
    struct GenerationRecord {
        version: u32,
        generation: String,
        owner_pid: u32,
        owner_started: u64,
    }
    #[derive(serde::Deserialize)]
    struct ChildRecord {
        role: String,
        pid: u32,
        started: u64,
    }
    #[derive(serde::Deserialize)]
    struct PidsFile {
        version: u32,
        generation: String,
        owner_pid: u32,
        owner_started: u64,
        children: Vec<ChildRecord>,
    }

    let dir = config.join(control::GENERATIONS_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(StandaloneError::BootFailed),
    };

    let mut previous: Vec<(u32, u64)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| StandaloneError::BootFailed)?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == exclude_generation {
            continue;
        }
        // Provably unstarted: a `.staging-*` tree was never renamed into
        // place, so no child can have been spawned from it. Foreign
        // entries inside the generations root still fail closed.
        if let Some(staging_id) = name.strip_prefix(".staging-") {
            let metadata = std::fs::symlink_metadata(&path).map_err(|_| StandaloneError::BootFailed)?;
            if !control::valid_generation_id(staging_id) || metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(StandaloneError::BootFailed);
            }
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path).map_err(|_| StandaloneError::BootFailed)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(StandaloneError::BootFailed);
        }
        let marker_path = path.join(control::GENERATION_FILE);
        if std::fs::symlink_metadata(&marker_path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            return Err(StandaloneError::BootFailed);
        }
        let marker_text = read_bounded_text(&marker_path, 64 * 1024)?;
        let marker: GenerationRecord = serde_json::from_str(&marker_text).map_err(|_| StandaloneError::BootFailed)?;
        if marker.version != 1 || marker.generation != name {
            return Err(StandaloneError::BootFailed);
        }
        // An owner record naming this very process can only come from a
        // failed earlier boot in the same process (a live peer supervisor
        // would still hold the account lock); its children are still
        // verified below.
        let self_started = process_started(std::process::id());
        if marker.owner_pid != std::process::id() || (marker.owner_started != 0 && marker.owner_started != self_started)
        {
            previous.push((marker.owner_pid, marker.owner_started));
        }

        let pids_path = path.join(control::PIDS_FILE);
        match std::fs::symlink_metadata(&pids_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(StandaloneError::BootFailed);
            }
            Ok(_) => {
                let text = read_bounded_text(&pids_path, 256 * 1024)?;
                let file: PidsFile = serde_json::from_str(&text).map_err(|_| StandaloneError::BootFailed)?;
                const KNOWN_ROLES: [&str; 12] = [
                    "reverb",
                    "http",
                    "queue",
                    "scheduler",
                    "migrate",
                    "standalone:init",
                    "standalone:recover",
                    "queue:restart",
                    "workspace:export",
                    "workspace:import",
                    "workspace:inspect",
                    "workspace:prepare",
                ];
                if file.version != 1
                    || file.generation != name
                    || file.owner_pid != marker.owner_pid
                    || file.owner_started != marker.owner_started
                    || file
                        .children
                        .iter()
                        .any(|child| !KNOWN_ROLES.contains(&child.role.as_str()))
                {
                    return Err(StandaloneError::BootFailed);
                }
                previous.extend(file.children.iter().map(|child| (child.pid, child.started)));
            }
            // Finalized generations always carry ownership records
            // (written before the atomic rename); absence is corruption.
            Err(_) => return Err(StandaloneError::BootFailed),
        }
    }

    let deadline = Instant::now() + timeout;
    loop {
        if previous
            .iter()
            .all(|(pid, started)| process_state(*pid, *started) == ProcessState::Dead)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(StandaloneError::BootFailed);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read_bounded_text(path: &Path, max: usize) -> Result<String, StandaloneError> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| StandaloneError::BootFailed)?
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| StandaloneError::BootFailed)?;
    if bytes.len() > max {
        return Err(StandaloneError::BootFailed);
    }
    String::from_utf8(bytes).map_err(|_| StandaloneError::BootFailed)
}

pub(super) fn process_started(pid: u32) -> u64 {
    process_started_result(pid).ok().flatten().unwrap_or(0)
}

/// `Err(())` means inspection itself failed (distinct from "no such
/// process", which is `Ok(None)`).
fn process_started_result(pid: u32) -> Result<Option<u64>, ()> {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .map_err(|_| ())?;
    Ok(system
        .process(sysinfo::Pid::from(pid as usize))
        .map(|process| process.start_time()))
}

#[cfg(unix)]
fn sigterm(pid: u32) -> bool {
    let Ok(system) = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    ) else {
        return false;
    };
    let Some(process) = system.process(sysinfo::Pid::from(pid as usize)) else {
        return false;
    };
    process.kill_with(sysinfo::Signal::Term).unwrap_or(false)
}

#[cfg(unix)]
fn descendant_pids(root_pid: u32) -> Vec<u32> {
    let Ok(system) = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything().without_tasks()),
    ) else {
        return Vec::new();
    };
    let mut found = std::collections::BTreeSet::new();
    let mut frontier = vec![root_pid];
    while let Some(parent) = frontier.pop() {
        for (pid, process) in system.processes() {
            let child = pid.as_u32();
            if process.parent().map(sysinfo::Pid::as_u32) == Some(parent) && child != root_pid && found.insert(child) {
                frontier.push(child);
            }
        }
    }
    found.into_iter().rev().collect()
}

#[cfg(not(unix))]
fn descendant_pids(_root_pid: u32) -> Vec<u32> {
    Vec::new()
}

#[cfg(windows)]
fn sigterm(_pid: u32) -> bool {
    // Never broadcast console events: `GenerateConsoleCtrlEvent` to a
    // nonzero group id from a process without that console succeeds
    // without delivering anything, and group zero would signal every
    // process on the console. Windows cooperative exit goes through
    // framework channels instead (queue:restart for workers).
    false
}

#[cfg(not(any(unix, windows)))]
fn sigterm(_pid: u32) -> bool {
    false
}

/// True when no process of this executable started at/after
/// `started_after` remains (excluding self and `exclude`). This is the
/// positive evidence that framework descendants of a finished
/// generation have actually exited, not merely been signalled.
fn descendants_gone(started_after: u64, exclude: &[u32]) -> bool {
    // without_tasks: on Linux, everything() also lists every thread as a
    // process entry (same exe, tid as pid), which would count this
    // process's own threads as descendants that never exit.
    let Ok(system) = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything().without_tasks()),
    ) else {
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    system.processes().iter().all(|(pid, process)| {
        let pid = pid.as_u32();
        pid == std::process::id()
            || exclude.contains(&pid)
            || process.start_time() < started_after
            || process
                .exe()
                .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
                != Some(exe.clone())
    })
}

fn await_descendants_gone(started_after: u64, exclude: &[u32], timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if descendants_gone(started_after, exclude) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn clear_inbox(generation_dir: &Path) {
    let _ = std::fs::remove_dir_all(generation_dir.join(control::INBOX_DIR));
}

fn write_private_json(path: &Path, value: &serde_json::Value) -> Result<(), StandaloneError> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| StandaloneError::BootFailed)?;
    bytes.push(b'\n');
    settings::write_private_atomic(path, &bytes).map_err(StandaloneError::Io)
}

/// Atomically publish a generation: complete metadata (generation
/// marker, empty ownership records, inbox) is built in a staging
/// directory and renamed into place, then the active marker flips. A
/// crash before the rename leaves a provably unstarted `.staging-*`
/// tree (no child can have been spawned from it) that later boots
/// ignore instead of rejecting forever.
fn publish_generation(config: &Path, generation: &str) -> Result<PathBuf, StandaloneError> {
    let generation_dir = finalize_generation(config, generation)?;
    activate_generation(config, generation)?;
    Ok(generation_dir)
}

/// Complete generation metadata in staging and rename it into place,
/// WITHOUT flipping the active marker. Boot verifies previous owners
/// against this finalized-but-inactive state first, so a failed
/// verification leaves the previous active marker untouched.
fn finalize_generation(config: &Path, generation: &str) -> Result<PathBuf, StandaloneError> {
    let generations = config.join(control::GENERATIONS_DIR);
    settings::ensure_private_dir(&generations).map_err(StandaloneError::Io)?;
    let staging = generations.join(format!(".staging-{generation}"));
    let final_dir = generations.join(generation);
    if std::fs::symlink_metadata(&staging).is_ok() || std::fs::symlink_metadata(&final_dir).is_ok() {
        return Err(StandaloneError::BootFailed);
    }
    let owner_started = process_started(std::process::id());
    if owner_started == 0 {
        return Err(StandaloneError::BootFailed);
    }
    let build = || -> Result<(), StandaloneError> {
        settings::ensure_private_dir(&staging).map_err(StandaloneError::Io)?;
        settings::ensure_private_dir(&staging.join(control::INBOX_DIR)).map_err(StandaloneError::Io)?;
        write_private_json(
            &staging.join(control::GENERATION_FILE),
            &serde_json::json!({
                "version": 1,
                "generation": generation,
                "owner_pid": std::process::id(),
                "owner_started": owner_started,
            }),
        )?;
        write_pid_records(&staging, generation, &[])
    };
    if let Err(error) = build() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    std::fs::rename(&staging, &final_dir).map_err(StandaloneError::Io)?;
    sync_parent_dir(&generations);
    Ok(final_dir)
}

fn activate_generation(config: &Path, generation: &str) -> Result<(), StandaloneError> {
    write_active_generation(config, generation)
}

#[cfg(unix)]
fn sync_parent_dir(dir: &Path) {
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_dir: &Path) {}

fn write_active_generation(config: &Path, generation: &str) -> Result<(), StandaloneError> {
    settings::write_private_atomic(
        &config.join(control::ACTIVE_GENERATION_FILE),
        format!("{generation}\n").as_bytes(),
    )
    .map_err(StandaloneError::Io)
}

fn clear_active_generation(config: &Path, generation: &str) {
    let path = config.join(control::ACTIVE_GENERATION_FILE);
    if std::fs::read_to_string(&path).is_ok_and(|text| text.trim() == generation) {
        let _ = std::fs::remove_file(path);
    }
}

/// Log a failed restart generation, revoke its active marker, and
/// hand the error back so `run` exits nonzero — a failed restart is
/// never a silent exit 0.
fn valid_transfer_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn restart_failed(
    config: &Path,
    generation: &str,
    logs: &Path,
    secrets: &[String],
    error: StandaloneError,
) -> StandaloneError {
    append_log(
        logs,
        secrets,
        &format!("serving generation restart failed; supervisor exiting: {error}"),
    );
    clear_active_generation(config, generation);
    error
}

pub(super) fn append_log(logs: &Path, secrets: &[String], line: &str) {
    let _ = settings::ensure_private_dir(logs);
    let path = logs.join(LOG_FILE);
    rotate_log(&path);
    let mut redacted = line.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            redacted = redacted.replace(secret.as_str(), "[redacted]");
        }
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(&path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        let _ = writeln!(file, "{redacted}");
    }
}

fn rotate_log(path: &Path) {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    if size <= LOG_ROTATE_BYTES {
        return;
    }
    let numbered = |index: u32| PathBuf::from(format!("{}.{index}", path.display()));
    let _ = std::fs::remove_file(numbered(3));
    let _ = std::fs::rename(numbered(2), numbered(3));
    let _ = std::fs::rename(numbered(1), numbered(2));
    let _ = std::fs::rename(path, numbered(1));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for index in 1..=3 {
            let _ = std::fs::set_permissions(numbered(index), std::fs::Permissions::from_mode(0o600));
        }
    }
}

/// Supervision loop on a background thread: tray-channel actions,
/// inbox messages, child monitoring, and status publication until
/// Quit. The native tray owns the main thread meanwhile.
fn supervise(
    mut supervisor: Supervisor,
    actions: std::sync::mpsc::Receiver<Action>,
    status: std::sync::mpsc::Sender<RuntimeStatus>,
) -> ExitCode {
    let mut failed = false;
    let mut tick: u32 = 0;
    let mut degraded_notified = false;
    loop {
        while let Ok(action) = actions.try_recv() {
            match supervisor.dispatch(action) {
                Ok(()) => {}
                Err(error) => {
                    append_log(
                        &supervisor.paths.logs,
                        &supervisor.secrets,
                        &format!("control action {action:?} failed: {error}"),
                    );
                    // Surface failures beyond the log with generic
                    // attention copy; never a success claim for the
                    // failed action.
                    tray::notify_with(
                        &tray::SystemNotifier,
                        &supervisor.loaded_settings(),
                        tray::NotificationKind::Attention,
                    );
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            break;
        }
        match supervisor.process_pending() {
            Ok(_) => {}
            Err(_) => {
                failed = true;
                break;
            }
        }
        if supervisor.is_draining() {
            match supervisor.poll_drain() {
                Ok(true) => break,
                Ok(false) => {}
                Err(_) => {
                    // Restart-spawn failure: already logged by
                    // `spawn_next_generation`; exit nonzero.
                    failed = true;
                    break;
                }
            }
        } else if supervisor.stopped {
            break;
        } else {
            match supervisor.monitor_children() {
                Ok(degraded) if !degraded.is_empty() && !degraded_notified => {
                    degraded_notified = true;
                    tray::notify_with(
                        &tray::SystemNotifier,
                        &supervisor.loaded_settings(),
                        tray::NotificationKind::Attention,
                    );
                }
                Ok(degraded) => {
                    if degraded.is_empty() {
                        degraded_notified = false;
                    }
                }
                Err(_) => {}
            }
        }
        tick = tick.wrapping_add(1);
        if tick.is_multiple_of(5) {
            supervisor.poll_lock_state();
            supervisor.poll_scan_activity();
        }
        // ~30 s cadence for the file-only background gate; the check
        // itself runs on a side thread and never blocks this loop.
        if tick.is_multiple_of(150) {
            supervisor.poll_update_check();
        }
        supervisor.poll_browser_health();
        // A dropped receiver means the tray went away; supervision and
        // web controls continue headless until Quit.
        let _ = status.send(supervisor.status());
        std::thread::sleep(Duration::from_millis(200));
    }
    if failed {
        return ExitCode::from(1);
    }
    let _ = supervisor.shutdown();
    ExitCode::from(0)
}

/// Only a validated update handoff reaching a real serving generation may
/// confirm installation. An unrelated launch never touches Installed state.
/// Shared by the desktop and foreground server boot paths; Plan 05 replaces
/// the server side with its verified journal handoff.
fn complete_boot_update(supervisor: &mut Supervisor) {
    if supervisor.opts.server.is_some() {
        return;
    }
    if let Some(attempt) = std::env::var_os(super::update_install::UPDATE_ATTEMPT_ENV)
        && let Ok(attempt) = attempt.into_string()
    {
        let state = super::updates::load_state(&supervisor.paths.config);
        if let super::updates::Phase::Installing { install, .. } = &state.phase
            && install.stage.id == attempt
        {
            let install = install.clone();
            if let Err(error) = super::update_install::complete(&supervisor.paths, &install) {
                append_log(
                    &supervisor.paths.logs,
                    &supervisor.secrets,
                    &format!("update completion cleanup incomplete; will retry on next launch: {error}"),
                );
            }
        }
    }
}

/// Foreground server supervision loop: no tray, no status channel, no
/// native notifications or automatic dashboard opening. Process signals
/// and the control inbox share the same tick; a signal cancels pending
/// restarts and drains through the existing role grace deadlines.
#[cfg(target_os = "linux")]
fn supervise_server(mut supervisor: Supervisor, signal: std::sync::Arc<std::sync::atomic::AtomicBool>) -> ExitCode {
    use std::sync::atomic::Ordering;

    let mut failed = false;
    let mut stop_requested = false;
    let mut signal_logged = false;
    let mut tick: u32 = 0;
    loop {
        if signal.load(Ordering::SeqCst) {
            stop_requested = true;
        }
        if stop_requested {
            supervisor.cancel_pending_restart();
            if !signal_logged {
                append_log(
                    &supervisor.paths.logs,
                    &supervisor.secrets,
                    "shutdown signal received; draining",
                );
                signal_logged = true;
            }
            if !supervisor.is_draining() && !supervisor.stopped {
                supervisor.begin_drain();
            }
        }
        match supervisor.process_pending() {
            Ok(_) => {}
            Err(_) => {
                failed = true;
                break;
            }
        }
        if signal.load(Ordering::SeqCst) {
            stop_requested = true;
        }
        if stop_requested {
            // A Restart queued during the drain must not outlive the signal.
            supervisor.cancel_pending_restart();
            if !supervisor.is_draining() && !supervisor.stopped {
                supervisor.begin_drain();
            }
        }
        if supervisor.is_draining() {
            match supervisor.poll_drain() {
                Ok(true) => break,
                Ok(false) => {}
                Err(_) => {
                    if !signal.load(Ordering::SeqCst) {
                        failed = true;
                    }
                    break;
                }
            }
        } else if supervisor.stopped {
            break;
        } else if let Ok(degraded) = supervisor.monitor_children()
            && degraded.contains(&Role::Http)
        {
            failed = true;
            break;
        }
        if tick.is_multiple_of(300) {
            supervisor.poll_transfer_sweep();
        }
        supervisor.poll_transfer_jobs();
        tick = tick.wrapping_add(1);
        if tick.is_multiple_of(5) {
            supervisor.poll_lock_state();
            supervisor.poll_scan_activity();
        }
        if tick.is_multiple_of(150) {
            supervisor.poll_update_check();
        }
        supervisor.poll_browser_health();
        let _ = supervisor.write_status();
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = supervisor.shutdown();
    if failed { ExitCode::from(1) } else { ExitCode::from(0) }
}

/// Foreground standalone server entry point (Linux only): reject a
/// privileged launch before any boot work, register atomic SIGINT/SIGTERM
/// flags before boot, run one generation on the main thread, and exit 0
/// for an intentional signal drain, 1 for startup/runtime failure including
/// a root launch or an already-running server, and 2 for usage or server
/// configuration errors before this entry point.
pub fn run_server(roots: Roots, cfg: ServerConfig) -> ExitCode {
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;

        if process_is_privileged() {
            eprintln!(
                "standalone server startup failed: {}",
                StandaloneError::PrivilegedServer
            );
            return ExitCode::from(1);
        }
        let signal = match server::install_signal_flags() {
            Ok(signal) => signal,
            Err(error) => {
                eprintln!("standalone server startup failed: {error}");
                return ExitCode::from(1);
            }
        };
        if let Some(boot) = super::server_update::try_boot(&roots.config, &cfg)
            && boot
                .and_then(|decision| super::server_update::apply_boot_decision(&roots.config, decision))
                .is_err()
        {
            eprintln!("standalone server startup failed");
            return ExitCode::from(1);
        }
        let opts = SupervisorOpts {
            server: Some(cfg),
            shutdown_signal: Some(signal.clone()),
            ..SupervisorOpts::default()
        };
        let supervisor = match Supervisor::start_inner(roots, Box::new(RealLauncher), Box::new(HandoffOpener), opts) {
            Ok(supervisor) => supervisor,
            Err(StandaloneError::AlreadyRunning) => {
                eprintln!("standalone server is already running");
                return ExitCode::from(1);
            }
            Err(error) => {
                if signal.load(Ordering::SeqCst) {
                    return ExitCode::from(0);
                }
                eprintln!("standalone server startup failed: {error}");
                return ExitCode::from(1);
            }
        };
        if let Err(error) = super::server_update::complete(&supervisor.paths) {
            append_log(
                &supervisor.paths.logs,
                &supervisor.secrets,
                &format!("server update completion cleanup incomplete; will retry on next launch: {error}"),
            );
        }
        supervise_server(supervisor, signal)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (roots, cfg);
        eprintln!("standalone server mode is unavailable");
        ExitCode::from(1)
    }
}

/// Long-running supervisor loop: boot one generation on the main
/// thread, then supervise it on a background thread while the native
/// tray owns the main thread. A second launch never boots anything:
/// it queues Open for the owner and exits.
fn server_config_from_env() -> Result<ServerConfig, StandaloneError> {
    let public = std::env::var_os("CV_SERVER_URL").ok_or(StandaloneError::InvalidServerConfig)?;
    let public = public.to_str().ok_or(StandaloneError::InvalidServerConfig)?;
    let browser = match std::env::var_os("CV_REMOTE_BROWSER_URL") {
        Some(value) => Some(value.to_str().ok_or(StandaloneError::InvalidServerConfig)?.to_owned()),
        None => None,
    };
    let credentials = match std::env::var_os("CV_SERVER_CREDENTIALS") {
        Some(value) => Some(value.to_str().ok_or(StandaloneError::InvalidServerConfig)?.to_owned()),
        None => None,
    };
    let session_lifetime = crate::config::session::session_lifetime_minutes_from_process()
        .map_err(|_| StandaloneError::InvalidServerConfig)?;
    ServerConfig::parse(public, browser.as_deref(), credentials.as_deref())
        .map(|cfg| cfg.with_session_lifetime(session_lifetime))
}

pub fn run() -> ExitCode {
    // Root-cause gate: an unmarked internal/framework invocation
    // (schedule:run, migrate, serve, queue:work, …) must be rejected
    // with generic usage before touching any account directory — never
    // reinterpreted as a launcher boot against ambient roots. Marked
    // child/updater dispatch in main.rs runs before this parser.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let launch = match server::parse(&args) {
        Ok(launch) => launch,
        Err(_) => {
            eprintln!("{}", server::usage());
            return ExitCode::from(2);
        }
    };
    let login_startup = match launch {
        Launch::Desktop { login_startup } => login_startup,
        Launch::Server => {
            let cfg = match server_config_from_env() {
                Ok(cfg) => cfg,
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::from(2);
                }
            };
            let roots = match Roots::discover() {
                Ok(roots) => roots,
                Err(_) => {
                    eprintln!("standalone server startup failed");
                    return ExitCode::from(1);
                }
            };
            return run_server(roots, cfg);
        }
        Launch::RecoverServerUpdate { restore_data } => {
            if process_is_privileged() {
                eprintln!(
                    "standalone server recovery failed: {}",
                    StandaloneError::PrivilegedServer
                );
                return ExitCode::from(1);
            }
            let roots = match Roots::discover() {
                Ok(roots) => roots,
                Err(_) => {
                    eprintln!("standalone server recovery failed");
                    return ExitCode::from(1);
                }
            };
            return super::server_update::run_recovery_cli(roots, restore_data);
        }
        Launch::SetPassword => {
            let roots = match Roots::discover() {
                Ok(roots) => roots,
                Err(_) => {
                    eprintln!("standalone server password setup failed");
                    return ExitCode::from(1);
                }
            };
            return match set_server_password(roots) {
                Ok(()) => {
                    println!("Server owner password saved.");
                    ExitCode::from(0)
                }
                Err(_) => {
                    eprintln!("standalone server password setup failed");
                    ExitCode::from(1)
                }
            };
        }
    };
    let roots = match Roots::discover() {
        Ok(roots) => roots,
        Err(_) => return ExitCode::from(1),
    };

    // Launcher loop: if the owner dies between our lock attempt and the
    // Open delivery, becoming the supervisor ourselves (bounded) beats
    // queueing into a dead generation's inbox.
    let launcher_deadline = Instant::now() + Duration::from_secs(10);
    let supervisor = loop {
        match Supervisor::start(roots.clone()) {
            Ok(supervisor) => break supervisor,
            Err(StandaloneError::AlreadyRunning) => {
                // A quiet login-startup launch against a running
                // instance asks for nothing at all.
                let Some(action) = tray::second_launch_action(login_startup) else {
                    return ExitCode::from(0);
                };
                match Control::new(roots.config.clone()).send_wait(action, Duration::from_secs(2)) {
                    Ok(()) => return ExitCode::from(0),
                    Err(_) => {
                        if Instant::now() >= launcher_deadline {
                            return ExitCode::from(1);
                        }
                    }
                }
            }
            Err(error) => {
                if server::server_root_marked(&roots.config) {
                    eprintln!(
                        "this account is enrolled for standalone server mode; use a separate account or config root"
                    );
                } else {
                    eprintln!("standalone startup failed: {error}");
                }
                return ExitCode::from(1);
            }
        }
    };

    // A moved application refreshes its startup registration path;
    // a manual launch opens the browser unless this is a quiet
    // login-startup launch (auto-open policy lives in the tray
    // module so tests can assert it without a display).
    let mut supervisor = supervisor;
    complete_boot_update(&mut supervisor);
    let loaded = supervisor.loaded_settings();
    // Boot refresh runs under the shared transition lock and re-reads
    // the preference fresh inside it (never the stale snapshot
    // above), so a concurrent browser disable cannot be overwritten
    // back on. A failed refresh is visible (log + generic
    // notification), never silently ignored. Boot continues.
    if let Ok(executable) = std::env::current_exe()
        && let Err(error) = startup::refresh_registration(&supervisor.paths.config, &executable)
    {
        append_log(
            &supervisor.paths.logs,
            &supervisor.secrets,
            &format!("login startup registration refresh failed: {error}"),
        );
        tray::notify_with(&tray::SystemNotifier, &loaded, tray::NotificationKind::Attention);
    }
    if tray::should_auto_open(login_startup, &loaded) {
        let _ = supervisor.dispatch(Action::OpenDashboard);
    }

    let (actions_tx, actions_rx) = std::sync::mpsc::channel::<Action>();
    let (status_tx, status_rx) = std::sync::mpsc::channel::<RuntimeStatus>();
    let handle = std::thread::spawn(move || supervise(supervisor, actions_rx, status_tx));
    let _ = tray::run(actions_tx, status_rx);
    match handle.join() {
        Ok(code) => code,
        Err(_) => ExitCode::from(1),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::standalone::TransferState;
    use crate::standalone::credentials::{CredentialBackend as _, CredentialOps as _, FileBackend};
    use crate::standalone::updates;
    use std::process::Command as ProcCommand;

    /// Boot-using unit tests serialize: descendant-confirmation scans
    /// are same-executable-global, so sibling tests' helper processes
    /// must not overlap a boot under test.
    static UNIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn unit_guard() -> std::sync::MutexGuard<'static, ()> {
        UNIT_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(unix)]
    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    #[cfg(unix)]
    fn write_transfer_script(path: &Path, template: &str, replacements: &[(&str, String)]) {
        use std::os::unix::fs::PermissionsExt as _;
        let mut content = template.to_string();
        for (key, value) in replacements {
            content = content.replace(key, value);
        }
        std::fs::write(path, content).expect("write fixture script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("script mode");
    }

    #[cfg(unix)]
    const EXPORT_FIXTURE_SCRIPT: &str = r#"#!/bin/sh
cat >/dev/null
dest=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--destination" ]; then dest="$arg"; fi
  prev="$arg"
done
printf '%s\n' "$$" >> __LOG__
if [ -e __FAIL__ ]; then exit 3; fi
while [ ! -e __GATE__ ]; do sleep 0.02; done
cp __SOURCE__ "$dest"
"#;

    #[cfg(unix)]
    const INSPECT_FIXTURE_SCRIPT: &str = r#"#!/bin/sh
cat >/dev/null
src=""
res=""
gen=""
owner=""
rev=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--source" ]; then src="$arg"; fi
  if [ "$prev" = "--result" ]; then res="$arg"; fi
  if [ "$prev" = "--generation" ]; then gen="$arg"; fi
  if [ "$prev" = "--owner" ]; then owner="$arg"; fi
  if [ "$prev" = "--revision" ]; then rev="$arg"; fi
  prev="$arg"
done
printf '%s\n' "$$" >> __LOG__
if [ -e __FAIL__ ]; then exit 4; fi
if [ -n "$gen" ]; then
  if [ -e __PREPARE_TEMP__ ]; then
    printf 'partial' > "$(dirname "$CV_STANDALONE_CONFIG_FILE")/.restore-preview.json.tmp-fixture"
  fi
  while [ ! -e __PREPARE_GATE__ ]; do sleep 0.02; done
  printf '{"version":1,"preview_id":"22222222222222222222222222222222","source":"%s","digest":"__DIGEST__","archive_version":3,"summary":{"profiles":0,"pipelines":0,"documents":0,"bytes":__SIZE__},"warnings":[],"created_at":"2026-01-01 00:00:00","uncompressed_size":__UNCOMPRESSED__,"settings_revision":%s,"owner_id":%s,"approved":false}\n' "$src" "$rev" "$owner" > "$(dirname "$CV_STANDALONE_CONFIG_FILE")/restore-preview.json"
  exit 0
fi
while [ ! -e __GATE__ ]; do sleep 0.02; done
if [ -e __MALFORMED__ ]; then printf 'not-json\n' > "$res"; exit 0; fi
if [ -e __WRONG__ ]; then
  printf '{"schema":1,"source":"%s","output":"%s","digest":"0000000000000000000000000000000000000000000000000000000000000000","archive_version":3,"summary":{"profiles":0,"pipelines":0,"documents":0,"bytes":__SIZE__},"warnings":[],"created_at":"2026-01-01 00:00:00","uncompressed_size":__UNCOMPRESSED__}\n' "$src" "$res" > "$res"
  exit 0
fi
printf '{"schema":1,"source":"%s","output":"%s","digest":"__DIGEST__","archive_version":3,"summary":{"profiles":0,"pipelines":0,"documents":0,"bytes":__SIZE__},"warnings":[],"created_at":"2026-01-01 00:00:00","uncompressed_size":__UNCOMPRESSED__}\n' "$src" "$res" > "$res"
"#;

    #[cfg(unix)]
    fn minimal_transfer_archive() -> Vec<u8> {
        use sha2::{Digest as _, Sha256};
        use std::io::{Cursor, Write as _};
        let records = serde_json::to_vec(&serde_json::json!({
            "contact": { "name": null, "email": null, "phone": null, "onboarding_step": "complete" },
            "preferences": null,
            "profiles": [],
            "cover_letters": [],
            "pipelines": [],
            "scans": [],
            "scan_runs": [],
            "sources": [],
            "source_settings": [],
            "assistant_messages": [],
            "apply_runs": [],
            "knowledge": {
                "topics": [],
                "aliases": [],
                "relations": [],
                "extractions": [],
                "links": [],
                "chapters": [],
                "categories": [{ "id": 7, "name": "Other", "source_label": null }],
                "fallback_category_id": 7
            }
        }))
        .expect("records");
        let hash: String = Sha256::digest(&records)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let manifest = serde_json::to_vec(&serde_json::json!({
            "format": "cv.workspace",
            "version": 3,
            "app_version": "0.1.17",
            "created_at": "2026-01-01 00:00:00",
            "counts": {
                "profiles": 0, "cover_letters": 0, "pipelines": 0, "scans": 0, "scan_runs": 0,
                "sources": 0, "source_settings": 0, "assistant_messages": 0, "apply_runs": 0,
                "documents": 0,
                "knowledge": {
                    "topics": 0, "aliases": 0, "relations": 0, "extractions": 0,
                    "links": 0, "chapters": 0, "categories": 1
                }
            },
            "uncompressed_size": records.len(),
            "members": [{"name": "records.json", "sha256": hash, "bytes": records.len()}]
        }))
        .expect("manifest");
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(&manifest).unwrap();
            zip.start_file("records.json", options).unwrap();
            zip.write_all(&records).unwrap();
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[cfg(unix)]
    fn seed_transfer_session(paths: &Paths, audience: &str) -> i64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        let db = rusqlite::Connection::open(&paths.database).expect("db");
        db.execute(
            "INSERT INTO sessions (id, user_id, last_activity, payload) VALUES ('transfer', 1, ?1, ?2)",
            rusqlite::params![
                now,
                serde_json::json!({
                    "local_session_epoch": 0,
                    "local_realtime_audience": audience,
                })
                .to_string()
            ],
        )
        .expect("session");
        now
    }

    #[cfg(unix)]
    #[track_caller]
    fn boot_transfer_supervisor(roots: &Roots, script: &Path) -> Supervisor {
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.executable = Some(script.to_path_buf());
        opts.display = Some(None);
        start_fake_opts(roots.clone(), FakeLauncher::new(), opts).expect("server fake boot")
    }

    #[cfg(unix)]
    fn wait_transfer_state(
        supervisor: &mut Supervisor,
        store: &crate::standalone::transfer::TransferStore,
        id: &str,
        wanted: &[crate::standalone::transfer::TransferState],
    ) -> crate::standalone::transfer::TransferView {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            supervisor.poll_transfer_jobs();
            let view = store.view(id).expect("transfer view");
            if wanted.contains(&view.state) {
                return view;
            }
            assert!(
                Instant::now() < deadline,
                "transfer did not reach {wanted:?}; last {view:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn log_lines(path: &Path) -> usize {
        std::fs::read_to_string(path)
            .map(|text| text.lines().filter(|line| !line.trim().is_empty()).count())
            .unwrap_or(0)
    }

    #[cfg(unix)]
    #[test]
    fn server_export_helper_is_tracked_nonblocking_and_restarts_after_shutdown() {
        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        let audience = "a".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let source_archive = dir.path().join("export-archive.zip");
        std::fs::write(&source_archive, &archive).expect("archive source");
        let log = dir.path().join("export-run.log");
        let gate = dir.path().join("export.gate");
        let fail = dir.path().join("export.fail");
        let script = dir.path().join("export-fixture.sh");
        write_transfer_script(
            &script,
            EXPORT_FIXTURE_SCRIPT,
            &[
                ("__LOG__", shell_quote(&log)),
                ("__FAIL__", shell_quote(&fail)),
                ("__GATE__", shell_quote(&gate)),
                ("__SOURCE__", shell_quote(&source_archive)),
            ],
        );
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_export(1, &audience, 0, revision, true)
            .expect("begin export");
        supervisor.poll_transfer_jobs();
        assert!(
            (0..200).any(|_| {
                if log_lines(&log) == 1 {
                    true
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                    false
                }
            }),
            "helper starts"
        );
        assert_eq!(store.view(&view.id).unwrap().state, TransferState::Preparing);
        let slot = store.slot_paths(&view.id).unwrap();
        assert!(!slot.export_zip.exists(), "partial export is not ready");
        assert!(
            store
                .open_ready_export_for_download(&view.id, 1, &audience, 0, revision)
                .is_err()
        );
        for _ in 0..5 {
            supervisor.poll_transfer_jobs();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(log_lines(&log), 1, "only one helper runs at a time");

        // The supervisor tick remains responsive while the helper is blocked.
        let started = Instant::now();
        let _ = supervisor.status();
        Control::new(paths.config.clone())
            .send(Action::Retry)
            .expect("queue control");
        assert!(
            supervisor
                .process_pending()
                .expect("process control")
                .contains(&Action::Retry)
        );
        assert!(started.elapsed() < Duration::from_secs(2), "tick not blocked");

        std::fs::write(&gate, b"go").expect("release gate");
        let deadline = Instant::now() + Duration::from_secs(10);
        while store.view(&view.id).unwrap().state != TransferState::Ready {
            assert!(Instant::now() < deadline, "export completes");
            supervisor.poll_transfer_jobs();
            std::thread::sleep(Duration::from_millis(20));
        }
        let ready = store.view(&view.id).unwrap();
        assert_eq!(ready.size, archive.len() as u64);
        assert_eq!(std::fs::read(&slot.export_zip).unwrap(), archive);
        assert!(crate::standalone::restore::inspect(&slot.export_zip).is_ok());
        let snapshots = std::fs::read_dir(&paths.backups)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("export-source"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(snapshots, 0, "snapshot temp cleaned after helper exit");
        store.remove_ready(&view.id).expect("remove ready");
        supervisor.shutdown().expect("shutdown");
        drop(supervisor);

        // A helper killed by shutdown leaves the slot retryable; the restarted
        // supervisor retries exactly once, after the old helper has exited.
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let retry = store
            .begin_export(1, &audience, 0, revision, true)
            .expect("begin retry export");
        supervisor.poll_transfer_jobs();
        let started = Instant::now();
        while log_lines(&log) < 2 {
            assert!(Instant::now() < started + Duration::from_secs(5), "retry helper starts");
            std::thread::sleep(Duration::from_millis(10));
        }
        let old_pid: u32 = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .and_then(|line| line.trim().parse().ok())
            .expect("helper pid");
        assert!(pid_alive(old_pid));
        assert_eq!(store.view(&retry.id).unwrap().state, TransferState::Preparing);
        assert!(!store.slot_paths(&retry.id).unwrap().export_zip.exists());
        supervisor.shutdown().expect("shutdown");
        assert!(poll_dead(&[old_pid]), "owned helper exits on shutdown");
        drop(supervisor);

        std::fs::write(&gate, b"go").expect("release retry gate");
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let deadline = Instant::now() + Duration::from_secs(10);
        while store.view(&retry.id).unwrap().state != TransferState::Ready {
            assert!(Instant::now() < deadline, "retried helper completes without duplicate");
            supervisor.poll_transfer_jobs();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(log_lines(&log), 3, "killed helper + one restarted helper");
        assert!(crate::standalone::restore::inspect(&store.slot_paths(&retry.id).unwrap().export_zip).is_ok());
        store.remove_ready(&retry.id).expect("cleanup retry ready");

        // Deadline expiry kills only the owned helper and records a static key.
        std::fs::remove_file(&gate).unwrap();
        let revision = supervisor.loaded_settings().revision;
        let timed_out = store
            .begin_export(1, &audience, 0, revision, true)
            .expect("begin timeout export");
        supervisor.poll_transfer_jobs();
        let deadline = Instant::now() + Duration::from_secs(5);
        while log_lines(&log) < 4 {
            assert!(Instant::now() < deadline, "timeout helper starts");
            std::thread::sleep(Duration::from_millis(10));
        }
        let timeout_pid: u32 = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .and_then(|line| line.trim().parse().ok())
            .unwrap();
        supervisor.transfer_deadline = Some(Instant::now() - Duration::from_secs(1));
        supervisor.poll_transfer_jobs();
        let failed = store.view(&timed_out.id).expect("timeout view");
        assert_eq!(failed.state, TransferState::Failed);
        assert_eq!(failed.error.as_deref(), Some("export_timeout"));
        assert!(poll_dead(&[timeout_pid]), "timed out helper killed and reaped");
        assert!(!store.slot_paths(&timed_out.id).unwrap().export_zip.exists());
        let snapshots = std::fs::read_dir(&paths.backups)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("export-source"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(snapshots, 0, "timeout snapshot cleaned after helper exit");
        supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_inspect_helper_marks_ready_and_rejects_bad_sessions_results_and_cancel() {
        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(&paths.backups).expect("backups dir");
        let audience = "b".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let archive_path = dir.path().join("upload-source.zip");
        std::fs::write(&archive_path, &archive).expect("archive");
        let preview = crate::standalone::restore::inspect(&archive_path).expect("inspect fixture");
        let log = dir.path().join("inspect-run.log");
        let gate = dir.path().join("inspect.gate");
        let prepare_gate = dir.path().join("prepare.gate");
        let prepare_temp = dir.path().join("inspect.prepare-temp");
        let fail = dir.path().join("inspect.fail");
        let malformed = dir.path().join("inspect.malformed");
        let wrong = dir.path().join("inspect.wrong");
        let script = dir.path().join("inspect-fixture.sh");
        let replacements = vec![
            ("__LOG__", shell_quote(&log)),
            ("__FAIL__", shell_quote(&fail)),
            ("__GATE__", shell_quote(&gate)),
            ("__PREPARE_GATE__", shell_quote(&prepare_gate)),
            ("__PREPARE_TEMP__", shell_quote(&prepare_temp)),
            ("__MALFORMED__", shell_quote(&malformed)),
            ("__WRONG__", shell_quote(&wrong)),
            ("__DIGEST__", preview.digest.clone()),
            ("__SIZE__", archive.len().to_string()),
            ("__UNCOMPRESSED__", preview.uncompressed_size.to_string()),
        ];
        write_transfer_script(&script, INSPECT_FIXTURE_SCRIPT, &replacements);
        std::fs::write(&gate, b"go").expect("gate open");
        std::fs::write(&prepare_gate, b"go").expect("prepare gate open");
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let archive_config = supervisor.archive_helper_config();
        let archive_env = env_of(&archive_config);
        assert_eq!(archive_env["DATABASE_URL"], "sqlite::memory:");
        assert_eq!(archive_env["DB_CONNECTION"], "sqlite");
        assert!(!archive_env.contains_key("STANDALONE_DATABASE_PATH"));
        assert!(!archive_env.contains_key("STANDALONE_SERVER"));
        assert!(!archive_env.contains_key("SESSION_COOKIE"));
        assert!(!archive_env.contains_key("REVERB_APP_SECRET"));
        let live_database = paths.database.to_string_lossy().into_owned();
        assert!(
            archive_config
                .overrides
                .iter()
                .all(|(_, value)| !value.contains(&live_database)),
            "archive helper config leaked live database path"
        );
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        assert_eq!(
            store.append(&view.id, 0, &archive).unwrap().state,
            TransferState::Inspecting
        );
        let ready = wait_transfer_state(
            &mut supervisor,
            &store,
            &view.id,
            &[TransferState::Ready, TransferState::Failed],
        );
        assert_eq!(ready.state, TransferState::Ready, "ready view: {ready:?}");
        assert_eq!(ready.error, None);
        let pending = crate::standalone::restore::load_pending(&supervisor.generation_dir)
            .expect("load pending")
            .expect("pending preview");
        assert_eq!(pending.digest, preview.digest);
        assert_eq!(pending.summary, preview.summary);
        assert_eq!(pending.owner_id, 1);
        let result_path = store.slot_paths(&view.id).unwrap().preview_json;
        let result = crate::standalone::restore::InspectionResult::load(
            &result_path,
            &store.slot_paths(&view.id).unwrap().upload_zip,
            &result_path,
        )
        .expect("advisory result schema");
        assert_eq!(result.digest, preview.digest);
        store.remove_ready(&view.id).expect("cleanup ready");
        let _ = crate::standalone::restore::clear_pending(&supervisor.generation_dir);

        // Malformed advisory result marks Failed without paths or pending preview.
        std::fs::write(&malformed, b"1").expect("malformed marker");
        let bad = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&bad.id, 0, &archive).unwrap();
        let failed = wait_transfer_state(
            &mut supervisor,
            &store,
            &bad.id,
            &[TransferState::Ready, TransferState::Failed],
        );
        assert_eq!(failed.state, TransferState::Failed);
        assert_eq!(failed.error.as_deref(), Some("preview_invalid"));
        let view_text = serde_json::to_string(&failed).unwrap();
        assert!(!view_text.contains(&paths.config.to_string_lossy().into_owned()));
        assert!(!view_text.contains("preview.json"));
        assert!(
            crate::standalone::restore::load_pending(&supervisor.generation_dir)
                .unwrap()
                .is_none()
        );
        let bad_slot = store.slot_paths(&bad.id).unwrap();
        assert!(bad_slot.upload_zip.is_file(), "unresolved input kept for cleanup");
        store.remove_ready(&bad.id).expect("cleanup failed");
        std::fs::remove_file(&malformed).unwrap();

        // Advisory result whose digest differs from the actual slot source
        // never becomes Ready and leaves no pending preview.
        std::fs::write(&wrong, b"1").expect("wrong digest marker");
        let mismatch = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&mismatch.id, 0, &archive).unwrap();
        let failed = wait_transfer_state(
            &mut supervisor,
            &store,
            &mismatch.id,
            &[TransferState::Ready, TransferState::Failed],
        );
        assert_eq!(failed.state, TransferState::Failed);
        assert_eq!(failed.error.as_deref(), Some("preview_mismatch"));
        assert!(
            crate::standalone::restore::load_pending(&supervisor.generation_dir)
                .unwrap()
                .is_none()
        );
        assert!(store.slot_paths(&mismatch.id).unwrap().upload_zip.is_file());
        store.remove_ready(&mismatch.id).expect("cleanup mismatch");
        std::fs::remove_file(&wrong).unwrap();

        // Non-zero helper exit is visible with a static error key.
        std::fs::write(&fail, b"1").expect("fail marker");
        let failed_job = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&failed_job.id, 0, &archive).unwrap();
        let failed = wait_transfer_state(
            &mut supervisor,
            &store,
            &failed_job.id,
            &[TransferState::Ready, TransferState::Failed],
        );
        assert_eq!(failed.state, TransferState::Failed);
        assert_eq!(failed.error.as_deref(), Some("inspection_failed"));
        assert!(store.slot_paths(&failed_job.id).unwrap().upload_zip.is_file());
        store.remove_ready(&failed_job.id).expect("cleanup failed");
        std::fs::remove_file(&fail).unwrap();

        // Changed settings revision is rechecked after the helper exits.
        std::fs::remove_file(&gate).unwrap();
        let changed = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&changed.id, 0, &archive).unwrap();
        supervisor.poll_transfer_jobs();
        let deadline = Instant::now() + Duration::from_secs(5);
        while log_lines(&log) < 7 {
            assert!(Instant::now() < deadline, "changed-revision helper starts");
            std::thread::sleep(Duration::from_millis(10));
            supervisor.poll_transfer_jobs();
        }
        let settings = Settings::load(&paths.config).unwrap_or_default();
        let old_revision = settings.revision;
        settings
            .write(&paths.config, old_revision)
            .expect("bump settings revision");
        assert_ne!(Settings::load(&paths.config).unwrap().revision, old_revision);
        std::fs::write(&gate, b"go").unwrap();
        let failed = wait_transfer_state(
            &mut supervisor,
            &store,
            &changed.id,
            &[TransferState::Ready, TransferState::Failed],
        );
        assert_eq!(failed.state, TransferState::Failed);
        assert_eq!(failed.error.as_deref(), Some("revision_conflict"));
        assert!(
            crate::standalone::restore::load_pending(&supervisor.generation_dir)
                .unwrap()
                .is_none()
        );
        store.remove_ready(&changed.id).expect("cleanup failed");

        // Cancel kills only the owned helper after it exits and keeps input.
        std::fs::remove_file(&gate).unwrap();
        let revision = supervisor.loaded_settings().revision;
        let cancelled = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&cancelled.id, 0, &archive).unwrap();
        supervisor.poll_transfer_jobs();
        let deadline = Instant::now() + Duration::from_secs(5);
        while log_lines(&log) < 8 {
            assert!(Instant::now() < deadline, "cancel helper starts");
            std::thread::sleep(Duration::from_millis(10));
        }
        let child_pid: u32 = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .and_then(|line| line.trim().parse().ok())
            .unwrap();
        assert!(pid_alive(child_pid));
        store.request_cancel(&cancelled.id).expect("request cancel");
        supervisor.poll_transfer_jobs();
        let view = store.view(&cancelled.id).expect("cancelled view");
        assert_eq!(view.state, TransferState::Cancelled);
        let slot = store.slot_paths(&cancelled.id).unwrap();
        assert!(slot.upload_zip.is_file(), "unresolved input kept until DELETE");
        assert!(!slot.preview_json.exists());
        assert!(poll_dead(&[child_pid]), "owned helper killed and reaped");
        store.remove_ready(&cancelled.id).expect("cleanup cancelled");

        // Shutdown during inspection terminates the owned helper, preserves
        // the complete input, and a restarted supervisor re-runs inspection
        // exactly once to Ready.
        let _ = std::fs::remove_file(&gate);
        let revision = supervisor.loaded_settings().revision;
        let restarted = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .expect("begin inspect for restart");
        store.append(&restarted.id, 0, &archive).unwrap();
        supervisor.poll_transfer_jobs();
        let deadline = Instant::now() + Duration::from_secs(5);
        while log_lines(&log) < 9 {
            assert!(Instant::now() < deadline, "pre-shutdown inspect starts");
            std::thread::sleep(Duration::from_millis(10));
        }
        let helper_pid: u32 = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .and_then(|line| line.trim().parse().ok())
            .unwrap();
        supervisor.shutdown().expect("shutdown");
        assert!(poll_dead(&[helper_pid]), "owned inspect helper exits on shutdown");
        let preserved = store.view(&restarted.id).expect("preserved view");
        assert_eq!(preserved.state, TransferState::Inspecting);
        let preserved_slot = store.slot_paths(&restarted.id).unwrap();
        assert!(preserved_slot.upload_zip.is_file());
        assert!(!preserved_slot.preview_json.exists());
        let _ = crate::standalone::restore::clear_pending(&supervisor.generation_dir);
        drop(supervisor);

        std::fs::write(&gate, b"go").unwrap();
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            supervisor.poll_transfer_jobs();
            let view = store.view(&restarted.id).unwrap();
            if view.state == TransferState::Ready {
                break;
            }
            assert!(Instant::now() < deadline, "restarted inspection completes: {view:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(log_lines(&log), 11, "restarted inspection + prepare run once more");
        let pending = crate::standalone::restore::load_pending(&supervisor.generation_dir)
            .expect("load pending")
            .expect("pending after restart");
        assert_eq!(pending.digest, preview.digest);
        supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_inspect_rechecks_binding_after_prepare_helper() {
        let _guard = unit_guard();
        for case in ["settings", "epoch", "session"] {
            let (dir, roots) = temp_roots();
            let _ = prepare_server_owner(&roots);
            let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
            std::fs::create_dir_all(&paths.backups).expect("backups dir");
            let audience = "e".repeat(32);
            seed_transfer_session(&paths, &audience);
            let archive = minimal_transfer_archive();
            let archive_path = dir.path().join("upload-source.zip");
            std::fs::write(&archive_path, &archive).expect("archive");
            let preview = crate::standalone::restore::inspect(&archive_path).expect("inspect fixture");
            let log = dir.path().join("inspect-run.log");
            let gate = dir.path().join("inspect.gate");
            let prepare_gate = dir.path().join("prepare.gate");
            let prepare_temp = dir.path().join("inspect.prepare-temp");
            let fail = dir.path().join("inspect.fail");
            let malformed = dir.path().join("inspect.malformed");
            let wrong = dir.path().join("inspect.wrong");
            let script = dir.path().join("inspect-fixture.sh");
            let replacements = vec![
                ("__LOG__", shell_quote(&log)),
                ("__FAIL__", shell_quote(&fail)),
                ("__GATE__", shell_quote(&gate)),
                ("__PREPARE_GATE__", shell_quote(&prepare_gate)),
                ("__PREPARE_TEMP__", shell_quote(&prepare_temp)),
                ("__MALFORMED__", shell_quote(&malformed)),
                ("__WRONG__", shell_quote(&wrong)),
                ("__DIGEST__", preview.digest.clone()),
                ("__SIZE__", archive.len().to_string()),
                ("__UNCOMPRESSED__", preview.uncompressed_size.to_string()),
            ];
            write_transfer_script(&script, INSPECT_FIXTURE_SCRIPT, &replacements);
            std::fs::write(&gate, b"go").expect("gate open");
            let mut supervisor = boot_transfer_supervisor(&roots, &script);
            let revision = supervisor.loaded_settings().revision;
            let store =
                crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
            let view = store
                .begin_import(1, &audience, 0, revision, archive.len() as u64)
                .unwrap();
            store.append(&view.id, 0, &archive).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while log_lines(&log) < 2 {
                supervisor.poll_transfer_jobs();
                assert!(Instant::now() < deadline, "{case}: prepare helper starts");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(store.view(&view.id).unwrap().state, TransferState::Inspecting);
            assert!(
                crate::standalone::restore::load_pending(&supervisor.generation_dir)
                    .unwrap()
                    .is_none()
            );
            match case {
                "settings" => {
                    let settings = Settings::load(&paths.config).unwrap_or_default();
                    let old = settings.revision;
                    settings.write(&paths.config, old).expect("bump revision");
                }
                "epoch" => {
                    let db = rusqlite::Connection::open(&paths.database).expect("db");
                    db.execute(
                        "UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1",
                        [],
                    )
                    .expect("bump epoch");
                }
                "session" => {
                    let db = rusqlite::Connection::open(&paths.database).expect("db");
                    db.execute("DELETE FROM sessions", []).expect("drop session");
                }
                _ => unreachable!(),
            }
            std::fs::write(&prepare_gate, b"go").expect("release prepare helper");
            let failed = wait_transfer_state(
                &mut supervisor,
                &store,
                &view.id,
                &[TransferState::Ready, TransferState::Failed],
            );
            assert_eq!(failed.state, TransferState::Failed, "{case}: {failed:?}");
            let expected = if case == "settings" {
                "revision_conflict"
            } else {
                "session_invalid"
            };
            assert_eq!(failed.error.as_deref(), Some(expected), "{case}");
            assert!(
                crate::standalone::restore::load_pending(&supervisor.generation_dir)
                    .unwrap()
                    .is_none(),
                "{case}: pending preview cleared"
            );
            let slot = store.slot_paths(&view.id).unwrap();
            assert!(!slot.preview_json.exists(), "{case}: advisory output removed");
            assert!(slot.upload_zip.is_file(), "{case}: input preserved");
            store.remove_ready(&view.id).expect("cleanup failed");
            supervisor.shutdown().expect("shutdown");
        }
    }

    #[cfg(unix)]
    #[test]
    fn server_prepare_helper_cancel_clears_pending_preview() {
        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(&paths.backups).expect("backups dir");
        let audience = "c".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let archive_path = dir.path().join("upload-source.zip");
        std::fs::write(&archive_path, &archive).expect("archive");
        let preview = crate::standalone::restore::inspect(&archive_path).expect("inspect fixture");
        let log = dir.path().join("inspect-run.log");
        let gate = dir.path().join("inspect.gate");
        let prepare_gate = dir.path().join("prepare.gate");
        let prepare_temp = dir.path().join("inspect.prepare-temp");
        let fail = dir.path().join("inspect.fail");
        let malformed = dir.path().join("inspect.malformed");
        let wrong = dir.path().join("inspect.wrong");
        let script = dir.path().join("inspect-fixture.sh");
        let replacements = vec![
            ("__LOG__", shell_quote(&log)),
            ("__FAIL__", shell_quote(&fail)),
            ("__GATE__", shell_quote(&gate)),
            ("__PREPARE_GATE__", shell_quote(&prepare_gate)),
            ("__PREPARE_TEMP__", shell_quote(&prepare_temp)),
            ("__MALFORMED__", shell_quote(&malformed)),
            ("__WRONG__", shell_quote(&wrong)),
            ("__DIGEST__", preview.digest.clone()),
            ("__SIZE__", archive.len().to_string()),
            ("__UNCOMPRESSED__", preview.uncompressed_size.to_string()),
        ];
        write_transfer_script(&script, INSPECT_FIXTURE_SCRIPT, &replacements);
        std::fs::write(&gate, b"go").expect("gate open");
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let orphan_temp = supervisor.generation_dir.join(".restore-preview.json.tmp-orphan");
        let unrelated = supervisor.generation_dir.join("unrelated.txt");
        std::fs::write(&orphan_temp, b"partial").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();
        supervisor.poll_transfer_jobs();
        assert!(!orphan_temp.exists(), "boot sweep cleans known pending temp siblings");
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep");
        std::fs::write(&prepare_temp, b"1").expect("prepare temp marker");
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&view.id, 0, &archive).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while log_lines(&log) < 2 {
            supervisor.poll_transfer_jobs();
            assert!(Instant::now() < deadline, "prepare helper starts");
            std::thread::sleep(Duration::from_millis(10));
        }
        let generation_dir = supervisor.generation_dir.clone();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_dir(&generation_dir)
            .map(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".restore-preview.json.tmp-")
                })
            })
            .unwrap_or(false)
        {
            assert!(Instant::now() < deadline, "killed prepare leaves atomic temp sibling");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid: u32 = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .and_then(|line| line.trim().parse().ok())
            .unwrap();
        assert!(pid_alive(pid));
        store.request_cancel(&view.id).expect("request cancel");
        supervisor.poll_transfer_jobs();
        let view = store.view(&view.id).expect("view");
        assert_eq!(view.state, TransferState::Cancelled);
        assert!(
            crate::standalone::restore::load_pending(&generation_dir)
                .unwrap()
                .is_none()
        );
        assert!(
            !std::fs::read_dir(&generation_dir)
                .map(|entries| {
                    entries.filter_map(Result::ok).any(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".restore-preview.json.tmp-")
                    })
                })
                .unwrap_or(false),
            "prepare cancel removes pending temp siblings"
        );
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep", "unrelated files preserved");
        let slot = store.slot_paths(&view.id).unwrap();
        assert!(!slot.preview_json.exists());
        assert!(slot.upload_zip.is_file());
        assert!(poll_dead(&[pid]), "prepare helper killed and reaped");
        supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_transfer_prepare_uses_total_deadline() {
        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(&paths.backups).expect("backups dir");
        let audience = "d".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let archive_path = dir.path().join("upload-source.zip");
        std::fs::write(&archive_path, &archive).expect("archive");
        let preview = crate::standalone::restore::inspect(&archive_path).expect("inspect fixture");
        let log = dir.path().join("inspect-run.log");
        let gate = dir.path().join("inspect.gate");
        let prepare_gate = dir.path().join("prepare.gate");
        let prepare_temp = dir.path().join("inspect.prepare-temp");
        let fail = dir.path().join("inspect.fail");
        let malformed = dir.path().join("inspect.malformed");
        let wrong = dir.path().join("inspect.wrong");
        let script = dir.path().join("inspect-fixture.sh");
        let replacements = vec![
            ("__LOG__", shell_quote(&log)),
            ("__FAIL__", shell_quote(&fail)),
            ("__GATE__", shell_quote(&gate)),
            ("__PREPARE_GATE__", shell_quote(&prepare_gate)),
            ("__PREPARE_TEMP__", shell_quote(&prepare_temp)),
            ("__MALFORMED__", shell_quote(&malformed)),
            ("__WRONG__", shell_quote(&wrong)),
            ("__DIGEST__", preview.digest.clone()),
            ("__SIZE__", archive.len().to_string()),
            ("__UNCOMPRESSED__", preview.uncompressed_size.to_string()),
        ];
        write_transfer_script(&script, INSPECT_FIXTURE_SCRIPT, &replacements);
        std::fs::write(&gate, b"go").expect("gate open");
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&view.id, 0, &archive).unwrap();
        supervisor.poll_transfer_jobs();
        let total_deadline = Instant::now() + Duration::from_millis(300);
        supervisor.transfer_deadline = Some(total_deadline);
        let deadline = Instant::now() + Duration::from_secs(5);
        while log_lines(&log) < 2 {
            supervisor.poll_transfer_jobs();
            assert!(Instant::now() < deadline, "prepare phase starts");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            supervisor.transfer_deadline,
            Some(total_deadline),
            "inspect->prepare transition must not extend the total deadline"
        );
        assert_eq!(store.view(&view.id).unwrap().state, TransferState::Inspecting);
        let prepare_pid: u32 = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .and_then(|line| line.trim().parse().ok())
            .unwrap();
        while Instant::now() < total_deadline + Duration::from_millis(40) {
            std::thread::sleep(Duration::from_millis(10));
        }
        supervisor.poll_transfer_jobs();
        let failed = store.view(&view.id).expect("view");
        assert_eq!(failed.state, TransferState::Failed);
        assert_eq!(failed.error.as_deref(), Some("inspect_timeout"));
        assert!(poll_dead(&[prepare_pid]), "prepare helper killed at total deadline");
        assert!(
            crate::standalone::restore::load_pending(&supervisor.generation_dir)
                .unwrap()
                .is_none()
        );
        let slot = store.slot_paths(&view.id).unwrap();
        assert!(!slot.preview_json.exists());
        assert!(slot.upload_zip.is_file());
        supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_publish_prepared_import_cleans_pending_when_slot_missing() {
        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(&paths.backups).expect("backups dir");
        let audience = "0".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let archive_path = dir.path().join("upload-source.zip");
        std::fs::write(&archive_path, &archive).expect("archive");
        let preview = crate::standalone::restore::inspect(&archive_path).expect("inspect fixture");
        let log = dir.path().join("inspect-run.log");
        let gate = dir.path().join("inspect.gate");
        let prepare_gate = dir.path().join("prepare.gate");
        let prepare_temp = dir.path().join("inspect.prepare-temp");
        let fail = dir.path().join("inspect.fail");
        let malformed = dir.path().join("inspect.malformed");
        let wrong = dir.path().join("inspect.wrong");
        let script = dir.path().join("inspect-fixture.sh");
        let replacements = vec![
            ("__LOG__", shell_quote(&log)),
            ("__FAIL__", shell_quote(&fail)),
            ("__GATE__", shell_quote(&gate)),
            ("__PREPARE_GATE__", shell_quote(&prepare_gate)),
            ("__PREPARE_TEMP__", shell_quote(&prepare_temp)),
            ("__MALFORMED__", shell_quote(&malformed)),
            ("__WRONG__", shell_quote(&wrong)),
            ("__DIGEST__", preview.digest.clone()),
            ("__SIZE__", archive.len().to_string()),
            ("__UNCOMPRESSED__", preview.uncompressed_size.to_string()),
        ];
        write_transfer_script(&script, INSPECT_FIXTURE_SCRIPT, &replacements);
        std::fs::write(&gate, b"go").expect("gate open");
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let unrelated = supervisor.generation_dir.join("unrelated.txt");
        std::fs::write(&unrelated, b"keep").unwrap();
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .unwrap();
        store.append(&view.id, 0, &archive).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while log_lines(&log) < 2 {
            supervisor.poll_transfer_jobs();
            assert!(
                Instant::now() < deadline,
                "prepare phase starts; log={:?} view={:?}",
                std::fs::read_to_string(&log),
                store.view(&view.id)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let generation_dir = supervisor.generation_dir.clone();
        let pending_path = generation_dir.join("restore-preview.json");
        std::fs::write(&prepare_gate, b"go").expect("release prepare");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pending_path.is_file() {
            assert!(Instant::now() < deadline, "prepare helper writes pending preview");
            std::thread::sleep(Duration::from_millis(5));
        }
        let slot = store.slot_paths(&view.id).unwrap();
        let metadata = slot.dir.join("transfer.json");
        std::fs::remove_file(&metadata).expect("remove transfer metadata");
        supervisor.poll_transfer_jobs();
        assert!(
            !pending_path.exists(),
            "pending preview cleaned when slot binding is gone"
        );
        assert!(
            !slot.preview_json.exists(),
            "advisory preview cleaned when slot binding is gone"
        );
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep");
        supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    fn real_cv_binary() -> PathBuf {
        if let Ok(path) = std::env::var("CARGO_BIN_EXE_cv-rust")
            && Path::new(&path).is_file()
        {
            return PathBuf::from(path);
        }
        if let Ok(executable) = std::env::current_exe() {
            for ancestor in executable.ancestors() {
                let candidate = ancestor.join("cv-rust");
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/cv-rust");
        assert!(
            fallback.is_file(),
            "real cv-rust binary missing; run integration targets before real-child supervisor tests"
        );
        fallback
    }

    #[cfg(unix)]
    fn export_snapshot_artifacts(backups: &Path) -> Vec<String> {
        std::fs::read_dir(backups)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| {
                        name.starts_with("export-")
                            || name.starts_with(".export-")
                            || name.contains("export-snapshot")
                            || name.contains("export-source")
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(unix)]
    fn slot_export_temp_artifacts(slot: &Path) -> Vec<String> {
        std::fs::read_dir(slot)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| {
                        name.starts_with(".cv-workspace-export-") || name == "export.zip.tmp" || name == "export.zip"
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(unix)]
    fn seed_real_server_workspace(roots: &Roots) -> (Paths, u64, i64, String, u64) {
        Settings {
            open_browser_on_launch: false,
            ..Settings::default()
        }
        .write(&roots.config, 0)
        .expect("fixture settings");
        let paths = Paths::resolve(roots, &Settings::default()).expect("paths");
        let runtime = assets::prepare(&paths.data).expect("runtime assets");
        let (_, secrets) = settings::ensure_installation(&paths.config).expect("installation");
        let child = ChildConfig {
            executable: real_cv_binary(),
            runtime,
            config_file: paths.data.join("runtime/real-workspace-init.json"),
            overrides: vec![("APP_KEY".to_owned(), secrets.app_key.clone())],
        };
        database::initialize(&paths, &child).expect("initialize real workspace");
        let db = rusqlite::Connection::open(&paths.database).expect("db");
        db.execute(
            "UPDATE users SET role = 'admin', password = ?1 WHERE id = (SELECT user_id FROM local_workspaces WHERE id = 1)",
            ["$2y$10$92IXUNpkjO0rOQ5byMi.Ye4oKoEa3Ro9llC/.og/at2.uheWG/igi"],
        )
        .expect("owner hash");
        db.execute(
            "UPDATE local_workspaces SET password_enabled = 1, session_epoch = 1 WHERE id = 1",
            [],
        )
        .expect("owner protection");
        let owner_id: i64 = db
            .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
                row.get(0)
            })
            .expect("owner id");
        let epoch: i64 = db
            .query_row("SELECT session_epoch FROM local_workspaces WHERE id = 1", [], |row| {
                row.get(0)
            })
            .expect("epoch");
        let audience = "f".repeat(32);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default();
        db.execute(
            "INSERT INTO sessions (id, user_id, ip_address, user_agent, payload, last_activity) VALUES ('real-export', ?1, '127.0.0.1', 'test', ?2, ?3)",
            rusqlite::params![
                owner_id,
                serde_json::json!({
                    "local_session_epoch": epoch,
                    "local_realtime_audience": audience,
                })
                .to_string(),
                now
            ],
        )
        .expect("session");
        drop(db);
        let installation_id = settings::installation_id(&paths.config).expect("installation id");
        server::write_owner(&paths.config, &installation_id).expect("server owner marker");
        std::fs::create_dir_all(&paths.documents).expect("documents dir");
        let mut bytes = vec![0u8; 12 * 1024 * 1024];
        let mut state = 0x9e37_79b9_u32;
        for chunk in bytes.chunks_mut(4) {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            chunk.copy_from_slice(&state.to_le_bytes());
        }
        std::fs::write(paths.documents.join("large.bin"), &bytes).expect("large document fixture");
        let revision = Settings::load(&paths.config).expect("settings").revision;
        (
            paths,
            u64::try_from(owner_id).expect("owner"),
            epoch,
            audience,
            revision,
        )
    }

    #[cfg(unix)]
    struct ServerRestoreHarness {
        _dir: tempfile::TempDir,
        roots: Roots,
        paths: Paths,
        epoch: i64,
        old_account: String,
        archive: Vec<u8>,
        view_id: String,
        supervisor: Supervisor,
        shared: std::sync::Arc<std::sync::Mutex<FakeShared>>,
    }

    #[cfg(unix)]
    fn boot_server_restore_harness(fail_http_remaining: usize) -> ServerRestoreHarness {
        let (dir, roots) = temp_roots();
        let (paths, owner_id, epoch, audience, _revision) = seed_real_server_workspace(&roots);
        let installation_id = settings::installation_id(&paths.config).expect("installation id");
        let old_account = credentials::account_for(
            &installation_id,
            crate::config::services::AiProvider::Anthropic,
            "https://old-endpoint.example/v1",
            "old-dest-ref-canary",
        );
        let mut prefs = Settings::load(&paths.config).unwrap_or_default();
        prefs.scheduled_scans = true;
        prefs.ai = Some(settings::AiPreferences {
            provider: crate::config::services::AiProvider::Anthropic,
            model: "old-model".to_string(),
            endpoint: Some("https://old-endpoint.example/v1".to_string()),
            effort: None,
            session_id: Some("old-session".to_string()),
            evaluation_timeout_seconds: 300,
            credential_ref: Some("old-dest-ref-canary".to_string()),
        });
        prefs.write(&paths.config, prefs.revision).expect("old settings");
        let file_backend = FileBackend::new(paths.config.join("credentials")).expect("file backend");
        file_backend
            .set(&old_account, "old-dest-secret-canary")
            .expect("old credential");
        let archive = minimal_transfer_archive();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.executable = Some(real_cv_binary());
        opts.display = Some(None);
        let supervisor = start_fake_opts(roots.clone(), launcher, opts).expect("server fake boot");
        shared.lock().expect("fake lock").fail_http_remaining = fail_http_remaining;
        let revision = supervisor.loaded_settings().revision;
        let store = crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation)
            .expect("transfer store");
        let view = store
            .begin_import(owner_id, &audience, epoch, revision, archive.len() as u64)
            .expect("begin restore import");
        let view = store.append(&view.id, 0, &archive).expect("upload archive");
        let slot = store.slot_paths(&view.id).expect("slot paths");
        crate::standalone::restore::prepare_pending(&supervisor.generation_dir, &slot.upload_zip, owner_id, revision)
            .expect("prepare pending");
        store.complete_import(&view.id).expect("ready import");
        store
            .claim_ready_import_for(&view.id, owner_id, &audience, epoch, revision, &slot.upload_zip)
            .expect("claim import");
        ServerRestoreHarness {
            _dir: dir,
            roots,
            paths,
            epoch,
            old_account,
            archive,
            view_id: view.id,
            supervisor,
            shared,
        }
    }

    #[cfg(unix)]
    #[test]
    fn server_restore_waits_for_apply_admission_and_commits_after_admission() {
        let _guard = unit_guard();
        let mut harness = boot_server_restore_harness(0);
        let old_generation = harness.supervisor.generation.clone();
        let gate_path = harness.paths.data.join("apply/admission.lock");
        let gate = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&gate_path)
            .expect("admission gate");
        gate.lock().expect("hold admission");
        Control::new(harness.paths.config.clone())
            .send(Action::ConfirmRestore)
            .expect("queue restore confirmation");
        harness.supervisor.process_pending().expect("dispatch confirm");
        assert!(harness.supervisor.pending_restore && harness.supervisor.is_draining());
        for _ in 0..20 {
            let _ = harness.supervisor.poll_drain().expect("bounded blocked drain");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(harness.supervisor.is_draining(), "restore waits for Apply admission");
        assert_eq!(harness.supervisor.generation, old_generation);
        let store =
            crate::standalone::transfer::TransferStore::new(&harness.paths.config, &harness.supervisor.generation)
                .expect("store");
        assert_eq!(
            store.view(&harness.view_id).expect("view").state,
            TransferState::Restoring
        );
        assert!(!crate::standalone::restore::journal_present(&harness.paths.config));
        assert!(
            FileBackend::new(harness.paths.config.join("credentials"))
                .expect("backend")
                .get(&harness.old_account)
                .expect("credential read")
                .is_some(),
            "credential untouched before admission"
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&harness.paths.config).expect("cleanup record"),
            None,
            "cutover has not started while admission is held"
        );
        drop(gate);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let stopped = harness.supervisor.poll_drain().expect("restore drain");
            if !harness.supervisor.is_draining() && !harness.supervisor.pending_restart {
                break;
            }
            assert!(Instant::now() < deadline, "restore completes after admission opens");
            let _ = stopped;
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_ne!(harness.supervisor.generation, old_generation);
        let new_store =
            crate::standalone::transfer::TransferStore::new(&harness.paths.config, &harness.supervisor.generation)
                .expect("new store");
        let view = new_store.view(&harness.view_id).expect("restore result");
        assert_eq!(view.state, TransferState::Committed);
        assert_eq!(view.error, None);
        let outcome = crate::standalone::restore::load_maintenance_outcome(&harness.paths.config)
            .expect("maintenance")
            .expect("outcome");
        assert_eq!(outcome.key, "restore_committed");
        assert!(
            !outcome
                .message
                .contains(&harness.paths.config.to_string_lossy().into_owned())
        );
        assert!(!outcome.message.contains("old-dest"));
        let maintenance_text = std::fs::read_to_string(
            harness
                .paths
                .config
                .join(crate::standalone::restore::SERVER_MAINTENANCE_FILE),
        )
        .expect("maintenance record");
        let maintenance: serde_json::Value = serde_json::from_str(&maintenance_text).expect("maintenance json");
        let keys: Vec<&str> = maintenance
            .as_object()
            .expect("maintenance object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.len(), 3, "only version/key/message persist: {keys:?}");
        assert!(!maintenance_text.contains(&harness.paths.config.to_string_lossy().into_owned()));
        assert!(!maintenance_text.contains("old-dest"));
        assert!(!maintenance_text.contains(&harness.old_account));
        assert!(!maintenance_text.contains("current_password"));
        assert_eq!(
            crate::standalone::server::MaintenanceLock::read_operation_marker(&harness.paths.config)
                .expect("maintenance marker"),
            None,
            "committed restore clears the persisted maintenance marker"
        );
        assert!(!crate::standalone::restore::journal_present(&harness.paths.config));
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&harness.paths.config).expect("cleanup"),
            None
        );
        assert_eq!(
            FileBackend::new(harness.paths.config.join("credentials"))
                .expect("backend")
                .get(&harness.old_account)
                .expect("credential read"),
            None,
            "old destination credential deleted after admission"
        );
        let settings = Settings::load(&harness.paths.config).expect("restored settings");
        assert!(settings.pending_storage.is_none());
        assert!(!settings.scheduled_scans);
        assert_eq!(settings.browser_window, settings::BrowserWindowPref::Visible);
        assert_eq!(settings.ports, Ports::default());
        assert_eq!(
            settings.ai.as_ref().and_then(|ai| ai.credential_ref.as_deref()),
            None,
            "restored settings cannot use old credential"
        );
        assert!(
            harness
                .supervisor
                .role_configs
                .iter()
                .all(|(_, config)| !env_of(config).contains_key("AI_API_KEY")),
            "restored children receive no old AI key; owner must enter it again"
        );
        let resolved = Paths::resolve(&harness.roots, &settings).expect("restored paths");
        assert_ne!(resolved.database, harness.paths.database);
        let db = rusqlite::Connection::open(&resolved.database).expect("restored db");
        let (password, epoch): (String, i64) = db
            .query_row(
                "SELECT users.password, local_workspaces.session_epoch \
                 FROM local_workspaces JOIN users ON users.id = local_workspaces.user_id WHERE local_workspaces.id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("owner state");
        assert_eq!(password, "$2y$10$92IXUNpkjO0rOQ5byMi.Ye4oKoEa3Ro9llC/.og/at2.uheWG/igi");
        assert_eq!(epoch, harness.epoch + 1);
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get::<_, i64>(0))
                .expect("sessions"),
            0
        );
        assert!(harness.paths.database.is_file(), "original DB preserved");
        let _ = &harness.archive;
        harness.supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_boot_failure_after_recover_preserves_committed_restore_handoff() {
        let _guard = unit_guard();
        let (dir, roots, paths, old_account, view_id) = {
            let mut harness = boot_server_restore_harness(0);
            let generation_dir = harness.supervisor.generation_dir.clone();
            let revision = harness.supervisor.loaded_settings().revision;
            crate::standalone::restore::approve_pending(&generation_dir, 1, revision).expect("approve");
            let runtime = assets::prepare(&harness.paths.data).expect("runtime");
            let secrets = settings::InstallationSecrets::load(&harness.paths.config).expect("secrets");
            let child = ChildConfig {
                executable: real_cv_binary(),
                runtime,
                config_file: harness.paths.config.join("fix-test-child.json"),
                overrides: vec![("APP_KEY".to_string(), secrets.app_key)],
            };
            crate::standalone::restore::apply(&generation_dir, &harness.paths, &child).expect("stage restore");
            let mut candidate = Settings::load(&harness.paths.config).expect("candidate settings");
            crate::standalone::restore::cutover(&harness.paths.config, &mut candidate).expect("cutover");
            assert!(crate::standalone::restore::journal_present(&harness.paths.config));
            harness.supervisor.shutdown().expect("shutdown old generation");
            (
                harness._dir,
                harness.roots.clone(),
                harness.paths.clone(),
                harness.old_account.clone(),
                harness.view_id.clone(),
            )
        };
        let marker_path = paths.config.join(settings::MARKER_FILE);
        let marker_before = std::fs::read(&marker_path).expect("installation marker");
        let mut marker: serde_json::Value = serde_json::from_slice(&marker_before).expect("marker json");
        marker["state"] = serde_json::json!("initializing");
        let mut bytes = serde_json::to_vec_pretty(&marker).expect("marker json bytes");
        bytes.push(b'\n');
        std::fs::write(&marker_path, bytes).expect("interrupted marker");

        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.executable = Some(real_cv_binary());
        opts.display = Some(None);
        let failed = start_fake_opts(roots.clone(), FakeLauncher::new(), opts.clone());
        assert!(matches!(failed, Err(StandaloneError::InvalidServerConfig)));
        assert!(!crate::standalone::restore::journal_present(&paths.config));
        let candidate = Settings::load(&paths.config).expect("committed candidate settings");
        assert_eq!(
            crate::standalone::restore::committed_restore_candidate(&paths.config)
                .expect("marker")
                .expect("committed candidate handoff"),
            candidate.paths
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&paths.config).expect("cleanup"),
            Some(old_account.clone())
        );
        assert!(
            FileBackend::new(paths.config.join("credentials"))
                .expect("backend")
                .get(&old_account)
                .expect("credential read")
                .is_some(),
            "failed boot after recovery keeps the old destination credential"
        );
        let recovery_store = crate::standalone::transfer::TransferStore::recovery(&paths.config).expect("recovery");
        assert_eq!(
            recovery_store.view(&view_id).expect("restore view").state,
            TransferState::Restoring,
            "failed boot after recovery does not mark the committed restore Failed"
        );

        std::fs::write(&marker_path, marker_before).expect("restore ready marker");
        let mut rebooted = start_fake_opts(roots.clone(), FakeLauncher::new(), opts).expect("second boot admits");
        let store = crate::standalone::transfer::TransferStore::recovery(&paths.config).expect("store");
        let view = store.view(&view_id).expect("restore result");
        assert_eq!(view.state, TransferState::Committed);
        assert_eq!(view.error, None);
        let outcome = crate::standalone::restore::load_maintenance_outcome(&paths.config)
            .expect("maintenance")
            .expect("outcome");
        assert_eq!(outcome.key, "restore_committed");
        assert_eq!(
            FileBackend::new(paths.config.join("credentials"))
                .expect("backend")
                .get(&old_account)
                .expect("credential read"),
            None,
            "successful boot after failed boot retires the old credential"
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&paths.config).expect("cleanup"),
            None
        );
        assert_eq!(
            crate::standalone::restore::committed_restore_candidate(&paths.config).expect("marker"),
            None
        );
        assert!(
            !paths
                .config
                .join(crate::standalone::restore::RESTORE_MAINTENANCE_FILE)
                .exists()
        );
        rebooted.shutdown().expect("shutdown");
        drop(dir);
    }

    #[cfg(unix)]
    #[test]
    fn server_failed_credential_deletion_retains_record_until_tick_retry() {
        use std::os::unix::fs::PermissionsExt as _;
        let _guard = unit_guard();
        let mut harness = boot_server_restore_harness(0);
        let credentials_dir = harness.paths.config.join("credentials");
        std::fs::set_permissions(&credentials_dir, std::fs::Permissions::from_mode(0o500)).expect("lock backend");
        Control::new(harness.paths.config.clone())
            .send(Action::ConfirmRestore)
            .expect("queue confirm");
        harness.supervisor.process_pending().expect("dispatch confirm");
        let deadline = Instant::now() + Duration::from_secs(60);
        while harness.supervisor.is_draining() || harness.supervisor.pending_restart {
            let _ = harness.supervisor.poll_drain().expect("restore drain");
            assert!(Instant::now() < deadline, "restore settles");
            std::thread::sleep(Duration::from_millis(20));
        }
        let store = crate::standalone::transfer::TransferStore::recovery(&harness.paths.config).expect("store");
        let view = store.view(&harness.view_id).expect("view");
        assert_eq!(view.state, TransferState::Committed);
        let outcome = crate::standalone::restore::load_maintenance_outcome(&harness.paths.config)
            .expect("maintenance")
            .expect("outcome");
        assert_eq!(outcome.key, "restore_committed");
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&harness.paths.config).expect("cleanup"),
            Some(harness.old_account.clone()),
            "failed deletion keeps retry record"
        );
        let fast_tick = Instant::now();
        for _ in 0..100 {
            harness.supervisor.poll_transfer_jobs();
        }
        assert!(
            fast_tick.elapsed() < Duration::from_secs(1),
            "fast supervisor tick stays responsive while cleanup is pending"
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&harness.paths.config).expect("cleanup"),
            Some(harness.old_account.clone()),
            "unavailable backend cannot drop the retry record"
        );
        std::fs::set_permissions(&credentials_dir, std::fs::Permissions::from_mode(0o700)).expect("unlock backend");
        let backend = FileBackend::new(credentials_dir).expect("backend");
        assert!(
            backend.get(&harness.old_account).expect("credential read").is_some(),
            "old credential remains until retry succeeds"
        );
        for _ in 0..100 {
            harness.supervisor.poll_transfer_jobs();
        }
        assert!(
            backend.get(&harness.old_account).expect("credential read").is_some(),
            "fast tick must not retry credential deletion"
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&harness.paths.config).expect("cleanup"),
            Some(harness.old_account.clone())
        );
        harness.supervisor.poll_transfer_sweep();
        assert_eq!(
            backend.get(&harness.old_account).expect("credential read"),
            None,
            "sweep retry eventually deletes the old credential"
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&harness.paths.config).expect("cleanup"),
            None
        );
        assert_eq!(
            crate::standalone::restore::load_maintenance_outcome(&harness.paths.config)
                .expect("maintenance")
                .expect("outcome")
                .key,
            "restore_committed"
        );
        harness.supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_restore_failed_finalization_keeps_marker_and_sweep_retries() {
        use std::os::unix::fs::PermissionsExt as _;
        let _guard = unit_guard();
        let mut harness = boot_server_restore_harness(0);
        let slot = crate::standalone::transfer::TransferStore::recovery(&harness.paths.config)
            .expect("store")
            .slot_paths(&harness.view_id)
            .expect("slot");
        std::fs::write(&slot.upload_zip, b"tampered archive").expect("tamper archive");
        std::fs::set_permissions(&slot.dir, std::fs::Permissions::from_mode(0o500)).expect("read-only slot");
        Control::new(harness.paths.config.clone())
            .send(Action::ConfirmRestore)
            .expect("queue restore confirmation");
        harness.supervisor.process_pending().expect("dispatch confirm");
        assert!(!harness.supervisor.pending_restore);
        let store =
            crate::standalone::transfer::TransferStore::new(&harness.paths.config, &harness.supervisor.generation)
                .expect("store");
        assert_eq!(
            store.view(&harness.view_id).expect("view").state,
            TransferState::Restoring,
            "failed terminal metadata write leaves Restoring for retry"
        );
        assert_eq!(
            crate::standalone::server::MaintenanceLock::read_operation_marker(&harness.paths.config)
                .expect("maintenance marker"),
            Some(crate::standalone::server::MaintenanceOperation::Restore),
            "marker retained until failed finalization succeeds"
        );
        assert!(!crate::standalone::restore::journal_present(&harness.paths.config));

        std::fs::set_permissions(&slot.dir, std::fs::Permissions::from_mode(0o700)).expect("unlock slot");
        harness.supervisor.poll_transfer_sweep();
        let view = store.view(&harness.view_id).expect("view");
        assert_eq!(view.state, TransferState::Failed);
        assert_eq!(view.error.as_deref(), Some("restore_failed"));
        let outcome = crate::standalone::restore::load_maintenance_outcome(&harness.paths.config)
            .expect("maintenance")
            .expect("outcome");
        assert_eq!(outcome.key, "restore_failed");
        assert_eq!(
            crate::standalone::server::MaintenanceLock::read_operation_marker(&harness.paths.config)
                .expect("maintenance marker"),
            None,
            "sweep retry clears the marker after resolving the slot"
        );
        let revision = Settings::load(&harness.paths.config).expect("settings").revision;
        let next = store
            .begin_import(1, &"b".repeat(32), harness.epoch, revision, 16)
            .expect("new transfer possible after sweep resolves failed slot");
        assert_eq!(next.state, TransferState::Uploading);
        harness.supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_restore_provisional_boot_failure_restores_original_and_keeps_credential() {
        let _guard = unit_guard();
        let mut harness = boot_server_restore_harness(3);
        assert_eq!(harness.shared.lock().expect("fake").fail_http_remaining, 3);
        let old_generation = harness.supervisor.generation.clone();
        Control::new(harness.paths.config.clone())
            .send(Action::ConfirmRestore)
            .expect("queue restore confirmation");
        harness.supervisor.process_pending().expect("dispatch confirm");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let _ = harness.supervisor.poll_drain().expect("restore drain");
            if !harness.supervisor.is_draining() && !harness.supervisor.pending_restart {
                break;
            }
            assert!(Instant::now() < deadline, "provisional failure rolls back");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_ne!(harness.supervisor.generation, old_generation);
        let store =
            crate::standalone::transfer::TransferStore::new(&harness.paths.config, &harness.supervisor.generation)
                .expect("store");
        let view = store.view(&harness.view_id).expect("restore result");
        assert_eq!(
            view.state,
            TransferState::Failed,
            "view {view:?}; log {:?}",
            std::fs::read_to_string(harness.paths.logs.join(LOG_FILE))
        );
        assert_eq!(view.error.as_deref(), Some("restore_failed"));
        let outcome = crate::standalone::restore::load_maintenance_outcome(&harness.paths.config)
            .expect("maintenance")
            .expect("outcome");
        assert_eq!(outcome.key, "restore_failed");
        assert_eq!(
            crate::standalone::server::MaintenanceLock::read_operation_marker(&harness.paths.config)
                .expect("maintenance marker"),
            None,
            "rolled-back restore clears the persisted maintenance marker"
        );
        assert!(
            FileBackend::new(harness.paths.config.join("credentials"))
                .expect("backend")
                .get(&harness.old_account)
                .expect("credential read")
                .is_some(),
            "rollback keeps destination credential"
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&harness.paths.config).expect("cleanup"),
            None
        );
        let settings = Settings::load(&harness.paths.config).expect("restored settings");
        assert!(settings.pending_storage.is_none());
        assert!(settings.scheduled_scans, "rollback restores pre-archive schedules");
        assert!(settings.notifications);
        assert_eq!(settings.browser_window, settings::BrowserWindowPref::Minimized);
        let resolved = Paths::resolve(&harness.roots, &settings).expect("paths");
        assert_eq!(resolved.database, harness.paths.database);
        assert_eq!(
            settings.ai.as_ref().and_then(|ai| ai.credential_ref.as_deref()),
            Some("old-dest-ref-canary"),
            "rollback restores the destination's AI reference"
        );
        assert!(!crate::standalone::restore::journal_present(&harness.paths.config));
        let db = rusqlite::Connection::open(&resolved.database).expect("db");
        let hash: String = db
            .query_row(
                "SELECT users.password FROM local_workspaces JOIN users ON users.id = local_workspaces.user_id WHERE local_workspaces.id = 1",
                [],
                |row| row.get(0),
            )
            .expect("owner password hash");
        assert_eq!(hash, "$2y$10$92IXUNpkjO0rOQ5byMi.Ye4oKoEa3Ro9llC/.og/at2.uheWG/igi");
        harness.supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_boot_reconciles_interrupted_restore_transfer() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        let audience = "e".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let script = roots.config.join("fake-exec.sh");
        write_transfer_script(&script, "#!/bin/sh\nexit 0\n", &[]);
        let supervisor = boot_transfer_supervisor(&roots, &script);
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .expect("begin import");
        let view = store.append(&view.id, 0, &archive).expect("upload");
        let slot = store.slot_paths(&view.id).expect("slot");
        crate::standalone::restore::prepare_pending(&supervisor.generation_dir, &slot.upload_zip, 1, revision)
            .expect("pending");
        store.complete_import(&view.id).expect("ready");
        store
            .claim_ready_import_for(&view.id, 1, &audience, 0, revision, &slot.upload_zip)
            .expect("claim");
        let mut supervisor = supervisor;
        supervisor.shutdown().expect("shutdown");
        drop(supervisor);
        let original_paths = Settings::load(&paths.config).expect("settings").paths;
        let mut candidate = original_paths.clone();
        let stamp = "f".repeat(32);
        candidate.database = Some(
            paths
                .database
                .parent()
                .expect("db parent")
                .join(format!(".cv-restore-{stamp}"))
                .join("database.sqlite"),
        );
        candidate.documents = Some(
            paths
                .documents
                .parent()
                .expect("documents parent")
                .join(format!(".cv-restore-{stamp}-documents")),
        );
        candidate.media = Some(
            paths
                .media
                .parent()
                .expect("media parent")
                .join(format!(".cv-restore-{stamp}-media")),
        );
        crate::standalone::restore::store_journal(
            &paths.config,
            &crate::standalone::restore::RestoreJournal {
                version: 1,
                stage: crate::standalone::restore::RestoreStage::Prepared,
                previous: original_paths.clone(),
                candidate,
                digest: "a".repeat(64),
                staging_id: stamp,
            },
        )
        .expect("journal");
        let mut rebooted = boot_transfer_supervisor(&roots, &script);
        assert!(!crate::standalone::restore::journal_present(&paths.config));
        assert_eq!(
            Settings::load(&paths.config).expect("settings").paths,
            original_paths,
            "original workspace paths serve after recovery"
        );
        let new_store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &rebooted.generation).expect("new store");
        let view = new_store.view(&view.id).expect("restore result");
        assert_eq!(view.state, TransferState::Failed);
        assert_eq!(view.error.as_deref(), Some("restore_failed"));
        let outcome = crate::standalone::restore::load_maintenance_outcome(&paths.config)
            .expect("maintenance")
            .expect("outcome");
        assert_eq!(outcome.key, "restore_failed");
        let revision = rebooted.loaded_settings().revision;
        let next = new_store
            .begin_import(1, &audience, 0, revision, 32)
            .expect("new transfer possible after interrupted restore recovery");
        assert_eq!(next.state, TransferState::Uploading);
        rebooted.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[derive(Clone, Copy, Debug)]
    enum RejectRestoreCase {
        Stopped,
        Draining,
        PendingRestore,
        Locked,
        PendingUpdate,
        PendingStorage,
        StoreUnavailable,
        ApprovalFailure,
        PendingCredentialCleanup,
        StaleSession,
        StaleBinding,
        MissingPreview,
        UnreadablePreview,
        UnreadableTransferScan,
    }

    #[cfg(unix)]
    fn claimed_restore_fixture() -> (
        tempfile::TempDir,
        Roots,
        Paths,
        String,
        String,
        u64,
        Supervisor,
        PathBuf,
    ) {
        let (dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        let audience = "c".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let script = roots.config.join("fake-exec.sh");
        write_transfer_script(&script, "#!/bin/sh\nexit 0\n", &[]);
        let supervisor = boot_transfer_supervisor(&roots, &script);
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .expect("begin import");
        let view = store.append(&view.id, 0, &archive).expect("upload");
        let slot = store.slot_paths(&view.id).expect("slot");
        crate::standalone::restore::prepare_pending(&supervisor.generation_dir, &slot.upload_zip, 1, revision)
            .expect("pending");
        store.complete_import(&view.id).expect("ready");
        store
            .claim_ready_import_for(&view.id, 1, &audience, 0, revision, &slot.upload_zip)
            .expect("claim");
        let generation = supervisor.generation.clone();
        (
            dir,
            roots,
            paths,
            generation,
            view.id,
            revision,
            supervisor,
            slot.upload_zip,
        )
    }

    #[cfg(unix)]
    #[test]
    fn server_restore_post_claim_rejections_finalize_coherently() {
        let _guard = unit_guard();
        for case in [
            RejectRestoreCase::Stopped,
            RejectRestoreCase::Draining,
            RejectRestoreCase::PendingRestore,
            RejectRestoreCase::Locked,
            RejectRestoreCase::PendingUpdate,
            RejectRestoreCase::PendingStorage,
            RejectRestoreCase::StoreUnavailable,
            RejectRestoreCase::ApprovalFailure,
            RejectRestoreCase::PendingCredentialCleanup,
            RejectRestoreCase::StaleSession,
            RejectRestoreCase::StaleBinding,
            RejectRestoreCase::MissingPreview,
            RejectRestoreCase::UnreadablePreview,
            RejectRestoreCase::UnreadableTransferScan,
        ] {
            let (_dir, _roots, paths, generation, view_id, revision, mut supervisor, upload) =
                claimed_restore_fixture();
            let audience = "c".repeat(32);
            match case {
                RejectRestoreCase::Stopped => supervisor.stopped = true,
                RejectRestoreCase::Draining => supervisor.begin_drain(),
                RejectRestoreCase::PendingRestore => supervisor.pending_restore = true,
                RejectRestoreCase::Locked => {
                    let db = rusqlite::Connection::open(&paths.database).expect("db");
                    db.execute("DELETE FROM sessions", []).expect("lock owner sessions");
                }
                RejectRestoreCase::PendingUpdate => {
                    supervisor.pending_update = Some(updates::Stage {
                        id: "update".to_string(),
                        version: "1.10.0".to_string(),
                        asset: "cv.zip".to_string(),
                        sha256: [0; 32],
                    });
                }
                RejectRestoreCase::PendingStorage => supervisor.pending_storage = Some(StorageOperation::Clear),
                RejectRestoreCase::StoreUnavailable => supervisor.generation = "invalid generation!".to_string(),
                RejectRestoreCase::ApprovalFailure => {
                    std::fs::write(&upload, b"tampered archive").expect("tamper");
                }
                RejectRestoreCase::PendingCredentialCleanup => {
                    let mut bytes = serde_json::to_vec_pretty(&serde_json::json!({
                        "version": 1,
                        "old_credential_account": "old-pending-account",
                    }))
                    .expect("cleanup record json");
                    bytes.push(b'\n');
                    std::fs::write(
                        paths.config.join(crate::standalone::restore::RESTORE_MAINTENANCE_FILE),
                        bytes,
                    )
                    .expect("cleanup record");
                }
                RejectRestoreCase::StaleSession => {
                    let db = rusqlite::Connection::open(&paths.database).expect("db");
                    db.execute(
                        "UPDATE sessions SET payload = ?1",
                        [serde_json::json!({
                            "local_session_epoch": 0,
                            "local_realtime_audience": "d".repeat(32),
                        })
                        .to_string()],
                    )
                    .expect("rotate audience");
                }
                RejectRestoreCase::StaleBinding => {
                    let settings = Settings::load(&paths.config).expect("settings");
                    settings.write(&paths.config, settings.revision).expect("bump revision");
                }
                RejectRestoreCase::MissingPreview => {
                    let generation_dir = paths.config.join("generations").join(&generation);
                    std::fs::remove_file(generation_dir.join("restore-preview.json")).expect("remove preview");
                }
                RejectRestoreCase::UnreadablePreview => {
                    let generation_dir = paths.config.join("generations").join(&generation);
                    std::fs::write(generation_dir.join("restore-preview.json"), b"not-json").expect("corrupt preview");
                }
                RejectRestoreCase::UnreadableTransferScan => {
                    let lock = paths.config.join("transfers/.lock");
                    std::fs::remove_file(&lock).expect("remove lock");
                    std::fs::create_dir(&lock).expect("make lock unreadable as file");
                }
            }
            supervisor
                .dispatch(Action::ConfirmRestore)
                .unwrap_or_else(|error| panic!("{case:?}: dispatch: {error}"));
            if matches!(case, RejectRestoreCase::UnreadableTransferScan) {
                let lock = paths.config.join("transfers/.lock");
                std::fs::remove_dir(&lock).expect("restore lock path");
            }
            let store = crate::standalone::transfer::TransferStore::new(&paths.config, &generation).expect("store");
            let view = store.view(&view_id).expect("view");
            assert_eq!(view.state, TransferState::Failed, "{case:?}: {view:?}");
            assert_eq!(view.error.as_deref(), Some("restore_failed"), "{case:?}");
            let outcome = crate::standalone::restore::load_maintenance_outcome(&paths.config)
                .expect("maintenance")
                .expect("outcome");
            assert_eq!(outcome.key, "restore_failed", "{case:?}");
            assert!(!outcome.message.contains(&paths.config.to_string_lossy().into_owned()));
            let generation_dir = paths.config.join("generations").join(&generation);
            assert!(
                crate::standalone::restore::load_pending(&generation_dir)
                    .expect("pending")
                    .is_none(),
                "{case:?}: pending preview cleared with its rejected transfer"
            );
            if matches!(case, RejectRestoreCase::PendingCredentialCleanup) {
                assert_eq!(
                    crate::standalone::restore::pending_credential_cleanup(&paths.config).expect("cleanup"),
                    Some("old-pending-account".to_string()),
                    "rejected restore preserves the earlier cleanup record"
                );
            } else {
                let next = store
                    .begin_import(1, &audience, 0, revision, 32)
                    .unwrap_or_else(|error| panic!("{case:?}: new transfer after failed claim: {error}"));
                assert_eq!(next.state, TransferState::Uploading, "{case:?}");
            }
            supervisor.force_quit();
        }
    }

    #[cfg(unix)]
    #[test]
    fn server_restore_locked_at_drain_and_finish_stop_finalize_pending() {
        let _guard = unit_guard();
        // Locked at drain time: the accepted restore must be failed and its
        // pending preview removed, then the original generation respawns.
        {
            let (_dir, _roots, paths, generation, view_id, revision, mut supervisor, _upload) =
                claimed_restore_fixture();
            supervisor.dispatch(Action::ConfirmRestore).expect("confirm");
            assert!(supervisor.pending_restore && supervisor.is_draining());
            let db = rusqlite::Connection::open(&paths.database).expect("db");
            db.execute("DELETE FROM sessions", []).expect("revoke sessions");
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let _ = supervisor.poll_drain().expect("drain");
                if !supervisor.is_draining() && !supervisor.pending_restart {
                    break;
                }
                assert!(Instant::now() < deadline, "locked-at-drain settles");
                std::thread::sleep(Duration::from_millis(10));
            }
            let store = crate::standalone::transfer::TransferStore::new(&paths.config, &generation).expect("store");
            let view = store.view(&view_id).expect("view");
            assert_eq!(view.state, TransferState::Failed);
            assert_eq!(view.error.as_deref(), Some("restore_failed"));
            let outcome = crate::standalone::restore::load_maintenance_outcome(&paths.config)
                .expect("maintenance")
                .expect("outcome");
            assert_eq!(outcome.key, "restore_failed");
            let generation_dir = paths.config.join("generations").join(&generation);
            assert!(
                crate::standalone::restore::load_pending(&generation_dir)
                    .expect("pending")
                    .is_none(),
                "drain-time locked rejection clears the pending preview file"
            );
            assert!(!crate::standalone::restore::journal_present(&paths.config));
            let next = store
                .begin_import(1, &"c".repeat(32), 0, revision, 32)
                .expect("new transfer possible after locked-at-drain rejection");
            assert_eq!(next.state, TransferState::Uploading);
            supervisor.shutdown().expect("shutdown");
        }
        // Shutdown/finish_stop before processing the accepted restore.
        {
            let (_dir, _roots, paths, generation, view_id, revision, mut supervisor, _upload) =
                claimed_restore_fixture();
            supervisor.shutdown().expect("shutdown");
            let store = crate::standalone::transfer::TransferStore::new(&paths.config, &generation).expect("store");
            let view = store.view(&view_id).expect("view");
            assert_eq!(view.state, TransferState::Failed);
            assert_eq!(view.error.as_deref(), Some("restore_failed"));
            let outcome = crate::standalone::restore::load_maintenance_outcome(&paths.config)
                .expect("maintenance")
                .expect("outcome");
            assert_eq!(outcome.key, "restore_failed");
            let generation_dir = paths.config.join("generations").join(&generation);
            assert!(
                crate::standalone::restore::load_pending(&generation_dir)
                    .expect("pending")
                    .is_none(),
                "finish_stop clears the pending preview file"
            );
            let next = store
                .begin_import(1, &"c".repeat(32), 0, revision, 32)
                .expect("new transfer possible after stopped rejection");
            assert_eq!(next.state, TransferState::Uploading);
        }
    }

    #[cfg(unix)]
    #[test]
    fn server_restore_apply_failure_marks_failed_and_restores_original() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        let mut prefs = Settings::load(&paths.config).unwrap_or_default();
        prefs.ai = Some(settings::AiPreferences {
            provider: crate::config::services::AiProvider::Anthropic,
            model: "old-model".to_string(),
            endpoint: Some("https://old-endpoint.example/v1".to_string()),
            effort: None,
            session_id: None,
            evaluation_timeout_seconds: 300,
            credential_ref: Some("old-dest-ref-canary".to_string()),
        });
        prefs.write(&paths.config, prefs.revision).expect("old settings");
        let installation_id = settings::installation_id(&paths.config).expect("installation");
        let old_account = credentials::account_for(
            &installation_id,
            crate::config::services::AiProvider::Anthropic,
            "https://old-endpoint.example/v1",
            "old-dest-ref-canary",
        );
        let backend = FileBackend::new(paths.config.join("credentials")).expect("backend");
        backend.set(&old_account, "old-secret").expect("credential");
        let audience = "a".repeat(32);
        seed_transfer_session(&paths, &audience);
        let archive = minimal_transfer_archive();
        let script = roots.config.join("fake-exec.sh");
        write_transfer_script(&script, "#!/bin/sh\nexit 0\n", &[]);
        let mut supervisor = boot_transfer_supervisor(&roots, &script);
        let revision = supervisor.loaded_settings().revision;
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, revision, archive.len() as u64)
            .expect("begin import");
        let view = store.append(&view.id, 0, &archive).expect("upload");
        let slot = store.slot_paths(&view.id).expect("slot");
        crate::standalone::restore::prepare_pending(&supervisor.generation_dir, &slot.upload_zip, 1, revision)
            .expect("pending");
        store.complete_import(&view.id).expect("ready");
        store
            .claim_ready_import_for(&view.id, 1, &audience, 0, revision, &slot.upload_zip)
            .expect("claim");
        Control::new(paths.config.clone())
            .send(Action::ConfirmRestore)
            .expect("queue confirm");
        supervisor.process_pending().expect("dispatch");
        // Tamper the claimed archive after approval but before apply stages it.
        std::fs::write(&slot.upload_zip, b"tampered archive").expect("tamper");
        let old_generation = supervisor.generation.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Err(error) = supervisor.poll_drain() {
                let log = std::fs::read_to_string(paths.logs.join(LOG_FILE)).unwrap_or_default();
                panic!("drain failed: {error}; log: {log}");
            }
            if !supervisor.is_draining() && !supervisor.pending_restart {
                break;
            }
            assert!(Instant::now() < deadline, "restore failure settles");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_ne!(supervisor.generation, old_generation);
        let view = store.view(&view.id).expect("result");
        assert_eq!(view.state, TransferState::Failed);
        assert_eq!(view.error.as_deref(), Some("restore_failed"));
        let outcome = crate::standalone::restore::load_maintenance_outcome(&paths.config)
            .expect("maintenance")
            .expect("outcome");
        assert_eq!(outcome.key, "restore_failed");
        assert!(
            backend.get(&old_account).expect("read").is_some(),
            "old credential kept"
        );
        let restored = Settings::load(&paths.config).expect("settings");
        assert_eq!(
            restored.ai.as_ref().and_then(|ai| ai.credential_ref.as_deref()),
            Some("old-dest-ref-canary")
        );
        assert_eq!(
            crate::standalone::restore::pending_credential_cleanup(&paths.config).expect("cleanup"),
            None
        );
        assert!(paths.database.is_file());
        supervisor.shutdown().expect("shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn server_real_export_helper_killed_leaves_no_snapshot_and_retries_once() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let (paths, owner_id, epoch, audience, revision) = seed_real_server_workspace(&roots);
        let binary = real_cv_binary();
        let boot = |roots: &Roots| {
            let mut opts = fast_opts();
            opts.server = Some(server_config());
            opts.executable = Some(binary.clone());
            opts.display = Some(None);
            start_fake_opts(roots.clone(), FakeLauncher::new(), opts).expect("real helper supervisor boot")
        };
        let mut supervisor = boot(&roots);
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let view = store
            .begin_export(owner_id, &audience, epoch, revision, true)
            .expect("begin real export");
        supervisor.poll_transfer_jobs();
        assert!(supervisor.transfer_job.is_some(), "real export helper spawned");
        let slot = store.slot_paths(&view.id).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if !export_snapshot_artifacts(&paths.backups).is_empty()
                || std::fs::read_dir(&slot.dir)
                    .map(|entries| {
                        entries
                            .filter_map(Result::ok)
                            .any(|entry| entry.file_name().to_string_lossy().starts_with(".cv-workspace-export-"))
                    })
                    .unwrap_or(false)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "real export helper never entered snapshot/export stage"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let started = Instant::now();
        let _ = supervisor.status();
        assert!(started.elapsed() < Duration::from_secs(1), "status remains responsive");
        supervisor.shutdown().expect("shutdown during real export");
        assert_eq!(store.view(&view.id).unwrap().state, TransferState::Preparing);
        assert!(
            export_snapshot_artifacts(&paths.backups).is_empty(),
            "snapshot/temp leftovers"
        );
        assert!(
            slot_export_temp_artifacts(&slot.dir).is_empty(),
            "partial export/temp leftovers"
        );
        assert!(
            store
                .open_ready_export_for_download(&view.id, owner_id, &audience, epoch, revision)
                .is_err(),
            "partial export remains unavailable"
        );
        drop(supervisor);

        // Restart retries once and produces a valid archive with no leftovers.
        let mut supervisor = boot(&roots);
        let store =
            crate::standalone::transfer::TransferStore::new(&paths.config, &supervisor.generation).expect("store");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            supervisor.poll_transfer_jobs();
            let view_now = store.view(&view.id).expect("view");
            if view_now.state == TransferState::Ready {
                break;
            }
            assert_eq!(view_now.state, TransferState::Preparing, "retry failed: {view_now:?}");
            assert!(Instant::now() < deadline, "real export retry completes");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(crate::standalone::restore::inspect(&slot.export_zip).is_ok());
        assert!(export_snapshot_artifacts(&paths.backups).is_empty());
        assert!(
            std::fs::read_dir(&slot.dir)
                .map(|entries| {
                    entries.filter_map(Result::ok).all(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        name != "export.zip.tmp" && !name.starts_with(".cv-workspace-export-")
                    })
                })
                .unwrap_or(true)
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn server_sweeps_expired_transfer_slots_and_preserves_unknown_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let generation = "gen-sweep-0001";
        std::fs::create_dir_all(config.join("generations").join(generation)).expect("generation dir");
        std::fs::create_dir_all(&config).expect("config dir");
        std::fs::write(config.join("active-generation"), format!("{generation}\n")).expect("active marker");
        let store = crate::standalone::transfer::TransferStore::new(&config, generation).expect("store");
        let view = store
            .begin_import(7, &"a".repeat(32), 1, 1, 1024)
            .expect("begin import");
        let slot = config.join("transfers").join(&view.id);
        let metadata_path = slot.join("transfer.json");
        let mut metadata: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&metadata_path).expect("metadata")).expect("json");
        metadata["updated_at"] = serde_json::json!(0);
        std::fs::write(&metadata_path, serde_json::to_vec(&metadata).expect("encode")).expect("expire metadata");
        let unknown = config.join("transfers").join("unknown.txt");
        std::fs::write(&unknown, b"keep").expect("unknown file");

        assert_eq!(sweep_transfers_at(&config).expect("sweep"), 1);
        assert!(!slot.exists(), "expired slot swept by supervisor helper");
        assert_eq!(std::fs::read(&unknown).expect("unknown preserved"), b"keep");
        assert_eq!(sweep_transfers_at(&config).expect("second sweep"), 0);
    }

    fn update_install_fixture(root: &Path, original: &[u8]) -> laravel::Result<(PathBuf, Vec<u8>)> {
        use crate::standalone::updates::Target;
        use std::io::{Cursor, Write as _};

        let target = Target::current().expect("supported target");
        let parent = root.canonicalize()?.join("CV test #1");
        if matches!(target, Target::MacArm64 | Target::MacX64) {
            const MAC_EXE: &str = "CV.app/Contents/MacOS/cv-rust";
            const MAC_FILES: [&str; 5] = [
                MAC_EXE,
                "CV.app/Contents/Info.plist",
                "CV.app/Contents/Resources/CV.icns",
                "CV.app/Contents/Resources/LICENSE.md",
                "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md",
            ];
            let exe = parent.join(MAC_EXE);
            std::fs::create_dir_all(exe.parent().expect("parent"))?;
            std::fs::write(&exe, original)?;
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for name in MAC_FILES {
                let mode = if name == MAC_EXE { 0o755 } else { 0o644 };
                zip.start_file(name, zip::write::SimpleFileOptions::default().unix_permissions(mode))?;
                zip.write_all(name.as_bytes())?;
            }
            let mut bytes = zip.finish()?.into_inner();
            for i in 0..bytes.len().saturating_sub(4) {
                if &bytes[i..i + 4] == b"PK\x01\x02" {
                    bytes[i + 41] &= 0x0f;
                }
            }
            Ok((exe, bytes))
        } else {
            let exe = parent.join("cv");
            std::fs::create_dir_all(&parent)?;
            std::fs::write(&exe, original)?;
            Ok((exe, b"new\nprogram\nbytes".to_vec()))
        }
    }

    fn update_notice(asset: &str) -> updates::UpdateNotice {
        updates::UpdateNotice {
            version: "1.10.0".into(),
            notes_url: "https://github.com/owner/cv/releases/tag/v1.10.0".into(),
            download_url: format!("https://github.com/owner/cv/releases/download/v1.10.0/{asset}"),
        }
    }

    fn update_fake_http(
        asset: &str,
        payload: &[u8],
        response: impl Into<laravel::http::client::FakeHandler>,
    ) -> laravel::http::client::HttpFake {
        use sha2::{Digest as _, Sha256};
        let base = "https://github.com/owner/cv/releases/download/v1.10.0";
        laravel::http::client::fake()
            .with(
                &format!("{base}/SHA256SUMS"),
                format!("{:x}  {asset}\n", Sha256::digest(payload)),
            )
            .with(&format!("{base}/{asset}"), response)
            .prevent_stray_requests()
    }

    fn wait_for_update_phase(config: &Path, done: impl Fn(&updates::Phase) -> bool) -> updates::Phase {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let phase = updates::load_state(config).phase;
            if done(&phase) {
                return phase;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for update phase: {phase:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn ready_update_fixture(root: &Path) -> laravel::Result<(PathBuf, updates::Stage, PathBuf, Vec<u8>)> {
        use crate::standalone::update_download;
        use crate::standalone::updates::Target;
        use sha2::{Digest as _, Sha256};
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt as _;

        let target =
            Target::current().ok_or_else(|| laravel::Error::new(500, std::io::Error::other("unsupported target")))?;
        let original = b"installed".to_vec();
        let (exe, payload) = update_install_fixture(root, &original)?;
        let id = "0123456789abcdef0123456789abcdef".to_owned();
        let stage_dir = update_download::stage_dir(&exe, target, &id)
            .map_err(|_| laravel::Error::new(500, std::io::Error::other("stage dir")))?;
        std::fs::create_dir_all(&stage_dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(&stage_dir, std::fs::Permissions::from_mode(0o700))?;
        if matches!(target, Target::MacArm64 | Target::MacX64) {
            const MAC_FILES: [&str; 5] = [
                "CV.app/Contents/MacOS/cv-rust",
                "CV.app/Contents/Info.plist",
                "CV.app/Contents/Resources/CV.icns",
                "CV.app/Contents/Resources/LICENSE.md",
                "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md",
            ];
            std::fs::write(stage_dir.join("asset"), &payload)?;
            for name in MAC_FILES {
                let path = stage_dir.join(name);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, name.as_bytes())?;
                #[cfg(unix)]
                std::fs::set_permissions(
                    &path,
                    std::fs::Permissions::from_mode(if name.ends_with("MacOS/cv-rust") { 0o755 } else { 0o644 }),
                )?;
            }
        } else {
            std::fs::write(stage_dir.join("asset"), &payload)?;
            #[cfg(unix)]
            if matches!(target, Target::LinuxX64 | Target::LinuxArm64) {
                std::fs::set_permissions(stage_dir.join("asset"), std::fs::Permissions::from_mode(0o755))?;
            }
        }
        let stage = updates::Stage {
            id,
            version: "1.10.0".to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: Sha256::digest(&payload).into(),
        };
        assert!(
            update_download::verify_staged(&exe, target, &stage).is_ok(),
            "staged fixture must verify"
        );
        Ok((exe, stage, stage_dir, payload))
    }

    fn add_backup_profiles(roots: &Roots, oversized: bool) {
        let paths = Paths::resolve(roots, &Settings::default()).expect("paths");
        let conn = rusqlite::Connection::open(&paths.database).expect("open backup db");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cvs (id INTEGER PRIMARY KEY, cv_type TEXT, profile_name TEXT, \
             base_cv_id INTEGER, full_name TEXT, role TEXT, location TEXT, linkedin_url TEXT, github_url TEXT, \
             summary TEXT, work_history TEXT, skills TEXT, projects TEXT, education TEXT, certificates TEXT, \
             status INTEGER, pipeline_id INTEGER, created_at TEXT, updated_at TEXT);",
        )
        .expect("cvs schema");
        conn.execute(
            "INSERT OR REPLACE INTO cvs VALUES (1, 'full_stack_developer', 'Same profile', NULL, 'Real Applicant', 'Developer', 'Tbilisi', '', '', ?1, '[]', '[]', '[]', '[]', '[]', 1, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
            rusqlite::params!["Saved after download"],
        )
        .expect("first profile");
        let second_summary = if oversized {
            "x".repeat(crate::services::cv_import::MAX_BYTES)
        } else {
            "Tailored summary".to_owned()
        };
        conn.execute(
            "INSERT OR REPLACE INTO cvs VALUES (2, 'full_stack_developer', 'Same profile', 1, 'Real Applicant', 'Developer', 'Tbilisi', '', '', ?1, '[]', '[]', '[]', '[]', '[]', 0, NULL, '2026-01-02 00:00:00', '2026-01-02 00:00:00')",
            rusqlite::params![second_summary],
        )
        .expect("second profile");
    }

    struct UpdateDrainFixture {
        _dir: tempfile::TempDir,
        roots: Roots,
        executable: PathBuf,
        stage: updates::Stage,
        stage_dir: PathBuf,
    }

    impl UpdateDrainFixture {
        fn new() -> laravel::Result<Self> {
            let (dir, roots) = temp_roots();
            create_unlocked_workspace_db(&roots);
            Settings::default().write(&roots.config, 0)?;
            let (executable, stage, stage_dir, _payload) = ready_update_fixture(dir.path())?;
            let asset = updates::Target::current().expect("target").asset_name();
            updates::save_state(
                &roots.config,
                &updates::UpdateState {
                    version: 1,
                    notice: Some(update_notice(asset)),
                    phase: updates::Phase::Ready(stage.clone()),
                    ..Default::default()
                },
            )?;
            Ok(Self {
                _dir: dir,
                roots,
                executable,
                stage,
                stage_dir,
            })
        }

        fn start(&self) -> Result<Supervisor, StandaloneError> {
            let mut opts = fast_opts();
            opts.executable = Some(self.executable.clone());
            start_fake_opts(self.roots.clone(), FakeLauncher::new(), opts)
        }
    }

    #[laravel::test(app = crate::testing::create)]
    async fn download_is_single_flight_and_version_bound(app: laravel::Application) -> laravel::Result<()> {
        use crate::standalone::updates::{self, Phase, Target};
        use std::sync::{Arc, Mutex};

        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        Settings::default().write(&roots.config, 0)?;

        let original = b"installed".to_vec();
        let (exe, payload) = update_install_fixture(dir.path(), &original)?;
        let asset = Target::current().expect("target").asset_name();
        let key = updates::release_key("1.10.0").expect("key");
        let stale_key = [1, 9, 0];

        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Arc::new(Mutex::new(entered_tx));
        let release_rx = Arc::new(Mutex::new(release_rx));
        let body = payload.clone();
        let _http = update_fake_http(asset, &payload, move |_: &laravel::http::client::Request| {
            let _ = entered_tx.lock().expect("entered").send(());
            let _ = release_rx
                .lock()
                .expect("release")
                .recv_timeout(Duration::from_secs(10));
            laravel::http::client::response().body(body.clone())
        });

        let mut opts = fast_opts();
        opts.executable = Some(exe.clone());
        let mut supervisor = start_fake_opts(roots.clone(), FakeLauncher::new(), opts).expect("fake start");
        supervisor.test_update_app = Some(app.clone());
        let config = supervisor.paths.config.clone();

        updates::save_state(
            &config,
            &updates::UpdateState {
                notice: Some(update_notice(asset)),
                dismissed_version: Some("1.10.0".into()),
                ..Default::default()
            },
        )?;
        assert!(!supervisor.start_download(stale_key));
        assert_eq!(updates::load_state(&config).phase, Phase::Idle);

        let current = Settings::load(&config)?;
        let mut disabled = current.clone();
        disabled.update_checks_enabled = false;
        disabled.write(&config, current.revision)?;
        supervisor
            .dispatch(Action::DownloadUpdate(key))
            .expect("disabled dispatch ignored");
        assert_eq!(updates::load_state(&config).phase, Phase::Idle);
        assert_eq!(
            updates::load_state(&config).dismissed_version.as_deref(),
            Some("1.10.0")
        );
        let disabled = Settings::load(&config)?;
        let mut enabled = disabled.clone();
        enabled.update_checks_enabled = true;
        enabled.write(&config, disabled.revision)?;

        set_workspace_password_enabled(&supervisor, true);
        supervisor
            .dispatch(Action::DownloadUpdate(key))
            .expect("locked dispatch ignored");
        supervisor
            .dispatch(Action::DismissUpdate(key))
            .expect("locked dismiss ignored");
        set_workspace_password_enabled(&supervisor, false);
        supervisor.poll_lock_state();
        let locked_state = updates::load_state(&config);
        assert_eq!(locked_state.phase, Phase::Idle);
        assert_eq!(locked_state.dismissed_version.as_deref(), Some("1.10.0"));

        assert!(supervisor.start_download(key));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first asset request held");
        let downloading = updates::load_state(&config);
        let id = match &downloading.phase {
            Phase::Downloading {
                id,
                received: 0,
                total: None,
            } => {
                assert_eq!(id.len(), 32);
                assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
                id.clone()
            }
            other => panic!("expected downloading phase, got {other:?}"),
        };
        assert_eq!(downloading.dismissed_version, None);

        assert!(!supervisor.start_download(stale_key));
        assert!(!supervisor.start_download(key)); // duplicate while first is in flight
        assert!(!supervisor.start_update_check(false));
        assert!(!updates::background_due(&config, updates::now_secs()));
        assert!(!Action::DownloadUpdate(key).allowed_when_locked());

        Control::new(config.clone())
            .send(Action::DownloadUpdate(key))
            .expect("tab one");
        Control::new(config.clone())
            .send(Action::DownloadUpdate(key))
            .expect("tab two");
        supervisor.process_pending().expect("duplicate tabs ignored");
        set_workspace_password_enabled(&supervisor, true);
        supervisor
            .dispatch(Action::DownloadUpdate(key))
            .expect("locked download ignored");
        supervisor
            .dispatch(Action::DismissUpdate(key))
            .expect("locked dismiss ignored");
        set_workspace_password_enabled(&supervisor, false);
        supervisor
            .dispatch(Action::DismissUpdate(stale_key))
            .expect("stale dismiss ignored");
        let in_flight = updates::load_state(&config);
        assert_eq!(in_flight.dismissed_version, None);
        assert!(matches!(&in_flight.phase, Phase::Downloading { id: active, .. } if active == &id));

        release_tx.send(()).expect("release asset response");
        let ready = wait_for_update_phase(&config, |phase| matches!(phase, Phase::Ready(_)));
        assert!(matches!(ready, Phase::Ready(_)));
        assert_eq!(std::fs::read(&exe)?, original);
        assert!(!supervisor.start_update_check(false), "checks do not start over Ready");

        set_workspace_password_enabled(&supervisor, true);
        supervisor
            .dispatch(Action::DownloadUpdate(key))
            .expect("locked ready ignored");
        supervisor
            .dispatch(Action::DismissUpdate(key))
            .expect("locked ready dismiss ignored");
        set_workspace_password_enabled(&supervisor, false);
        assert_eq!(updates::load_state(&config).phase, ready);
        assert_eq!(updates::load_state(&config).dismissed_version, None);

        supervisor
            .dispatch(Action::DismissUpdate(stale_key))
            .expect("stale dismiss ignored");
        assert_eq!(updates::load_state(&config).dismissed_version, None);
        supervisor
            .dispatch(Action::DismissUpdate(key))
            .expect("current dismiss");
        let dismissed = updates::load_state(&config);
        assert_eq!(dismissed.dismissed_version.as_deref(), Some("1.10.0"));
        assert_eq!(dismissed.phase, ready, "Later changes only dismissed_version");
        supervisor.shutdown().expect("shutdown");
        Ok(())
    }

    #[laravel::test(app = crate::testing::create)]
    async fn staged_release_survives_relaunch(app: laravel::Application) -> laravel::Result<()> {
        use crate::standalone::update_download;
        use crate::standalone::updates::{self, Phase, Target};

        let _guard = unit_guard();
        let legacy_dir = tempfile::tempdir()?;
        let legacy_config = legacy_dir.path().join("config");
        std::fs::create_dir_all(&legacy_config)?;
        std::fs::write(
            legacy_config.join(updates::UPDATES_FILE),
            br#"{"version":1,"dismissed_version":"1.9.0"}"#,
        )?;
        let legacy = updates::load_state(&legacy_config);
        assert_eq!(legacy.phase, Phase::Idle);

        let (dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        Settings::default().write(&roots.config, 0)?;
        let original = b"installed".to_vec();
        let (exe, payload) = update_install_fixture(dir.path(), &original)?;
        let target = Target::current().expect("target");
        let asset = target.asset_name();
        let key = updates::release_key("1.10.0").expect("key");
        let _http = update_fake_http(asset, &payload, laravel::http::client::response().body(payload.clone()));

        let mut opts = fast_opts();
        opts.executable = Some(exe.clone());
        let mut supervisor = start_fake_opts(roots.clone(), FakeLauncher::new(), opts.clone()).expect("start");
        supervisor.test_update_app = Some(app.clone());
        let config = supervisor.paths.config.clone();
        updates::save_state(
            &config,
            &updates::UpdateState {
                notice: Some(update_notice(asset)),
                last_attempt: Some(updates::now_secs()),
                ..Default::default()
            },
        )?;
        assert!(supervisor.start_download(key));
        let ready = wait_for_update_phase(&config, |phase| matches!(phase, Phase::Ready(_)));
        let stage = match ready {
            Phase::Ready(stage) => stage,
            other => panic!("expected ready phase, got {other:?}"),
        };
        assert_eq!(stage.version, "1.10.0");
        assert_eq!(std::fs::read(&exe)?, original);
        let stage_path = update_download::stage_dir(&exe, target, &stage.id)?;
        assert!(stage_path.is_dir(), "staged release prepared on disk");

        supervisor
            .dispatch(Action::DismissUpdate(key))
            .expect("dismiss current release");
        let dismissed = updates::load_state(&config);
        assert_eq!(dismissed.dismissed_version.as_deref(), Some("1.10.0"));
        assert!(matches!(dismissed.phase, Phase::Ready(_)));
        supervisor.shutdown().expect("shutdown");
        drop(supervisor);

        let mut relaunched = start_fake_opts(roots.clone(), FakeLauncher::new(), opts.clone()).expect("relaunch");
        relaunched.test_update_app = Some(app.clone());
        let reloaded = updates::load_state(&config);
        assert_eq!(reloaded.dismissed_version.as_deref(), Some("1.10.0"));
        match reloaded.phase {
            Phase::Ready(staged) => assert_eq!(staged, stage),
            other => panic!("ready release must survive relaunch, got {other:?}"),
        }
        assert!(stage_path.is_dir(), "valid staging survives relaunch");
        assert_eq!(std::fs::read(&exe)?, original, "startup never installs from Ready");
        relaunched.shutdown().expect("shutdown");
        drop(relaunched);

        std::fs::write(stage_path.join("asset"), b"damaged")?;
        let mut damaged = start_fake_opts(roots.clone(), FakeLauncher::new(), opts.clone()).expect("damaged boot");
        assert!(matches!(updates::load_state(&config).phase, Phase::Failed(_)));
        assert!(!stage_path.exists(), "damaged staging discarded for Retry");
        assert_eq!(std::fs::read(&exe)?, original);
        damaged.shutdown().expect("shutdown");
        drop(damaged);

        let partial_id = "a".repeat(32);
        let other_id = "b".repeat(32);
        let partial_path = update_download::stage_dir(&exe, target, &partial_id)?;
        let other_path = update_download::stage_dir(&exe, target, &other_id)?;
        std::fs::create_dir_all(&partial_path)?;
        std::fs::write(partial_path.join("asset.part"), b"partial")?;
        std::fs::create_dir_all(&other_path)?;
        std::fs::write(other_path.join("keep"), b"keep")?;
        updates::save_state(
            &config,
            &updates::UpdateState {
                notice: Some(update_notice(asset)),
                phase: Phase::Downloading {
                    id: partial_id.clone(),
                    received: 7,
                    total: Some(100),
                },
                ..Default::default()
            },
        )?;
        let mut recovered = start_fake_opts(roots.clone(), FakeLauncher::new(), opts.clone()).expect("recover boot");
        assert_eq!(updates::load_state(&config).phase, Phase::Idle);
        assert!(!partial_path.exists(), "matching abandoned partial removed");
        assert!(other_path.join("keep").is_file(), "unrelated staging untouched");
        recovered.shutdown().expect("shutdown");
        drop(recovered);

        updates::save_state(
            &config,
            &updates::UpdateState {
                notice: Some(update_notice(asset)),
                phase: Phase::Checking,
                ..Default::default()
            },
        )?;
        let mut cleared = start_fake_opts(roots, FakeLauncher::new(), opts).expect("clear checking boot");
        assert_eq!(updates::load_state(&config).phase, Phase::Idle);
        assert_eq!(std::fs::read(&exe)?, original);
        cleared.shutdown().expect("shutdown");
        Ok(())
    }

    #[laravel::test(app = crate::testing::create)]
    async fn failed_download_persists_failure_reason(app: laravel::Application) -> laravel::Result<()> {
        use crate::standalone::updates::{self, Failure, Phase, Target};

        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        Settings::default().write(&roots.config, 0)?;
        let original = b"installed".to_vec();
        let (exe, payload) = update_install_fixture(dir.path(), &original)?;
        let asset = Target::current().expect("target").asset_name();
        let key = updates::release_key("1.10.0").expect("key");
        let _http = update_fake_http(asset, &payload, "corrupt");

        let mut opts = fast_opts();
        opts.executable = Some(exe.clone());
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts.clone()).expect("start");
        supervisor.test_update_app = Some(app.clone());
        let config = supervisor.paths.config.clone();
        updates::save_state(
            &config,
            &updates::UpdateState {
                notice: Some(update_notice(asset)),
                last_attempt: Some(updates::now_secs()),
                ..Default::default()
            },
        )?;
        assert!(supervisor.start_download(key));
        let failed = wait_for_update_phase(&config, |phase| matches!(phase, Phase::Failed(_)));
        assert_eq!(failed, Phase::Failed(Failure::Integrity));
        assert_eq!(std::fs::read(&exe)?, original);
        supervisor.shutdown().expect("shutdown");
        Ok(())
    }

    #[test]
    fn only_install_drains_for_an_update() {
        use crate::standalone::updates::{self, Phase};
        let _guard = unit_guard();
        let key = updates::release_key("1.10.0").expect("key");

        let fixture = UpdateDrainFixture::new().expect("fixture");
        let mut supervisor = fixture.start().expect("start");

        supervisor.dispatch(Action::Restart).expect("plain restart");
        assert!(supervisor.is_draining());
        assert!(supervisor.pending_update.is_none());
        drive_drain(&mut supervisor);
        assert!(!supervisor.stopped, "plain restart resumes service");
        let launches_after_plain_restart = usize::from(fixture.stage_dir.join("helper").exists());
        assert_eq!(launches_after_plain_restart, 0);
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Ready(fixture.stage.clone()),
            "ordinary restart never installs a ready update"
        );

        supervisor
            .dispatch(Action::InstallUpdate([1, 9, 0]))
            .expect("stale key ignored");
        assert!(!supervisor.is_draining() && supervisor.pending_update.is_none());

        set_workspace_password_enabled(&supervisor, true);
        supervisor
            .dispatch(Action::InstallUpdate(key))
            .expect("locked install ignored");
        assert!(!supervisor.is_draining() && supervisor.pending_update.is_none() && !supervisor.pending_restart);
        set_workspace_password_enabled(&supervisor, false);

        supervisor.pending_storage = Some(StorageOperation::Clear);
        supervisor
            .dispatch(Action::InstallUpdate(key))
            .expect("busy install ignored");
        assert!(!supervisor.is_draining() && supervisor.pending_update.is_none() && !supervisor.pending_restart);
        supervisor.pending_storage = None;

        crate::standalone::settings::Settings::apply_general(&fixture.roots.config, |settings| {
            settings.update_checks_enabled = false
        })
        .expect("disable update checks");
        supervisor
            .dispatch(Action::InstallUpdate(key))
            .expect("disabled install ignored");
        assert!(!supervisor.is_draining() && supervisor.pending_update.is_none());
        crate::standalone::settings::Settings::apply_general(&fixture.roots.config, |settings| {
            settings.update_checks_enabled = true
        })
        .expect("enable update checks");

        let asset = fixture.stage_dir.join("asset");
        let original_asset = std::fs::read(&asset).expect("asset");
        std::fs::write(&asset, b"tampered").expect("tamper asset");
        supervisor
            .dispatch(Action::InstallUpdate(key))
            .expect("tampered staged bytes ignored");
        assert!(!supervisor.is_draining() && supervisor.pending_update.is_none());
        std::fs::write(&asset, original_asset).expect("restore asset");

        supervisor
            .dispatch(Action::InstallUpdate(key))
            .expect("valid install request drains");
        assert!(supervisor.is_draining());
        assert_eq!(supervisor.pending_update.as_ref(), Some(&fixture.stage));
        assert!(supervisor.pending_restart);
        assert!(supervisor.status().busy);

        for action in [
            Action::Restart,
            Action::DownloadUpdate(key),
            Action::DismissUpdate(key),
            Action::CheckUpdates,
            Action::ExportWorkspace,
            Action::InspectWorkspace,
            Action::ConfirmRestore,
            Action::Relocate(storage::StorageKind::Cache),
            Action::ClearCache,
        ] {
            supervisor.dispatch(action).expect("blocked competing action");
            assert!(supervisor.is_draining(), "{action:?} kept drain state");
            assert_eq!(
                supervisor.pending_update.as_ref(),
                Some(&fixture.stage),
                "{action:?} did not alter pending update"
            );
            assert!(supervisor.pending_restart);
        }

        supervisor.dispatch(Action::Quit).expect("quit cancels update");
        assert!(supervisor.pending_update.is_none() && !supervisor.pending_restart);
        drive_drain(&mut supervisor);
        assert!(supervisor.stopped);
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Ready(fixture.stage.clone()),
            "Quit during update drain never installs"
        );
        let launches_after_quit = usize::from(fixture.stage_dir.join("helper").exists());
        assert_eq!(launches_after_quit, 0);
        drop(supervisor);

        let force_fixture = UpdateDrainFixture::new().expect("force fixture");
        let mut forced = force_fixture.start().expect("start force");
        forced.dispatch(Action::InstallUpdate(key)).expect("install request");
        assert!(forced.is_draining() && forced.pending_update.is_some());
        forced.dispatch(Action::ForceQuit).expect("force quit");
        assert!(forced.stopped && !forced.is_draining());
        assert!(forced.pending_update.is_none() && !forced.pending_restart);
        assert_eq!(
            updates::load_state(&force_fixture.roots.config).phase,
            Phase::Ready(force_fixture.stage.clone()),
            "ForceQuit clears pending update without installing"
        );
        let launches_after_force = usize::from(force_fixture.stage_dir.join("helper").exists());
        assert_eq!(launches_after_force, 0);
    }

    #[test]
    fn old_child_blocks_update_handoff() {
        use crate::standalone::updates::{self, Failure, Phase};
        let _guard = unit_guard();
        let fixture = UpdateDrainFixture::new().expect("fixture");
        let mut supervisor = fixture.start().expect("start");
        supervisor.shutdown().expect("shutdown");
        let sleeper = ProcCommand::new(std::env::current_exe().expect("test exe"))
            .args([
                "standalone::supervisor::tests::descendant_sleeper_helper",
                "--exact",
                "--nocapture",
            ])
            .env("CV_TEST_DESCENDANT_SLEEPER", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn same-exe descendant");
        let pid = sleeper.id();
        let started = process_started(pid);
        assert!(started != 0, "sleeper start time");
        let result = supervisor.finish_update(fixture.stage.clone());
        sigterm(pid);
        let mut sleeper = sleeper;
        let _ = sleeper.wait();
        assert!(
            result.is_err(),
            "unconfirmed old child blocks update handoff: {result:?}"
        );
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Failed(Failure::Install),
            "failed pre-handoff drain reports failure for fresh retry"
        );
        assert!(
            !fixture
                .roots
                .data
                .join("backups/update")
                .join(&fixture.stage.id)
                .exists(),
            "no recovery or replacement work starts while old child remains"
        );
    }

    #[test]
    fn failed_backup_keeps_current_install() -> Result<(), Box<dyn std::error::Error>> {
        use crate::standalone::updates::{self, Failure, Phase, Target};

        let _guard = unit_guard();
        let (dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        add_backup_profiles(&roots, true);
        Settings::default().write(&roots.config, 0)?;
        std::fs::create_dir_all(Paths::resolve(&roots, &Settings::default())?.backups)?;
        let (exe, stage, stage_dir, _payload) = ready_update_fixture(dir.path()).expect("ready fixture");
        let asset = Target::current().expect("target").asset_name();
        updates::save_state(
            &roots.config,
            &updates::UpdateState {
                version: 1,
                notice: Some(update_notice(asset)),
                phase: Phase::Ready(stage.clone()),
                ..Default::default()
            },
        )?;

        let mut opts = fast_opts();
        opts.executable = Some(exe.clone());
        let mut supervisor = start_fake_opts(roots.clone(), FakeLauncher::new(), opts).expect("start");
        supervisor.shutdown().expect("stop before handoff");

        let result = supervisor.finish_update(stage.clone());
        assert!(
            matches!(result, Ok(false)),
            "failed backup resumes current service: {result:?}"
        );
        let failed = updates::load_state(&roots.config);
        assert_eq!(failed.phase, Phase::Failed(Failure::Backup));
        let failed_id = stage.id.clone();
        let recovery = supervisor.paths.backups.join("update").join(&failed_id);
        let failed_snapshot = recovery.join("database.sqlite");
        let failed_profile = recovery.join("profiles/profile-1.json");
        assert!(failed_snapshot.is_file() && failed_profile.is_file());
        assert!(!recovery.join("profiles/profile-2.json").exists());
        let launches_after_failed_backup = usize::from(stage_dir.join("helper").exists());
        assert_eq!(launches_after_failed_backup, 0);
        assert!(
            !supervisor.stopped && supervisor.services.len() == 4,
            "current install resumed"
        );

        // A retry is a fresh prepared attempt with a new ID and new snapshot;
        // the failed attempt's recovery files stay untouched.
        supervisor.shutdown().expect("stop resumed generation");
        let retry_id = "f".repeat(32);
        let retry_stage_dir =
            crate::standalone::update_download::stage_dir(&exe, Target::current().expect("target"), &retry_id)
                .expect("retry stage dir");
        std::fs::rename(&stage_dir, &retry_stage_dir)?;
        let mut retry_stage = stage.clone();
        retry_stage.id = retry_id.clone();
        updates::save_state(
            &roots.config,
            &updates::UpdateState {
                version: 1,
                notice: Some(update_notice(asset)),
                phase: Phase::Ready(retry_stage.clone()),
                ..Default::default()
            },
        )?;
        let retry = supervisor.finish_update(retry_stage);
        assert!(matches!(retry, Ok(false)), "failed retry backup resumes: {retry:?}");
        let retry_recovery = supervisor.paths.backups.join("update").join(&retry_id);
        assert_ne!(failed_id, retry_id);
        assert!(retry_recovery.join("database.sqlite").is_file());
        assert!(retry_recovery.join("profiles/profile-1.json").is_file());
        assert!(failed_snapshot.is_file() && failed_profile.is_file());
        supervisor.shutdown().expect("shutdown");
        Ok(())
    }

    #[test]
    fn cleanup_retry_on_next_boot_allows_next_check() -> Result<(), Box<dyn std::error::Error>> {
        use crate::standalone::settings;
        use crate::standalone::update_download;
        use crate::standalone::update_install;
        use crate::standalone::updates::{self, Phase, Stage, Target};
        use std::os::unix::fs::PermissionsExt as _;

        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        Settings::default().write(&roots.config, 0)?;
        settings::ensure_installation(&roots.config).expect("installation marker");
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        let target = Target::current().expect("target");
        let id = "c".repeat(32);
        let installed = if matches!(target, Target::MacArm64 | Target::MacX64) {
            paths.data.join("Applications/CV.app/Contents/MacOS/cv-rust")
        } else {
            paths.data.join("Applications/CV")
        };
        std::fs::create_dir_all(installed.parent().expect("parent")).expect("install parent");
        std::fs::write(&installed, b"installed fixture").expect("installed fixture");
        let stage_dir = update_download::stage_dir(&installed, target, &id).expect("stage dir");
        std::fs::create_dir_all(&stage_dir).expect("stage dir create");
        std::fs::write(stage_dir.join("asset"), b"asset").expect("asset");
        std::fs::write(stage_dir.join("helper"), b"helper").expect("helper");
        let recovery = paths.backups.join("update").join(&id);
        let profiles = recovery.join("profiles");
        std::fs::create_dir_all(&profiles).expect("profiles");
        let snapshot = recovery.join("database.sqlite");
        std::fs::write(&snapshot, b"snapshot").expect("snapshot");
        std::fs::write(profiles.join("profile-1.json"), b"{}").expect("profile");
        std::fs::write(
            paths.backups.join(crate::standalone::database::RECOVERY_FILE),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "state": "complete",
                "old_version": "0.1.2",
                "database": paths.database.to_string_lossy(),
                "snapshot": snapshot.to_string_lossy(),
            }))
            .expect("recovery json"),
        )
        .expect("recovery file");
        let install = update_install::Install {
            stage: Stage {
                id: id.clone(),
                version: "1.10.0".into(),
                asset: target.asset_name().into(),
                sha256: [0; 32],
            },
            executable: installed,
            installation_id: settings::installation_id(&paths.config).expect("installation id"),
            database: paths.database.clone(),
            backups: paths.backups.clone(),
            owner_pid: 1,
            owner_started: 1,
        };
        updates::save_state(
            &paths.config,
            &updates::UpdateState {
                version: 1,
                last_attempt: Some(updates::now_secs() - 200_000),
                notice: Some(update_notice(target.asset_name())),
                phase: Phase::Installing {
                    install: install.clone(),
                    helper_pid: 1,
                    helper_started: 1,
                },
                ..Default::default()
            },
        )
        .expect("state");
        let update_root = paths.backups.join("update");
        let original_mode = std::fs::metadata(&update_root).expect("mode").permissions().mode() & 0o777;
        std::fs::set_permissions(&update_root, std::fs::Permissions::from_mode(0o555)).expect("lock cleanup root");
        let blocked = update_install::complete(&paths, &install);
        assert!(blocked.is_err(), "locked cleanup leaves record for retry: {blocked:?}");
        let pending = updates::load_state(&paths.config);
        assert!(matches!(pending.phase, Phase::Installed { .. }));
        assert_eq!(pending.cleanup.as_ref(), Some(&install));
        assert!(
            !updates::background_due(&paths.config, updates::now_secs()),
            "pending cleanup blocks another transfer"
        );
        std::fs::set_permissions(&update_root, std::fs::Permissions::from_mode(original_mode))
            .expect("unlock cleanup root");

        let mut supervisor = start_fake_opts(roots.clone(), FakeLauncher::new(), fast_opts()).expect("next launch");
        let after = updates::load_state(&paths.config);
        match &after.phase {
            Phase::Installed { id: current, .. } => assert_eq!(current, &id),
            other => panic!("expected confirmed Installed version after cleanup retry: {other:?}"),
        }
        assert_eq!(after.cleanup, None);
        assert!(!stage_dir.exists() && !recovery.exists());
        assert_eq!(
            crate::standalone::database::recorded_snapshot(&paths).expect("recorded snapshot"),
            None
        );
        assert!(
            updates::background_due(&paths.config, updates::now_secs()),
            "subsequent update check becomes due again after cleanup is confirmed"
        );
        supervisor.shutdown().expect("shutdown");
        Ok(())
    }

    #[test]
    fn update_check_guard_releases_on_drop_and_unwind() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let running = std::sync::Arc::new(AtomicBool::new(true));
        drop(UpdateCheckGuard(running.clone()));
        assert!(!running.load(Ordering::SeqCst));

        running.store(true, Ordering::SeqCst);
        let flag = running.clone();
        let panicked = std::panic::catch_unwind(move || {
            let _guard = UpdateCheckGuard(flag);
            panic!("simulated check panic");
        });
        assert!(panicked.is_err());
        assert!(
            !running.load(Ordering::SeqCst),
            "panic must not wedge the single-flight flag"
        );
    }

    fn sleep_child() -> Child {
        ProcCommand::new("/bin/sleep").arg("30").spawn().expect("sleep stub")
    }

    fn exited_child() -> Child {
        ProcCommand::new("/usr/bin/true").spawn().expect("true stub")
    }

    fn pid_alive(pid: u32) -> bool {
        ProcCommand::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[derive(Default)]
    struct FakeShared {
        spawned: Vec<(Role, u32, Option<u16>, PathBuf)>,
        descendant_pid: Option<u32>,
        terminated: Vec<Role>,
        fail_http: bool,
        fail_http_remaining: usize,
        fail_recover: bool,
        unready_role: Option<Role>,
        recover_calls: usize,
    }

    struct FakeLauncher {
        shared: std::sync::Arc<std::sync::Mutex<FakeShared>>,
        fail_role: Option<Role>,
        http_exits_remaining: usize,
        http_exit_delay: Option<Duration>,
        spawn_sleeper_descendant: bool,
        sleeper_spawned: bool,
    }

    impl FakeLauncher {
        fn new() -> Self {
            Self {
                shared: std::sync::Arc::new(std::sync::Mutex::new(FakeShared::default())),
                fail_role: None,
                http_exits_remaining: 0,
                http_exit_delay: None,
                spawn_sleeper_descendant: false,
                sleeper_spawned: false,
            }
        }

        fn shared_handle(&self) -> std::sync::Arc<std::sync::Mutex<FakeShared>> {
            self.shared.clone()
        }
    }

    impl Launcher for FakeLauncher {
        fn spawn(
            &mut self,
            role: Role,
            config: &ChildConfig,
            _liveness: Option<&Liveness>,
            register: &child::RegisterFn,
        ) -> Result<Child, StandaloneError> {
            if self.fail_role == Some(role) {
                return Err(StandaloneError::BootFailed);
            }
            if role == Role::Http {
                let mut shared = self.shared.lock().expect("fake lock");
                if shared.fail_http || shared.fail_http_remaining > 0 {
                    if shared.fail_http_remaining > 0 {
                        shared.fail_http_remaining -= 1;
                    }
                    return Err(StandaloneError::BootFailed);
                }
            }
            if self.spawn_sleeper_descendant && !self.sleeper_spawned {
                self.sleeper_spawned = true;
                let sleeper = ProcCommand::new(std::env::current_exe().expect("test exe"))
                    .args([
                        "standalone::supervisor::tests::descendant_sleeper_helper",
                        "--exact",
                        "--nocapture",
                    ])
                    .env("CV_TEST_DESCENDANT_SLEEPER", "1")
                    .spawn()
                    .expect("spawn sleeper descendant");
                self.shared.lock().expect("fake lock").descendant_pid = Some(sleeper.id());
                std::mem::forget(sleeper);
            }
            let child = if role == Role::Http && self.http_exits_remaining > 0 {
                self.http_exits_remaining -= 1;
                match self.http_exit_delay {
                    Some(delay) => ProcCommand::new("/bin/sh")
                        .args(["-c", &format!("sleep {}", delay.as_secs_f64())])
                        .spawn()
                        .expect("delayed-exit stub"),
                    None => exited_child(),
                }
            } else {
                sleep_child()
            };
            let port = config
                .overrides
                .iter()
                .find(|(key, _)| key == "SERVER_PORT")
                .and_then(|(_, value)| value.parse().ok());
            if let Some(parent) = config.config_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let persisted = config.persisted_payload().unwrap_or_default();
            let _ = std::fs::write(&config.config_file, persisted);
            self.shared
                .lock()
                .expect("fake lock")
                .spawned
                .push((role, child.id(), port, config.config_file.clone()));
            // Real workers signal post-boot readiness through the
            // per-role ready file; emulate unless this role is the
            // configured never-ready failure.
            if matches!(role, Role::Queue | Role::Scheduler)
                && self.shared.lock().expect("fake lock").unready_role != Some(role)
                && let Some((_, ready)) = config.overrides.iter().find(|(key, _)| key == child::READY_FILE_ENV)
                && let Some(parent) = Path::new(ready).parent()
            {
                let _ = std::fs::create_dir_all(parent);
                let _ = std::fs::write(ready, b"ready\n");
            }
            register(&child, role.name())?;
            Ok(child)
        }

        fn recover(
            &mut self,
            _config: &ChildConfig,
            _liveness: Option<&Liveness>,
            _register: &child::RegisterFn,
        ) -> Result<(), StandaloneError> {
            let mut shared = self.shared.lock().expect("fake lock");
            shared.recover_calls += 1;
            if shared.fail_recover {
                Err(StandaloneError::BootFailed)
            } else {
                Ok(())
            }
        }

        fn terminate(&mut self, role: Role, child: &mut Child) -> bool {
            self.shared.lock().expect("fake lock").terminated.push(role);
            sigterm(child.id())
        }
    }

    fn fast_opts() -> SupervisorOpts {
        SupervisorOpts {
            readiness_timeout: Duration::from_secs(2),
            poll_interval: Duration::from_millis(10),
            drain: [Duration::from_millis(300); 4],
            teardown_grace: Duration::from_millis(300),
            descendant_grace: Duration::from_millis(50),
            skip_network_readiness: true,
            skip_database_initialize: true,
            generation_attempts: 3,
            old_children_timeout: Duration::from_millis(300),
            server: None,
            shutdown_signal: None,
            executable: None,
            privileged: None,
            display: None,
            browser_probe: false,
        }
    }

    fn server_config() -> ServerConfig {
        ServerConfig::parse(
            "https://cv.example.com",
            Some("https://browser.example.com"),
            Some("file"),
        )
        .expect("server config")
    }

    /// Ready installation + matching owner marker + minimal healthy owner DB,
    /// so server-mode boots can pass the read-only owner gate under FakeLauncher.
    fn prepare_server_owner(roots: &Roots) -> String {
        settings::ensure_installation(&roots.config).expect("installation");
        settings::mark_installation_ready(&roots.config).expect("ready installation");
        let installation_id = settings::installation_id(&roots.config).expect("installation id");
        server::write_owner(&roots.config, &installation_id).expect("owner marker");
        let paths = Paths::resolve(roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(paths.database.parent().expect("db parent")).expect("db dir");
        let db = rusqlite::Connection::open(&paths.database).expect("db");
        db.execute_batch(
            "CREATE TABLE local_workspaces (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, \
             password_enabled INTEGER NOT NULL, session_epoch INTEGER NOT NULL); \
             CREATE TABLE users (id INTEGER PRIMARY KEY, role TEXT NOT NULL, password TEXT NOT NULL); \
             CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, \
             last_activity INTEGER NOT NULL, payload TEXT NOT NULL DEFAULT '{}'); \
             INSERT INTO local_workspaces VALUES (1, 1, 1, 0);",
        )
        .expect("schema");
        let hash = format!("$2y$10${}", "x".repeat(53));
        db.execute(
            "INSERT INTO users (id, role, password) VALUES (1, 'admin', ?1)",
            [&hash],
        )
        .expect("owner row");
        installation_id
    }

    fn env_of(config: &ChildConfig) -> std::collections::HashMap<&str, &str> {
        config
            .overrides
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect()
    }

    fn assert_server_env_matrix(env: &std::collections::HashMap<&str, &str>, installation_id: &str, subject: &str) {
        let suffix: String = installation_id.chars().take(16).collect();
        let cookie = format!("__Host-cv_{suffix}");
        assert_eq!(env["STANDALONE_SERVER"], "true", "{subject}");
        assert_eq!(env["APP_URL"], "https://cv.example.com", "{subject}");
        assert_eq!(env["APP_ENV"], "production", "{subject}");
        assert_eq!(env["APP_DEBUG"], "false", "{subject}");
        assert_eq!(env["SERVER_HOST"], "127.0.0.1", "{subject}");
        assert_eq!(env["SERVER_PORT"], "49737", "{subject}");
        assert_eq!(env["REVERB_SERVER_HOST"], "127.0.0.1", "{subject}");
        assert_eq!(env["REVERB_SERVER_PORT"], "49738", "{subject}");
        assert_eq!(env["REVERB_HOST"], "127.0.0.1", "{subject}");
        assert_eq!(env["REVERB_PORT"], "49738", "{subject}");
        assert_eq!(env["REVERB_SCHEME"], "http", "{subject}");
        assert_eq!(env["REVERB_APP_ALLOWED_ORIGINS"], "cv.example.com", "{subject}");
        assert_eq!(env["BROWSER_DEBUG_PORT"], "49739", "{subject}");
        assert_eq!(env["SESSION_SECURE_COOKIE"], "true", "{subject}");
        assert_eq!(env["SESSION_COOKIE"], cookie, "{subject}");
        assert_eq!(env["SESSION_HTTP_ONLY"], "true", "{subject}");
        assert_eq!(env["SESSION_PATH"], "/", "{subject}");
        assert_eq!(env["SESSION_SAME_SITE"], "strict", "{subject}");
        assert_eq!(env["SESSION_EXPIRE_ON_CLOSE"], "false", "{subject}");
        assert_eq!(env["SESSION_LIFETIME"], "1440", "{subject}");
        assert_eq!(env["SESSION_DRIVER"], "database", "{subject}");
        assert_eq!(env["CACHE_STORE"], "database", "{subject}");
        assert_eq!(env["QUEUE_CONNECTION"], "database", "{subject}");
        assert_eq!(env["WORKFLOW_STORE"], "database", "{subject}");
        assert_eq!(env["BROADCAST_CONNECTION"], "reverb", "{subject}");
        assert_eq!(
            env["STANDALONE_REMOTE_BROWSER_URL"], "https://browser.example.com",
            "{subject}"
        );
        assert_eq!(env["STANDALONE_ATTEMPT"], "0", "{subject}");
        assert!(env.contains_key("STANDALONE_GENERATION"), "{subject}");
        assert!(!env.contains_key("SESSION_DOMAIN"), "{subject}");
    }

    fn assert_server_role_configs(role_configs: &[(Role, ChildConfig)], installation_id: &str) {
        assert_eq!(role_configs.len(), 4);
        for (role, config) in role_configs {
            let env = env_of(config);
            assert_server_env_matrix(&env, installation_id, &format!("{role:?}"));
            assert_eq!(
                config.overrides.len(),
                unique_override_keys(config),
                "no duplicate overrides for {role:?}"
            );
        }
    }

    fn assert_persisted_server_locator(path: &Path, installation_id: &str) {
        let text = std::fs::read_to_string(path).expect("persisted locator");
        let json: serde_json::Value = serde_json::from_str(&text).expect("locator json");
        let overrides = json["overrides"].as_array().expect("locator overrides");
        let env: std::collections::HashMap<&str, &str> = overrides
            .iter()
            .map(|pair| {
                let pair = pair.as_array().expect("override pair");
                (
                    pair[0].as_str().expect("override key"),
                    pair[1].as_str().expect("override value"),
                )
            })
            .collect();
        assert_eq!(
            env.len(),
            overrides.len(),
            "locator has duplicate keys: {}",
            path.display()
        );
        assert_server_env_matrix(&env, installation_id, &path.display().to_string());
        assert!(!env.contains_key("AI_API_KEY"), "{}", path.display());
        assert!(!env.contains_key(child::READY_FILE_ENV), "{}", path.display());
    }

    fn unique_override_keys(config: &ChildConfig) -> usize {
        let mut keys: Vec<&str> = config.overrides.iter().map(|(key, _)| key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        keys.len()
    }

    fn temp_roots() -> (tempfile::TempDir, Roots) {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let roots = Roots {
            config: home.join("config"),
            data: home.join("data"),
            cache: home.join("cache"),
            logs: home.join("logs"),
        };
        (dir, roots)
    }

    struct NoopOpener;

    impl BrowserOpener for NoopOpener {
        fn open_destination(
            &mut self,
            _config: &Path,
            _generation: &str,
            _ports: &Ports,
            _database: &Path,
            _destination: Destination,
        ) {
        }
    }

    struct CountingOpener {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl BrowserOpener for CountingOpener {
        fn open_destination(
            &mut self,
            _config: &Path,
            _generation: &str,
            _ports: &Ports,
            _database: &Path,
            _destination: Destination,
        ) {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn counting_opener() -> (Box<dyn BrowserOpener>, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (Box::new(CountingOpener { calls: calls.clone() }), calls)
    }

    fn start_fake(roots: Roots, launcher: FakeLauncher) -> Result<Supervisor, StandaloneError> {
        Supervisor::start_inner(roots, Box::new(launcher), Box::new(NoopOpener), fast_opts())
    }

    #[test]
    fn open_actions_refused_while_draining() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let (opener, calls) = counting_opener();
        let mut supervisor =
            Supervisor::start_inner(roots, Box::new(FakeLauncher::new()), opener, fast_opts()).expect("fake start");
        supervisor.begin_drain();
        for action in [
            Action::OpenDashboard,
            Action::OpenCv,
            Action::OpenSettings,
            Action::ShowUpdate,
        ] {
            supervisor.dispatch(action).expect("refused open");
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "draining supervisor never opens a doomed ticket URL"
        );
        supervisor.force_quit();
    }

    #[test]
    fn automation_browser_settings_use_effective_debug_port_and_profile() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut supervisor = start_fake(roots, FakeLauncher::new()).expect("fake start");
        supervisor.ports = Ports {
            chrome: 51_234,
            ..supervisor.ports.clone()
        };
        let browser = supervisor.automation_browser_settings().expect("browser settings");
        assert_eq!(
            browser.debug_port, 51_234,
            "tray automation browser must use the effective Chrome debug port"
        );
        assert_eq!(
            browser.profile_dir, supervisor.paths.browser_profile,
            "tray automation browser must share the app browser profile"
        );
        assert_ne!(
            supervisor.loaded_settings().ports.chrome,
            51_234,
            "effective fallback port differs from the stored preference"
        );
        supervisor.shutdown().expect("shutdown");
    }

    fn check_request(command: BrowserProbeCommand) -> BrowserProbeRequest {
        match command {
            BrowserProbeCommand::Check(request) => *request,
            BrowserProbeCommand::Shutdown => panic!("expected probe check"),
        }
    }

    #[test]
    fn server_boot_tolerates_unavailable_file_credentials_and_keeps_reference() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let installation_id = prepare_server_owner(&roots);
        let endpoint = "https://provider.example/v1";
        let mut prefs = Settings::load(&roots.config).unwrap_or_default();
        prefs.ai = Some(settings::AiPreferences {
            provider: crate::config::services::AiProvider::Custom,
            model: "model-a".into(),
            endpoint: Some(endpoint.into()),
            effort: None,
            session_id: None,
            evaluation_timeout_seconds: 300,
            credential_ref: Some("existing-ref".into()),
        });
        prefs.write(&roots.config, prefs.revision).expect("settings");

        let credentials_root = roots.config.join("credentials");
        std::fs::create_dir(&credentials_root).expect("credentials root");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&credentials_root, std::fs::Permissions::from_mode(0o755))
                .expect("loose credentials root");
        }

        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.display = Some(None);
        let mut supervisor =
            start_fake_opts(roots, launcher, opts).expect("file credential root failure must not abort server boot");
        let spawned = shared.lock().expect("fake lock").spawned.clone();
        assert_eq!(spawned.len(), 4, "all serving roles start: {spawned:?}");
        assert!(spawned.iter().any(|(role, ..)| *role == Role::Http));

        let account = credentials::account_for(
            &installation_id,
            crate::config::services::AiProvider::Custom,
            endpoint,
            "existing-ref",
        );
        let state = supervisor.credentials.state(&account).expect("unavailable state");
        assert!(state.unavailable && !state.has_key);
        let recovery = state.recovery.expect("recovery copy");
        assert!(
            !recovery.contains(&supervisor.paths.config.to_string_lossy().into_owned()),
            "recovery leaked config path: {recovery}"
        );
        assert!(matches!(
            supervisor.credentials.set(&account, "new-secret-canary", false),
            Err(crate::standalone::credentials::CredentialError::Unavailable)
        ));
        let saved = Settings::load(&supervisor.paths.config).expect("settings");
        assert_eq!(
            saved.ai.as_ref().and_then(|ai| ai.credential_ref.as_deref()),
            Some("existing-ref"),
            "stored reference survives unavailable startup"
        );
        let env = credentials::ai_child_env(&saved, &*supervisor.credentials, &installation_id, Role::Queue);
        assert!(
            env.iter().all(|(name, _)| name != "AI_API_KEY"),
            "AI key is disabled while credentials are unavailable: {env:?}"
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn server_boot_ensures_private_browser_profile() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let _ = prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(&paths.browser_profile).expect("loose profile dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&paths.browser_profile, std::fs::Permissions::from_mode(0o755))
                .expect("loose profile mode");
        }
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts).expect("server start");
        assert!(supervisor.paths.browser_profile.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for dir in [
                &supervisor.paths.browser_profile,
                &supervisor.paths.cache,
                &supervisor.paths.documents,
                &supervisor.paths.media,
            ] {
                let mode = std::fs::symlink_metadata(dir)
                    .expect("runtime dir")
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o700, "{} must be private", dir.display());
            }
        }
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn browser_health_reports_missing_chrome_before_missing_display() {
        let _guard = unit_guard();
        let dir = tempfile::tempdir().expect("tempdir");
        let prefs = Settings {
            browser_executable: Some(dir.path().join("missing-chrome")),
            ..Settings::default()
        };
        let request = BrowserProbeRequest {
            settings: prefs,
            profile: dir.path().join("profile"),
            port: 49_739,
            display: None,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let check = runtime.block_on(run_browser_health_check(request));
        assert_eq!(check.state, BrowserState::Missing);
        assert!(!check.running);
        assert_eq!(check.display, None);
    }

    fn manual_browser_probe() -> (
        BrowserProbe,
        std::sync::mpsc::Receiver<BrowserProbeCommand>,
        std::sync::mpsc::Sender<BrowserCheck>,
    ) {
        let (commands_tx, commands_rx) = std::sync::mpsc::channel();
        let (results_tx, results_rx) = std::sync::mpsc::channel();
        (
            BrowserProbe {
                commands: commands_tx,
                results: results_rx,
                handle: None,
            },
            commands_rx,
            results_tx,
        )
    }

    #[test]
    fn browser_probe_schedule_is_bounded_and_retry_resets_backoff() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.display = Some(Some(":1".into()));
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts).expect("server fake start");
        assert!(supervisor.locked, "no owner session is signed in");
        let (probe, commands, results) = manual_browser_probe();
        supervisor.browser_probe = Some(probe);
        supervisor.browser_failures = 0;
        supervisor.browser_check_running = false;
        supervisor.browser_retry_at = Some(Instant::now());

        let start = Instant::now();
        supervisor.poll_browser_health_at(start);
        let first = check_request(commands.try_recv().expect("first check starts immediately"));
        assert_eq!(first.display.as_deref(), Some(":1"));
        assert_eq!(first.profile, supervisor.paths.browser_profile);
        assert_eq!(first.port, 49_739);
        assert!(supervisor.browser_check_running);
        supervisor.poll_browser_health_at(start + Duration::from_secs(1));
        assert!(commands.try_recv().is_err(), "one check at a time");

        // Explicit Retry while a check is in flight does not overlap it; the
        // immediate follow-up runs once the in-flight result returns.
        supervisor.dispatch(Action::Retry).expect("retry");
        assert!(supervisor.browser_reset_pending);
        assert!(commands.try_recv().is_err(), "retry never overlaps a check");
        let ready = BrowserCheck {
            running: true,
            state: BrowserState::Ready,
            display: Some(":1".into()),
        };
        results.send(ready.clone()).expect("ready result");
        supervisor.poll_browser_health_at(start + Duration::from_secs(2));
        assert_eq!(supervisor.status().browser, ready);
        assert!(supervisor.locked, "browser health runs while locked");
        let _ = commands.try_recv().expect("retry triggers an immediate check");

        // Repeated failures back off 30s, 60s, 120s, 240s and cap at 5 minutes.
        let failure = BrowserCheck {
            running: false,
            state: BrowserState::Unavailable,
            display: Some(":1".into()),
        };
        let mut completion = start + Duration::from_secs(2);
        results.send(failure.clone()).expect("failure result");
        supervisor.poll_browser_health_at(completion);
        for expected_secs in [30_u64, 60, 120, 240, 300, 300] {
            let due = completion + Duration::from_secs(expected_secs);
            supervisor.poll_browser_health_at(due - Duration::from_millis(1));
            assert!(
                commands.try_recv().is_err(),
                "check waits {expected_secs}s before retrying"
            );
            supervisor.poll_browser_health_at(due);
            let check = check_request(commands.try_recv().expect("check runs at backoff deadline"));
            assert_eq!(check.display.as_deref(), Some(":1"));
            completion = due;
            results.send(failure.clone()).expect("failure result");
            supervisor.poll_browser_health_at(completion);
        }
        supervisor.poll_browser_health_at(completion + Duration::from_secs(299));
        assert!(commands.try_recv().is_err(), "retry ceiling holds at five minutes");
        assert_eq!(supervisor.browser_check, failure);

        // Explicit Retry resets the ceiling backoff immediately.
        supervisor.dispatch(Action::Retry).expect("retry after ceiling");
        let _ = commands.try_recv().expect("explicit retry resets backoff immediately");
        let reset_at = Instant::now();
        results.send(ready.clone()).expect("ready result");
        supervisor.poll_browser_health_at(reset_at);
        assert_eq!(supervisor.status().browser, ready);
        assert_eq!(supervisor.browser_failures, 0);
        supervisor.poll_browser_health_at(reset_at + Duration::from_secs(29));
        assert!(commands.try_recv().is_err());
        supervisor.poll_browser_health_at(reset_at + Duration::from_secs(30));
        let _ = commands.try_recv().expect("normal 30s cadence resumes");

        let status = supervisor.status();
        assert!(status.browser.running);
        assert_eq!(status.browser.state, BrowserState::Ready);
        assert_eq!(status.browser.display.as_deref(), Some(":1"));
        let text = std::fs::read_to_string(supervisor.generation_dir.join(crate::standalone::control::STATUS_FILE))
            .expect("status json");
        let value: serde_json::Value = serde_json::from_str(&text).expect("status value");
        let browser = value["browser"].as_object().expect("browser status object");
        let mut keys: Vec<&str> = browser.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["display", "running", "state"]);
        assert_eq!(value["browser"]["state"], "ready");
        assert_eq!(value["browser"]["running"], true);
        assert_eq!(value["browser"]["display"], ":1");
        for forbidden in ["ws://", "devtools/browser", "pid", "chrome_profile"] {
            assert!(!text.contains(forbidden), "status leaked {forbidden}: {text}");
        }
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn server_browser_probe_thread_updates_status_and_joins_on_shutdown() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let chrome = roots.config.join("stub-chrome");
        std::fs::write(&chrome, b"#!/bin/sh\n").expect("stub chrome");
        let mut prefs = Settings::load(&roots.config).unwrap_or_default();
        prefs.browser_executable = Some(chrome);
        prefs.write(&roots.config, prefs.revision).expect("settings");
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.display = Some(None);
        opts.browser_probe = true;
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts).expect("server fake start");
        let deadline = Instant::now() + Duration::from_secs(5);
        while supervisor.browser_retry_at.is_none() && Instant::now() < deadline {
            supervisor.poll_browser_health();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            supervisor.browser_retry_at.is_some(),
            "background probe returned a bounded result"
        );
        let status = supervisor.status();
        assert_eq!(status.browser.state, BrowserState::Unavailable);
        assert!(!status.browser.running);
        assert_eq!(status.browser.display, None);
        assert!(status.locked);
        supervisor.shutdown().expect("shutdown");
        assert!(supervisor.browser_probe.is_none(), "probe thread joined on shutdown");
    }

    #[test]
    fn browser_probe_worker_loss_resets_status_to_unavailable() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.display = Some(Some(":1".into()));
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts).expect("server fake start");
        let (probe, commands, results) = manual_browser_probe();
        supervisor.browser_probe = Some(probe);
        supervisor.browser_check_running = false;
        supervisor.browser_retry_at = Some(Instant::now());
        let start = Instant::now();
        supervisor.poll_browser_health_at(start);
        let _ = commands.try_recv().expect("initial check");
        results
            .send(BrowserCheck {
                running: true,
                state: BrowserState::Ready,
                display: Some(":1".into()),
            })
            .expect("ready result");
        supervisor.poll_browser_health_at(start + Duration::from_secs(1));
        assert!(supervisor.status().browser.running);

        // Worker result channel loss must not leave a stale ready/running status.
        drop(results);
        supervisor.poll_browser_health_at(start + Duration::from_secs(2));
        assert!(supervisor.browser_probe.is_none());
        let status = supervisor.status();
        assert!(!status.browser.running);
        assert_eq!(status.browser.state, BrowserState::Unavailable);
        assert_eq!(status.browser.display.as_deref(), Some(":1"));
        let status_path = supervisor.generation_dir.join(crate::standalone::control::STATUS_FILE);
        let text = std::fs::read_to_string(&status_path).expect("status json");
        assert!(text.contains("\"state\":\"unavailable\""), "{text}");
        assert!(text.contains("\"running\":false"), "{text}");

        // Command submit failure must also clear stale ready/running status.
        let (commands_tx, commands_rx) = std::sync::mpsc::channel();
        let (results_tx, results_rx) = std::sync::mpsc::channel();
        drop(commands_rx);
        supervisor.browser_probe = Some(BrowserProbe {
            commands: commands_tx,
            results: results_rx,
            handle: None,
        });
        supervisor.browser_check = BrowserCheck {
            running: true,
            state: BrowserState::Ready,
            display: Some(":1".into()),
        };
        supervisor.browser_check_running = false;
        supervisor.browser_retry_at = Some(Instant::now());
        supervisor.poll_browser_health_at(Instant::now());
        assert!(supervisor.browser_probe.is_none());
        assert!(!supervisor.status().browser.running);
        assert_eq!(supervisor.status().browser.state, BrowserState::Unavailable);
        let text = std::fs::read_to_string(&status_path).expect("status json after submit failure");
        assert!(text.contains("\"state\":\"unavailable\""), "{text}");
        assert!(text.contains("\"running\":false"), "{text}");
        drop(results_tx);
        drop(commands);
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn browser_probe_is_recreated_after_worker_loss_and_retry() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let mut prefs = Settings::load(&roots.config).unwrap_or_default();
        prefs.browser_executable = Some(roots.config.join("missing-chrome-helper"));
        prefs.write(&roots.config, prefs.revision).expect("settings");
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.display = Some(None);
        opts.browser_probe = false;
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts).expect("server fake start");
        supervisor.opts.browser_probe = true;

        supervisor.dispatch(Action::Retry).expect("retry");
        assert!(
            supervisor.browser_probe.is_some(),
            "explicit Retry recreates a lost worker"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while (supervisor.browser_check_running || !supervisor.browser_result_seen) && Instant::now() < deadline {
            supervisor.poll_browser_health();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(supervisor.status().browser.state, BrowserState::Missing);

        let (probe, _commands, results) = manual_browser_probe();
        supervisor.browser_probe = Some(probe);
        supervisor.browser_check_running = false;
        supervisor.browser_retry_at = Some(Instant::now());
        supervisor.poll_browser_health_at(Instant::now());
        assert!(supervisor.browser_check_running);
        drop(results);
        let dropped_at = Instant::now();
        supervisor.poll_browser_health_at(dropped_at);
        assert!(supervisor.browser_probe.is_none(), "disconnect drops the worker");
        assert!(!supervisor.status().browser.running);
        let retry_at = supervisor.browser_retry_at.expect("respawn is scheduled");
        supervisor.poll_browser_health_at(retry_at);
        assert!(
            supervisor.browser_probe.is_some(),
            "fatal disconnect respawns the worker on the retry schedule"
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn desktop_supervisor_keeps_tray_behavior_without_browser_probe() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut supervisor = start_fake(roots, FakeLauncher::new()).expect("fake start");
        assert!(supervisor.browser_probe.is_none());
        assert_eq!(supervisor.status().browser, BrowserCheck::default());
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn open_dashboard_uses_stub_opener_and_failed_boot_never_opens() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let (opener, calls) = counting_opener();
        let mut supervisor = Supervisor::start_inner(roots.clone(), Box::new(FakeLauncher::new()), opener, fast_opts())
            .expect("fake start");
        supervisor.dispatch(Action::OpenDashboard).expect("open");
        supervisor.dispatch(Action::OpenDashboard).expect("open again");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        supervisor.shutdown().expect("shutdown");

        let (_dir2, roots2) = temp_roots();
        let (opener, calls) = counting_opener();
        let mut failing = FakeLauncher::new();
        failing.fail_role = Some(Role::Http);
        let result = Supervisor::start_inner(roots2, Box::new(failing), opener, fast_opts());
        assert!(matches!(result, Err(StandaloneError::BootFailed)));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a failed/hostile boot never reaches the browser opener"
        );
    }

    fn set_workspace_password_enabled(supervisor: &Supervisor, enabled: bool) {
        let db = rusqlite::Connection::open(&supervisor.paths.database).expect("db");
        db.execute(
            "UPDATE local_workspaces SET password_enabled = ?1 WHERE id = 1",
            [if enabled { 1 } else { 0 }],
        )
        .expect("password state");
    }

    /// Create an unlocked workspace database (password off, no
    /// sessions) at the paths a fake boot resolves, so lock-state
    /// polling starts from a readable unlocked baseline.
    fn create_unlocked_workspace_db(roots: &Roots) {
        let paths = Paths::resolve(roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(paths.database.parent().expect("db parent")).expect("db dir");
        let db = rusqlite::Connection::open(&paths.database).expect("db");
        db.execute_batch(
            "CREATE TABLE local_workspaces (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, \
             password_enabled INTEGER NOT NULL, session_epoch INTEGER NOT NULL); \
             CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, \
             last_activity INTEGER NOT NULL, payload TEXT NOT NULL DEFAULT '{}'); \
             CREATE TABLE scan_sources (enabled INTEGER NOT NULL, last_fetched_at TEXT); \
             INSERT INTO local_workspaces VALUES (1, 7, 0, 0);",
        )
        .expect("schema");
    }

    #[test]
    fn status_polls_last_checked_scan_from_enabled_sources() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        let mut supervisor = start_fake(roots, FakeLauncher::new()).expect("fake start");
        assert_eq!(supervisor.status().last_scan_checked_at, None);
        let db = rusqlite::Connection::open(&supervisor.paths.database).expect("db");
        db.execute("INSERT INTO scan_sources VALUES (1, '2026-12-15 02:00:00')", [])
            .expect("source");
        let expected: i64 = db
            .query_row(
                "SELECT CAST(strftime('%s', '2026-12-15 02:00:00') AS INTEGER)",
                [],
                |row| row.get(0),
            )
            .expect("expected");
        supervisor.poll_scan_activity();
        assert_eq!(supervisor.status().last_scan_checked_at, Some(expected));
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn missing_database_fails_closed_but_dashboard_reauth_stays_open() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let (opener, calls) = counting_opener();
        let mut supervisor =
            Supervisor::start_inner(roots, Box::new(FakeLauncher::new()), opener, fast_opts()).expect("fake start");
        // Fake boots never create the workspace DB; lock state must
        // fail closed rather than retain an unlocked default.
        assert!(supervisor.locked, "missing database fails closed");
        supervisor.dispatch(Action::OpenCv).expect("blocked cv");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "privileged open blocked"
        );
        supervisor.dispatch(Action::OpenDashboard).expect("reauth open");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "dashboard reopen allowed"
        );
        supervisor.shutdown().expect("shutdown");
    }

    fn start_fake_opts(
        roots: Roots,
        launcher: FakeLauncher,
        opts: SupervisorOpts,
    ) -> Result<Supervisor, StandaloneError> {
        Supervisor::start_inner(roots, Box::new(launcher), Box::new(NoopOpener), opts)
    }

    #[test]
    fn start_has_four_services_second_start_rejected_and_drain_order() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots.clone(), launcher).expect("fake start");
        let status = supervisor.status();
        assert_eq!(status.services.len(), 4);
        assert!(status.services.iter().all(|service| service.running));
        let pids: Vec<u32> = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .map(|(_, pid, _, _)| *pid)
            .collect();
        assert_eq!(pids.len(), 4);

        let second = start_fake(roots, FakeLauncher::new());
        assert!(matches!(second, Err(StandaloneError::AlreadyRunning)));

        supervisor.dispatch(Action::Quit).expect("quit begins drain");
        assert!(
            supervisor.is_draining(),
            "quit is observable waiting state, not a blocking kill"
        );
        assert_eq!(
            first_signals(&shared),
            [Role::Scheduler, Role::Queue],
            "intake roles are signalled at drain start; web/reverb untouched"
        );
        assert!(
            !supervisor.poll_drain().expect("first poll"),
            "scheduler signalled first"
        );
        assert_eq!(
            first_signals(&shared),
            [Role::Scheduler, Role::Queue],
            "web/reverb still unsignalled while scheduler drains"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !supervisor.poll_drain().expect("poll drain") {
            assert!(Instant::now() < deadline, "drain completes");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!supervisor.is_draining() && supervisor.stopped);
        assert_eq!(
            first_signals(&shared),
            [Role::Scheduler, Role::Queue, Role::Http, Role::Reverb]
        );
        assert!(poll_dead(&pids));
    }

    /// Roles in first-signal order (drain start signals scheduler +
    /// queue immediately; the drain machine re-signals each role when
    /// its turn comes, which must not count as a new signal).
    fn first_signals(shared: &std::sync::Arc<std::sync::Mutex<FakeShared>>) -> Vec<Role> {
        let mut seen = Vec::new();
        for role in shared.lock().expect("lock").terminated.iter() {
            if !seen.contains(role) {
                seen.push(*role);
            }
        }
        seen
    }

    fn drive_drain(supervisor: &mut Supervisor) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while supervisor.is_draining() || supervisor.pending_restart {
            supervisor.poll_drain().expect("poll drain");
            assert!(Instant::now() < deadline, "drain completes");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn restart_during_drain_respawns_after_graceful_drain_without_force() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("fake start");
        let old_generation = supervisor.generation.clone();
        let old_pids: Vec<u32> = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .map(|(_, pid, _, _)| *pid)
            .collect();

        supervisor.dispatch(Action::Quit).expect("quit begins drain");
        assert!(!supervisor.poll_drain().expect("poll"), "scheduler signalled");
        supervisor
            .dispatch(Action::Restart)
            .expect("restart queues behind drain");
        assert!(supervisor.is_draining());
        assert_eq!(
            first_signals(&shared),
            [Role::Scheduler, Role::Queue],
            "restart did not force-kill: intake roles got cooperative termination, later roles untouched"
        );
        let http_pid = old_pids[1];
        assert!(
            pid_alive(http_pid),
            "web child untouched until the drain order reaches it"
        );

        drive_drain(&mut supervisor);
        assert!(
            !supervisor.stopped && !supervisor.is_draining(),
            "respawned after drain"
        );
        assert_ne!(supervisor.generation, old_generation);
        assert_eq!(supervisor.services.len(), 4);
        assert_eq!(
            first_signals(&shared),
            [Role::Scheduler, Role::Queue, Role::Http, Role::Reverb],
            "old generation drained gracefully in order"
        );
        assert!(poll_dead(&old_pids));
        assert_eq!(
            shared.lock().expect("lock").spawned.len(),
            8,
            "replacement generation spawned"
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn queued_restart_then_quit_cancels_respawn() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let config = roots.config.clone();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("fake start");
        Control::new(config.clone())
            .send(Action::Restart)
            .expect("queue restart");
        Control::new(config.clone()).send(Action::Quit).expect("queue quit");
        let dispatched = supervisor.process_pending().expect("process batch");
        assert_eq!(dispatched, [Action::Restart, Action::Quit]);
        drive_drain(&mut supervisor);
        assert!(supervisor.stopped, "later Quit wins over earlier Restart");
        assert_eq!(
            shared.lock().expect("lock").spawned.len(),
            4,
            "no replacement generation spawned"
        );
    }

    #[test]
    fn queued_quit_then_forcequit_both_apply() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let config = roots.config.clone();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("fake start");
        let pids: Vec<u32> = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .map(|(_, pid, _, _)| *pid)
            .collect();
        Control::new(config.clone()).send(Action::Quit).expect("queue quit");
        Control::new(config).send(Action::ForceQuit).expect("queue force");
        let dispatched = supervisor.process_pending().expect("process batch");
        assert_eq!(dispatched, [Action::Quit, Action::ForceQuit]);
        assert!(
            supervisor.stopped && !supervisor.is_draining(),
            "ForceQuit was not discarded after Quit"
        );
        assert!(poll_dead(&pids));
    }

    #[test]
    fn restart_when_stopped_respawns_immediately() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut supervisor = start_fake(roots, FakeLauncher::new()).expect("fake start");
        let old_generation = supervisor.generation.clone();
        supervisor.shutdown().expect("shutdown");
        assert!(supervisor.stopped);
        supervisor
            .dispatch(Action::Restart)
            .expect("restart stopped supervisor");
        assert!(!supervisor.stopped);
        assert_ne!(supervisor.generation, old_generation);
        assert_eq!(supervisor.services.len(), 4);
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn drain_blocks_concurrent_apply_admission() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut supervisor = start_fake(roots.clone(), FakeLauncher::new()).unwrap();
        supervisor.begin_drain();
        let gate = roots.data.join("apply/admission.lock");
        let blocked = std::thread::spawn(move || {
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(gate)
                .unwrap();
            file.try_lock().is_err()
        })
        .join()
        .unwrap();
        assert!(blocked);
        supervisor.shutdown().unwrap();
    }

    #[test]
    fn drain_incomplete_marks_forced_stop() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut graceful = start_fake(roots, FakeLauncher::new()).expect("start");
        assert!(!graceful.drain_incomplete());
        graceful.shutdown().expect("graceful shutdown");
        assert!(!graceful.drain_incomplete(), "graceful drain stays complete");

        let (_dir2, roots2) = temp_roots();
        let mut forced = start_fake(roots2, FakeLauncher::new()).expect("start");
        forced.force_quit();
        assert!(forced.drain_incomplete(), "force quit marks the drain incomplete");
    }

    #[test]
    fn server_signal_aborts_readiness_before_spawning() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.shutdown_signal = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)));
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let result = start_fake_opts(roots.clone(), launcher, opts);
        assert!(matches!(result, Err(StandaloneError::BootFailed)));
        assert!(
            shared.lock().expect("lock").spawned.is_empty(),
            "no service spawns after a signal was observed"
        );
        assert!(!roots.config.join(control::ACTIVE_GENERATION_FILE).exists());
    }

    #[test]
    fn server_boot_rejects_privileged_launch_before_touching_account_state() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.privileged = Some(true);
        let result = start_fake_opts(roots.clone(), launcher, opts);
        assert!(matches!(result, Err(StandaloneError::PrivilegedServer)));
        for dir in [&roots.config, &roots.data, &roots.cache, &roots.logs] {
            assert!(
                !dir.exists(),
                "privileged rejection must precede account/boot work: {}",
                dir.display()
            );
        }
        assert!(shared.lock().expect("lock").spawned.is_empty());

        // An already-enrolled root is rejected just as early: no lock,
        // generation marker, runtime assets or status writes.
        let (_dir2, roots2) = temp_roots();
        prepare_server_owner(&roots2);
        let owner_before = std::fs::read(roots2.config.join(server::OWNER_FILE)).expect("owner marker");
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.privileged = Some(true);
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let result = start_fake_opts(roots2.clone(), launcher, opts);
        assert!(matches!(result, Err(StandaloneError::PrivilegedServer)));
        assert!(!roots2.config.join("supervisor.lock").exists(), "lock untouched");
        assert!(!roots2.config.join(control::ACTIVE_GENERATION_FILE).exists());
        assert!(!roots2.data.join("runtime").exists(), "assets not prepared");
        assert_eq!(
            std::fs::read(roots2.config.join(server::OWNER_FILE)).expect("owner marker"),
            owner_before
        );
        assert!(shared.lock().expect("lock").spawned.is_empty());
    }

    #[test]
    fn server_lock_checks_use_configured_session_lifetime() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs() as i64;
        let db = rusqlite::Connection::open(&paths.database).expect("db");
        db.execute(
            "INSERT INTO sessions (id, user_id, last_activity, payload) \
             VALUES ('fresh', 1, ?1, '{\"local_session_epoch\":0}')",
            [now - 300],
        )
        .expect("fresh session");
        let mut opts = fast_opts();
        opts.server = Some(server_config().with_session_lifetime(45));
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts).expect("server fake start");
        assert_eq!(supervisor.session_lifetime_secs(), 45 * 60);
        assert!(!supervisor.locked, "5-minute-old session is valid at 45 minutes");
        assert!(supervisor.workspace_unlocked(&supervisor.paths.database));

        db.execute("DELETE FROM sessions", []).expect("clear sessions");
        db.execute(
            "INSERT INTO sessions (id, user_id, last_activity, payload) \
             VALUES ('expired', 1, ?1, '{\"local_session_epoch\":0}')",
            [now - 46 * 60],
        )
        .expect("expired session");
        supervisor.poll_lock_state();
        assert!(
            supervisor.locked,
            "session older than the configured 45 minutes is expired"
        );
        assert!(!supervisor.workspace_unlocked(&supervisor.paths.database));
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn server_dispatch_refreshes_login_lock_state_before_privileged_action() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let mut settings = Settings::load(&roots.config).expect("settings");
        settings.update_checks_enabled = true;
        let revision = settings.revision;
        settings.write(&roots.config, revision).expect("settings");
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        let mut supervisor = start_fake_opts(roots, FakeLauncher::new(), opts).expect("server fake start");
        assert!(supervisor.locked, "password-protected server starts locked");
        let config = supervisor.paths.config.clone();
        let asset = crate::standalone::updates::Target::current()
            .expect("target")
            .asset_name();
        crate::standalone::updates::save_state(
            &config,
            &crate::standalone::updates::UpdateState {
                notice: Some(update_notice(asset)),
                ..Default::default()
            },
        )
        .expect("update state");

        // The web child persists the owner login; the supervisor must refresh
        // its cached lock state before evaluating this server control action.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs() as i64;
        let db = rusqlite::Connection::open(&supervisor.paths.database).expect("db");
        db.execute(
            "INSERT INTO sessions (id, user_id, last_activity, payload) \
             VALUES ('login', 1, ?1, '{\"local_session_epoch\":0}')",
            [now],
        )
        .expect("owner session");
        let key = crate::standalone::updates::release_key("1.10.0").expect("key");
        supervisor
            .dispatch(Action::DismissUpdate(key))
            .expect("dismiss after login");
        assert_eq!(
            crate::standalone::updates::load_state(&config)
                .dismissed_version
                .as_deref(),
            Some("1.10.0")
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn server_signal_before_drain_completion_cancels_pending_restart() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let signal = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.shutdown_signal = Some(signal.clone());
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake_opts(roots.clone(), launcher, opts).expect("server fake start");
        let old_generation = supervisor.generation.clone();
        assert_eq!(shared.lock().expect("lock").spawned.len(), 4);

        supervisor.dispatch(Action::Restart).expect("restart starts drain");
        assert!(supervisor.is_draining());
        // The signal arrives after the supervision loop's check, while
        // the drain is still completing.
        signal.store(true, std::sync::atomic::Ordering::SeqCst);
        drive_drain(&mut supervisor);
        assert!(
            supervisor.stopped,
            "signal set before drain completion must cancel the pending restart"
        );
        assert_eq!(
            supervisor.generation, old_generation,
            "no replacement generation was published"
        );
        assert_eq!(
            shared.lock().expect("lock").spawned.len(),
            4,
            "no replacement services were spawned"
        );
        assert!(!roots.config.join(control::ACTIVE_GENERATION_FILE).exists());

        // Even an immediate Restart after stop must not spawn while the
        // stop signal remains set.
        supervisor.dispatch(Action::Restart).expect("restart while stopped");
        assert!(supervisor.stopped, "signal keeps the supervisor stopped");
        assert_eq!(
            shared.lock().expect("lock").spawned.len(),
            4,
            "no generation spawned after stop signal"
        );
    }

    #[test]
    fn server_signal_during_child_backoff_skips_respawn() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        prepare_server_owner(&roots);
        let signal = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        opts.shutdown_signal = Some(signal.clone());
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake_opts(roots, launcher, opts).expect("server fake start");
        assert_eq!(shared.lock().expect("lock").spawned.len(), 4);

        {
            let (_, http) = supervisor
                .services
                .iter_mut()
                .find(|(role, _)| *role == Role::Http)
                .expect("http service");
            http.kill().expect("kill http child");
            let deadline = Instant::now() + Duration::from_secs(3);
            while matches!(http.try_wait(), Ok(None)) {
                assert!(Instant::now() < deadline, "killed http child exits");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let setter = {
            let signal = signal.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                signal.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        let started = Instant::now();
        let degraded = supervisor.monitor_children().expect("monitor");
        let elapsed = started.elapsed();
        setter.join().expect("signal setter");
        assert!(
            degraded.is_empty(),
            "shutdown skip is not a degraded service: {degraded:?}"
        );
        assert!(
            elapsed < Duration::from_millis(900),
            "backoff sleep is interrupted by the stop signal: {elapsed:?}"
        );
        assert_eq!(
            shared.lock().expect("lock").spawned.len(),
            4,
            "no child respawns once shutdown is requested"
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn crash_after_settings_publication_and_failed_health_preserves_original_sqlite() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        let mut supervisor = start_fake(roots.clone(), FakeLauncher::new()).unwrap();
        supervisor.shutdown().unwrap();
        let paths = supervisor.paths.clone();
        drop(supervisor);
        let target = roots.data.with_file_name("provisional data");
        let moved = storage::relocate(storage::StorageKind::Data, &target, &paths).unwrap();
        std::fs::remove_dir(&moved.documents).unwrap();
        std::fs::remove_dir(&moved.browser_profile).unwrap();
        let mut failing = FakeLauncher::new();
        failing.fail_role = Some(Role::Http);
        assert!(start_fake(roots.clone(), failing).is_err());
        let current = Paths::resolve(&roots, &Settings::load(&roots.config).unwrap()).unwrap();
        assert_eq!(current, paths);
        assert!(!moved.documents.exists() && !moved.browser_profile.exists());
        assert!(tray::read_lock_state(&current.database).is_some());
    }

    #[test]
    fn worker_never_ready_fails_startup_and_storage_restart() {
        let _guard = unit_guard();
        // Normal startup: a queue worker that never signals post-boot
        // readiness (still waiting outside framework init) is not healthy.
        let (_dir, roots) = temp_roots();
        let launcher = FakeLauncher::new();
        launcher.shared_handle().lock().unwrap().unready_role = Some(Role::Queue);
        assert!(matches!(
            start_fake(roots.clone(), launcher),
            Err(StandaloneError::BootFailed)
        ));

        // Storage restart: the same failure must not retire rollback —
        // old settings and SQLite stay authoritative.
        let (_dir2, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots.clone(), launcher).expect("start");
        let original = supervisor.paths.clone();
        supervisor.shutdown().unwrap();
        shared.lock().unwrap().unready_role = Some(Role::Queue);
        let moved = roots.data.with_file_name("unready worker.sqlite");
        assert!(
            supervisor
                .storage_restart(StorageOperation::Move(storage::StorageKind::Database, moved))
                .is_err()
        );
        let settings = Settings::load(&roots.config).unwrap();
        assert!(settings.pending_storage.is_none());
        assert_eq!(Paths::resolve(&roots, &settings).unwrap(), original);
        assert!(tray::read_lock_state(&original.database).is_some());
    }

    #[test]
    fn recovery_failure_before_cutover_retains_old_storage() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots.clone(), launcher).expect("start");
        let original = supervisor.paths.clone();
        supervisor.shutdown().unwrap();
        shared.lock().unwrap().fail_recover = true;
        let moved = roots.data.with_file_name("recovery failed.sqlite");
        assert!(
            supervisor
                .storage_restart(StorageOperation::Move(storage::StorageKind::Database, moved))
                .is_err()
        );
        let settings = Settings::load(&roots.config).unwrap();
        assert!(settings.pending_storage.is_none());
        assert_eq!(Paths::resolve(&roots, &settings).unwrap(), original);
        assert!(tray::read_lock_state(&original.database).is_some());
        assert!(!roots.config.join("storage-move.json").exists());
    }

    #[test]
    fn drain_signals_workers_before_admission_lock() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots.clone(), launcher).unwrap();
        // Another admission mid-flight holds the Apply lock: drain must
        // still stop intake (scheduler + queue) immediately.
        let gate = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(roots.data.join("apply/admission.lock"))
            .unwrap();
        gate.lock().unwrap();
        supervisor.begin_drain();
        {
            let shared = shared.lock().unwrap();
            assert!(
                shared.terminated.contains(&Role::Scheduler) && shared.terminated.contains(&Role::Queue),
                "workers are signalled during drain even while the admission lock is held: {:?}",
                shared.terminated
            );
        }
        drop(gate);
        supervisor.shutdown().unwrap();
    }

    #[test]
    fn storage_restart_and_rollback_with_real_sqlite() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        create_unlocked_workspace_db(&roots);
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots.clone(), launcher).expect("start");
        let original = supervisor.paths.database.clone();
        let folder = roots.data.with_file_name("storage rehearsal");
        std::fs::create_dir(&folder).unwrap();
        let moved = folder.join("new database.sqlite");
        supervisor.shutdown().unwrap();
        supervisor
            .storage_restart(StorageOperation::Move(storage::StorageKind::Database, moved.clone()))
            .unwrap();
        assert_eq!(supervisor.paths.database, moved);
        assert!(tray::read_lock_state(&original).is_some());
        assert!(tray::read_lock_state(&moved).is_some());
        supervisor.shutdown().unwrap();
        shared.lock().unwrap().fail_http = true;
        let failed = moved.with_file_name("failed restart.sqlite");
        assert!(
            supervisor
                .storage_restart(StorageOperation::Move(storage::StorageKind::Database, failed))
                .is_err()
        );
        assert_eq!(
            Settings::load(&roots.config).unwrap().paths.database,
            Some(moved.clone())
        );
        assert!(tray::read_lock_state(&moved).is_some());
    }

    #[test]
    fn failed_restart_generation_logs_and_errors() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let logs = roots.logs.clone();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("fake start");
        supervisor.shutdown().expect("shutdown");

        shared.lock().expect("lock").fail_http = true;
        let result = supervisor.dispatch(Action::Restart);
        assert!(
            matches!(result, Err(StandaloneError::BootFailed)),
            "failed restart spawn must surface as an error (run exits nonzero): {result:?}"
        );
        let log = std::fs::read_to_string(logs.join(LOG_FILE)).expect("supervisor log");
        assert!(
            log.contains("serving generation restart failed"),
            "failure logged, never silent: {log}"
        );
    }

    #[test]
    fn supervisor_log_and_rotations_are_private() {
        let _guard = unit_guard();
        use std::os::unix::fs::PermissionsExt as _;
        let (_dir, roots) = temp_roots();
        let logs = roots.logs.clone();
        append_log(&logs, &[], "first line");
        let path = logs.join(LOG_FILE);
        assert_eq!(
            std::fs::metadata(&path).expect("log").permissions().mode() & 0o777,
            0o600
        );

        // Force a rotation: the rotated file keeps owner-only mode too.
        std::fs::write(&path, vec![b'x'; (LOG_ROTATE_BYTES + 1) as usize]).expect("oversize log");
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("loosen log");
        append_log(&logs, &[], "second line");
        for candidate in [path.clone(), logs.join(format!("{LOG_FILE}.1"))] {
            assert_eq!(
                std::fs::metadata(&candidate).expect("log file").permissions().mode() & 0o777,
                0o600,
                "{} must be owner-only",
                candidate.display()
            );
        }
    }

    #[test]
    fn queued_force_restart_quit_stops_at_generation_end() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let config = roots.config.clone();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("fake start");
        let generation = supervisor.generation.clone();
        Control::new(config.clone())
            .send(Action::ForceQuit)
            .expect("queue force");
        Control::new(config.clone())
            .send(Action::Restart)
            .expect("queue restart");
        Control::new(config).send(Action::Quit).expect("queue quit");
        let dispatched = supervisor.process_pending().expect("process batch");
        assert_eq!(
            dispatched,
            [Action::ForceQuit],
            "batch stops when its generation terminates"
        );
        assert!(supervisor.stopped);
        assert_eq!(
            supervisor.generation, generation,
            "no replacement created by the discarded Restart"
        );
        assert_eq!(
            shared.lock().expect("lock").spawned.len(),
            4,
            "no respawn from the terminated batch"
        );
    }

    #[test]
    fn force_quit_interrupts_drain_and_kills_owned_children() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("fake start");
        let pids: Vec<u32> = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .map(|(_, pid, _, _)| *pid)
            .collect();

        supervisor.dispatch(Action::Quit).expect("quit");
        assert!(!supervisor.poll_drain().expect("poll"), "draining");
        supervisor.dispatch(Action::ForceQuit).expect("force quit");
        assert!(supervisor.stopped && !supervisor.is_draining());
        assert!(poll_dead(&pids), "force-quit kills every owned child immediately");
        assert_eq!(
            first_signals(&shared),
            [Role::Scheduler, Role::Queue],
            "force path does not cooperative-signal web/reverb"
        );
    }

    #[test]
    fn startup_failure_tears_down_earlier_children_and_releases_lock() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut failing = FakeLauncher::new();
        failing.fail_role = Some(Role::Http);
        let shared = failing.shared_handle();
        let result = start_fake(roots.clone(), failing);
        assert!(matches!(result, Err(StandaloneError::BootFailed)));
        let earlier: Vec<u32> = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .map(|(_, pid, _, _)| *pid)
            .collect();
        assert_eq!(
            earlier.len(),
            3,
            "reverb spawned once per bounded attempt before http failed"
        );
        assert!(
            poll_dead(&earlier),
            "earlier children torn down on every failed attempt"
        );

        // Lock released: a later start succeeds and shuts down cleanly.
        let mut supervisor = start_fake(roots, FakeLauncher::new()).expect("retry start");
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn bind_conflict_retries_generation_with_reselected_ports() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        std::fs::create_dir_all(&roots.config).expect("config dir");
        Settings::default().write(&roots.config, 0).expect("settings");
        let mut launcher = FakeLauncher::new();
        launcher.http_exits_remaining = 1;
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("second attempt starts");
        assert_eq!(supervisor.status().services.len(), 4);
        let spawned = shared.lock().expect("lock").spawned.clone();
        let http: Vec<(u32, Option<u16>)> = spawned
            .iter()
            .filter(|(role, _, _, _)| *role == Role::Http)
            .map(|(_, pid, port, _)| (*pid, *port))
            .collect();
        assert_eq!(http.len(), 2, "failed generation torn down, generation retried");
        assert_ne!(http[0].1, http[1].1, "retry re-selects the HTTP port: {http:?}");
        // The scheduler spawns with its attempt (its descendants still
        // cannot pass locator validation before admission publishes):
        // one per attempt, and attempt 1's locator was never overwritten.
        assert_eq!(
            spawned
                .iter()
                .filter(|(role, _, _, _)| *role == Role::Scheduler)
                .count(),
            2
        );
        let locators: Vec<PathBuf> = spawned
            .iter()
            .filter(|(role, _, _, _)| *role == Role::Http)
            .map(|(_, _, _, locator)| locator.clone())
            .collect();
        assert_ne!(
            locators[0], locators[1],
            "retry uses its own attempt locator: {locators:?}"
        );
        assert!(locators[0].exists(), "failed attempt locator preserved");
        let first_attempt: Vec<u32> = {
            let att0 = locators[0].parent().expect("attempt dir").to_path_buf();
            spawned
                .iter()
                .filter(|(_, _, _, locator)| locator.parent() == Some(att0.as_path()))
                .map(|(_, pid, _, _)| *pid)
                .collect()
        };
        assert_eq!(
            first_attempt.len(),
            4,
            "attempt 1 spawned all four roles before http exited: {spawned:?}"
        );
        assert!(poll_dead(&first_attempt), "failed attempt children all exited");
        let active = supervisor.generation_dir.join("active-attempt");
        assert_eq!(std::fs::read_to_string(&active).unwrap(), "1");
        supervisor.begin_drain();
        assert!(!active.exists());
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn unconfirmed_descendant_exit_aborts_before_retry() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        std::fs::create_dir_all(&roots.config).expect("config dir");
        Settings::default().write(&roots.config, 0).expect("settings");
        let mut launcher = FakeLauncher::new();
        launcher.http_exits_remaining = 1;
        launcher.spawn_sleeper_descendant = true;
        let shared = launcher.shared_handle();
        let result = start_fake(roots, launcher);
        assert!(
            matches!(result, Err(StandaloneError::BootFailed)),
            "unconfirmed descendant exit aborts"
        );
        let (http_spawns, descendant_pid) = {
            let guard = shared.lock().expect("lock");
            (
                guard
                    .spawned
                    .iter()
                    .filter(|(role, _, _, _)| *role == Role::Http)
                    .count(),
                guard.descendant_pid,
            )
        };
        assert_eq!(http_spawns, 1, "no retry spawned after unconfirmed descendant exit");
        let descendant_pid = descendant_pid.expect("sleeper spawned");
        assert!(
            pid_alive(descendant_pid),
            "descendant still running (why the abort fired)"
        );
        sigterm(descendant_pid);
    }

    #[test]
    fn previous_owner_malformed_record_fails_closed() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let gen_id = "b".repeat(32);
        let gen_dir = roots.config.join(control::GENERATIONS_DIR).join(&gen_id);
        std::fs::create_dir_all(&gen_dir).expect("gen dir");
        std::fs::write(gen_dir.join(control::GENERATION_FILE), b"not json at all").expect("marker");
        let result = start_fake(roots, FakeLauncher::new());
        assert!(matches!(result, Err(StandaloneError::BootFailed)));
    }

    #[test]
    fn incomplete_staging_generation_does_not_block_startup() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let staging = roots
            .config
            .join(control::GENERATIONS_DIR)
            .join(format!(".staging-{}", "b".repeat(32)));
        std::fs::create_dir_all(&staging).expect("staging dir");
        std::fs::write(staging.join("generation.json"), b"{\"partial\":").expect("partial marker");
        let mut supervisor = start_fake(roots, FakeLauncher::new()).expect("starts despite staging debris");
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn finalized_generation_without_pid_records_fails_closed() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let gen_id = "c".repeat(32);
        let gen_dir = roots.config.join(control::GENERATIONS_DIR).join(&gen_id);
        std::fs::create_dir_all(&gen_dir).expect("gen dir");
        std::fs::write(
            gen_dir.join(control::GENERATION_FILE),
            serde_json::json!({
                "version": 1, "generation": gen_id, "owner_pid": 4_000_000_000u64, "owner_started": 1
            })
            .to_string(),
        )
        .expect("marker");
        let result = start_fake(roots, FakeLauncher::new());
        assert!(
            matches!(result, Err(StandaloneError::BootFailed)),
            "missing pids.json is corruption, not absence"
        );
    }

    #[test]
    fn pid_record_generation_mismatch_fails_closed() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let gen_id = "d".repeat(32);
        let gen_dir = roots.config.join(control::GENERATIONS_DIR).join(&gen_id);
        std::fs::create_dir_all(&gen_dir).expect("gen dir");
        std::fs::write(
            gen_dir.join(control::GENERATION_FILE),
            serde_json::json!({
                "version": 1, "generation": gen_id, "owner_pid": 4_000_000_000u64, "owner_started": 1
            })
            .to_string(),
        )
        .expect("marker");
        std::fs::write(
            gen_dir.join(control::PIDS_FILE),
            serde_json::json!({
                "version": 1, "generation": "e".repeat(32), "owner_pid": 4_000_000_000u64, "owner_started": 1,
                "children": []
            })
            .to_string(),
        )
        .expect("pids");
        let result = start_fake(roots, FakeLauncher::new());
        assert!(matches!(result, Err(StandaloneError::BootFailed)));
    }

    #[test]
    fn prior_owner_failure_leaves_marker_and_assets_untouched() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let prev_id = "f".repeat(32);
        let prev_dir = roots.config.join(control::GENERATIONS_DIR).join(&prev_id);
        std::fs::create_dir_all(&prev_dir).expect("prev gen dir");
        let mut sleeper = sleep_child();
        let child_pid = sleeper.id();
        std::fs::write(
            prev_dir.join(control::GENERATION_FILE),
            serde_json::json!({
                "version": 1, "generation": prev_id, "owner_pid": 4_000_000_000u64, "owner_started": 1
            })
            .to_string(),
        )
        .expect("marker");
        std::fs::write(
            prev_dir.join(control::PIDS_FILE),
            serde_json::json!({
                "version": 1, "generation": prev_id, "owner_pid": 4_000_000_000u64, "owner_started": 1,
                "children": [{ "role": "queue", "pid": child_pid, "started": process_started(child_pid) }]
            })
            .to_string(),
        )
        .expect("pids");
        std::fs::create_dir_all(&roots.config).expect("config dir");
        std::fs::write(
            roots.config.join(control::ACTIVE_GENERATION_FILE),
            format!("{prev_id}\n"),
        )
        .expect("active marker");
        let runtime_parent = roots.data.join("runtime");
        std::fs::create_dir_all(&runtime_parent).expect("runtime parent");
        std::fs::write(runtime_parent.join("keep.txt"), b"sentinel").expect("sentinel");

        let result = start_fake(roots.clone(), FakeLauncher::new());
        assert!(matches!(result, Err(StandaloneError::BootFailed)));
        assert_eq!(
            std::fs::read_to_string(roots.config.join(control::ACTIVE_GENERATION_FILE)).expect("active"),
            format!("{prev_id}\n"),
            "previous active marker untouched on verification failure"
        );
        let runtime_entries: Vec<String> = std::fs::read_dir(&runtime_parent)
            .expect("runtime")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            runtime_entries,
            ["keep.txt"],
            "runtime assets untouched on verification failure"
        );

        sleeper.kill().expect("kill sleeper");
        let _ = sleeper.wait();
    }

    #[test]
    fn restart_helper_receives_liveness_and_is_registered_before_config() {
        use std::os::unix::fs::PermissionsExt as _;
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut supervisor = start_fake(roots, FakeLauncher::new()).unwrap();
        let dir = supervisor.generation_dir.clone();
        let (_, config) = supervisor
            .role_configs
            .iter_mut()
            .find(|(role, _)| *role == Role::Queue)
            .unwrap();
        assert!(
            config.overrides.iter().any(|(name, _)| name == child::READY_FILE_ENV),
            "stored queue config carries the ready env (test setup)"
        );
        config.runtime = dir.clone();
        config.executable = dir.join("restart");
        std::fs::write(
            &config.executable,
            r#"#!/bin/sh
read -r payload && test -n "$payload" &&
test "$1" = queue:restart && test "$CV_STANDALONE_LIVENESS_FD" = 3 && test -p /dev/fd/3 &&
! printf '%s' "$payload" | grep -q '"STANDALONE_READY_FILE"' &&
grep -q "\"role\":\"queue:restart\",\"pid\":$$," pids.json
"#,
        )
        .unwrap();
        std::fs::set_permissions(&config.executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        supervisor.begin_drain();
        assert!(supervisor.restart_queue());
        supervisor.shutdown().unwrap();
    }

    #[test]
    fn previous_owner_live_child_blocks_until_it_exits() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let gen_id = "c".repeat(32);
        let gen_dir = roots.config.join(control::GENERATIONS_DIR).join(&gen_id);
        std::fs::create_dir_all(&gen_dir).expect("gen dir");
        let mut sleeper = sleep_child();
        let child_pid = sleeper.id();
        let child_started = process_started(child_pid);
        std::fs::write(
            gen_dir.join(control::GENERATION_FILE),
            serde_json::json!({
                "version": 1, "generation": gen_id, "owner_pid": 4_000_000_000u64, "owner_started": 1
            })
            .to_string(),
        )
        .expect("marker");
        std::fs::write(
            gen_dir.join(control::PIDS_FILE),
            serde_json::json!({
                "version": 1, "generation": gen_id, "owner_pid": 4_000_000_000u64, "owner_started": 1,
                "children": [{ "role": "queue:restart", "pid": child_pid, "started": child_started }]
            })
            .to_string(),
        )
        .expect("pids");

        let blocked = start_fake(roots.clone(), FakeLauncher::new());
        assert!(
            matches!(blocked, Err(StandaloneError::BootFailed)),
            "live previous child blocks migration"
        );

        sleeper.kill().expect("kill sleeper");
        let _ = sleeper.wait();
        let mut supervisor = start_fake(roots, FakeLauncher::new()).expect("starts once previous child exited");
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn respawn_records_new_child_pid() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake(roots, launcher).expect("fake start");
        let http_pid = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .find(|(role, _, _, _)| *role == Role::Http)
            .map(|(_, pid, _, _)| *pid)
            .expect("http spawned");
        sigterm(http_pid);
        // Drive the monitor like the supervision loop does: the child's
        // exit becomes visible to try_wait only once it is scheduled, so
        // poll until the respawn is actually recorded.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let degraded = supervisor.monitor_children().expect("monitor");
            assert!(degraded.is_empty(), "http respawned within budget");
            let http_spawns = shared
                .lock()
                .expect("lock")
                .spawned
                .iter()
                .filter(|(role, _, _, _)| *role == Role::Http)
                .count();
            if http_spawns > 1 {
                break;
            }
            assert!(Instant::now() < deadline, "http respawned after exit");
            std::thread::sleep(Duration::from_millis(25));
        }
        let new_pid = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .rev()
            .find(|(role, _, _, _)| *role == Role::Http)
            .map(|(_, pid, _, _)| *pid)
            .expect("http respawned");
        assert_ne!(new_pid, http_pid);
        let pids_text =
            std::fs::read_to_string(supervisor.generation_dir.join(control::PIDS_FILE)).expect("pids recorded");
        assert!(
            pids_text.contains(&format!("\"pid\":{new_pid}")),
            "respawned pid recorded for next boot: {pids_text}"
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn fallback_disabled_busy_preference_is_not_forced() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let mut held = None;
        let mut triple = None;
        for base in (50100..50500).step_by(3) {
            if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", base)) {
                held = Some(listener);
                triple = Some(Ports {
                    http: base,
                    reverb: base + 1,
                    chrome: base + 2,
                });
                break;
            }
        }
        let triple = triple.expect("free triple");
        let _held = held.expect("held listener");
        std::fs::create_dir_all(&roots.config).expect("config dir");
        Settings {
            ports: triple,
            port_fallback: false,
            ..Settings::default()
        }
        .write(&roots.config, 0)
        .expect("settings");
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let result = start_fake(roots, launcher);
        assert!(matches!(result, Err(StandaloneError::PortsExhausted)));
        assert!(
            shared.lock().expect("lock").spawned.is_empty(),
            "no child spawned on exhausted ports"
        );
    }

    #[test]
    fn readiness_deadline_is_shared_across_attempts() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        std::fs::create_dir_all(&roots.config).expect("config dir");
        Settings::default().write(&roots.config, 0).expect("settings");
        let mut launcher = FakeLauncher::new();
        launcher.http_exits_remaining = 99;
        launcher.http_exit_delay = Some(Duration::from_millis(150));
        let shared = launcher.shared_handle();
        let mut opts = fast_opts();
        opts.skip_network_readiness = false;
        opts.readiness_timeout = Duration::from_millis(1000);
        opts.generation_attempts = 10;
        let started = Instant::now();
        let result = start_fake_opts(roots, launcher, opts);
        let elapsed = started.elapsed();
        assert!(matches!(result, Err(StandaloneError::BootFailed)));
        let http_spawns = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .filter(|(role, _, _, _)| *role == Role::Http)
            .count();
        // Load-proof discriminator: each attempt burns ≥150 ms before
        // its http child exits, so a per-attempt deadline reset would
        // spawn all 10 attempts over ≥2.2 s; the shared 1 s deadline
        // cuts retries short while still retrying at least twice.
        assert!(
            (2..10).contains(&http_spawns),
            "deadline cut retries short of all 10 attempts: {http_spawns} after {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(2400),
            "shared deadline bounds total time: {elapsed:?}"
        );
    }

    #[test]
    fn server_overrides_survive_respawn() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let installation_id = prepare_server_owner(&roots);
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake_opts(roots, launcher, opts).expect("server fake start");
        assert_eq!(supervisor.ports, Ports::default());
        assert_server_role_configs(&supervisor.role_configs, &installation_id);
        let attempt_dir = supervisor.generation_dir.join("attempts/0");
        assert_persisted_server_locator(&attempt_dir.join("child.json"), &installation_id);

        let http_pid = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .find(|(role, _, _, _)| *role == Role::Http)
            .map(|(_, pid, _, _)| *pid)
            .expect("http spawned");
        sigterm(http_pid);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let degraded = supervisor.monitor_children().expect("monitor");
            assert!(degraded.is_empty(), "http respawned within budget");
            let http_spawns = shared
                .lock()
                .expect("lock")
                .spawned
                .iter()
                .filter(|(role, _, _, _)| *role == Role::Http)
                .count();
            if http_spawns > 1 {
                break;
            }
            assert!(Instant::now() < deadline, "http respawned after exit");
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_server_role_configs(&supervisor.role_configs, &installation_id);
        assert_persisted_server_locator(&attempt_dir.join("web-child.json"), &installation_id);

        // Queue respawn runs recovery first, then a worker; both stay in
        // server mode and the recovery helper is invoked for the dead worker.
        let recover_before = shared.lock().expect("lock").recover_calls;
        let queue_pid = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .find(|(role, _, _, _)| *role == Role::Queue)
            .map(|(_, pid, _, _)| *pid)
            .expect("queue spawned");
        sigterm(queue_pid);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let degraded = supervisor.monitor_children().expect("monitor");
            assert!(degraded.is_empty(), "queue respawned within budget");
            let queue_spawns = shared
                .lock()
                .expect("lock")
                .spawned
                .iter()
                .filter(|(role, _, _, _)| *role == Role::Queue)
                .count();
            if queue_spawns > 1 {
                break;
            }
            assert!(Instant::now() < deadline, "queue respawned after exit");
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            shared.lock().expect("lock").recover_calls,
            recover_before + 1,
            "queue respawn ran queue recovery"
        );
        assert_persisted_server_locator(&attempt_dir.join("child.json"), &installation_id);

        supervisor.dispatch(Action::Restart).expect("restart");
        drive_drain(&mut supervisor);
        assert!(!supervisor.stopped, "replacement server generation is serving");
        assert_server_role_configs(&supervisor.role_configs, &installation_id);
        assert_persisted_server_locator(
            &supervisor.generation_dir.join("attempts/0/child.json"),
            &installation_id,
        );
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn server_respawn_revalidates_owner_before_services_and_queue_recovery() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let installation_id = prepare_server_owner(&roots);
        let owner_path = roots.config.join(server::OWNER_FILE);
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake_opts(roots.clone(), launcher, opts).expect("server fake start");
        assert_eq!(shared.lock().expect("lock").recover_calls, 1);
        std::fs::remove_file(&owner_path).expect("remove owner marker");

        let queue_pid = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .find(|(role, _, _, _)| *role == Role::Queue)
            .map(|(_, pid, _, _)| *pid)
            .expect("queue spawned");
        let queue_spawns_before = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .filter(|(role, _, _, _)| *role == Role::Queue)
            .count();
        let recover_before = shared.lock().expect("lock").recover_calls;
        sigterm(queue_pid);
        let deadline = Instant::now() + Duration::from_secs(5);
        let degraded = loop {
            let degraded = supervisor.monitor_children().expect("monitor queue");
            if !degraded.is_empty() {
                break degraded;
            }
            assert!(Instant::now() < deadline, "queue exit not observed");
            std::thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(degraded, [Role::Queue], "queue respawn refused without owner marker");
        assert_eq!(
            shared.lock().expect("lock").recover_calls,
            recover_before,
            "queue recovery helper must not run without owner marker"
        );
        assert_eq!(
            shared
                .lock()
                .expect("lock")
                .spawned
                .iter()
                .filter(|(role, _, _, _)| *role == Role::Queue)
                .count(),
            queue_spawns_before,
            "queue worker not respawned"
        );

        let http_pid = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .find(|(role, _, _, _)| *role == Role::Http)
            .map(|(_, pid, _, _)| *pid)
            .expect("http spawned");
        let http_spawns_before = shared
            .lock()
            .expect("lock")
            .spawned
            .iter()
            .filter(|(role, _, _, _)| *role == Role::Http)
            .count();
        sigterm(http_pid);
        let deadline = Instant::now() + Duration::from_secs(5);
        let degraded = loop {
            let degraded = supervisor.monitor_children().expect("monitor http");
            if !degraded.is_empty() {
                break degraded;
            }
            assert!(Instant::now() < deadline, "http exit not observed");
            std::thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(
            degraded,
            [Role::Http],
            "serving role respawn refused without owner marker"
        );
        assert_eq!(
            shared
                .lock()
                .expect("lock")
                .spawned
                .iter()
                .filter(|(role, _, _, _)| *role == Role::Http)
                .count(),
            http_spawns_before,
            "http role not respawned"
        );
        // Restore the marker for clean teardown semantics and verify the
        // fixture had a matching marker before removal.
        server::write_owner(&roots.config, &installation_id).expect("restore owner marker");
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn server_services_ignore_busy_cdp() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let installation_id = prepare_server_owner(&roots);
        let _busy_chrome = std::net::TcpListener::bind(("127.0.0.1", 49739)).ok();
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let mut supervisor = start_fake_opts(roots, launcher, opts).expect("busy CDP must not block services");
        assert_eq!(supervisor.ports, Ports::default());
        assert_server_role_configs(&supervisor.role_configs, &installation_id);
        assert!(
            shared
                .lock()
                .expect("lock")
                .spawned
                .iter()
                .all(|(_, _, port, _)| *port == Some(49737)),
            "all roles pin HTTP 49737"
        );

        // Probe/re-probe touches only HTTP and Reverb, never Chrome; a busy
        // service port aborts instead of falling back.
        let probed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = probed.clone();
        let selected = select_server_attempt_ports_with(&BTreeSet::new(), move |ports| {
            seen.lock().expect("probed").push(ports.to_vec());
            BTreeSet::new()
        })
        .expect("fixed ports");
        assert_eq!(selected, Ports::default());
        assert_eq!(
            *probed.lock().expect("probed"),
            vec![vec![49737, 49738], vec![49737, 49738]]
        );
        assert!(
            select_server_attempt_ports_with(&BTreeSet::new(), |_| BTreeSet::from([49739])).is_ok(),
            "busy CDP is ignored by selection"
        );
        assert!(matches!(
            select_server_attempt_ports_with(&BTreeSet::new(), |_| BTreeSet::from([49737])),
            Err(StandaloneError::PortsExhausted)
        ));
        assert!(matches!(
            select_server_attempt_ports_with(&BTreeSet::new(), |_| BTreeSet::from([49738])),
            Err(StandaloneError::PortsExhausted)
        ));
        supervisor.shutdown().expect("shutdown");
    }

    #[test]
    fn server_boot_requires_owner_marker_before_initialization() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        settings::ensure_installation(&roots.config).expect("installation");
        settings::mark_installation_ready(&roots.config).expect("ready");
        let mut opts = fast_opts();
        opts.server = Some(server_config());
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let result = start_fake_opts(roots.clone(), launcher, opts);
        assert!(matches!(result, Err(StandaloneError::InvalidServerConfig)));
        assert!(shared.lock().expect("lock").spawned.is_empty());
        assert!(!roots.config.join(control::ACTIVE_GENERATION_FILE).exists());
    }

    #[test]
    fn server_boot_rejects_bad_owner_marker_before_initialization_writes() {
        let _guard = unit_guard();
        let mut opts = fast_opts();
        opts.server = Some(server_config());

        // Owner marker present but installation is not established: no
        // settings, secrets, installation marker or runtime assets may be
        // created on the server boot attempt.
        let (_dir, roots) = temp_roots();
        std::fs::create_dir_all(&roots.config).expect("config dir");
        server::write_owner(&roots.config, "uninitialized-owner").expect("owner marker");
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let result = start_fake_opts(roots.clone(), launcher, opts.clone());
        assert!(matches!(result, Err(StandaloneError::InvalidServerConfig)));
        for forbidden in [
            roots.config.join(settings::MARKER_FILE),
            roots.config.join(settings::SECRETS_FILE),
            roots.config.join(settings::SETTINGS_FILE),
            roots.data.join("runtime"),
            roots.config.join(control::ACTIVE_GENERATION_FILE),
        ] {
            assert!(
                !forbidden.exists(),
                "unexpected initialization write: {}",
                forbidden.display()
            );
        }
        assert!(shared.lock().expect("lock").spawned.is_empty());

        // Ready installation with mismatched owner marker: assets are not
        // prepared and existing settings/secrets bytes are untouched.
        let (_dir2, roots2) = temp_roots();
        prepare_server_owner(&roots2);
        server::write_owner(&roots2.config, "mismatched-owner").expect("mismatched owner marker");
        let settings_before = std::fs::read(roots2.config.join(settings::SETTINGS_FILE)).expect("settings bytes");
        let secrets_before = std::fs::read(roots2.config.join(settings::SECRETS_FILE)).expect("secrets bytes");
        let marker_before = std::fs::read(roots2.config.join(settings::MARKER_FILE)).expect("marker bytes");
        let launcher = FakeLauncher::new();
        let shared = launcher.shared_handle();
        let result = start_fake_opts(roots2.clone(), launcher, opts);
        assert!(matches!(result, Err(StandaloneError::InvalidServerConfig)));
        assert_eq!(
            std::fs::read(roots2.config.join(settings::SETTINGS_FILE)).expect("settings bytes"),
            settings_before
        );
        assert_eq!(
            std::fs::read(roots2.config.join(settings::SECRETS_FILE)).expect("secrets bytes"),
            secrets_before
        );
        assert_eq!(
            std::fs::read(roots2.config.join(settings::MARKER_FILE)).expect("marker bytes"),
            marker_before
        );
        assert!(!roots2.data.join("runtime").exists(), "assets::prepare must not run");
        assert!(!roots2.config.join(control::ACTIVE_GENERATION_FILE).exists());
        assert!(shared.lock().expect("lock").spawned.is_empty());
    }

    #[test]
    fn server_boot_proof_uses_canonical_authority_and_rejects_redirects() {
        use std::net::TcpListener as Listener;

        let listener = Listener::bind(("127.0.0.1", 0)).expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let digest = sha256_hex(b"server-nonce");
        let wrong_digest = sha256_hex(b"other-nonce");
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let thread = {
            let digest = digest.clone();
            let wrong_digest = wrong_digest.clone();
            let requests = requests.clone();
            std::thread::spawn(move || {
                for step in 0..4 {
                    let (mut stream, _) = listener.accept().expect("accept");
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 512];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let read = stream.read(&mut chunk).unwrap_or(0);
                        if read == 0 {
                            break;
                        }
                        request.extend_from_slice(&chunk[..read]);
                    }
                    let text = String::from_utf8_lossy(&request).into_owned();
                    requests.lock().expect("requests").push(text.clone());
                    let canonical = text.lines().any(|line| line == "Host: cv.example.com");
                    let (status, body) = match step {
                        0 if canonical => ("200 OK", digest.as_str()),
                        1 if canonical => ("200 OK", digest.as_str()),
                        2 if canonical => ("302 Found", digest.as_str()),
                        3 => ("200 OK", wrong_digest.as_str()),
                        _ => ("400 Bad Request", ""),
                    };
                    let response = if step == 2 {
                        format!(
                            "HTTP/1.1 {status}\r\nLocation: /elsewhere\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    } else {
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    };
                    let _ = stream.write_all(response.as_bytes());
                }
            })
        };
        let deadline = || Instant::now() + Duration::from_secs(2);
        assert!(boot_proof_matches_at(port, "cv.example.com", &digest, deadline()));
        assert!(!boot_proof_matches_at(
            port,
            &format!("127.0.0.1:{port}"),
            &digest,
            deadline()
        ));
        assert!(!boot_proof_matches_at(port, "cv.example.com", &digest, deadline()));
        assert!(!boot_proof_matches_at(port, "cv.example.com", &digest, deadline()));
        thread.join().expect("server thread");
        let requests = requests.lock().expect("requests");
        assert!(requests[0].contains("Host: cv.example.com\r\n"), "{}", requests[0]);
        for request in requests.iter() {
            let lower = request.to_ascii_lowercase();
            for forbidden in [
                "x-forwarded-host",
                "x-forwarded-proto",
                "x-forwarded-for",
                "x-forwarded-port",
                "x-forwarded-prefix",
                "\r\nforwarded:",
            ] {
                assert!(!lower.contains(forbidden), "no forwarded fields: {request}");
            }
        }
    }

    #[test]
    fn hostile_boot_proof_response_is_rejected() {
        use std::net::TcpListener as Listener;

        let listener = Listener::bind(("127.0.0.1", 0)).expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let expected = sha256_hex(b"correct-nonce");
        let served = expected.clone();
        let thread = std::thread::spawn(move || {
            for body in [b"hostile-garbage".as_slice(), served.as_bytes()] {
                let (mut stream, _) = listener.accept().expect("accept");
                // Drain the request first: closing with unread data would
                // RST the connection and can discard the response.
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.write_all(body);
            }
        });
        assert!(!boot_proof_matches(port, &expected), "hostile response must not verify");
        assert!(boot_proof_matches(port, &expected), "fresh child digest verifies");
        thread.join().expect("server thread");
    }

    #[test]
    fn orphaned_trash_with_storage_is_reported_not_pruned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let parent = dir.path().join("runtime");
        let kept = parent.join(".trash-1/storage/app");
        std::fs::create_dir_all(&kept).expect("trash storage");
        let bare = parent.join(".trash-2");
        std::fs::create_dir_all(&bare).expect("bare trash");
        let found = scan_orphaned_trash(&parent);
        assert_eq!(found, vec![parent.join(".trash-1")]);
        assert!(kept.is_dir(), "scan never prunes");
    }

    #[test]
    fn descendant_sleeper_helper() {
        if std::env::var_os("CV_TEST_DESCENDANT_SLEEPER").is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[cfg(unix)]
    #[test]
    fn scheduler_role_termination_signals_the_scheduler_descendant() {
        use std::io::BufRead as _;
        let mut child = ProcCommand::new("/bin/sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn shell");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("read child pid");
        let descendant: u32 = line.trim().parse().expect("descendant pid");
        let mut launcher = RealLauncher;
        assert!(launcher.terminate(Role::Scheduler, &mut child), "termination delivered");
        let deadline = Instant::now() + Duration::from_secs(3);
        while pid_alive(descendant) || !matches!(child.try_wait(), Ok(Some(_))) {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let _ = sigterm(descendant);
                panic!("scheduler descendant {descendant} survived role termination");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn descendant_scan_detects_same_exe_orphans() {
        let _guard = unit_guard();
        let started_after = process_started(std::process::id());
        assert!(descendants_gone(started_after, &[]), "none before spawn");
        let mut sleeper = ProcCommand::new(std::env::current_exe().expect("test exe"))
            .args([
                "standalone::supervisor::tests::descendant_sleeper_helper",
                "--exact",
                "--nocapture",
            ])
            .env("CV_TEST_DESCENDANT_SLEEPER", "1")
            .spawn()
            .expect("spawn sleeper helper");
        let detected = poll_until_scan(started_after);
        let pid = sleeper.id();
        sleeper.kill().expect("kill sleeper");
        let _ = sleeper.wait();
        assert!(detected, "scan sees the same-executable orphan (pid {pid})");
        assert!(
            await_descendants_gone(started_after, &[], Duration::from_secs(3)),
            "scan confirms exit after kill"
        );
    }

    #[test]
    fn seeded_theme_rows_do_not_count_as_application_content() {
        let _guard = unit_guard();
        let (_dir, roots) = temp_roots();
        let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
        std::fs::create_dir_all(&paths.data).expect("data");
        {
            let connection = rusqlite::Connection::open(&paths.database).expect("db");
            connection
                .execute_batch(
                    "CREATE TABLE cv_themes (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        key TEXT NOT NULL UNIQUE,
                        name TEXT NOT NULL,
                        description TEXT NOT NULL,
                        tokens TEXT NOT NULL,
                        active BOOLEAN NOT NULL DEFAULT 0,
                        created_at INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL
                    );
                    INSERT INTO cv_themes (key, name, description, tokens, active, created_at, updated_at) VALUES
                        ('classic', 'Classic', 'd', '{}', 1, 0, 0),
                        ('column', 'Column', 'd', '{}', 0, 0, 0),
                        ('editorial', 'Editorial', 'd', '{}', 0, 0, 0),
                        ('notebook', 'Notebook', 'd', '{}', 0, 0, 0);",
                )
                .expect("seed theme rows");
        }

        verify_empty_bootstrap_database(&paths).expect("seeded theme rows are migration-owned");

        rusqlite::Connection::open(&paths.database)
            .expect("db")
            .execute(
                "INSERT INTO cv_themes (key, name, description, tokens, active, created_at, updated_at) \
                 VALUES ('custom', 'Custom', 'd', '{}', 0, 0, 0)",
                [],
            )
            .expect("extra theme");
        assert!(matches!(
            verify_empty_bootstrap_database(&paths),
            Err(StandaloneError::InvalidDatabase)
        ));
    }

    fn poll_until_scan(started_after: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !descendants_gone(started_after, &[]) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    fn poll_dead(pids: &[u32]) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if pids.iter().all(|pid| !pid_alive(*pid)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    }
}
