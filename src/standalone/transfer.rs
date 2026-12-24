use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::StandaloneError;
use super::backup::{FORMAT, MAX_MANIFEST_BYTES, MAX_TOTAL_BYTES, Manifest, VERSION};
use super::control::valid_generation_id;
use super::restore;

pub const MAX_CHUNK_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_TRANSFER_BYTES: u64 = MAX_TOTAL_BYTES + 16 * 1024 * 1024;
pub const TRANSFER_TTL: Duration = Duration::from_secs(30 * 60);
/// Bound on retained safe terminal slots (cancelled/failed/committed) for
/// the active generation; Ready slots remain until TTL expiry.
pub const MAX_RETAINED_TERMINAL_SLOTS: usize = 8;

const TRANSFERS_DIR: &str = "transfers";
const STORE_LOCK_FILE: &str = ".lock";
const META_FILE: &str = "transfer.json";
const UPLOAD_PART: &str = "upload.part";
const UPLOAD_ZIP: &str = "upload.zip";
const EXPORT_TMP: &str = "export.zip.tmp";
const EXPORT_ZIP: &str = "export.zip";
const PREVIEW_JSON: &str = "preview.json";
const KNOWN_SLOT_FILES: [&str; 6] = [META_FILE, UPLOAD_PART, UPLOAD_ZIP, EXPORT_TMP, EXPORT_ZIP, PREVIEW_JSON];
const META_VERSION: u32 = 1;
const MAX_META_BYTES: u64 = 16 * 1024;
const MAX_ERROR_BYTES: usize = 128;
const MAX_AUDIENCE_BYTES: usize = 256;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("workspace transfer was not found")]
    NotFound,
    #[error("workspace transfer identifier is invalid")]
    InvalidId,
    #[error("workspace transfer generation is invalid")]
    InvalidGeneration,
    #[error("workspace transfer generation is missing")]
    GenerationMissing,
    #[error("workspace transfer has expired")]
    Expired,
    #[error("another workspace transfer is active")]
    Active,
    #[error("workspace transfer conflict")]
    Conflict,
    #[error("workspace transfer settings revision conflict")]
    RevisionConflict,
    #[error("workspace transfer input is invalid")]
    InvalidInput,
    #[error("workspace transfer is too large")]
    TooLarge,
    #[error("not enough free disk space for the workspace transfer")]
    InsufficientSpace,
    #[error("owner password confirmation is required")]
    PasswordRequired,
    #[error("workspace transfer metadata is invalid")]
    Corrupt,
    #[error("workspace transfer entry is unsafe")]
    Unsafe,
    #[error("workspace transfer storage is unavailable")]
    Storage(#[source] io::Error),
}

impl TransferError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::InvalidId => "invalid_id",
            Self::InvalidGeneration => "invalid_generation",
            Self::GenerationMissing => "generation_missing",
            Self::Expired => "expired",
            Self::Active => "active_transfer",
            Self::Conflict => "conflict",
            Self::RevisionConflict => "revision_conflict",
            Self::InvalidInput => "invalid_input",
            Self::TooLarge => "too_large",
            Self::InsufficientSpace => "insufficient_space",
            Self::PasswordRequired => "password_required",
            Self::Corrupt => "corrupt",
            Self::Unsafe => "unsafe_entry",
            Self::Storage(_) => "storage_unavailable",
        }
    }
}

impl From<io::Error> for TransferError {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferKind {
    Export,
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferState {
    Uploading,
    Preparing,
    Inspecting,
    Ready,
    Restoring,
    Failed,
    Cancelled,
    Committed,
}

impl TransferState {
    fn is_active(self) -> bool {
        matches!(
            self,
            Self::Uploading | Self::Preparing | Self::Inspecting | Self::Ready | Self::Restoring
        )
    }

    fn is_protected(self) -> bool {
        matches!(self, Self::Preparing | Self::Inspecting | Self::Restoring)
    }

    fn is_terminal(self) -> bool {
        matches!(self, Self::Ready | Self::Failed | Self::Cancelled | Self::Committed)
    }
}

/// Public, path-free view of a workspace transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferView {
    pub id: String,
    pub kind: TransferKind,
    pub state: TransferState,
    pub offset: u64,
    pub size: u64,
    pub revision: u64,
    pub error: Option<String>,
}

/// Trusted private slot paths for supervisor helpers. Never serialized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotPaths {
    pub dir: PathBuf,
    pub upload_part: PathBuf,
    pub upload_zip: PathBuf,
    pub export_zip_tmp: PathBuf,
    pub export_zip: PathBuf,
    pub preview_json: PathBuf,
}

/// Supervisor-only view of one helper-claimed slot. Carries the private
/// binding needed to revalidate owner/session/revision; never serialized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorSlot {
    pub id: String,
    pub kind: TransferKind,
    pub state: TransferState,
    pub owner_id: u64,
    pub audience: String,
    pub epoch: i64,
    pub revision: u64,
    pub size: u64,
    pub cancel_requested: bool,
    pub restore_confirmed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    id: String,
    kind: TransferKind,
    state: TransferState,
    owner_id: u64,
    audience: String,
    epoch: i64,
    revision: u64,
    generation: String,
    offset: u64,
    size: u64,
    error: Option<String>,
    created_at: u64,
    updated_at: u64,
    #[serde(default)]
    cancel_requested: bool,
    #[serde(default)]
    restore_confirmed: bool,
}

impl Record {
    fn view(&self) -> TransferView {
        TransferView {
            id: self.id.clone(),
            kind: self.kind,
            state: self.state,
            offset: self.offset,
            size: self.size,
            revision: self.revision,
            error: self.error.clone(),
        }
    }

    fn validate(&self, expected_id: &str) -> Result<(), TransferError> {
        if self.version != META_VERSION || !valid_id(&self.id) || self.id != expected_id {
            return Err(TransferError::Corrupt);
        }
        if !valid_generation_id(&self.generation) {
            return Err(TransferError::Corrupt);
        }
        if !valid_binding_text(&self.audience) {
            return Err(TransferError::Corrupt);
        }
        if self.size > MAX_TRANSFER_BYTES || self.offset > self.size {
            return Err(TransferError::Corrupt);
        }
        match self.kind {
            TransferKind::Import if self.size == 0 => return Err(TransferError::Corrupt),
            TransferKind::Export if self.offset != 0 => return Err(TransferError::Corrupt),
            _ => {}
        }
        if self.state == TransferState::Uploading && self.kind != TransferKind::Import {
            return Err(TransferError::Corrupt);
        }
        if self.restore_confirmed && self.kind != TransferKind::Import {
            return Err(TransferError::Corrupt);
        }
        if let Some(error) = &self.error
            && (error.len() > MAX_ERROR_BYTES || error.chars().any(char::is_control))
        {
            return Err(TransferError::Corrupt);
        }
        Ok(())
    }
}

/// Source bytes for `append`: either an in-memory slice or the framework's
/// uploaded temporary path. Paths are copied directly, never buffered whole.
pub trait TransferSource {
    fn source_len(&self) -> Result<u64, TransferError>;
    fn copy_into(self, target: &mut File) -> Result<u64, TransferError>;
}

impl TransferSource for &[u8] {
    fn source_len(&self) -> Result<u64, TransferError> {
        Ok(self.len() as u64)
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        target.write_all(self).map_err(TransferError::Storage)?;
        Ok(self.len() as u64)
    }
}

impl<const N: usize> TransferSource for &[u8; N] {
    fn source_len(&self) -> Result<u64, TransferError> {
        Ok(N as u64)
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        target.write_all(self).map_err(TransferError::Storage)?;
        Ok(N as u64)
    }
}

impl<const N: usize> TransferSource for [u8; N] {
    fn source_len(&self) -> Result<u64, TransferError> {
        Ok(N as u64)
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        target.write_all(&self).map_err(TransferError::Storage)?;
        Ok(N as u64)
    }
}

impl TransferSource for Vec<u8> {
    fn source_len(&self) -> Result<u64, TransferError> {
        Ok(self.len() as u64)
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        target.write_all(&self).map_err(TransferError::Storage)?;
        Ok(self.len() as u64)
    }
}

impl TransferSource for &Vec<u8> {
    fn source_len(&self) -> Result<u64, TransferError> {
        Ok(self.len() as u64)
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        target.write_all(self).map_err(TransferError::Storage)?;
        Ok(self.len() as u64)
    }
}

impl TransferSource for &Path {
    fn source_len(&self) -> Result<u64, TransferError> {
        source_path_len(self)
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        copy_source_path(self, target)
    }
}

impl TransferSource for &PathBuf {
    fn source_len(&self) -> Result<u64, TransferError> {
        source_path_len(self.as_path())
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        copy_source_path(self.as_path(), target)
    }
}

impl TransferSource for PathBuf {
    fn source_len(&self) -> Result<u64, TransferError> {
        source_path_len(self.as_path())
    }

    fn copy_into(self, target: &mut File) -> Result<u64, TransferError> {
        copy_source_path(self.as_path(), target)
    }
}

fn source_path_len(path: &Path) -> Result<u64, TransferError> {
    let metadata = fs::symlink_metadata(path).map_err(TransferError::Storage)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(TransferError::Unsafe);
    }
    Ok(metadata.len())
}

fn copy_source_path(path: &Path, target: &mut File) -> Result<u64, TransferError> {
    let mut source = open_regular_read(path)?;
    io::copy(&mut source, target).map_err(TransferError::Storage)
}

pub trait TransferNow {
    fn unix_seconds(self) -> u64;
}

impl TransferNow for SystemTime {
    fn unix_seconds(self) -> u64 {
        self.duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0)
    }
}

impl TransferNow for &SystemTime {
    fn unix_seconds(self) -> u64 {
        self.duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0)
    }
}

impl TransferNow for u64 {
    fn unix_seconds(self) -> u64 {
        self
    }
}

impl TransferNow for &u64 {
    fn unix_seconds(self) -> u64 {
        *self
    }
}

impl TransferNow for i64 {
    fn unix_seconds(self) -> u64 {
        u64::try_from(self).unwrap_or(0)
    }
}

pub struct TransferStore {
    config: PathBuf,
    generation: String,
}

struct StoreLock {
    _file: File,
}

impl TransferStore {
    pub fn new(config: &Path, generation: &str) -> Result<Self, TransferError> {
        if !valid_generation_id(generation) {
            return Err(TransferError::InvalidGeneration);
        }
        if !is_real_dir(config)? || !is_real_dir(&config.join(super::control::GENERATIONS_DIR).join(generation))? {
            return Err(TransferError::GenerationMissing);
        }
        match fs::symlink_metadata(config.join(TRANSFERS_DIR)) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(TransferError::Unsafe);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(TransferError::Storage(error)),
        }
        Ok(Self {
            config: config.to_path_buf(),
            generation: generation.to_owned(),
        })
    }

    /// Recovery access for supervisor rejections when the claimed
    /// generation directory is unavailable: slot scanning/finalization never
    /// depends on the generation binding itself.
    pub(crate) fn recovery(config: &Path) -> Result<Self, TransferError> {
        match fs::symlink_metadata(config.join(TRANSFERS_DIR)) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(TransferError::Unsafe);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(TransferError::Storage(error)),
        }
        Ok(Self {
            config: config.to_path_buf(),
            generation: String::new(),
        })
    }

    pub fn begin_export(
        &self,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
        password_checked: bool,
    ) -> Result<TransferView, TransferError> {
        if !password_checked {
            return Err(TransferError::PasswordRequired);
        }
        if !valid_binding_text(audience) {
            return Err(TransferError::InvalidInput);
        }
        self.ensure_generation()?;
        let lock = self.lock_create()?;
        let now = unix_now();
        self.sweep_locked(now, true)?;
        self.sweep_stale_for_begin_locked(owner_id, epoch, revision)?;
        self.ensure_no_active_locked()?;
        let record = Record {
            version: META_VERSION,
            id: String::new(),
            kind: TransferKind::Export,
            state: TransferState::Preparing,
            owner_id,
            audience: audience.to_owned(),
            epoch,
            revision,
            generation: self.generation.clone(),
            offset: 0,
            size: 0,
            error: None,
            created_at: now,
            updated_at: now,
            cancel_requested: false,
            restore_confirmed: false,
        };
        let record = self.create_slot_locked(record)?;
        drop(lock);
        Ok(record.view())
    }

    pub fn begin_import(
        &self,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
        size: u64,
    ) -> Result<TransferView, TransferError> {
        if size == 0 || !valid_binding_text(audience) {
            return Err(TransferError::InvalidInput);
        }
        if size > MAX_TRANSFER_BYTES {
            return Err(TransferError::TooLarge);
        }
        self.ensure_generation()?;
        let lock = self.lock_create()?;
        let now = unix_now();
        // Reclaim expired/failed slots and prefer the active conflict over
        // any disk-space result for a valid begin request.
        self.sweep_locked(now, true)?;
        self.sweep_stale_for_begin_locked(owner_id, epoch, revision)?;
        self.ensure_no_active_locked()?;
        match restore::ensure_staging_space(&self.config, size) {
            Ok(()) => {}
            Err(StandaloneError::ArchiveTooLarge) => return Err(TransferError::InsufficientSpace),
            Err(_) => return Err(TransferError::Storage(io::Error::other("free space check failed"))),
        }
        let record = Record {
            version: META_VERSION,
            id: String::new(),
            kind: TransferKind::Import,
            state: TransferState::Uploading,
            owner_id,
            audience: audience.to_owned(),
            epoch,
            revision,
            generation: self.generation.clone(),
            offset: 0,
            size,
            error: None,
            created_at: now,
            updated_at: now,
            cancel_requested: false,
            restore_confirmed: false,
        };
        let record = self.create_slot_locked(record)?;
        drop(lock);
        Ok(record.view())
    }

    pub fn append(
        &self,
        id: &str,
        expected_offset: u64,
        bytes: impl TransferSource,
    ) -> Result<TransferView, TransferError> {
        self.append_inner(id, expected_offset, bytes, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_for(
        &self,
        id: &str,
        expected_offset: u64,
        bytes: impl TransferSource,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
    ) -> Result<TransferView, TransferError> {
        self.append_inner(id, expected_offset, bytes, Some((owner_id, audience, epoch, revision)))
    }

    fn append_inner(
        &self,
        id: &str,
        expected_offset: u64,
        bytes: impl TransferSource,
        binding: Option<(u64, &str, i64, u64)>,
    ) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        let now = unix_now();
        if is_expired(&record, now) {
            return Err(TransferError::Expired);
        }
        if let Some((owner_id, audience, epoch, revision)) = binding {
            check_binding(&record, owner_id, audience, epoch, revision)?;
        }
        if record.state != TransferState::Uploading || record.kind != TransferKind::Import {
            return Err(TransferError::Conflict);
        }
        if record.generation != self.generation {
            return Err(TransferError::Conflict);
        }
        self.repair_upload_state_locked(id, &mut record)?;
        if expected_offset != record.offset {
            return Err(TransferError::Conflict);
        }
        let len = bytes.source_len()?;
        if len == 0 {
            return Err(TransferError::InvalidInput);
        }
        if len > MAX_CHUNK_BYTES {
            return Err(TransferError::TooLarge);
        }
        let remaining = record.size.saturating_sub(record.offset);
        if len > remaining {
            return Err(TransferError::TooLarge);
        }
        let is_final = len == remaining;
        if !is_final && len != MAX_CHUNK_BYTES {
            return Err(TransferError::InvalidInput);
        }

        let slot = self.slot_dir_for_read(id)?;
        let part = slot.join(UPLOAD_PART);
        let prior_offset = record.offset;
        let mut file = open_private_write_nofollow(&part)?;
        let current_len = file.metadata().map_err(TransferError::Storage)?.len();
        if current_len < prior_offset {
            drop(file);
            self.mark_failed_locked(&mut record, "storage");
            return Err(TransferError::Corrupt);
        }
        if current_len > prior_offset
            && let Err(error) = file.set_len(prior_offset).and_then(|()| file.sync_all())
        {
            drop(file);
            self.mark_failed_locked(&mut record, "storage");
            return Err(TransferError::Storage(error));
        }

        let write_result = (|| -> Result<u64, TransferError> {
            file.seek(SeekFrom::Start(prior_offset))
                .map_err(TransferError::Storage)?;
            let copied = bytes.copy_into(&mut file)?;
            file.sync_all().map_err(TransferError::Storage)?;
            if copied != len {
                return Err(TransferError::Storage(io::Error::other("upload size changed")));
            }
            Ok(copied)
        })();
        let written = match write_result {
            Ok(written) => written,
            Err(error) => {
                rollback_tail(self, &mut file, &mut record, prior_offset);
                return Err(error);
            }
        };
        let new_offset = prior_offset + written;

        if is_final {
            drop(file);
            let zip = slot.join(UPLOAD_ZIP);
            match fs::symlink_metadata(&zip) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                    self.rollback_path_tail(&part, &mut record, prior_offset);
                    return Err(TransferError::Unsafe);
                }
                Ok(_) => {
                    self.rollback_path_tail(&part, &mut record, prior_offset);
                    return Err(TransferError::Unsafe);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    self.rollback_path_tail(&part, &mut record, prior_offset);
                    return Err(TransferError::Storage(error));
                }
            }
            if let Err(error) = fs::rename(&part, &zip) {
                self.rollback_path_tail(&part, &mut record, prior_offset);
                return Err(TransferError::Storage(error));
            }
            if let Err(error) = sync_dir(&slot) {
                if fs::rename(&zip, &part).is_ok() {
                    self.rollback_path_tail(&part, &mut record, prior_offset);
                } else {
                    record.offset = prior_offset;
                    self.mark_failed_locked(&mut record, "storage");
                }
                return Err(TransferError::Storage(error));
            }
            record.offset = new_offset;
            record.state = TransferState::Inspecting;
            record.error = None;
            record.updated_at = unix_now();
            if let Err(error) = self.save_record(&record) {
                if self.disk_record_matches(&record) {
                    self.mark_failed_locked(&mut record, "storage");
                } else if fs::rename(&zip, &part).is_ok() {
                    self.rollback_path_tail(&part, &mut record, prior_offset);
                } else {
                    record.offset = prior_offset;
                    self.mark_failed_locked(&mut record, "storage");
                }
                return Err(error);
            }
        } else {
            record.offset = new_offset;
            record.updated_at = unix_now();
            if let Err(error) = self.save_record(&record) {
                if self.disk_record_matches(&record) {
                    self.mark_failed_locked(&mut record, "storage");
                } else {
                    rollback_tail(self, &mut file, &mut record, prior_offset);
                }
                return Err(error);
            }
        }
        Ok(record.view())
    }

    pub fn view(&self, id: &str) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if is_expired(&record, unix_now()) {
            return Err(TransferError::Expired);
        }
        match self.repair_upload_state_locked(id, &mut record) {
            Ok(()) | Err(TransferError::Corrupt) => {}
            Err(error) => return Err(error),
        }
        Ok(record.view())
    }

    pub fn view_for(
        &self,
        id: &str,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        _revision: u64,
    ) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if is_expired(&record, unix_now()) {
            return Err(TransferError::Expired);
        }
        check_management_binding(&record, owner_id, audience, epoch)?;
        match self.repair_upload_state_locked(id, &mut record) {
            Ok(()) | Err(TransferError::Corrupt) => {}
            Err(error) => return Err(error),
        }
        Ok(record.view())
    }

    pub fn current(&self, owner_id: u64, audience: &str) -> Result<Option<TransferView>, TransferError> {
        let Some(_lock) = self.lock_existing()? else {
            return Ok(None);
        };
        let root = self.root();
        let now = unix_now();
        let mut found: Option<Record> = None;
        for entry in fs::read_dir(&root).map_err(TransferError::Storage)? {
            let entry = entry.map_err(TransferError::Storage)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            let Ok(mut record) = self.load_record(&name) else {
                continue;
            };
            match self.repair_upload_state_locked(&name, &mut record) {
                Ok(()) | Err(TransferError::Corrupt) => {}
                Err(_) => continue,
            }
            if !record.state.is_active() || is_expired(&record, now) {
                continue;
            }
            if record.owner_id != owner_id || record.audience != audience {
                continue;
            }
            if found.as_ref().is_none_or(|best| record.updated_at > best.updated_at) {
                found = Some(record);
            }
        }
        Ok(found.map(|record| record.view()))
    }

    pub fn request_cancel(&self, id: &str) -> Result<TransferView, TransferError> {
        self.request_cancel_inner(id, None)
    }

    pub fn request_cancel_for(
        &self,
        id: &str,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
    ) -> Result<TransferView, TransferError> {
        self.request_cancel_inner(id, Some((owner_id, audience, epoch, revision)))
    }

    // Management/cancel authority intentionally ignores settings revision so
    // a changed preview/upload can still be cancelled or deleted by its login.

    fn request_cancel_inner(
        &self,
        id: &str,
        binding: Option<(u64, &str, i64, u64)>,
    ) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        let now = unix_now();
        if is_expired(&record, now) {
            return Err(TransferError::Expired);
        }
        if let Some((owner_id, audience, epoch, _revision)) = binding {
            check_management_binding(&record, owner_id, audience, epoch)?;
        }
        if record.state == TransferState::Uploading {
            match self.repair_upload_state_locked(id, &mut record) {
                Ok(()) => {}
                Err(TransferError::Corrupt) => return Ok(record.view()),
                Err(error) => return Err(error),
            }
        }
        match record.state {
            TransferState::Uploading => {
                record.state = TransferState::Cancelled;
                record.updated_at = now;
                record.error = None;
                self.save_record(&record)?;
            }
            TransferState::Preparing | TransferState::Inspecting | TransferState::Restoring => {
                if !record.cancel_requested {
                    record.cancel_requested = true;
                    record.updated_at = now;
                    self.save_record(&record)?;
                }
            }
            TransferState::Ready | TransferState::Failed | TransferState::Cancelled | TransferState::Committed => {}
        }
        Ok(record.view())
    }

    pub fn remove_ready(&self, id: &str) -> Result<(), TransferError> {
        self.remove_ready_inner(id, None, false)
    }

    pub fn remove_ready_for(
        &self,
        id: &str,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
    ) -> Result<(), TransferError> {
        self.remove_ready_inner(id, Some((owner_id, audience, epoch, revision)), true)
    }

    // Delete/cleanup likewise follows login ownership, not settings revision.

    fn remove_ready_inner(
        &self,
        id: &str,
        binding: Option<(u64, &str, i64, u64)>,
        check_expiry: bool,
    ) -> Result<(), TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if check_expiry && is_expired(&record, unix_now()) {
            return Err(TransferError::Expired);
        }
        if let Some((owner_id, audience, epoch, _revision)) = binding {
            check_management_binding(&record, owner_id, audience, epoch)?;
        }
        if record.state == TransferState::Uploading {
            match self.repair_upload_state_locked(id, &mut record) {
                Ok(()) | Err(TransferError::Corrupt) => {}
                Err(error) => return Err(error),
            }
        }
        if !record.state.is_terminal() {
            return Err(TransferError::Conflict);
        }
        let slot = self.slot_dir_for_read(id)?;
        if !remove_slot_files(&slot)? {
            return Err(TransferError::Unsafe);
        }
        sync_dir(&self.root()).map_err(TransferError::Storage)?;
        Ok(())
    }

    pub fn recover_tail(&self, id: &str) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if is_expired(&record, unix_now()) {
            return Err(TransferError::Expired);
        }
        if record.state != TransferState::Uploading {
            return Err(TransferError::Conflict);
        }
        self.repair_upload_state_locked(id, &mut record)?;
        let slot = self.slot_dir_for_read(id)?;
        let part = slot.join(UPLOAD_PART);
        let file = open_private_write_nofollow(&part)?;
        let current_len = file.metadata().map_err(TransferError::Storage)?.len();
        if current_len < record.offset {
            drop(file);
            self.mark_failed_locked(&mut record, "recovery_failed");
            return Err(TransferError::Corrupt);
        }
        if current_len > record.offset {
            file.set_len(record.offset).map_err(TransferError::Storage)?;
            file.sync_all().map_err(TransferError::Storage)?;
        }
        Ok(record.view())
    }

    pub fn sweep_expired(&self, now: impl TransferNow) -> Result<Vec<String>, TransferError> {
        let now = now.unix_seconds();
        if !self.root_exists()? {
            return Ok(Vec::new());
        }
        let Some(_lock) = self.lock_existing()? else {
            return Ok(Vec::new());
        };
        self.sweep_locked(now, false)
    }

    pub fn slot_paths(&self, id: &str) -> Result<SlotPaths, TransferError> {
        let dir = self.slot_dir_for_read(id)?;
        Ok(SlotPaths {
            upload_part: dir.join(UPLOAD_PART),
            upload_zip: dir.join(UPLOAD_ZIP),
            export_zip_tmp: dir.join(EXPORT_TMP),
            export_zip: dir.join(EXPORT_ZIP),
            preview_json: dir.join(PREVIEW_JSON),
            dir,
        })
    }

    /// Supervisor-only: the active helper-claimed slot, if any.
    pub fn pending_job(&self) -> Result<Option<SupervisorSlot>, TransferError> {
        if !self.root_exists()? {
            return Ok(None);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Ok(None);
        };
        let root = self.root();
        let mut found: Option<Record> = None;
        for entry in fs::read_dir(&root).map_err(TransferError::Storage)? {
            let entry = entry.map_err(TransferError::Storage)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            let Ok(record) = self.load_record(&name) else {
                continue;
            };
            if matches!(record.state, TransferState::Preparing | TransferState::Inspecting)
                && found.as_ref().is_none_or(|best| record.updated_at > best.updated_at)
            {
                found = Some(record);
            }
        }
        Ok(found.map(slot_of))
    }

    /// HTTP confirmation claims a Ready import exactly once under the
    /// store lock, binding the caller's session/epoch/revision and the
    /// exact preview source archive.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_ready_import_for(
        &self,
        id: &str,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
        source: &Path,
    ) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        let now = unix_now();
        if is_expired(&record, now) {
            return Err(TransferError::Expired);
        }
        check_binding(&record, owner_id, audience, epoch, revision)?;
        if record.kind != TransferKind::Import
            || record.state != TransferState::Ready
            || record.cancel_requested
            || record.generation != self.generation
        {
            return Err(TransferError::Conflict);
        }
        let slot = self.slot_dir_for_read(id)?;
        let upload = slot.join(UPLOAD_ZIP);
        if upload != source {
            return Err(TransferError::Conflict);
        }
        let metadata = match fs::symlink_metadata(&upload) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(TransferError::Conflict),
            Err(error) => return Err(TransferError::Storage(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(TransferError::Unsafe);
        }
        if metadata.len() != record.size {
            return Err(TransferError::Conflict);
        }
        record.state = TransferState::Restoring;
        record.restore_confirmed = true;
        record.error = None;
        record.updated_at = now;
        self.save_record(&record)?;
        Ok(record.view())
    }

    /// Undo a claim when the confirmation could not be delivered to the
    /// supervisor inbox; no restore work was accepted.
    pub fn release_restore_claim(&self, id: &str) -> Result<(), TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if record.state != TransferState::Restoring || !record.restore_confirmed {
            return Err(TransferError::Conflict);
        }
        record.state = TransferState::Ready;
        record.restore_confirmed = false;
        record.error = None;
        record.updated_at = unix_now();
        self.save_record(&record)
    }

    /// Supervisor-only: the confirmed import awaiting journal resolution.
    pub fn restoring_import(&self) -> Result<Option<SupervisorSlot>, TransferError> {
        if !self.root_exists()? {
            return Ok(None);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Ok(None);
        };
        self.scan_slots(|record| record.kind == TransferKind::Import && record.state == TransferState::Restoring)
    }

    /// HTTP preview binding: the caller's own Ready import must back the
    /// server-issued pending preview source.
    pub fn ready_import_for_source(
        &self,
        source: &Path,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
    ) -> Result<Option<SupervisorSlot>, TransferError> {
        if !self.root_exists()? {
            return Ok(None);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Ok(None);
        };
        let root = self.root();
        for entry in fs::read_dir(&root).map_err(TransferError::Storage)? {
            let entry = entry.map_err(TransferError::Storage)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            let Ok(record) = self.load_record(&name) else {
                continue;
            };
            if record.kind != TransferKind::Import
                || record.state != TransferState::Ready
                || root.join(&name).join(UPLOAD_ZIP) != source
            {
                continue;
            }
            check_binding(&record, owner_id, audience, epoch, revision)?;
            if is_expired(&record, unix_now()) {
                return Err(TransferError::Expired);
            }
            return Ok(Some(slot_of(record)));
        }
        Ok(None)
    }

    /// Supervisor-only: the newest confirmed restore slot, including its
    /// terminal outcome, for crash recovery and later cleanup.
    pub fn last_restore_slot(&self) -> Result<Option<SupervisorSlot>, TransferError> {
        if !self.root_exists()? {
            return Ok(None);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Ok(None);
        };
        self.scan_slots(|record| record.restore_confirmed && record.kind == TransferKind::Import)
    }

    /// Supervisor-only: restored generation admitted; mark committed.
    pub fn complete_restore(&self, id: &str) -> Result<TransferView, TransferError> {
        self.finish_restore(id, TransferState::Committed, None)
    }

    /// Supervisor-only: restore failed/rolled back; mark failed with the
    /// safe original outcome key.
    pub fn fail_restore(&self, id: &str, code: &'static str) -> Result<TransferView, TransferError> {
        self.finish_restore(id, TransferState::Failed, Some(code))
    }

    /// Recovery-only finalization when the store lock/scan is unreadable:
    /// operates directly on the validated slot metadata without the shared
    /// store lock. Used by the single supervisor to avoid a wedged Restoring
    /// slot when the scan/lock path is damaged.
    pub(crate) fn fail_restoring_unlocked(&self, id: &str, code: &'static str) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let mut record = self.load_record(id)?;
        if record.kind != TransferKind::Import || record.state != TransferState::Restoring || !record.restore_confirmed
        {
            return Err(TransferError::Conflict);
        }
        record.state = TransferState::Failed;
        record.error = Some(code.to_owned());
        record.updated_at = unix_now();
        self.save_record(&record)?;
        Ok(record.view())
    }

    fn finish_restore(
        &self,
        id: &str,
        state: TransferState,
        error: Option<&'static str>,
    ) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if record.kind != TransferKind::Import || record.state != TransferState::Restoring || !record.restore_confirmed
        {
            return Err(TransferError::Conflict);
        }
        record.state = state;
        record.error = error.map(str::to_owned);
        record.updated_at = unix_now();
        self.save_record(&record)?;
        Ok(record.view())
    }

    fn scan_slots(&self, matches: impl Fn(&Record) -> bool) -> Result<Option<SupervisorSlot>, TransferError> {
        let root = self.root();
        let mut found: Option<Record> = None;
        for entry in fs::read_dir(&root).map_err(TransferError::Storage)? {
            let entry = entry.map_err(TransferError::Storage)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            let Ok(record) = self.load_record(&name) else {
                continue;
            };
            if matches(&record) && found.as_ref().is_none_or(|best| record.updated_at > best.updated_at) {
                found = Some(record);
            }
        }
        Ok(found.map(slot_of))
    }

    pub fn cancel_requested(&self, id: &str) -> Result<bool, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Ok(false);
        };
        Ok(self.load_record(id)?.cancel_requested)
    }

    /// Supervisor-only: helper finished cancellation; the slot becomes a
    /// retained terminal record for matching DELETE cleanup.
    pub fn finish_cancel(&self, id: &str) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if !matches!(record.state, TransferState::Preparing | TransferState::Inspecting) {
            return Err(TransferError::Conflict);
        }
        record.state = TransferState::Cancelled;
        record.error = None;
        record.cancel_requested = false;
        record.updated_at = unix_now();
        self.save_record(&record)?;
        Ok(record.view())
    }

    /// Supervisor-only: record a static helper/binding failure key.
    pub fn fail_job(&self, id: &str, code: &'static str) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if !matches!(record.state, TransferState::Preparing | TransferState::Inspecting) {
            return Err(TransferError::Conflict);
        }
        record.state = TransferState::Failed;
        record.error = Some(code.to_owned());
        record.updated_at = unix_now();
        self.save_record(&record)?;
        Ok(record.view())
    }

    /// Supervisor-only: verify and atomically publish a completed export.
    pub fn complete_export(&self, id: &str) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if record.kind != TransferKind::Export || record.state != TransferState::Preparing {
            return Err(TransferError::Conflict);
        }
        if record.cancel_requested {
            record.state = TransferState::Cancelled;
            record.cancel_requested = false;
            record.error = None;
            record.updated_at = unix_now();
            self.save_record(&record)?;
            return Ok(record.view());
        }
        let slot = self.slot_dir_for_read(id)?;
        let tmp = slot.join(EXPORT_TMP);
        let metadata = fs::symlink_metadata(&tmp).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => TransferError::Corrupt,
            _ => TransferError::Storage(error),
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(TransferError::Unsafe);
        }
        let len = metadata.len();
        if len == 0 || len > MAX_TRANSFER_BYTES {
            return Err(TransferError::Corrupt);
        }
        verify_export_archive(&tmp)?;
        let zip = slot.join(EXPORT_ZIP);
        match fs::symlink_metadata(&zip) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(TransferError::Unsafe);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(TransferError::Storage(error)),
        }
        fs::rename(&tmp, &zip).map_err(TransferError::Storage)?;
        if let Err(error) = sync_dir(&slot) {
            rollback_export_publish(&zip, &tmp);
            return Err(TransferError::Storage(error));
        }
        record.state = TransferState::Ready;
        record.size = len;
        record.offset = 0;
        record.error = None;
        record.updated_at = unix_now();
        if let Err(error) = self.save_record(&record) {
            rollback_export_publish(&zip, &tmp);
            return Err(error);
        }
        Ok(record.view())
    }

    /// Supervisor-only: publish a successfully inspected import preview.
    pub fn complete_import(&self, id: &str) -> Result<TransferView, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let mut record = self.load_record(id)?;
        if record.kind != TransferKind::Import || record.state != TransferState::Inspecting {
            return Err(TransferError::Conflict);
        }
        if record.cancel_requested {
            record.state = TransferState::Cancelled;
            record.cancel_requested = false;
            record.error = None;
            record.updated_at = unix_now();
            self.save_record(&record)?;
            return Ok(record.view());
        }
        record.state = TransferState::Ready;
        record.error = None;
        record.updated_at = unix_now();
        self.save_record(&record)?;
        Ok(record.view())
    }

    /// Open the Ready export archive while the binding and TTL are valid.
    /// The returned open handle keeps serving even if expiry/sweep removes
    /// the directory immediately afterwards.
    pub fn open_ready_export_for_download(
        &self,
        id: &str,
        owner_id: u64,
        audience: &str,
        epoch: i64,
        revision: u64,
    ) -> Result<(File, u64), TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        let Some(_lock) = self.lock_existing()? else {
            return Err(TransferError::NotFound);
        };
        let record = self.load_record(id)?;
        if is_expired(&record, unix_now()) {
            return Err(TransferError::Expired);
        }
        check_binding(&record, owner_id, audience, epoch, revision)?;
        if record.kind != TransferKind::Export || record.state != TransferState::Ready {
            return Err(TransferError::NotFound);
        }
        let path = self.slot_dir_for_read(id)?.join(EXPORT_ZIP);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(TransferError::NotFound),
            Err(error) => return Err(TransferError::Storage(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(TransferError::Unsafe);
        }
        if metadata.len() != record.size {
            return Err(TransferError::Corrupt);
        }
        let file = open_regular_read(&path)?;
        let opened = file.metadata().map_err(TransferError::Storage)?;
        if opened.len() != record.size {
            return Err(TransferError::Corrupt);
        }
        Ok((file, record.size))
    }

    fn ensure_generation(&self) -> Result<(), TransferError> {
        if is_real_dir(&self.config.join(super::control::GENERATIONS_DIR).join(&self.generation))? {
            Ok(())
        } else {
            Err(TransferError::GenerationMissing)
        }
    }

    fn root(&self) -> PathBuf {
        self.config.join(TRANSFERS_DIR)
    }

    fn root_exists(&self) -> Result<bool, TransferError> {
        match fs::symlink_metadata(self.root()) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => Err(TransferError::Unsafe),
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(TransferError::Storage(error)),
        }
    }

    fn ensure_root(&self) -> Result<(), TransferError> {
        let root = self.root();
        match fs::symlink_metadata(&root) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(TransferError::Unsafe);
            }
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(TransferError::Storage(error)),
        }
        create_private_dir(&root)?;
        sync_dir(&self.config).map_err(TransferError::Storage)?;
        Ok(())
    }

    fn lock_existing(&self) -> Result<Option<StoreLock>, TransferError> {
        if !self.root_exists()? {
            return Ok(None);
        }
        let lock_path = self.root().join(STORE_LOCK_FILE);
        let file = open_lock_file(&lock_path)?;
        file.lock().map_err(TransferError::Storage)?;
        Ok(Some(StoreLock { _file: file }))
    }

    fn lock_create(&self) -> Result<StoreLock, TransferError> {
        self.ensure_root()?;
        self.lock_existing()?.ok_or(TransferError::Unsafe)
    }

    fn slot_dir(&self, id: &str) -> Result<PathBuf, TransferError> {
        if !valid_id(id) {
            return Err(TransferError::InvalidId);
        }
        Ok(self.root().join(id))
    }

    fn slot_dir_for_read(&self, id: &str) -> Result<PathBuf, TransferError> {
        let dir = self.slot_dir(id)?;
        if !self.root_exists()? {
            return Err(TransferError::NotFound);
        }
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => Err(TransferError::Unsafe),
            Ok(_) => Ok(dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(TransferError::NotFound),
            Err(error) => Err(TransferError::Storage(error)),
        }
    }

    fn load_record(&self, id: &str) -> Result<Record, TransferError> {
        let dir = self.slot_dir_for_read(id)?;
        let path = dir.join(META_FILE);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(TransferError::NotFound),
            Err(error) => return Err(TransferError::Storage(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(TransferError::Unsafe);
        }
        if metadata.len() > MAX_META_BYTES {
            return Err(TransferError::Corrupt);
        }
        let mut file = open_regular_read(&path)?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_META_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(TransferError::Storage)?;
        if bytes.len() as u64 > MAX_META_BYTES {
            return Err(TransferError::Corrupt);
        }
        let record: Record = serde_json::from_slice(&bytes).map_err(|_| TransferError::Corrupt)?;
        record.validate(id)?;
        Ok(record)
    }

    fn save_record(&self, record: &Record) -> Result<(), TransferError> {
        record.validate(&record.id)?;
        let dir = self.slot_dir_for_read(&record.id)?;
        let mut bytes = serde_json::to_vec_pretty(record).map_err(|_| TransferError::Corrupt)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_META_BYTES {
            return Err(TransferError::Corrupt);
        }
        write_metadata_atomic(&dir.join(META_FILE), &dir, &bytes)
    }

    fn create_slot_locked(&self, mut record: Record) -> Result<Record, TransferError> {
        let root = self.root();
        let mut id = String::new();
        let mut dir = PathBuf::new();
        for _ in 0..16 {
            let candidate = random_id()?;
            let candidate_dir = root.join(&candidate);
            match fs::symlink_metadata(&candidate_dir) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    create_private_dir(&candidate_dir)?;
                    id = candidate;
                    dir = candidate_dir;
                    break;
                }
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                    return Err(TransferError::Unsafe);
                }
                Ok(_) => continue,
                Err(error) => return Err(TransferError::Storage(error)),
            }
        }
        if id.is_empty() {
            return Err(TransferError::Storage(io::Error::other(
                "could not allocate a unique transfer id",
            )));
        }
        let setup = (|| -> Result<(), TransferError> {
            record.id = id.clone();
            record.validate(&id)?;
            if record.kind == TransferKind::Import {
                create_private_empty_file(&dir.join(UPLOAD_PART))?;
            }
            let mut bytes = serde_json::to_vec_pretty(&record).map_err(|_| TransferError::Corrupt)?;
            bytes.push(b'\n');
            if bytes.len() as u64 > MAX_META_BYTES {
                return Err(TransferError::Corrupt);
            }
            write_metadata_atomic(&dir.join(META_FILE), &dir, &bytes)?;
            sync_dir(&dir).map_err(TransferError::Storage)?;
            sync_dir(&root).map_err(TransferError::Storage)?;
            Ok(())
        })();
        if setup.is_err() {
            let _ = remove_slot_files(&dir);
        }
        setup?;
        Ok(record)
    }

    /// Reclaim same-owner Uploading/Ready slots whose epoch or settings
    /// revision went stale, so a settings change, logout or password
    /// rotation cannot block the owner from starting a fresh transfer.
    /// Helper-owned states and other concurrent login/owner bindings are
    /// preserved.
    fn sweep_stale_for_begin_locked(&self, owner_id: u64, epoch: i64, revision: u64) -> Result<(), TransferError> {
        let root = self.root();
        let mut removed = false;
        for entry in fs::read_dir(&root).map_err(TransferError::Storage)? {
            let entry = entry.map_err(TransferError::Storage)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            let Ok(record) = self.load_record(&name) else {
                continue;
            };
            if record.owner_id != owner_id
                || record.restore_confirmed
                || !matches!(record.state, TransferState::Uploading | TransferState::Ready)
            {
                continue;
            }
            if record.epoch == epoch && record.revision == revision {
                continue;
            }
            if remove_slot_files(&path)? {
                removed = true;
            }
        }
        if removed {
            sync_dir(&root).map_err(TransferError::Storage)?;
        }
        Ok(())
    }

    fn ensure_no_active_locked(&self) -> Result<(), TransferError> {
        let root = self.root();
        let now = unix_now();
        for entry in fs::read_dir(&root).map_err(TransferError::Storage)? {
            let entry = entry.map_err(TransferError::Storage)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            let Ok(record) = self.load_record(&name) else {
                continue;
            };
            if record.state.is_active() && !is_expired(&record, now) {
                return Err(TransferError::Active);
            }
        }
        Ok(())
    }

    fn sweep_locked(&self, now: u64, remove_failed: bool) -> Result<Vec<String>, TransferError> {
        let root = self.root();
        let mut removed = Vec::new();
        let mut retained: Vec<Record> = Vec::new();
        for entry in fs::read_dir(&root).map_err(TransferError::Storage)? {
            let entry = entry.map_err(TransferError::Storage)?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            match self.load_record(&name) {
                Ok(mut record) => {
                    if record.state == TransferState::Uploading {
                        match self.repair_upload_state_locked(&name, &mut record) {
                            Ok(()) | Err(TransferError::Corrupt) => {}
                            Err(_) => continue,
                        }
                    }
                    let expired =
                        !record.state.is_protected() && now >= record.updated_at.saturating_add(TRANSFER_TTL.as_secs());
                    let failed = remove_failed && record.state == TransferState::Failed;
                    if expired || failed {
                        if remove_slot_files(&path)? {
                            removed.push(name);
                        }
                    } else {
                        retained.push(record);
                    }
                }
                Err(TransferError::NotFound | TransferError::Corrupt | TransferError::Unsafe) => {
                    // Orphan/corrupt slot without readable metadata: only
                    // reclaim once the directory itself is past TTL, and
                    // only when every entry is a known regular file.
                    if let Some(modified) = modified_secs(&path)
                        && now >= modified.saturating_add(TRANSFER_TTL.as_secs())
                        && remove_slot_files(&path)?
                    {
                        removed.push(name);
                    }
                }
                Err(_) => {}
            }
        }
        // Bound retained safe terminal slots for this generation. Never
        // touch active/helper/Ready slots or records from another generation.
        let mut candidates: Vec<Record> = retained
            .into_iter()
            .filter(|record| {
                record.generation == self.generation
                    && matches!(
                        record.state,
                        TransferState::Cancelled | TransferState::Failed | TransferState::Committed
                    )
            })
            .collect();
        let cap = if remove_failed {
            MAX_RETAINED_TERMINAL_SLOTS.saturating_sub(1)
        } else {
            MAX_RETAINED_TERMINAL_SLOTS
        };
        if candidates.len() > cap {
            candidates.sort_by(|left, right| {
                left.updated_at
                    .cmp(&right.updated_at)
                    .then_with(|| left.id.cmp(&right.id))
            });
            let excess = candidates.len() - cap;
            for record in candidates.into_iter().take(excess) {
                let path = root.join(&record.id);
                if remove_slot_files(&path)? {
                    removed.push(record.id);
                }
            }
        }
        if !removed.is_empty() {
            sync_dir(&root).map_err(TransferError::Storage)?;
        }
        Ok(removed)
    }

    fn disk_record_matches(&self, record: &Record) -> bool {
        self.load_record(&record.id).is_ok_and(|disk| {
            disk.state == record.state
                && disk.offset == record.offset
                && disk.updated_at == record.updated_at
                && disk.error == record.error
        })
    }

    fn repair_upload_state_locked(&self, id: &str, record: &mut Record) -> Result<(), TransferError> {
        if record.state != TransferState::Uploading || record.kind != TransferKind::Import {
            return Ok(());
        }
        let slot = self.slot_dir_for_read(id)?;
        let corrupt = match fs::symlink_metadata(slot.join(UPLOAD_ZIP)) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(TransferError::Storage(error)),
        };
        let part = slot.join(UPLOAD_PART);
        let part_error = match fs::symlink_metadata(&part) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Some(TransferError::Unsafe),
            Ok(_) => None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(TransferError::Corrupt),
            Err(error) => Some(TransferError::Storage(error)),
        };
        if corrupt || matches!(part_error, Some(TransferError::Corrupt)) {
            self.mark_failed_locked(record, "recovery_failed");
            return Err(TransferError::Corrupt);
        }
        if let Some(error) = part_error {
            return Err(error);
        }
        Ok(())
    }

    fn mark_failed_locked(&self, record: &mut Record, code: &'static str) {
        record.state = TransferState::Failed;
        record.error = Some(code.to_owned());
        record.updated_at = unix_now();
        let _ = self.save_record(record);
    }

    fn rollback_path_tail(&self, part: &Path, record: &mut Record, prior_offset: u64) {
        let ok = match open_private_write_nofollow(part) {
            Ok(file) => rollback_file_to(&file, prior_offset),
            Err(_) => false,
        };
        if !ok {
            record.offset = prior_offset;
            self.mark_failed_locked(record, "storage");
        }
    }
}

fn rollback_export_publish(zip: &Path, tmp: &Path) {
    if fs::rename(zip, tmp).is_ok() {
        return;
    }
    match fs::symlink_metadata(zip) {
        Ok(metadata) if metadata.file_type().is_file() && !metadata.file_type().is_symlink() => {
            let _ = fs::remove_file(zip);
        }
        _ => {}
    }
}

fn verify_export_archive(path: &Path) -> Result<(), TransferError> {
    let file = open_regular_read(path).map_err(|_| TransferError::Corrupt)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| TransferError::Corrupt)?;
    if archive.is_empty() {
        return Err(TransferError::Corrupt);
    }
    let mut entry = archive.by_name("manifest.json").map_err(|_| TransferError::Corrupt)?;
    let mut bytes = Vec::new();
    entry
        .by_ref()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| TransferError::Corrupt)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(TransferError::Corrupt);
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| TransferError::Corrupt)?;
    if manifest.format != FORMAT || manifest.version != VERSION {
        return Err(TransferError::Corrupt);
    }
    Ok(())
}

fn rollback_file_to(file: &File, prior_offset: u64) -> bool {
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    if metadata.len() < prior_offset {
        return false;
    }
    if metadata.len() > prior_offset && file.set_len(prior_offset).is_err() {
        return false;
    }
    file.sync_all().is_ok() && file.metadata().is_ok_and(|metadata| metadata.len() == prior_offset)
}

fn rollback_tail(store: &TransferStore, file: &mut File, record: &mut Record, prior_offset: u64) {
    if !rollback_file_to(file, prior_offset) {
        record.offset = prior_offset;
        store.mark_failed_locked(record, "storage");
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_binding_text(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_AUDIENCE_BYTES && !value.chars().any(char::is_control)
}

fn is_expired(record: &Record, now: u64) -> bool {
    !record.state.is_protected() && now >= record.updated_at.saturating_add(TRANSFER_TTL.as_secs())
}

fn modified_secs(path: &Path) -> Option<u64> {
    let modified = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
    )
}

fn slot_of(record: Record) -> SupervisorSlot {
    SupervisorSlot {
        id: record.id,
        kind: record.kind,
        state: record.state,
        owner_id: record.owner_id,
        audience: record.audience,
        epoch: record.epoch,
        revision: record.revision,
        size: record.size,
        cancel_requested: record.cancel_requested,
        restore_confirmed: record.restore_confirmed,
    }
}

fn check_binding(
    record: &Record,
    owner_id: u64,
    audience: &str,
    epoch: i64,
    revision: u64,
) -> Result<(), TransferError> {
    if record.owner_id != owner_id || record.audience != audience || record.epoch != epoch {
        return Err(TransferError::NotFound);
    }
    if record.revision != revision {
        return Err(TransferError::RevisionConflict);
    }
    Ok(())
}

/// Management/status/delete authority: the same login generation
/// (owner+audience+epoch) may view, cancel or clean up its slot even after
/// the settings revision changes. Terminal restore outcomes stay
/// addressable by the current owner after epoch rotation. Append, download,
/// preview and confirm still use `check_binding` with exact revision.
fn check_management_binding(record: &Record, owner_id: u64, audience: &str, epoch: i64) -> Result<(), TransferError> {
    if record.owner_id == owner_id && record.audience == audience && record.epoch == epoch {
        return Ok(());
    }
    if record.restore_confirmed
        && record.kind == TransferKind::Import
        && record.owner_id == owner_id
        && matches!(record.state, TransferState::Committed | TransferState::Failed)
    {
        return Ok(());
    }
    Err(TransferError::NotFound)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn is_real_dir(path: &Path) -> Result<bool, TransferError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(!metadata.file_type().is_symlink() && metadata.is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(TransferError::Storage(error)),
    }
}

fn random_id() -> Result<String, TransferError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| TransferError::Storage(io::Error::other("random generation failed")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn create_private_dir(path: &Path) -> Result<(), TransferError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path).map_err(TransferError::Storage)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(TransferError::Storage)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(path).map_err(TransferError::Storage)?;
    Ok(())
}

fn create_private_empty_file(path: &Path) -> Result<(), TransferError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(TransferError::Storage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(TransferError::Storage)?;
    }
    file.sync_all().map_err(TransferError::Storage)?;
    Ok(())
}

fn open_regular_read(path: &Path) -> Result<File, TransferError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(TransferError::NotFound),
        Err(error) => return Err(TransferError::Storage(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(TransferError::Unsafe);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(TransferError::Storage)?;
    if !file.metadata().map_err(TransferError::Storage)?.is_file() {
        return Err(TransferError::Unsafe);
    }
    Ok(file)
}

fn open_private_write_nofollow(path: &Path) -> Result<File, TransferError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(TransferError::NotFound),
        Err(error) => return Err(TransferError::Storage(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(TransferError::Unsafe);
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(TransferError::Storage)?;
    if !file.metadata().map_err(TransferError::Storage)?.is_file() {
        return Err(TransferError::Unsafe);
    }
    Ok(file)
}

fn open_lock_file(path: &Path) -> Result<File, TransferError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Err(TransferError::Unsafe),
        Ok(_) => {
            let mut options = OpenOptions::new();
            options.read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.custom_flags(libc::O_NOFOLLOW);
            }
            let file = options.open(path).map_err(TransferError::Storage)?;
            if !file.metadata().map_err(TransferError::Storage)?.is_file() {
                return Err(TransferError::Unsafe);
            }
            Ok(file)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
                options.custom_flags(libc::O_NOFOLLOW);
            }
            match options.open(path) {
                Ok(file) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt as _;
                        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(TransferError::Storage)?;
                    }
                    Ok(file)
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => open_lock_file(path),
                Err(error) => Err(TransferError::Storage(error)),
            }
        }
        Err(error) => Err(TransferError::Storage(error)),
    }
}

fn write_metadata_atomic(path: &Path, dir: &Path, bytes: &[u8]) -> Result<(), TransferError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = dir.join(format!(
        ".{META_FILE}.tmp-{}-{nanos}-{}",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<(), TransferError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&temp).map_err(TransferError::Storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).map_err(TransferError::Storage)?;
        }
        file.write_all(bytes).map_err(TransferError::Storage)?;
        file.sync_all().map_err(TransferError::Storage)?;
        drop(file);
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(TransferError::Unsafe);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(TransferError::Storage(error)),
        }
        fs::rename(&temp, path).map_err(TransferError::Storage)?;
        sync_dir(dir).map_err(TransferError::Storage)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Removes only known regular slot files. Any unknown, symlinked or
/// non-regular entry leaves the entire slot untouched.
fn remove_slot_files(dir: &Path) -> Result<bool, TransferError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(TransferError::Storage(error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(TransferError::Storage)?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Ok(false);
        };
        let metadata_temp = name
            .strip_prefix('.')
            .is_some_and(|rest| rest.starts_with(&format!("{META_FILE}.tmp-")));
        let helper_temp = name.starts_with(".preview.json.tmp-")
            || (name.starts_with(".cv-workspace-export-") && name.ends_with(".zip.tmp"));
        if !KNOWN_SLOT_FILES.contains(&name.as_str()) && !metadata_temp && !helper_temp {
            return Ok(false);
        }
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(TransferError::Storage(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Ok(false);
        }
        names.push(name);
    }
    for name in names {
        match fs::remove_file(dir.join(&name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(TransferError::Storage(error)),
        }
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(TransferError::Storage(error)),
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    let handle = File::open(dir)?;
    handle.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}
