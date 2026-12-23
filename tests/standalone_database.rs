#![cfg(feature = "standalone")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use app::models::LocalWorkspace;
use app::standalone::StandaloneError;
use app::standalone::child::{CHILD_CONFIG_ENV, CHILD_MARKER_ENV, ChildConfig, GENERATION_ENV};
use app::standalone::database;
use app::standalone::server;
use app::standalone::settings::ensure_installation;
use app::standalone::{Paths, Roots, Settings};

const FIXTURE_GENERATION: &str = "dddddddddddddddddddddddddddddddd";

fn own_started() -> u64 {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .expect("sysinfo");
    system
        .process(sysinfo::Pid::from(std::process::id() as usize))
        .expect("own process")
        .start_time()
}

fn fixture() -> (tempfile::TempDir, Paths, ChildConfig) {
    let dir = tempfile::tempdir().expect("tempdir");
    // Unicode, spaces and '#' in the account home: the SQLite URL must be
    // percent-encoded so the framework opens exactly this file.
    let home = dir.path().join("ünïcode home #1");
    // Discover-shaped roots so descendant validation (which binds the
    // locator to the independently discovered account root) agrees.
    #[cfg(target_os = "macos")]
    let roots = {
        let app_support = home.join("Library/Application Support/CV");
        Roots {
            config: app_support.join("config"),
            data: app_support.join("data"),
            cache: home.join("Library/Caches/CV"),
            logs: home.join("Library/Logs/CV"),
        }
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let roots = Roots {
        config: home.join(".config/cv"),
        data: home.join(".local/share/cv"),
        cache: home.join(".cache/cv"),
        logs: home.join(".local/state/cv/logs"),
    };
    #[cfg(windows)]
    let roots = Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    };
    let paths = Paths::resolve(&roots, &Settings::default()).expect("resolve paths");
    let runtime = app::standalone::assets::prepare(&paths.data).expect("prepare runtime assets");
    let (_, secrets) = ensure_installation(&paths.config).expect("installation secrets");
    // Descendants validate a generation-scoped locator owned by a live
    // supervisor; this fixture plays the supervisor (owner = test process).
    let gen_dir = paths.config.join("generations").join(FIXTURE_GENERATION);
    std::fs::create_dir_all(&gen_dir).expect("generation dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&gen_dir, std::fs::Permissions::from_mode(0o700)).expect("gen mode");
    }
    std::fs::write(
        gen_dir.join("generation.json"),
        serde_json::json!({
            "version": 1,
            "generation": FIXTURE_GENERATION,
            "owner_pid": std::process::id(),
            "owner_started": own_started(),
        })
        .to_string(),
    )
    .expect("generation marker");
    std::fs::write(
        paths.config.join("active-generation"),
        format!("{FIXTURE_GENERATION}\n"),
    )
    .expect("active marker");
    let child = ChildConfig {
        executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
        runtime,
        config_file: gen_dir.join("child.json"),
        overrides: vec![("APP_KEY".to_owned(), secrets.app_key)],
    };
    (dir, paths, child)
}

fn open_db(path: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open database");
    conn.busy_timeout(Duration::from_millis(5000)).expect("busy timeout");
    conn
}

fn owner_id(path: &Path) -> u64 {
    open_db(path)
        .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("workspace owner") as u64
}

fn cv_count(path: &Path) -> i64 {
    open_db(path)
        .query_row("SELECT COUNT(*) FROM cvs", [], |row| row.get(0))
        .expect("cv count")
}

fn ran_migrations(path: &Path) -> Vec<String> {
    let conn = open_db(path);
    let mut stmt = conn
        .prepare("SELECT migration FROM migrations ORDER BY id")
        .expect("ran query");
    stmt.query_map([], |row| row.get::<_, String>(0))
        .expect("ran rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("ran migrations")
}

/// Roll the fixture database back to the previous application version: the
/// migrations creating `local_workspaces` and altering it are unrecorded and
/// its table dropped, as if an older binary had created it.
fn simulate_older_schema(path: &Path) {
    let conn = open_db(path);
    for name in [
        "2026_12_13_000003_create_local_workspace",
        "2026_12_13_000004_add_local_applicant_contact",
    ] {
        conn.execute("DELETE FROM migrations WHERE migration = ?1", rusqlite::params![name])
            .expect("unrecord workspace migrations");
    }
    conn.execute("DROP TABLE local_workspaces", [])
        .expect("drop workspace table");
}

#[test]
fn file_database_survives_relaunch() {
    let (_dir, paths, child) = fixture();

    database::initialize(&paths, &child).expect("first boot migrates and initializes");
    let database_path = paths.database.clone();
    assert!(database_path.is_file(), "database created at the configured path");
    assert!(
        !child.runtime.join("database.sqlite").exists(),
        "database must not leak into the runtime cwd"
    );

    // The framework URL (written into the child config) must open exactly the
    // configured Unicode/'# path back: SQLite reports the real opened file.
    let url = database::url(&database_path, false).expect("database url");
    assert!(url.contains("%23"), "URL percent-encodes '#': {url}");
    assert!(url.contains("%20"), "URL percent-encodes spaces: {url}");
    let uri = format!("file:{}", url.strip_prefix("sqlite://").expect("sqlite url"));
    let conn = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open via encoded URI");
    let listed: String = {
        let mut stmt = conn.prepare("PRAGMA database_list").expect("database_list");
        stmt.query_row([], |row| row.get(2)).expect("main file")
    };
    assert_eq!(
        std::fs::canonicalize(&listed).expect("canonical listed path"),
        std::fs::canonicalize(&database_path).expect("canonical database path"),
    );
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal mode");
    assert_eq!(journal_mode, "wal");
    let busy_timeout: i64 = conn
        .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .expect("busy timeout");
    assert_eq!(busy_timeout, 5000);
    let foreign_keys: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .expect("foreign keys");
    assert_eq!(foreign_keys, 1);

    let owner_before = owner_id(&database_path);
    assert_eq!(cv_count(&database_path), 0);
    {
        let conn = open_db(&database_path);
        let (password_enabled, session_epoch, onboarding_step): (i64, i64, String) = conn
            .query_row(
                "SELECT password_enabled, session_epoch, onboarding_step FROM local_workspaces WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("workspace singleton row");
        assert_eq!(password_enabled, 0);
        assert_eq!(session_epoch, 0);
        assert_eq!(onboarding_step, "welcome");
        let role: String = conn
            .query_row(
                "SELECT role FROM users WHERE id = ?1",
                rusqlite::params![owner_before as i64],
                |row| row.get(0),
            )
            .expect("owner role");
        assert_eq!(role, "admin");
    }

    database::initialize(&paths, &child).expect("relaunch migrates nothing and succeeds");
    let owner_after = owner_id(&database_path);

    assert_eq!(owner_before, owner_after);
    assert_eq!(cv_count(&database_path), 0);
}

#[test]
fn standalone_init_ignores_hosted_admin_env() {
    // Hosted ADMIN_* env present in the init child's environment must
    // not leak into the local owner: the placeholder identity always
    // wins. Scoped to the child overrides, so no process env changes.
    let (_dir, paths, mut child) = fixture();
    child
        .overrides
        .push(("ADMIN_EMAIL".to_owned(), "sentinel-admin@example.com".to_owned()));
    child
        .overrides
        .push(("ADMIN_PASSWORD".to_owned(), "sentinel-password".to_owned()));

    database::initialize(&paths, &child).expect("first boot with hosted admin env present");

    // Workspace singleton created, owned by the placeholder user.
    let owner = owner_id(&paths.database);
    let conn = open_db(&paths.database);
    let email: String = conn
        .query_row(
            "SELECT email FROM users WHERE id = ?1",
            rusqlite::params![owner as i64],
            |row| row.get(0),
        )
        .expect("owner email");
    assert_eq!(email, "owner@local.invalid");
    let sentinel_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM users WHERE email = 'sentinel-admin@example.com'",
            [],
            |row| row.get(0),
        )
        .expect("sentinel user count");
    assert_eq!(sentinel_count, 0);
}

#[test]
fn snapshot_includes_wal() {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child).expect("first boot");
    let owner_before = owner_id(&paths.database);
    simulate_older_schema(&paths.database);

    // Commit a row that lives only in the WAL (no checkpoint): a raw file
    // copy would lose it, the SQLite backup API must not.
    let wal_conn = open_db(&paths.database);
    wal_conn
        .execute_batch("CREATE TABLE wal_probe (note TEXT NOT NULL)")
        .expect("wal probe table");
    wal_conn
        .execute(
            "INSERT INTO wal_probe (note) VALUES (?1)",
            rusqlite::params!["committed only in WAL"],
        )
        .expect("wal probe insert");

    database::initialize(&paths, &child).expect("upgrade boot snapshots, migrates, initializes");
    drop(wal_conn);

    let mut snapshots: Vec<PathBuf> = std::fs::read_dir(&paths.backups)
        .expect("backups dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sqlite"))
        .collect();
    snapshots.sort();
    assert_eq!(snapshots.len(), 1, "exactly one pre-upgrade snapshot");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let snapshot_mode = std::fs::metadata(&snapshots[0])
            .expect("snapshot metadata")
            .permissions()
            .mode();
        assert_eq!(snapshot_mode & 0o777, 0o600, "snapshot file is private");
        let backups_mode = std::fs::metadata(&paths.backups)
            .expect("backups metadata")
            .permissions()
            .mode();
        assert_eq!(backups_mode & 0o777, 0o700, "snapshot directory is private");
    }
    let snapshot_conn = open_db(&snapshots[0]);
    let restored_note: String = snapshot_conn
        .query_row("SELECT note FROM wal_probe", [], |row| row.get(0))
        .expect("snapshot alone contains the WAL row");
    assert_eq!(restored_note, "committed only in WAL");
    // The snapshot predates the newest migration: recovery restores the old
    // version, it does not silently swallow the upgrade.
    let snapshot_ran = {
        let mut stmt = snapshot_conn
            .prepare("SELECT migration FROM migrations ORDER BY id")
            .expect("snapshot migrations query");
        stmt.query_map([], |row| row.get::<_, String>(0))
            .expect("snapshot rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("snapshot migrations")
    };
    assert_eq!(snapshot_ran.len(), database::embedded_migrations().len() - 2);
    drop(snapshot_conn);

    assert_eq!(owner_id(&paths.database), owner_before);
}

fn snapshot_files(root: &Path) -> usize {
    fn walk(dir: &Path, count: &mut usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, count);
            } else if path.extension().is_some_and(|extension| extension == "sqlite") {
                *count += 1;
            }
        }
    }
    let mut count = 0;
    walk(root, &mut count);
    count
}

#[test]
fn self_update_reuses_only_its_snapshot() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child)?;
    let owner_before = owner_id(&paths.database);
    simulate_older_schema(&paths.database);

    let snapshot_name = "11111111111111111111111111111111";
    let snapshot = paths.backups.join("update").join(snapshot_name).join("database.sqlite");
    database::snapshot(&paths.database, &snapshot)?;
    let unrelated_snapshot = paths.backups.join("manual-unrelated.sqlite");
    database::snapshot(&paths.database, &unrelated_snapshot)?;

    let before_snapshot_count = snapshot_files(&paths.backups);
    database::initialize_for_update(&paths, &child, &snapshot)?;
    let after_snapshot_count = snapshot_files(&paths.backups);

    assert_eq!(after_snapshot_count, before_snapshot_count);
    assert_eq!(database::recorded_snapshot(&paths)?, Some(snapshot.clone())); // migrated
    assert_eq!(owner_id(&paths.database), owner_before);
    assert!(unrelated_snapshot.is_file());

    // A reference to another snapshot is left alone.
    database::forget_update_snapshot(&paths, &unrelated_snapshot)?;
    assert_eq!(database::recorded_snapshot(&paths)?, Some(snapshot.clone()));
    assert!(unrelated_snapshot.is_file());

    // Already current schema: still verifies the supplied snapshot and takes no second copy.
    database::initialize_for_update(&paths, &child, &snapshot)?;
    assert_eq!(snapshot_files(&paths.backups), before_snapshot_count);
    assert_eq!(database::recorded_snapshot(&paths)?, Some(snapshot.clone()));
    assert_eq!(owner_id(&paths.database), owner_before);

    // A corrupt copy is refused even with no migrations pending.
    let corrupt_copy = paths.data.join("corrupt-update.sqlite");
    std::fs::copy(&snapshot, &corrupt_copy)?;
    std::fs::write(&corrupt_copy, b"not a sqlite database")?;
    let corrupt_snapshot_result = database::initialize_for_update(&paths, &child, &corrupt_copy);
    assert!(corrupt_snapshot_result.is_err());
    assert_eq!(owner_id(&paths.database), owner_before);

    // Forgetting after completion only clears the matching snapshot reference and preserves old_version.
    let recovery_path = paths.backups.join(database::RECOVERY_FILE);
    let before_forget: serde_json::Value = serde_json::from_slice(&std::fs::read(&recovery_path)?)?;
    database::forget_update_snapshot(&paths, &snapshot)?;
    assert_eq!(database::recorded_snapshot(&paths)?, None);
    let after_forget: serde_json::Value = serde_json::from_slice(&std::fs::read(&recovery_path)?)?;
    assert_eq!(after_forget["old_version"], before_forget["old_version"]);
    assert_eq!(after_forget["state"], "complete");
    assert!(snapshot.is_file(), "forget never deletes the snapshot");

    // A migration error keeps its recorded copy; unfinished recovery is not cleared.
    simulate_older_schema(&paths.database);
    let mut failing_child = child.clone();
    failing_child.executable = paths.data.join("missing-child");
    let migration_error = database::initialize_for_update(&paths, &failing_child, &snapshot);
    assert!(migration_error.is_err());
    assert_eq!(database::recorded_snapshot(&paths)?, Some(snapshot.clone()));
    database::forget_update_snapshot(&paths, &snapshot)?;
    assert_eq!(database::recorded_snapshot(&paths)?, Some(snapshot.clone()));
    assert!(snapshot.is_file());
    assert!(unrelated_snapshot.is_file());
    Ok(())
}

#[test]
fn self_update_never_bootstraps_missing_data() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child)?;
    let snapshot = paths
        .backups
        .join("update")
        .join("22222222222222222222222222222222")
        .join("database.sqlite");
    database::snapshot(&paths.database, &snapshot)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let sibling = PathBuf::from(format!("{}{suffix}", paths.database.display()));
        if sibling.exists() {
            std::fs::remove_file(sibling)?;
        }
    }

    let missing_result = database::initialize_for_update(&paths, &child, &snapshot);
    assert!(matches!(missing_result, Err(StandaloneError::DatabaseMissing)));
    assert!(!paths.database.exists(), "update never bootstraps a blank database");
    assert!(snapshot.is_file());

    // A fresh, non-ready installation also refuses update initialization instead of bootstrapping.
    let (_new_dir, new_paths, new_child) = fixture();
    assert!(!new_paths.database.exists());
    let fresh_result = database::initialize_for_update(&new_paths, &new_child, &snapshot);
    assert!(matches!(fresh_result, Err(StandaloneError::DatabaseMissing)));
    assert!(!new_paths.database.exists(), "update never bootstraps a fresh database");
    assert!(snapshot.is_file());
    Ok(())
}

#[test]
fn update_cleanup_releases_matching_snapshot_reference() -> Result<(), Box<dyn std::error::Error>> {
    use app::standalone::update_download;
    use app::standalone::update_install;
    use app::standalone::updates::{self, Phase, Stage, Target, UpdateNotice, UpdateState};

    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child)?;
    let target = Target::current().ok_or("unsupported target")?;
    let id = "ab".repeat(16);
    let installed = if matches!(target, Target::MacArm64 | Target::MacX64) {
        paths.data.join("Applications/CV.app/Contents/MacOS/cv-rust")
    } else {
        paths.data.join("Applications/CV")
    };
    std::fs::create_dir_all(installed.parent().expect("install parent"))?;
    std::fs::copy(env!("CARGO_BIN_EXE_cv-rust"), &installed)?;
    let stage_dir = update_download::stage_dir(&installed, target, &id)?;
    std::fs::create_dir_all(&stage_dir)?;
    let recovery_dir = paths.backups.join("update").join(&id);
    let profiles = recovery_dir.join("profiles");
    std::fs::create_dir_all(&profiles)?;
    let snapshot = recovery_dir.join("database.sqlite");
    database::snapshot(&paths.database, &snapshot)?;
    std::fs::write(profiles.join("profile-1.json"), b"{}")?;
    let manual_backup = paths.backups.join("manual-backup.sqlite");
    let manual_json = paths.backups.join("manual-export.json");
    let sentinel = paths.data.join("sentinel.txt");
    std::fs::write(&manual_backup, b"manual backup")?;
    std::fs::write(&manual_json, b"manual json")?;
    std::fs::write(&sentinel, b"sentinel")?;
    std::fs::write(
        paths.backups.join(database::RECOVERY_FILE),
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1,
            "state": "complete",
            "old_version": "0.1.2",
            "database": paths.database,
            "snapshot": snapshot,
        }))?,
    )?;

    let stage = Stage {
        id: id.clone(),
        version: repo_version(),
        asset: target.asset_name().to_owned(),
        sha256: [0; 32],
    };
    let install: update_install::Install = serde_json::from_value(serde_json::json!({
        "stage": stage,
        "executable": installed,
        "installation_id": app::standalone::settings::installation_id(&paths.config)?,
        "database": paths.database,
        "backups": paths.backups,
        "owner_pid": 1,
        "owner_started": 1,
    }))?;
    updates::save_state(
        &paths.config,
        &UpdateState {
            version: 1,
            notice: Some(UpdateNotice {
                version: "1.10.0".into(),
                notes_url: "https://github.com/owner/cv/releases/tag/v1.10.0".into(),
                download_url: "https://github.com/owner/cv/releases/download/v1.10.0/asset".into(),
            }),
            phase: Phase::Installing {
                install: install.clone(),
                helper_pid: 1,
                helper_started: 1,
            },
            ..Default::default()
        },
    )?;

    update_install::complete(&paths, &install)?;

    let state = updates::load_state(&paths.config);
    assert_eq!(
        state.phase,
        Phase::Installed {
            id: id.clone(),
            version: repo_version(),
        }
    );
    assert_eq!(state.cleanup, None);
    assert_eq!(state.notice, None, "obsolete update notice cleared");
    assert_eq!(database::recorded_snapshot(&paths)?, None);
    let recovery: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.backups.join(database::RECOVERY_FILE))?)?;
    assert_eq!(recovery["old_version"], "0.1.2");
    assert_eq!(recovery["state"], "complete");
    assert!(!stage_dir.exists());
    assert!(!recovery_dir.exists());
    assert!(!paths.backups.join("update").exists());
    assert!(manual_backup.is_file() && manual_json.is_file() && sentinel.is_file());
    Ok(())
}

fn repo_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

#[test]
fn failed_upgrade_stops_boot() {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child).expect("first boot");
    let owner_before = owner_id(&paths.database);
    simulate_older_schema(&paths.database);
    let ran_before = ran_migrations(&paths.database);

    // Snapshot failure (a regular file where the backups directory must be)
    // aborts the upgrade before any migration runs.
    std::fs::remove_dir_all(&paths.backups).expect("remove backups dir");
    std::fs::write(&paths.backups, b"not a directory").expect("sabotage backups");

    let mut workers_started = false;
    let result = database::initialize(&paths, &child);
    if result.is_ok() {
        workers_started = true;
    }
    assert!(matches!(result, Err(StandaloneError::SnapshotFailed)));
    assert!(!workers_started);
    assert_eq!(ran_migrations(&paths.database), ran_before, "no migration ran");
    assert_eq!(owner_id_or_none(&paths.database), None, "workspace table still absent");

    // Disk-full style failures are recoverable: removing the obstruction
    // lets the same upgrade complete against the untouched original.
    std::fs::remove_file(&paths.backups).expect("remove sabotage");
    database::initialize(&paths, &child).expect("upgrade succeeds once snapshot can be taken");
    assert_eq!(owner_id(&paths.database), owner_before);
}

fn owner_id_or_none(path: &Path) -> Option<u64> {
    open_db(path)
        .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
            row.get::<_, i64>(0)
        })
        .ok()
        .map(|id| id as u64)
}

#[test]
fn missing_existing_database_is_fatal() {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child).expect("first boot");
    let lost_database = paths.database.clone();
    for suffix in ["", "-wal", "-shm"] {
        let sibling = PathBuf::from(format!("{}{suffix}", lost_database.display()));
        if sibling.exists() {
            std::fs::remove_file(sibling).expect("remove database file");
        }
    }

    let result = database::initialize(&paths, &child);
    assert!(matches!(result, Err(StandaloneError::DatabaseMissing)));
    assert!(!lost_database.exists());

    // A missing configured volume (whole data root gone) is the same halt:
    // no directory or blank database is silently recreated.
    let (_dir2, paths2, child2) = fixture();
    database::initialize(&paths2, &child2).expect("second fixture first boot");
    let lost_volume = paths2.data.clone();
    let lost_database2 = paths2.database.clone();
    std::fs::rename(&lost_volume, lost_volume.with_extension("gone")).expect("unmount volume");

    let result = database::initialize(&paths2, &child2);
    assert!(matches!(result, Err(StandaloneError::DatabaseMissing)));
    assert!(!lost_database2.exists());
    assert!(!lost_volume.exists(), "missing volume is not recreated");
}

fn spawn_descendant(child: &ChildConfig, locator: &Path, args: &[&str]) -> std::process::Output {
    // Point discovery at the fixture account root exactly as a real
    // supervisor child's inherited platform environment would.
    let config_root = child.config_file.ancestors().nth(5);
    let mut command = Command::new(&child.executable);
    command
        .args(args)
        .current_dir(&child.runtime)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(CHILD_MARKER_ENV, "1")
        .env(CHILD_CONFIG_ENV, locator)
        .env(GENERATION_ENV, FIXTURE_GENERATION)
        .stdin(Stdio::null());
    #[cfg(target_os = "macos")]
    if let Some(home) = config_root.and_then(|config| config.ancestors().nth(4)) {
        command.env("HOME", home);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(config_root) = config_root.and_then(|config| config.parent()) {
        command.env("XDG_CONFIG_HOME", config_root);
    }
    #[cfg(windows)]
    command.env("HOME", std::env::var_os("HOME").unwrap_or_default());
    command.output().expect("spawn descendant")
}

// Windows discovery binds to real known folders, which a temp-home
// fixture cannot redirect; the strict descendant path is unix-covered
// and fails closed (never silently passes) on Windows.
#[cfg(not(windows))]
#[test]
fn scheduler_descendant_uses_locator_file() {
    let (_dir, paths, mut child) = fixture();
    database::initialize(&paths, &child).expect("first boot");
    database::initialize(&paths, &child).expect("relaunch");
    let generation = child.config_file.parent().unwrap().to_owned();
    let locator = generation.join("attempts/0/child.json");
    std::fs::create_dir_all(locator.parent().unwrap()).unwrap();
    std::fs::copy(&child.config_file, &locator).unwrap();
    std::fs::write(generation.join("active-attempt"), b"0").unwrap();
    child.config_file = locator;
    assert!(child.config_file.is_file(), "locator file exists for descendants");

    // Framework task shape (`schedule:run` spawning a task):
    // `--no-interaction <command>`.
    let output = spawn_descendant(&child, &child.config_file, &["--no-interaction", "workflow:prune"]);
    assert!(
        output.status.success(),
        "descendant failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Framework `schedule:work` shape: `schedule:run --no-interaction
    // --silent-when-idle` (the command leads). Any tasks due this minute run
    // against the empty fixture database and are no-ops.
    let output = spawn_descendant(
        &child,
        &child.config_file,
        &["schedule:run", "--no-interaction", "--silent-when-idle"],
    );
    assert!(
        output.status.success(),
        "schedule:run descendant failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // A stale or missing locator fails closed instead of booting hosted-style.
    let output = spawn_descendant(
        &child,
        &paths.config.join("no-such-child-config.json"),
        &["--no-interaction", "workflow:prune"],
    );
    assert!(!output.status.success(), "descendant without config must not run");
}

#[test]
fn embedded_migrations_match_directory() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("database/migrations");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("migrations dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .filter_map(|path| path.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .collect();
    names.sort();
    let embedded: Vec<String> = database::embedded_migrations()
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(embedded, names);
}

#[test]
fn fresh_file_bootstrap_migrates_a_staging_database_without_touching_live() {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child).expect("live first boot");
    let live_before = std::fs::read(&paths.database).expect("live bytes");

    // The restore staging shape: same config, a brand-new database file
    // on the destination volume. Bootstrap must migrate it cleanly
    // (owner created by standalone:init) and leave the live file alone.
    let mut staging_paths = paths.clone();
    staging_paths.database = paths.data.join(".cv-restore-staging").join("database.sqlite");
    database::bootstrap_fresh_at(&staging_paths, &child).expect("staging bootstrap");
    assert!(staging_paths.database.is_file());
    assert_eq!(
        ran_migrations(&staging_paths.database).len(),
        database::embedded_migrations().len()
    );
    assert_eq!(owner_id(&staging_paths.database), 1, "fresh bootstrap owner");
    assert_eq!(std::fs::read(&paths.database).expect("live bytes after"), live_before);
}

fn run_app_scope<T>(
    paths: &Paths,
    child: &ChildConfig,
    action: impl AsyncFnOnce() -> laravel::Result<T>,
) -> laravel::Result<T> {
    let mut env = child.overrides.clone();
    env.extend([
        ("APP_ENV".to_owned(), "production".to_owned()),
        ("APP_DEBUG".to_owned(), "false".to_owned()),
        ("DB_CONNECTION".to_owned(), "sqlite".to_owned()),
        (
            "DATABASE_URL".to_owned(),
            database::url(&paths.database, false).expect("database url"),
        ),
        ("APP_BASE_PATH".to_owned(), child.runtime.to_string_lossy().into_owned()),
        ("SESSION_DRIVER".to_owned(), "database".to_owned()),
        ("CACHE_STORE".to_owned(), "database".to_owned()),
        ("QUEUE_CONNECTION".to_owned(), "database".to_owned()),
        ("WORKFLOW_STORE".to_owned(), "database".to_owned()),
        ("BROADCAST_CONNECTION".to_owned(), "discard".to_owned()),
        ("BCRYPT_ROUNDS".to_owned(), "4".to_owned()),
        ("LOG_CHANNEL".to_owned(), "stderr".to_owned()),
        ("OTEL_SDK_DISABLED".to_owned(), "true".to_owned()),
        ("INERTIA_SSR".to_owned(), "false".to_owned()),
    ]);
    let app = app::configure().replace_env(env.into_iter().collect()).create();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(app.scope(action))
}

#[test]
fn server_password_rotates_epoch_clears_remember_and_sessions_atomically() {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child).expect("first boot");

    let old_password = "old-server-password-12345";
    let new_password = "new-server-password-12345";
    let blocked_password = "blocked-server-password-12345";
    let seeded = run_app_scope(&paths, &child, async || -> laravel::Result<()> {
        LocalWorkspace::set_server_password(&laravel::hash::Password::from(old_password)).await?;
        let user_id: u64 = laravel::db::query!("SELECT user_id FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?
            .unwrap_or_default();
        let now = laravel::now();
        laravel::db::query!(
            "UPDATE users SET remember_token = 'remember-token-seed', updated_at = {now} WHERE id = {user_id}"
        )
        .update()
        .await?;
        laravel::db::query!(
            "INSERT INTO sessions (id, user_id, ip_address, user_agent, payload, last_activity) VALUES ('old-session', {user_id}, '127.0.0.1', 'test', '{{\"local_session_epoch\":1}}', '2026-12-23 00:00:00')"
        )
        .insert()
        .await?;
        Ok(())
    });
    seeded.expect("seed old password and session");

    let conn = open_db(&paths.database);
    let user_id: i64 = conn
        .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("workspace owner");
    let old_hash: String = conn
        .query_row(
            "SELECT password FROM users WHERE id = ?1",
            rusqlite::params![user_id],
            |row| row.get(0),
        )
        .expect("old hash");
    let old_epoch: i64 = conn
        .query_row("SELECT session_epoch FROM local_workspaces WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("old epoch");
    drop(conn);

    let changed = run_app_scope(&paths, &child, async || -> laravel::Result<()> {
        LocalWorkspace::set_server_password(&laravel::hash::Password::from(new_password)).await?;
        let owner = app::models::User::find_or_fail(user_id as u64).await?;
        assert!(laravel::hash::check(new_password, &owner.password).await);
        assert!(!laravel::hash::check(old_password, &owner.password).await);
        assert!(owner.remember_token.is_none(), "remember state cleared");
        Ok(())
    });
    changed.expect("password reset succeeds");

    let conn = open_db(&paths.database);
    let new_hash: String = conn
        .query_row(
            "SELECT password FROM users WHERE id = ?1",
            rusqlite::params![user_id],
            |row| row.get(0),
        )
        .expect("new hash");
    assert_ne!(new_hash, old_hash);
    let (password_enabled, session_epoch): (i64, i64) = conn
        .query_row(
            "SELECT password_enabled, session_epoch FROM local_workspaces WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("workspace state");
    assert_eq!(password_enabled, 1);
    assert_eq!(session_epoch, old_epoch + 1);
    let remaining_sessions: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?1",
            rusqlite::params![user_id],
            |row| row.get(0),
        )
        .expect("remaining sessions");
    assert_eq!(remaining_sessions, 0);

    // A failed transaction must roll back user, remember state, epoch and
    // sessions together (the session delete aborts last).
    conn.execute(
        "INSERT INTO sessions (id, user_id, ip_address, user_agent, payload, last_activity) VALUES ('old-session-2', ?1, '127.0.0.1', 'test', '{}', '2026-12-23 00:00:00')",
        rusqlite::params![user_id],
    )
    .expect("insert session");
    conn.execute(
        "UPDATE users SET remember_token = 'remember-token-again' WHERE id = ?1",
        rusqlite::params![user_id],
    )
    .expect("remember token");
    conn.execute(
        "CREATE TRIGGER reject_session_delete BEFORE DELETE ON sessions BEGIN SELECT RAISE(ABORT, 'forced failure'); END",
        [],
    )
    .expect("trigger");
    drop(conn);

    let failed = run_app_scope(&paths, &child, async || {
        LocalWorkspace::set_server_password(&laravel::hash::Password::from(blocked_password)).await
    });
    assert!(failed.is_err(), "failed transaction returns an error");

    let conn = open_db(&paths.database);
    let hash_after: String = conn
        .query_row(
            "SELECT password FROM users WHERE id = ?1",
            rusqlite::params![user_id],
            |row| row.get(0),
        )
        .expect("hash after failed reset");
    assert_eq!(hash_after, new_hash, "old password survives failed reset");
    let (enabled_after, epoch_after): (i64, i64) = conn
        .query_row(
            "SELECT password_enabled, session_epoch FROM local_workspaces WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("workspace after failed reset");
    assert_eq!(enabled_after, 1);
    assert_eq!(epoch_after, session_epoch);
    let remember_after: Option<String> = conn
        .query_row(
            "SELECT remember_token FROM users WHERE id = ?1",
            rusqlite::params![user_id],
            |row| row.get(0),
        )
        .expect("remember after failed reset");
    assert_eq!(remember_after.as_deref(), Some("remember-token-again"));
    let sessions_after: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE user_id = ?1",
            rusqlite::params![user_id],
            |row| row.get(0),
        )
        .expect("sessions after failed reset");
    assert_eq!(sessions_after, 1);
}

#[test]
fn server_require_owner_verifies_marker_and_singleton_owner_read_only() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, paths, child) = fixture();
    database::initialize(&paths, &child)?;
    let installation_id = app::standalone::settings::installation_id(&paths.config)?;
    run_app_scope(&paths, &child, async || {
        LocalWorkspace::set_server_password(&laravel::hash::Password::from("owner-password-12345")).await
    })
    .expect("set owner password");

    let marker_path = paths.config.join("server-owner.json");
    assert!(
        server::require_owner(&paths, &installation_id).is_err(),
        "marker required"
    );
    let valid = serde_json::json!({ "version": 1, "installation_id": installation_id });
    std::fs::write(&marker_path, valid.to_string())?;
    assert!(server::require_owner(&paths, &installation_id).is_ok());

    let invalid_markers = [
        serde_json::json!({ "version": 2, "installation_id": installation_id }),
        serde_json::json!({ "version": 1, "installation_id": "other-installation" }),
        serde_json::json!({ "version": 1, "installation_id": installation_id, "extra": true }),
    ];
    for bad in invalid_markers {
        std::fs::write(&marker_path, bad.to_string())?;
        assert!(server::require_owner(&paths, &installation_id).is_err());
    }
    std::fs::write(&marker_path, valid.to_string())?;

    let conn = open_db(&paths.database);
    conn.execute("UPDATE local_workspaces SET password_enabled = 0", [])?;
    assert!(server::require_owner(&paths, &installation_id).is_err());
    conn.execute("UPDATE local_workspaces SET password_enabled = 1", [])?;
    conn.execute("UPDATE users SET role = 'user'", [])?;
    assert!(server::require_owner(&paths, &installation_id).is_err());
    conn.execute("UPDATE users SET role = 'admin'", [])?;
    assert!(server::require_owner(&paths, &installation_id).is_ok());
    conn.execute("PRAGMA foreign_keys = OFF", [])?;
    conn.execute("INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (2, 2, 1, 0, 'welcome', '2026-12-23 00:00:00', '2026-12-23 00:00:00')", [])?;
    assert!(server::require_owner(&paths, &installation_id).is_err());
    conn.execute("DELETE FROM local_workspaces WHERE id = 2", [])?;
    conn.execute("PRAGMA foreign_keys = ON", [])?;
    assert!(server::require_owner(&paths, &installation_id).is_ok());
    conn.execute("DELETE FROM users", [])?;
    assert!(server::require_owner(&paths, &installation_id).is_err());
    drop(conn);

    let secrets_path = paths.config.join("secrets.json");
    std::fs::remove_file(&secrets_path)?;
    assert!(server::require_owner(&paths, &installation_id).is_err());
    assert!(!secrets_path.exists(), "missing established key is never regenerated");
    Ok(())
}

#[test]
fn child_config_debug_redacts_override_values() {
    let config = ChildConfig {
        executable: PathBuf::from("cv-rust"),
        runtime: PathBuf::from("/runtime"),
        config_file: PathBuf::from("/runtime/child.json"),
        overrides: vec![("APP_KEY".to_owned(), "secret-canary-value".to_owned())],
    };
    let rendered = format!("{config:?}");
    assert!(
        !rendered.contains("secret-canary-value"),
        "Debug leaked a secret: {rendered}"
    );
    assert!(
        rendered.contains("APP_KEY"),
        "Debug still shows override names: {rendered}"
    );
}
