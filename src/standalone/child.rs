use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};

use serde::{Deserialize, Serialize};

use super::StandaloneError;
use super::ports::Ports;
use super::server::{SESSION_LIFETIME_MINUTES, ServerConfig};
use super::settings;

/// Environment marker only a supervisor-spawned child (or a framework
/// descendant inheriting it) carries.
pub const CHILD_MARKER_ENV: &str = "CV_STANDALONE_CHILD";
/// Non-secret locator of the private child-config file framework
/// descendants read (their stdin is the null device).
pub const CHILD_CONFIG_ENV: &str = "CV_STANDALONE_CONFIG_FILE";
/// Unix liveness fd inherited by direct children (kept separate from the
/// startup-config pipe on stdin): reads EOF when the supervisor dies.
pub const LIVENESS_FD_ENV: &str = "CV_STANDALONE_LIVENESS_FD";
/// Windows generation lease file (no inherited fds): the supervisor
/// holds an exclusive lock on it for the generation's lifetime;
/// children poll it and exit when the lock becomes acquirable.
pub const LEASE_FILE_ENV: &str = "CV_STANDALONE_LEASE_FILE";
/// Generation id bound to the locator env; descendants must present the
/// id of the generation directory their locator lives in.
pub const GENERATION_ENV: &str = "CV_STANDALONE_GENERATION";
/// Per-role post-boot readiness file (queue/scheduler role configs only):
/// the child writes it from the framework `booted` hook, then waits for
/// attempt admission there. Stripped from the persisted locator payload
/// so descendants never signal or wait.
pub const READY_FILE_ENV: &str = "STANDALONE_READY_FILE";

#[cfg(any(unix, windows))]
pub(crate) fn current_started(pid: u32) -> Option<u64> {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .ok()?;
    Some(system.process(sysinfo::Pid::from(pid as usize))?.start_time())
}

// Non-Copy on every platform (uniform clone/borrow discipline, so the
// Windows lease PathBuf can never be moved out of borrowed state).
#[cfg(unix)]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Liveness {
    pub fd: std::os::fd::RawFd,
}
#[cfg(windows)]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Liveness {
    pub lease_file: PathBuf,
}
#[cfg(not(any(unix, windows)))]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Liveness {
    pub _unit: (),
}

thread_local! {
    /// Supervisor thread bridge so `database::initialize` (which spawns
    /// fixed-signature children on the supervisor thread) also equips its
    /// migration children with the liveness watch.
    static LIVENESS: std::cell::RefCell<Option<Liveness>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn set_liveness(liveness: Option<Liveness>) {
    LIVENESS.with(|slot| *slot.borrow_mut() = liveness);
}

pub(crate) type RegisterFn = dyn Fn(&Child, &str) -> Result<(), StandaloneError> + Send + Sync;

thread_local! {
    /// Registration hook for `database::initialize` children (fixed
    /// `child::run` signature, supervisor thread): invoked with the
    /// just-spawned child *before* its startup configuration is written
    /// to stdin, so ownership is recorded before the child can work.
    static REGISTER_HOOK: std::cell::RefCell<Option<std::rc::Rc<RegisterFn>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn set_register_hook(hook: Option<std::rc::Rc<RegisterFn>>) {
    REGISTER_HOOK.with(|slot| *slot.borrow_mut() = hook);
}

fn thread_register_hook() -> Option<std::rc::Rc<RegisterFn>> {
    REGISTER_HOOK.with(|slot| slot.borrow().clone())
}

fn thread_liveness() -> Option<Liveness> {
    LIVENESS.with(|slot| slot.borrow().clone())
}

#[cfg(windows)]
pub(crate) fn lease_liveness(lease_file: PathBuf) -> Liveness {
    Liveness { lease_file }
}

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const CONFIG_VERSION: u32 = 1;

/// Commands a supervisor may spawn directly, receiving their startup
/// configuration on stdin.
const DIRECT_COMMANDS: &[&str] = &[
    "migrate",
    "standalone:init",
    "standalone:recover",
    "workspace:export",
    "workspace:import",
    "workspace:inspect",
    "workspace:prepare",
    "serve",
    "queue:work",
    "queue:restart",
    "schedule:work",
    "reverb:start",
];
/// One-shot helpers: spawned with a (possibly stored long-running role)
/// config but must never signal readiness or hold for admission — their
/// `booted` hook would block before the helper command runs (e.g.
/// `queue:restart` during a drain, when the marker is already revoked).
/// `run_inner` strips [`READY_FILE_ENV`] from their payload at this
/// shared seam, so no caller can leak it.
const ONE_SHOT_COMMANDS: &[&str] = &[
    "migrate",
    "standalone:init",
    "standalone:recover",
    "workspace:export",
    "workspace:import",
    "workspace:inspect",
    "workspace:prepare",
    "queue:restart",
];
/// Commands the framework self-spawns with null stdin; these inherit the
/// locator and read the config file instead. The sample `inspire` task is
/// deliberately absent.
const DESCENDANT_COMMANDS: &[&str] = &["schedule:run", "sources:fetch", "workflow:recover", "workflow:prune"];

const PLATFORM_ENV: &[&str] = &[
    // Portable essentials (locale, display, temp).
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
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    // Windows system/known-folder environment (lookups are no-ops elsewhere).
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
];

/// Everything a spawned child needs to boot as standalone: the executable
/// and runtime to run, the private locator file for descendants, and the
/// explicit Laravel environment overrides. Override values routinely carry
/// secrets (APP_KEY), so Debug is implemented by hand and shows only keys.
#[derive(Clone, PartialEq, Eq)]
pub struct ChildConfig {
    pub executable: PathBuf,
    pub runtime: PathBuf,
    pub config_file: PathBuf,
    pub overrides: Vec<(String, String)>,
}

impl std::fmt::Debug for ChildConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChildConfig")
            .field("executable", &self.executable)
            .field("runtime", &self.runtime)
            .field("config_file", &self.config_file)
            .field(
                "override_keys",
                &self.overrides.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct ConfigFile {
    version: u32,
    runtime: PathBuf,
    overrides: Vec<(String, String)>,
}

impl ChildConfig {
    /// Serialize the startup configuration. Direct children receive
    /// the full payload on stdin; the payload persisted to the locator
    /// file (`include_ai_key = false`) never contains the AI key, so
    /// no key material is materialized at rest and framework
    /// descendants reading the file can never receive it.
    fn payload(&self, include_ai_key: bool) -> Result<Vec<u8>, StandaloneError> {
        let overrides = if include_ai_key {
            self.overrides.clone()
        } else {
            self.overrides
                .iter()
                .filter(|(name, _)| name != "AI_API_KEY" && name != READY_FILE_ENV)
                .cloned()
                .collect()
        };
        let file = ConfigFile {
            version: CONFIG_VERSION,
            runtime: self.runtime.clone(),
            overrides,
        };
        let mut bytes = serde_json::to_vec(&file).map_err(|_| StandaloneError::InvalidChildConfig)?;
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(StandaloneError::InvalidChildConfig);
        }
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// This config with the standalone database connection forced to `url`
    /// (the only supported driver; there is no PostgreSQL fallback).
    pub(crate) fn with_database_url(&self, url: String) -> Self {
        let mut config = self.clone();
        config.set_override("DB_CONNECTION", "sqlite");
        config.set_override("DATABASE_URL", &url);
        config
    }

    /// This config with every managed service address bound to loopback at
    /// the effective ports: HTTP server and `APP_URL`, Reverb server bind
    /// and publish endpoint, the browser origin allowlist, the Reverb
    /// request-size limit, and the effective Chrome debugging port.
    /// The full managed-port contract is enforced here: 49152-65535 and
    /// distinct.
    pub fn try_with_ports(mut self, ports: &Ports) -> Result<Self, StandaloneError> {
        ports.validate()?;
        self.set_override("SERVER_HOST", "127.0.0.1");
        self.set_override("SERVER_PORT", &ports.http.to_string());
        self.set_override("APP_URL", &format!("http://127.0.0.1:{}", ports.http));
        self.set_override("REVERB_SERVER_HOST", "127.0.0.1");
        self.set_override("REVERB_SERVER_PORT", &ports.reverb.to_string());
        self.set_override("REVERB_HOST", "127.0.0.1");
        self.set_override("REVERB_PORT", &ports.reverb.to_string());
        self.set_override("REVERB_SCHEME", "http");
        self.set_override("REVERB_APP_ALLOWED_ORIGINS", "127.0.0.1");
        self.set_override("REVERB_MAX_REQUEST_SIZE", "100000");
        self.set_override("BROWSER_DEBUG_PORT", &ports.chrome.to_string());
        Ok(self)
    }

    /// Persisted descendant locator payload (stdin-only keys stripped).
    pub(crate) fn persisted_payload(&self) -> Result<Vec<u8>, StandaloneError> {
        self.payload(false)
    }

    /// Apply server-mode overrides after [`Self::try_with_ports`] so the
    /// canonical HTTPS origin, secure host-only cookie, production settings
    /// and exact Reverb origin replace the loopback desktop values without
    /// duplicating keys. Bind and publisher stay on loopback.
    pub fn with_server(mut self, cfg: &ServerConfig, installation_id: &str) -> Self {
        let origin = cfg.origin.origin().ascii_serialization();
        let host = cfg.origin.host_str().unwrap_or_default().to_owned();
        let suffix: String = installation_id.chars().take(16).collect();
        let session_cookie = format!("__Host-cv_{suffix}");
        let session_lifetime = SESSION_LIFETIME_MINUTES.to_string();
        self.overrides.retain(|(name, _)| name != "SESSION_DOMAIN");
        self = self
            .with_env("STANDALONE_SERVER", "true")
            .with_env("STANDALONE_SERVER_ORIGIN", &origin)
            .with_env("APP_URL", &origin)
            .with_env("APP_ENV", "production")
            .with_env("APP_DEBUG", "false")
            .with_env("SESSION_COOKIE", &session_cookie)
            .with_env("SESSION_PATH", "/")
            .with_env("SESSION_SECURE_COOKIE", "true")
            .with_env("SESSION_HTTP_ONLY", "true")
            .with_env("SESSION_SAME_SITE", "strict")
            .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
            .with_env("SESSION_LIFETIME", &session_lifetime)
            .with_env("SESSION_DRIVER", "database")
            .with_env("CACHE_STORE", "database")
            .with_env("QUEUE_CONNECTION", "database")
            .with_env("WORKFLOW_STORE", "database")
            .with_env("BROADCAST_CONNECTION", "reverb")
            .with_env("REVERB_SERVER_HOST", "127.0.0.1")
            .with_env("REVERB_HOST", "127.0.0.1")
            .with_env("REVERB_SCHEME", "http")
            .with_env("REVERB_APP_ALLOWED_ORIGINS", &host);
        match &cfg.remote_browser {
            Some(url) => {
                self = self.with_env("STANDALONE_REMOTE_BROWSER_URL", &url.origin().ascii_serialization());
            }
            None => self
                .overrides
                .retain(|(name, _)| name != "STANDALONE_REMOTE_BROWSER_URL"),
        }
        self
    }

    pub(crate) fn with_env(mut self, key: &str, value: &str) -> Self {
        self.set_override(key, value);
        self
    }

    fn set_override(&mut self, key: &str, value: &str) {
        if let Some((_, existing)) = self.overrides.iter_mut().find(|(name, _)| name == key) {
            *existing = value.to_owned();
        } else {
            self.overrides.push((key.to_owned(), value.to_owned()));
        }
    }

    fn override_value(&self, key: &str) -> Option<&str> {
        self.overrides
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

/// Spawn `command` from this executable with an explicit, cleared
/// environment, the verified runtime as cwd, and the startup configuration
/// on stdin. The same configuration is written privately to
/// `config.config_file` first: framework descendants (null stdin) locate it
/// through the inherited environment.
pub fn run(command: &str, args: &[&str], config: &ChildConfig) -> Result<Child, StandaloneError> {
    let liveness = thread_liveness();
    run_with_liveness(command, args, config, liveness.as_ref())
}

/// Like [`run`], plus the supervisor liveness watch: on Unix the child
/// inherits the pipe read end as fd 3 (separate from the stdin config
/// pipe) and exits when the supervisor dies; on Windows it polls the
/// supervisor's pid/start instead. Chrome spawned later by a child is
/// outside this ownership: it never reads the pipe and is never killed
/// by the supervisor.
pub(crate) fn run_with_liveness(
    command: &str,
    args: &[&str],
    config: &ChildConfig,
    liveness: Option<&Liveness>,
) -> Result<Child, StandaloneError> {
    let hook = thread_register_hook();
    run_inner(command, args, config, liveness, Stdio::inherit(), hook.as_deref())
}

/// Like [`run_with_liveness`], invoking `register` with the spawned
/// child before its startup configuration is delivered.
pub(crate) fn run_with_liveness_registered(
    command: &str,
    args: &[&str],
    config: &ChildConfig,
    liveness: Option<&Liveness>,
    register: &RegisterFn,
) -> Result<Child, StandaloneError> {
    run_inner(command, args, config, liveness, Stdio::inherit(), Some(register))
}

/// Like [`run`], with the child's stderr routed as given (maintenance
/// fixtures capture migration diagnostics this way).
pub fn run_with_stderr(
    command: &str,
    args: &[&str],
    config: &ChildConfig,
    stderr: Stdio,
) -> Result<Child, StandaloneError> {
    let hook = thread_register_hook();
    let liveness = thread_liveness();
    run_inner(command, args, config, liveness.as_ref(), stderr, hook.as_deref())
}

fn run_inner(
    command: &str,
    args: &[&str],
    config: &ChildConfig,
    liveness: Option<&Liveness>,
    stderr: Stdio,
    register: Option<&RegisterFn>,
) -> Result<Child, StandaloneError> {
    if !DIRECT_COMMANDS.contains(&command) {
        return Err(StandaloneError::InvalidChildConfig);
    }
    // One-shot helpers never carry the ready env (see ONE_SHOT_COMMANDS):
    // strip it here so every spawn seam is covered, not just callers
    // that remember to.
    let helper_config;
    let config = if ONE_SHOT_COMMANDS.contains(&command) {
        helper_config = {
            let mut stripped = config.clone();
            stripped.overrides.retain(|(name, _)| name != READY_FILE_ENV);
            stripped
        };
        &helper_config
    } else {
        config
    };
    let payload = config.payload(true)?;
    let file_payload = config.persisted_payload()?;
    if let Some(parent) = config.config_file.parent() {
        settings::ensure_private_dir(parent)?;
    }
    // Persisted locator (descendants): AI key stripped, stdin-only.
    settings::write_private_atomic(&config.config_file, &file_payload)?;

    let mut command_builder = Command::new(&config.executable);
    command_builder
        .arg(command)
        .args(args)
        .current_dir(&config.runtime)
        .env_clear()
        .envs(platform_env())
        .env(CHILD_MARKER_ENV, "1")
        .env(CHILD_CONFIG_ENV, &config.config_file)
        .env_remove(super::update_install::UPDATE_ATTEMPT_ENV)
        .stdin(Stdio::piped())
        .stderr(stderr);
    #[cfg(unix)]
    if let Some(fd) = liveness.map(|liveness| liveness.fd) {
        // The child always finds the read end at fd 3, whatever its
        // number is in the supervisor.
        command_builder.env(LIVENESS_FD_ENV, "3");
        use std::os::unix::process::CommandExt as _;
        // ponytail: dup2/close via extern; a libc dep for two calls is not worth it.
        unsafe extern "C" {
            fn dup2(oldfd: i32, newfd: i32) -> i32;
            fn close(fd: i32) -> i32;
        }
        // SAFETY: pre_exec runs in the forked child before exec. dup2 to
        // fd 3 clears close-on-exec; when the source already is fd 3
        // dup2 would be a no-op keeping CLOEXEC, so route it through a
        // scratch fd first.
        unsafe {
            command_builder.pre_exec(move || {
                if fd == 3 {
                    if dup2(3, 42) < 0 || dup2(42, 3) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    close(42);
                } else if dup2(fd, 3) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    if let Some(lease) = liveness {
        command_builder
            .env(LEASE_FILE_ENV, &lease.lease_file)
            .creation_flags(0x0000_0200); // CREATE_NEW_PROCESS_GROUP: cooperative CTRL_C target
    }
    #[cfg(windows)]
    use std::os::windows::process::CommandExt as _;
    if let Some(generation) = config_generation(&config.config_file) {
        command_builder.env(GENERATION_ENV, generation);
    }
    let _ = liveness;
    let mut child = command_builder.spawn()?;
    if let Some(register) = register
        && let Err(error) = register(&child, command)
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&payload)?;
    }
    Ok(child)
}

/// The generation id of a generation-scoped config file
/// (`<config>/generations/<gen>/child.json`), if it has that shape.
/// Locate `(config root, generation id, generation dir, rest)` for a
/// generation-scoped path of either shape:
/// `<config>/generations/<gen>/<file>` or the per-attempt
/// `<config>/generations/<gen>/attempts/<n>/<file>`.
fn generation_layout(path: &Path) -> Option<(PathBuf, String, PathBuf, PathBuf)> {
    let dirs: Vec<&Path> = path.ancestors().skip(1).collect();
    let j = dirs.iter().position(|dir| {
        dir.file_name().map(|name| name.to_string_lossy()) == Some(super::control::GENERATIONS_DIR.into())
    })?;
    if j == 0 {
        return None;
    }
    let gen_dir = dirs[j - 1];
    let generation = gen_dir.file_name()?.to_string_lossy().into_owned();
    if !super::control::valid_generation_id(&generation) {
        return None;
    }
    let config = dirs.get(j + 1)?;
    let rest = path.strip_prefix(gen_dir).ok()?.to_path_buf();
    Some((config.to_path_buf(), generation, gen_dir.to_path_buf(), rest))
}

fn config_generation(config_file: &Path) -> Option<String> {
    generation_layout(config_file).map(|(_, generation, _, _)| generation)
}

fn platform_env() -> Vec<(String, OsString)> {
    PLATFORM_ENV
        .iter()
        .filter_map(|key| std::env::var_os(key).map(|value| ((*key).to_owned(), value)))
        .collect()
}

/// The only operator environment carried across a same-process server
/// update exec. Application secrets, AI keys, credential IPC tokens and
/// child locators are deliberately absent; `CV_SERVER_*` launch settings
/// are added by the caller from its own explicit allowlist.
pub(crate) const SERVER_LAUNCHER_ENV: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
];

pub(crate) fn server_launcher_env() -> Vec<(OsString, OsString)> {
    SERVER_LAUNCHER_ENV
        .iter()
        .filter_map(|key| std::env::var_os(key).map(|value| (OsString::from(key), value)))
        .collect()
}

/// Entry point for the binary's standalone child (`main.rs`): returns
/// `None` when the supervisor marker is absent (hosted boot is untouched),
/// otherwise runs the allowlisted command with the decoded configuration
/// and never falls back to a hosted boot.
pub fn try_main() -> Option<ExitCode> {
    if std::env::var_os(CHILD_MARKER_ENV).as_deref() != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    start_liveness_watchdog();
    let code = match run_child() {
        Ok(code) => code,
        Err(_) => {
            eprintln!("standalone child configuration is invalid");
            ExitCode::from(1)
        }
    };
    Some(code)
}

fn run_child() -> Result<ExitCode, StandaloneError> {
    let command = command_name().ok_or(StandaloneError::InvalidChildConfig)?;
    let locator = std::env::var_os(CHILD_CONFIG_ENV).filter(|path| !path.is_empty());
    let bytes = if DESCENDANT_COMMANDS.contains(&command.as_str()) {
        // Framework descendants inherit the locator and a null stdin; they
        // must never read (or block on) stdin.
        let locator = locator.ok_or(StandaloneError::InvalidChildConfig)?;
        let locator = PathBuf::from(locator);
        let generation_env = std::env::var(GENERATION_ENV).ok().filter(|value| !value.is_empty());
        let discovered = crate::standalone::Roots::discover().map_err(StandaloneError::Io)?;
        validate_descendant_locator(&locator, generation_env.as_deref(), &discovered.config)?;
        read_bounded(&locator)?
    } else if DIRECT_COMMANDS.contains(&command.as_str()) {
        read_bounded_stdin()?
    } else {
        return Err(StandaloneError::InvalidChildConfig);
    };

    let file: ConfigFile = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidChildConfig)?;
    if file.version != CONFIG_VERSION || !file.runtime.is_absolute() || !file.runtime.is_dir() {
        return Err(StandaloneError::InvalidChildConfig);
    }
    let config = ChildConfig {
        executable: PathBuf::new(),
        runtime: file.runtime,
        config_file: PathBuf::new(),
        overrides: file.overrides,
    };
    let database_url = config
        .override_value("DATABASE_URL")
        .ok_or(StandaloneError::InvalidChildConfig)?;
    if !database_url.starts_with("sqlite:") {
        return Err(StandaloneError::InvalidChildConfig);
    }

    // Queue/scheduler intake is gated post-boot by the framework
    // `booted` hook (`worker_booted`): the child signals genuine
    // readiness, then holds before its command polls any work until
    // the supervisor publishes this exact attempt.

    let mut overrides = config.overrides;
    // Only direct web/queue children may receive the supervisor-derived
    // AI key from the stdin payload. Every other role and every
    // framework descendant is stripped, so a locator file written for
    // one role can never leak the key into another process tree.
    let receives_ai_key = matches!(command.as_str(), "serve" | "queue:work");
    overrides.retain(|(key, _)| receives_ai_key || key != "AI_API_KEY");
    overrides.push((
        "APP_BASE_PATH".to_owned(),
        config.runtime.to_string_lossy().into_owned(),
    ));
    Ok(crate::configure().with_envs(overrides).run())
}

/// Framework `booted` hook (registered in `app::configure`, standalone
/// builds only). Queue/scheduler children carry a per-role
/// [`READY_FILE_ENV`] path: write it once the framework has booted —
/// the supervisor's genuine-readiness evidence for this
/// generation+attempt — then hold intake until the supervisor has run
/// recovery, committed durable storage cutover, and published the
/// attempt marker. Children without the env (HTTP, Reverb, helpers,
/// descendants) pass straight through. The wait blocks the boot
/// thread, which is exactly the point: the worker command has not
/// started polling yet, and supervisor teardown (SIGTERM/kill) or the
/// liveness watchdog ends a wait that will never be admitted.
pub(crate) async fn worker_booted(_container: laravel::container::Container) -> laravel::Result<()> {
    let boot = laravel::config()
        .section::<crate::config::services::StandaloneBoot>()
        .clone();
    let Some(ready) = boot.ready_file.filter(|value| !value.trim().is_empty()) else {
        return Ok(());
    };
    settings::write_private_atomic(Path::new(&ready), b"ready\n").map_err(|error| laravel::Error::new(500, error))?;
    let missing = || laravel::Error::msg("standalone attempt identity is missing");
    let config = crate::config::services::local_config_dir().ok_or_else(missing)?;
    let generation = crate::config::services::local_generation().ok_or_else(missing)?;
    let attempt = boot.attempt.filter(|value| !value.is_empty()).ok_or_else(missing)?;
    wait_for_admission(&config, &generation, &attempt)
        .map_err(|_| laravel::Error::msg("standalone attempt admission unavailable"))?;
    Ok(())
}

pub(crate) fn wait_for_admission(config: &Path, generation: &str, attempt: &str) -> Result<(), StandaloneError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !super::control::admitted(config, generation, attempt) {
        if std::time::Instant::now() >= deadline || super::control::active_generation(config)? != generation {
            return Err(StandaloneError::BootFailed);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Ok(())
}

/// The framework command for this invocation: the first argument that is
/// not a global flag (descendants lead with `--no-interaction`).
fn command_name() -> Option<String> {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let arg = arg.to_string_lossy();
        if arg == "--" {
            return args.next().map(|next| next.to_string_lossy().into_owned());
        }
        if !arg.starts_with('-') {
            return Some(arg.into_owned());
        }
    }
    None
}

/// Exit promptly when the supervisor dies, so a killed supervisor never
/// leaves managed workers behind to duplicate jobs. Unix: block reading
/// the inherited pipe (EOF when every write end is gone). Windows: poll
/// the supervisor pid/start identity.
#[cfg(unix)]
fn start_liveness_watchdog() {
    use std::os::fd::BorrowedFd;
    // Absent env means an unsupervised direct spawn (test fixtures driving
    // `database::initialize`); supervisor-spawned children always set it,
    // and a present-but-broken watch is fatal, never silently disabled.
    let Some(raw) = std::env::var_os(LIVENESS_FD_ENV) else {
        return;
    };
    let Some(fd) = raw.to_string_lossy().parse::<i32>().ok().filter(|fd| *fd > 2) else {
        std::process::exit(97);
    };
    let Ok(owned) = (unsafe { BorrowedFd::borrow_raw(fd) }).try_clone_to_owned() else {
        std::process::exit(97);
    };
    let mut file = std::fs::File::from(owned);
    let _watchdog = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut byte = [0u8; 1];
        loop {
            match file.read(&mut byte) {
                Ok(0) | Err(_) => std::process::exit(97),
                Ok(_) => {}
            }
        }
    });
}

#[cfg(windows)]
fn start_liveness_watchdog() {
    // Absent env means an unsupervised direct spawn; a present lease
    // file is polled fail-closed: acquiring its lock (or the file
    // vanishing) means the generation ended without us.
    let Some(lease_raw) = std::env::var_os(LEASE_FILE_ENV) else {
        return;
    };
    if lease_raw.is_empty() {
        std::process::exit(97);
    }
    let lease_file = std::path::PathBuf::from(lease_raw);
    let _watchdog = std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(&lease_file) else {
                std::process::exit(97);
            };
            match file.try_lock() {
                Ok(()) => std::process::exit(97),
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(_)) => {}
            }
        }
    });
}

#[cfg(not(any(unix, windows)))]
fn start_liveness_watchdog() {}

/// Descendants (null stdin) must prove they belong to the active serving
/// generation. There is no legacy path: the locator must be exactly
/// `<account-config>/generations/<gen>/attempts/<active>/child.json` (canonical identity,
/// no links anywhere), the environment generation must match, the
/// generation marker must parse to that exact generation, the active
/// marker must name it, and the recorded supervisor owner must still be
/// alive. Any deviation is rejected fail-closed.
fn validate_descendant_locator(
    locator: &Path,
    generation_env: Option<&str>,
    discovered_config: &Path,
) -> Result<(), StandaloneError> {
    use super::control;
    fn invalid() -> StandaloneError {
        StandaloneError::InvalidChildConfig
    }

    if !locator.is_absolute() {
        return Err(invalid());
    }
    if std::fs::symlink_metadata(locator)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(true)
    {
        return Err(invalid());
    }
    let (config, generation, gen_dir, rest) = generation_layout(locator).ok_or_else(invalid)?;
    if generation_env != Some(generation.as_str()) {
        return Err(invalid());
    }
    let config = config.as_path();
    let gen_dir = gen_dir.as_path();

    // Exact canonical identity bound to the independently discovered
    // account root (never merely the locator's own ancestors, which a
    // fabricated tree could satisfy): canonicalizing both sides
    // resolves symlinked ancestors (e.g. /tmp -> /private/tmp) while
    // any link inside the generations tree breaks the expected path.
    let config_canon = std::fs::canonicalize(discovered_config).map_err(|_| invalid())?;
    if std::fs::canonicalize(config).map_err(|_| invalid())? != config_canon {
        return Err(invalid());
    }
    let gen_canon = std::fs::canonicalize(gen_dir).map_err(|_| invalid())?;
    if gen_canon != config_canon.join(control::GENERATIONS_DIR).join(&generation) {
        return Err(invalid());
    }
    let locator_canon = std::fs::canonicalize(locator).map_err(|_| invalid())?;
    if locator_canon != gen_canon.join(&rest) {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&gen_canon)
            .map(|metadata| metadata.permissions().mode())
            .map_err(|_| invalid())?;
        if mode & 0o077 != 0 {
            return Err(invalid());
        }
    }

    if control::active_generation(config).ok().as_deref() != Some(generation.as_str()) {
        return Err(invalid());
    }
    #[derive(Deserialize)]
    struct GenerationRecord {
        version: u32,
        generation: String,
        owner_pid: u32,
        owner_started: u64,
    }
    let marker_path = gen_dir.join(control::GENERATION_FILE);
    if std::fs::symlink_metadata(&marker_path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(true)
    {
        return Err(invalid());
    }
    let marker_text = std::fs::read_to_string(&marker_path).map_err(|_| invalid())?;
    let marker: GenerationRecord = serde_json::from_str(&marker_text).map_err(|_| invalid())?;
    if marker.version != 1
        || marker.generation != generation
        || marker.owner_started == 0
        || !owner_alive(marker.owner_pid, marker.owner_started)
    {
        return Err(invalid());
    }
    let active = gen_dir.join(control::ACTIVE_ATTEMPT_FILE);
    let metadata = std::fs::symlink_metadata(&active).map_err(|_| invalid())?;
    if !metadata.is_file() || metadata.len() > 20 {
        return Err(invalid());
    }
    let attempt = String::from_utf8(read_bounded(&active)?).map_err(|_| invalid())?;
    if attempt.parse::<usize>().map_err(|_| invalid())?.to_string() != attempt
        || rest != Path::new("attempts").join(attempt).join("child.json")
    {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(any(unix, windows))]
fn owner_alive(pid: u32, started: u64) -> bool {
    // Zero start time is never a wildcard.
    started != 0 && current_started(pid).is_some_and(|current| current == started)
}

#[cfg(not(any(unix, windows)))]
fn owner_alive(_pid: u32, _started: u64) -> bool {
    false
}

fn read_bounded_stdin() -> Result<Vec<u8>, StandaloneError> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(StandaloneError::InvalidChildConfig);
    }
    Ok(bytes)
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, StandaloneError> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(StandaloneError::InvalidChildConfig);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standalone::control;

    fn layout(owner_pid: u32, owner_started: u64) -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let generation = "e".repeat(32);
        let gen_dir = config.join(control::GENERATIONS_DIR).join(&generation);
        std::fs::create_dir_all(&gen_dir).expect("gen dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&gen_dir, std::fs::Permissions::from_mode(0o700)).expect("mode");
        }
        let locator = gen_dir.join("attempts/1/child.json");
        std::fs::create_dir_all(locator.parent().unwrap()).unwrap();
        std::fs::write(&locator, b"{}").expect("locator");
        std::fs::write(gen_dir.join("active-attempt"), b"1").unwrap();
        std::fs::write(
            gen_dir.join(control::GENERATION_FILE),
            serde_json::json!({
                "version": 1, "generation": generation,
                "owner_pid": owner_pid, "owner_started": owner_started,
            })
            .to_string(),
        )
        .expect("marker");
        std::fs::write(config.join(control::ACTIVE_GENERATION_FILE), format!("{generation}\n")).expect("active");
        (dir, locator, generation)
    }

    #[test]
    fn provisional_worker_waits_for_exact_attempt_before_sqlite_write() {
        let (dir, _, generation) = layout(1, 1);
        let config = dir.path().join("config");
        let marker = config
            .join(control::GENERATIONS_DIR)
            .join(&generation)
            .join(control::ACTIVE_ATTEMPT_FILE);
        let file = dir.path().join("queue.sqlite");
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch("CREATE TABLE work(id INTEGER)").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            wait_for_admission(&config, &generation, "2").unwrap();
            rusqlite::Connection::open(file)
                .unwrap()
                .execute_batch("INSERT INTO work VALUES(1)")
                .unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        let count = || {
            db.query_row("SELECT COUNT(*) FROM work", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(count(), 0);
        std::fs::write(marker, "2").unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
        assert_eq!(count(), 1);
    }

    #[test]
    fn server_child_payload_keeps_server_env_and_strips_ai_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = crate::standalone::ServerConfig::parse("https://cv.example.com", None, None).expect("server");
        let config = ChildConfig {
            executable: PathBuf::from("/bin/true"),
            runtime: dir.path().to_path_buf(),
            config_file: dir.path().join("child.json"),
            overrides: vec![
                ("AI_API_KEY".to_string(), "secret-canary".to_string()),
                ("SESSION_COOKIE".to_string(), "cv_local_old".to_string()),
            ],
        }
        .try_with_ports(&Ports::default())
        .expect("ports")
        .with_server(&server, "0123456789abcdef")
        .with_env("AI_API_KEY", "secret-canary");
        let locator = String::from_utf8_lossy(&config.payload(false).expect("locator")).into_owned();
        assert!(locator.contains("STANDALONE_SERVER"), "{locator}");
        assert!(locator.contains("https://cv.example.com"), "{locator}");
        assert!(locator.contains("__Host-cv_0123456789abcdef"), "{locator}");
        assert!(!locator.contains("AI_API_KEY"), "{locator}");
        assert!(!locator.contains("secret-canary"), "{locator}");
    }

    #[test]
    fn persisted_payload_never_contains_ai_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ChildConfig {
            executable: PathBuf::from("/bin/true"),
            runtime: dir.path().to_path_buf(),
            config_file: dir.path().join("child.json"),
            overrides: vec![
                ("AI_API_KEY".to_string(), "secret-canary".to_string()),
                ("DATABASE_URL".to_string(), "sqlite:/tmp/x.db".to_string()),
            ],
        };

        // Direct web/queue children read their full payload from stdin.
        let stdin_payload = config.payload(true).expect("stdin payload");
        assert!(String::from_utf8_lossy(&stdin_payload).contains("secret-canary"));

        // The persisted locator file (read by framework descendants)
        // must never materialize the key at rest.
        let file_payload = config.payload(false).expect("file payload");
        let file_text = String::from_utf8_lossy(&file_payload);
        assert!(!file_text.contains("secret-canary"), "{file_text}");
        assert!(!file_text.contains("AI_API_KEY"), "{file_text}");
        assert!(file_text.contains("DATABASE_URL"), "{file_text}");
    }

    #[test]
    fn valid_generation_descendant_is_accepted() {
        let pid = std::process::id();
        let started = current_started(pid).expect("own start");
        let (dir, locator, generation) = layout(pid, started);
        let discovered = dir.path().join("config");
        assert!(validate_descendant_locator(&locator, Some(&generation), &discovered).is_ok());

        // A fabricated tree under a different root than the discovered
        // account root is rejected even though it is internally consistent.
        let other = tempfile::tempdir().expect("other");
        assert!(validate_descendant_locator(&locator, Some(&generation), other.path()).is_err());
    }

    #[test]
    fn descendants_reject_wrong_root_and_revoked_attempts() {
        let pid = std::process::id();
        let (dir, locator, generation) = layout(pid, current_started(pid).unwrap());
        let discovered = dir.path().join("config");
        let gen_dir = locator.ancestors().nth(3).unwrap();
        for path in [
            "attempts/0/child.json",
            "attempts/01/child.json",
            "child.json",
            "attempts/1/web-child.json",
        ] {
            let wrong = gen_dir.join(path);
            std::fs::create_dir_all(wrong.parent().unwrap()).unwrap();
            std::fs::copy(&locator, &wrong).unwrap();
            assert!(
                validate_descendant_locator(&wrong, Some(&generation), &discovered).is_err(),
                "{path}"
            );
        }
        std::fs::remove_file(gen_dir.join("active-attempt")).unwrap();
        assert!(validate_descendant_locator(&locator, Some(&generation), &discovered).is_err());
    }

    #[test]
    fn legacy_and_stale_locators_are_rejected() {
        let pid = std::process::id();
        let started = current_started(pid).expect("own start");
        let (dir, locator, generation) = layout(pid, started);
        let discovered = dir.path().join("config");

        // Legacy config-dir locator: no generations layout at all.
        let legacy = dir.path().join("config/child.json");
        std::fs::write(&legacy, b"{}").expect("legacy locator");
        assert!(
            validate_descendant_locator(&legacy, Some(&generation), &discovered).is_err(),
            "legacy bypass removed"
        );

        // Environment generation mismatch.
        assert!(validate_descendant_locator(&locator, Some("f".repeat(32).as_str()), &discovered).is_err());
        assert!(validate_descendant_locator(&locator, None, &discovered).is_err());

        // Stale active marker.
        std::fs::write(
            dir.path().join("config").join(control::ACTIVE_GENERATION_FILE),
            format!("{}\n", "f".repeat(32)),
        )
        .expect("stale marker");
        assert!(validate_descendant_locator(&locator, Some(&generation), &discovered).is_err());
    }

    #[test]
    fn dead_owner_is_rejected() {
        let (dir, locator, generation) = layout(4_000_000_000, 1);
        assert!(validate_descendant_locator(&locator, Some(&generation), &dir.path().join("config")).is_err());
    }

    #[test]
    fn zero_start_time_is_not_a_wildcard() {
        let pid = std::process::id();
        let (dir, locator, generation) = layout(pid, 0);
        assert!(validate_descendant_locator(&locator, Some(&generation), &dir.path().join("config")).is_err());
    }
}
