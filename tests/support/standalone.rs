use app::standalone::child::{CHILD_CONFIG_ENV, CHILD_MARKER_ENV, GENERATION_ENV};
use app::standalone::{Action, Control, Paths, Ports, Roots, Settings};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const DEADLINE: Duration = Duration::from_secs(45);

/// Binary-spawning process tests serialize internally so the suite
/// passes under default parallel `cargo test` (no intra-suite port or
/// account collisions; the serial invocation remains supported too).
static PROCESS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn serial_guard() -> std::sync::MutexGuard<'static, ()> {
    PROCESS_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn free_triple() -> Ports {
    for base in (50100..50500).step_by(3) {
        let ports = Ports {
            http: base,
            reverb: base + 1,
            chrome: base + 2,
        };
        if ports
            .all()
            .iter()
            .all(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        {
            return ports;
        }
    }
    panic!("no free preferred port triple");
}

/// Account roots under a temp home, mirroring `Roots::discover` per OS so
/// the spawned supervisor binary (which discovers from HOME/XDG) agrees.
pub(super) fn home_roots(home: &Path) -> Roots {
    #[cfg(target_os = "macos")]
    {
        let app_support = home.join("Library/Application Support/CV");
        Roots {
            config: app_support.join("config"),
            data: app_support.join("data"),
            cache: home.join("Library/Caches/CV"),
            logs: home.join("Library/Logs/CV"),
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Roots {
            config: home.join("xdg-config/cv"),
            data: home.join("xdg-data/cv"),
            cache: home.join("xdg-cache/cv"),
            logs: home.join("xdg-state/cv/logs"),
        }
    }
}

pub(super) struct Fixture {
    _dir: tempfile::TempDir,
    pub(super) home: PathBuf,
    pub(super) roots: Roots,
    pub(super) paths: Paths,
    pub(super) ports: Ports,
}

pub(super) fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home dir");
    let roots = home_roots(&home);
    let ports = free_triple();
    Settings {
        ports: ports.clone(),
        // Tests must never launch a real browser from the boot path.
        open_browser_on_launch: false,
        ..Settings::default()
    }
    .write(&roots.config, 0)
    .expect("settings");
    let paths = Paths::resolve(&roots, &Settings::default()).expect("paths");
    Fixture {
        _dir: dir,
        home,
        roots,
        paths,
        ports,
    }
}

pub(super) fn poll_until(mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn connects(port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", port)).is_ok()
}

pub(super) fn generations_dir(config: &Path) -> PathBuf {
    config.join("generations")
}

pub(super) fn active_generation(config: &Path) -> String {
    std::fs::read_to_string(config.join("active-generation"))
        .expect("active generation marker")
        .trim()
        .to_owned()
}

pub(super) fn read_generation_child_config(config: &Path) -> (PathBuf, String) {
    let generation = active_generation(config);
    let gen_dir = generations_dir(config).join(&generation);
    // Serving children run from the successful attempt's locator.
    let attempt = std::fs::read_to_string(gen_dir.join("active-attempt")).expect("active attempt");
    let locator = gen_dir.join("attempts").join(attempt).join("child.json");
    let text = std::fs::read_to_string(&locator).expect("generation child config");
    (locator, text)
}

pub(super) fn spawn_descendant_args(
    executable: &Path,
    locator: &Path,
    runtime_cwd: &Path,
    args: &[&str],
) -> std::process::Output {
    let mut generation = String::new();
    for ancestor in locator.ancestors().skip(1) {
        let Some(name) = ancestor.file_name().map(|name| name.to_string_lossy().into_owned()) else {
            break;
        };
        if name == "generations" {
            break;
        }
        generation = name;
    }
    // Discovery must land on the fixture account root (as a real
    // supervisor child's inherited platform environment would).
    let config_root = locator
        .ancestors()
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "generations"))
        .and_then(|generations| generations.parent());
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(runtime_cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(CHILD_MARKER_ENV, "1")
        .env(CHILD_CONFIG_ENV, locator)
        .env(GENERATION_ENV, generation)
        .stdin(Stdio::null());
    #[cfg(target_os = "macos")]
    if let Some(home) = config_root.and_then(|config| config.ancestors().nth(4)) {
        command.env("HOME", home);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(xdg) = config_root.and_then(|config| config.parent()) {
        command.env("XDG_CONFIG_HOME", xdg);
        if let Some(home) = xdg.parent() {
            command.env("HOME", home);
        }
    }
    command.output().expect("spawn descendant")
}

pub(super) fn json_u16_after(text: &str, key: &str) -> Option<u16> {
    let start = text.find(key)? + key.len();
    let digits: String = text[start..]
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

pub(super) fn supervisor_log(fixture: &Fixture) -> String {
    std::fs::read_to_string(fixture.paths.logs.join("supervisor.log")).unwrap_or_default()
}

/// A spawned supervisor binary process with RAII cleanup.
pub(super) struct Running {
    pub(super) child: Child,
    config: PathBuf,
    server: bool,
}

impl Running {
    pub(super) fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub(super) fn exit_success(&mut self) -> bool {
        self.child
            .try_wait()
            .is_ok_and(|status| status.is_some_and(|s| s.success()))
    }

    pub(super) fn wait_exit(&mut self) -> bool {
        let deadline = Instant::now() + DEADLINE;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => return false,
            }
        }
    }

    pub(super) fn quit_via_control(&mut self, fixture: &Fixture) {
        Control::new(fixture.roots.config.clone())
            .send(Action::Quit)
            .expect("queue Quit");
        assert!(
            self.wait_exit() && self.exit_success(),
            "supervisor exits after Quit; log:\n{}",
            supervisor_log(fixture)
        );
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.server {
            if !self.exited() {
                #[cfg(unix)]
                unsafe {
                    libc::kill(self.child.id() as i32, libc::SIGTERM);
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                while !self.exited() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(25));
                }
                if !self.exited() {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                }
            }
            return;
        }
        if !self.exited() && Control::new(self.config.clone()).send(Action::ForceQuit).is_ok() && self.wait_exit() {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn launch(fixture: &Fixture, executable: &Path) -> Running {
    let child = Command::new(executable)
        .current_dir(&fixture.home)
        .env_clear()
        .env("CV_TEST_SUPERVISOR", &fixture.home)
        .env("CV_SUPPRESS_BROWSER_OPEN", "1")
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &fixture.home)
        .env("XDG_CONFIG_HOME", fixture.home.join("xdg-config"))
        .env("XDG_DATA_HOME", fixture.home.join("xdg-data"))
        .env("XDG_CACHE_HOME", fixture.home.join("xdg-cache"))
        .env("XDG_STATE_HOME", fixture.home.join("xdg-state"))
        .env("LOCALAPPDATA", fixture.home.join("AppData/Local"))
        .env("TMPDIR", &fixture.home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn supervisor binary");
    Running {
        child,
        config: fixture.roots.config.clone(),
        server: false,
    }
}

/// Spawn a foreground server invocation with a cleared environment (no
/// `DISPLAY` or session bus), isolated XDG roots and the supplied server
/// configuration variables.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub(super) fn launch_server(executable: &Path, roots: &Roots, home: &Path, envs: &[(&str, &str)]) -> Running {
    let mut command = Command::new(executable);
    command
        .args(["--server"])
        .current_dir(home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .env("LOCALAPPDATA", home.join("AppData/Local"))
        .env("TMPDIR", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in envs {
        command.env(key, value);
    }
    let child = command.spawn().expect("spawn server binary");
    Running {
        child,
        config: roots.config.clone(),
        server: true,
    }
}

pub(super) fn status_text(fixture: &Fixture) -> Option<String> {
    status_text_at(&fixture.roots.config)
}

pub(super) fn status_text_at(config: &Path) -> Option<String> {
    let generation = std::fs::read_to_string(config.join("active-generation")).ok()?;
    std::fs::read_to_string(generations_dir(config).join(generation.trim()).join("status.json")).ok()
}

pub(super) fn wait_serving(fixture: &Fixture) -> (u16, u16) {
    let mut found = None;
    let ready = poll_until(|| {
        found = status_text(fixture).and_then(|text| {
            let http = json_u16_after(&text, "\"http\":")?;
            let reverb = json_u16_after(&text, "\"reverb\":")?;
            (connects(http) && connects(reverb)).then_some((http, reverb))
        });
        found.is_some()
    });
    assert!(ready, "supervisor becomes ready; log:\n{}", supervisor_log(fixture));
    found.expect("serving ports")
}
