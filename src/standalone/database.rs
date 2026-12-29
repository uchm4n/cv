use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::backup::Progress;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::Paths;
use super::StandaloneError;
use super::child::{self, ChildConfig};
use super::settings::{self, InstallationState};

/// Migration filenames (without `.rs`) compiled into this binary, in run
/// order. The framework's `Migrations` type exposes no name list, so this
/// is the compare-against set for upgrade checks; `embedded_migrations_match_directory`
/// in the integration suite fails the build if a migration file is added
/// without updating it.
pub const EMBEDDED_MIGRATIONS: &[&str] = &[
    "0001_01_01_000000_create_users_table",
    "0001_01_01_000001_create_cache_table",
    "0001_01_01_000002_create_jobs_table",
    "2026_12_03_000000_create_cvs_table",
    "2026_12_05_000000_add_role_to_users_table",
    "2026_12_05_000001_create_pipelines_table",
    "2026_12_05_000002_create_scans_table",
    "2026_12_06_000000_create_scan_runs_table",
    "2026_12_06_000001_create_assistant_messages_table",
    "2026_12_06_000002_add_status_and_pipeline_to_cvs_table",
    "2026_12_07_000000_create_cover_letters_table",
    "2026_12_07_000001_create_workflow_tables",
    "2026_12_07_000002_create_apply_runs_table",
    "2026_12_09_000000_add_phone_to_users_table",
    "2026_12_10_000000_add_applied_at_to_pipelines_table",
    "2026_12_11_000000_create_scan_sources_table",
    "2026_12_11_000001_add_source_and_evaluation_fields_to_pipelines_table",
    "2026_12_11_000002_create_scan_source_settings_table",
    "2026_12_11_000003_add_tags_to_scan_source_settings_table",
    "2026_12_11_000004_add_pinned_at_to_scan_source_settings_table",
    "2026_12_13_000001_add_cv_profile_identity",
    "2026_12_13_000002_limit_active_cv",
    "2026_12_13_000003_create_local_workspace",
    "2026_12_13_000004_add_local_applicant_contact",
    "2026_12_19_000000_add_scan_schedule_to_scan_sources_table",
    "2026_12_19_000001_add_fetch_claim_token_to_scan_sources_table",
    "2026_12_20_000000_create_knowledge_catalog",
    "2026_12_20_000001_create_knowledge_chapters",
    "2026_12_21_000000_correct_knowledge_categories",
    "2026_12_21_000001_manage_knowledge_vault",
    "2026_12_22_000000_create_knowledge_cleared_scans",
    "2026_12_27_000000_create_cv_themes_table",
    "2026_12_27_000001_add_notebook_cv_theme",
    "2026_12_29_000000_add_name_to_scan_sources_table",
];

pub const RECOVERY_FILE: &str = "database-recovery.json";

/// Whether an interrupted database upgrade/recovery record is present.
/// Malformed records fail closed instead of looking absent.
pub(super) fn recovery_pending(paths: &Paths) -> Result<bool, StandaloneError> {
    Ok(read_recovery(paths)?.is_some_and(|recovery| recovery.state != "complete"))
}

pub fn embedded_migrations() -> &'static [&'static str] {
    EMBEDDED_MIGRATIONS
}

/// Read-only check used by the server-update boot guard before any
/// migration or service start: reports whether the embedded schema has
/// pending migrations without creating or writing the database. Unknown
/// future migrations and an interrupted migration record fail closed.
pub fn migration_required(paths: &Paths) -> Result<bool, StandaloneError> {
    if recovery_pending(paths)? {
        return Err(StandaloneError::UpgradeInterrupted);
    }
    let metadata = match fs::symlink_metadata(&paths.database) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StandaloneError::DatabaseMissing);
        }
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StandaloneError::InvalidDatabase);
    }
    let conn = Connection::open_with_flags(
        &paths.database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    verify_database(&conn)?;
    let ran = ran_migrations(&conn)?;
    refuse_unknown(&ran)?;
    Ok(!pending_migrations(&ran).is_empty())
}

/// Verify a private snapshot or staged recovery database read-only:
/// integrity, foreign keys, and no schema newer than this executable.
/// Read-only so inspecting recovery evidence never writes sidecars.
pub fn verify_recovery_database(path: &Path) -> Result<(), StandaloneError> {
    let conn = open_immutable_read_only(path)?;
    verify_database(&conn)?;
    let ran = ran_migrations(&conn)?;
    if ran.is_empty() {
        return Err(StandaloneError::InvalidDatabase);
    }
    refuse_unknown(&ran)?;
    Ok(())
}

/// Whether the live database shows evidence that migration may already have
/// started. A non-complete database recovery record or a schema newer than
/// this executable is positive evidence; missing/corrupt state fails closed.
pub fn migration_recorded(paths: &Paths) -> Result<bool, StandaloneError> {
    if read_recovery(paths)?.is_some_and(|recovery| recovery.state != "complete") {
        return Ok(true);
    }
    let metadata = match fs::symlink_metadata(&paths.database) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(StandaloneError::DatabaseMissing),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(StandaloneError::InvalidDatabase);
    }
    let conn = open_immutable_read_only(&paths.database)?;
    verify_database(&conn)?;
    let ran = ran_migrations(&conn)?;
    let embedded: BTreeSet<&str> = EMBEDDED_MIGRATIONS.iter().copied().collect();
    Ok(ran.iter().any(|name| !embedded.contains(name.as_str())))
}

/// Framework SQLite URL for an absolute database path. The path is
/// percent-encoded byte-wise (Unicode, spaces, `#`, `?`, `%` all survive),
/// `mode=rwc` is used only for the first-run bootstrap, and afterwards
/// `mode=rw` refuses to create a replacement file. WAL, a 5000 ms busy
/// timeout and enforced foreign keys are always requested.
pub fn url(path: &Path, first_run: bool) -> Result<String, StandaloneError> {
    if !path.is_absolute() {
        return Err(StandaloneError::InvalidDatabase);
    }
    let text = path.to_str().ok_or(StandaloneError::InvalidDatabase)?;
    #[cfg(windows)]
    let text = text.replace('\\', "/");
    #[cfg(not(windows))]
    let text = text.to_owned();

    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    let mode = if first_run { "rwc" } else { "rw" };
    Ok(format!(
        "sqlite://{encoded}?mode={mode}&journal_mode=wal&busy_timeout=5000&foreign_keys=on"
    ))
}

/// Read-only variant of [`url`] for private snapshot files: the export
/// child may read its snapshot but never write through the framework
/// connection.
pub fn read_only_url(path: &Path) -> Result<String, StandaloneError> {
    Ok(url(path, false)?.replace("mode=rw&", "mode=ro&"))
}

/// Consistent snapshot of `source` (WAL pages included, via SQLite's
/// backup API) at `destination`: backed up to a private sibling temp file,
/// verified (integrity + foreign keys), synced, then renamed into place.
/// `destination` must not already exist; on any failure the temp file is
/// removed and the source is left untouched, so disk-full during an
/// upgrade is recoverable by simply retrying.
pub fn snapshot(source: &Path, destination: &Path) -> Result<(), StandaloneError> {
    snapshot_inner(source, destination).map_err(|_| StandaloneError::SnapshotFailed)
}

fn snapshot_inner(source: &Path, destination: &Path) -> Result<(), StandaloneError> {
    if fs::symlink_metadata(destination).is_ok() {
        return Err(StandaloneError::SnapshotFailed);
    }
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    // The snapshot holds a full copy of the database: its directory is
    // private (0700 on Unix) before anything is written into it.
    settings::ensure_private_dir(parent).map_err(|_| StandaloneError::SnapshotFailed)?;

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let temp = parent.join(format!(
        ".{}.tmp-{}-{}",
        destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| -> Result<(), StandaloneError> {
        // Create the temp file private from the start (0600 on Unix) so the
        // backup never sits at umask-default permissions; it is re-tightened
        // before the rename below. Windows relies on the parent dir's ACLs.
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&temp).map_err(|_| StandaloneError::SnapshotFailed)?;

        let source_conn = open_read_write(source)?;
        source_conn
            .backup(rusqlite::MAIN_DB, &temp, None::<fn(Progress)>)
            .map_err(|_| StandaloneError::SnapshotFailed)?;
        drop(source_conn);

        let check_conn = open_read_write(&temp)?;
        verify_database(&check_conn)?;
        drop(check_conn);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))
                .map_err(|_| StandaloneError::SnapshotFailed)?;
        }
        fs::File::open(&temp)?.sync_all()?;
        if fs::symlink_metadata(destination).is_ok() {
            return Err(StandaloneError::SnapshotFailed);
        }
        fs::rename(&temp, destination)?;
        sync_dir(parent);
        Ok(())
    })();

    if result.is_err() {
        remove_database_files(&temp);
    }
    result
}

/// Bootstrap or upgrade the file database in place: a missing database on
/// a ready install (or with recovery metadata) is fatal and never silently
/// replaced by a blank one (a missing configured volume is indistinguishable
/// and equally fatal); pending migrations run only behind a verified
/// snapshot; an interrupted migration refuses to open again automatically.
pub fn initialize(paths: &Paths, child: &ChildConfig) -> Result<(), StandaloneError> {
    initialize_inner(paths, child, None)
}

/// Initialize the live database for a self-update handoff, reusing the
/// attempt's already-verified snapshot instead of taking a second copy.
/// Missing data, a non-ready installation, an unfinished recovery or an
/// invalid snapshot are refused before any bootstrap or migration.
pub fn initialize_for_update(paths: &Paths, child: &ChildConfig, snapshot: &Path) -> Result<(), StandaloneError> {
    initialize_inner(paths, child, Some(snapshot))
}

fn initialize_inner(paths: &Paths, child: &ChildConfig, update_snapshot: Option<&Path>) -> Result<(), StandaloneError> {
    let state = settings::installation_state(&paths.config)?;
    let database_exists = fs::symlink_metadata(&paths.database).is_ok();
    let recovery = read_recovery(paths)?;

    if let Some(snapshot) = update_snapshot {
        if !database_exists {
            return Err(StandaloneError::DatabaseMissing);
        }
        if state != InstallationState::Ready {
            return Err(StandaloneError::InvalidDatabase);
        }
        if recovery.as_ref().is_some_and(|recovery| recovery.state != "complete") {
            return Err(StandaloneError::UpgradeInterrupted);
        }
        verify_snapshot(snapshot)?;
    }

    if !database_exists {
        if state == InstallationState::Ready || recovery.is_some() {
            return Err(StandaloneError::DatabaseMissing);
        }
        return bootstrap_fresh(paths, child);
    }

    if recovery.as_ref().is_some_and(|recovery| recovery.state == "migrating") {
        return Err(StandaloneError::UpgradeInterrupted);
    }

    let conn = open_read_write(&paths.database)?;
    let ran = ran_migrations(&conn)?;
    drop(conn);
    refuse_unknown(&ran)?;
    let pending = pending_migrations(&ran);

    if pending.is_empty() {
        verify_database(&open_read_write(&paths.database)?)?;
        settings::ensure_installation(&paths.config)?;
        run_child(
            paths,
            child,
            "standalone:init",
            &[],
            false,
            StandaloneError::MigrationFailed,
        )?;
        verify_bootstrapped(paths)?;
        write_recovery(
            paths,
            "complete",
            ran.last().cloned(),
            recovery
                .as_ref()
                .and_then(|recovery| recovery.snapshot.clone())
                .map(PathBuf::from),
        )?;
        settings::mark_installation_ready(&paths.config)?;
        return Ok(());
    }

    settings::ensure_installation(&paths.config)?;
    let old_version = ran.last().cloned();
    let snapshot_path = if let Some(snapshot) = update_snapshot {
        snapshot.to_path_buf()
    } else {
        match &recovery {
            Some(recovery) if recovery.state == "snapshotted" => {
                let snapshot_path = recovery
                    .snapshot
                    .as_ref()
                    .map(PathBuf::from)
                    .ok_or(StandaloneError::SnapshotFailed)?;
                // Resume only behind the already-verified snapshot.
                verify_database(&open_read_write(&snapshot_path)?)?;
                snapshot_path
            }
            _ => {
                let destination = unique_snapshot_path(paths);
                snapshot(&paths.database, &destination)?;
                destination
            }
        }
    };

    write_recovery(paths, "snapshotted", old_version.clone(), Some(snapshot_path.clone()))?;
    write_recovery(paths, "migrating", old_version.clone(), Some(snapshot_path.clone()))?;
    run_child(
        paths,
        child,
        "migrate",
        &["--force"],
        false,
        StandaloneError::MigrationFailed,
    )?;
    run_child(
        paths,
        child,
        "standalone:init",
        &[],
        false,
        StandaloneError::MigrationFailed,
    )?;
    verify_bootstrapped(paths)?;
    write_recovery(paths, "complete", old_version, Some(snapshot_path))?;
    settings::mark_installation_ready(&paths.config)?;
    Ok(())
}

/// Migrate + initialize a brand-new database file for workspace
/// restore staging: the Plan 03 bootstrap sequence, but without the
/// recovery-file and installation-ready bookkeeping that belong to the
/// live database at `paths` (staging shares the destination config and
/// backups dir, so those writes would corrupt the live records).
pub fn bootstrap_fresh_at(paths: &Paths, child: &ChildConfig) -> Result<(), StandaloneError> {
    if let Some(parent) = paths.database.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(&paths.backups)?;
    settings::ensure_installation(&paths.config)?;
    run_child(
        paths,
        child,
        "migrate",
        &["--force"],
        true,
        StandaloneError::MigrationFailed,
    )?;
    run_child(
        paths,
        child,
        "standalone:init",
        &[],
        false,
        StandaloneError::MigrationFailed,
    )?;
    verify_bootstrapped(paths)
}

fn bootstrap_fresh(paths: &Paths, child: &ChildConfig) -> Result<(), StandaloneError> {
    if let Some(parent) = paths.database.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(&paths.backups)?;
    settings::ensure_installation(&paths.config)?;

    run_child(
        paths,
        child,
        "migrate",
        &["--force"],
        true,
        StandaloneError::MigrationFailed,
    )?;
    run_child(
        paths,
        child,
        "standalone:init",
        &[],
        false,
        StandaloneError::MigrationFailed,
    )?;
    verify_bootstrapped(paths)?;
    write_recovery(paths, "complete", Some(last_embedded()), None)?;
    settings::mark_installation_ready(&paths.config)?;
    Ok(())
}

fn last_embedded() -> String {
    EMBEDDED_MIGRATIONS.last().expect("embedded migrations").to_string()
}

fn run_child(
    paths: &Paths,
    child: &ChildConfig,
    command: &str,
    args: &[&str],
    first_run: bool,
    failure: StandaloneError,
) -> Result<(), StandaloneError> {
    let config = child.with_database_url(url(&paths.database, first_run)?);
    let mut process = child::run(command, args, &config)?;
    let status = process.wait()?;
    if !status.success() {
        return Err(failure);
    }
    Ok(())
}

fn verify_bootstrapped(paths: &Paths) -> Result<(), StandaloneError> {
    let conn = open_read_write(&paths.database)?;
    verify_database(&conn)?;
    let ran = ran_migrations(&conn)?;
    refuse_unknown(&ran)?;
    if ran.len() != EMBEDDED_MIGRATIONS.len() || !pending_migrations(&ran).is_empty() {
        return Err(StandaloneError::InvalidDatabase);
    }
    let owner: Option<i64> = conn
        .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
            row.get(0)
        })
        .ok();
    if owner.is_none() {
        return Err(StandaloneError::InvalidDatabase);
    }
    Ok(())
}

fn refuse_unknown(ran: &[String]) -> Result<(), StandaloneError> {
    let embedded: BTreeSet<&str> = EMBEDDED_MIGRATIONS.iter().copied().collect();
    if ran.iter().any(|name| !embedded.contains(name.as_str())) {
        return Err(StandaloneError::NewerSchema);
    }
    Ok(())
}

fn pending_migrations(ran: &[String]) -> Vec<&'static str> {
    EMBEDDED_MIGRATIONS
        .iter()
        .copied()
        .filter(|name| !ran.iter().any(|done| done == name))
        .collect()
}

/// Truly non-mutating reader: immutable URI prevents SQLite from creating
/// `-wal`/`-shm` sidecars merely by inspecting a WAL database while previewing
/// or validating refusal conditions.
fn open_immutable_read_only(path: &Path) -> Result<Connection, StandaloneError> {
    if !path.is_absolute() {
        return Err(StandaloneError::InvalidDatabase);
    }
    let text = path.to_str().ok_or(StandaloneError::InvalidDatabase)?;
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    let uri = format!("file:{encoded}?mode=ro&immutable=1");
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let listed: String = conn
        .query_row("PRAGMA database_list", [], |row| row.get(2))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let canonical = |candidate: &Path| fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    if canonical(Path::new(&listed)) != canonical(path) {
        return Err(StandaloneError::InvalidDatabase);
    }
    Ok(conn)
}

/// Open read-write (never create) and prove SQLite opened exactly `path`
/// via `PRAGMA database_list`, on every OS.
fn open_read_write(path: &Path) -> Result<Connection, StandaloneError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let listed: String = conn
        .query_row("PRAGMA database_list", [], |row| row.get(2))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let canonical = |candidate: &Path| fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    if canonical(Path::new(&listed)) != canonical(path) {
        return Err(StandaloneError::InvalidDatabase);
    }
    Ok(conn)
}

fn verify_database(conn: &Connection) -> Result<(), StandaloneError> {
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    if integrity != "ok" {
        return Err(StandaloneError::InvalidDatabase);
    }
    let mut stmt = conn
        .prepare("PRAGMA foreign_key_check")
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let mut rows = stmt.query([]).map_err(|_| StandaloneError::InvalidDatabase)?;
    if rows.next().map_err(|_| StandaloneError::InvalidDatabase)?.is_some() {
        return Err(StandaloneError::InvalidDatabase);
    }
    Ok(())
}

fn ran_migrations(conn: &Connection) -> Result<Vec<String>, StandaloneError> {
    let has_table: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'migrations'",
            [],
            |row| row.get(0),
        )
        .ok();
    if has_table.is_none() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare("SELECT migration FROM migrations ORDER BY id")
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|_| StandaloneError::InvalidDatabase)
}

fn unique_snapshot_path(paths: &Paths) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let mut destination = paths
        .backups
        .join(format!("database-{}-{}.sqlite", nanos, std::process::id()));
    let mut attempt = 0;
    while fs::symlink_metadata(&destination).is_ok() {
        attempt += 1;
        destination = paths
            .backups
            .join(format!("database-{}-{}-{attempt}.sqlite", nanos, std::process::id()));
    }
    destination
}

fn remove_database_files(path: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
        let _ = fs::remove_file(candidate);
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

#[derive(Serialize, Deserialize)]
struct RecoveryFile {
    version: u32,
    state: String,
    old_version: Option<String>,
    database: String,
    snapshot: Option<String>,
}

/// The snapshot recorded by an interrupted upgrade, if any. This is the
/// only snapshot a supervisor may offer for restore: never a directory scan.
pub fn recorded_snapshot(paths: &Paths) -> Result<Option<PathBuf>, StandaloneError> {
    Ok(read_recovery(paths)?.and_then(|recovery| recovery.snapshot.map(PathBuf::from)))
}

/// Clear the update attempt's completed snapshot reference after success.
/// Only a completed record for this database pointing at exactly `snapshot`
/// is touched; any other reference and the snapshot file itself stay intact.
pub fn forget_update_snapshot(paths: &Paths, snapshot: &Path) -> Result<(), StandaloneError> {
    let Some(mut recovery) = read_recovery(paths)? else {
        return Ok(());
    };
    let matches = recovery.state == "complete"
        && Path::new(&recovery.database) == paths.database.as_path()
        && recovery
            .snapshot
            .as_deref()
            .is_some_and(|recorded| Path::new(recorded) == snapshot);
    if !matches {
        return Ok(());
    }
    recovery.snapshot = None;
    write_recovery_file(paths, &recovery)
}

/// Verify a recorded snapshot file (integrity + foreign keys) before it
/// is ever offered as a restore point.
pub fn verify_snapshot(path: &Path) -> Result<(), StandaloneError> {
    verify_database(&open_read_write(path)?)
}

/// Strict read-only validation of the database recovery record before any
/// recovery mutation: malformed records or records naming another database
/// fail closed instead of surfacing only after paths were switched.
pub fn validate_update_recovery(paths: &Paths) -> Result<(), StandaloneError> {
    if let Some(recovery) = read_recovery(paths)?
        && Path::new(&recovery.database) != paths.database.as_path()
    {
        return Err(StandaloneError::InvalidDatabase);
    }
    Ok(())
}

/// After offline recovery restores the verified pre-migration database,
/// settle an interrupted migration record for this database so the next
/// normal boot can verify and start it instead of refusing forever.
pub fn reset_update_recovery(paths: &Paths) -> Result<(), StandaloneError> {
    let Some(mut recovery) = read_recovery(paths)? else {
        return Ok(());
    };
    if Path::new(&recovery.database) != paths.database.as_path() {
        return Err(StandaloneError::InvalidDatabase);
    }
    if recovery.state != "complete" {
        recovery.state = "complete".to_owned();
        recovery.snapshot = None;
        write_recovery_file(paths, &recovery)?;
    }
    Ok(())
}

fn recovery_path(paths: &Paths) -> PathBuf {
    paths.backups.join(RECOVERY_FILE)
}

fn read_recovery(paths: &Paths) -> Result<Option<RecoveryFile>, StandaloneError> {
    let path = recovery_path(paths);
    if fs::symlink_metadata(&path).is_err() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)?;
    let recovery: RecoveryFile = serde_json::from_str(&text).map_err(|_| StandaloneError::InvalidDatabase)?;
    if recovery.version != 1 {
        return Err(StandaloneError::InvalidDatabase);
    }
    Ok(Some(recovery))
}

fn write_recovery(
    paths: &Paths,
    state: &str,
    old_version: Option<String>,
    snapshot: Option<PathBuf>,
) -> Result<(), StandaloneError> {
    let recovery = RecoveryFile {
        version: 1,
        state: state.to_owned(),
        old_version,
        database: paths.database.to_string_lossy().into_owned(),
        snapshot: snapshot.map(|path| path.to_string_lossy().into_owned()),
    };
    write_recovery_file(paths, &recovery)
}

fn write_recovery_file(paths: &Paths, recovery: &RecoveryFile) -> Result<(), StandaloneError> {
    let mut bytes = serde_json::to_vec_pretty(recovery).map_err(|_| StandaloneError::InvalidDatabase)?;
    bytes.push(b'\n');
    Ok(settings::write_private_atomic(&recovery_path(paths), &bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encodes_unicode_space_hash_query_and_percent() {
        let path = Path::new("/tmp/ünïcode home #1/database?.sqlite");
        let url = url(path, false).expect("url");
        assert!(url.starts_with("sqlite://"), "{url}");
        assert!(url.contains("%23"), "hash encoded: {url}");
        assert!(url.contains("%20"), "space encoded: {url}");
        assert!(url.contains("%C3%BC"), "unicode encoded: {url}");
        assert!(url.contains("%3F"), "query delimiter encoded: {url}");
        assert!(url.contains("mode=rw&"), "query follows path: {url}");
    }

    #[test]
    fn url_uses_rwc_only_on_first_run_and_rejects_relative() {
        let path = Path::new("/tmp/data/database.sqlite");
        assert!(url(path, true).expect("url").contains("mode=rwc"));
        assert!(url(path, false).expect("url").contains("mode=rw&"));
        assert!(url(Path::new("relative/database.sqlite"), false).is_err());
    }

    #[test]
    fn pending_and_unknown_classification() {
        let ran: Vec<String> = EMBEDDED_MIGRATIONS[..2].iter().map(|name| (*name).to_owned()).collect();
        refuse_unknown(&ran).expect("known prefix");
        assert_eq!(pending_migrations(&ran).len(), EMBEDDED_MIGRATIONS.len() - 2);
        let mut future = ran.clone();
        future.push("2099_01_01_000000_future".to_owned());
        assert!(matches!(refuse_unknown(&future), Err(StandaloneError::NewerSchema)));
    }

    #[test]
    fn interrupted_migration_refuses_to_reopen() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("data");
        let paths = crate::standalone::Paths {
            config: dir.path().join("config"),
            data: root.clone(),
            cache: dir.path().join("cache"),
            logs: dir.path().join("logs"),
            database: root.join("database.sqlite"),
            browser_profile: root.join("browser-profile"),
            documents: root.join("documents"),
            media: root.join("intro_media"),
            backups: root.join("backups"),
        };
        fs::create_dir_all(&paths.backups)?;
        fs::write(&paths.database, b"")?;
        write_recovery(
            &paths,
            "migrating",
            None,
            Some(paths.backups.join("database-old.sqlite")),
        )?;

        let child = ChildConfig {
            executable: PathBuf::from("cv-rust"),
            runtime: dir.path().to_path_buf(),
            config_file: paths.config.join("child.json"),
            overrides: Vec::new(),
        };
        assert!(matches!(
            initialize(&paths, &child),
            Err(StandaloneError::UpgradeInterrupted)
        ));
        Ok(())
    }

    #[test]
    fn snapshot_round_trip_on_scratch_database() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.sqlite");
        let conn = Connection::open(&source)?;
        conn.execute_batch("CREATE TABLE notes (body TEXT); INSERT INTO notes VALUES ('x')")?;
        drop(conn);

        let destination = dir.path().join("snapshot.sqlite");
        snapshot(&source, &destination)?;
        let restored = open_read_write(&destination)?;
        let body: String = restored.query_row("SELECT body FROM notes", [], |row| row.get(0))?;
        assert_eq!(body, "x");
        // A second snapshot onto the same destination is refused.
        assert!(matches!(
            snapshot(&source, &destination),
            Err(StandaloneError::SnapshotFailed)
        ));
        Ok(())
    }
}
