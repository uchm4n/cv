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
