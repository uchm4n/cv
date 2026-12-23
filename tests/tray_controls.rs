use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use app::standalone::control::{Action, Control, RuntimeStatus, ServiceStatus};
use app::standalone::handoff::{Destination, consume_at};
use app::standalone::ports::Ports;
use app::standalone::settings::Settings;
use app::standalone::{StandaloneError, startup, tray};

const GENERATION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn status(locked: bool) -> RuntimeStatus {
    RuntimeStatus {
        generation: GENERATION.to_string(),
        ports: Ports {
            http: 7123,
            reverb: 7124,
            chrome: 7125,
        },
        services: ["reverb", "http", "queue", "scheduler"]
            .iter()
            .map(|name| ServiceStatus {
                name: (*name).to_string(),
                running: true,
            })
            .collect(),
        revision: 1,
        locked,
        busy: false,
        scheduled_scans: true,
        login_startup: false,
        update_version: None,
        last_scan_checked_at: None,
        browser: Default::default(),
    }
}

#[test]
fn locked_menu_blocks_sensitive_actions() {
    let locked = tray::MenuModel::new(status(true));
    assert!(locked.allowed(Action::Quit));
    for action in [
        Action::OpenCv,
        Action::OpenBrowser,
        Action::OpenSettings,
        Action::ToggleScheduled,
        Action::OpenData,
        Action::OpenLogs,
        Action::ToggleStartup,
        Action::ShowUpdate,
        Action::DownloadUpdate([1, 10, 0]),
        Action::DismissUpdate([1, 10, 0]),
        Action::InstallUpdate([1, 10, 0]),
    ] {
        assert!(!locked.allowed(action), "{action:?} must be blocked while locked");
    }
    // Dashboard reopen is the reauthentication path and stays available
    // while locked; privileged gates lift only once a valid session exists.
    assert!(locked.allowed(Action::OpenDashboard));
    // Recovery and exit stay available so a locked workspace is never a trap.
    for action in [Action::Restart, Action::Retry, Action::ForceQuit] {
        assert!(locked.allowed(action), "{action:?} stays available while locked");
    }

    let open = tray::MenuModel::new(status(false));
    for action in [Action::OpenDashboard, Action::OpenBrowser, Action::ToggleStartup] {
        assert!(open.allowed(action), "{action:?} allowed while unlocked");
    }
}

#[test]
fn update_commands_are_version_bound_and_settings_only() -> Result<(), Box<dyn std::error::Error>> {
    let key = [1, 10, 0];
    assert_eq!(
        serde_json::to_value(Action::DownloadUpdate(key))?,
        serde_json::json!({"download_update": [1, 10, 0]})
    );
    assert_eq!(
        serde_json::to_value(Action::DismissUpdate(key))?,
        serde_json::json!({"dismiss_update": [1, 10, 0]})
    );
    assert_eq!(
        serde_json::from_value::<Action>(serde_json::json!({"download_update": [1, 10, 0]}))?,
        Action::DownloadUpdate(key)
    );
    assert_eq!(
        serde_json::from_value::<Action>(serde_json::json!({"dismiss_update": [1, 10, 0]}))?,
        Action::DismissUpdate(key)
    );
    assert_eq!(
        serde_json::to_value(Action::InstallUpdate(key))?,
        serde_json::json!({"install_update": [1, 10, 0]})
    );
    assert_eq!(
        serde_json::from_value::<Action>(serde_json::json!({"install_update": [1, 10, 0]}))?,
        Action::InstallUpdate(key)
    );
    let model = tray::MenuModel::new(status(false));
    assert!(
        model.items().iter().all(|item| !matches!(
            item.action,
            Some(Action::DownloadUpdate(_) | Action::DismissUpdate(_) | Action::InstallUpdate(_))
        )),
        "versioned update commands are settings-only, never tray menu items"
    );
    Ok(())
}

#[test]
fn no_tray_keeps_web_controls() {
    // The file inbox used by second launches and the web service actions
    // delivers without any tray existing.
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let gen_dir = config.join("generations").join(GENERATION);
    std::fs::create_dir_all(gen_dir.join("inbox")).expect("inbox");
    std::fs::write(config.join("active-generation"), format!("{GENERATION}\n")).expect("marker");
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .expect("sysinfo");
    let started = system
        .process(sysinfo::Pid::from(std::process::id() as usize))
        .expect("own process")
        .start_time();
    std::fs::write(
        gen_dir.join("generation.json"),
        serde_json::json!({
            "version": 1, "generation": GENERATION,
            "owner_pid": std::process::id(), "owner_started": started,
        })
        .to_string(),
    )
    .expect("generation marker");
    Control::new(config)
        .send(Action::OpenDashboard)
        .expect("trayless control delivery still works");

    // The headless fallback blocks on the status channel and returns
    // promptly once the supervisor side closes it: no display required.
    let (status_tx, status_rx) = std::sync::mpsc::channel::<RuntimeStatus>();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done_tx.send(tray::block_until_closed(status_rx));
    });
    drop(status_tx);
    let code = done_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("fallback returns when the supervisor ends");
    assert_eq!(code, std::process::ExitCode::SUCCESS);
}

#[derive(Default)]
struct FakeStartup {
    calls: Mutex<Vec<(bool, PathBuf)>>,
    fail: bool,
}

impl startup::StartupBackend for FakeStartup {
    fn set_enabled(&self, enabled: bool, executable: &Path) -> Result<(), StandaloneError> {
        self.calls
            .lock()
            .expect("lock")
            .push((enabled, executable.to_path_buf()));
        if self.fail {
            Err(StandaloneError::BootFailed)
        } else {
            Ok(())
        }
    }
}

#[test]
fn startup_registration_tracks_user_intent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    Settings::default().write(&config, 0).expect("seed settings");
    let seed_revision = Settings::load(&config).expect("seed load").revision;
    let exe = dir.path().join("CV").join("cv");
    let fake = FakeStartup::default();

    let enabled = startup::toggle_startup_with(&fake, &config, &exe).expect("toggle on");
    assert!(enabled.login_startup);
    assert_eq!(enabled.revision, seed_revision + 1);
    assert_eq!(Settings::load(&config).expect("reload").revision, enabled.revision);

    let disabled = startup::toggle_startup_with(&fake, &config, &exe).expect("toggle off");
    assert!(!disabled.login_startup);
    assert_eq!(
        fake.calls.lock().expect("lock").as_slice(),
        &[(true, exe.clone()), (false, exe.clone())]
    );

    // Refreshing after the application moved re-registers the new path.
    startup::refresh_with(&fake, &exe).expect("refresh");
    assert_eq!(
        fake.calls.lock().expect("lock").last().expect("last"),
        &(true, exe.clone())
    );

    // Registration failure is checked before committing state: nothing
    // is persisted when the OS registration did not succeed.
    let failing = FakeStartup {
        fail: true,
        ..Default::default()
    };
    assert!(startup::toggle_startup_with(&failing, &config, &exe).is_err());
    let after = Settings::load(&config).expect("reload after failure");
    assert_eq!(after.revision, disabled.revision);
    assert!(!after.login_startup);
}

#[test]
fn tray_toggle_writes_through_settings_revision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    Settings::default().write(&config, 0).expect("seed settings");
    let seed_revision = Settings::load(&config).expect("seed load").revision;

    let toggle_from_tray = tray::toggle_scheduled(&config).expect("tray toggle");
    assert!(!toggle_from_tray.scheduled_scans);
    // The browser reads the same lock-guarded revision the tray wrote.
    let visible_in_browser = Settings::load(&config).expect("browser load");
    assert_eq!(toggle_from_tray.revision, visible_in_browser.revision);
    assert_eq!(visible_in_browser.revision, seed_revision + 1);
    assert!(!visible_in_browser.scheduled_scans);
}

#[test]
fn login_startup_suppresses_auto_open() {
    let settings = Settings::default();
    assert!(settings.open_browser_on_launch);
    let mut login_browser_open_count = 0;
    if tray::should_auto_open(true, &settings) {
        login_browser_open_count += 1;
    }
    assert_eq!(login_browser_open_count, 0);
    assert!(tray::should_auto_open(false, &settings));

    let quiet = Settings {
        open_browser_on_launch: false,
        ..Default::default()
    };
    assert!(!tray::should_auto_open(false, &quiet));
}

#[test]
fn menu_reflects_status_preferences_and_port() {
    let mut running = status(false);
    running.scheduled_scans = false;
    running.login_startup = true;
    let model = tray::MenuModel::new(running);
    assert_eq!(model.health(), tray::TrayHealth::Running);
    assert!(model.status_text().contains("7123"), "{}", model.status_text());

    let items = model.items();
    assert_eq!(
        items[1].label,
        format!("Version {}", env!("CARGO_PKG_VERSION")),
        "version line reflects the crate version"
    );
    assert!(!items[1].enabled);
    assert!(items.iter().any(|item| item.label == "Dashboard"));
    assert!(items.iter().any(|item| item.label == "Open Automation Browser"));
    let actions: Vec<Option<Action>> = items.iter().map(|item| item.action).collect();
    assert_eq!(
        actions,
        [
            None,
            None,
            None,
            Some(Action::OpenDashboard),
            Some(Action::OpenCv),
            Some(Action::OpenBrowser),
            Some(Action::ToggleScheduled),
            None,
            Some(Action::OpenData),
            Some(Action::OpenLogs),
            Some(Action::ToggleStartup),
            Some(Action::ShowUpdate),
            None,
            Some(Action::OpenSettings),
            Some(Action::Retry),
            Some(Action::Restart),
            Some(Action::Quit),
            Some(Action::ForceQuit),
        ]
    );
    let checked = |action: Action| {
        model
            .items()
            .iter()
            .find(|item| item.action == Some(action))
            .expect("item")
            .checked
    };
    assert!(!checked(Action::ToggleScheduled));
    assert!(checked(Action::ToggleStartup));

    let mut busy = status(false);
    busy.busy = true;
    assert_eq!(tray::MenuModel::new(busy).health(), tray::TrayHealth::Busy);

    let mut degraded = status(false);
    degraded.services[2].running = false;
    let degraded_model = tray::MenuModel::new(degraded);
    assert_eq!(degraded_model.health(), tray::TrayHealth::Attention);
    let retry_enabled = |model: &tray::MenuModel| {
        model
            .items()
            .iter()
            .find(|item| item.action == Some(Action::Retry))
            .expect("retry item")
            .enabled
    };
    assert!(
        retry_enabled(&degraded_model),
        "retry offered when a service needs attention"
    );
    assert!(!retry_enabled(&model), "retry disabled while everything runs");

    let mut stopped = status(false);
    stopped.services.clear();
    assert_eq!(tray::MenuModel::new(stopped).health(), tray::TrayHealth::Error);
}

#[test]
fn open_actions_disable_while_busy_or_http_down() {
    let enabled = |model: &tray::MenuModel, action: Action| {
        model
            .items()
            .into_iter()
            .find(|item| item.action == Some(action))
            .expect("menu item")
            .enabled
    };
    let open_actions = [
        Action::OpenDashboard,
        Action::OpenCv,
        Action::OpenSettings,
        Action::ShowUpdate,
    ];
    let normal = tray::MenuModel::new(status(false));
    for action in open_actions {
        assert!(enabled(&normal, action), "{action:?} enabled while serving");
    }

    let mut busy = status(false);
    busy.busy = true;
    let busy_model = tray::MenuModel::new(busy);
    for action in open_actions {
        assert!(!enabled(&busy_model, action), "{action:?} disabled while busy");
    }
    assert!(enabled(&busy_model, Action::Quit));

    let mut down = status(false);
    for service in &mut down.services {
        if service.name == "http" {
            service.running = false;
        }
    }
    let down_model = tray::MenuModel::new(down);
    for action in open_actions {
        assert!(!enabled(&down_model, action), "{action:?} disabled while HTTP is down");
    }
    assert!(enabled(&down_model, Action::OpenData));
}

#[test]
fn scheduled_scan_last_checked_line_is_muted_and_conditional() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("now")
        .as_secs() as i64;
    let mut recent = status(false);
    recent.last_scan_checked_at = Some(now - 50);
    let model = tray::MenuModel::new(recent);
    let items = model.items();
    let scheduled_index = items
        .iter()
        .position(|item| item.action == Some(Action::ToggleScheduled))
        .expect("scheduled item");
    let info = &items[scheduled_index + 1];
    assert!(info.label.starts_with("Last checked "), "{}", info.label);
    assert!(info.label.ends_with(" ago"), "{}", info.label);
    assert!(info.action.is_none() && !info.enabled && !info.separator);

    let mut disabled = status(false);
    disabled.scheduled_scans = false;
    disabled.last_scan_checked_at = Some(now - 50);
    assert!(
        !tray::MenuModel::new(disabled)
            .items()
            .iter()
            .any(|item| item.label.starts_with("Last checked ")),
        "paused scheduled scans hide the counter"
    );
    assert!(
        !tray::MenuModel::new(status(false))
            .items()
            .iter()
            .any(|item| item.label.starts_with("Last checked ")),
        "no fetched source hides the counter"
    );
}

#[test]
fn relative_time_matches_web_ui() {
    assert_eq!(tray::format_elapsed(0), "0s ago");
    assert_eq!(tray::format_elapsed(-5), "0s ago");
    assert_eq!(tray::format_elapsed(30), "30s ago");
    assert_eq!(tray::format_elapsed(5 * 60), "5m ago");
    assert_eq!(tray::format_elapsed(2 * 3600), "2h ago");
    assert_eq!(tray::format_elapsed(24 * 3600), "1d ago");
    assert_eq!(tray::format_elapsed(45 * 24 * 3600), "1mo ago");
    assert_eq!(tray::format_elapsed(400 * 24 * 3600), "1y ago");
}

#[test]
fn last_checked_scan_time_uses_enabled_sources() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = dir.path().join("database.sqlite");
    let db = rusqlite::Connection::open(&database).expect("db");
    db.execute_batch(
        "CREATE TABLE scan_sources (enabled INTEGER NOT NULL, last_fetched_at TEXT); \
         INSERT INTO scan_sources VALUES (1, '2026-12-15 02:00:00'), \
         (1, '2026-12-15 03:00:00'), (0, '2026-12-15 04:00:00'), (1, NULL);",
    )
    .expect("schema");
    let expected: i64 = db
        .query_row(
            "SELECT CAST(strftime('%s', '2026-12-15 03:00:00') AS INTEGER)",
            [],
            |row| row.get(0),
        )
        .expect("expected");
    assert_eq!(tray::read_last_scan_checked_at(&database), Some(expected));

    db.execute("DELETE FROM scan_sources", []).expect("clear");
    assert_eq!(tray::read_last_scan_checked_at(&database), None);
    assert_eq!(
        tray::read_last_scan_checked_at(&dir.path().join("missing.sqlite")),
        None
    );
}

#[test]
fn second_launch_from_login_startup_stays_quiet() {
    assert_eq!(tray::second_launch_action(true), None);
    assert_eq!(tray::second_launch_action(false), Some(Action::OpenDashboard));
}

#[test]
fn startup_transitions_register_only_on_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("CV").join("cv");
    let fake = FakeStartup::default();

    assert!(
        !startup::register_transition_with(&fake, &exe, true, true).expect("unchanged"),
        "no registration call when intent is unchanged"
    );
    assert!(fake.calls.lock().expect("lock").is_empty());

    assert!(startup::register_transition_with(&fake, &exe, false, true).expect("enable"));
    startup::rollback_transition_with(&fake, &exe, false);
    assert_eq!(
        fake.calls.lock().expect("lock").as_slice(),
        &[(true, exe.clone()), (false, exe.clone())]
    );

    let failing = FakeStartup {
        fail: true,
        ..Default::default()
    };
    assert!(startup::register_transition_with(&failing, &exe, false, true).is_err());
}

#[test]
fn lock_state_counts_only_unexpired_sessions_at_current_epoch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let database = config.join("database.sqlite");
    let db = lock_database(&database, true);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("now")
        .as_secs() as i64;
    db.execute(
        "INSERT INTO sessions VALUES ('fresh', 7, ?1, '{\"local_session_epoch\":3}'), \
         ('stale', 7, ?2, '{\"local_session_epoch\":3}'), \
         ('other', 9, ?3, '{\"local_session_epoch\":3}'), \
         ('old-epoch', 7, ?4, '{\"local_session_epoch\":2}'), \
         ('unstamped', 7, ?5, '{}')",
        rusqlite::params![now, now - 100_000, now, now, now],
    )
    .expect("sessions");

    let state = tray::read_lock_state(&database).expect("lock state");
    assert!(state.password_enabled);
    assert_eq!(state.session_epoch, 3);
    assert_eq!(
        state.valid_owner_sessions, 1,
        "expired, foreign, old-epoch, and unstamped sessions never count"
    );

    // An unreadable workspace database fails closed: no ticket is minted.
    let ports = Ports {
        http: 7123,
        reverb: 7124,
        chrome: 7125,
    };
    let missing = config.join("missing.sqlite");
    assert!(
        tray::open_destination_url(&config, GENERATION, &ports, &missing, Destination::Dashboard).is_err(),
        "missing database must fail closed"
    );
    let garbage = config.join("garbage.sqlite");
    std::fs::write(&garbage, b"not a database").expect("garbage db");
    assert!(
        tray::open_destination_url(&config, GENERATION, &ports, &garbage, Destination::Dashboard).is_err(),
        "corrupt database must fail closed"
    );
}

#[test]
fn lock_state_honors_explicit_session_lifetime() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let database = config.join("database.sqlite");
    let db = lock_database(&database, true);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("now")
        .as_secs() as i64;
    db.execute(
        "INSERT INTO sessions VALUES ('recent', 7, ?1, '{\"local_session_epoch\":3}')",
        rusqlite::params![now - 90 * 60],
    )
    .expect("session");

    let live = tray::read_lock_state_with_lifetime(&database, 120 * 60).expect("live lock state");
    assert_eq!(live.valid_owner_sessions, 1, "90-minute session valid at 120 minutes");
    let stale = tray::read_lock_state_with_lifetime(&database, 60 * 60).expect("stale lock state");
    assert_eq!(stale.valid_owner_sessions, 0, "90-minute session stale at 60 minutes");
}

fn lock_database(path: &Path, password_enabled: bool) -> rusqlite::Connection {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("db dir");
    let db = rusqlite::Connection::open(path).expect("db");
    db.execute_batch(
        "CREATE TABLE local_workspaces (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, \
         password_enabled INTEGER NOT NULL, session_epoch INTEGER NOT NULL); \
         CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, last_activity INTEGER NOT NULL, payload TEXT NOT NULL DEFAULT '{}');",
    )
    .expect("schema");
    db.execute(
        "INSERT INTO local_workspaces VALUES (1, 7, ?1, 3)",
        rusqlite::params![password_enabled],
    )
    .expect("workspace");
    db
}

#[test]
fn open_actions_issue_tickets_for_effective_origin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let database = config.join("database.sqlite");
    let db = lock_database(&database, false);
    let ports = Ports {
        http: 7123,
        reverb: 7124,
        chrome: 7125,
    };

    let url =
        tray::open_destination_url(&config, GENERATION, &ports, &database, Destination::Dashboard).expect("ticket url");
    assert_eq!(url.authority(), "127.0.0.1:7123");
    let ticket = url.fragment().expect("ticket fragment").to_owned();
    assert_eq!(
        consume_at(&config, &ticket, GENERATION).expect("consume"),
        Destination::Dashboard
    );

    // With password protection on, no ticket is minted: the browser is
    // sent to the ordinary login page on the same effective origin.
    db.execute("UPDATE local_workspaces SET password_enabled = 1", [])
        .expect("enable password");
    let url =
        tray::open_destination_url(&config, GENERATION, &ports, &database, Destination::Dashboard).expect("login url");
    assert_eq!(url.authority(), "127.0.0.1:7123");
    assert_eq!(url.path(), "/admin/login");
    assert!(url.fragment().is_none());
}

#[derive(Default)]
struct FakeNotifier {
    kinds: Arc<Mutex<Vec<tray::NotificationKind>>>,
}

impl tray::Notifier for FakeNotifier {
    fn notify(&self, kind: tray::NotificationKind) -> Result<(), StandaloneError> {
        self.kinds.lock().expect("lock").push(kind);
        Ok(())
    }
}

#[test]
fn notifications_obey_preference_and_stay_generic() {
    let notifier = FakeNotifier::default();
    let settings = Settings {
        notifications: false,
        ..Default::default()
    };
    tray::notify_with(&notifier, &settings, tray::NotificationKind::Attention);
    assert!(
        notifier.kinds.lock().expect("lock").is_empty(),
        "preference off means no notification"
    );

    let settings = Settings::default();
    tray::notify_with(&notifier, &settings, tray::NotificationKind::Attention);
    assert_eq!(
        notifier.kinds.lock().expect("lock").as_slice(),
        &[tray::NotificationKind::Attention]
    );

    // Notification copy is fixed text: it can never carry applicant or
    // posting names, addresses, or tokens into lock-screen surfaces.
    for kind in [
        tray::NotificationKind::Attention,
        tray::NotificationKind::Locked,
        tray::NotificationKind::Started,
        tray::NotificationKind::Update,
    ] {
        let (title, body) = kind.texts();
        for text in [title, body] {
            assert!(!text.contains("Acme"), "{text}");
            assert!(!text.contains('@'), "{text}");
            assert!(!text.contains('{'), "{text}");
        }
    }
}

#[test]
fn boot_refresh_never_reenables_after_stale_intent() {
    use app::standalone::settings::SettingsChange;

    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    Settings::default().write(&config, 0).expect("seed settings");
    let seed = Settings::load(&config).expect("seed load");
    let exe = dir.path().join("CV").join("cv");
    let fake = FakeStartup::default();

    // Stale snapshot said "enabled"; a concurrent save then disabled
    // startup. The boot refresh must re-read under the transition
    // lock and register nothing.
    Settings::apply_change(
        &config,
        SettingsChange::General {
            open_browser_on_launch: true,
            login_startup: true,
            notifications: true,
            scheduled_scans: true,
            update_checks_enabled: true,
        },
        seed.revision,
    )
    .expect("enable-preference save");
    let enabled = Settings::load(&config).expect("enabled load");
    assert!(enabled.login_startup);
    Settings::apply_change(
        &config,
        SettingsChange::General {
            open_browser_on_launch: true,
            login_startup: false,
            notifications: true,
            scheduled_scans: true,
            update_checks_enabled: true,
        },
        enabled.revision,
    )
    .expect("concurrent disable");
    assert!(
        !startup::refresh_registration_with(&fake, &config, &exe).expect("refresh"),
        "no re-enable"
    );
    assert!(
        fake.calls.lock().expect("lock").is_empty(),
        "stale true intent must never re-register after a disable"
    );

    // A fresh enabled preference refreshes exactly once.
    let disabled = Settings::load(&config).expect("disabled load");
    Settings::apply_change(
        &config,
        SettingsChange::General {
            open_browser_on_launch: true,
            login_startup: true,
            notifications: true,
            scheduled_scans: true,
            update_checks_enabled: true,
        },
        disabled.revision,
    )
    .expect("re-enable save");
    assert!(startup::refresh_registration_with(&fake, &config, &exe).expect("refresh"));
    assert_eq!(fake.calls.lock().expect("lock").as_slice(), &[(true, exe.clone())]);
}

#[test]
fn os_dispatch_never_receives_bearer_ticket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let database = config.join("database.sqlite");
    let _db = lock_database(&database, false);
    let ports = Ports {
        http: 7123,
        reverb: 7124,
        chrome: 7125,
    };

    let dispatched: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = dispatched.clone();
    let html_path = tray::open_destination_file(
        &config,
        GENERATION,
        &ports,
        &database,
        Destination::Dashboard,
        &move |path: &Path| {
            recorder.lock().expect("lock").push(path.to_path_buf());
            Ok(())
        },
    )
    .expect("handoff file issued");

    // The OS sees only a local private file path — never the ticket URL.
    let recorded = dispatched.lock().expect("lock").clone();
    assert_eq!(recorded, vec![html_path.clone()]);
    let dispatched_arg = html_path.to_string_lossy().into_owned();
    let html = std::fs::read_to_string(&html_path).expect("handoff html");
    let ticket = html
        .split('#')
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("fragment ticket in file")
        .to_owned();
    assert!(
        !dispatched_arg.contains(&ticket),
        "ticket leaked into OS dispatch: {dispatched_arg}"
    );
    assert!(
        !dispatched_arg.contains("local/launch"),
        "launch URL leaked into OS dispatch"
    );

    // The file itself is the allowlisted, script-free redirect and is
    // owner-only (private dir, exclusive creation via its ticket hash name).
    assert!(html.contains("http-equiv=\"refresh\""), "{html}");
    assert!(html.contains("127.0.0.1:7123/local/launch#"), "{html}");
    assert!(
        !html.contains("<script"),
        "handoff document must never carry scripts: {html}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&html_path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "handoff file is owner-only");
    }

    // Exchange purges the bearer file.
    assert_eq!(
        consume_at(&config, &ticket, GENERATION).expect("consume"),
        Destination::Dashboard
    );
    assert!(!html_path.exists(), "handoff file purged on exchange");

    // Lock revocation (revoke_all_at) also purges bearer files.
    let second = tray::open_destination_file(
        &config,
        GENERATION,
        &ports,
        &database,
        Destination::Cv,
        &|path: &Path| {
            let _ = path;
            Ok(())
        },
    )
    .expect("second handoff file");
    assert!(second.exists());
    app::standalone::handoff::revoke_all_at(&config, GENERATION).expect("revoke");
    assert!(!second.exists(), "handoff file purged on lock revocation");
}

#[test]
fn startup_race_loser_rollback_restores_winner_registration() {
    use app::standalone::settings::SettingsChange;

    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    Settings::default().write(&config, 0).expect("seed settings");
    let seed = Settings::load(&config).expect("seed load");
    let exe = dir.path().join("CV").join("cv");
    let fake = FakeStartup::default();

    let general = |login_startup: bool| SettingsChange::General {
        open_browser_on_launch: true,
        login_startup,
        notifications: true,
        scheduled_scans: true,
        update_checks_enabled: true,
    };

    // Winner: enable at the seed revision.
    let winner = startup::with_startup_transition_with(&fake, &config, &exe, true, || {
        Settings::apply_change(&config, general(true), seed.revision)
    })
    .expect("winner commits");
    assert!(winner.login_startup);

    // Loser: a concurrent save carrying the stale seed revision tries
    // to disable. Its commit conflicts; its rollback must restore the
    // winner's registration, never clobber it.
    let loser = startup::with_startup_transition_with(&fake, &config, &exe, false, || {
        Settings::apply_change(&config, general(false), seed.revision)
    });
    assert!(matches!(loser, Err(StandaloneError::RevisionConflict)));
    assert!(
        Settings::load(&config).expect("reload").login_startup,
        "winner preference stands"
    );
    assert_eq!(
        fake.calls.lock().expect("lock").last().expect("last call"),
        &(true, exe.clone()),
        "final OS registration matches the winning settings"
    );
}
