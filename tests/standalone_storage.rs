#![cfg(feature = "standalone")]

use app::standalone::{
    Action, Paths, Roots, Settings,
    credentials::{CredentialBackend, FileBackend},
    storage::{self, StorageKind, relocate},
};
use rusqlite::Connection;
use std::fs;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn fixture() -> Result<(tempfile::TempDir, Roots, Paths)> {
    let dir = tempfile::Builder::new().prefix("CV storage ").tempdir()?;
    let base = dir.path().canonicalize()?;
    let roots = Roots {
        config: base.join("config"),
        data: base.join("data"),
        cache: base.join("cache"),
        logs: base.join("logs"),
    };
    let mut settings = Settings::default();
    settings.paths.documents = Some(roots.data.join("intro_media/pinned"));
    settings.write(&roots.config, 0)?;
    let paths = Paths::resolve(&roots, &settings)?;
    for dir in [&paths.documents, &paths.browser_profile, &paths.cache] {
        fs::create_dir_all(dir)?;
    }
    Connection::open(&paths.database)?.execute_batch("CREATE TABLE scan_sources(id INTEGER PRIMARY KEY, favicon_path TEXT, favicon_type TEXT, favicon_attempted_at INTEGER);
    INSERT INTO scan_sources VALUES(1,'storage/app/favicons/1.png','image/png',123);")?;
    Ok((dir, roots, paths))
}

#[test]
fn failed_cross_volume_copy_keeps_original() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let config = roots.config;
    let old_revision = Settings::load(&config)?.revision;
    let original_file = paths.database.clone();
    let expected = b"corrupt snapshot source";
    fs::write(&original_file, expected)?;
    assert!(relocate(StorageKind::Data, &paths.data.with_file_name("failed move"), &paths).is_err());
    assert_eq!(Settings::load(&config)?.revision, old_revision);
    assert_eq!(std::fs::read(&original_file)?, expected);
    storage::recover(&config)?;
    Ok(())
}

#[test]
fn occupied_destination_and_live_profile_refused() -> Result {
    let (_dir, _, paths) = fixture()?;
    let target = paths.data.with_file_name("occupied");
    fs::create_dir(&target)?;
    fs::write(target.join("keep"), "safe")?;
    assert!(relocate(StorageKind::Cache, &target, &paths).is_err());
    assert!(relocate(StorageKind::Data, &paths.data.join("nested"), &paths).is_err());
    fs::write(paths.browser_profile.join("SingletonLock"), "active")?;
    let target = paths.data.with_file_name("new");
    let relocate_live_profile = relocate(StorageKind::BrowserProfile, &target, &paths);
    assert!(relocate_live_profile.is_err());
    assert!(relocate(StorageKind::Data, &target, &paths).is_err());
    assert!(!Action::Relocate(StorageKind::Data).allowed_when_locked());
    assert!(!Action::ClearCache.allowed_when_locked());
    Ok(())
}

#[test]
fn profile_sidecars_are_occupied_destinations() -> Result {
    for suffix in ["json", "lock"] {
        let (_dir, roots, paths) = fixture()?;
        let target = roots.data.with_file_name("CV Browser Profile");
        let sentinel = target.with_file_name(format!(".CV Browser Profile.browser-identity.{suffix}"));
        fs::write(&sentinel, "not ours")?;
        assert!(relocate(StorageKind::BrowserProfile, &target, &paths).is_err());
        assert_eq!(fs::read(sentinel)?, b"not ours");
        assert!(!target.exists());
    }
    Ok(())
}

#[test]
fn pinned_ancestor_cannot_hide_a_default_root() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let mut settings = Settings::load(&roots.config)?;
    settings.paths.documents = Some(paths.data.clone());
    settings.write(&roots.config, settings.revision)?;
    let paths = Paths::resolve(&roots, &settings)?;
    fs::write(paths.media.join("video"), "keep")?;
    let target = roots.data.with_file_name("ambiguous");
    assert!(relocate(StorageKind::Data, &target, &paths).is_err());
    assert!(!target.exists());
    Ok(())
}

#[test]
fn pinned_sibling_cannot_shadow_moving_default_before_staging() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let mut settings = Settings::load(&roots.config)?;
    settings.paths.documents = Some(paths.media.clone());
    settings.write(&roots.config, settings.revision)?;
    let paths = Paths::resolve(&roots, &settings)?;
    let target = roots.data.with_file_name("shadowed");
    assert!(relocate(StorageKind::Data, &target, &paths).is_err());
    assert!(!target.exists());
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn canonical_aliases_cannot_bypass_exclusions_or_profile_guard() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let mut settings = Settings::load(&roots.config)?;
    let alias = |p: &std::path::Path| std::path::Path::new("/").join(p.strip_prefix("/private").unwrap());
    settings.paths.documents = Some(alias(&paths.documents));
    settings.paths.browser_profile = Some(alias(&paths.browser_profile));
    settings.write(&roots.config, settings.revision)?;
    let paths = Paths::resolve(&roots, &settings)?;
    fs::write(paths.browser_profile.join("SingletonLock"), "live")?;
    let target = roots.data.with_file_name("aliased");
    assert!(relocate(StorageKind::Data, &target, &paths).is_err());
    fs::remove_file(paths.browser_profile.join("SingletonLock"))?;
    fs::write(paths.documents.join("private"), "private")?;
    let new = relocate(StorageKind::Data, &target, &paths)?;
    assert!(!new.media.join("pinned").exists());
    Ok(())
}

#[test]
fn clear_ignores_links_and_user_files() -> Result {
    let (_dir, _, paths) = fixture()?;
    let outside_sentinel = paths.documents.join("keep.pdf");
    fs::write(&outside_sentinel, "private")?;
    let cv = paths.cache.join("cv");
    fs::create_dir(&cv)?;
    let user = cv.join("0123456789abcdef.pdf");
    fs::write(&user, "%PDF personal")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_sentinel, cv.join("123456789abcdef0.pdf"))?;
    assert_eq!(storage::clear_cache(&paths)?, 0);
    assert!(outside_sentinel.exists());
    assert!(user.exists());
    assert!(Connection::open(&paths.database)?.query_row(
        "SELECT favicon_path IS NULL AND favicon_attempted_at IS NULL FROM scan_sources",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    Ok(())
}

#[test]
fn live_generation_and_linked_ancestor_block_storage_writes() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let marker = roots.config.join("active-generation");
    fs::write(&marker, "live")?;
    let target = roots.data.with_file_name("target");
    assert!(storage::clear_cache(&paths).is_err());
    assert!(relocate(StorageKind::Documents, &target, &paths).is_err());
    fs::remove_file(marker)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&roots.data, &target)?;
        assert!(relocate(StorageKind::Cache, &target.join("child"), &paths).is_err());
        assert!(!roots.data.join("child").exists());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn crash_recovery_refuses_replaced_database_under_moved_data() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let target = paths.data.with_file_name("swapped");
    let moved = relocate(StorageKind::Data, &target, &paths)?;
    fs::remove_file(&moved.database)?;
    std::os::unix::fs::symlink(&paths.database, &moved.database)?;
    assert!(storage::recover(&roots.config).is_err());
    assert!(roots.config.join("storage-move.json").exists());
    Ok(())
}

#[test]
fn forged_journal_never_selects_a_path() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let target = paths.data.with_file_name("moved");
    relocate(StorageKind::Cache, &target, &paths)?;
    assert!(storage::clear_cache(&paths).is_err());
    let file = roots.config.join("storage-move.json");
    let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
    journal["stage"] = serde_json::json!(paths.documents);
    journal["new"]["cache"] = journal["stage"].clone();
    fs::write(&file, serde_json::to_vec(&journal)?)?;
    assert!(storage::recover(&roots.config).is_err());
    assert_eq!(Settings::load(&roots.config)?.paths.cache, Some(target));
    assert!(paths.documents.exists());
    Ok(())
}

#[test]
fn storage_relocation_never_touches_credentials() -> Result {
    let (_dir, roots, paths) = fixture()?;
    let backend = FileBackend::new(roots.config.join("credentials"))?;
    let account = "cv-rust:storage-test:custom:https://provider.example/v1:ref";
    backend.set(account, "storage-secret-canary")?;
    let entries: Vec<_> = fs::read_dir(roots.config.join("credentials"))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    assert_eq!(entries.len(), 1);
    let credential_path = entries[0].clone();
    let before = fs::read(&credential_path)?;
    let target = paths.data.with_file_name("moved-data");
    relocate(StorageKind::Data, &target, &paths)?;
    storage::recover(&roots.config)?;
    assert_eq!(fs::read(&credential_path)?, before);
    assert_eq!(backend.get(account)?.as_deref(), Some("storage-secret-canary"));
    Ok(())
}

#[test]
fn restart_uses_verified_snapshot_and_pins_nested_override() -> Result {
    let (_dir, roots, paths) = fixture()?;
    fs::write(paths.documents.join("private"), "keep")?;
    fs::write(paths.media.join("intro"), "media")?;
    let db = Connection::open(&paths.database)?;
    db.execute_batch("PRAGMA journal_mode=WAL; INSERT INTO scan_sources(id) VALUES(2);")?;
    let target = paths.data.with_file_name("new data");
    let new = relocate(StorageKind::Data, &target, &paths)?;
    storage::recover(&roots.config)?;
    assert_eq!(Paths::resolve(&roots, &Settings::load(&roots.config)?)?, new);
    assert_eq!(new.documents, paths.documents);
    assert!(!new.media.join("pinned").exists());
    assert_eq!(fs::read(new.media.join("intro"))?, b"media");
    assert!(paths.database.exists());
    assert_eq!(
        Connection::open(new.database)?.query_row("SELECT count(*) FROM scan_sources", [], |r| r.get::<_, i64>(0))?,
        2
    );
    Ok(())
}
