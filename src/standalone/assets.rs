use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

include!(concat!(env!("OUT_DIR"), "/standalone_assets.rs"));

const STORAGE_DIRS: [&str; 8] = [
    "storage",
    "storage/app",
    "storage/app/public",
    "storage/framework",
    "storage/framework/cache",
    "storage/framework/sessions",
    "storage/framework/views",
    "storage/logs",
];

enum BundleState {
    Missing,
    Valid,
    Corrupt,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, message.into())
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

fn reject_symlink(path: &Path, label: &str) -> io::Result<()> {
    if is_symlink(path) {
        return Err(invalid(format!("refusing symlinked {label}: {}", path.display())));
    }
    Ok(())
}

pub fn prepare(data: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(data)?;
    let parent = data.join("runtime");
    reject_symlink(&parent, "runtime directory")?;
    fs::create_dir_all(&parent)?;
    reject_symlink(&parent, "runtime directory")?;

    let lock_path = parent.join(".assets.lock");
    reject_symlink(&lock_path, "asset lock")?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    lock.lock()?;

    let dest = parent.join(ASSET_ID);
    match bundle_state(&dest)? {
        BundleState::Valid => {
            ensure_storage(&dest)?;
            Ok(dest)
        }
        BundleState::Missing => {
            let staging = stage(&parent)?;
            match fs::rename(&staging, &dest) {
                Ok(()) => {
                    ensure_storage(&dest)?;
                    Ok(dest)
                }
                Err(error) => {
                    if matches!(bundle_state(&dest), Ok(BundleState::Valid)) {
                        let _ = remove_managed(&parent, &staging);
                        ensure_storage(&dest)?;
                        return Ok(dest);
                    }
                    let _ = remove_managed(&parent, &staging);
                    Err(error)
                }
            }
        }
        BundleState::Corrupt => {
            let staging = stage(&parent)?;
            let trash = unique_path(&parent, ".trash-");
            if let Err(error) = fs::rename(&dest, &trash) {
                let _ = remove_managed(&parent, &staging);
                return Err(error);
            }
            match fs::rename(&staging, &dest) {
                Ok(()) => {
                    // Move preserved storage only once the new bundle is in
                    // place. A real old storage tree that cannot be restored
                    // fails the heal (trash retained for recovery); only the
                    // no-old-storage case is a no-op success.
                    restore_storage(&trash.join("storage"), &dest.join("storage"))?;
                    let _ = remove_managed(&parent, &trash);
                    ensure_storage(&dest)?;
                    Ok(dest)
                }
                Err(error) => {
                    let _ = fs::rename(&trash, &dest);
                    let _ = remove_managed(&parent, &staging);
                    Err(error)
                }
            }
        }
    }
}

fn bundle_state(dest: &Path) -> io::Result<BundleState> {
    let metadata = match fs::symlink_metadata(dest) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BundleState::Missing),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(invalid(format!(
            "runtime asset path is not a managed directory: {}",
            dest.display()
        )));
    }
    if fs::symlink_metadata(dest.join(".env")).is_ok() {
        return Err(invalid("unexpected .env in runtime assets"));
    }
    if fs::symlink_metadata(dest.join("public/hot")).is_ok() {
        return Err(invalid("unexpected public/hot in runtime assets"));
    }
    reject_symlink(&dest.join("storage"), "runtime storage directory")?;

    for (name, bytes, _) in ASSETS {
        let mut cumulative = dest.to_path_buf();
        for component in Path::new(name).components() {
            let Component::Normal(part) = component else {
                return Err(invalid(format!("invalid bundled asset path: {name}")));
            };
            cumulative.push(part);
            match fs::symlink_metadata(&cumulative) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(invalid(format!(
                        "symlinked runtime asset path: {}",
                        cumulative.display()
                    )));
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Ok(BundleState::Corrupt);
                }
                Err(error) => return Err(error),
            }
        }
        if !cumulative.is_file() {
            return Ok(BundleState::Corrupt);
        }
        match fs::read(&cumulative) {
            Ok(found) if found.as_slice() == *bytes => {}
            Ok(_) => return Ok(BundleState::Corrupt),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(BundleState::Corrupt);
            }
            Err(error) => return Err(error),
        }
    }

    Ok(BundleState::Valid)
}

fn stage(parent: &Path) -> io::Result<PathBuf> {
    let staging = unique_path(parent, ".staging-");
    fs::create_dir(&staging)?;

    let staged = (|| -> io::Result<()> {
        for (name, bytes, _) in ASSETS {
            let path = staging.join(name);
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&path, bytes)?;
        }
        for (name, bytes, _) in ASSETS {
            if fs::read(staging.join(name))?.as_slice() != *bytes {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("staged asset failed verification: {name}"),
                ));
            }
        }
        ensure_storage(&staging)?;
        Ok(())
    })();

    match staged {
        Ok(()) => Ok(staging),
        Err(error) => {
            let _ = remove_managed(parent, &staging);
            Err(error)
        }
    }
}

fn ensure_storage(root: &Path) -> io::Result<()> {
    for relative in STORAGE_DIRS {
        let mut cumulative = root.to_path_buf();
        for component in Path::new(relative).components() {
            let Component::Normal(part) = component else {
                return Err(invalid(format!("invalid storage path: {relative}")));
            };
            cumulative.push(part);
            reject_symlink(&cumulative, "runtime storage directory")?;
            if cumulative.exists() && !cumulative.is_dir() {
                return Err(invalid(format!(
                    "runtime storage path is not a directory: {}",
                    cumulative.display()
                )));
            }
        }
        fs::create_dir_all(root.join(relative))?;
    }
    Ok(())
}

fn restore_storage(old_storage: &Path, new_storage: &Path) -> io::Result<()> {
    match fs::symlink_metadata(old_storage) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => Err(invalid(format!(
            "cannot restore runtime storage: {}",
            old_storage.display()
        ))),
        Ok(_) => {
            remove_tree(new_storage)?;
            fs::remove_dir(new_storage)?;
            fs::rename(old_storage, new_storage)
        }
    }
}

fn unique_path(parent: &Path, prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    for attempt in 0..100u32 {
        let candidate = parent.join(format!("{prefix}{ASSET_ID}-{}-{nanos}-{attempt}", std::process::id()));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    parent.join(format!("{prefix}{ASSET_ID}-{}", std::process::id()))
}

// Only ever called on staging/trash paths derived in the managed runtime
// parent; never on the caller-selected data path itself.
fn remove_managed(parent: &Path, path: &Path) -> io::Result<()> {
    if path.parent() != Some(parent)
        || is_symlink(path)
        || !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".staging-") || name.starts_with(".trash-"))
    {
        return Err(invalid(format!(
            "refusing to remove unmanaged path: {}",
            path.display()
        )));
    }
    remove_tree(path)?;
    fs::remove_dir(path)
}

fn remove_tree(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let entry_path = entry.path();
        if entry.file_type()?.is_dir() {
            remove_tree(&entry_path)?;
            fs::remove_dir(&entry_path)?;
        } else {
            // Files and symlinks (unlinked, never followed).
            fs::remove_file(&entry_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_storage_moves_preserved_storage() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let old_storage = dir.path().join("old/storage");
        let new_storage = dir.path().join("new/storage");
        fs::create_dir_all(old_storage.join("app"))?;
        fs::write(old_storage.join("app/keep.txt"), b"stored")?;
        fs::create_dir_all(&new_storage)?;

        restore_storage(&old_storage, &new_storage)?;

        assert_eq!(fs::read(new_storage.join("app/keep.txt"))?, b"stored");
        assert!(!old_storage.exists());
        Ok(())
    }

    #[test]
    fn restore_storage_without_old_storage_is_ok() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let new_storage = dir.path().join("new/storage");
        fs::create_dir_all(&new_storage)?;
        restore_storage(&dir.path().join("old/storage"), &new_storage)
    }

    #[test]
    fn restore_storage_failure_keeps_old_storage() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let old_storage = dir.path().join("old/storage");
        let new_storage = dir.path().join("new/storage");
        fs::create_dir_all(old_storage.join("app"))?;
        fs::write(old_storage.join("app/keep.txt"), b"stored")?;
        // Obstruction: the fresh storage path is a regular file, so clearing
        // it as a directory tree must fail without touching the old tree.
        fs::create_dir_all(new_storage.parent().unwrap())?;
        fs::write(&new_storage, b"obstruction")?;

        assert!(restore_storage(&old_storage, &new_storage).is_err());
        assert_eq!(fs::read(old_storage.join("app/keep.txt"))?, b"stored");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn restore_storage_refuses_symlinked_old_storage() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let real = dir.path().join("real");
        fs::create_dir_all(&real)?;
        let old_storage = dir.path().join("old/storage");
        fs::create_dir_all(old_storage.parent().unwrap())?;
        std::os::unix::fs::symlink(&real, &old_storage)?;

        assert!(restore_storage(&old_storage, &dir.path().join("new/storage")).is_err());
        Ok(())
    }
}
