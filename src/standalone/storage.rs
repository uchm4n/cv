use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::settings::{self, PathOverrides};
use super::{Paths, Roots, Settings, StandaloneError, database};
use crate::services::browser;

type Result<T> = std::result::Result<T, StandaloneError>;
pub(crate) const JOURNAL: &str = "storage-move.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    Data,
    Database,
    Cache,
    BrowserProfile,
    Documents,
}

impl StorageKind {
    pub(super) fn path(self, paths: &Paths) -> &Path {
        match self {
            Self::Data => &paths.data,
            Self::Database => &paths.database,
            Self::Cache => &paths.cache,
            Self::BrowserProfile => &paths.browser_profile,
            Self::Documents => &paths.documents,
        }
    }

    fn override_path(self, paths: &mut PathOverrides) -> &mut Option<PathBuf> {
        match self {
            Self::Data => &mut paths.data,
            Self::Database => &mut paths.database,
            Self::Cache => &mut paths.cache,
            Self::BrowserProfile => &mut paths.browser_profile,
            Self::Documents => &mut paths.documents,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    kind: StorageKind,
    revision: u64,
    source: PathBuf,
    old: PathOverrides,
    new: PathOverrides,
    stage: PathBuf,
}

fn unsafe_path() -> StandaloneError {
    io::Error::new(ErrorKind::InvalidInput, "unsafe storage path").into()
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) if linked(&meta) => Err(unsafe_path()),
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// Resolve even missing leaves against their nearest real ancestor.
pub(super) fn checked(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(unsafe_path());
    }
    let mut existing = path;
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        #[cfg(target_os = "macos")]
        if matches!(ancestor.to_str(), Some("/var" | "/tmp")) {
            continue;
        }
        if metadata(ancestor)?.is_none() {
            existing = ancestor.parent().ok_or_else(unsafe_path)?;
            break;
        }
    }
    let mut resolved = existing.canonicalize()?;
    if existing != path {
        resolved.push(path.strip_prefix(existing).map_err(|_| unsafe_path())?);
    }
    Ok(resolved)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn check_db(path: &Path) -> Result<()> {
    checked(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        metadata(&sidecar(path, suffix))?;
    }
    Ok(())
}

fn journal(config: &Path) -> Result<Option<Journal>> {
    let file = config.join(JOURNAL);
    let Some(meta) = metadata(&file)? else { return Ok(None) };
    if !meta.is_file() || meta.len() > 128 * 1024 {
        return Err(unsafe_path());
    }
    let record: Journal = serde_json::from_slice(&fs::read(&file)?).map_err(|_| unsafe_path())?;
    let mut expected = record.old.clone();
    *record.kind.override_path(&mut expected) = Some(record.stage.clone());
    if expected != record.new
        || overlaps(&record.source, &record.stage)
        || [&record.source, &record.stage]
            .iter()
            .any(|p| !p.is_absolute() || p.components().any(|c| c == Component::ParentDir))
    {
        return Err(unsafe_path());
    }
    Ok(Some(record))
}

/// An interrupted provisional boot never admitted writers. Restore only
/// bootstrap-owned paths, never paths from the diagnostic journal.
pub(super) fn rollback(config: &Path) -> Result<bool> {
    let record = journal(config)?;
    let mut current = match Settings::load(config) {
        Err(error) if error.kind() == ErrorKind::NotFound && record.is_none() => return Ok(false),
        result => result?,
    };
    let rolled_back = if let Some(previous) = current.pending_storage.take() {
        if let Some(record) = &record
            && (record.old != previous
                || record.new != current.paths
                || record.revision.checked_add(1) != Some(current.revision))
        {
            return Err(unsafe_path());
        }
        current.paths = previous;
        current.write(config, current.revision)?;
        sync(config)?;
        true
    } else {
        false
    };
    if record.is_some() {
        complete(config)?;
    }
    Ok(rolled_back)
}

/// Validate the staged settings without retiring rollback information.
pub fn recover(config: &Path) -> Result<()> {
    let Some(record) = journal(config)? else {
        if Settings::load(config)?.pending_storage.is_some() {
            return Err(unsafe_path());
        }
        return Ok(());
    };
    let current = Settings::load(config)?;
    if current.paths == record.new
        && current.pending_storage.as_ref() == Some(&record.old)
        && record.revision.checked_add(1) == Some(current.revision)
    {
        let mut trusted = current.paths;
        let selected = record.kind.override_path(&mut trusted).take().ok_or_else(unsafe_path)?;
        checked(&selected)?;
        if record.kind != StorageKind::Database && !selected.is_dir() {
            return Err(unsafe_path());
        }
        if record.kind == StorageKind::Data {
            for (name, required) in [
                ("browser-profile", trusted.browser_profile.is_none()),
                ("intro_media", trusted.media.is_none()),
                ("documents", trusted.documents.is_none()),
                ("backups", false),
                ("apply", false),
                ("runtime", false),
            ] {
                let existing = metadata(&selected.join(name))?;
                if existing.map_or(required, |m| !m.is_dir()) {
                    return Err(unsafe_path());
                }
            }
            if trusted.database.is_none() {
                let db = selected.join("database.sqlite");
                check_db(&db)?;
                database::verify_snapshot(&db)?;
            }
        } else if record.kind == StorageKind::Database {
            check_db(&selected)?;
            database::verify_snapshot(&selected)?;
        }
    } else {
        return Err(unsafe_path());
    }
    Ok(())
}

pub(super) fn cutover(config: &Path, current: &mut Settings) -> Result<()> {
    if current.pending_storage.take().is_none() {
        return Ok(());
    }
    current.write(config, current.revision)?;
    current.revision += 1;
    sync(config)?;
    complete(config)
}

fn complete(config: &Path) -> Result<()> {
    fs::remove_file(config.join(JOURNAL))?;
    sync(config)?;
    Ok(())
}

fn closed_profile(profile: &Path) -> Result<()> {
    for marker in [
        "SingletonLock",
        "SingletonCookie",
        "SingletonSocket",
        "lockfile",
        "DevToolsActivePort",
    ] {
        if metadata(&profile.join(marker))?.is_some() {
            return Err(unsafe_path());
        }
    }
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .map_err(|_| unsafe_path())?;
    let identity = browser::identity_path(profile);
    if metadata(&identity)?.is_some() {
        let owner: browser::BrowserIdentity =
            serde_json::from_slice(&fs::read(identity)?).map_err(|_| unsafe_path())?;
        if system
            .process(sysinfo::Pid::from_u32(owner.pid))
            .is_some_and(|p| p.start_time() == owner.started)
        {
            return Err(unsafe_path());
        }
    }
    if system.processes().values().any(|process| {
        process.cmd().iter().any(|arg| {
            arg.to_string_lossy()
                .strip_prefix("--user-data-dir=")
                .is_some_and(|value| Path::new(value) == profile)
        })
    }) {
        return Err(unsafe_path());
    }
    Ok(())
}

/// Called only after the supervisor has revoked admissions and drained its generation.
pub fn relocate(kind: StorageKind, destination: &Path, paths: &Paths) -> Result<Paths> {
    relocate_at(kind, destination, paths, Settings::load(&paths.config)?)
}

pub(super) fn relocate_at(
    kind: StorageKind,
    destination: &Path,
    paths: &Paths,
    mut settings: Settings,
) -> Result<Paths> {
    require_idle(paths)?;
    let roots = Roots {
        config: paths.config.clone(),
        data: paths.data.clone(),
        cache: paths.cache.clone(),
        logs: paths.logs.clone(),
    };
    if settings.pending_storage.is_some() || Paths::resolve(&roots, &settings)? != *paths {
        return Err(StandaloneError::RevisionConflict);
    }
    let target = checked(destination)?;
    if metadata(destination)?.is_some() || !destination.parent().is_some_and(Path::is_dir) {
        return Err(unsafe_path());
    }
    for root in [
        &paths.config,
        &paths.data,
        &paths.cache,
        &paths.logs,
        &paths.database,
        &paths.documents,
        &paths.browser_profile,
        &paths.media,
        &paths.backups,
    ] {
        if overlaps(&target, &checked(root)?) {
            return Err(unsafe_path());
        }
    }
    let old = settings.paths.clone();
    settings.pending_storage = Some(old.clone());
    *kind.override_path(&mut settings.paths) = Some(destination.to_path_buf());
    let next = Paths::resolve(&roots, &settings)?;
    if paths.browser_profile != next.browser_profile {
        for sidecar in [
            browser::identity_path(&next.browser_profile),
            browser::identity_lock_path(&next.browser_profile),
        ] {
            if metadata(&sidecar)?.is_some() {
                return Err(unsafe_path());
            }
        }
    }
    let profile = checked(&paths.browser_profile)?.starts_with(checked(kind.path(paths))?);
    let _guard = if profile {
        metadata(&browser::identity_lock_path(&paths.browser_profile))?;
        let guard = browser::lock_identity_file(&paths.browser_profile).map_err(|_| unsafe_path())?;
        closed_profile(&paths.browser_profile)?;
        Some(guard)
    } else {
        None
    };
    let record = Journal {
        kind,
        source: kind.path(paths).to_owned(),
        revision: settings.revision,
        old,
        new: settings.paths.clone(),
        stage: destination.to_owned(),
    };
    let journal = paths.config.join(JOURNAL);
    settings::write_private_atomic(&journal, &serde_json::to_vec(&record).map_err(io::Error::other)?)?;
    // The new tree itself is the stage: exclusive creation, never merged,
    // and invisible to services until the atomic settings revision swap.
    let result = (|| {
        if kind != StorageKind::Database {
            copy_roots(kind, paths, &next)?;
        }
        if paths.database != next.database {
            snapshot_with_sync(&paths.database, &next.database, sync)?;
        }
        if profile {
            closed_profile(&paths.browser_profile)?;
        }
        sync(destination.parent().ok_or_else(unsafe_path)?)?;
        settings.write(&paths.config, record.revision)?;
        Ok(next)
    })();
    if result.is_err() {
        complete(&paths.config)?;
    }
    result
}

pub(super) fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn sync(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}

fn snapshot_with_sync(
    source: &Path,
    destination: &Path,
    sync_parent: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<()> {
    check_db(source)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        if metadata(&sidecar(destination, suffix))?.is_some() {
            return Err(unsafe_path());
        }
    }
    // snapshot tightens its parent permissions; never chmod a user folder.
    let dir = destination
        .parent()
        .ok_or_else(unsafe_path)?
        .join(format!(".cv-snapshot-{}", std::process::id()));
    private_dir(&dir)?;
    let stage = dir.join("database.sqlite");
    database::snapshot(source, &stage)?;
    fs::hard_link(&stage, destination)?;
    fs::remove_file(stage)?;
    fs::remove_dir(dir)?;
    database::verify_snapshot(destination)?;
    sync_parent(destination.parent().ok_or_else(unsafe_path)?)?;
    Ok(())
}

fn copy_roots(kind: StorageKind, paths: &Paths, next: &Paths) -> Result<()> {
    let source = kind.path(paths);
    let dest = kind.path(next);
    let sidecars = ["-wal", "-shm", "-journal"].map(|suffix| sidecar(&paths.database, suffix));
    let mut pinned = vec![
        checked(&paths.config)?,
        checked(&paths.logs)?,
        checked(&paths.database)?,
    ];
    for path in sidecars {
        pinned.push(checked(&path)?);
    }
    for (a, b) in [
        (&paths.cache, &next.cache),
        (&paths.documents, &next.documents),
        (&paths.media, &next.media),
        (&paths.browser_profile, &next.browser_profile),
        (&paths.backups, &next.backups),
    ] {
        if a == b {
            pinned.push(checked(a)?);
        }
    }
    let source = checked(source)?;
    if pinned.iter().any(|p| source.starts_with(p)) {
        return Err(unsafe_path());
    }
    if kind != StorageKind::Data {
        return tree(&source, dest, &pinned);
    }
    let mut copies = Vec::new();
    for (from, to) in [
        (&paths.documents, &next.documents),
        (&paths.media, &next.media),
        (&paths.browser_profile, &next.browser_profile),
        (&paths.backups, &next.backups),
        (&source.join("runtime"), &dest.join("runtime")),
        (&source.join("apply"), &dest.join("apply")),
    ] {
        if from == to {
            continue;
        }
        let from = checked(from)?;
        if pinned.iter().any(|p| from.starts_with(p)) {
            return Err(unsafe_path());
        }
        if metadata(&from)?.is_some() {
            copies.push((from, to.clone()));
        } else if [&next.documents, &next.media, &next.browser_profile].contains(&to) {
            return Err(unsafe_path());
        }
    }
    private_dir(dest)?;
    for (from, to) in copies {
        tree(&from, &to, &pinned)?;
    }
    sync(dest)?;
    Ok(())
}

fn names(dir: &Path, pinned: &[PathBuf]) -> Result<Vec<std::ffi::OsString>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !pinned.contains(&entry.path()) {
            files.push(entry.file_name());
        }
    }
    files.sort();
    Ok(files)
}

fn tree(source: &Path, dest: &Path, pinned: &[PathBuf]) -> Result<()> {
    if !metadata(source)?.is_some_and(|m| m.is_dir()) {
        return Err(unsafe_path());
    }
    private_dir(dest)?;
    let entries = names(source, pinned)?;
    for name in &entries {
        let from = source.join(name);
        let to = dest.join(name);
        let meta = metadata(&from)?.ok_or_else(unsafe_path)?;
        if meta.is_dir() {
            tree(&from, &to, pinned)?;
        } else if meta.is_file() {
            let mut options = File::options();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut output = options.create_new(true).write(true).open(&to)?;
            let bytes = io::copy(&mut File::open(&from)?, &mut output)?;
            output.sync_all()?;
            if bytes != meta.len() || digest(&from)? != digest(&to)? {
                return Err(unsafe_path());
            }
        } else {
            return Err(unsafe_path());
        }
    }
    if names(dest, &[])? != entries || names(source, pinned)? != entries {
        return Err(unsafe_path());
    }
    sync(dest)?;
    Ok(())
}

pub(super) fn digest(path: &Path) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(hash.finalize().into())
}

// A cache-looking filename alone is not proof of ownership. Bind each
// relative name to the exact bytes generated by a standalone writer.
fn receipt_path(config: &Path, path: &Path) -> Option<PathBuf> {
    let dir = path.parent()?.file_name()?.to_str()?;
    let name = path.file_name()?.to_str()?;
    Some(config.join("cache-receipts").join(format!("{dir}-{name}")))
}

fn receipt(config: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let marker = receipt_path(config, path).ok_or_else(unsafe_path)?;
    checked(&marker)?;
    settings::write_private_atomic(&marker, &Sha256::digest(bytes))?;
    Ok(())
}

pub(crate) fn generated(path: &Path, bytes: &[u8]) {
    if let Some(config) = crate::config::services::local_config_dir() {
        let _ = receipt(&config, path, bytes);
    }
}

fn owned(config: &Path, path: &Path) -> Option<(PathBuf, u64)> {
    let marker = receipt_path(config, path)?;
    checked(path).ok()?;
    checked(&marker).ok()?;
    let meta = metadata(path).ok()??;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return None;
        }
    }
    let proof = metadata(&marker).ok()??;
    if !meta.is_file() || !proof.is_file() || proof.len() != 32 || fs::read(&marker).ok()? != digest(path).ok()? {
        return None;
    }
    Some((marker, meta.len()))
}

pub(crate) fn discard(config: &Path, path: &Path) -> io::Result<u64> {
    let Some((marker, size)) = owned(config, path) else {
        return Ok(0);
    };
    fs::remove_file(path)?;
    let _ = fs::remove_file(marker);
    Ok(size)
}

pub(crate) fn discard_expired_picker(config: &Path, path: &Path, now: i64) -> io::Result<u64> {
    if !path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        || owned(config, path).is_none()
        || !crate::support::picker::expired(path, now)
    {
        return Ok(0);
    }
    // Recheck ownership when unlinking. A changed or linked record
    // cannot authorize eviction of its still-valid body.
    let bytes = discard(config, path)?;
    if bytes == 0 {
        return Ok(0);
    }
    Ok(bytes + discard(config, &path.with_extension("body"))?)
}

fn require_idle(paths: &Paths) -> Result<()> {
    if metadata(&paths.config.join(super::control::ACTIVE_GENERATION_FILE))?.is_some()
        || metadata(&paths.config.join(JOURNAL))?.is_some()
        || metadata(&paths.config.join(super::restore::JOURNAL_FILE))?.is_some()
    {
        return Err(StandaloneError::AlreadyRunning);
    }
    Ok(())
}

pub fn clear_cache(paths: &Paths) -> Result<u64> {
    require_idle(paths)?;
    checked(&paths.cache)?;
    checked(&paths.config.join("cache-receipts"))?;
    check_db(&paths.database)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs() as i64;
    let mut cleared = 0;
    for name in ["favicons", "cv", "cover-letter", "picker"] {
        let dir = paths.cache.join(name);
        if !matches!(metadata(&dir), Ok(Some(m)) if m.is_dir()) {
            continue;
        }
        if [
            &paths.documents,
            &paths.database,
            &paths.browser_profile,
            &paths.media,
            &paths.backups,
            &paths.config,
            &paths.logs,
            &paths.data.join("apply"),
        ]
        .iter()
        .any(|root| overlaps(&dir, root))
        {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or_default();
            match name {
                "picker" if ext == "json" => {
                    cleared += discard_expired_picker(&paths.config, &path, now)?;
                }
                "cv" | "cover-letter"
                    if ext == "pdf" && stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    cleared += discard(&paths.config, &path)?;
                }
                "favicons"
                    if stem.parse::<u64>().is_ok() && matches!(ext, "png" | "jpg" | "gif" | "webp" | "ico" | "svg") =>
                {
                    cleared += discard(&paths.config, &path)?;
                }
                _ => {}
            }
        }
    }
    reset_missing_icons(paths).map_err(|_| StandaloneError::InvalidDatabase)?;
    Ok(cleared)
}

fn reset_missing_icons(paths: &Paths) -> rusqlite::Result<()> {
    use rusqlite::{Connection, OpenFlags};
    let mut db = Connection::open_with_flags(&paths.database, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if !db.table_exists(None, "scan_sources")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    let mut stmt = tx.prepare("SELECT id, favicon_path FROM scan_sources WHERE favicon_path IS NOT NULL")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let icons = paths.cache.join("favicons");
    for row in rows {
        let (id, stored) = row?;
        let name = stored.strip_prefix("storage/app/favicons/").unwrap_or(&stored);
        if Path::new(name).file_name().is_some_and(|n| n == name)
            && matches!(metadata(&icons), Ok(Some(m)) if m.is_dir())
            && matches!(metadata(&icons.join(name)), Ok(Some(m)) if m.is_file())
        {
            continue;
        }
        tx.execute(
            "UPDATE scan_sources SET favicon_path=NULL, favicon_type=NULL, favicon_attempted_at=NULL WHERE id=?1",
            [id],
        )?;
    }
    drop(stmt);
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replayed_journal_cannot_rollback_after_cutover() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let roots = Roots {
            config: base.join("config"),
            data: base.join("data"),
            cache: base.join("cache"),
            logs: base.join("logs"),
        };
        Settings::default().write(&roots.config, 0).unwrap();
        let original = Paths::resolve(&roots, &Settings::default()).unwrap();
        fs::create_dir(&original.data).unwrap();
        rusqlite::Connection::open(&original.database)
            .unwrap()
            .execute_batch("CREATE TABLE writes(id INTEGER)")
            .unwrap();
        let next = relocate(StorageKind::Database, &base.join("new.sqlite"), &original).unwrap();
        let journal = roots.config.join(JOURNAL);
        let bytes = fs::read(&journal).unwrap();
        let mut current = Settings::load(&roots.config).unwrap();
        cutover(&roots.config, &mut current).unwrap();
        rusqlite::Connection::open(&next.database)
            .unwrap()
            .execute_batch("INSERT INTO writes VALUES(1)")
            .unwrap();
        fs::write(journal, bytes).unwrap();
        assert!(!rollback(&roots.config).unwrap());
        let active = Paths::resolve(&roots, &Settings::load(&roots.config).unwrap()).unwrap();
        assert_eq!(
            rusqlite::Connection::open(active.database)
                .unwrap()
                .query_row("SELECT COUNT(*) FROM writes", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn publication_requires_database_directory_sync() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.sqlite");
        rusqlite::Connection::open(&source)
            .unwrap()
            .execute_batch("CREATE TABLE sentinel(id INTEGER)")
            .unwrap();
        let parent = dir.path().join("new data");
        fs::create_dir(&parent).unwrap();
        let destination = parent.join("database.sqlite");
        let result = snapshot_with_sync(&source, &destination, |path| {
            assert_eq!(path, parent);
            assert!(destination.is_file());
            Err(io::Error::other("sync failed"))
        });
        assert!(result.is_err());
        database::verify_snapshot(&source).unwrap();
    }

    #[test]
    fn invalid_picker_metadata_cannot_evict_a_live_body() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let picker = dir.path().join("picker");
        fs::create_dir(&picker).unwrap();
        let json = picker.join("0123456789abcdef0123456789abcdef.json");
        let body = json.with_extension("body");
        let expired = br#"{"kind":"html","final_url":"https://example.org","created_at":1}"#;
        fs::write(&body, b"live").unwrap();
        receipt(&config, &body, b"live").unwrap();
        receipt(&config, &json, b"original").unwrap();
        fs::write(&json, expired).unwrap();
        discard_expired_picker(&config, &json, 100000).unwrap();
        assert_eq!(fs::read(&body).unwrap(), b"live");
        #[cfg(unix)]
        {
            let external = dir.path().join("external.json");
            fs::rename(&json, &external).unwrap();
            receipt(&config, &json, expired).unwrap();
            std::os::unix::fs::symlink(&external, &json).unwrap();
            discard_expired_picker(&config, &json, 100000).unwrap();
            assert_eq!(fs::read(&body).unwrap(), b"live");
        }
    }

    #[test]
    fn only_matching_receipts_and_expired_pairs_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let paths = Paths::resolve(
            &Roots {
                config: base.join("config"),
                data: base.join("data"),
                cache: base.join("cache"),
                logs: base.join("logs"),
            },
            &Settings::default(),
        )
        .unwrap();
        for name in ["cv", "picker", "favicons"] {
            fs::create_dir_all(paths.cache.join(name)).unwrap();
        }
        let write = |name: &str, body: &[u8]| {
            let path = paths.cache.join(name);
            fs::write(&path, body).unwrap();
            receipt(&paths.config, &path, body).unwrap();
            path
        };
        let pdf = write("cv/0123456789abcdef.pdf", b"%PDF");
        let user = write("cv/0123456789abcdee.pdf", b"%PDF");
        fs::write(&user, "replaced").unwrap();
        let icon = write("favicons/1.png", b"icon");
        let meta = br#"{"kind":"html","final_url":"https://example.org","created_at":1}"#;
        let expired = write("picker/0123456789abcdef0123456789abcdef.json", meta);
        let body = write("picker/0123456789abcdef0123456789abcdef.body", b"old");
        let live = write(
            "picker/0123456789abcdef0123456789abcdee.json",
            br#"{"kind":"html","final_url":"https://example.org","created_at":4102444800}"#,
        );
        let active = write("picker/0123456789abcdef0123456789abcdee.body", b"live");
        fs::create_dir_all(&paths.data).unwrap();
        rusqlite::Connection::open(&paths.database).unwrap().execute_batch(
            "CREATE TABLE scan_sources(id INTEGER PRIMARY KEY, favicon_path TEXT, favicon_type TEXT, favicon_attempted_at INTEGER);
             INSERT INTO scan_sources VALUES(1,'storage/app/favicons/1.png','image/png',123);").unwrap();
        assert_eq!(clear_cache(&paths).unwrap(), 11 + meta.len() as u64);
        assert!(!pdf.exists() && !icon.exists() && !expired.exists() && !body.exists());
        assert!(user.exists() && live.exists() && active.exists());
    }
}
