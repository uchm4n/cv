use std::fs;
use std::path::{Component, Path, PathBuf};

use laravel::console::{Console, command};

use crate::standalone::restore;
use crate::standalone::transfer::MAX_TRANSFER_BYTES;

/// Inspect one complete transfer upload and write its advisory preview
/// into the same private slot. Internal role only: the supervisor spawns
/// this as a marked one-shot child with fixed slot paths; it opens only
/// the designated archive, needs no database, and never accepts paths
/// from HTTP.
#[command("workspace:inspect")]
pub async fn workspace_inspect(
    /// Fixed private slot archive path (`<config>/transfers/<id>/upload.zip`).
    #[arg(long)]
    source: String,
    /// Fixed private slot result path (`<config>/transfers/<id>/preview.json`).
    #[arg(long)]
    result: String,
    console: &mut Console,
) -> laravel::Result<u8> {
    let Some((source, result)) =
        configured_config_dir().and_then(|config| private_slot_paths(&config, &source, &result))
    else {
        console.error("Workspace inspection failed.");
        return Ok(1);
    };
    let inspected = laravel::task::spawn_blocking(move || {
        let preview = restore::inspect_with_limits(&source, &restore::Limits::default()).map_err(|_| ())?;
        let outcome = restore::InspectionResult::from_preview(source, result.clone(), preview);
        outcome.write(&result).map_err(|_| ())?;
        Ok::<(), ()>(())
    })
    .await;
    match inspected {
        Ok(Ok(())) => {
            console.info("Inspected workspace archive.");
            Ok(0)
        }
        _ => {
            console.error("Workspace inspection failed.");
            Ok(1)
        }
    }
}

fn configured_config_dir() -> Option<PathBuf> {
    use crate::config::services::RuntimePaths;
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    runtime
        .standalone_config_dir
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn private_slot_paths(config: &Path, source: &str, result: &str) -> Option<(PathBuf, PathBuf)> {
    let source = PathBuf::from(source);
    let result = PathBuf::from(result);
    if !source.is_absolute() || !result.is_absolute() {
        return None;
    }
    if source
        .components()
        .chain(result.components())
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    if source.file_name()? != "upload.zip" || result.file_name()? != "preview.json" {
        return None;
    }
    let dir = source.parent()?;
    if result.parent()? != dir {
        return None;
    }
    let id = dir.file_name()?.to_str()?;
    if id.len() != 32 || !id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    if dir != config.join("transfers").join(id) {
        return None;
    }
    let dir_meta = fs::symlink_metadata(dir).ok()?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return None;
    }
    let source_meta = fs::symlink_metadata(&source).ok()?;
    if source_meta.file_type().is_symlink() || !source_meta.is_file() {
        return None;
    }
    if source_meta.len() == 0 || source_meta.len() > MAX_TRANSFER_BYTES {
        return None;
    }
    match fs::symlink_metadata(&result) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => return None,
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    Some((source, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fixed_private_transfer_slot_paths_are_accepted() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = tempfile::tempdir().expect("tempdir");
            let config = dir.path();
            let slot = config.join("transfers").join("a".repeat(32));
            fs::create_dir_all(&slot).unwrap();
            fs::set_permissions(&slot, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(slot.join("upload.zip"), b"PK").unwrap();
            let source = slot.join("upload.zip");
            let result = slot.join("preview.json");
            assert!(private_slot_paths(config, &source.to_string_lossy(), &result.to_string_lossy()).is_some());
            let other = config.join("transfers/other/preview.json");
            assert!(private_slot_paths(config, &source.to_string_lossy(), &other.to_string_lossy()).is_none());
            assert!(
                private_slot_paths(
                    config,
                    &slot.join("upload.part").to_string_lossy(),
                    &result.to_string_lossy()
                )
                .is_none()
            );
            assert!(
                private_slot_paths(
                    config,
                    &format!("{}/../upload.zip", slot.display()),
                    &result.to_string_lossy()
                )
                .is_none()
            );
            assert!(
                private_slot_paths(
                    &config.join("other-config"),
                    &source.to_string_lossy(),
                    &result.to_string_lossy()
                )
                .is_none()
            );
        }
    }
}
