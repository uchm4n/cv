#![cfg(feature = "standalone")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use app::standalone::control::Action;
use app::standalone::database;

use app::standalone::Control;
use app::standalone::supervisor::RestartBudget;

#[cfg(not(windows))]
#[path = "support/standalone.rs"]
mod standalone;
#[cfg(not(windows))]
use standalone::*;
#[cfg(not(windows))]
fn spawn_supervisor(fixture: &Fixture) -> Running {
    launch(fixture, Path::new(env!("CARGO_BIN_EXE_cv-rust")))
}
#[cfg(not(windows))]
fn generation_names(config: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(generations_dir(config))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().is_dir())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[cfg(not(windows))]
fn browser_identity_files(root: &Path) -> usize {
    fn walk(path: &Path, depth: usize) -> usize {
        if depth > 6 {
            return 0;
        }
        let Ok(entries) = std::fs::read_dir(path) else {
            return 0;
        };
        entries
            .filter_map(Result::ok)
            .map(|entry| {
                let path = entry.path();
                let named = path
                    .file_name()
                    .map(|name| name.to_string_lossy().contains("browser-identity"))
                    .unwrap_or(false);
                named as usize
                    + if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        walk(&path, depth + 1)
                    } else {
                        0
                    }
            })
            .sum()
    }
    walk(root, 0)
}

#[cfg(not(windows))]
fn spawn_descendant(locator: &Path, runtime_cwd: &Path) -> std::process::Output {
    spawn_descendant_args(
        Path::new(env!("CARGO_BIN_EXE_cv-rust")),
        locator,
        runtime_cwd,
        &["--no-interaction", "workflow:prune"],
    )
}

#[cfg(not(windows))]
#[test]
fn unmarked_schedule_run_does_not_launch() {
    let _guard = serial_guard();
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let mut child = Command::new(env!("CARGO_BIN_EXE_cv-rust"))
        .args(["schedule:run", "--no-interaction", "--silent-when-idle"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn unmarked schedule:run");
    let deadline = Instant::now() + Duration::from_secs(5);
    let exited = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => break None,
        }
    };
    if exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("unmarked schedule:run must be rejected immediately, not launch a supervisor");
    }
    assert!(
        !exited.expect("exit status").success(),
        "unmarked schedule:run is rejected"
    );
    assert_eq!(
        std::fs::read_dir(&home).expect("home").count(),
        0,
        "no generation/launcher state was created in the account home"
    );
}

#[cfg(not(windows))]
fn launcher_status(args: &[&str], home: &Path, envs: &[(&str, &str)]) -> (std::process::ExitStatus, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cv-rust"));
    command
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("CV_SUPPRESS_BROWSER_OPEN", "1")
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .env("LOCALAPPDATA", home.join("AppData/Local"))
        .env("TMPDIR", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn launcher invocation");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("launcher invocation {args:?} did not exit");
            }
        }
    };
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    (status, stderr)
}

#[cfg(not(windows))]
#[test]
fn invalid_launcher_invocations_use_generic_usage() {
    let cases: &[&[&str]] = &[
        &["--set-password"],
        &["--set-password", "--server"],
        &["--server", "--server"],
        &["--server", "--set-password", "--set-password"],
        &["--server", "--set-password", "--server"],
        &["--login-startup", "--login-startup"],
        &["--server", "--login-startup"],
        &["--login-startup", "--server"],
        &["serve"],
        &["schedule:run"],
        &["--login-startup", "serve"],
        &["--server", "serve"],
        &["--server", "--unknown"],
    ];
    for args in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let (status, stderr) = launcher_status(args, &home, &[("CV_SERVER_URL", "https://cv.example.com")]);
        assert_eq!(
            status.code(),
            Some(2),
            "invalid invocation {args:?} must be a usage error: {stderr}"
        );
        assert_eq!(
            stderr.trim(),
            app::standalone::server::usage(),
            "invalid invocation {args:?} prints generic usage only"
        );
        assert_eq!(
            std::fs::read_dir(&home).expect("home").count(),
            0,
            "invalid invocation {args:?} touches no account state"
        );
    }
}

#[cfg(not(windows))]
#[test]
fn server_invocations_fail_closed_without_launching() {
    let valid_env = [
        ("CV_SERVER_URL", "https://cv.example.com"),
        ("CV_REMOTE_BROWSER_URL", "https://browser.example.com"),
        ("CV_SERVER_CREDENTIALS", "file"),
    ];
    #[cfg(target_os = "linux")]
    {
        for args in [&["--server"][..], &["--server", "--set-password"][..]] {
            let dir = tempfile::tempdir().expect("tempdir");
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).expect("home");
            let (status, stderr) = launcher_status(args, &home, &valid_env);
            assert_eq!(status.code(), Some(1), "{args:?} must fail closed: {stderr}");
            assert!(!stderr.contains("cv.example.com"), "no operator input echoed: {stderr}");
            assert!(
                !stderr.contains("browser.example.com"),
                "no operator input echoed: {stderr}"
            );
            assert_eq!(
                std::fs::read_dir(&home).expect("home").count(),
                0,
                "{args:?} must not start the tray or create account state"
            );
        }
        // Password enrollment never requires DNS configuration.
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let (status, stderr) = launcher_status(&["--server", "--set-password"], &home, &[]);
        assert_eq!(
            status.code(),
            Some(1),
            "set-password must fail closed without config: {stderr}"
        );
        assert_eq!(std::fs::read_dir(&home).expect("home").count(), 0);
        // Serving requires valid explicit configuration.
        let invalid = [
            (&[][..], "missing"),
            (&[("CV_SERVER_URL", "http://cv.example.com")][..], "http"),
            (
                &[
                    ("CV_SERVER_URL", "https://cv.example.com"),
                    ("CV_REMOTE_BROWSER_URL", "https://CV.example.com/"),
                ][..],
                "same-host",
            ),
            (
                &[
                    ("CV_SERVER_URL", "https://cv.example.com"),
                    ("CV_SERVER_CREDENTIALS", "keyring"),
                ][..],
                "bad-backend",
            ),
        ];
        for (envs, label) in invalid {
            let dir = tempfile::tempdir().expect("tempdir");
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).expect("home");
            let (status, stderr) = launcher_status(&["--server"], &home, envs);
            assert_eq!(
                status.code(),
                Some(2),
                "{label} server config must be a config error: {stderr}"
            );
            assert!(
                stderr.contains("server configuration"),
                "{label} reports generic configuration error: {stderr}"
            );
            assert!(
                !stderr.contains("cv.example.com"),
                "{label} echoes no operator input: {stderr}"
            );
            assert_eq!(
                std::fs::read_dir(&home).expect("home").count(),
                0,
                "{label} touches no account state"
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        for args in [&["--server"][..], &["--server", "--set-password"][..]] {
            let dir = tempfile::tempdir().expect("tempdir");
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).expect("home");
            let (status, stderr) = launcher_status(args, &home, &valid_env);
            assert_eq!(status.code(), Some(2), "{args:?} is unsupported off Linux: {stderr}");
            assert_eq!(stderr.trim(), app::standalone::server::usage());
            assert_eq!(
                std::fs::read_dir(&home).expect("home").count(),
                0,
                "{args:?} creates no account state"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn desktop_ignores_server_environment() {
    let _guard = serial_guard();
    let fixture = fixture();
    let mut child = KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_cv-rust"))
            .current_dir(&fixture.home)
            .env_clear()
            .env("CV_TEST_SUPERVISOR", &fixture.home)
            .env("CV_SUPPRESS_BROWSER_OPEN", "1")
            .env("CV_SERVER_URL", "http://invalid.example")
            .env("CV_REMOTE_BROWSER_URL", "not a url")
            .env("CV_SERVER_CREDENTIALS", "invalid")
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
            .expect("spawn desktop launcher"),
    );
    let (http, _reverb) = wait_serving(&fixture);
    assert_eq!(
        http, fixture.ports.http,
        "desktop serves normally with hostile server env"
    );
    Control::new(fixture.roots.config.clone())
        .send(Action::Quit)
        .expect("queue Quit");
    let deadline = Instant::now() + DEADLINE;
    let status = loop {
        match child.0.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.0.kill();
                let _ = child.0.wait();
                panic!(
                    "desktop launcher did not exit after Quit; log:\n{}",
                    supervisor_log(&fixture)
                );
            }
        }
    };
    assert!(
        status.success(),
        "desktop exits cleanly; log:\n{}",
        supervisor_log(&fixture)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_supervisor_runs_as_tray_only_uielement() {
    let _guard = serial_guard();
    let fixture = fixture();
    let mut supervisor = spawn_supervisor(&fixture);
    wait_serving(&fixture);
    let pid = supervisor.child.id().to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    let kind = loop {
        let output = Command::new("lsappinfo")
            .args(["info", "-only", "ApplicationType", "-pid", &pid])
            .output()
            .expect("query LaunchServices");
        let kind = String::from_utf8_lossy(&output.stdout).into_owned();
        if kind.contains("type=\"UIElement\"") || Instant::now() >= deadline {
            break kind;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    supervisor.quit_via_control(&fixture);
    assert!(
        kind.contains("type=\"UIElement\""),
        "standalone supervisor must be a UIElement (no Dock icon); got: {kind}"
    );
}

#[cfg(not(windows))]
#[test]
fn two_launches_have_one_service_set() {
    let _guard = serial_guard();
    let fixture = fixture();
    let config = fixture.roots.config.clone();

    // Publication race: both binaries launch at once, with no waiting for
    // the marker. Exactly one becomes the supervisor; the other queues
    // Open through the bounded handshake and exits successfully.
    let mut first = spawn_supervisor(&fixture);
    let mut second = spawn_supervisor(&fixture);
    assert!(
        poll_until(|| first.exited() || second.exited()),
        "one launch loses the lock and exits; log:\n{}",
        supervisor_log(&fixture)
    );
    let loser_success = if first.exited() {
        first.exit_success()
    } else {
        second.exit_success()
    };
    assert!(
        loser_success,
        "the losing launch exits successfully after queueing Open"
    );

    let (http, _reverb) = wait_serving(&fixture);
    assert_eq!(http, fixture.ports.http);
    let serving_generations = [active_generation(&config)];
    assert_eq!(serving_generations.len(), 1);
    assert_eq!(generation_names(&config), serving_generations.to_vec());
    // Workers only count as serving after genuine post-boot readiness
    // for this generation's attempt — not while waiting outside
    // framework initialization.
    let attempt_dir = generations_dir(&config)
        .join(active_generation(&config))
        .join("attempts/0");
    assert!(
        attempt_dir.join("queue.ready").is_file(),
        "queue worker signalled readiness"
    );
    assert!(
        attempt_dir.join("scheduler.ready").is_file(),
        "scheduler signalled readiness"
    );

    let text = status_text(&fixture).expect("status");
    assert_eq!(text.matches("\"name\":").count(), 4, "one service set of four: {text}");
    assert!(text.contains(&format!("\"generation\":\"{}\"", serving_generations[0])));

    if first.exited() {
        second.quit_via_control(&fixture);
    } else {
        first.quit_via_control(&fixture);
    }
    assert!(poll_until(|| !connects(http)), "web child exited after Quit");
}

#[cfg(not(windows))]
#[test]
fn hostile_health_response_cannot_open_browser() {
    let _guard = serial_guard();
    let fixture = fixture();
    let hostile_port = fixture.ports.http;
    let listener = TcpListener::bind(("127.0.0.1", hostile_port)).expect("hostile listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Accepted streams inherit the listener's
                        // nonblocking mode on macOS but are blocking on
                        // Linux; bound the read explicitly either way so
                        // a silent client can never wedge the handler
                        // (mirrors credentials::serve).
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let mut request = [0u8; 1024];
                        let _ = stream.read(&mut request);
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nhostile");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        })
    };

    let mut supervisor = spawn_supervisor(&fixture);
    let (http, _reverb) = wait_serving(&fixture);
    assert_ne!(http, hostile_port, "foreign port is not used");
    Control::new(fixture.roots.config.clone())
        .send(Action::OpenDashboard)
        .expect("open queued without trusting the hostile listener");
    assert_eq!(browser_identity_files(&fixture.paths.data), 0, "no browser opened");
    assert!(connects(hostile_port), "foreign listener untouched while serving");

    supervisor.quit_via_control(&fixture);
    let mut probe = TcpStream::connect(("127.0.0.1", hostile_port)).expect("hostile still serving");
    // Send a real request (a silent probe leaves the handler blocked in
    // its read on Linux) and bound the read so a handler regression
    // fails this test instead of hanging the suite.
    probe
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("probe read timeout");
    probe
        .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("probe request");
    let mut body = [0u8; 128];
    let read = probe.read(&mut body).expect("hostile response");
    assert!(String::from_utf8_lossy(&body[..read]).contains("hostile"));

    stop.store(true, Ordering::Relaxed);
    let _ = thread.join();
}

#[test]
fn restart_budget_is_bounded() {
    let mut budget = RestartBudget::default();
    let start = Instant::now();
    let schedule: Vec<Duration> = (0..3)
        .map(|_| budget.next_delay(start).expect("restart within budget"))
        .collect();
    assert_eq!(
        schedule,
        [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)]
    );
    assert_eq!(
        budget.next_delay(start),
        None,
        "fourth restart in the window is refused"
    );
    assert_eq!(
        budget.next_delay(start + Duration::from_secs(61)),
        Some(Duration::from_secs(1)),
        "window rolls over monotonically"
    );
}

#[cfg(not(windows))]
#[test]
fn scheduler_descendant_does_not_relaunch() {
    let _guard = serial_guard();
    let fixture = fixture();
    let mut supervisor = spawn_supervisor(&fixture);
    wait_serving(&fixture);
    let (locator, child_config) = read_generation_child_config(&fixture.roots.config);
    let obsolete = locator.ancestors().nth(2).unwrap().join("99/child.json");
    std::fs::create_dir(obsolete.parent().unwrap()).unwrap();
    std::fs::copy(&locator, &obsolete).unwrap();
    assert!(!spawn_descendant(&obsolete, &fixture.paths.data).status.success());

    // The locator's DATABASE_URL is exactly the supervisor database URL.
    let descendant_database = child_config
        .split("\"DATABASE_URL\",\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("DATABASE_URL in generation config")
        .to_owned();
    let supervisor_database = database::url(&fixture.paths.database, false).expect("database url");
    assert_eq!(descendant_database, supervisor_database);

    // Real descendant effect against that same database: an enabled scan
    // source row in the supervisor DB is found and dispatched (the job
    // target is a refused loopback port, so no external network occurs).
    let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open supervisor db");
    conn.busy_timeout(Duration::from_millis(5000)).expect("busy timeout");
    let owner_id: i64 = conn
        .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("workspace owner");
    conn.execute(
        "INSERT INTO scan_sources (user_id, url, enabled, created_at, updated_at) VALUES (?1, 'http://127.0.0.1:1/feed', 1, '2026-12-13 00:00:00', '2026-12-13 00:00:00')",
        rusqlite::params![owner_id],
    )
    .expect("insert enabled source");
    drop(conn);

    let output = spawn_descendant_args(
        Path::new(env!("CARGO_BIN_EXE_cv-rust")),
        &locator,
        &fixture.paths.data,
        &["--no-interaction", "sources:fetch"],
    );
    assert!(
        output.status.success(),
        "descendant failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Dispatched 1"),
        "descendant ran against the supervisor database and dispatched its source: {stdout}"
    );
    assert_eq!(generation_names(&fixture.roots.config).len(), 1);
    assert_eq!(
        browser_identity_files(&fixture.paths.data),
        0,
        "unexpected_browser_opens must stay 0"
    );

    // A stale generation marker is rejected fail-closed.
    let active_path = fixture.roots.config.join("active-generation");
    let original = std::fs::read_to_string(&active_path).expect("active marker");
    std::fs::write(&active_path, "00000000000000000000000000000000\n").expect("stale marker");
    let stale = spawn_descendant(&locator, &fixture.paths.data);
    assert!(!stale.status.success(), "stale generation descendant must be rejected");
    std::fs::write(&active_path, original).expect("restore marker");

    supervisor.quit_via_control(&fixture);
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
#[test]
fn parent_death_stops_children() {
    let _guard = serial_guard();
    let fixture = fixture();
    let mut supervisor = spawn_supervisor(&fixture);
    let (http, reverb) = wait_serving(&fixture);

    let generation = active_generation(&fixture.roots.config);
    let generation_dir = generations_dir(&fixture.roots.config).join(&generation);
    let pids_text = std::fs::read_to_string(generation_dir.join("pids.json")).expect("owned pids");
    // Records are role-tagged: migration children are registered too
    // (role "migrate"/"standalone:init"), serving roles are the four.
    let mut owned_children: Vec<u32> = Vec::new();
    let mut migrated = false;
    for entry in pids_text.split("\"role\":\"").skip(1) {
        let role = entry.split('"').next().unwrap_or_default();
        let pid = entry
            .split("\"pid\":")
            .nth(1)
            .and_then(|rest| {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse::<u32>().ok()
            })
            .expect("pid per role");
        if role == "migrate" {
            migrated = true;
        }
        if ["reverb", "http", "queue", "scheduler"].contains(&role) {
            owned_children.push(pid);
        }
    }
    assert!(migrated, "migration children are ownership-recorded: {pids_text}");
    assert!(
        pids_text.contains("\"generation\":\""),
        "records bind generation identity: {pids_text}"
    );
    assert_eq!(owned_children.len(), 4, "four serving children recorded: {pids_text}");
    assert!(owned_children.iter().all(|pid| pid_alive(*pid)));

    // Hard-kill the supervisor: children must notice via the liveness
    // pipe and exit; nothing managed may keep serving.
    supervisor.child.kill().expect("kill supervisor");
    let _ = supervisor.child.wait();
    assert!(
        poll_until(|| !connects(http) && !connects(reverb)),
        "managed listeners die with the parent"
    );
    assert!(
        poll_until(|| owned_children.iter().all(|pid| !pid_alive(*pid))),
        "all owned children exited"
    );
}

#[cfg(unix)]
struct KillOnDrop(std::process::Child);

#[cfg(unix)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Step-5 slice: an unrelated read-only cwd holding a hostile synthetic
/// `.env`, with no tools on PATH, must not affect boot or serving.
#[cfg(unix)]
#[test]
fn readonly_cwd_with_hostile_env_and_bare_path_still_serves() {
    use std::os::unix::fs::PermissionsExt;

    let _guard = serial_guard();
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().join("readonly");
    std::fs::create_dir(&cwd).expect("cwd");
    let hostile = b"DATABASE_URL=postgres://invalid-hostile:5432/nope\n\
        APP_KEY=synthetic-hostile-value-0000000000\n\
        AI_API_KEY=synthetic-hostile-provider-value-0000\n";
    std::fs::write(cwd.join(".env"), hostile).expect("hostile env");
    std::fs::set_permissions(&cwd, std::fs::Permissions::from_mode(0o555)).expect("readonly cwd");

    let mut child = KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_cv-rust"))
            .current_dir(&cwd)
            .env_clear()
            .env("CV_TEST_SUPERVISOR", &fixture.home)
            .env("CV_SUPPRESS_BROWSER_OPEN", "1")
            .env("PATH", &cwd)
            .env("HOME", &fixture.home)
            .env("XDG_CONFIG_HOME", fixture.home.join("xdg-config"))
            .env("XDG_DATA_HOME", fixture.home.join("xdg-data"))
            .env("XDG_CACHE_HOME", fixture.home.join("xdg-cache"))
            .env("XDG_STATE_HOME", fixture.home.join("xdg-state"))
            .env("TMPDIR", &fixture.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn supervisor from readonly cwd"),
    );

    let (http, _reverb) = wait_serving(&fixture);
    assert!(connects(http), "serves despite hostile cwd .env and bare PATH");
    assert_eq!(
        std::fs::read(cwd.join(".env")).expect("hostile env after boot"),
        hostile,
        "cwd .env untouched"
    );

    Control::new(fixture.roots.config.clone())
        .send(Action::Quit)
        .expect("queue Quit");
    let deadline = Instant::now() + DEADLINE;
    let exited = loop {
        match child.0.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => break None,
        }
    };
    std::fs::set_permissions(&cwd, std::fs::Permissions::from_mode(0o755)).expect("restore cwd mode");
    assert!(
        exited.expect("supervisor exits after Quit").success(),
        "supervisor exits cleanly; log:\n{}",
        supervisor_log(&fixture)
    );
}

#[cfg(unix)]
mod handoff {
    use super::*;
    use app::services::cv_import;
    use app::standalone::settings;
    use app::standalone::update_download::{stage_dir, verify_staged};
    use app::standalone::updates::{self, Stage, Target, UPDATES_FILE};
    use laravel::http::client;
    use sha2::{Digest as _, Sha256};
    use std::fs::{self, OpenOptions};
    use std::io::Cursor;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ExitStatus};

    const ID: &str = "0123456789abcdef0123456789abcdef";
    const MAC_EXE: &str = "CV.app/Contents/MacOS/cv-rust";
    const MAC_FILES: [&str; 5] = [
        MAC_EXE,
        "CV.app/Contents/Info.plist",
        "CV.app/Contents/Resources/CV.icns",
        "CV.app/Contents/Resources/LICENSE.md",
        "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md",
    ];
    const NEW_SCRIPT: &[u8] = b"#!/bin/sh\nexit 0\n";
    const NEW_PLIST: &[u8] = b"<plist>new version</plist>";

    struct Layout {
        stage: Stage,
        installed: PathBuf,
        helper: PathBuf,
        installation_id: String,
        new_bytes: Vec<u8>,
    }

    fn configure_env(fixture: &Fixture, command: &mut Command) {
        command
            .current_dir(&fixture.home)
            .env_clear()
            .env("CV_SUPPRESS_BROWSER_OPEN", "1")
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &fixture.home)
            .env("XDG_CONFIG_HOME", fixture.home.join("xdg-config"))
            .env("XDG_DATA_HOME", fixture.home.join("xdg-data"))
            .env("XDG_CACHE_HOME", fixture.home.join("xdg-cache"))
            .env("XDG_STATE_HOME", fixture.home.join("xdg-state"))
            .env("LOCALAPPDATA", fixture.home.join("AppData/Local"))
            .env("TMPDIR", &fixture.home);
    }

    fn helper_command(fixture: &Fixture, path: &Path) -> Command {
        let mut command = Command::new(path);
        configure_env(fixture, &mut command);
        command.env("CV_STANDALONE_UPDATER", "1");
        command
    }

    fn output_briefly(
        mut command: Command,
        input: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<std::process::Output, Box<dyn std::error::Error>> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("helper stdin");
        if let Some(bytes) = input {
            stdin.write_all(bytes)?;
        }
        drop(stdin);
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("helper invocation timed out".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut stdout = Vec::new();
        if let Some(mut out) = child.stdout.take() {
            out.read_to_end(&mut stdout)?;
        }
        let mut stderr = Vec::new();
        if let Some(mut err) = child.stderr.take() {
            err.read_to_end(&mut stderr)?;
        }
        Ok(std::process::Output { status, stdout, stderr })
    }

    fn wait_for_exit(child: &mut Child, timeout: Duration) -> Result<Option<ExitStatus>, Box<dyn std::error::Error>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn started(pid: u32) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let system = sysinfo::System::new_with_specifics(
                sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
            )
            .expect("sysinfo");
            if let Some(started) = system
                .process(sysinfo::Pid::from(pid as usize))
                .map(|process| process.start_time())
                && started != 0
            {
                return started;
            }
            assert!(Instant::now() < deadline, "process start time unavailable");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn applied_migrations(database: &Path) -> usize {
        if !database.exists() {
            return 0;
        }
        let Ok(conn) = rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        else {
            return 0;
        };
        conn.query_row("SELECT COUNT(*) FROM migrations", [], |row| row.get::<_, i64>(0))
            .ok()
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(0)
    }

    fn create_snapshot(snapshot: &Path) -> Result<(), Box<dyn std::error::Error>> {
        fs::create_dir_all(snapshot.parent().expect("snapshot parent"))?;
        let conn = rusqlite::Connection::open(snapshot)?;
        conn.execute_batch("CREATE TABLE snapshot_marker (id INTEGER); INSERT INTO snapshot_marker VALUES (1);")?;
        drop(conn);
        Ok(())
    }

    fn create_legacy_database(fixture: &Fixture) -> Result<(), Box<dyn std::error::Error>> {
        let database = &fixture.paths.database;
        fs::create_dir_all(database.parent().expect("database parent"))?;
        let conn = rusqlite::Connection::open(database)?;
        conn.execute_batch(include_str!("fixtures/legacy/sqlite.sql"))?;
        drop(conn);
        assert_eq!(applied_migrations(database), 20, "legacy workspace database fixture");
        Ok(())
    }

    fn remove_database(fixture: &Fixture) -> Result<(), Box<dyn std::error::Error>> {
        let database = &fixture.paths.database;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = database.as_os_str().to_os_string();
            name.push(suffix);
            let path = PathBuf::from(name);
            if fs::symlink_metadata(&path).is_ok() {
                fs::remove_file(path)?;
            }
        }
        assert!(fs::symlink_metadata(database).is_err(), "fixture database removed");
        Ok(())
    }

    fn mac_member(name: &str, new_executable: &[u8], new_plist: &[u8]) -> Vec<u8> {
        if name == MAC_EXE {
            new_executable.to_vec()
        } else if name == "CV.app/Contents/Info.plist" {
            new_plist.to_vec()
        } else {
            format!("new {name}").into_bytes()
        }
    }

    fn write_bundle_files(
        root: &Path,
        new_executable: Option<&[u8]>,
        new_plist: Option<&[u8]>,
        old_plist: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        for name in MAC_FILES {
            let relative = name.strip_prefix("CV.app/").expect("bundle relative path");
            let path = root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mode = if name == MAC_EXE { 0o755 } else { 0o644 };
            let contents = match (new_executable, new_plist) {
                (Some(executable), Some(plist)) => mac_member(name, executable, plist),
                _ if name == MAC_EXE => fs::read(env!("CARGO_BIN_EXE_cv-rust"))?,
                _ if name == "CV.app/Contents/Info.plist" => old_plist.to_vec(),
                _ => format!("old {name}").into_bytes(),
            };
            fs::write(&path, contents)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    }

    fn prepare(fixture: &Fixture) -> Result<Layout, Box<dyn std::error::Error>> {
        let target = Target::current().ok_or("unsupported target")?;
        settings::ensure_installation(&fixture.roots.config)?;
        settings::mark_installation_ready(&fixture.roots.config)?;
        let installation_id = settings::installation_id(&fixture.roots.config)?;
        let parent = fixture.home.join("Applications").join("CV Ünïcode #1 space");
        fs::create_dir_all(&parent)?;
        let binary = PathBuf::from(env!("CARGO_BIN_EXE_cv-rust"));
        let new_bytes = NEW_SCRIPT.to_vec();
        create_snapshot(&fixture.paths.backups.join("update").join(ID).join("database.sqlite"))?;

        if matches!(target, Target::MacArm64 | Target::MacX64) {
            let bundle = parent.join("CV.app");
            let installed_exe = bundle.join("Contents/MacOS/cv-rust");
            let old_plist = b"<plist>old version</plist>".to_vec();
            let new_plist = NEW_PLIST.to_vec();
            write_bundle_files(&bundle, None, None, &old_plist)?;

            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for name in MAC_FILES {
                let mode = if name == MAC_EXE { 0o755 } else { 0o644 };
                zip.start_file(name, zip::write::SimpleFileOptions::default().unix_permissions(mode))?;
                let contents = mac_member(name, &new_bytes, &new_plist);
                zip.write_all(&contents)?;
            }
            let mut asset_bytes = zip.finish()?.into_inner();
            for i in 0..asset_bytes.len().saturating_sub(4) {
                if &asset_bytes[i..i + 4] == b"PK\x01\x02" {
                    asset_bytes[i + 41] &= 0x0f;
                }
            }
            let stage_dir = stage_dir(&installed_exe, target, ID)?;
            fs::create_dir(&stage_dir)?;
            fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700))?;
            fs::write(stage_dir.join("asset"), &asset_bytes)?;
            write_bundle_files(
                &stage_dir.join("CV.app"),
                Some(&new_bytes),
                Some(&new_plist),
                &old_plist,
            )?;

            let stage = Stage {
                id: ID.to_owned(),
                version: "1.10.0".to_owned(),
                asset: target.asset_name().to_owned(),
                sha256: Sha256::digest(&asset_bytes).into(),
            };
            verify_staged(&installed_exe, target, &stage)?;
            let helper = stage_dir.join("helper");
            fs::copy(&binary, &helper)?;
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o755))?;
            Ok(Layout {
                stage,
                installed: installed_exe,
                helper,
                installation_id,
                new_bytes,
            })
        } else {
            let installed = parent.join("CV renamed ünïcode file");
            fs::copy(&binary, &installed)?;
            fs::set_permissions(&installed, fs::Permissions::from_mode(0o755))?;
            let stage_dir = stage_dir(&installed, target, ID)?;
            fs::create_dir(&stage_dir)?;
            fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700))?;
            fs::write(stage_dir.join("asset"), &new_bytes)?;
            fs::set_permissions(stage_dir.join("asset"), fs::Permissions::from_mode(0o755))?;
            let stage = Stage {
                id: ID.to_owned(),
                version: "1.10.0".to_owned(),
                asset: target.asset_name().to_owned(),
                sha256: Sha256::digest(&new_bytes).into(),
            };
            verify_staged(&installed, target, &stage)?;
            let helper = stage_dir.join("helper");
            fs::copy(&binary, &helper)?;
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o755))?;
            Ok(Layout {
                stage,
                installed,
                helper,
                installation_id,
                new_bytes,
            })
        }
    }

    fn write_installing(
        fixture: &Fixture,
        layout: &Layout,
        owner_pid: u32,
        owner_started: u64,
        helper_pid: u32,
        helper_started: u64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let state = serde_json::json!({
            "version": 1,
            "phase": {
                "installing": {
                    "install": {
                        "stage": serde_json::to_value(&layout.stage)?,
                        "executable": &layout.installed,
                        "installation_id": &layout.installation_id,
                        "database": &fixture.paths.database,
                        "backups": &fixture.paths.backups,
                        "owner_pid": owner_pid,
                        "owner_started": owner_started,
                    },
                    "helper_pid": helper_pid,
                    "helper_started": helper_started,
                }
            }
        });
        fs::write(
            fixture.roots.config.join(UPDATES_FILE),
            serde_json::to_vec_pretty(&state)?,
        )?;
        Ok(())
    }

    fn spawn_helper(fixture: &Fixture, path: &Path) -> Result<Child, Box<dyn std::error::Error>> {
        let mut command = helper_command(fixture, path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(command.spawn()?)
    }

    fn send_helper_id(child: &mut Child, id: &str) -> Result<(), Box<dyn std::error::Error>> {
        let mut stdin = child.stdin.take().ok_or("helper stdin unavailable")?;
        stdin.write_all(id.as_bytes())?;
        drop(stdin);
        Ok(())
    }

    fn write_mismatched_installing(fixture: &Fixture) -> Result<(), Box<dyn std::error::Error>> {
        let stage_id = "a".repeat(32);
        let stage = Stage {
            id: stage_id,
            version: "1.10.0".to_owned(),
            asset: Target::current().ok_or("unsupported target")?.asset_name().to_owned(),
            sha256: [0; 32],
        };
        let state = serde_json::json!({
            "version": 1,
            "phase": {
                "installing": {
                    "install": {
                        "stage": serde_json::to_value(&stage)?,
                        "executable": fixture.home.join("CV"),
                        "installation_id": "unbound",
                        "database": &fixture.paths.database,
                        "backups": &fixture.paths.backups,
                        "owner_pid": 1,
                        "owner_started": 1,
                    },
                    "helper_pid": 1,
                    "helper_started": 1,
                }
            }
        });
        fs::write(
            fixture.roots.config.join(UPDATES_FILE),
            serde_json::to_vec_pretty(&state)?,
        )?;
        Ok(())
    }

    #[test]
    fn helper_rejects_unbound_invocation() -> Result<(), Box<dyn std::error::Error>> {
        let _guard = serial_guard();
        let fixture = fixture();
        let binary = Path::new(env!("CARGO_BIN_EXE_cv-rust"));

        let unbound = output_briefly(
            helper_command(&fixture, binary),
            Some(ID.as_bytes()),
            Duration::from_secs(10),
        )?;
        assert!(!unbound.status.success());

        let mut with_args = helper_command(&fixture, binary);
        with_args.arg("serve");
        let with_args = output_briefly(with_args, None, Duration::from_secs(10))?;
        assert!(!with_args.status.success());

        let mut mixed = helper_command(&fixture, binary);
        mixed.env(app::standalone::child::CHILD_MARKER_ENV, "1");
        let mixed = output_briefly(mixed, None, Duration::from_secs(10))?;
        assert!(!mixed.status.success());

        write_mismatched_installing(&fixture)?;
        let invalid = output_briefly(
            helper_command(&fixture, binary),
            Some(b"not-a-valid-id"),
            Duration::from_secs(10),
        )?;
        assert!(!invalid.status.success());

        let mismatched_id = "b".repeat(32);
        let mismatched = output_briefly(
            helper_command(&fixture, binary),
            Some(mismatched_id.as_bytes()),
            Duration::from_secs(10),
        )?;
        assert!(!mismatched.status.success());
        assert_eq!(updates::load_state(&fixture.roots.config).version, 1);
        Ok(())
    }

    #[test]
    fn helper_waits_for_owner_exit() -> Result<(), Box<dyn std::error::Error>> {
        let _guard = serial_guard();
        let fixture = fixture();
        let layout = prepare(&fixture)?;
        let old_bytes = fs::read(&layout.installed)?;

        let mut owner = KillOnDrop(
            Command::new("/bin/sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let owner_pid = owner.0.id();
        let owner_started = started(owner_pid);

        let mut helper = KillOnDrop(spawn_helper(&fixture, &layout.helper)?);
        let helper_started = started(helper.0.id());
        write_installing(
            &fixture,
            &layout,
            owner_pid,
            owner_started,
            helper.0.id(),
            helper_started,
        )?;
        send_helper_id(&mut helper.0, &layout.stage.id)?;

        let observe_until = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < observe_until {
            if let Some(status) = helper.0.try_wait()? {
                panic!("helper exited before owner exit: {status}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let bytes_while_owner_alive = fs::read(&layout.installed)?;
        assert_eq!(bytes_while_owner_alive, old_bytes);

        let mut competing = KillOnDrop(
            Command::new(env!("CARGO_BIN_EXE_cv-rust"))
                .arg("--login-startup")
                .current_dir(&fixture.home)
                .env_clear()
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
                .spawn()?,
        );
        let competing_status = wait_for_exit(&mut competing.0, Duration::from_secs(5))?;
        let competing_status = match competing_status {
            Some(status) => status,
            None => {
                let _ = competing.0.kill();
                let _ = competing.0.wait();
                panic!("competing ordinary launch must exit via AlreadyRunning");
            }
        };
        assert!(
            competing_status.success(),
            "competing ordinary launch follows existing AlreadyRunning path; log:\n{}",
            supervisor_log(&fixture)
        );
        let competing_boot_migrations = applied_migrations(&fixture.paths.database);
        assert_eq!(competing_boot_migrations, 0);

        create_legacy_database(&fixture)?;
        let state_before = updates::load_state(&fixture.roots.config);
        assert!(generation_names(&fixture.roots.config).is_empty());
        let mut unmatched_command = Command::new(env!("CARGO_BIN_EXE_cv-rust"));
        configure_env(&fixture, &mut unmatched_command);
        unmatched_command
            .arg("--login-startup")
            .env("CV_UPDATE_ATTEMPT", "c".repeat(32))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut unmatched = KillOnDrop(unmatched_command.spawn()?);
        let unmatched_status = wait_for_exit(&mut unmatched.0, Duration::from_secs(5))?;
        let unmatched_status = match unmatched_status {
            Some(status) => status,
            None => {
                let _ = unmatched.0.kill();
                let _ = unmatched.0.wait();
                panic!("unmatched CV_UPDATE_ATTEMPT must be rejected before boot");
            }
        };
        assert!(!unmatched_status.success(), "unmatched update attempt rejected");
        assert_eq!(
            applied_migrations(&fixture.paths.database),
            20,
            "guard rejects before workspace migrations would advance the legacy database"
        );
        assert!(
            generation_names(&fixture.roots.config).is_empty(),
            "guard rejects before generation publication"
        );
        assert!(
            !fixture.roots.config.join("active-generation").exists(),
            "guard rejects before active generation publication"
        );
        assert!(
            !fixture
                .roots
                .config
                .join(app::standalone::database::RECOVERY_FILE)
                .exists(),
            "guard rejects before migration recovery state"
        );
        assert!(
            fs::read_dir(&fixture.paths.backups)?
                .filter_map(Result::ok)
                .all(|entry| entry.file_name() == "update"),
            "guard rejects before creating a migration snapshot"
        );
        assert_eq!(
            updates::load_state(&fixture.roots.config),
            state_before,
            "guard rejection leaves Installing state unchanged"
        );
        assert!(helper.0.try_wait()?.is_none(), "helper is still waiting for the owner");
        remove_database(&fixture)?;

        let helper_status = {
            let lock_file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(fixture.roots.config.join("supervisor.lock"))?;
            lock_file.lock()?;
            owner.0.kill().expect("stop owner process");
            owner.0.wait()?;
            wait_for_exit(&mut helper.0, Duration::from_secs(10))?
        };
        let helper_status = match helper_status {
            Some(status) => status,
            None => {
                let _ = helper.0.kill();
                let _ = helper.0.wait();
                panic!("helper must abort when the account lock is occupied");
            }
        };
        assert!(!helper_status.success(), "occupied account lock aborts helper");
        let bytes_after_rejected_swap = fs::read(&layout.installed)?;
        assert_eq!(bytes_after_rejected_swap, old_bytes);

        let mut retry = KillOnDrop(spawn_helper(&fixture, &layout.helper)?);
        let retry_started = started(retry.0.id());
        write_installing(&fixture, &layout, owner_pid, owner_started, retry.0.id(), retry_started)?;
        send_helper_id(&mut retry.0, &layout.stage.id)?;
        let retry_status = match wait_for_exit(&mut retry.0, Duration::from_secs(20))? {
            Some(status) => status,
            None => {
                let _ = retry.0.kill();
                let _ = retry.0.wait();
                panic!("helper retry must finish");
            }
        };
        assert!(
            !retry_status.success(),
            "helper reports boot failure when the replacement exits before Installed; log:\n{}",
            supervisor_log(&fixture)
        );
        assert_eq!(std::fs::read(&layout.installed)?, layout.new_bytes);
        assert!(
            fixture
                .paths
                .backups
                .join("update")
                .join(ID)
                .join("database.sqlite")
                .is_file(),
            "failed boot keeps the recovery snapshot"
        );
        let failed_log = supervisor_log(&fixture);
        assert!(
            failed_log.contains("Update could not be completed."),
            "failed helper reports native failure copy: {failed_log}"
        );
        assert!(
            failed_log.contains(&fixture.paths.backups.join("update").join(ID).display().to_string()),
            "failed helper reports recovery folder path: {failed_log}"
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            std::fs::read(layout.installed.parent().unwrap().parent().unwrap().join("Info.plist"))?,
            NEW_PLIST
        );

        let mut orphan_command = Command::new(env!("CARGO_BIN_EXE_cv-rust"));
        configure_env(&fixture, &mut orphan_command);
        orphan_command
            .arg("--login-startup")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut orphan = KillOnDrop(orphan_command.spawn()?);
        let orphan_status = match wait_for_exit(&mut orphan.0, Duration::from_secs(10))? {
            Some(status) => status,
            None => {
                let _ = orphan.0.kill();
                let _ = orphan.0.wait();
                panic!("ordinary launch with orphaned Installing state must fail closed or finish boot");
            }
        };
        assert!(!orphan_status.success(), "fixture has no live database to boot");
        assert_eq!(
            updates::load_state(&fixture.roots.config).phase,
            updates::Phase::Failed(updates::Failure::Install)
        );
        let recovery_location = fixture.paths.backups.join("update").join(ID);
        assert!(
            recovery_location.join("database.sqlite").is_file(),
            "recovery snapshot retained"
        );
        let log = supervisor_log(&fixture);
        assert!(
            log.contains(&recovery_location.display().to_string()),
            "orphan guard reports recovery location in log: {log}"
        );
        assert_eq!(std::fs::read(&layout.installed)?, layout.new_bytes);
        Ok(())
    }

    fn current_version() -> String {
        env!("CARGO_PKG_VERSION").to_owned()
    }

    fn spawn_update_attempt(
        fixture: &Fixture,
        executable: &Path,
        id: &str,
    ) -> Result<KillOnDrop, Box<dyn std::error::Error>> {
        let mut command = Command::new(executable);
        configure_env(fixture, &mut command);
        command
            .arg("--login-startup")
            .env("CV_UPDATE_ATTEMPT", id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(KillOnDrop(command.spawn()?))
    }

    fn wait_update_attempt_failure(
        fixture: &Fixture,
        mut child: KillOnDrop,
        label: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match wait_for_exit(&mut child.0, Duration::from_secs(15))? {
            Some(status) => assert!(
                !status.success(),
                "{label} must fail closed; log:\n{}",
                supervisor_log(fixture)
            ),
            None => {
                let _ = child.0.kill();
                let _ = child.0.wait();
                panic!("{label} did not exit; log:\n{}", supervisor_log(fixture));
            }
        }
        Ok(())
    }

    fn mutate_install_field(
        fixture: &Fixture,
        field: &str,
        value: serde_json::Value,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let path = fixture.roots.config.join(UPDATES_FILE);
        let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        state["phase"]["installing"]["install"][field] = value;
        fs::write(path, serde_json::to_vec_pretty(&state)?)?;
        Ok(())
    }

    fn write_update_boot_state(
        fixture: &Fixture,
        installed: &Path,
        stage_id: &str,
        version: &str,
    ) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
        let target = Target::current().ok_or("unsupported target")?;
        let stage = Stage {
            id: stage_id.to_owned(),
            version: version.to_owned(),
            asset: target.asset_name().to_owned(),
            sha256: [0; 32],
        };
        let stage_dir = stage_dir(installed, target, stage_id)?;
        fs::create_dir_all(&stage_dir)?;
        fs::set_permissions(&stage_dir, fs::Permissions::from_mode(0o700))?;
        if matches!(target, Target::MacArm64 | Target::MacX64) {
            let bundle = stage_dir.join("CV.app");
            fs::create_dir_all(bundle.join("Contents/MacOS"))?;
            fs::create_dir_all(bundle.join("Contents/Resources"))?;
            fs::write(bundle.join("Contents/MacOS/cv-rust"), b"old executable")?;
            fs::write(bundle.join("Contents/Info.plist"), b"<plist>old</plist>")?;
            fs::write(bundle.join("Contents/Resources/LICENSE.md"), b"old license")?;
        }
        fs::write(stage_dir.join("asset"), b"staged asset")?;
        fs::write(stage_dir.join("helper"), b"staged helper")?;

        let recovery_dir = fixture.paths.backups.join("update").join(stage_id);
        let profiles = recovery_dir.join("profiles");
        fs::create_dir_all(&profiles)?;
        let snapshot = recovery_dir.join("database.sqlite");
        database::snapshot(&fixture.paths.database, &snapshot)?;
        fs::write(
            profiles.join("profile-1.json"),
            br#"{"format":"cv.profile","version":1,"profile":{"profile_name":"Recovered"}}"#,
        )?;
        fs::write(
            fixture.paths.backups.join(database::RECOVERY_FILE),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "state": "complete",
                "old_version": "0.1.2",
                "database": fixture.paths.database.to_string_lossy(),
                "snapshot": snapshot.to_string_lossy(),
            }))?,
        )?;

        let installation_id = settings::installation_id(&fixture.roots.config)?;
        let state = serde_json::json!({
            "version": 1,
            "notice": {
                "version": version,
                "notes_url": format!("https://github.com/owner/cv/releases/tag/v{version}"),
                "download_url": format!(
                    "https://github.com/owner/cv/releases/download/v{version}/{}",
                    target.asset_name()
                ),
            },
            "last_attempt": 1,
            "phase": {
                "installing": {
                    "install": {
                        "stage": serde_json::to_value(&stage)?,
                        "executable": installed,
                        "installation_id": installation_id,
                        "database": &fixture.paths.database,
                        "backups": &fixture.paths.backups,
                        "owner_pid": 1,
                        "owner_started": 1,
                    },
                    "helper_pid": 4_000_000_000u64,
                    "helper_started": 1u64,
                }
            }
        });
        fs::write(
            fixture.roots.config.join(UPDATES_FILE),
            serde_json::to_vec_pretty(&state)?,
        )?;
        Ok((stage_dir, recovery_dir))
    }

    #[test]
    fn wrong_boot_keeps_recovery() -> Result<(), Box<dyn std::error::Error>> {
        let _guard = serial_guard();
        let wrong_fixture = fixture();
        let mut layout = prepare(&wrong_fixture)?;
        create_legacy_database(&wrong_fixture)?;
        let target = Target::current().ok_or("unsupported target")?;
        let wrong_stage_dir = stage_dir(&layout.installed, target, &layout.stage.id)?;
        let recovery_dir = wrong_fixture.paths.backups.join("update").join(&layout.stage.id);
        let expected_version = current_version();

        let mismatch_cases = [
            ("version", "9.9.9".to_owned()),
            (
                "database",
                wrong_fixture.paths.data.join("different.sqlite").display().to_string(),
            ),
            (
                "backups",
                wrong_fixture.paths.data.join("different-backups").display().to_string(),
            ),
            ("installation_id", "unbound-installation".to_owned()),
            ("executable", wrong_fixture.home.join("Other CV").display().to_string()),
        ];
        for (field, value) in mismatch_cases {
            layout.stage.version = if field == "version" {
                value.clone()
            } else {
                expected_version.clone()
            };
            write_installing(&wrong_fixture, &layout, 1, 1, 4_000_000_000, 1)?;
            if field != "version" {
                mutate_install_field(&wrong_fixture, field, serde_json::Value::String(value))?;
            }
            let child = spawn_update_attempt(&wrong_fixture, &layout.installed, &layout.stage.id)?;
            wait_update_attempt_failure(&wrong_fixture, child, &format!("wrong {field} boot"))?;
            assert_eq!(
                applied_migrations(&wrong_fixture.paths.database),
                20,
                "wrong {field} boot is rejected before workspace initialization"
            );
            let state = updates::load_state(&wrong_fixture.roots.config);
            assert!(
                matches!(state.phase, updates::Phase::Installing { .. }),
                "wrong {field} boot leaves Installing and recovery untouched: {state:?}"
            );
            assert!(
                wrong_stage_dir.join("asset").is_file() && recovery_dir.join("database.sqlite").is_file(),
                "wrong {field} boot keeps recovery files and staged replacement for manual recovery"
            );
            assert!(
                !matches!(
                    updates::load_state(&wrong_fixture.roots.config).phase,
                    updates::Phase::Installed { .. }
                ),
                "wrong {field} boot never confirms installation"
            );
            assert!(
                generation_names(&wrong_fixture.roots.config).is_empty(),
                "wrong {field} boot rejects before generation publication"
            );
        }

        // A failed migration after handoff initialization keeps recovery too.
        let migration_fixture = fixture();
        let mut migration_layout = prepare(&migration_fixture)?;
        create_legacy_database(&migration_fixture)?;
        let conflict = rusqlite::Connection::open(&migration_fixture.paths.database)?;
        conflict.execute_batch("CREATE TABLE local_workspaces (conflict TEXT);")?;
        drop(conflict);
        migration_layout.stage.version = expected_version.clone();
        write_installing(&migration_fixture, &migration_layout, 1, 1, 134, 1)?;
        let migration_stage_dir = stage_dir(&migration_layout.installed, target, &migration_layout.stage.id)?;
        let migration_recovery_dir = migration_fixture
            .paths
            .backups
            .join("update")
            .join(&migration_layout.stage.id);
        let child = spawn_update_attempt(
            &migration_fixture,
            &migration_layout.installed,
            &migration_layout.stage.id,
        )?;
        wait_update_attempt_failure(&migration_fixture, child, "failed migration boot")?;
        let migration_state = updates::load_state(&migration_fixture.roots.config);
        assert!(
            matches!(migration_state.phase, updates::Phase::Installing { .. }),
            "failed migration keeps Installing instead of confirming success: {migration_state:?}"
        );
        assert!(
            applied_migrations(&migration_fixture.paths.database) < database::embedded_migrations().len(),
            "conflicting migration stopped before the workspace upgrade completed"
        );
        assert!(migration_stage_dir.join("asset").is_file());
        assert!(migration_recovery_dir.join("database.sqlite").is_file());
        assert!(
            !matches!(migration_state.phase, updates::Phase::Installed { .. }),
            "failed migration never confirms installation"
        );

        // Readiness/start failure after valid initialization keeps recovery too.
        let ready_fixture = fixture();
        let mut ready_layout = prepare(&ready_fixture)?;
        create_legacy_database(&ready_fixture)?;
        ready_layout.stage.version = expected_version;
        write_installing(&ready_fixture, &ready_layout, 1, 1, 133, 1)?;
        let settings_path = ready_fixture.roots.config.join("settings.json");
        let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&settings_path)?)?;
        settings["ports"] = serde_json::to_value(&ready_fixture.ports)?;
        settings["port_fallback"] = serde_json::Value::Bool(false);
        fs::write(&settings_path, serde_json::to_vec_pretty(&settings)?)?;
        let _http = TcpListener::bind(("127.0.0.1", ready_fixture.ports.http))?;
        let _reverb = TcpListener::bind(("127.0.0.1", ready_fixture.ports.reverb))?;
        let ready_stage_dir = stage_dir(&ready_layout.installed, target, &ready_layout.stage.id)?;
        let ready_recovery_dir = ready_fixture.paths.backups.join("update").join(&ready_layout.stage.id);
        let child = spawn_update_attempt(&ready_fixture, &ready_layout.installed, &ready_layout.stage.id)?;
        wait_update_attempt_failure(&ready_fixture, child, "failed readiness boot")?;
        let state = updates::load_state(&ready_fixture.roots.config);
        assert!(
            matches!(state.phase, updates::Phase::Installing { .. }),
            "failed readiness boot keeps Installing instead of confirming success: {state:?}"
        );
        assert!(ready_stage_dir.join("asset").is_file());
        assert!(ready_recovery_dir.join("database.sqlite").is_file());
        assert!(
            !matches!(state.phase, updates::Phase::Installed { .. }),
            "failed startup never confirms installation"
        );
        Ok(())
    }

    fn spawn_update_boot(
        fixture: &Fixture,
        installed: &Path,
        id: &str,
        expected_version: &str,
        stage_dir: &Path,
        recovery_dir: &Path,
    ) -> Result<KillOnDrop, Box<dyn std::error::Error>> {
        let mut child = spawn_update_attempt(fixture, installed, id)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let phase = updates::load_state(&fixture.roots.config).phase;
            let installed_matches = matches!(
                &phase,
                updates::Phase::Installed { id: current, version } if current == id && version == expected_version
            );
            if installed_matches && connects(fixture.ports.http) {
                return Ok(child);
            }
            if let Some(status) = child.0.try_wait()? {
                panic!(
                    "update boot exited before confirmation ({status}); log:\n{}",
                    supervisor_log(fixture)
                );
            }
            if Instant::now() >= deadline {
                panic!(
                    "update boot did not confirm {stage_dir:?} {recovery_dir:?}; log:\n{}",
                    supervisor_log(fixture)
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn quit_update_boot(fixture: &Fixture, mut child: KillOnDrop) -> Result<(), Box<dyn std::error::Error>> {
        Control::new(fixture.roots.config.clone()).send(Action::Quit)?;
        match wait_for_exit(&mut child.0, Duration::from_secs(20))? {
            Some(status) => assert!(
                status.success(),
                "updated supervisor exits cleanly; log:\n{}",
                supervisor_log(fixture)
            ),
            None => {
                let _ = child.0.kill();
                let _ = child.0.wait();
                panic!("updated supervisor did not exit after Quit");
            }
        }
        Ok(())
    }

    #[test]
    fn two_updates_clean_only_their_files() -> Result<(), Box<dyn std::error::Error>> {
        let _guard = serial_guard();
        let fixture = fixture();
        let mut baseline = spawn_supervisor(&fixture);
        wait_serving(&fixture);
        baseline.quit_via_control(&fixture);

        let target = Target::current().ok_or("unsupported target")?;
        let installed = if matches!(target, Target::MacArm64 | Target::MacX64) {
            let bundle = fixture.home.join("Applications/CV.app");
            fs::create_dir_all(bundle.join("Contents/MacOS"))?;
            fs::create_dir_all(bundle.join("Contents/Resources"))?;
            for relative in MAC_FILES {
                let path = fixture.home.join("Applications").join(relative);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mode = if relative == MAC_EXE { 0o755 } else { 0o644 };
                if relative == MAC_EXE {
                    fs::copy(env!("CARGO_BIN_EXE_cv-rust"), &path)?;
                } else {
                    fs::write(&path, format!("old {relative}"))?;
                }
                fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
            }
            bundle.join("Contents/MacOS/cv-rust")
        } else {
            let parent = fixture.home.join("Applications");
            fs::create_dir_all(&parent)?;
            let installed = parent.join("CV");
            fs::copy(env!("CARGO_BIN_EXE_cv-rust"), &installed)?;
            fs::set_permissions(&installed, fs::Permissions::from_mode(0o755))?;
            installed
        };

        let manual_backup = fixture.paths.backups.join("manual-backup.sqlite");
        let manual_json = fixture.paths.backups.join("manual-export.json");
        let sentinel = fixture.home.join("sentinel.txt");
        let linked = fixture.paths.backups.join("linked-manual");
        fs::write(&manual_backup, b"manual backup")?;
        fs::write(&manual_json, b"manual json")?;
        fs::write(&sentinel, b"precious sentinel")?;
        std::os::unix::fs::symlink(&sentinel, &linked)?;

        let expected_version = current_version();
        let mut completed_paths = Vec::new();
        for stage_id in ["a".repeat(32), "b".repeat(32)] {
            let (stage_dir, recovery_dir) =
                write_update_boot_state(&fixture, &installed, &stage_id, &expected_version)?;
            let child = spawn_update_boot(
                &fixture,
                &installed,
                &stage_id,
                &expected_version,
                &stage_dir,
                &recovery_dir,
            )?;
            quit_update_boot(&fixture, child)?;
            let state = updates::load_state(&fixture.roots.config);
            let running_version = match &state.phase {
                updates::Phase::Installed { id, version } if id == &stage_id => version.clone(),
                other => panic!("expected confirmed Installed phase, got {other:?}"),
            };
            assert_eq!(running_version, expected_version);
            assert_eq!(state.cleanup, None);
            assert_eq!(database::recorded_snapshot(&fixture.paths)?, None);
            assert!(!stage_dir.exists() && !recovery_dir.exists());
            completed_paths.push((stage_dir, recovery_dir));
        }
        assert!(
            completed_paths
                .iter()
                .all(|(stage, recovery)| !stage.exists() && !recovery.exists()),
            "both completed attempts are cleaned"
        );
        assert!(!fixture.paths.backups.join("update").exists());
        assert!(manual_backup.is_file() && manual_json.is_file() && sentinel.is_file());
        assert_eq!(fs::read(&sentinel)?, b"precious sentinel");
        assert!(fs::symlink_metadata(&linked)?.file_type().is_symlink());
        Ok(())
    }

    fn copy_install_tree(source: &Path, destination: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let metadata = fs::symlink_metadata(source)?;
        if metadata.is_dir() {
            fs::create_dir_all(destination)?;
            fs::set_permissions(destination, fs::Permissions::from_mode(metadata.permissions().mode()))?;
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                copy_install_tree(&entry.path(), &destination.join(entry.file_name()))?;
            }
        } else if metadata.is_file() {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(source, destination)?;
            fs::set_permissions(destination, fs::Permissions::from_mode(metadata.permissions().mode()))?;
        } else {
            return Err(format!("install unit contains unsupported entry {}", source.display()).into());
        }
        Ok(())
    }

    fn copy_install_unit(
        source_exe: &Path,
        target: Target,
        applications: &Path,
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let source_unit = app::standalone::update_download::install_unit(source_exe, target)
            .map_err(|_| "CV_TEST_OLD_EXE is not an installation for this target")?;
        if matches!(target, Target::MacArm64 | Target::MacX64) {
            let bundle = applications.join("CV.app");
            copy_install_tree(&source_unit, &bundle)?;
            Ok(bundle.join("Contents/MacOS/cv-rust"))
        } else {
            let installed = applications.join("CV");
            fs::copy(&source_unit, &installed)?;
            fs::set_permissions(&installed, fs::Permissions::from_mode(0o755))?;
            Ok(installed)
        }
    }

    fn rehearsal_db(fixture: &Fixture) -> Result<rusqlite::Connection, Box<dyn std::error::Error>> {
        let conn = rusqlite::Connection::open(&fixture.paths.database)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(conn)
    }

    fn stage_packaged_release(
        installed: &Path,
        slug: &str,
        target: Target,
        version: &str,
        id: &str,
        asset: &[u8],
    ) -> Result<Stage, Box<dyn std::error::Error>> {
        let asset_name = target.asset_name().to_owned();
        let base = format!("https://github.com/{slug}/releases/download/v{version}");
        let sums = format!("{:x}  {asset_name}\n", Sha256::digest(asset));
        let body = asset.to_vec();
        let installed = installed.to_path_buf();
        let slug = slug.to_owned();
        let version = version.to_owned();
        let id = id.to_owned();
        let app = app::testing::unseeded().create();
        let prepared = laravel::testing::__run(app.scope(async move || {
            let http = client::fake()
                .with(&format!("{base}/SHA256SUMS"), sums)
                .with(&format!("{base}/{asset_name}"), client::response().body(body))
                .prevent_stray_requests();
            let result =
                app::standalone::update_download::prepare(&installed, &slug, target, &version, &id, |_, _| Ok(()))
                    .await;
            if result.is_ok() {
                http.assert_sent_count(2);
            }
            result
        }));
        Ok(prepared?)
    }

    fn seed_ready_update(
        fixture: &Fixture,
        slug: &str,
        version: &str,
        stage: &Stage,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let target = Target::current().ok_or("unsupported update target")?;
        let state = updates::UpdateState {
            version: 1,
            last_attempt: Some(updates::now_secs()),
            notice: Some(updates::UpdateNotice {
                version: version.to_owned(),
                notes_url: format!("https://github.com/{slug}/releases/tag/v{version}"),
                download_url: format!(
                    "https://github.com/{slug}/releases/download/v{version}/{}",
                    target.asset_name()
                ),
            }),
            phase: updates::Phase::Ready(stage.clone()),
            ..Default::default()
        };
        updates::save_state(&fixture.roots.config, &state)?;
        Ok(())
    }

    fn parse_imported_profile(bytes: Vec<u8>) -> Result<cv_import::ProfileDraft, cv_import::ImportError> {
        let app = app::testing::unseeded().create();
        laravel::testing::__run(app.scope(async move || cv_import::parse_profile(&bytes).await))
    }

    fn generation_owner(config: &Path, generation: &str) -> Result<(u32, u64), Box<dyn std::error::Error>> {
        let marker: serde_json::Value = serde_json::from_slice(&fs::read(
            generations_dir(config).join(generation).join("generation.json"),
        )?)?;
        let pid = marker["owner_pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid != 0)
            .ok_or("generation owner pid is missing")?;
        let started = marker["owner_started"]
            .as_u64()
            .filter(|started| *started != 0)
            .ok_or("generation owner start time is missing")?;
        Ok((pid, started))
    }

    fn process_started_now(pid: u32) -> Option<u64> {
        let system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
        )
        .ok()?;
        let started = system.process(sysinfo::Pid::from(pid as usize))?.start_time();
        (started != 0).then_some(started)
    }

    fn process_matches(pid: u32, started: u64) -> bool {
        started != 0 && process_started_now(pid) == Some(started)
    }

    fn wait_process_gone(pid: u32, started: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if !process_matches(pid, started) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn kill_process(pid: u32, started: u64) {
        if !process_matches(pid, started) {
            return;
        }
        // SAFETY: only the process just confirmed to match this test's
        // recorded pid and start time is signalled.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }

    fn installing_helper(config: &Path) -> Option<(u32, u64)> {
        match updates::load_state(config).phase {
            updates::Phase::Installing {
                helper_pid,
                helper_started,
                ..
            } => Some((helper_pid, helper_started)),
            _ => None,
        }
    }

    struct OwnerGuard {
        config: PathBuf,
        generation: String,
        pid: u32,
        started: u64,
        armed: bool,
    }

    impl OwnerGuard {
        fn new(config: &Path, generation: &str, pid: u32, started: u64) -> Self {
            Self {
                config: config.to_path_buf(),
                generation: generation.to_owned(),
                pid,
                started,
                armed: true,
            }
        }

        fn pid(&self) -> u32 {
            self.pid
        }

        fn started(&self) -> u64 {
            self.started
        }

        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for OwnerGuard {
        fn drop(&mut self) {
            if !self.armed || !process_matches(self.pid, self.started) {
                return;
            }
            let active = fs::read_to_string(self.config.join("active-generation"))
                .ok()
                .map(|text| text.trim().to_owned());
            if active.as_deref() == Some(self.generation.as_str()) {
                let _ = Control::new(self.config.clone()).send(Action::ForceQuit);
            }
            if wait_process_gone(self.pid, self.started, Duration::from_secs(10)) {
                return;
            }
            kill_process(self.pid, self.started);
            let _ = wait_process_gone(self.pid, self.started, Duration::from_secs(5));
        }
    }

    struct HelperGuard {
        pid: u32,
        started: u64,
        armed: bool,
    }

    impl HelperGuard {
        fn new(pid: u32, started: u64) -> Self {
            Self {
                pid,
                started,
                armed: true,
            }
        }

        fn pid(&self) -> u32 {
            self.pid
        }

        fn started(&self) -> u64 {
            self.started
        }

        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for HelperGuard {
        fn drop(&mut self) {
            if !self.armed || !process_matches(self.pid, self.started) {
                return;
            }
            kill_process(self.pid, self.started);
            let _ = wait_process_gone(self.pid, self.started, Duration::from_secs(5));
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires two locally packaged CV builds"]
    fn update_release_rehearsal_preserves_saved_profiles() -> Result<(), Box<dyn std::error::Error>> {
        let old_exe = PathBuf::from(std::env::var_os("CV_TEST_OLD_EXE").ok_or("CV_TEST_OLD_EXE is required")?);
        let next_asset = PathBuf::from(std::env::var_os("CV_TEST_NEXT_ASSET").ok_or("CV_TEST_NEXT_ASSET is required")?);
        let next_version = std::env::var("CV_TEST_NEXT_VERSION").map_err(|_| "CV_TEST_NEXT_VERSION is required")?;
        let target = Target::current().ok_or("unsupported update target")?;
        let next_key = updates::release_key(&next_version).ok_or("CV_TEST_NEXT_VERSION must be stable semver")?;
        let parsed_next = semver::Version::parse(&next_version)?;
        let wrong_version = format!("{}.0.0", parsed_next.major + 1);
        let next_bytes = fs::read(&next_asset)?;
        assert!(!next_bytes.is_empty(), "next packaged asset is empty");
        let slug = updates::compiled_repository().unwrap_or_else(|| "owner/cv".to_owned());

        let _guard = serial_guard();
        let fixture = fixture();
        let applications = fixture.home.join("Applications");
        fs::create_dir_all(&applications)?;
        let installed = copy_install_unit(&old_exe, target, &applications)?;

        // Stage and seed Ready before launching: the fixture enables update
        // checks, so no supervisor may run before Ready plus a recent
        // last_attempt blocks background GitHub requests.
        let success_id = "1".repeat(32);
        let stage = stage_packaged_release(&installed, &slug, target, &next_version, &success_id, &next_bytes)?;
        assert_eq!(stage.version, next_version);
        assert_eq!(stage.asset, target.asset_name());
        assert_eq!(stage.sha256, <[u8; 32]>::from(Sha256::digest(&next_bytes)));
        seed_ready_update(&fixture, &slug, &next_version, &stage)?;

        let mut old = launch(&fixture, &installed);
        wait_serving(&fixture);
        let old_generation = active_generation(&fixture.roots.config);

        let profile_id = {
            let conn = rehearsal_db(&fixture)?;
            conn.execute(
                "INSERT INTO cvs (cv_type, profile_name, full_name, role, location, linkedin_url, github_url, summary, work_history, skills, projects, education, certificates, status, created_at, updated_at) VALUES ('full_stack_developer', 'Rehearsal profile', 'Rehearsal User', 'Developer', 'Remote', '', '', 'Before update', '[]', '[]', '[]', '[]', '[]', 1, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
                [],
            )?;
            conn.last_insert_rowid() as u64
        };
        let manual_backup = fixture.paths.backups.join("manual-backup.sqlite");
        database::snapshot(&fixture.paths.database, &manual_backup)?;
        let manual_backup_bytes = fs::read(&manual_backup)?;

        let edit = rehearsal_db(&fixture)?;
        edit.execute(
            "UPDATE cvs SET summary = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params!["Saved while waiting", "2026-01-02 00:00:00", profile_id as i64],
        )?;
        drop(edit);

        Control::new(fixture.roots.config.clone()).send(Action::InstallUpdate(next_key))?;
        assert!(
            poll_until(|| old.exited()),
            "old supervisor exits for update helper; log:\n{}",
            supervisor_log(&fixture)
        );
        assert!(
            old.exit_success(),
            "old supervisor exits cleanly after handoff; log:\n{}",
            supervisor_log(&fixture)
        );
        let successful_recovery = fixture.paths.backups.join("update").join(&success_id);
        let mut updated_owner: Option<OwnerGuard> = None;
        assert!(
            poll_until(|| {
                let active = fs::read_to_string(fixture.roots.config.join("active-generation"))
                    .ok()
                    .map(|text| text.trim().to_owned());
                if updated_owner.is_none()
                    && let Some(generation) = active
                        .as_deref()
                        .filter(|generation| *generation != old_generation.as_str())
                    && let Ok((pid, started)) = generation_owner(&fixture.roots.config, generation)
                {
                    updated_owner = Some(OwnerGuard::new(&fixture.roots.config, generation, pid, started));
                }
                active.is_some_and(|generation| generation != old_generation) && status_text(&fixture).is_some() && {
                    let state = updates::load_state(&fixture.roots.config);
                    matches!(
                        &state.phase,
                        updates::Phase::Installed { id, version }
                            if id == &success_id && version == &next_version
                    ) && state.cleanup.is_none()
                }
            }),
            "updated generation reaches readiness and confirms cleanup; state: {:?}; log:\n{}",
            updates::load_state(&fixture.roots.config),
            supervisor_log(&fixture)
        );
        let mut updated_owner = updated_owner.ok_or("updated generation owner marker was not observed")?;
        let (http, reverb) = wait_serving(&fixture);
        let new_generation = active_generation(&fixture.roots.config);
        assert_ne!(new_generation, old_generation);
        assert!(manual_backup.is_file());
        assert_eq!(fs::read(&manual_backup)?, manual_backup_bytes);
        assert!(
            !successful_recovery.exists(),
            "successful update removes its recovery files"
        );

        let new_owner = updated_owner.pid();
        let new_owner_started = updated_owner.started();
        Control::new(fixture.roots.config.clone()).send(Action::Quit)?;
        assert!(
            poll_until(|| {
                !process_matches(new_owner, new_owner_started)
                    && !connects(http)
                    && !connects(reverb)
                    && !fixture.roots.config.join("active-generation").exists()
            }),
            "updated supervisor exits cleanly after Quit; log:\n{}",
            supervisor_log(&fixture)
        );
        updated_owner.disarm();
        drop(updated_owner);

        // Stage and seed the wrong-version attempt before relaunching the
        // updated build so its background poll also starts blocked by Ready.
        let wrong_id = "2".repeat(32);
        let wrong_key = updates::release_key(&wrong_version).ok_or("wrong version must be stable semver")?;
        let wrong_stage = stage_packaged_release(&installed, &slug, target, &wrong_version, &wrong_id, &next_bytes)?;
        assert_eq!(wrong_stage.version, wrong_version);
        seed_ready_update(&fixture, &slug, &wrong_version, &wrong_stage)?;

        let mut reopened = launch(&fixture, &installed);
        wait_serving(&fixture);
        let reopened_profiles = {
            let conn = rehearsal_db(&fixture)?;
            app::standalone::backup::read_profiles(&conn)?
        };
        let reopened_profile = reopened_profiles
            .into_iter()
            .find(|record| record.id == profile_id)
            .map(|record| record.profile)
            .ok_or("saved profile survives the update")?;
        assert_eq!(reopened_profile.summary, "Saved while waiting");
        assert!(manual_backup.is_file());

        let edit = rehearsal_db(&fixture)?;
        edit.execute(
            "UPDATE cvs SET summary = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params!["Saved before failed update", "2026-01-03 00:00:00", profile_id as i64],
        )?;
        drop(edit);

        Control::new(fixture.roots.config.clone()).send(Action::InstallUpdate(wrong_key))?;
        let mut helper_guard: Option<HelperGuard> = None;
        assert!(
            poll_until(|| {
                if helper_guard.is_none()
                    && let Some((helper_pid, helper_started)) = installing_helper(&fixture.roots.config)
                {
                    helper_guard = Some(HelperGuard::new(helper_pid, helper_started));
                }
                reopened.exited()
            }),
            "reopened supervisor exits for wrong-version update helper; log:\n{}",
            supervisor_log(&fixture)
        );
        assert!(
            reopened.exit_success(),
            "reopened supervisor hands off cleanly; log:\n{}",
            supervisor_log(&fixture)
        );
        let mut helper_guard = helper_guard.ok_or("wrong-version helper was not observed")?;
        let (helper_pid, helper_started) = match updates::load_state(&fixture.roots.config).phase {
            updates::Phase::Installing {
                helper_pid,
                helper_started,
                ..
            } => {
                assert_eq!(
                    helper_pid,
                    helper_guard.pid(),
                    "wrong-version helper state matches observed process"
                );
                assert_eq!(
                    helper_started,
                    helper_guard.started(),
                    "wrong-version helper identity matches state"
                );
                (helper_pid, helper_started)
            }
            other => panic!("wrong-version handoff stays Installing, got {other:?}"),
        };
        let failed_recovery = fixture.paths.backups.join("update").join(&wrong_id);
        let failure_log = format!("Recovery folder: {}", failed_recovery.display());
        assert!(
            poll_until(|| {
                supervisor_log(&fixture).contains(&failure_log) && !process_matches(helper_pid, helper_started)
            }),
            "wrong expected version reports failed startup and keeps recovery; log:\n{}",
            supervisor_log(&fixture)
        );
        helper_guard.disarm();
        drop(helper_guard);
        assert!(manual_backup.is_file());
        assert!(
            !successful_recovery.exists(),
            "earlier successful attempt stays cleaned"
        );
        assert!(failed_recovery.join("database.sqlite").is_file());
        let recovery_json_path = failed_recovery
            .join("profiles")
            .join(format!("profile-{profile_id}.json"));
        let recovery_json = fs::read(&recovery_json_path)?;
        let recovered_profile = parse_imported_profile(recovery_json)?;
        assert_eq!(recovered_profile.summary, "Saved before failed update");
        Ok(())
    }
}
