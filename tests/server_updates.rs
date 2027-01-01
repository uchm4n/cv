#![cfg(feature = "standalone")]
#![cfg(unix)]
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use app::standalone::child::ChildConfig;
use app::standalone::server_update::{
    self, RECOVERY_JOURNAL_FILE, RECOVERY_LOCK_FILE, SERVER_UPDATE_FILE, ServerUpdateJournal, ServerUpdateStep,
};
use app::standalone::update_download;
use app::standalone::update_install::Install;
use app::standalone::updates::{self, Phase, Stage, Target, UpdateNotice, UpdateState};
use app::standalone::{Paths, Roots, ServerConfig, Settings};
use sha2::{Digest as _, Sha256};

static SERVER_LOCK: Mutex<()> = Mutex::new(());

const ID_A: &str = "11111111111111111111111111111111";
const ID_B: &str = "22222222222222222222222222222222";
const SLUG: &str = "owner/cv";
const SERVER_URL: &str = "https://cv.example.com";

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERVER_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn file_digest(path: &Path) -> String {
    sha256_hex(&fs::read(path).expect("read file"))
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::symlink_metadata(path).expect("metadata").permissions().mode() & 0o7777
}

fn private_write(path: &Path, bytes: &[u8]) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .expect("private write open");
    file.write_all(bytes).expect("private write");
    file.sync_all().expect("private write sync");
}

fn current_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

fn linux_target() -> Target {
    match Target::current().expect("current target") {
        target @ (Target::LinuxX64 | Target::LinuxArm64) => target,
        other => panic!("server update tests require Linux target, got {other:?}"),
    }
}

#[test]
fn journal_corruption_and_unknown_attempt_halt() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    fs::create_dir_all(&config).expect("config");
    let target = Target::current().expect("target");
    let digest = sha256_hex(b"candidate");
    let stage = Stage {
        id: ID_A.to_owned(),
        version: "9.9.9".to_owned(),
        asset: target.asset_name().to_owned(),
        sha256: Sha256::digest(b"candidate").into(),
    };
    let journal = ServerUpdateJournal {
        version: 1,
        install: Install {
            stage,
            executable: dir.path().join("cv"),
            installation_id: "installation-id".to_owned(),
            database: dir.path().join("database.sqlite"),
            backups: dir.path().join("backups"),
            owner_pid: 1234,
            owner_started: 5678,
        },
        previous_digest: sha256_hex(b"previous"),
        candidate_digest: digest.clone(),
        step: ServerUpdateStep::Prepared,
        attempt: ID_B.to_owned(),
    };
    let path = config.join(SERVER_UPDATE_FILE);
    let encoded = serde_json::to_vec_pretty(&journal).expect("encode");
    private_write(&path, &encoded);
    assert_eq!(
        ServerUpdateJournal::load_strict(&config).expect("strict load"),
        Some(journal.clone())
    );

    // Unknown version.
    let mut version: serde_json::Value = serde_json::from_slice(&encoded).expect("json");
    version["version"] = serde_json::Value::from(2);
    private_write(&path, &serde_json::to_vec(&version).expect("json"));
    assert!(ServerUpdateJournal::load_strict(&config).is_err());

    // Unknown top-level, Install and Stage fields.
    for mutate in [
        |value: &mut serde_json::Value| value["future"] = serde_json::Value::Bool(true),
        |value: &mut serde_json::Value| value["install"]["future"] = serde_json::Value::Bool(true),
        |value: &mut serde_json::Value| value["install"]["stage"]["future"] = serde_json::Value::Bool(true),
    ] {
        let mut unknown: serde_json::Value = serde_json::from_slice(&encoded).expect("json");
        mutate(&mut unknown);
        private_write(&path, &serde_json::to_vec(&unknown).expect("json"));
        assert!(ServerUpdateJournal::load_strict(&config).is_err());
    }
    private_write(&path, &encoded);

    // Non-private mode or hard-linked journal is refused.
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("loosen mode");
        assert!(ServerUpdateJournal::load_strict(&config).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("tighten mode");
        let linked = config.join("journal-hardlink");
        fs::hard_link(&path, &linked).expect("hard link journal");
        assert!(ServerUpdateJournal::load_strict(&config).is_err());
        fs::remove_file(&linked).expect("remove hard link");
        assert!(ServerUpdateJournal::load_strict(&config).is_ok());
    }

    // Malformed JSON.
    private_write(&path, b"not-json");
    assert!(ServerUpdateJournal::load_strict(&config).is_err());

    // Path outside owned layout / wrong candidate digest / attempt.
    for mutate in [
        |value: &mut serde_json::Value| value["install"]["executable"] = "/tmp/../escape".into(),
        |value: &mut serde_json::Value| value["candidate_digest"] = "f".repeat(64).into(),
        |value: &mut serde_json::Value| value["attempt"] = "not-an-attempt".into(),
        |value: &mut serde_json::Value| value["install"]["stage"]["id"] = "short".into(),
        |value: &mut serde_json::Value| value["previous_digest"] = "g".repeat(64).into(),
    ] {
        let mut value: serde_json::Value = serde_json::from_slice(&encoded).expect("json");
        mutate(&mut value);
        private_write(&path, &serde_json::to_vec(&value).expect("json"));
        assert!(ServerUpdateJournal::load_strict(&config).is_err());
    }

    // Symlinked journal is never followed.
    let target_path = dir.path().join("real-journal.json");
    private_write(&target_path, &encoded);
    fs::remove_file(&path).expect("remove journal");
    std::os::unix::fs::symlink(&target_path, &path).expect("symlink journal");
    assert!(ServerUpdateJournal::load_strict(&config).is_err());
    assert_eq!(fs::read(&target_path).expect("target intact"), encoded);
    fs::remove_file(&path).expect("remove link");

    // Unknown `CV_UPDATE_ATTEMPT` without a journal refuses at boot.
    let roots = Roots {
        config: config.clone(),
        data: dir.path().join("data"),
        cache: dir.path().join("cache"),
        logs: dir.path().join("logs"),
    };
    let _ = roots;
    // Process-level refusal is exercised below on Linux; here verify the
    // public guard reports the stray attempt instead of None.
    unsafe {
        std::env::set_var("CV_UPDATE_ATTEMPT", ID_B);
    }
    let cfg = ServerConfig::parse(SERVER_URL, None, Some("file")).expect("cfg");
    let decision = server_update::try_boot(&config, &cfg);
    unsafe {
        std::env::remove_var("CV_UPDATE_ATTEMPT");
    }
    assert!(
        matches!(decision, Some(Err(_))),
        "attempt env without matching journal must refuse: {decision:?}"
    );
    assert!(
        !config.join(SERVER_UPDATE_FILE).exists(),
        "refusal never invents a journal"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn journal_wrong_owner_refused_as_root() {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    use std::os::unix::ffi::OsStrExt as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    fs::create_dir_all(&config).expect("config");
    let target = Target::current().expect("target");
    let stage = Stage {
        id: ID_A.to_owned(),
        version: "9.9.9".to_owned(),
        asset: target.asset_name().to_owned(),
        sha256: Sha256::digest(b"candidate").into(),
    };
    let journal = ServerUpdateJournal {
        version: 1,
        install: Install {
            stage,
            executable: dir.path().join("cv"),
            installation_id: "installation-id".to_owned(),
            database: dir.path().join("database.sqlite"),
            backups: dir.path().join("backups"),
            owner_pid: 1234,
            owner_started: 5678,
        },
        previous_digest: sha256_hex(b"previous"),
        candidate_digest: sha256_hex(b"candidate"),
        step: ServerUpdateStep::Prepared,
        attempt: ID_B.to_owned(),
    };
    let path = config.join(SERVER_UPDATE_FILE);
    private_write(&path, &serde_json::to_vec_pretty(&journal).expect("json"));
    assert!(ServerUpdateJournal::load_strict(&config).expect("valid").is_some());
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path");
    let rc = unsafe { libc::chown(c_path.as_ptr(), 65534, 65534) };
    assert_eq!(rc, 0, "chown journal to foreign owner as root");
    assert!(
        ServerUpdateJournal::load_strict(&config).is_err(),
        "wrong-owner journal must be refused"
    );
}

/// Ignored fallback helper used only when `supervisord` is unavailable:
/// implements external Supervisor startretries=3 semantics directly
/// (initial attempt plus three retries; no CV-internal restart budget).
#[test]
#[ignore]
fn server_update_external_usher_helper() {
    let Ok(executable) = std::env::var("CV_TEST_USHER_EXE") else {
        return;
    };
    let count_path = std::env::var("CV_TEST_USHER_COUNT").expect("count env");
    let mut spawns = 0usize;
    for _ in 0..4 {
        let status = Command::new(&executable)
            .arg("--server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("spawn externally ushered candidate");
        assert!(!status.success(), "candidate exits before guard");
        spawns += 1;
    }
    fs::write(count_path, spawns.to_string()).expect("write spawn count");
}

#[cfg(target_os = "linux")]
mod process {
    use super::*;

    const TARGET: fn() -> Target = linux_target;
    const OWNER_PASSWORD: &str = "correct horse battery staple";
    const OWNER_PASSWORD_HASH: &str = "$2y$10$tJsOIWwGOiYYNiK4XUsI/uMXNVFePavdtfU4IV0FgdeFb06s6pANO";

    fn verify_owner_password(paths: &Paths, password: &str) -> bool {
        let conn = rusqlite::Connection::open(&paths.database).expect("db");
        let hash: String = conn
            .query_row(
                "SELECT password FROM users WHERE id = (SELECT user_id FROM local_workspaces WHERE id = 1)",
                [],
                |row| row.get(0),
            )
            .expect("owner password hash");
        drop(conn);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        runtime.block_on(laravel::hash::check(password, hash))
    }

    struct ServerFixture {
        dir: tempfile::TempDir,
        home: PathBuf,
        roots: Roots,
        paths: Paths,
        installed: PathBuf,
        installation_id: String,
    }

    impl ServerFixture {
        fn new(with_session: bool) -> Self {
            Self::new_with_backups(with_session, None)
        }

        fn new_with_backups(with_session: bool, backups_override: Option<PathBuf>) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let home = dir.path().join("home dir");
            fs::create_dir_all(&home).expect("home");
            let roots = Roots {
                config: home.join("xdg-config/cv"),
                data: home.join("xdg-data/cv"),
                cache: home.join("xdg-cache/cv"),
                logs: home.join("xdg-state/cv/logs"),
            };
            fs::create_dir_all(&roots.config).expect("config");
            let mut settings = Settings {
                scheduled_scans: true,
                update_checks_enabled: true,
                ..Settings::default()
            };
            if let Some(backups) = backups_override {
                settings.paths.backups = Some(backups);
            }
            settings.write(&roots.config, 0).expect("settings");
            let paths = Paths::resolve(&roots, &settings).expect("paths");
            let runtime = app::standalone::assets::prepare(&paths.data).expect("runtime assets");
            let (_, secrets) = app::standalone::settings::ensure_installation(&roots.config).expect("installation");
            let child = ChildConfig {
                executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
                runtime,
                config_file: paths.data.join("runtime/server-update-test-child.json"),
                overrides: vec![("APP_KEY".to_owned(), secrets.app_key)],
            };
            app::standalone::database::initialize(&paths, &child).expect("database initialize");
            let conn = rusqlite::Connection::open(&paths.database).expect("db");
            conn.execute(
                "UPDATE users SET password = ?1 WHERE id = (SELECT user_id FROM local_workspaces WHERE id = 1)",
                [OWNER_PASSWORD_HASH],
            )
            .expect("set owner password");
            conn.execute(
                "UPDATE local_workspaces SET password_enabled = 1, session_epoch = 1, onboarding_step = 'complete' WHERE id = 1",
                [],
            )
            .expect("enable owner password");
            if with_session {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_secs() as i64;
                conn.execute(
                    "INSERT OR REPLACE INTO sessions (id, user_id, ip_address, user_agent, payload, last_activity) \
                     VALUES ('update-owner-session', (SELECT user_id FROM local_workspaces WHERE id = 1), '127.0.0.1', 'test', ?1, ?2)",
                    rusqlite::params![r#"{"local_session_epoch":1}"#, now - 300],
                )
                .expect("owner session");
            }
            drop(conn);
            let installation_id = app::standalone::settings::installation_id(&roots.config).expect("installation id");
            private_write(
                &roots.config.join("server-owner.json"),
                serde_json::json!({"version": 1, "installation_id": installation_id})
                    .to_string()
                    .as_bytes(),
            );
            let applications = home.join("Applications");
            fs::create_dir_all(&applications).expect("applications");
            let installed = applications.join("cv");
            fs::copy(env!("CARGO_BIN_EXE_cv-rust"), &installed).expect("copy installed binary");
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).expect("binary mode");
            Self {
                dir,
                home,
                roots,
                paths,
                installed,
                installation_id,
            }
        }

        fn child_config(&self) -> ChildConfig {
            let (_, secrets) =
                app::standalone::settings::ensure_installation(&self.roots.config).expect("installation secrets");
            ChildConfig {
                executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
                runtime: app::standalone::assets::prepare(&self.paths.data).expect("runtime"),
                config_file: self.paths.data.join("runtime/server-update-test-child.json"),
                overrides: vec![("APP_KEY".to_owned(), secrets.app_key)],
            }
        }

        fn env_command(&self, program: &Path, args: &[&str]) -> Command {
            let mut command = Command::new(program);
            command
                .args(args)
                .current_dir(&self.home)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &self.home)
                .env("XDG_CONFIG_HOME", self.home.join("xdg-config"))
                .env("XDG_DATA_HOME", self.home.join("xdg-data"))
                .env("XDG_CACHE_HOME", self.home.join("xdg-cache"))
                .env("XDG_STATE_HOME", self.home.join("xdg-state"))
                .env("TMPDIR", &self.home)
                .env("CV_SERVER_URL", SERVER_URL)
                .env("CV_REMOTE_BROWSER_URL", "https://browser.example.com")
                .env("CV_SERVER_CREDENTIALS", "file")
                .env("SESSION_LIFETIME", "45")
                .env("CV_RELEASE_REPOSITORY", SLUG)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            command
        }

        fn launch(&self) -> Child {
            self.env_command(&self.installed, &["--server"])
                .spawn()
                .expect("spawn server")
        }

        fn run_and_wait(
            &self,
            program: &Path,
            args: &[&str],
            extra: &[(&str, &str)],
            timeout: Duration,
        ) -> (std::process::ExitStatus, String) {
            let mut command = self.env_command(program, args);
            for (key, value) in extra {
                command.env(key, value);
            }
            let mut child = command.spawn().expect("spawn invocation");
            let deadline = Instant::now() + timeout;
            let status = loop {
                if let Some(status) = child.try_wait().expect("try wait") {
                    break status;
                }
                if Instant::now() >= deadline {
                    let pid = child.id();
                    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                    let wchan = fs::read_to_string(format!("/proc/{pid}/wchan")).unwrap_or_default();
                    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
                    let _ = child.kill();
                    let _ = child.wait();
                    let mut stderr = String::new();
                    if let Some(mut err) = child.stderr.take() {
                        let _ = err.read_to_string(&mut stderr);
                    }
                    let log = fs::read_to_string(self.paths.logs.join("supervisor.log")).unwrap_or_default();
                    let journal = fs::read_to_string(self.roots.config.join(SERVER_UPDATE_FILE)).unwrap_or_default();
                    let active = fs::read_to_string(self.roots.config.join("active-generation")).unwrap_or_default();
                    panic!(
                        "invocation did not exit; pid {pid} cmd {cmdline:?} wchan {wchan:?} stat {stat}; active {active:?}; journal-present {}; stderr: {stderr}; log: {log}",
                        !journal.is_empty()
                    );
                }
                std::thread::sleep(Duration::from_millis(25));
            };
            let mut stderr = String::new();
            if let Some(mut err) = child.stderr.take() {
                let _ = err.read_to_string(&mut stderr);
            }
            (status, stderr)
        }

        fn write_journal(&self, journal: &ServerUpdateJournal) {
            let bytes = serde_json::to_vec_pretty(journal).expect("journal json");
            private_write(&self.roots.config.join(SERVER_UPDATE_FILE), &bytes);
        }

        fn write_recovery(&self, id: &str) {
            let recovery = self.paths.backups.join("update").join(id);
            fs::create_dir_all(&recovery).expect("recovery dir");
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&recovery, fs::Permissions::from_mode(0o700)).expect("recovery mode");
            let snapshot = recovery.join("database.sqlite");
            app::standalone::database::snapshot(&self.paths.database, &snapshot).expect("snapshot");
            let profiles = recovery.join("profiles");
            fs::create_dir_all(&profiles).expect("profiles");
            fs::set_permissions(&profiles, fs::Permissions::from_mode(0o700)).expect("profiles mode");
        }

        fn write_previous(&self, id: &str, bytes: &[u8]) {
            let target = TARGET();
            let stage_dir = update_download::stage_dir(&self.installed, target, id).expect("stage dir");
            fs::create_dir_all(&stage_dir).expect("stage dir");
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700)).expect("stage mode");
            let previous = stage_dir.join("previous");
            fs::write(&previous, bytes).expect("previous copy");
            fs::set_permissions(&previous, fs::Permissions::from_mode(0o700)).expect("previous mode");
            assert_eq!(file_digest(&previous), sha256_hex(bytes));
        }

        fn write_stage(&self, id: &str, bytes: &[u8], version: &str) -> Stage {
            let target = TARGET();
            let stage_dir = update_download::stage_dir(&self.installed, target, id).expect("stage dir");
            fs::create_dir_all(&stage_dir).expect("stage dir");
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700)).expect("stage mode");
            let asset = stage_dir.join("asset");
            fs::write(&asset, bytes).expect("asset");
            fs::set_permissions(&asset, fs::Permissions::from_mode(0o755)).expect("asset mode");
            let stage = Stage {
                id: id.to_owned(),
                version: version.to_owned(),
                asset: target.asset_name().to_owned(),
                sha256: Sha256::digest(bytes).into(),
            };
            update_download::verify_staged(&self.installed, target, &stage).expect("stage verifies");
            stage
        }

        fn write_ready_update(&self, stage: &Stage) {
            let target = TARGET();
            let state = UpdateState {
                version: 1,
                last_attempt: Some(updates::now_secs()),
                notice: Some(UpdateNotice {
                    version: stage.version.clone(),
                    notes_url: format!("https://github.com/{SLUG}/releases/tag/v{}", stage.version),
                    download_url: format!(
                        "https://github.com/{SLUG}/releases/download/v{}/{}",
                        stage.version,
                        target.asset_name()
                    ),
                }),
                phase: Phase::Ready(stage.clone()),
                ..Default::default()
            };
            updates::save_state(&self.roots.config, &state).expect("update state");
        }

        fn journal_for(
            &self,
            stage: &Stage,
            step: ServerUpdateStep,
            previous_digest: String,
            attempt: &str,
        ) -> ServerUpdateJournal {
            ServerUpdateJournal {
                version: 1,
                install: Install {
                    stage: stage.clone(),
                    executable: self.installed.clone(),
                    installation_id: self.installation_id.clone(),
                    database: self.paths.database.clone(),
                    backups: self.paths.backups.clone(),
                    owner_pid: 4_000_000_000,
                    owner_started: 1,
                },
                previous_digest,
                candidate_digest: stage.sha256.iter().map(|byte| format!("{byte:02x}")).collect(),
                step,
                attempt: attempt.to_owned(),
            }
        }

        fn wait_ready(&self, child: &mut Child) {
            let deadline = Instant::now() + Duration::from_secs(45);
            loop {
                if let Some(status) = child.try_wait().expect("try wait") {
                    let mut stderr = String::new();
                    if let Some(mut pipe) = child.stderr.take() {
                        let _ = pipe.read_to_string(&mut stderr);
                    }
                    let log = fs::read_to_string(self.paths.logs.join("supervisor.log")).unwrap_or_default();
                    let journal = fs::read_to_string(self.roots.config.join(SERVER_UPDATE_FILE)).unwrap_or_default();
                    panic!("server exited before ready: {status}; stderr: {stderr}; log: {log}; journal: {journal}");
                }
                if let Ok(generation) = fs::read_to_string(self.roots.config.join("active-generation")) {
                    let status_path = self
                        .roots
                        .config
                        .join("generations")
                        .join(generation.trim())
                        .join("status.json");
                    if let Ok(text) = fs::read_to_string(status_path)
                        && text.contains("\"running\":true")
                        && text.matches("\"running\":true").count() == 4
                        && std::net::TcpStream::connect(("127.0.0.1", 49737)).is_ok()
                    {
                        return;
                    }
                }
                assert!(Instant::now() < deadline, "server did not become ready");
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn stop(&self, child: &mut Child) {
            if child.try_wait().expect("try wait").is_some() {
                return;
            }
            unsafe {
                libc::kill(child.id() as i32, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if child.try_wait().expect("try wait").is_some() {
                    return;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn outcome(&self) -> Option<app::standalone::restore::MaintenanceOutcome> {
            app::standalone::restore::load_maintenance_outcome(&self.roots.config).expect("outcome")
        }
    }

    struct ChildGuard(Option<Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take()
                && child.try_wait().ok().flatten().is_none()
            {
                unsafe {
                    libc::kill(child.id() as i32, libc::SIGTERM);
                }
                let deadline = Instant::now() + Duration::from_secs(30);
                while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(50));
                }
                if child.try_wait().ok().flatten().is_none() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }

    fn proc_started(pid: u32) -> u64 {
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).expect("proc stat");
        let after = text.rsplit_once(')').expect("comm").1;
        let fields: Vec<&str> = after.split_whitespace().collect();
        // Field 22 overall = index 19 after the command field.
        fields[19].parse().expect("starttime")
    }

    fn pid_alive(pid: u32) -> bool {
        Path::new(&format!("/proc/{pid}")).exists()
    }

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    fn candidate_script(marker: &Path, extra_check: &str) -> Vec<u8> {
        let out = shell_quote(marker);
        format!(
            "#!/bin/sh\numask 077\nout={out}\n{{\n  printf 'pid=%s\\n' \"$$\"\n  printf 'start=%s\\n' \"$(cut -d' ' -f22 /proc/$$/stat)\"\n  printf 'args=%s\\n' \"$*\"\n  env | sort\n  {extra_check}\n}} > \"$out.tmp\"\nmv \"$out.tmp\" \"$out\"\nexit 0\n"
        )
        .into_bytes()
    }

    #[test]
    fn server_install_replaces_and_execs_same_pid() {
        let _guard = serial();
        let fixture = ServerFixture::new(true);
        let target = TARGET();
        let stage_id = ID_A;
        let marker = fixture.dir.path().join("exec-marker.txt");
        // First create the ready stage with a placeholder script, then after
        // boot rewrite it to check old role children are gone.
        let placeholder = candidate_script(&marker, "");
        let mut stage = fixture.write_stage(stage_id, &placeholder, "9.9.9");
        fixture.write_ready_update(&stage);
        let mut server = ChildGuard(Some(fixture.launch()));
        fixture.wait_ready(server.0.as_mut().expect("child"));
        let server_pid = server.0.as_ref().unwrap().id();
        let start_before = proc_started(server_pid);
        let generation = fs::read_to_string(fixture.roots.config.join("active-generation"))
            .expect("active generation")
            .trim()
            .to_owned();
        let pids_text = fs::read_to_string(
            fixture
                .roots
                .config
                .join("generations")
                .join(&generation)
                .join("pids.json"),
        )
        .expect("pids");
        let pids_value: serde_json::Value = serde_json::from_str(&pids_text).expect("pids json");
        let role_pids: Vec<u32> = pids_value["children"]
            .as_array()
            .expect("children")
            .iter()
            .filter(|entry| matches!(entry["role"].as_str(), Some("reverb" | "http" | "queue" | "scheduler")))
            .filter_map(|entry| entry["pid"].as_u64().map(|pid| pid as u32))
            .collect();
        assert_eq!(role_pids.len(), 4, "four role children before update");

        let config_quote = shell_quote(&fixture.roots.config.join("active-generation"));
        let checks = format!(
            "if [ -e {config_quote} ]; then echo active_generation=present; else echo active_generation=absent; fi\n  for p in {}; do if [ -e /proc/$p ]; then echo role_$p=alive; else echo role_$p=gone; fi; done",
            role_pids.iter().map(u32::to_string).collect::<Vec<_>>().join(" ")
        );
        let script = candidate_script(&marker, &checks);
        // Rewrite the staged asset after readiness; the update state is Ready.
        let stage_dir = update_download::stage_dir(&fixture.installed, target, stage_id).expect("stage dir");
        fs::write(stage_dir.join("asset"), &script).expect("rewrite asset");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(stage_dir.join("asset"), fs::Permissions::from_mode(0o755)).expect("asset mode");
        stage.sha256 = Sha256::digest(&script).into();
        fixture.write_ready_update(&stage);

        let before_old = file_digest(&fixture.installed);
        app::standalone::Control::new(fixture.roots.config.clone())
            .send(app::standalone::Action::InstallUpdate(
                updates::release_key("9.9.9").expect("key"),
            ))
            .expect("queue install");
        let deadline = Instant::now() + Duration::from_secs(45);
        while !marker.exists() {
            assert!(
                Instant::now() < deadline,
                "candidate never executed; state {:?}; log:\n{}",
                updates::load_state(&fixture.roots.config),
                fs::read_to_string(fixture.paths.logs.join("supervisor.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let status = loop {
            if let Some(status) = server.0.as_mut().unwrap().try_wait().expect("try wait") {
                break status;
            }
            assert!(Instant::now() < deadline, "candidate fixture did not exit");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "candidate script exit");
        let marker_text = fs::read_to_string(&marker).expect("marker");
        let pid = marker_text
            .lines()
            .find_map(|line| line.strip_prefix("pid="))
            .expect("pid line");
        let start = marker_text
            .lines()
            .find_map(|line| line.strip_prefix("start="))
            .expect("start line");
        assert_eq!(pid, server_pid.to_string(), "exec preserves PID");
        assert_eq!(start, start_before.to_string(), "exec preserves start time");
        assert!(
            marker_text.contains("args=--server"),
            "invocation is --server: {marker_text}"
        );
        assert!(
            marker_text.contains("active_generation=absent"),
            "no old active generation: {marker_text}"
        );
        for role_pid in &role_pids {
            assert!(
                marker_text.contains(&format!("role_{role_pid}=gone")),
                "role child {role_pid} was gone before replacement: {marker_text}"
            );
            assert!(!pid_alive(*role_pid), "old role reaped");
        }
        let journal = ServerUpdateJournal::load_strict(&fixture.roots.config)
            .expect("journal")
            .expect("journal present after exec");
        assert_eq!(journal.step, ServerUpdateStep::Replaced);
        assert_eq!(journal.attempt.len(), 32);
        assert!(marker_text.contains(&format!("CV_UPDATE_ATTEMPT={}", journal.attempt)));
        for forbidden in [
            "APP_KEY=",
            "REVERB_APP_SECRET=",
            "REVERB_APP_KEY=",
            "AI_API_KEY=",
            "STANDALONE_CREDENTIAL_TOKEN=",
            "STANDALONE_CREDENTIAL_LOCATOR=",
            "CV_STANDALONE_CHILD=",
            "CV_STANDALONE_CONFIG_FILE=",
            "CV_STANDALONE_GENERATION=",
            "CV_STANDALONE_LIVENESS_FD=",
            "CV_STANDALONE_LEASE_FILE=",
            "STANDALONE_READY_FILE=",
        ] {
            assert!(
                !marker_text.contains(forbidden),
                "leaked env {forbidden}: {marker_text}"
            );
        }
        assert!(marker_text.contains("CV_SERVER_URL=https://cv.example.com"));
        assert!(
            marker_text.contains("SESSION_LIFETIME=45"),
            "configured session lifetime survives server update exec: {marker_text}"
        );
        assert!(marker_text.contains("HOME="));
        assert!(marker_text.contains("PATH="));
        assert!(
            marker_text.contains(&format!("TMPDIR={}", fixture.home.display())),
            "temp root preserved across exec: {marker_text}"
        );

        // Installed candidate, preserved previous, snapshot and recovery are
        // owner-only regular files on the same filesystem with verified hashes.
        let installed_bytes = fs::read(&fixture.installed).expect("installed");
        assert_eq!(installed_bytes, script);
        assert_eq!(
            file_digest(&fixture.installed),
            stage
                .sha256
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        assert_eq!(mode(&fixture.installed), 0o700);
        let stage_dir = update_download::stage_dir(&fixture.installed, target, stage_id).expect("stage");
        let previous = stage_dir.join("previous");
        assert_eq!(file_digest(&previous), before_old);
        assert_eq!(mode(&previous), 0o700);
        let snapshot = fixture
            .paths
            .backups
            .join("update")
            .join(stage_id)
            .join("database.sqlite");
        assert_eq!(file_digest(&snapshot), {
            let meta = fs::metadata(&snapshot).expect("snapshot");
            assert!(meta.is_file());
            file_digest(&snapshot)
        });
        assert_eq!(mode(&snapshot) & 0o077, 0);
        use std::os::unix::fs::MetadataExt as _;
        let dev = fs::symlink_metadata(&fixture.installed).expect("meta").dev();
        for path in [&previous, &snapshot, &stage_dir] {
            assert_eq!(
                fs::symlink_metadata(path).expect("meta").dev(),
                dev,
                "same filesystem {}",
                path.display()
            );
            assert!(!fs::symlink_metadata(path).expect("meta").file_type().is_symlink());
        }
        assert!(
            fixture.outcome().is_none(),
            "outcome only after candidate boot completes"
        );
        drop(server);
    }

    #[test]
    fn server_install_never_hands_off_while_draining() {
        let _guard = serial();
        let fixture = ServerFixture::new(true);
        let marker = fixture.dir.path().join("never-marker.txt");
        let script = candidate_script(&marker, "");
        let stage_id = ID_A;
        let stage = fixture.write_stage(stage_id, &script, "9.9.9");
        fixture.write_ready_update(&stage);
        let old_bytes = fs::read(&fixture.installed).expect("old binary");
        let mut server = ChildGuard(Some(fixture.launch()));
        fixture.wait_ready(server.0.as_mut().expect("child"));
        let server_pid = server.0.as_ref().unwrap().id();

        // Hold the Apply admission lock so the drain stops scheduler/queue
        // and waits for the HTTP/Reverb phase; finish_update must not run.
        use std::fs::OpenOptions;
        let admission = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(fixture.paths.data.join("apply/admission.lock"))
            .expect("admission lock file");
        admission.lock().expect("hold admission");
        app::standalone::Control::new(fixture.roots.config.clone())
            .send(app::standalone::Action::InstallUpdate(
                updates::release_key("9.9.9").expect("key"),
            ))
            .expect("queue install");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let generation = fs::read_to_string(fixture.roots.config.join("active-generation"))
                .expect("active generation")
                .trim()
                .to_owned();
            let status = fs::read_to_string(
                fixture
                    .roots
                    .config
                    .join("generations")
                    .join(&generation)
                    .join("status.json"),
            )
            .unwrap_or_default();
            if status.contains("\"busy\":true")
                && status.contains("\"name\":\"scheduler\",\"running\":false")
                && status.contains("\"name\":\"http\",\"running\":true")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "install drain did not block; status {status}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        std::thread::sleep(Duration::from_millis(500));
        // No handoff while drain is incomplete.
        assert_eq!(fs::read(&fixture.installed).expect("installed"), old_bytes);
        assert!(!fixture.roots.config.join(SERVER_UPDATE_FILE).exists());
        assert!(!marker.exists());
        assert!(
            !update_download::stage_dir(&fixture.installed, TARGET(), stage_id)
                .unwrap()
                .join("previous")
                .exists()
        );
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Ready(stage.clone()),
            "server dispatch never saves detached helper Installing state"
        );
        assert!(
            server.0.as_mut().unwrap().try_wait().expect("wait").is_none(),
            "server still running"
        );
        // A busy maintenance gate rejects another action (including HTTP).
        assert!(matches!(
            app::standalone::server::MaintenanceLock::check_idle(&fixture.roots.config),
            Err(app::standalone::server::MaintenanceError::Busy)
        ));
        // Release admission so the drain can finish and exec the fixture.
        drop(admission);
        let deadline = Instant::now() + Duration::from_secs(45);
        while !marker.exists() {
            assert!(
                Instant::now() < deadline,
                "update never completed after drain released; state {:?}; journal {:?}; log:\n{}",
                updates::load_state(&fixture.roots.config),
                ServerUpdateJournal::load_strict(&fixture.roots.config),
                fs::read_to_string(fixture.paths.logs.join("supervisor.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let status = loop {
            if let Some(status) = server.0.as_mut().unwrap().try_wait().expect("wait") {
                break status;
            }
            assert!(Instant::now() < deadline, "candidate fixture exits");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success());
        let marker_text = fs::read_to_string(&marker).expect("marker");
        assert!(marker_text.contains(&format!("pid={server_pid}")));
        assert_eq!(
            file_digest(&fixture.installed),
            stage
                .sha256
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
    }

    fn boot_with_journal(fixture: &ServerFixture, journal: &ServerUpdateJournal) -> Child {
        fixture.write_journal(journal);
        fixture.launch()
    }

    #[test]
    fn supervisor_restart_resumes_candidate_without_token() {
        let _guard = serial();
        let fixture = ServerFixture::new(false);
        // Installed path is the exact candidate: a copy of this build.
        let candidate_digest = file_digest(&fixture.installed);
        let version = current_version();
        let target = TARGET();
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&hex_decode(&candidate_digest));
        let stage = Stage {
            id: ID_A.to_owned(),
            version: version.clone(),
            asset: target.asset_name().to_owned(),
            sha256: sha,
        };
        let previous_digest = sha256_hex(b"previous");
        fixture.write_recovery(&stage.id);
        fixture.write_previous(&stage.id, b"previous");
        let journal = fixture.journal_for(&stage, ServerUpdateStep::Starting, previous_digest.clone(), ID_B);
        // Desktop invocation refuses and leaves journal untouched.
        let journal_bytes = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).ok();
        fixture.write_journal(&journal);
        let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let previous_copy = env!("CARGO_BIN_EXE_cv-rust");
        let (status, stderr) = fixture.run_and_wait(
            &PathBuf::from(previous_copy),
            &["--login-startup"],
            &[],
            Duration::from_secs(30),
        );
        assert!(!status.success(), "desktop invocation refuses: {stderr}");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        assert!(!fixture.roots.config.join("active-generation").exists());
        let _ = journal_bytes;

        // Previous binary (different path/digest) refuses --server.
        let previous = fixture.dir.path().join("previous-cv");
        fs::copy(env!("CARGO_BIN_EXE_cv-rust"), &previous).expect("copy previous");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o700)).expect("mode");
        let (status, _) = fixture.run_and_wait(&previous, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "previous binary refuses");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Wrong version refuses.
        let wrong_version = ServerUpdateJournal {
            install: Install {
                stage: Stage {
                    version: "999.0.0".to_owned(),
                    ..stage.clone()
                },
                ..journal.install.clone()
            },
            ..journal.clone()
        };
        fixture.write_journal(&wrong_version);
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "wrong version refuses");
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Attempt env without matching journal refuses.
        fixture.write_journal(&journal);
        let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let (status, _) = fixture.run_and_wait(
            &fixture.installed,
            &["--server"],
            &[("CV_UPDATE_ATTEMPT", ID_A)],
            Duration::from_secs(30),
        );
        assert!(!status.success(), "attempt env mismatch refuses");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        let (status, _) = fixture.run_and_wait(
            &fixture.installed,
            &["--server"],
            &[("CV_UPDATE_ATTEMPT", "33333333333333333333333333333333")],
            Duration::from_secs(30),
        );
        assert!(!status.success());

        // Wrong installed digest refuses.
        let good_bytes = fs::read(&fixture.installed).expect("binary");
        let mut tampered = good_bytes.clone();
        tampered.push(b'X');
        fs::write(&fixture.installed, &tampered).expect("tamper");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "digest mismatch refuses");
        fs::write(&fixture.installed, &good_bytes).expect("restore binary");
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Exact installed candidate in server mode resumes the recorded
        // Starting step once, reaches ready and clears its journal.
        let mut child = boot_with_journal(&fixture, &journal);
        fixture.wait_ready(&mut child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while fixture.roots.config.join(SERVER_UPDATE_FILE).exists() {
            assert!(Instant::now() < deadline, "journal did not clear after resume");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fixture.outcome().expect("outcome").key, "update_installed");
        fixture.stop(&mut child);
    }

    fn hex_decode(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).expect("hex"))
            .collect()
    }

    #[test]
    fn server_successful_update_preserves_state_and_clears_cleanup() {
        let _guard = serial();
        let fixture = ServerFixture::new(true);
        let target = TARGET();
        let candidate_digest = file_digest(&fixture.installed);
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&hex_decode(&candidate_digest));
        let stage = Stage {
            id: ID_A.to_owned(),
            version: current_version(),
            asset: target.asset_name().to_owned(),
            sha256: sha,
        };
        let previous_digest = sha256_hex(b"previous-binary");
        // Preserve representative owner data, AI file store, browser profile,
        // contact data and scheduler preference.
        {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            conn.execute(
                "UPDATE local_workspaces SET contact_name = 'Preserved Owner' WHERE id = 1",
                [],
            )
            .expect("contact");
            conn.execute(
                "INSERT INTO cvs (cv_type, profile_name, full_name, role, location, linkedin_url, github_url, summary, work_history, skills, projects, education, certificates, status, created_at, updated_at) VALUES ('full_stack_developer', 'Preserved', 'Preserved Owner', 'Developer', 'Remote', '', '', 'Kept', '[]', '[]', '[]', '[]', '[]', 1, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
                [],
            )
            .expect("profile row");
        }
        let owner_before: (String, i64, i64) = {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            conn.query_row(
                "SELECT users.password, local_workspaces.password_enabled, local_workspaces.session_epoch FROM users JOIN local_workspaces ON users.id = local_workspaces.user_id WHERE local_workspaces.id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("owner")
        };
        use app::standalone::credentials::CredentialOps as _;
        let store = app::standalone::credentials::CredentialStore::open_server(
            &fixture.roots.config,
            app::standalone::Backend::File,
        );
        let account = app::standalone::credentials::account_for(
            &fixture.installation_id,
            app::config::services::AiProvider::OpenRouter,
            "",
            "ref",
        );
        store
            .set(&account, "ai-secret-preserved", false)
            .expect("credential file");
        let credentials_dir = fixture.roots.config.join("credentials");
        let credential_files: Vec<(String, Vec<u8>)> = fs::read_dir(&credentials_dir)
            .expect("credentials")
            .map(|entry| {
                let entry = entry.expect("entry");
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).expect("read"),
                )
            })
            .collect();
        let profile_file = fixture.paths.browser_profile.join("Preserved Profile");
        fs::create_dir_all(&fixture.paths.browser_profile).expect("profile dir");
        fs::write(&profile_file, b"browser-state").expect("profile sentinel");
        let settings_before = Settings::load(&fixture.roots.config).expect("settings");
        assert!(settings_before.scheduled_scans);

        fixture.write_recovery(&stage.id);
        fixture.write_previous(&stage.id, b"previous-binary");
        let stage_dir = update_download::stage_dir(&fixture.installed, target, &stage.id).expect("stage dir");
        let journal = fixture.journal_for(&stage, ServerUpdateStep::Replaced, previous_digest, ID_B);
        let mut child = boot_with_journal(&fixture, &journal);
        fixture.wait_ready(&mut child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while fixture.roots.config.join(SERVER_UPDATE_FILE).exists() {
            assert!(Instant::now() < deadline, "journal not cleared");
            std::thread::sleep(Duration::from_millis(50));
        }
        let outcome = fixture.outcome().expect("outcome");
        assert_eq!(outcome.key, "update_installed");
        assert!(!outcome.message.contains(fixture.home.to_string_lossy().as_ref()));
        assert!(!fixture.paths.backups.join("update").join(&stage.id).exists());
        assert!(!stage_dir.exists());
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Installed {
                id: stage.id.clone(),
                version: stage.version.clone()
            }
        );
        let state = updates::load_state(&fixture.roots.config);
        assert!(state.cleanup.is_none());
        assert!(state.notice.is_none());
        let owner_after: (String, i64, i64) = {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            conn.query_row(
                "SELECT users.password, local_workspaces.password_enabled, local_workspaces.session_epoch FROM users JOIN local_workspaces ON users.id = local_workspaces.user_id WHERE local_workspaces.id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("owner")
        };
        assert_eq!(owner_after, owner_before, "owner password and epoch preserved");
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
        let contact: String = conn
            .query_row("SELECT contact_name FROM local_workspaces WHERE id = 1", [], |row| {
                row.get(0)
            })
            .expect("contact");
        assert_eq!(contact, "Preserved Owner");
        let summary: String = conn
            .query_row("SELECT summary FROM cvs WHERE profile_name = 'Preserved'", [], |row| {
                row.get(0)
            })
            .expect("profile");
        assert_eq!(summary, "Kept");
        drop(conn);
        let credential_files_after: Vec<(String, Vec<u8>)> = fs::read_dir(&credentials_dir)
            .expect("credentials")
            .map(|entry| {
                let entry = entry.expect("entry");
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).expect("read"),
                )
            })
            .collect();
        assert_eq!(
            credential_files_after, credential_files,
            "AI credential store preserved"
        );
        assert_eq!(fs::read(&profile_file).expect("profile"), b"browser-state");
        assert!(Settings::load(&fixture.roots.config).expect("settings").scheduled_scans);
        let generation = fs::read_to_string(fixture.roots.config.join("active-generation")).expect("gen");
        let status = fs::read_to_string(
            fixture
                .roots
                .config
                .join("generations")
                .join(generation.trim())
                .join("status.json"),
        )
        .expect("status");
        assert_eq!(status.matches("\"running\":true").count(), 4, "all four roles healthy");
        assert!(status.contains("\"name\":\"scheduler\",\"running\":true"));
        let attempt = fs::read_to_string(
            fixture
                .roots
                .config
                .join("generations")
                .join(generation.trim())
                .join("active-attempt"),
        )
        .expect("active attempt");
        let locator = fixture
            .roots
            .config
            .join("generations")
            .join(generation.trim())
            .join("attempts")
            .join(attempt.trim())
            .join("child.json");
        let locator_json: serde_json::Value =
            serde_json::from_slice(&fs::read(&locator).expect("child locator")).expect("locator json");
        let overrides: std::collections::HashMap<String, String> = locator_json["overrides"]
            .as_array()
            .expect("overrides")
            .iter()
            .map(|pair| {
                (
                    pair[0].as_str().expect("key").to_owned(),
                    pair[1].as_str().expect("value").to_owned(),
                )
            })
            .collect();
        assert_eq!(overrides.get("STANDALONE_SERVER").map(String::as_str), Some("true"));
        assert_eq!(
            overrides.get("STANDALONE_SERVER_ORIGIN").map(String::as_str),
            Some(SERVER_URL)
        );
        assert_eq!(overrides.get("APP_URL").map(String::as_str), Some(SERVER_URL));
        assert_eq!(overrides.get("SERVER_HOST").map(String::as_str), Some("127.0.0.1"));
        assert_eq!(overrides.get("SERVER_PORT").map(String::as_str), Some("49737"));
        assert!(
            overrides
                .get("SESSION_COOKIE")
                .is_some_and(|cookie| cookie.starts_with("__Host-cv_")),
            "server cookie override restored"
        );
        fixture.stop(&mut child);
    }

    #[test]
    fn journal_corruption_and_unknown_attempt_halt_refuses_before_db() {
        let _guard = serial();
        let fixture = ServerFixture::new(false);
        let db_before = fs::read(&fixture.paths.database).expect("db bytes");
        let corrupt = b"{not valid";
        private_write(&fixture.roots.config.join(SERVER_UPDATE_FILE), corrupt);
        let (status, stderr) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success());
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            corrupt
        );
        assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
        assert!(!fixture.roots.config.join("active-generation").exists());
        assert!(!fixture.roots.config.join("generations").exists());
        assert!(!stderr.contains(fixture.home.to_string_lossy().as_ref()));
        assert!(!stderr.contains("APP_KEY"));
        let outcome = fixture.outcome().expect("generic outcome written");
        assert_eq!(outcome.key, "update_failed");
        assert!(!outcome.message.contains('/'));
        fs::remove_file(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("remove");

        // Unknown attempt env without a journal refuses before opening DB.
        let (status, _) = fixture.run_and_wait(
            &fixture.installed,
            &["--server"],
            &[("CV_UPDATE_ATTEMPT", ID_B)],
            Duration::from_secs(30),
        );
        assert!(!status.success());
        assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
        assert!(!fixture.roots.config.join("active-generation").exists());
    }

    #[test]
    fn server_update_interruption_steps_decide_distinctly() {
        let _guard = serial();
        // Migrating and Admitting always halt without replacing or opening services.
        for step in [ServerUpdateStep::Migrating, ServerUpdateStep::Admitting] {
            let fixture = ServerFixture::new(false);
            let target = TARGET();
            let candidate_digest = file_digest(&fixture.installed);
            let mut sha = [0u8; 32];
            sha.copy_from_slice(&hex_decode(&candidate_digest));
            let stage = Stage {
                id: ID_A.to_owned(),
                version: current_version(),
                asset: target.asset_name().to_owned(),
                sha256: sha,
            };
            fixture.write_recovery(&stage.id);
            let journal = fixture.journal_for(&stage, step, sha256_hex(b"previous"), ID_B);
            fixture.write_journal(&journal);
            let db_before = fs::read(&fixture.paths.database).expect("db");
            let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
            assert!(!status.success(), "{step:?} halts");
            assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
            assert!(!fixture.roots.config.join("active-generation").exists());
            assert_eq!(
                ServerUpdateJournal::load_strict(&fixture.roots.config)
                    .expect("journal")
                    .expect("present")
                    .step,
                step
            );
            assert_eq!(fixture.outcome().expect("outcome").key, "update_failed");
        }

        // Prepared keeps the old installed binary and rolls back without
        // touching the DB.
        let fixture = ServerFixture::new(false);
        let old_digest = file_digest(&fixture.installed);
        let target = TARGET();
        let stage = Stage {
            id: ID_A.to_owned(),
            version: "9.9.9".to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: Sha256::digest([3u8; 32]).into(),
        };
        fixture.write_recovery(&stage.id);
        fixture.write_previous(&stage.id, &fs::read(&fixture.installed).expect("old installed bytes"));
        let journal = ServerUpdateJournal {
            version: 1,
            install: Install {
                stage,
                executable: fixture.installed.clone(),
                installation_id: fixture.installation_id.clone(),
                database: fixture.paths.database.clone(),
                backups: fixture.paths.backups.clone(),
                owner_pid: 4_000_000_000,
                owner_started: 1,
            },
            previous_digest: old_digest.clone(),
            candidate_digest: Sha256::digest([3u8; 32])
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            step: ServerUpdateStep::Prepared,
            attempt: ID_B.to_owned(),
        };
        let db_before = fs::read(&fixture.paths.database).expect("db");
        let mut child = boot_with_journal(&fixture, &journal);
        fixture.wait_ready(&mut child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while fixture.roots.config.join(SERVER_UPDATE_FILE).exists() {
            assert!(Instant::now() < deadline, "prepared rollback journal clear");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(file_digest(&fixture.installed), old_digest);
        assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
        assert_eq!(fixture.outcome().expect("outcome").key, "update_failed");
        fixture.stop(&mut child);
    }
    #[test]
    fn server_update_starting_rollback_runs_once_then_failed_candidate_halts() {
        let _guard = serial();
        let fixture = ServerFixture::new(false);
        let target = TARGET();
        let candidate_digest = file_digest(&fixture.installed);
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&hex_decode(&candidate_digest));
        let stage = Stage {
            id: ID_A.to_owned(),
            version: current_version(),
            asset: target.asset_name().to_owned(),
            sha256: sha,
        };
        // A runnable previous image with a distinct digest (trailing byte).
        let previous_bytes = {
            let mut bytes = fs::read(env!("CARGO_BIN_EXE_cv-rust")).expect("binary");
            bytes.push(0);
            bytes
        };
        let previous_digest = sha256_hex(&previous_bytes);
        assert_ne!(previous_digest, candidate_digest);
        fixture.write_recovery(&stage.id);
        let stage_dir = update_download::stage_dir(&fixture.installed, target, &stage.id).expect("stage");
        fs::create_dir_all(&stage_dir).expect("stage dir");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700)).expect("stage mode");
        fs::write(stage_dir.join("previous"), &previous_bytes).expect("previous");
        fs::set_permissions(stage_dir.join("previous"), fs::Permissions::from_mode(0o700)).expect("prev mode");
        let journal = fixture.journal_for(&stage, ServerUpdateStep::Starting, previous_digest.clone(), ID_B);
        // Simulate the first Supervisor restart having already resumed the
        // recorded Starting step once.
        private_write(
            &fixture.roots.config.join("server-update-resume.json"),
            serde_json::json!({"version": 1, "attempt": ID_B})
                .to_string()
                .as_bytes(),
        );
        fixture.write_ready_update(&stage);
        let mut child = boot_with_journal(&fixture, &journal);
        fixture.wait_ready(&mut child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while fixture.roots.config.join(SERVER_UPDATE_FILE).exists() {
            assert!(Instant::now() < deadline, "failed rollback journal not cleared");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(file_digest(&fixture.installed), previous_digest);
        assert_eq!(fixture.outcome().expect("outcome").key, "update_failed");
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Failed(updates::Failure::Install),
            "rollback reconciles stale Ready update state"
        );
        assert!(!stage_dir.exists());
        assert!(!fixture.paths.backups.join("update").join(&stage.id).exists());
        fixture.stop(&mut child);

        // The consumed rollback decision can never be retried: a journal
        // marked Failed whose installed path still holds the candidate halts.
        let fixture = ServerFixture::new(false);
        let candidate_digest = file_digest(&fixture.installed);
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&hex_decode(&candidate_digest));
        let stage = Stage {
            id: ID_A.to_owned(),
            version: current_version(),
            asset: target.asset_name().to_owned(),
            sha256: sha,
        };
        fixture.write_recovery(&stage.id);
        let journal = fixture.journal_for(&stage, ServerUpdateStep::Failed, sha256_hex(b"previous"), ID_B);
        fixture.write_journal(&journal);
        let before_bytes = fs::read(&fixture.installed).expect("candidate bytes");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "consumed rollback decision halts");
        assert_eq!(fs::read(&fixture.installed).expect("candidate unchanged"), before_bytes);
        assert_eq!(
            ServerUpdateJournal::load_strict(&fixture.roots.config)
                .expect("journal")
                .expect("present")
                .step,
            ServerUpdateStep::Failed
        );
        assert!(!fixture.roots.config.join("active-generation").exists());
    }

    #[test]
    fn server_update_external_supervisor_exhausts_bounded_retries_and_keeps_journal() {
        let _guard = serial();
        let fixture = ServerFixture::new(false);
        let target = TARGET();
        let count_path = fixture.dir.path().join("usher-spawn-count");
        let wrapper = fixture.dir.path().join("candidate-wrapper");
        let script = format!("#!/bin/sh\nprintf 'x\\n' >> {}\nexit 1\n", shell_quote(&count_path)).into_bytes();
        fs::write(&wrapper, &script).expect("wrapper");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).expect("wrapper mode");
        let stage = Stage {
            id: ID_A.to_owned(),
            version: "9.9.9".to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: Sha256::digest(&script).into(),
        };
        fixture.write_recovery(&stage.id);
        fixture.write_previous(&stage.id, b"previous");
        let journal = fixture.journal_for(&stage, ServerUpdateStep::Replaced, sha256_hex(b"previous"), ID_B);
        fixture.write_journal(&journal);
        let journal_path = fixture.roots.config.join(SERVER_UPDATE_FILE);
        let before = fs::read(&journal_path).expect("journal");

        let supervisord_available = Command::new("supervisord")
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if supervisord_available {
            let log = fixture.dir.path().join("supervisord.log");
            let pid = fixture.dir.path().join("supervisord.pid");
            let config = fixture.dir.path().join("supervisord.conf");
            let config_text = format!(
                "[supervisord]\nnodaemon=true\nlogfile={}\npidfile={}\nchildlogdir={}\n\n[program:cvupdate]\ncommand={} --server\nautostart=true\nautorestart=true\nstartsecs=1\nstartretries=3\nstopsignal=TERM\nstopasgroup=true\n",
                log.display(),
                pid.display(),
                fixture.dir.path().display(),
                wrapper.display()
            );
            fs::write(&config, config_text).expect("supervisord config");
            let mut supervisor = Command::new("supervisord")
                .arg("-n")
                .arg("-c")
                .arg(&config)
                .current_dir(fixture.dir.path())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn supervisord");
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let lines = fs::read_to_string(&count_path)
                    .map(|text| text.lines().filter(|line| !line.is_empty()).count())
                    .unwrap_or(0);
                let log_text = fs::read_to_string(&log).unwrap_or_default();
                if lines == 4 && (log_text.contains("FATAL") || log_text.contains("gave up")) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "supervisord bounded retries; log:\n{log_text}"
                );
                if let Some(status) = supervisor.try_wait().expect("try wait supervisord") {
                    panic!("supervisord exited early: {status}; log:\n{log_text}");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // Confirm no further spawn occurs after FATAL.
            std::thread::sleep(Duration::from_millis(500));
            let log_text = fs::read_to_string(&log).expect("supervisord log");
            assert!(
                log_text.contains("FATAL") || log_text.contains("gave up"),
                "startretries exhausted to FATAL: {log_text}"
            );
            unsafe {
                libc::kill(supervisor.id() as i32, libc::SIGTERM);
            }
            let stop_deadline = Instant::now() + Duration::from_secs(10);
            while supervisor.try_wait().expect("try wait supervisord").is_none() && Instant::now() < stop_deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if supervisor.try_wait().expect("try wait supervisord").is_none() {
                let _ = supervisor.kill();
                let _ = supervisor.wait();
            }
        } else {
            // Fallback independent external usher (no CV RestartBudget).
            let usher_count = fixture.dir.path().join("usher-helper-count");
            let mut usher = Command::new(std::env::current_exe().expect("test exe"))
                .args([
                    "--ignored",
                    "--exact",
                    "server_update_external_usher_helper",
                    "--nocapture",
                ])
                .env("CV_TEST_USHER_EXE", &wrapper)
                .env("CV_TEST_USHER_COUNT", &usher_count)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn external usher helper");
            let deadline = Instant::now() + Duration::from_secs(20);
            let status = loop {
                if let Some(status) = usher.try_wait().expect("try wait usher") {
                    break status;
                }
                assert!(Instant::now() < deadline, "usher did not exhaust retries");
                std::thread::sleep(Duration::from_millis(25));
            };
            assert!(status.success(), "fallback usher completed");
            assert_eq!(fs::read_to_string(&usher_count).expect("count"), "4");
        }
        assert_eq!(
            fs::read_to_string(&count_path)
                .expect("spawn count")
                .lines()
                .filter(|line| !line.is_empty())
                .count(),
            4,
            "initial attempt plus three Supervisor startretries"
        );
        assert_eq!(
            fs::read(&journal_path).expect("journal"),
            before,
            "journal untouched for CLI recovery"
        );
        assert_eq!(
            ServerUpdateJournal::load_strict(&fixture.roots.config)
                .expect("journal")
                .expect("present")
                .step,
            ServerUpdateStep::Replaced
        );
        assert!(!fixture.roots.config.join("active-generation").exists());
        assert!(
            fixture
                .paths
                .backups
                .join("update")
                .join(&stage.id)
                .join("database.sqlite")
                .is_file()
        );
    }

    #[test]
    fn server_update_rejects_wrong_identity_symlinks_bad_snapshot_and_corrupt_db() {
        let _guard = serial();
        let target = TARGET();
        let make_base = || {
            let fixture = ServerFixture::new(false);
            let candidate_digest = file_digest(&fixture.installed);
            let mut sha = [0u8; 32];
            sha.copy_from_slice(&hex_decode(&candidate_digest));
            let stage = Stage {
                id: ID_A.to_owned(),
                version: current_version(),
                asset: target.asset_name().to_owned(),
                sha256: sha,
            };
            fixture.write_recovery(&stage.id);
            fixture.write_previous(&stage.id, b"previous");
            let journal = fixture.journal_for(&stage, ServerUpdateStep::Replaced, sha256_hex(b"previous"), ID_B);
            (fixture, stage, journal)
        };

        // Wrong installation identity refuses.
        let (fixture, _stage, mut journal) = make_base();
        journal.install.installation_id = "wrong-installation".to_owned();
        fixture.write_journal(&journal);
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "wrong installation id refuses");
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Symlinked installed executable refuses.
        let (fixture, _stage, journal) = make_base();
        fixture.write_journal(&journal);
        let real = fixture.dir.path().join("real-installed");
        fs::rename(&fixture.installed, &real).expect("move installed");
        std::os::unix::fs::symlink(&real, &fixture.installed).expect("symlink installed");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "symlinked installed path refuses");
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Corrupt snapshot refuses.
        let (fixture, stage, journal) = make_base();
        fixture.write_journal(&journal);
        let snapshot = fixture
            .paths
            .backups
            .join("update")
            .join(&stage.id)
            .join("database.sqlite");
        fs::write(&snapshot, b"not a database").expect("corrupt snapshot");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o600)).expect("snapshot mode");
        let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "corrupt snapshot refuses");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Corrupted live database refuses without replacing anything.
        let (fixture, _stage, journal) = make_base();
        fixture.write_journal(&journal);
        fs::write(&fixture.paths.database, b"corrupt database").expect("corrupt database");
        let installed_before = fs::read(&fixture.installed).expect("binary");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "corrupt database refuses");
        assert_eq!(
            fs::read(&fixture.installed).expect("binary unchanged"),
            installed_before
        );
        assert_eq!(fixture.outcome().expect("outcome").key, "update_failed");
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Missing or altered preserved previous copy refuses after resume.
        for tamper in ["remove", "digest"] {
            let (fixture, stage, journal) = make_base();
            fixture.write_journal(&journal);
            let previous = update_download::stage_dir(&fixture.installed, target, &stage.id)
                .expect("stage dir")
                .join("previous");
            if tamper == "remove" {
                fs::remove_file(&previous).expect("remove previous");
            } else {
                fs::write(&previous, b"tampered-previous").expect("tamper previous");
                fs::set_permissions(&previous, fs::Permissions::from_mode(0o700)).expect("mode");
            }
            let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
            let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
            assert!(!status.success(), "tampered previous {tamper} refuses");
            assert_eq!(
                fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
                before
            );
            assert!(!fixture.roots.config.join("active-generation").exists());
        }

        // Interrupted or corrupt installation marker refuses before any
        // journal mutation.
        for corrupt_marker in [false, true] {
            let (fixture, _stage, journal) = make_base();
            fixture.write_journal(&journal);
            let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
            let marker_path = fixture.roots.config.join("installation.json");
            if corrupt_marker {
                private_write(&marker_path, b"not-json");
            } else {
                let mut marker: serde_json::Value =
                    serde_json::from_slice(&fs::read(&marker_path).expect("marker")).expect("marker json");
                marker["state"] = serde_json::Value::String("initializing".to_owned());
                private_write(&marker_path, &serde_json::to_vec(&marker).expect("marker json"));
            }
            let db_before = fs::read(&fixture.paths.database).expect("db");
            let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
            assert!(!status.success(), "non-ready marker refuses (corrupt={corrupt_marker})");
            assert_eq!(
                fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
                before,
                "guard must not mutate journal before Ready validation"
            );
            assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
            assert!(!fixture.roots.config.join("active-generation").exists());
        }

        // Held account lock refuses boot guard and decision application.
        let (fixture, _stage, journal) = make_base();
        fixture.write_journal(&journal);
        let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(fixture.roots.config.join("supervisor.lock"))
            .expect("lock file");
        lock.lock().expect("hold account lock");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(10));
        assert!(!status.success(), "held lock refuses server update boot");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        assert!(!fixture.roots.config.join("active-generation").exists());
        drop(lock);

        // Fallback failure marker blocks candidate auto-resume.
        let (fixture, _stage, journal) = make_base();
        fixture.write_journal(&journal);
        let fail_marker = fixture.roots.config.join("server-update-failed.json");
        private_write(
            &fail_marker,
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "attempt": journal.attempt,
            }))
            .unwrap()
            .as_slice(),
        );
        let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let installed_before = fs::read(&fixture.installed).expect("binary");
        let db_before = fs::read(&fixture.paths.database).expect("db");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "failure marker refuses auto-resume");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        assert_eq!(fs::read(&fixture.installed).expect("binary"), installed_before);
        assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
        assert!(!fixture.roots.config.join("active-generation").exists());

        // Pre-admission active-attempt marker is ambiguous possible writes:
        // fail closed without touching journal or database.
        let (fixture, _stage, journal) = make_base();
        fixture.write_journal(&journal);
        let ambiguous_gen = fixture.roots.config.join("generations").join("c".repeat(32));
        fs::create_dir_all(&ambiguous_gen).expect("ambiguous gen");
        fs::set_permissions(&ambiguous_gen, fs::Permissions::from_mode(0o700)).expect("gen mode");
        fs::write(ambiguous_gen.join("active-attempt"), b"1").expect("active attempt marker");
        let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let db_before = fs::read(&fixture.paths.database).expect("db");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "ambiguous active-attempt marker refuses rollback");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
    }

    #[test]
    fn server_update_install_never_follows_stale_stage_symlink() {
        let _guard = serial();
        let fixture = ServerFixture::new(false);
        let target = TARGET();
        let stage_id = ID_A;
        let outside = fixture.dir.path().join("outside-stage");
        fs::create_dir_all(&outside).expect("outside dir");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).expect("outside mode");
        let script = b"#!/bin/sh\nexit 0\n";
        fs::write(outside.join("asset"), script).expect("outside asset");
        fs::set_permissions(outside.join("asset"), fs::Permissions::from_mode(0o755)).expect("outside mode");
        let stage = Stage {
            id: stage_id.to_owned(),
            version: "9.9.9".to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: Sha256::digest(script).into(),
        };
        let stage_dir = update_download::stage_dir(&fixture.installed, target, stage_id).expect("stage dir");
        std::os::unix::fs::symlink(&outside, &stage_dir).expect("stale symlink");
        fixture.write_ready_update(&stage);
        let install = Install {
            stage,
            executable: fixture.installed.clone(),
            installation_id: fixture.installation_id.clone(),
            database: fixture.paths.database.clone(),
            backups: fixture.paths.backups.clone(),
            owner_pid: std::process::id(),
            owner_started: 1,
        };
        let result = server_update::install(&fixture.paths, &install, &fixture.child_config());
        assert!(result.is_err(), "symlinked stale stage is never followed");
        assert!(!fixture.roots.config.join(SERVER_UPDATE_FILE).exists());
        assert!(outside.join("asset").is_file(), "outside target untouched");
        assert!(!fixture.paths.backups.join("update").join(stage_id).exists());
    }
    fn write_generation(fixture: &ServerFixture, generation: &str, child_pid: u32, child_started: u64) {
        let gen_dir = fixture.roots.config.join("generations").join(generation);
        fs::create_dir_all(&gen_dir).expect("generation dir");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&gen_dir, fs::Permissions::from_mode(0o700)).expect("gen mode");
        fs::write(
            gen_dir.join("generation.json"),
            serde_json::json!({
                "version": 1,
                "generation": generation,
                "owner_pid": 4_000_000_000u32,
                "owner_started": 1u64,
            })
            .to_string(),
        )
        .expect("generation marker");
        fs::write(
            gen_dir.join("pids.json"),
            serde_json::json!({
                "version": 1,
                "generation": generation,
                "owner_pid": 4_000_000_000u32,
                "owner_started": 1u64,
                "children": [{"role": "http", "pid": child_pid, "started": child_started}],
            })
            .to_string(),
        )
        .expect("pids marker");
        fs::write(fixture.roots.config.join("active-generation"), generation).expect("active marker");
    }

    #[test]
    fn server_update_drops_stale_dead_generation_and_refuses_live_role() {
        let _guard = serial();
        let target = TARGET();
        let make_journal = |fixture: &ServerFixture| {
            let candidate_digest = file_digest(&fixture.installed);
            let mut sha = [0u8; 32];
            sha.copy_from_slice(&hex_decode(&candidate_digest));
            let stage = Stage {
                id: ID_A.to_owned(),
                version: current_version(),
                asset: target.asset_name().to_owned(),
                sha256: sha,
            };
            fixture.write_recovery(&stage.id);
            fixture.write_previous(&stage.id, b"previous");
            fixture.journal_for(&stage, ServerUpdateStep::Replaced, sha256_hex(b"previous"), ID_B)
        };

        // A stale descriptor whose owner and role child are positively dead
        // is dropped and the candidate resumes normally.
        let fixture = ServerFixture::new(false);
        let journal = make_journal(&fixture);
        fixture.write_journal(&journal);
        let stale = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        write_generation(&fixture, stale, 4_000_000_000, 1);
        let mut child = fixture.launch();
        fixture.wait_ready(&mut child);
        assert_ne!(
            fs::read_to_string(fixture.roots.config.join("active-generation"))
                .expect("active")
                .trim(),
            stale
        );
        assert!(
            !fixture
                .roots
                .config
                .join("generations")
                .join(stale)
                .join("active-attempt")
                .exists()
        );
        fixture.stop(&mut child);

        // A live recorded role child refuses before any new generation starts.
        let fixture = ServerFixture::new(false);
        let journal = make_journal(&fixture);
        fixture.write_journal(&journal);
        let live_pid = std::process::id();
        let live_started = {
            let system = sysinfo::System::new_with_specifics(
                sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
            )
            .expect("sysinfo");
            system
                .process(sysinfo::Pid::from(live_pid as usize))
                .expect("own process")
                .start_time()
        };
        write_generation(&fixture, stale, live_pid, live_started);
        let journal_before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let db_before = fs::read(&fixture.paths.database).expect("db");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "live old role refuses");
        assert_eq!(
            fs::read_to_string(fixture.roots.config.join("active-generation"))
                .expect("active")
                .trim(),
            stale,
            "live descriptor is not dropped"
        );
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            journal_before
        );
        assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
    }
    #[test]
    fn server_update_crash_after_cleanup_before_journal_removal_serves_confirmed_version() {
        let _guard = serial();
        let fixture = ServerFixture::new(false);
        let target = TARGET();
        let candidate_digest = file_digest(&fixture.installed);
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&hex_decode(&candidate_digest));
        let stage = Stage {
            id: ID_A.to_owned(),
            version: current_version(),
            asset: target.asset_name().to_owned(),
            sha256: sha,
        };
        // Simulate a crash after cleanup_server deleted recovery and stage
        // files but before complete persisted state/outcome or removed journal.
        fixture.write_journal(&fixture.journal_for(&stage, ServerUpdateStep::Installed, sha256_hex(b"previous"), ID_B));
        fixture.write_ready_update(&stage);
        assert!(!fixture.paths.backups.join("update").join(&stage.id).exists());
        assert!(
            !update_download::stage_dir(&fixture.installed, target, &stage.id)
                .expect("stage path")
                .exists()
        );
        let mut child = fixture.launch();
        fixture.wait_ready(&mut child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while fixture.roots.config.join(SERVER_UPDATE_FILE).exists() {
            assert!(Instant::now() < deadline, "Installed crash journal not completed");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fixture.outcome().expect("outcome").key, "update_installed");
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Installed {
                id: stage.id.clone(),
                version: stage.version.clone()
            }
        );
        assert!(updates::load_state(&fixture.roots.config).cleanup.is_none());
        fixture.stop(&mut child);
    }

    #[test]
    fn server_update_failed_crash_cleanup_with_stale_active_marker_boots() {
        let _guard = serial();
        let fixture = ServerFixture::new(false);
        let target = TARGET();
        let installed_digest = file_digest(&fixture.installed);
        let stage = Stage {
            id: ID_A.to_owned(),
            version: current_version(),
            asset: target.asset_name().to_owned(),
            sha256: Sha256::digest(b"failed-candidate").into(),
        };
        let journal = ServerUpdateJournal {
            version: 1,
            install: Install {
                stage: stage.clone(),
                executable: fixture.installed.clone(),
                installation_id: fixture.installation_id.clone(),
                database: fixture.paths.database.clone(),
                backups: fixture.paths.backups.clone(),
                owner_pid: 4_000_000_000,
                owner_started: 1,
            },
            previous_digest: installed_digest.clone(),
            candidate_digest: stage.sha256.iter().map(|byte| format!("{byte:02x}")).collect(),
            step: ServerUpdateStep::Failed,
            attempt: ID_B.to_owned(),
        };
        fixture.write_journal(&journal);
        fixture.write_ready_update(&stage);
        let stale = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        write_generation(&fixture, stale, 4_000_000_000, 1);
        let stale_gen = fixture.roots.config.join("generations").join(stale);
        fs::write(stale_gen.join("active-attempt"), b"1").expect("stale active attempt");
        assert!(!fixture.paths.backups.join("update").join(&stage.id).exists());
        let mut child = fixture.launch();
        fixture.wait_ready(&mut child);
        wait_journal_cleared(&fixture);
        assert_eq!(fixture.outcome().expect("outcome").key, "update_failed");
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            Phase::Failed(updates::Failure::Install)
        );
        assert_eq!(file_digest(&fixture.installed), installed_digest);
        assert!(
            !stale_gen.join("active-attempt").exists(),
            "stale active-attempt marker dropped with dead generation"
        );
        fixture.stop(&mut child);
    }

    fn patched_candidate_bytes() -> Vec<u8> {
        let current = current_version();
        assert_eq!(
            current.len(),
            "99.9.9".len(),
            "candidate version fixture stays same length"
        );
        patched_version_bytes(&current, "99.9.9")
    }

    fn wait_journal_step(
        fixture: &ServerFixture,
        wanted: ServerUpdateStep,
        child: &mut Child,
        timeout: Duration,
    ) -> ServerUpdateJournal {
        let deadline = Instant::now() + timeout;
        loop {
            match ServerUpdateJournal::load_strict(&fixture.roots.config) {
                Ok(Some(journal)) if journal.step == wanted => return journal,
                _ => {}
            }
            if let Some(status) = child.try_wait().expect("try wait server") {
                panic!(
                    "server exited before boundary {wanted:?}: {status}; log:\n{}",
                    fs::read_to_string(fixture.paths.logs.join("supervisor.log")).unwrap_or_default()
                );
            }
            assert!(
                Instant::now() < deadline,
                "boundary {wanted:?} not reached; journal {:?}; log:\n{}",
                ServerUpdateJournal::load_strict(&fixture.roots.config),
                fs::read_to_string(fixture.paths.logs.join("supervisor.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn wait_journal_cleared(fixture: &ServerFixture) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while fixture.roots.config.join(SERVER_UPDATE_FILE).exists() {
            assert!(Instant::now() < deadline, "journal not cleared");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn server_update_sigkill_at_production_boundaries_decides_recovery() {
        let _guard = serial();
        let target = TARGET();
        let candidate = patched_candidate_bytes();
        let candidate_digest = sha256_hex(&candidate);
        let patch_version = "99.9.9";

        for boundary in ["prepared", "replaced", "starting", "migrating", "admitting"] {
            let fixture = ServerFixture::new(true);
            let stage = fixture.write_stage(ID_A, &candidate, patch_version);
            assert_eq!(
                stage.sha256.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                candidate_digest
            );
            fixture.write_ready_update(&stage);
            let old_digest = file_digest(&fixture.installed);

            let mut command = fixture.env_command(&fixture.installed, &["--server"]);
            command.env("CV_DEBUG_SERVER_UPDATE_BOUNDARY", boundary);
            let mut server = ChildGuard(Some(command.spawn().expect("spawn server")));
            fixture.wait_ready(server.0.as_mut().expect("server child"));

            if boundary == "migrating" {
                let last = app::standalone::database::embedded_migrations()
                    .last()
                    .expect("last migration");
                let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
                conn.execute("DELETE FROM migrations WHERE migration = ?1", [*last])
                    .expect("pending migration fixture");
                assert_eq!(conn.changes(), 1);
            }

            app::standalone::Control::new(fixture.roots.config.clone())
                .send(app::standalone::Action::InstallUpdate(
                    updates::release_key(patch_version).expect("release key"),
                ))
                .expect("queue install");
            let expected_step = match boundary {
                "prepared" => ServerUpdateStep::Prepared,
                "replaced" => ServerUpdateStep::Replaced,
                "starting" => ServerUpdateStep::Starting,
                "migrating" => ServerUpdateStep::Migrating,
                "admitting" => ServerUpdateStep::Admitting,
                other => panic!("unknown boundary {other}"),
            };
            let journal = wait_journal_step(
                &fixture,
                expected_step,
                server.0.as_mut().expect("server child"),
                Duration::from_secs(60),
            );
            assert_eq!(journal.step, expected_step);

            // Inspect real production state committed at the boundary.
            let installed_digest = file_digest(&fixture.installed);
            if boundary == "prepared" {
                assert_eq!(installed_digest, old_digest, "Prepared paused before rename");
            } else {
                assert_eq!(
                    installed_digest, candidate_digest,
                    "{boundary} installed candidate bytes"
                );
            }
            let stage_dir = update_download::stage_dir(&fixture.installed, target, ID_A).expect("stage dir");
            assert_eq!(
                file_digest(&stage_dir.join("previous")),
                old_digest,
                "previous preserved"
            );
            let snapshot = fixture.paths.backups.join("update").join(ID_A).join("database.sqlite");
            assert!(snapshot.is_file(), "snapshot committed before boundary");
            if boundary == "admitting" {
                let generation = fs::read_to_string(fixture.roots.config.join("active-generation"))
                    .expect("candidate generation active");
                assert!(
                    !fixture
                        .roots
                        .config
                        .join("generations")
                        .join(generation.trim())
                        .join("active-attempt")
                        .exists(),
                    "Admitting boundary is before active-attempt admission"
                );
            }

            // SIGKILL the real production process externally at the boundary.
            let mut killed = server.0.take().expect("server child");
            let pid = killed.id();
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
            let status = killed.wait().expect("wait externally killed process");
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(status.signal(), Some(libc::SIGKILL), "{boundary}: external SIGKILL");

            match boundary {
                "prepared" => {
                    let mut recovered = ChildGuard(Some(
                        fixture
                            .env_command(&fixture.installed, &["--server"])
                            .spawn()
                            .expect("spawn old recovery"),
                    ));
                    fixture.wait_ready(recovered.0.as_mut().expect("recovery child"));
                    wait_journal_cleared(&fixture);
                    assert_eq!(fixture.outcome().expect("outcome").key, "update_failed");
                    assert_eq!(file_digest(&fixture.installed), old_digest);
                    assert_eq!(
                        updates::load_state(&fixture.roots.config).phase,
                        Phase::Failed(updates::Failure::Install)
                    );
                    fixture.stop(recovered.0.as_mut().expect("recovery child"));
                }
                "replaced" | "starting" => {
                    let mut recovered = ChildGuard(Some(
                        fixture
                            .env_command(&fixture.installed, &["--server"])
                            .spawn()
                            .expect("spawn candidate recovery"),
                    ));
                    fixture.wait_ready(recovered.0.as_mut().expect("recovery child"));
                    wait_journal_cleared(&fixture);
                    assert_eq!(fixture.outcome().expect("outcome").key, "update_installed");
                    assert_eq!(file_digest(&fixture.installed), candidate_digest);
                    assert_eq!(
                        updates::load_state(&fixture.roots.config).phase,
                        Phase::Installed {
                            id: ID_A.to_owned(),
                            version: patch_version.to_owned()
                        }
                    );
                    fixture.stop(recovered.0.as_mut().expect("recovery child"));
                }
                "migrating" => {
                    let db_before = fs::read(&fixture.paths.database).expect("db");
                    let journal_before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
                    let (status, _) =
                        fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
                    assert!(!status.success(), "Migrating SIGKILL recovery halts");
                    assert_eq!(
                        fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
                        journal_before
                    );
                    assert_eq!(fs::read(&fixture.paths.database).expect("db"), db_before);
                    assert_eq!(file_digest(&fixture.installed), candidate_digest);
                    assert!(!fixture.roots.config.join("active-generation").exists());
                }
                "admitting" => {
                    let journal_before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
                    let (status, _) =
                        fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
                    assert!(!status.success(), "Admitting SIGKILL recovery halts");
                    assert_eq!(
                        fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
                        journal_before
                    );
                    assert_eq!(file_digest(&fixture.installed), candidate_digest);
                    assert_eq!(fixture.outcome().expect("outcome").key, "update_failed");
                }
                _ => unreachable!("boundary matched"),
            }
        }
    }

    #[test]
    fn server_update_rejects_cross_device_snapshot() {
        let _guard = serial();
        let shm = PathBuf::from("/dev/shm");
        if !shm.is_dir() {
            return;
        }
        let unique = format!(
            "cv-update-cross-device-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        );
        let backup_root = shm.join(unique);
        fs::create_dir_all(&backup_root).expect("shm backup dir");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&backup_root, fs::Permissions::from_mode(0o700)).expect("shm mode");
        use std::os::unix::fs::MetadataExt as _;
        let data_dev = fs::metadata(std::env::temp_dir()).expect("temp dev").dev();
        let backup_dev = fs::metadata(&backup_root).expect("backup dev").dev();
        if data_dev == backup_dev {
            let _ = fs::remove_dir_all(&backup_root);
            return;
        }
        let fixture = ServerFixture::new_with_backups(false, Some(backup_root.clone()));
        let target = TARGET();
        let candidate_digest = file_digest(&fixture.installed);
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&hex_decode(&candidate_digest));
        let stage = Stage {
            id: ID_A.to_owned(),
            version: current_version(),
            asset: target.asset_name().to_owned(),
            sha256: sha,
        };
        fixture.write_recovery(&stage.id);
        fixture.write_previous(&stage.id, b"previous");
        let journal = fixture.journal_for(&stage, ServerUpdateStep::Replaced, sha256_hex(b"previous"), ID_B);
        fixture.write_journal(&journal);
        let before = fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal");
        let (status, _) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(!status.success(), "snapshot on another filesystem refuses");
        assert_eq!(
            fs::read(fixture.roots.config.join(SERVER_UPDATE_FILE)).expect("journal"),
            before
        );
        assert!(!fixture.roots.config.join("active-generation").exists());
        drop(fixture);
        let _ = fs::remove_dir_all(&backup_root);
    }

    fn patched_version_bytes(from: &str, to: &str) -> Vec<u8> {
        assert_eq!(from.len(), to.len(), "version fixture replacements stay same length");
        let mut bytes = fs::read(env!("CARGO_BIN_EXE_cv-rust")).expect("read production binary");
        let mut replaced = 0usize;
        let mut index = 0usize;
        while index + from.len() <= bytes.len() {
            if &bytes[index..index + from.len()] == from.as_bytes() {
                bytes[index..index + to.len()].copy_from_slice(to.as_bytes());
                replaced += 1;
                index += from.len();
            } else {
                index += 1;
            }
        }
        assert!(replaced > 0, "version string {from} found in production binary");
        bytes
    }

    fn fingerprint_tree(root: &Path) -> std::collections::BTreeMap<String, (String, u32, u64, String, String)> {
        use std::os::unix::fs::MetadataExt as _;
        fn walk(
            root: &Path,
            path: &Path,
            map: &mut std::collections::BTreeMap<String, (String, u32, u64, String, String)>,
        ) {
            let meta = fs::symlink_metadata(path).expect("metadata");
            let rel = path
                .strip_prefix(root)
                .expect("relative")
                .to_string_lossy()
                .into_owned();
            let kind = if meta.file_type().is_symlink() {
                format!("link:{}", fs::read_link(path).expect("link target").display())
            } else if meta.is_dir() {
                "dir".to_owned()
            } else if meta.is_file() {
                "file".to_owned()
            } else {
                "other".to_owned()
            };
            let digest = if meta.is_file() && meta.len() <= 16 * 1024 * 1024 {
                file_digest(path)
            } else {
                String::new()
            };
            let stamp = format!("{}:{}:{}", meta.ino(), meta.mtime(), meta.mtime_nsec());
            map.insert(rel, (kind, mode(path), meta.len(), stamp, digest));
            if meta.is_dir() {
                let mut entries: Vec<_> = fs::read_dir(path)
                    .expect("read dir")
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .collect();
                entries.sort();
                for entry in entries {
                    walk(root, &entry, map);
                }
            }
        }
        let mut map = std::collections::BTreeMap::new();
        walk(root, root, &mut map);
        map
    }

    fn recovery_cli_command(fixture: &ServerFixture, program: &Path, args: &[&str], extra: &[(&str, &str)]) -> Command {
        let mut command = fixture.env_command(program, args);
        for (key, value) in extra {
            command.env(key, value);
        }
        command
    }

    fn run_recovery_cli(
        fixture: &ServerFixture,
        program: &Path,
        args: &[&str],
        extra: &[(&str, &str)],
    ) -> (std::process::ExitStatus, String, String) {
        let mut command = recovery_cli_command(fixture, program, args, extra);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn recovery cli");
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait recovery cli") {
                break status;
            }
            assert!(Instant::now() < deadline, "recovery cli did not exit");
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut stdout = String::new();
        let mut stderr = String::new();
        if let Some(mut out) = child.stdout.take() {
            let _ = out.read_to_string(&mut stdout);
        }
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_string(&mut stderr);
        }
        (status, stdout, stderr)
    }

    fn recovery_journal_step(fixture: &ServerFixture) -> Option<String> {
        let text = fs::read_to_string(fixture.roots.config.join(RECOVERY_JOURNAL_FILE)).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        value["step"].as_str().map(str::to_owned)
    }

    fn wait_recovery_step(fixture: &ServerFixture, wanted: &str, child: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if recovery_journal_step(fixture).as_deref() == Some(wanted) {
                return;
            }
            if let Some(status) = child.try_wait().expect("try wait paused recovery") {
                panic!("recovery exited before boundary {wanted}: {status}");
            }
            assert!(
                Instant::now() < deadline,
                "recovery did not reach {wanted}; journal {:?}",
                recovery_journal_step(fixture)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn kill_wait(child: &mut Child) {
        unsafe {
            libc::kill(child.id() as i32, libc::SIGKILL);
        }
        child.wait().expect("wait killed child");
    }

    fn previous_path(fixture: &ServerFixture, id: &str) -> PathBuf {
        update_download::stage_dir(&fixture.installed, TARGET(), id)
            .expect("stage dir")
            .join("previous")
    }

    fn recovery_fixture(
        step: ServerUpdateStep,
        installed_candidate: bool,
    ) -> (ServerFixture, Stage, String, PathBuf, Vec<u8>, Vec<u8>) {
        let fixture = ServerFixture::new(true);
        {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            conn.execute(
                "UPDATE local_workspaces SET contact_name = 'Old Owner' WHERE id = 1",
                [],
            )
            .expect("old owner data");
        }
        let previous_bytes = patched_version_bytes(&current_version(), "0.1.16");
        let candidate_bytes = patched_version_bytes(&current_version(), "99.9.9");
        let previous_digest = sha256_hex(&previous_bytes);
        let stage = fixture.write_stage(ID_A, &candidate_bytes, "99.9.9");
        fixture.write_previous(ID_A, &previous_bytes);
        fixture.write_recovery(ID_A);
        let installed_bytes = if installed_candidate {
            &candidate_bytes
        } else {
            &previous_bytes
        };
        fs::write(&fixture.installed, installed_bytes).expect("installed fixture");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&fixture.installed, fs::Permissions::from_mode(0o700)).expect("installed mode");
        let journal = fixture.journal_for(&stage, step, previous_digest.clone(), ID_B);
        fixture.write_journal(&journal);
        let previous = previous_path(&fixture, ID_A);
        (
            fixture,
            stage,
            previous_digest,
            previous,
            candidate_bytes,
            previous_bytes,
        )
    }

    fn write_recovery_markers(fixture: &ServerFixture, stage_id: &str) {
        private_write(
            &fixture.roots.config.join("server-update-resume.json"),
            serde_json::json!({"version": 1, "attempt": ID_B})
                .to_string()
                .as_bytes(),
        );
        private_write(
            &fixture.roots.config.join("server-update-failed.json"),
            serde_json::json!({"version": 1, "attempt": ID_B})
                .to_string()
                .as_bytes(),
        );
        let recovery = fixture.paths.backups.join("update").join(stage_id);
        private_write(&recovery.join(".server-update-failed"), b"failed\n");
        let stage_dir = update_download::stage_dir(&fixture.installed, TARGET(), stage_id).expect("stage dir");
        private_write(&stage_dir.join(".cv-update-failed"), b"failed\n");
    }

    fn assert_recovery_markers_cleared(fixture: &ServerFixture, stage_id: &str) {
        assert!(!fixture.roots.config.join("server-update-resume.json").exists());
        assert!(!fixture.roots.config.join("server-update-failed.json").exists());
        assert!(
            !fixture
                .paths
                .backups
                .join("update")
                .join(stage_id)
                .join(".server-update-failed")
                .exists()
        );
        let stage_dir = update_download::stage_dir(&fixture.installed, TARGET(), stage_id).expect("stage dir");
        assert!(!stage_dir.join(".cv-update-failed").exists());
    }

    fn find_named_files(root: &Path, name: &str) -> Vec<PathBuf> {
        fn walk(path: &Path, name: &str, found: &mut Vec<PathBuf>) {
            let Ok(meta) = fs::symlink_metadata(path) else {
                return;
            };
            if meta.is_file() && path.file_name().and_then(|value| value.to_str()) == Some(name) {
                found.push(path.to_path_buf());
            }
            if meta.is_dir()
                && let Ok(entries) = fs::read_dir(path)
            {
                for entry in entries.filter_map(Result::ok) {
                    walk(&entry.path(), name, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(root, name, &mut found);
        found
    }

    fn find_files_with_digest(root: &Path, digest: &str) -> Vec<PathBuf> {
        fn walk(path: &Path, digest: &str, found: &mut Vec<PathBuf>) {
            let Ok(meta) = fs::symlink_metadata(path) else {
                return;
            };
            if meta.is_file() && meta.len() > 0 && file_digest(path) == digest {
                found.push(path.to_path_buf());
            }
            if meta.is_dir()
                && let Ok(entries) = fs::read_dir(path)
            {
                for entry in entries.filter_map(Result::ok) {
                    walk(&entry.path(), digest, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(root, digest, &mut found);
        found
    }

    fn assert_private(path: &Path) {
        assert!(!fs::symlink_metadata(path).expect("meta").file_type().is_symlink());
        assert_eq!(mode(path) & 0o077, 0, "owner-private {}", path.display());
    }

    #[test]
    fn recover_preview_never_mutates_and_requires_preserved_binary() {
        let _guard = serial();
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Replaced, true);
        let before = fingerprint_tree(fixture.dir.path());

        // Wrong executable path (candidate installed path) refuses preview.
        let wrong = server_update::recover_preview(&fixture.roots, &fixture.installed);
        assert!(
            wrong.is_err(),
            "preview requires the preserved previous executable path"
        );
        assert_eq!(fingerprint_tree(fixture.dir.path()), before, "refusal never mutates");

        // A different copy with matching bytes is still the wrong path.
        let unrelated = fixture.dir.path().join("unrelated-previous");
        fs::copy(&previous, &unrelated).expect("copy unrelated");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o700)).expect("mode");
        let before_unrelated = fingerprint_tree(fixture.dir.path());
        assert!(server_update::recover_preview(&fixture.roots, &unrelated).is_err());
        assert_eq!(fingerprint_tree(fixture.dir.path()), before_unrelated);

        // Correct preserved previous executable previews safely and reports no mutation.
        let preview = server_update::recover_preview(&fixture.roots, &previous).expect("preview");
        assert_eq!(preview.step, ServerUpdateStep::Replaced);
        assert!(!preview.migration_recorded);
        assert!(!preview.admission_possible);
        assert_eq!(
            fingerprint_tree(fixture.dir.path()),
            before_unrelated,
            "preview never touches files"
        );

        let (status, stdout, stderr) = run_recovery_cli(&fixture, &previous, &["--server", "--recover-update"], &[]);
        assert!(status.success(), "preview CLI succeeds: {stderr}");
        assert!(stdout.contains("Step: replaced"), "{stdout}");
        assert!(stdout.contains("Migration recorded: no"), "{stdout}");
        assert!(stdout.contains("Admission may have occurred: no"), "{stdout}");
        assert_eq!(
            fingerprint_tree(fixture.dir.path()),
            before_unrelated,
            "CLI preview never mutates"
        );

        // Held account lock refuses preview without touching files.
        let lock_path = fixture.roots.config.join("supervisor.lock");
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("lock file");
        lock.lock().expect("hold account lock");
        let before_locked = fingerprint_tree(fixture.dir.path());
        assert!(server_update::recover_preview(&fixture.roots, &previous).is_err());
        assert_eq!(fingerprint_tree(fixture.dir.path()), before_locked);
        drop(lock);

        // Tampered preserved binary digest refuses preview unchanged.
        let mut bytes = fs::read(&previous).expect("previous bytes");
        bytes.push(0);
        fs::write(&previous, &bytes).expect("tamper previous");
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o700)).expect("mode");
        let before_tampered = fingerprint_tree(fixture.dir.path());
        assert!(server_update::recover_preview(&fixture.roots, &previous).is_err());
        assert_eq!(fingerprint_tree(fixture.dir.path()), before_tampered);
    }

    #[test]
    fn offline_rollback_before_and_after_migration_preserves_evidence() {
        let _guard = serial();
        // Before migration: Prepared/Replaced/Starting restore the previous
        // executable, reset state and leave the old database untouched.
        let mut started_after_recovery = false;
        for (step, installed_candidate) in [
            (ServerUpdateStep::Prepared, true),
            (ServerUpdateStep::Prepared, false),
            (ServerUpdateStep::Replaced, true),
            (ServerUpdateStep::Starting, true),
            (ServerUpdateStep::Failed, true),
        ] {
            let (fixture, stage, previous_digest, previous, _candidate, _previous_bytes) =
                recovery_fixture(step, installed_candidate);
            write_recovery_markers(&fixture, ID_A);
            assert!(
                verify_owner_password(&fixture.paths, OWNER_PASSWORD),
                "fixture password must be a valid bcrypt enrollment hash"
            );
            let db_before: (String, Vec<u8>) = {
                let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
                let contact: String = conn
                    .query_row("SELECT contact_name FROM local_workspaces WHERE id = 1", [], |row| {
                        row.get(0)
                    })
                    .expect("contact");
                (contact, fs::read(&fixture.paths.database).expect("db bytes"))
            };
            let before_false = fingerprint_tree(fixture.dir.path());
            assert!(
                server_update::recover(&fixture.roots, &previous, false).is_err(),
                "direct recover without --restore-data refuses {step:?} candidate={installed_candidate}"
            );
            assert_eq!(
                fingerprint_tree(fixture.dir.path()),
                before_false,
                "refused no-flag recovery leaves executable, DB, state and journals untouched for {step:?}"
            );
            let (status, stdout, stderr) = run_recovery_cli(
                &fixture,
                &previous,
                &["--server", "--recover-update", "--restore-data"],
                &[],
            );
            assert!(
                status.success(),
                "recover {step:?} candidate={installed_candidate}: {stderr}"
            );
            assert!(stdout.contains("recovered"), "{stdout}");
            assert_eq!(
                file_digest(&fixture.installed),
                previous_digest,
                "previous bytes restored"
            );
            assert!(!fixture.roots.config.join(SERVER_UPDATE_FILE).exists());
            assert!(!fixture.roots.config.join(RECOVERY_JOURNAL_FILE).exists());
            assert_recovery_markers_cleared(&fixture, ID_A);
            assert_eq!(
                fs::read(&fixture.paths.database).expect("db bytes"),
                db_before.1,
                "pre-migration recovery does not replace the database"
            );
            let outcome = fixture.outcome().expect("outcome");
            assert_eq!(outcome.key, "update_recovered");
            assert!(!outcome.message.contains('/'));
            assert!(
                verify_owner_password(&fixture.paths, OWNER_PASSWORD),
                "old password hash still verifies after {step:?} recovery"
            );
            if installed_candidate {
                let evidence = fixture.paths.backups.join("update").join(ID_A).join("recovery");
                let candidates = find_files_with_digest(
                    &evidence,
                    &stage.sha256.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                );
                assert_eq!(
                    candidates.len(),
                    1,
                    "failed candidate executable preserved owner-private"
                );
                assert_private(&candidates[0]);
                assert_private(candidates[0].parent().expect("evidence dir"));
            }

            if !started_after_recovery {
                started_after_recovery = true;
                let mut server = ChildGuard(Some(fixture.launch()));
                fixture.wait_ready(server.0.as_mut().expect("server"));
                let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
                let contact: String = conn
                    .query_row("SELECT contact_name FROM local_workspaces WHERE id = 1", [], |row| {
                        row.get(0)
                    })
                    .expect("contact");
                assert_eq!(contact, db_before.0);
                fixture.stop(server.0.as_mut().expect("server"));
            }
        }

        // After migration: restore verified snapshot, preserve failed DB and
        // sidecars plus candidate, then start the previous release normally.
        let (fixture, stage, previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        write_recovery_markers(&fixture, ID_A);
        let snapshot = fixture.paths.backups.join("update").join(ID_A).join("database.sqlite");
        let snapshot_digest = file_digest(&snapshot);
        {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            conn.execute("CREATE TABLE post_migration_write (note TEXT NOT NULL)", [])
                .expect("new schema");
            conn.execute(
                "INSERT INTO post_migration_write (note) VALUES ('new admitted-style write')",
                [],
            )
            .expect("new data");
            conn.execute(
                "UPDATE local_workspaces SET contact_name = 'New Owner' WHERE id = 1",
                [],
            )
            .expect("new owner data");
        }
        let wal_path = PathBuf::from(format!("{}-wal", fixture.paths.database.display()));
        let shm_path = PathBuf::from(format!("{}-shm", fixture.paths.database.display()));
        private_write(&wal_path, b"failed-wal-bytes");
        private_write(&shm_path, b"failed-shm-bytes");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&wal_path, fs::Permissions::from_mode(0o600)).expect("wal mode");
        fs::set_permissions(&shm_path, fs::Permissions::from_mode(0o600)).expect("shm mode");
        // Simulate the database migration record left migrating by the failed candidate.
        private_write(
            &fixture.paths.backups.join("database-recovery.json"),
            serde_json::json!({
                "version": 1,
                "state": "migrating",
                "old_version": "2026_12_22_000000_create_knowledge_cleared_scans",
                "database": fixture.paths.database.to_string_lossy(),
                "snapshot": snapshot.to_string_lossy(),
            })
            .to_string()
            .as_bytes(),
        );

        let preview = server_update::recover_preview(&fixture.roots, &previous).expect("preview migrating");
        assert_eq!(preview.step, ServerUpdateStep::Migrating);
        assert!(preview.migration_recorded);
        assert!(!preview.admission_possible);
        assert!(preview.restore_data_required);
        let before_recover = fingerprint_tree(fixture.dir.path());
        assert!(
            server_update::recover(&fixture.roots, &previous, false).is_err(),
            "data restore requires --restore-data"
        );
        assert_eq!(
            fingerprint_tree(fixture.dir.path()),
            before_recover,
            "refused no-flag recovery untouched"
        );

        let (status, stdout, stderr) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(status.success(), "migrating recovery succeeds: {stderr}");
        assert!(stdout.contains("recovered"), "{stdout}");
        assert_eq!(file_digest(&fixture.installed), previous_digest);
        assert_eq!(file_digest(&fixture.paths.database), snapshot_digest);
        assert!(!fixture.roots.config.join(SERVER_UPDATE_FILE).exists());
        assert!(!fixture.roots.config.join(RECOVERY_JOURNAL_FILE).exists());
        assert_recovery_markers_cleared(&fixture, ID_A);
        assert_eq!(fixture.outcome().expect("outcome").key, "update_recovered");
        assert!(
            verify_owner_password(&fixture.paths, OWNER_PASSWORD),
            "old password hash still verifies after migrating recovery"
        );
        // Old schema/data restored; post-migration writes are not in the live DB.
        {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            let contact: String = conn
                .query_row("SELECT contact_name FROM local_workspaces WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .expect("contact");
            assert_eq!(contact, "Old Owner");
            let table_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'post_migration_write'",
                    [],
                    |row| row.get(0),
                )
                .expect("table check");
            assert_eq!(table_count, 0, "new schema is not active after recovery");
        }
        // Failed database, sidecars and candidate remain only in owner-private recovery.
        let recovery_evidence_root = fixture.paths.backups.join("update").join(ID_A).join("recovery");
        let failed_dbs = find_named_files(&recovery_evidence_root, "database.sqlite");
        assert_eq!(failed_dbs.len(), 1, "one preserved failed database");
        assert_private(&failed_dbs[0]);
        assert_private(failed_dbs[0].parent().expect("evidence dir"));
        let failed_wal = failed_dbs[0].with_file_name("database.sqlite-wal");
        let failed_shm = failed_dbs[0].with_file_name("database.sqlite-shm");
        assert_eq!(fs::read(&failed_wal).expect("failed wal"), b"failed-wal-bytes");
        assert_eq!(fs::read(&failed_shm).expect("failed shm"), b"failed-shm-bytes");
        assert_private(&failed_wal);
        assert_private(&failed_shm);
        // Query the failed database with the test's synthetic sidecars moved aside.
        let held_wal = failed_dbs[0].with_file_name("database.sqlite-wal.check");
        let held_shm = failed_dbs[0].with_file_name("database.sqlite-shm.check");
        fs::rename(&failed_wal, &held_wal).expect("hold wal");
        fs::rename(&failed_shm, &held_shm).expect("hold shm");
        let failed_conn = rusqlite::Connection::open(&failed_dbs[0]).expect("failed db");
        let new_note: String = failed_conn
            .query_row("SELECT note FROM post_migration_write", [], |row| row.get(0))
            .expect("failed DB keeps new writes");
        assert_eq!(new_note, "new admitted-style write");
        drop(failed_conn);
        fs::rename(&held_wal, &failed_wal).expect("restore wal");
        fs::rename(&held_shm, &failed_shm).expect("restore shm");
        let candidate_digest: String = stage.sha256.iter().map(|b| format!("{b:02x}")).collect();
        let candidates = find_files_with_digest(&recovery_evidence_root, &candidate_digest);
        assert_eq!(candidates.len(), 1, "failed candidate preserved");
        assert_private(&candidates[0]);
        assert!(
            !fixture
                .paths
                .database
                .parent()
                .unwrap()
                .join("post-migration-new")
                .exists()
        );

        // Next normal server start passes as the previous release and old data works.
        let mut server = ChildGuard(Some(fixture.launch()));
        fixture.wait_ready(server.0.as_mut().expect("server after recovery"));
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
        let contact: String = conn
            .query_row("SELECT contact_name FROM local_workspaces WHERE id = 1", [], |row| {
                row.get(0)
            })
            .expect("contact");
        assert_eq!(contact, "Old Owner");
        fixture.stop(server.0.as_mut().expect("server after recovery"));
    }

    #[test]
    fn admission_ambiguous_requires_human_reconciliation() {
        let _guard = serial();
        for (step, active_marker) in [(ServerUpdateStep::Admitting, false), (ServerUpdateStep::Starting, true)] {
            let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
                recovery_fixture(step, true);
            {
                let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
                conn.execute("CREATE TABLE post_admission_write (note TEXT NOT NULL)", [])
                    .expect("schema");
                conn.execute("INSERT INTO post_admission_write (note) VALUES ('possible write')", [])
                    .expect("write");
            }
            if active_marker {
                let generation = "a".repeat(32);
                let gen_dir = fixture.roots.config.join("generations").join(&generation);
                fs::create_dir_all(&gen_dir).expect("generations");
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&gen_dir, fs::Permissions::from_mode(0o700)).expect("gen mode");
                private_write(&gen_dir.join("active-attempt"), b"1");
            }
            let before = fingerprint_tree(fixture.dir.path());
            let preview = server_update::recover_preview(&fixture.roots, &previous).expect("ambiguous preview");
            assert_eq!(preview.step, step);
            assert!(preview.admission_possible);
            assert_eq!(fingerprint_tree(fixture.dir.path()), before, "preview untouched");

            let (status, stdout, stderr) =
                run_recovery_cli(&fixture, &previous, &["--server", "--recover-update"], &[]);
            assert!(status.success(), "preview CLI reports state: {stderr}");
            assert!(stdout.contains("Admission may have occurred: yes"), "{stdout}");
            assert!(stdout.contains("preserve and reconcile"), "{stdout}");
            assert!(stdout.contains("compatible running release"), "{stdout}");
            assert_eq!(fingerprint_tree(fixture.dir.path()), before);

            let refused = server_update::recover(&fixture.roots, &previous, true);
            let error = refused.expect_err("recovery refuses ambiguous admission");
            let message = error.to_string();
            assert!(
                message.contains("reconcile") && message.contains("compatible running release"),
                "{message}"
            );
            assert_eq!(
                fingerprint_tree(fixture.dir.path()),
                before,
                "refused recovery keeps data"
            );

            let (status, _stdout, stderr) = run_recovery_cli(
                &fixture,
                &previous,
                &["--server", "--recover-update", "--restore-data"],
                &[],
            );
            assert!(!status.success(), "CLI recovery refuses ambiguous admission");
            assert!(
                stderr.contains("reconcile") && stderr.contains("compatible running release"),
                "{stderr}"
            );
            assert_eq!(fingerprint_tree(fixture.dir.path()), before, "CLI refusal keeps data");
        }
    }

    #[test]
    fn new_unrelated_process_cannot_hold_recovery_lock() {
        let _guard = serial();
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        // Pause the real recovery after its durable Prepared step.
        let mut paused = recovery_cli_command(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[("CV_DEBUG_SERVER_RECOVERY_BOUNDARY", "prepared")],
        )
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn paused recovery");
        wait_recovery_step(&fixture, "prepared", &mut paused);

        // A new unrelated process cannot acquire/hold the recovery lock while
        // the verified recovery owns it.
        let recovery_lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(fixture.roots.config.join(RECOVERY_LOCK_FILE))
            .expect("recovery lock file");
        assert!(
            matches!(recovery_lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
            "unrelated process cannot hold recovery lock during active recovery"
        );
        drop(recovery_lock);

        let before = fingerprint_tree(fixture.dir.path());
        let (status, _stdout, stderr) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(
            !status.success(),
            "second recovery process refuses while first owns lock: {stderr}"
        );
        assert_eq!(
            fingerprint_tree(fixture.dir.path()),
            before,
            "refused competing recovery untouched"
        );

        let (status, _stderr) = fixture.run_and_wait(&fixture.installed, &["--server"], &[], Duration::from_secs(30));
        assert!(
            !status.success(),
            "new server cannot start while recovery holds stopped-service locks"
        );
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);

        kill_wait(&mut paused);
        let (status, stdout, stderr) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(
            status.success(),
            "recovery converges after paused owner is killed: {stderr}"
        );
        assert!(stdout.contains("recovered"));
        assert!(!fixture.roots.config.join(SERVER_UPDATE_FILE).exists());
        assert!(!fixture.roots.config.join(RECOVERY_JOURNAL_FILE).exists());
    }

    #[test]
    fn server_recovery_interrupts_at_every_step_and_converges_without_mixing() {
        let _guard = serial();
        // Data recovery: interrupt after every recorded step and verify the
        // next invocation converges or refuses and never mixes old image/new DB.
        let (fixture, stage, previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        let snapshot = fixture.paths.backups.join("update").join(ID_A).join("database.sqlite");
        let snapshot_digest = file_digest(&snapshot);
        {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            conn.execute("CREATE TABLE post_migration_write (note TEXT NOT NULL)", [])
                .expect("schema");
            conn.execute("INSERT INTO post_migration_write (note) VALUES ('new write')", [])
                .expect("write");
        }
        let wal_path = PathBuf::from(format!("{}-wal", fixture.paths.database.display()));
        let shm_path = PathBuf::from(format!("{}-shm", fixture.paths.database.display()));
        private_write(&wal_path, b"wal-data");
        private_write(&shm_path, b"shm-data");
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&wal_path, fs::Permissions::from_mode(0o600)).expect("wal mode");
        fs::set_permissions(&shm_path, fs::Permissions::from_mode(0o600)).expect("shm mode");
        let candidate_digest: String = stage.sha256.iter().map(|b| format!("{b:02x}")).collect();
        for step in [
            "prepared",
            "failed_database_moved",
            "failed_wal_moved",
            "failed_shm_moved",
            "previous_database_installed",
            "previous_image_restored",
        ] {
            let mut child = recovery_cli_command(
                &fixture,
                &previous,
                &["--server", "--recover-update", "--restore-data"],
                &[("CV_DEBUG_SERVER_RECOVERY_BOUNDARY", step)],
            )
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn recovery boundary");
            wait_recovery_step(&fixture, step, &mut child);
            let installed = file_digest(&fixture.installed);
            if installed == previous_digest {
                let live = fs::read(&fixture.paths.database).expect("live db exists with old image");
                assert_eq!(
                    sha256_hex(&live),
                    snapshot_digest,
                    "old image is never paired with a new database after {step}"
                );
            } else {
                assert_eq!(
                    installed, candidate_digest,
                    "installed is candidate until image restore"
                );
            }
            kill_wait(&mut child);
        }
        let (status, stdout, stderr) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(status.success(), "converged after every step kill: {stderr}");
        assert!(stdout.contains("recovered"));
        assert_eq!(file_digest(&fixture.installed), previous_digest);
        assert_eq!(file_digest(&fixture.paths.database), snapshot_digest);
        let evidence = fixture.paths.backups.join("update").join(ID_A).join("recovery");
        let failed_dbs = find_named_files(&evidence, "database.sqlite");
        assert_eq!(failed_dbs.len(), 1, "failed database retained once after convergence");
        assert_eq!(
            find_named_files(&evidence, "database.sqlite-wal").len(),
            1,
            "failed wal retained once"
        );
        assert_eq!(
            find_named_files(&evidence, "database.sqlite-shm").len(),
            1,
            "failed shm retained once"
        );
        assert_eq!(find_files_with_digest(&evidence, &candidate_digest).len(), 1);
        assert!(!fixture.roots.config.join(SERVER_UPDATE_FILE).exists());
        assert!(!fixture.roots.config.join(RECOVERY_JOURNAL_FILE).exists());

        // Image-only recovery: interrupt every recorded step too.
        let (fixture, stage, previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Starting, true);
        let candidate_digest: String = stage.sha256.iter().map(|b| format!("{b:02x}")).collect();
        for step in ["prepared", "image_staged", "previous_image_restored"] {
            let mut child = recovery_cli_command(
                &fixture,
                &previous,
                &["--server", "--recover-update", "--restore-data"],
                &[("CV_DEBUG_SERVER_RECOVERY_BOUNDARY", step)],
            )
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn image recovery boundary");
            wait_recovery_step(&fixture, step, &mut child);
            if file_digest(&fixture.installed) == previous_digest && step != "previous_image_restored" {
                panic!("image restored too early at {step}");
            }
            if step != "previous_image_restored" {
                assert_eq!(file_digest(&fixture.installed), candidate_digest);
            }
            kill_wait(&mut child);
        }
        let (status, _stdout, stderr) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(status.success(), "image recovery converges: {stderr}");
        assert_eq!(file_digest(&fixture.installed), previous_digest);
        assert_eq!(fixture.outcome().expect("outcome").key, "update_recovered");
    }

    #[test]
    fn recovery_converges_after_db_rename_before_journal_or_permission_normalization() {
        let _guard = serial();
        use std::os::unix::fs::PermissionsExt as _;
        let (fixture, _stage, previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        let snapshot = fixture.paths.backups.join("update").join(ID_A).join("database.sqlite");
        let snapshot_digest = file_digest(&snapshot);
        {
            let conn = rusqlite::Connection::open(&fixture.paths.database).expect("db");
            conn.execute("CREATE TABLE post_window_write (note TEXT NOT NULL)", [])
                .expect("schema");
            conn.execute("INSERT INTO post_window_write (note) VALUES ('window write')", [])
                .expect("write");
        }
        let mut paused = recovery_cli_command(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[("CV_DEBUG_SERVER_RECOVERY_BOUNDARY", "prepared")],
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn paused recovery");
        wait_recovery_step(&fixture, "prepared", &mut paused);
        kill_wait(&mut paused);

        let recovery_text = fs::read_to_string(fixture.roots.config.join(RECOVERY_JOURNAL_FILE)).expect("journal");
        let recovery_value: serde_json::Value = serde_json::from_str(&recovery_text).expect("json");
        let evidence_id = recovery_value["evidence_id"].as_str().expect("evidence id").to_owned();
        let evidence = fixture
            .paths
            .backups
            .join("update")
            .join(ID_A)
            .join("recovery")
            .join(&evidence_id);
        let failed_db = evidence.join("database.sqlite");
        fs::rename(&fixture.paths.database, &failed_db).expect("simulate rename before journal save");
        fs::set_permissions(&failed_db, fs::Permissions::from_mode(0o644)).expect("simulate pre-chmod mode");
        let live_journal = PathBuf::from(format!("{}-journal", fixture.paths.database.display()));
        private_write(&live_journal, b"window-journal");
        fs::set_permissions(&live_journal, fs::Permissions::from_mode(0o644)).expect("journal mode");

        let (status, _stdout, stderr) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(status.success(), "kill-window recovery converges: {stderr}");
        assert_eq!(file_digest(&fixture.installed), previous_digest);
        assert_eq!(file_digest(&fixture.paths.database), snapshot_digest);
        assert!(!fixture.roots.config.join(RECOVERY_JOURNAL_FILE).exists());
        assert_eq!(mode(&failed_db) & 0o077, 0, "failed DB mode normalized");
        let failed_journal = evidence.join("database.sqlite-journal");
        assert_eq!(fs::read(&failed_journal).expect("failed journal"), b"window-journal");
        assert_eq!(mode(&failed_journal) & 0o077, 0, "failed journal mode normalized");
        let failed_conn = rusqlite::Connection::open(&failed_db).expect("failed db");
        let note: String = failed_conn
            .query_row("SELECT note FROM post_window_write", [], |row| row.get(0))
            .expect("failed DB preserves window write");
        assert_eq!(note, "window write");
    }

    #[test]
    fn recovery_refusals_leave_state_untouched() {
        let _guard = serial();
        use std::os::unix::fs::PermissionsExt as _;
        let target = TARGET();
        // Missing snapshot.
        let (fixture, stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        let snapshot = fixture
            .paths
            .backups
            .join("update")
            .join(&stage.id)
            .join("database.sqlite");
        fs::remove_file(&snapshot).expect("remove snapshot");
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success());
        assert_eq!(
            fingerprint_tree(fixture.dir.path()),
            before,
            "missing snapshot untouched"
        );

        // Future/unknown schema snapshot refuses without overwriting.
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        let snapshot = fixture.paths.backups.join("update").join(ID_A).join("database.sqlite");
        {
            let conn = rusqlite::Connection::open(&snapshot).expect("snapshot db");
            conn.execute(
                "INSERT INTO migrations (migration, batch) VALUES ('2099_01_01_000000_future', 99)",
                [],
            )
            .expect("future migration row");
        }
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success(), "future schema snapshot refuses");
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);

        // Unknown journal step and symlinked previous copy refuse untouched.
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Prepared, true);
        let journal_path = fixture.roots.config.join(SERVER_UPDATE_FILE);
        let encoded = fs::read(&journal_path).expect("journal");
        let mut value: serde_json::Value = serde_json::from_slice(&encoded).expect("json");
        value["step"] = serde_json::Value::String("unknown_future_step".to_owned());
        private_write(&journal_path, &serde_json::to_vec(&value).expect("json"));
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success());
        assert_eq!(fingerprint_tree(fixture.dir.path()), before, "unknown step untouched");

        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Replaced, true);
        let real = previous.with_file_name("previous-real");
        fs::rename(&previous, &real).expect("rename previous");
        std::os::unix::fs::symlink(&real, &previous).expect("symlink previous");
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success(), "symlinked previous copy refuses");
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);

        // Backup permission refusal leaves recovery artifacts untouched.
        let (fixture, stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        let recovery_parent = fixture.paths.backups.join("update").join(&stage.id);
        fs::set_permissions(&recovery_parent, fs::Permissions::from_mode(0o500)).expect("lock backups");
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        let after = fingerprint_tree(fixture.dir.path());
        fs::set_permissions(&recovery_parent, fs::Permissions::from_mode(0o700)).expect("unlock backups");
        assert!(!status.success(), "unwritable backup directory refuses");
        assert_eq!(after, before, "backup permission refusal untouched");

        // Existing server lock refuses and preserves state.
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Replaced, true);
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(fixture.roots.config.join("supervisor.lock"))
            .expect("lock file");
        lock.lock().expect("hold account lock");
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success());
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);
        drop(lock);

        // Wrong executable path for CLI recovery (candidate binary and an
        // unrelated copy of the previous bytes) refuses untouched.
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Replaced, true);
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &fixture.installed,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success(), "candidate CLI recovery refuses");
        assert_eq!(fingerprint_tree(fixture.dir.path()), before, "candidate path untouched");
        let unrelated = fixture.dir.path().join("unrelated-cli-previous");
        fs::copy(&previous, &unrelated).expect("copy unrelated");
        fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o700)).expect("mode");
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &unrelated,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success(), "unrelated executable path refuses");
        assert_eq!(fingerprint_tree(fixture.dir.path()), before, "unrelated path untouched");

        // Foreign mode/permission recovery files refuse untouched.
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Replaced, true);
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o644)).expect("loosen previous");
        let before = fingerprint_tree(fixture.dir.path());
        assert!(
            server_update::recover(&fixture.roots, &previous, true).is_err(),
            "world-readable preserved previous refuses"
        );
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);

        let (fixture, stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        let snapshot = fixture
            .paths
            .backups
            .join("update")
            .join(&stage.id)
            .join("database.sqlite");
        fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o644)).expect("loosen snapshot");
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        assert!(!status.success(), "world-readable snapshot refuses");
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);

        // Unwritable database parent refuses before locks/journals mutate.
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        fs::set_permissions(&fixture.paths.data, fs::Permissions::from_mode(0o500)).expect("lock data");
        let before = fingerprint_tree(fixture.dir.path());
        let (status, _, _) = run_recovery_cli(
            &fixture,
            &previous,
            &["--server", "--recover-update", "--restore-data"],
            &[],
        );
        let after = fingerprint_tree(fixture.dir.path());
        fs::set_permissions(&fixture.paths.data, fs::Permissions::from_mode(0o700)).expect("unlock data");
        assert!(!status.success(), "unwritable database parent refuses");
        assert_eq!(after, before, "database permission refusal untouched");
        let _ = target;
    }

    #[test]
    fn recovery_rejects_foreign_owned_files_as_root() {
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        use std::os::unix::ffi::OsStrExt as _;
        let chown = |path: &Path, uid: u32| {
            let raw = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path");
            let rc = unsafe { libc::chown(raw.as_ptr(), uid, uid) };
            assert_eq!(rc, 0, "chown foreign owner");
        };
        let (fixture, _stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Replaced, true);
        chown(&previous, 65534);
        let before = fingerprint_tree(fixture.dir.path());
        assert!(
            server_update::recover(&fixture.roots, &previous, true).is_err(),
            "foreign-owned previous executable refuses"
        );
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);

        let (fixture, stage, _previous_digest, previous, _candidate, _previous_bytes) =
            recovery_fixture(ServerUpdateStep::Migrating, true);
        let snapshot = fixture
            .paths
            .backups
            .join("update")
            .join(&stage.id)
            .join("database.sqlite");
        chown(&snapshot, 65534);
        let before = fingerprint_tree(fixture.dir.path());
        assert!(
            server_update::recover(&fixture.roots, &previous, true).is_err(),
            "foreign-owned snapshot refuses"
        );
        assert_eq!(fingerprint_tree(fixture.dir.path()), before);
    }
}

mod http {
    use app::config::services::RuntimePaths;
    use app::models::User;
    use app::standalone::Settings;
    use app::standalone::server::{MaintenanceLock, MaintenanceOperation};
    use app::standalone::updates::{self, Phase, Stage, Target, UpdateNotice, UpdateState};
    use laravel::testing::TestRequest;
    use laravel::testing::prelude::*;
    use laravel::{db, hash, model::update};
    use serde_json::json;

    const HOST: &str = "cv.example.com";
    const ORIGIN: &str = "https://cv.example.com";
    const CLIENT_IP: &str = "203.0.113.7";
    const GENERATION: &str = "server-update-http-generation-0001";
    const PASSWORD: &str = "correct horse battery staple";

    fn config_dir() -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "cv-server-updates-http-{}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).expect("config dir");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("private dir");
        dir
    }

    fn server_app() -> Application {
        let dir = config_dir();
        Settings::default().write(&dir, 0).expect("settings");
        app::standalone::settings::ensure_installation(&dir).expect("installation");
        let generation = dir.join("generations").join(GENERATION);
        std::fs::create_dir_all(generation.join("inbox")).expect("generation inbox");
        let system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
        )
        .expect("sysinfo");
        let started = system
            .process(sysinfo::Pid::from(std::process::id() as usize))
            .expect("own process")
            .start_time();
        std::fs::write(
            generation.join("generation.json"),
            json!({
                "version": 1,
                "generation": GENERATION,
                "owner_pid": std::process::id(),
                "owner_started": started,
            })
            .to_string(),
        )
        .expect("generation marker");
        std::fs::write(dir.join("active-generation"), GENERATION).expect("active generation");
        std::fs::write(generation.join("active-attempt"), "1").expect("active attempt");
        let apply_dir = dir.join("apply-fixture");
        std::fs::create_dir_all(&apply_dir).expect("apply dir");
        app::testing::configure()
            .with_env("APP_URL", ORIGIN)
            .with_env("STANDALONE_SERVER", "true")
            .with_env("STANDALONE_SERVER_ORIGIN", ORIGIN)
            .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
            .with_env("STANDALONE_GENERATION", GENERATION)
            .with_env("STANDALONE_ATTEMPT", "1")
            .with_env("CV_RELEASE_REPOSITORY", "owner/cv")
            .with_env("CV_DISABLE_STARTUP_REGISTRATION", "1")
            .with_env("STANDALONE_APPLY_DIR", apply_dir.to_string_lossy().into_owned())
            .with_env("SESSION_COOKIE", "__Host-cv_testfixture")
            .with_env("SESSION_SECURE_COOKIE", "true")
            .with_env("SESSION_HTTP_ONLY", "true")
            .with_env("SESSION_PATH", "/")
            .with_env("SESSION_SAME_SITE", "strict")
            .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
            .with_env("SESSION_DRIVER", "database")
            .create()
    }

    fn dir_of() -> std::path::PathBuf {
        laravel::config()
            .section::<RuntimePaths>()
            .standalone_config_dir
            .clone()
            .map(std::path::PathBuf::from)
            .expect("config dir env")
    }

    fn ingress(request: TestRequest) -> TestRequest {
        request
            .header("host", HOST)
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", CLIENT_IP)
    }

    fn inbox_actions(dir: &std::path::Path) -> Vec<String> {
        let inbox = dir.join("generations").join(GENERATION).join("inbox");
        let mut names: Vec<_> = std::fs::read_dir(&inbox)
            .expect("inbox")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
            .iter()
            .filter_map(|name| std::fs::read_to_string(inbox.join(name)).ok())
            .collect()
    }

    async fn owner() -> laravel::Result<User> {
        let mut owner = User::factory().admin().create().await?;
        let password_hash = hash::make(PASSWORD).await?;
        update!(owner {
            password: password_hash
        })
        .await?;
        let user_id = owner.id;
        let now = laravel::now();
        db::query!(
            "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, true, 0, 'complete', {now}, {now})"
        )
        .insert()
        .await?;
        Ok(owner)
    }

    fn ready_update(dir: &std::path::Path) {
        let target = Target::current().expect("target");
        let stage = Stage {
            id: "11111111111111111111111111111111".to_owned(),
            version: "1.10.0".to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: [0xab; 32],
        };
        let notice = UpdateNotice {
            version: stage.version.clone(),
            notes_url: format!("https://github.com/owner/cv/releases/tag/v{}", stage.version),
            download_url: format!(
                "https://github.com/owner/cv/releases/download/v{}/{}",
                stage.version,
                target.asset_name()
            ),
        };
        updates::save_state(
            dir,
            &UpdateState {
                version: 1,
                notice: Some(notice),
                phase: Phase::Ready(stage),
                last_attempt: Some(updates::now_secs()),
                ..Default::default()
            },
        )
        .expect("update state");
    }

    #[laravel::test(app = server_app)]
    async fn server_update_http_requires_current_password_and_rejects_busy(app: Application) -> laravel::Result<()> {
        let owner = owner().await?;
        let dir = dir_of();
        ready_update(&dir);

        ingress(app.post("/admin/service-actions"))
            .header("origin", ORIGIN)
            .header("accept", "application/json")
            .json(json!({ "action": "install-update", "update_version": "1.10.0" }))
            .await
            .assert_status(401);

        ingress(app.post("/admin/service-actions"))
            .header("origin", ORIGIN)
            .header("accept", "application/json")
            .acting_as(&owner)
            .json(json!({ "action": "install-update", "update_version": "1.10.0" }))
            .await
            .assert_status(422)
            .assert_invalid(&["current_password"]);
        assert!(inbox_actions(&dir).is_empty());

        ingress(app.post("/admin/service-actions"))
            .header("origin", ORIGIN)
            .header("accept", "application/json")
            .acting_as(&owner)
            .json(json!({
                "action": "install-update",
                "update_version": "1.10.0",
                "current_password": "wrong horse battery staple"
            }))
            .await
            .assert_status(422)
            .assert_invalid(&["current_password"]);
        assert!(inbox_actions(&dir).is_empty());

        let accepted = ingress(app.post("/admin/service-actions"))
            .header("origin", ORIGIN)
            .header("accept", "application/json")
            .acting_as(&owner)
            .json(json!({
                "action": "install-update",
                "update_version": "1.10.0",
                "current_password": PASSWORD
            }))
            .await;
        accepted.assert_ok().assert_json_path("action", "install-update");
        assert!(!accepted.text().contains(PASSWORD));
        let messages = inbox_actions(&dir);
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("\"install_update\":[1,10,0]"));
        assert!(messages.iter().all(|message| !message.contains(PASSWORD)));
        assert_eq!(
            updates::load_state(&dir).phase,
            Phase::Ready(Stage {
                id: "11111111111111111111111111111111".to_owned(),
                version: "1.10.0".to_owned(),
                asset: Target::current().expect("target").asset_name().to_owned(),
                sha256: [0xab; 32],
            }),
            "HTTP action delegates installation and never writes Installing"
        );

        // Busy maintenance gate rejects before queueing another command.
        let busy =
            MaintenanceLock::try_begin_operation(&dir, MaintenanceOperation::Update).expect("begin update maintenance");
        busy.persist_marker();
        ingress(app.post("/admin/service-actions"))
            .header("origin", ORIGIN)
            .header("accept", "application/json")
            .acting_as(&owner)
            .json(json!({
                "action": "install-update",
                "update_version": "1.10.0",
                "current_password": PASSWORD
            }))
            .await
            .assert_status(409);
        assert_eq!(inbox_actions(&dir).len(), 1);
        MaintenanceLock::clear_marker_if(&dir, MaintenanceOperation::Update);
        Ok(())
    }

    #[laravel::test(app = server_app)]
    async fn server_update_recovered_outcome_is_readable_after_reconnect(app: Application) -> laravel::Result<()> {
        let owner = owner().await?;
        let dir = dir_of();
        app::standalone::restore::store_maintenance_outcome(
            &dir,
            &app::standalone::restore::MaintenanceOutcome {
                key: "update_recovered".to_owned(),
                message: "CV was restored to the previous version after a failed update.".to_owned(),
            },
        )?;
        let update = ingress(app.get("/admin/update"))
            .header("accept", "application/json")
            .acting_as(&owner)
            .await;
        update
            .assert_ok()
            .assert_json_path("outcome.key", "update_recovered")
            .assert_json_path(
                "outcome.message",
                "CV was restored to the previous version after a failed update.",
            );
        assert!(!update.text().contains(&dir.to_string_lossy().into_owned()));
        let maintenance = ingress(app.get("/admin/server-maintenance"))
            .header("accept", "application/json")
            .acting_as(&owner)
            .await;
        maintenance
            .assert_ok()
            .assert_json_path("last_result.key", "update_recovered");
        Ok(())
    }
}
