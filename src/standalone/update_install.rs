use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::backup;
use super::database;
use super::settings;
use super::storage;
use super::update_download;
use super::{Paths, StandaloneError};
use crate::services::cv_import::{self, ProfileFile};

/// Snapshot the live database once into a fresh private attempt directory and
/// write one importable `cv.profile` file per saved CV.
pub async fn save_recovery(paths: &Paths, id: &str) -> Result<PathBuf, StandaloneError> {
    if !update_download::valid_id(id) {
        return Err(StandaloneError::ExportFailed);
    }
    let root = paths.backups.join("update");
    let dir = root.join(id);
    storage::checked(&root).map_err(|_| StandaloneError::ExportFailed)?;
    storage::checked(&dir).map_err(|_| StandaloneError::ExportFailed)?;
    create_update_root(&root)?;
    storage::private_dir(&dir).map_err(|_| StandaloneError::ExportFailed)?;

    let snapshot = dir.join("database.sqlite");
    database::snapshot(&paths.database, &snapshot)?;

    let conn = Connection::open_with_flags(
        &snapshot,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::ExportFailed)?;
    let profiles = backup::read_profiles(&conn)?;
    drop(conn);

    let profiles_dir = dir.join("profiles");
    storage::private_dir(&profiles_dir).map_err(|_| StandaloneError::ExportFailed)?;
    for record in profiles {
        let path = profiles_dir.join(format!("profile-{}.json", record.id));
        if fs::symlink_metadata(&path).is_ok() {
            return Err(StandaloneError::ExportFailed);
        }
        let bytes = serde_json::to_vec_pretty(&ProfileFile::from_draft(record.profile))
            .map_err(|_| StandaloneError::ExportFailed)?;
        if bytes.len() > cv_import::MAX_BYTES {
            return Err(StandaloneError::ExportFailed);
        }
        settings::write_private_atomic(&path, &bytes).map_err(StandaloneError::Io)?;
        let saved = fs::read(&path).map_err(StandaloneError::Io)?;
        cv_import::parse_profile(&saved)
            .await
            .map_err(|_| StandaloneError::ExportFailed)?;
    }
    Ok(snapshot)
}

fn create_update_root(root: &Path) -> Result<(), StandaloneError> {
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(StandaloneError::ExportFailed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            storage::private_dir(root).map_err(|_| StandaloneError::ExportFailed)
        }
        Err(_) => Err(StandaloneError::ExportFailed),
    }
}
