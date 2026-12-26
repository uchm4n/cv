use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use url::Url;

use super::StandaloneError;
use super::backup::{
    BackupSummary, Counts, FORMAT, MAX_MANIFEST_BYTES, MAX_MEMBERS, MAX_RECORDS_BYTES, MAX_TOTAL_BYTES, Manifest,
    Records,
};
use super::child::{self, ChildConfig};
use super::settings;
use super::{Paths, database, knowledge};
use crate::config::services::{AiProvider, DEFAULT_EVALUATION_TIMEOUT_SECONDS};
use crate::models::{CvType, PICKED_MAPPING_VERSION};
use crate::services::knowledge::key;
use crate::support::rich_text::sanitize_rich_text;

/// Size ceilings for one archive. Defaults are the brief caps; the
/// fields exist so tests can exercise the deflate-bomb path with tiny
/// fixtures instead of allocating gigabytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub manifest_bytes: u64,
    pub records_bytes: u64,
    pub members: u64,
    pub total_bytes: u64,
    pub max_expansion_ratio: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            manifest_bytes: MAX_MANIFEST_BYTES,
            records_bytes: MAX_RECORDS_BYTES,
            members: MAX_MEMBERS,
            total_bytes: MAX_TOTAL_BYTES,
            // Per-member declared expansion ceiling. The absolute caps
            // enforced while streaming are the primary bomb bound; this
            // rejects tiny archives that claim to expand without limit.
            max_expansion_ratio: 10_000,
        }
    }
}

/// A validated, read-only preview of an archive. `digest` is the
/// SHA-256 of the archive file bytes themselves (recomputed here,
/// never taken from the manifest), and `summary` counts are
/// recomputed from `records.json`, never trusted from the manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorePreview {
    pub digest: String,
    pub version: u16,
    pub summary: BackupSummary,
    pub warnings: Vec<String>,
    pub created_at: String,
    pub uncompressed_size: u64,
}

/// Advisory result written by the private `workspace:inspect` helper.
/// The supervisor validates this bounded schema and the fixed slot path,
/// then re-runs `prepare_pending` (which re-inspects the archive) before
/// storing a pending preview; confirmation/apply re-inspect again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectionResult {
    pub schema: u32,
    pub source: PathBuf,
    pub output: PathBuf,
    pub digest: String,
    pub archive_version: u16,
    pub summary: BackupSummary,
    pub warnings: Vec<String>,
    pub created_at: String,
    pub uncompressed_size: u64,
}

pub const INSPECTION_RESULT_SCHEMA: u32 = 1;
pub const MAX_INSPECTION_RESULT_BYTES: u64 = 1024 * 1024;
const MAX_RESULT_WARNINGS: usize = 16;
const MAX_RESULT_WARNING_BYTES: usize = 4096;

impl InspectionResult {
    pub fn from_preview(source: PathBuf, output: PathBuf, preview: RestorePreview) -> Self {
        Self {
            schema: INSPECTION_RESULT_SCHEMA,
            source,
            output,
            digest: preview.digest,
            archive_version: preview.version,
            summary: preview.summary,
            warnings: preview.warnings,
            created_at: preview.created_at,
            uncompressed_size: preview.uncompressed_size,
        }
    }

    pub fn write(&self, path: &Path) -> Result<(), StandaloneError> {
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|_| StandaloneError::InvalidArchive)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_INSPECTION_RESULT_BYTES {
            return Err(StandaloneError::InvalidArchive);
        }
        settings::write_private_atomic(path, &bytes).map_err(StandaloneError::Io)
    }

    pub fn load(path: &Path, expected_source: &Path, expected_output: &Path) -> Result<Self, StandaloneError> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return bad(),
            Err(error) => return Err(StandaloneError::Io(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return bad();
        }
        if metadata.len() > MAX_INSPECTION_RESULT_BYTES {
            return bad();
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .map_err(StandaloneError::Io)?
            .take(MAX_INSPECTION_RESULT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(StandaloneError::Io)?;
        if bytes.len() as u64 > MAX_INSPECTION_RESULT_BYTES {
            return bad();
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidArchive)?;
        let object = value.as_object().ok_or(StandaloneError::InvalidArchive)?;
        let expected_keys = [
            "schema",
            "source",
            "output",
            "digest",
            "archive_version",
            "summary",
            "warnings",
            "created_at",
            "uncompressed_size",
        ];
        if object.len() != expected_keys.len() || expected_keys.iter().any(|key| !object.contains_key(*key)) {
            return bad();
        }
        let summary = object
            .get("summary")
            .and_then(serde_json::Value::as_object)
            .ok_or(StandaloneError::InvalidArchive)?;
        let summary_keys = ["profiles", "pipelines", "documents", "bytes"];
        if summary.len() != summary_keys.len() || summary_keys.iter().any(|key| !summary.contains_key(*key)) {
            return bad();
        }
        let result: Self = serde_json::from_value(value).map_err(|_| StandaloneError::InvalidArchive)?;
        result.validate(expected_source, expected_output)?;
        Ok(result)
    }

    fn validate(&self, expected_source: &Path, expected_output: &Path) -> Result<(), StandaloneError> {
        if self.schema != INSPECTION_RESULT_SCHEMA || self.source != expected_source || self.output != expected_output {
            return bad();
        }
        if !valid_digest(&self.digest) || !matches!(self.archive_version, 1..=3) {
            return bad();
        }
        if self.created_at.is_empty() || self.created_at.len() > 32 || self.created_at.chars().any(char::is_control) {
            return bad();
        }
        if self.uncompressed_size > MAX_TOTAL_BYTES || self.summary.bytes > super::transfer::MAX_TRANSFER_BYTES {
            return bad();
        }
        if self.summary.profiles > MAX_MEMBERS
            || self.summary.pipelines > MAX_MEMBERS
            || self.summary.documents > MAX_MEMBERS
        {
            return bad();
        }
        if self.warnings.len() > MAX_RESULT_WARNINGS
            || self
                .warnings
                .iter()
                .any(|warning| warning.len() > MAX_RESULT_WARNING_BYTES)
        {
            return bad();
        }
        Ok(())
    }
}

/// Shared native/server preview preparation: inspect only the supplied
/// private archive path, convert the validated preview into the existing
/// digest/preview-id record, and persist it in the active generation.
/// Callers re-check owner/revision binding and staging space around it.
pub fn prepare_pending(
    dir: &Path,
    source: &Path,
    owner_id: u64,
    settings_revision: u64,
) -> Result<PendingPreview, StandaloneError> {
    if !source.is_absolute() {
        return bad();
    }
    let preview = inspect_with_limits(source, &Limits::default())?;
    let pending = PendingPreview::new(
        source.to_path_buf(),
        preview.digest,
        preview.version,
        preview.summary,
        preview.created_at,
        preview.warnings,
        settings_revision,
        owner_id,
        preview.uncompressed_size,
    )?;
    store_pending(dir, &pending)?;
    Ok(pending)
}

/// The supervisor-side record of one previewed archive: the chosen
/// source path (native dialog only, never caller-supplied), the exact
/// archive digest, the settings revision it was previewed under, and
/// the owning user. Lives under the generation directory; approval
/// re-verifies owner, digest, and revision before any restore.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPreview {
    pub version: u32,
    pub preview_id: String,
    pub source: PathBuf,
    pub digest: String,
    pub archive_version: u16,
    pub summary: BackupSummary,
    pub warnings: Vec<String>,
    pub created_at: String,
    pub uncompressed_size: u64,
    pub settings_revision: u64,
    pub owner_id: u64,
    pub approved: bool,
}

const PENDING_FILE: &str = "restore-preview.json";
const PENDING_VERSION: u32 = 1;
const MAX_PENDING_BYTES: u64 = 1024 * 1024;

impl PendingPreview {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        source: PathBuf,
        digest: String,
        archive_version: u16,
        summary: BackupSummary,
        created_at: String,
        warnings: Vec<String>,
        settings_revision: u64,
        owner_id: u64,
        uncompressed_size: u64,
    ) -> Result<Self, StandaloneError> {
        Ok(Self {
            version: PENDING_VERSION,
            preview_id: preview_id()?,
            source,
            digest,
            archive_version,
            summary,
            warnings,
            created_at,
            uncompressed_size,
            settings_revision,
            owner_id,
            approved: false,
        })
    }
}

fn preview_id() -> Result<String, StandaloneError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| StandaloneError::Io(io::Error::other("random generation failed")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn store_pending(dir: &Path, pending: &PendingPreview) -> Result<(), StandaloneError> {
    let mut bytes = serde_json::to_vec_pretty(pending).map_err(|_| StandaloneError::InvalidArchive)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&dir.join(PENDING_FILE), &bytes).map_err(StandaloneError::Io)
}

pub fn load_pending(dir: &Path) -> Result<Option<PendingPreview>, StandaloneError> {
    let path = dir.join(PENDING_FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => return Err(StandaloneError::InvalidArchive),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .map_err(StandaloneError::Io)?
        .take(MAX_PENDING_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(StandaloneError::Io)?;
    if bytes.len() as u64 > MAX_PENDING_BYTES {
        return Err(StandaloneError::InvalidArchive);
    }
    let pending: PendingPreview = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidArchive)?;
    if pending.version != PENDING_VERSION || !valid_digest(&pending.digest) || pending.preview_id.is_empty() {
        return Err(StandaloneError::InvalidArchive);
    }
    Ok(Some(pending))
}

pub fn clear_pending(dir: &Path) -> Result<(), StandaloneError> {
    let removed = match fs::remove_file(dir.join(PENDING_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StandaloneError::Io(error)),
    };
    cleanup_pending_temps(dir);
    removed
}

/// Remove only this module's private atomic-write temp siblings
/// (`.restore-preview.json.tmp-*` regular non-symlink files) without
/// touching the pending preview or unrelated entries.
pub fn cleanup_pending_temps(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(".restore-preview.json.tmp-") {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        let _ = fs::remove_file(entry.path());
    }
}

/// Reload the stored preview and confirm it still belongs to
/// `owner_id` under the current settings `revision`.
pub fn verify_pending(dir: &Path, owner_id: u64, revision: u64) -> Result<PendingPreview, StandaloneError> {
    let pending = load_pending(dir)?.ok_or(StandaloneError::InvalidArchive)?;
    if pending.owner_id != owner_id {
        return Err(StandaloneError::InvalidArchive);
    }
    if pending.settings_revision != revision {
        return Err(StandaloneError::RevisionConflict);
    }
    Ok(pending)
}

/// Approval gate: re-verify owner + revision, re-inspect the exact
/// source file and compare its recomputed digest, then mark the
/// stored preview approved. Task 3 replaces the marker with the
/// staged apply; the binding checks here are the ones it consumes.
pub fn approve_pending(dir: &Path, owner_id: u64, revision: u64) -> Result<PendingPreview, StandaloneError> {
    let mut pending = verify_pending(dir, owner_id, revision)?;
    let preview = inspect(&pending.source)?;
    if preview.digest != pending.digest || preview.version != pending.archive_version {
        let _ = clear_pending(dir);
        return Err(StandaloneError::InvalidArchive);
    }
    pending.approved = true;
    store_pending(dir, &pending)?;
    Ok(pending)
}

/// Free bytes on the volume holding `dir` (best effort on platforms
/// without a probe returns an unbounded value; the staged write in
/// Task 3 still fails safely there).
pub fn free_bytes(dir: &Path) -> Result<u64, StandaloneError> {
    free_bytes_inner(dir)
}

#[cfg(unix)]
fn free_bytes_inner(dir: &Path) -> Result<u64, StandaloneError> {
    let c_path =
        std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).map_err(|_| StandaloneError::InvalidArchive)?;
    let mut stat = unsafe { std::mem::zeroed::<libc::statvfs>() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(StandaloneError::Io(io::Error::last_os_error()));
    }
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(windows)]
fn free_bytes_inner(dir: &Path) -> Result<u64, StandaloneError> {
    use std::os::windows::ffi::OsStrExt as _;
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory_name: *const u16,
            free_bytes_for_caller: *mut u64,
            total_bytes: *mut u64,
            total_free_bytes: *mut u64,
        ) -> i32;
    }
    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    wide.push(0);
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available as *mut u64,
            &mut total as *mut u64,
            &mut free as *mut u64,
        )
    };
    if ok == 0 {
        return Err(StandaloneError::Io(io::Error::last_os_error()));
    }
    Ok(available)
}

#[cfg(not(any(unix, windows)))]
fn free_bytes_inner(dir: &Path) -> Result<u64, StandaloneError> {
    let _ = dir;
    Ok(u64::MAX)
}

pub fn ensure_staging_space(dir: &Path, needed: u64) -> Result<(), StandaloneError> {
    if free_bytes(dir)? < needed {
        return Err(StandaloneError::ArchiveTooLarge);
    }
    Ok(())
}

fn bad<T>() -> Result<T, StandaloneError> {
    Err(StandaloneError::InvalidArchive)
}

fn too_large<T>() -> Result<T, StandaloneError> {
    Err(StandaloneError::ArchiveTooLarge)
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemberKind {
    Manifest,
    Records,
    Document,
    IntroMedia,
}

const RESERVED_STEMS: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Explicit allowlist for archive member names. Only `manifest.json`,
/// `records.json`, `files/documents/<safe relative path>`, and the two
/// intro-media files may exist; every component must be a plain,
/// Windows-safe relative path segment.
fn member_kind(name: &str) -> Result<MemberKind, StandaloneError> {
    if name.is_empty()
        || name.len() > 4096
        || name.starts_with('/')
        || name
            .bytes()
            .any(|byte| byte == b'\\' || byte == b':' || byte < 0x20 || byte == 0x7f)
    {
        return bad();
    }
    // NUL cannot appear in a Rust &str from zip decoding paths we take,
    // but a decoded name containing it is rejected by the control-char
    // check above (0x00 < 0x20).
    let components: Vec<&str> = name.split('/').collect();
    for component in &components {
        if component.is_empty()
            || component.len() > 255
            || *component == "."
            || *component == ".."
            || component.ends_with('.')
            || component.ends_with(' ')
        {
            return bad();
        }
        let stem = component.split('.').next().unwrap_or_default().to_ascii_uppercase();
        if RESERVED_STEMS.contains(&stem.as_str()) {
            return bad();
        }
    }
    match components.as_slice() {
        ["manifest.json"] => Ok(MemberKind::Manifest),
        ["records.json"] => Ok(MemberKind::Records),
        ["files", "intro_media", "intro.mp3" | "intro.mp4"] => Ok(MemberKind::IntroMedia),
        ["files", "documents", ..] if components.len() >= 3 => Ok(MemberKind::Document),
        _ => bad(),
    }
}

/// Read-only validation of one archive file. Never writes anywhere:
/// members are hashed and counted in memory-bounded streaming reads,
/// `records.json` alone is buffered (its own cap), and nothing is
/// extracted to disk. Checksums detect corruption, not authorship.
pub fn inspect(source: &Path) -> Result<RestorePreview, StandaloneError> {
    inspect_with_limits(source, &Limits::default())
}

pub fn inspect_with_limits(source: &Path, limits: &Limits) -> Result<RestorePreview, StandaloneError> {
    Ok(load_archive(source, limits)?.preview)
}

/// One fully validated archive: manifest and typed records exactly as
/// read from the bytes, plus the public preview derived from them.
/// Restore staging consumes this same loader so inspection, import,
/// and file extraction can never disagree about what was validated.
struct LoadedArchive {
    manifest: Manifest,
    records: Records,
    preview: RestorePreview,
}

fn load_archive(source: &Path, limits: &Limits) -> Result<LoadedArchive, StandaloneError> {
    let metadata = fs::symlink_metadata(source).map_err(StandaloneError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return bad();
    }
    let digest = file_digest(source)?;
    let archive_bytes = metadata.len();

    let file = fs::File::open(source).map_err(StandaloneError::Io)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| StandaloneError::InvalidArchive)?;
    if zip.is_empty() {
        return bad();
    }
    if zip.len() as u64 > limits.members {
        return too_large();
    }

    let mut kinds: HashMap<String, MemberKind> = HashMap::new();
    let mut folded: HashSet<String> = HashSet::new();
    let mut declared_total: u64 = 0;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|_| StandaloneError::InvalidArchive)?;
        let name = entry.name().to_string();
        let kind = member_kind(&name)?;
        if entry.is_dir() || entry.is_symlink() || entry.enclosed_name().is_none() {
            return bad();
        }
        if let Some(mode) = entry.unix_mode() {
            let file_type = mode & 0o170000;
            if file_type != 0 && file_type != 0o100000 {
                return bad();
            }
        }
        if !folded.insert(name.to_lowercase()) {
            return bad();
        }
        let (size, compressed) = (entry.size(), entry.compressed_size());
        match kind {
            MemberKind::Manifest if size > limits.manifest_bytes => return too_large(),
            MemberKind::Records if size > limits.records_bytes => return too_large(),
            _ => {}
        }
        if size >= 4096 && compressed > 0 && size > compressed.saturating_mul(limits.max_expansion_ratio) {
            return too_large();
        }
        if kind != MemberKind::Manifest {
            declared_total = declared_total
                .checked_add(size)
                .ok_or(StandaloneError::ArchiveTooLarge)?;
            if declared_total > limits.total_bytes {
                return too_large();
            }
        }
        kinds.insert(name, kind);
    }
    if !kinds.contains_key("manifest.json") || !kinds.contains_key("records.json") {
        return bad();
    }

    let manifest = read_manifest(&mut zip, limits)?;
    if manifest.format != FORMAT || !matches!(manifest.version, 1..=3) {
        return bad();
    }
    let version = u16::try_from(manifest.version).map_err(|_| StandaloneError::InvalidArchive)?;
    if manifest.created_at.is_empty() || manifest.created_at.len() > 32 {
        return bad();
    }
    validate_manifest_members(&manifest, &kinds, limits)?;

    // Stream every declared member: recompute size + SHA-256 from the
    // bytes actually read (aborting at the caps), keep only records.
    let mut records_bytes: Vec<u8> = Vec::new();
    let mut total_actual: u64 = 0;
    for member in &manifest.members {
        let mut entry = zip.by_name(&member.name).map_err(|_| StandaloneError::InvalidArchive)?;
        let keep = member.name == "records.json";
        let mut hasher = Sha256::new();
        let mut read = [0u8; 8192];
        let mut count: u64 = 0;
        loop {
            let n = entry.read(&mut read).map_err(|_| StandaloneError::InvalidArchive)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            if count > member.bytes {
                return bad();
            }
            total_actual += n as u64;
            if total_actual > limits.total_bytes {
                return too_large();
            }
            // The records member is the one buffered into memory, so
            // its actually-read cap binds here regardless of what the
            // ZIP headers or manifest claim about its size.
            if keep && count > limits.records_bytes {
                return too_large();
            }
            hasher.update(&read[..n]);
            if keep {
                records_bytes.extend_from_slice(&read[..n]);
            }
        }
        if count != member.bytes || hex(&hasher.finalize()) != member.sha256 {
            return bad();
        }
    }

    let records: Records = serde_json::from_slice(&records_bytes).map_err(|_| StandaloneError::InvalidArchive)?;
    let documents = kinds.values().filter(|kind| **kind == MemberKind::Document).count() as u64;
    let mut recomputed = validate_records(&records, manifest.version)?;
    recomputed.documents = documents;
    if recomputed != manifest.counts {
        return bad();
    }

    let preview = RestorePreview {
        digest,
        version,
        summary: BackupSummary {
            profiles: recomputed.profiles,
            pipelines: recomputed.pipelines,
            documents,
            bytes: archive_bytes,
        },
        warnings: preview_warnings(),
        created_at: manifest.created_at.clone(),
        uncompressed_size: manifest.uncompressed_size,
    };
    Ok(LoadedArchive {
        manifest,
        records,
        preview,
    })
}

fn preview_warnings() -> Vec<String> {
    vec![
        "This archive is private and unencrypted: anyone who can read the file can read everything in it.".into(),
        "Secrets and sign-in data are not included. After restoring, set up your AI key again.".into(),
        "Work that was running when this archive was made is included only as interrupted history and will never run automatically.".into(),
        "Scheduled sources stay disabled after a restore until you turn them on again.".into(),
    ]
}

fn read_manifest(zip: &mut zip::ZipArchive<fs::File>, limits: &Limits) -> Result<Manifest, StandaloneError> {
    let entry = zip
        .by_name("manifest.json")
        .map_err(|_| StandaloneError::InvalidArchive)?;
    let mut bytes = Vec::new();
    entry
        .take(limits.manifest_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| StandaloneError::InvalidArchive)?;
    if bytes.len() as u64 > limits.manifest_bytes {
        return too_large();
    }
    serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidArchive)
}

fn validate_manifest_members(
    manifest: &Manifest,
    kinds: &HashMap<String, MemberKind>,
    limits: &Limits,
) -> Result<(), StandaloneError> {
    if manifest.members.len() + 1 != kinds.len() {
        return bad();
    }
    let mut folded: HashSet<String> = HashSet::new();
    let mut sum: u64 = 0;
    for member in &manifest.members {
        let kind = member_kind(&member.name)?;
        if kind == MemberKind::Manifest || !valid_digest(&member.sha256) {
            return bad();
        }
        // Declared sizes are attacker-controlled too: the records
        // member and the total must fit the caps as declared, not
        // only as read.
        if kind == MemberKind::Records && member.bytes > limits.records_bytes {
            return too_large();
        }
        if !folded.insert(member.name.to_lowercase()) {
            return bad();
        }
        sum = sum.checked_add(member.bytes).ok_or(StandaloneError::ArchiveTooLarge)?;
    }
    if sum > limits.total_bytes {
        return too_large();
    }
    // uncompressed_size excludes manifest.json itself (see Manifest).
    if sum != manifest.uncompressed_size {
        return bad();
    }
    let declared: HashSet<&str> = manifest.members.iter().map(|member| member.name.as_str()).collect();
    for name in kinds.keys() {
        if name != "manifest.json" && !declared.contains(name.as_str()) {
            return bad();
        }
    }
    if declared.iter().any(|name| !kinds.contains_key(*name)) {
        return bad();
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn file_digest(source: &Path) -> Result<String, StandaloneError> {
    let mut file = fs::File::open(source).map_err(StandaloneError::Io)?;
    let mut hasher = Sha256::new();
    let mut read = [0u8; 16 * 1024];
    loop {
        let count = file.read(&mut read).map_err(StandaloneError::Io)?;
        if count == 0 {
            break;
        }
        hasher.update(&read[..count]);
    }
    Ok(hex(&hasher.finalize()))
}

fn check(condition: bool) -> Result<(), StandaloneError> {
    if condition { Ok(()) } else { bad() }
}

fn http_url(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|host| !host.is_empty())
    })
}

fn optional_https_url(value: &str) -> bool {
    value.is_empty()
        || Url::parse(value)
            .is_ok_and(|url| url.scheme() == "https" && url.host_str().is_some_and(|host| !host.is_empty()))
}

/// A navigable URL must not use a dangerous scheme. Relative or
/// unparseable values are left to the import step's own handling;
/// only an explicit non-web scheme is a hard graph error here.
fn dangerous_scheme(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| !matches!(url.scheme(), "http" | "https" | "about"))
}

const ACTIVE_HTML: &[&str] = &[
    "<script",
    "<iframe",
    "<svg",
    "<math",
    "<object",
    "<embed",
    "javascript:",
    "data:text/html",
    "onerror=",
    "onclick=",
    "onload=",
    "onsubmit=",
    "onfocus=",
    "onmouseover=",
];

fn active_html(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    ACTIVE_HTML.iter().any(|needle| lowered.contains(needle))
}

fn check_active_html(value: &str) -> Result<(), StandaloneError> {
    check(!active_html(value))
}

/// Fields sanitized by the same ammonia config at save time must
/// round-trip unchanged; anything else was not written by this app.
fn check_sanitized(value: &str) -> Result<(), StandaloneError> {
    check(sanitize_rich_text(value) == value)
}

fn check_non_empty(value: &str) -> Result<(), StandaloneError> {
    check(!value.trim().is_empty())
}

/// Complete-graph validation over the typed records. Every logical
/// reference must resolve inside the archive, statuses must be inert
/// history (queued/running work is an export-time impossibility and
/// a hand-made archive's executable state), and counts are recomputed
/// here for comparison against the manifest.
fn validate_records(records: &Records, version: u32) -> Result<Counts, StandaloneError> {
    // -- id sets first: pipelines and sources are reference targets.
    let mut pipeline_ids: HashSet<i64> = HashSet::new();
    for pipeline in &records.pipelines {
        check(pipeline.id > 0 && pipeline_ids.insert(pipeline.id))?;
        check(http_url(&pipeline.url) && http_url(&pipeline.original_url))?;
        if let Some(source_url) = &pipeline.source_url {
            check(http_url(source_url))?;
        }
        check(matches!(
            pipeline.status.as_str(),
            "fetched" | "evaluated" | "skipped" | "failed"
        ))?;
        check_non_empty(&pipeline.created_at)?;
        check_non_empty(&pipeline.updated_at)?;
        if let Some(payload) = &pipeline.payload {
            check(payload.is_object())?;
            if let Some(description) = payload.get("description").and_then(|value| value.as_str()) {
                check_active_html(description)?;
            }
            if let Some(apply_url) = payload.get("apply_url").and_then(|value| value.as_str())
                && !apply_url.is_empty()
            {
                check(!dangerous_scheme(apply_url))?;
            }
        }
    }
    let mut source_ids: HashSet<i64> = HashSet::new();
    for source in &records.sources {
        check(source.id > 0 && source_ids.insert(source.id))?;
        check(http_url(&source.url))?;
        check(crate::support::scan_sources::is_scan_interval_preset(
            source.scan_interval_seconds,
        ))?;
        if let Some(kind) = &source.kind {
            check(matches!(kind.as_str(), "json" | "xml" | "html"))?;
        }
        check_non_empty(&source.created_at)?;
        check_non_empty(&source.updated_at)?;
        if let Some(mapping) = &source.mapping {
            check(mapping.version <= PICKED_MAPPING_VERSION)?;
            check_non_empty(mapping.list.trim())?;
            for field in mapping.fields.values().chain(mapping.metadata.values()) {
                check_non_empty(field.select.trim())?;
            }
            if let Some(kind) = &source.kind {
                let mapping_kind = match mapping.kind {
                    crate::models::SourceKind::Json => "json",
                    crate::models::SourceKind::Xml => "xml",
                    crate::models::SourceKind::Html => "html",
                };
                check(mapping_kind == kind.as_str())?;
            }
        }
    }
    for pipeline in &records.pipelines {
        if let Some(source_id) = pipeline.source_id {
            check(source_ids.contains(&source_id))?;
        }
    }

    // -- profiles.
    let mut profile_ids: HashSet<u64> = HashSet::new();
    let mut by_id: HashMap<u64, &super::backup::ProfileRecord> = HashMap::new();
    let mut active_count: u64 = 0;
    for profile in &records.profiles {
        check(profile.id > 0 && profile_ids.insert(profile.id))?;
        by_id.insert(profile.id, profile);
        check(profile.cv_type.parse::<CvType>().is_ok())?;
        if profile.active {
            active_count += 1;
        }
        check_non_empty(&profile.created_at)?;
        check_non_empty(&profile.updated_at)?;
        check(optional_https_url(&profile.profile.linkedin_url))?;
        check(optional_https_url(&profile.profile.github_url))?;
        check_sanitized(&profile.profile.summary)?;
        for work in &profile.profile.work_history {
            check(optional_https_url(&work.company_url))?;
            for bullet in &work.bullets {
                check_sanitized(bullet)?;
            }
        }
        for project in &profile.profile.projects {
            check(optional_https_url(&project.url))?;
        }
        for certificate in &profile.profile.certificates {
            check(optional_https_url(&certificate.url))?;
        }
        if let Some(pipeline_id) = profile.pipeline_id {
            check(pipeline_ids.contains(&pipeline_id))?;
        }
    }
    check(active_count <= 1)?;
    for profile in &records.profiles {
        if let Some(base_id) = profile.base_cv_id {
            check(base_id != profile.id)?;
            let base = by_id.get(&base_id).ok_or(StandaloneError::InvalidArchive)?;
            // A base link must land on a base profile, never a
            // job-specific tailored CV.
            check(base.pipeline_id.is_none())?;
        }
    }
    check(!has_base_cycle(&records.profiles, &by_id))?;

    // -- scans.
    let mut scan_ids: HashSet<i64> = HashSet::new();
    for scan in &records.scans {
        check(scan.id > 0 && scan_ids.insert(scan.id))?;
        check(pipeline_ids.contains(&scan.pipeline_id))?;
        check(profile_ids.contains(&scan.cv_id))?;
        check(scan.score.is_finite() && scan.score >= 0.0)?;
        if version < 3 {
            check(!scan.suggestions_cleared)?;
        }
        check(matches!(
            scan.decision.as_str(),
            "apply" | "consider" | "research_first" | "skip"
        ))?;
        check(matches!(scan.confidence.as_str(), "low" | "medium" | "high"))?;
        check_active_html(&scan.summary)?;
        let evaluation = &scan.evaluation;
        check(evaluation.score.is_finite() && evaluation.score >= 0.0)?;
        check_active_html(&evaluation.summary)?;
        for text in evaluation
            .strengths
            .iter()
            .chain(&evaluation.gaps)
            .chain(&evaluation.red_flags)
        {
            check_active_html(text)?;
        }
        for requirement in &evaluation.requirements {
            check_active_html(&requirement.requirement)?;
            check_active_html(&requirement.evidence)?;
        }
        for dimension in &evaluation.dimensions {
            check_active_html(&dimension.reason)?;
        }
        check_active_html(&evaluation.next_action)?;
    }

    // -- cover letters.
    let mut letter_ids: HashSet<u64> = HashSet::new();
    for letter in &records.cover_letters {
        check(letter.id > 0 && letter_ids.insert(letter.id))?;
        check(pipeline_ids.contains(&letter.pipeline_id))?;
        check(profile_ids.contains(&letter.cv_id))?;
        check(optional_https_url(&letter.linkedin_url))?;
        check(optional_https_url(&letter.github_url))?;
        check_sanitized(&letter.content.greeting)?;
        check_sanitized(&letter.content.opening)?;
        check_sanitized(&letter.content.closing)?;
        for item in letter.content.highlights.iter().chain(&letter.content.body) {
            check_sanitized(item)?;
        }
    }

    // -- scan runs (inert history only).
    let mut scan_run_ids: HashSet<i64> = HashSet::new();
    for run in &records.scan_runs {
        check(run.id > 0 && scan_run_ids.insert(run.id))?;
        check(profile_ids.contains(&run.cv_id))?;
        check(matches!(run.status.as_str(), "completed" | "failed" | "interrupted"))?;
        check(run.max_jobs >= 0 && run.evaluated >= 0 && run.skipped >= 0 && run.failed >= 0 && run.duplicates >= 0)?;
    }

    // -- source settings: one per source.
    let mut settings_ids: HashSet<i64> = HashSet::new();
    let mut settings_sources: HashSet<i64> = HashSet::new();
    for item in &records.source_settings {
        check(item.id > 0 && settings_ids.insert(item.id))?;
        check(source_ids.contains(&item.source_id) && settings_sources.insert(item.source_id))?;
    }

    // -- assistant messages and their result cards. Card statuses use
    // the card vocabulary ("failed" for an interrupted run); both
    // vocabularies must be inert — queued/running anywhere rejects.
    let mut message_ids: HashSet<i64> = HashSet::new();
    for message in &records.assistant_messages {
        check(message.id > 0 && message_ids.insert(message.id))?;
        check(matches!(message.role.as_str(), "user" | "assistant"))?;
        check(matches!(message.status.as_str(), "complete" | "failed" | "interrupted"))?;
        for activity in &message.activities {
            check_non_empty(activity.tool.trim())?;
        }
        for result in &message.results {
            validate_result_card(result, &pipeline_ids, &profile_ids, &scan_run_ids)?;
        }
    }

    // -- apply runs (inert history only).
    let mut apply_ids: HashSet<i64> = HashSet::new();
    for run in &records.apply_runs {
        check(run.id > 0 && apply_ids.insert(run.id))?;
        check(pipeline_ids.contains(&run.pipeline_id))?;
        check(matches!(
            run.status.as_str(),
            "ready" | "failed" | "cancelled" | "interrupted"
        ))?;
        check(run.phase >= 0)?;
        for step in &run.steps {
            check_non_empty(step.step.trim())?;
            if let Some(url) = &step.url
                && !url.is_empty()
            {
                check(!dangerous_scheme(url))?;
            }
        }
    }

    // -- contact and preferences.
    if let Some(email) = &records.contact.email {
        check(
            email.len() <= 255
                && email.contains('@')
                && !email.bytes().any(|byte| byte.is_ascii_whitespace() || byte < 0x20),
        )?;
    }
    if let Some(step) = &records.contact.onboarding_step {
        check(matches!(
            step.as_str(),
            "welcome" | "profile" | "ai" | "browser" | "preferences" | "complete"
        ))?;
    }
    if let Some(preferences) = &records.preferences {
        if let Some(provider) = &preferences.ai_provider {
            check(provider.parse::<AiProvider>().is_ok())?;
        }
        check(matches!(preferences.browser_mode.as_str(), "auto" | "http" | "browser"))?;
        check(matches!(
            preferences.browser_window.as_str(),
            "minimized" | "visible" | "headless"
        ))?;
        check((1..=120).contains(&preferences.browser_timeout_seconds))?;
        check(preferences.browser_settle_ms <= 10_000)?;
        check((1..=8).contains(&preferences.worker_concurrency))?;
    }

    // Documents count is reconciled by the caller against actual
    // entries; every other count recomputes from the records alone.
    Ok(Counts {
        profiles: records.profiles.len() as u64,
        cover_letters: records.cover_letters.len() as u64,
        pipelines: records.pipelines.len() as u64,
        scans: records.scans.len() as u64,
        scan_runs: records.scan_runs.len() as u64,
        sources: records.sources.len() as u64,
        source_settings: records.source_settings.len() as u64,
        assistant_messages: records.assistant_messages.len() as u64,
        apply_runs: records.apply_runs.len() as u64,
        documents: 0,
        knowledge: knowledge::validate(records, version)?,
    })
}

fn has_base_cycle(
    profiles: &[super::backup::ProfileRecord],
    by_id: &HashMap<u64, &super::backup::ProfileRecord>,
) -> bool {
    let mut state: HashMap<u64, u8> = HashMap::new();
    for profile in profiles {
        if state.get(&profile.id) == Some(&2) {
            continue;
        }
        let mut stack: Vec<u64> = Vec::new();
        let mut current = Some(profile.id);
        while let Some(id) = current {
            match state.get(&id) {
                Some(&2) => break,
                Some(&1) => return true,
                _ => {
                    state.insert(id, 1);
                    stack.push(id);
                    current = by_id.get(&id).and_then(|record| record.base_cv_id);
                }
            }
        }
        for id in stack {
            state.insert(id, 2);
        }
    }
    false
}

fn validate_result_card(
    result: &serde_json::Value,
    pipeline_ids: &HashSet<i64>,
    profile_ids: &HashSet<u64>,
    scan_run_ids: &HashSet<i64>,
) -> Result<(), StandaloneError> {
    let kind = result
        .get("kind")
        .and_then(|value| value.as_str())
        .ok_or(StandaloneError::InvalidArchive)?;
    match kind {
        "error" => Ok(()),
        "scan_run" => {
            let run = result.get("run").ok_or(StandaloneError::InvalidArchive)?;
            let status = run
                .get("status")
                .and_then(|value| value.as_str())
                .ok_or(StandaloneError::InvalidArchive)?;
            check(matches!(status, "completed" | "failed" | "interrupted"))?;
            let run_id = run
                .get("scan_run_id")
                .and_then(|value| value.as_i64())
                .ok_or(StandaloneError::InvalidArchive)?;
            check(scan_run_ids.contains(&run_id))?;
            let cv_id = run
                .get("cv_id")
                .and_then(|value| value.as_u64())
                .ok_or(StandaloneError::InvalidArchive)?;
            check(profile_ids.contains(&cv_id))
        }
        "pipelines" => {
            let items = result
                .get("items")
                .and_then(|value| value.as_array())
                .ok_or(StandaloneError::InvalidArchive)?;
            for item in items {
                let pipeline_id = item
                    .get("pipeline_id")
                    .and_then(|value| value.as_i64())
                    .ok_or(StandaloneError::InvalidArchive)?;
                check(pipeline_ids.contains(&pipeline_id))?;
            }
            Ok(())
        }
        "pipeline" => {
            let item = result.get("item").ok_or(StandaloneError::InvalidArchive)?;
            let pipeline_id = item
                .get("pipeline_id")
                .and_then(|value| value.as_i64())
                .ok_or(StandaloneError::InvalidArchive)?;
            check(pipeline_ids.contains(&pipeline_id))
        }
        "tailored_cv" => {
            let cv_id = result
                .get("cv_id")
                .and_then(|value| value.as_u64())
                .ok_or(StandaloneError::InvalidArchive)?;
            check(profile_ids.contains(&cv_id))
        }
        _ => bad(),
    }
}

// ---- server restore maintenance records ----

pub const SERVER_MAINTENANCE_FILE: &str = "server-maintenance.json";
pub const RESTORE_MAINTENANCE_FILE: &str = "restore-maintenance.json";
const MAINTENANCE_VERSION: u32 = 1;
const MAX_MAINTENANCE_BYTES: u64 = 8 * 1024;
const MAX_OUTCOME_KEY_BYTES: usize = 64;
const MAX_OUTCOME_MESSAGE_BYTES: usize = 512;
const MAX_CREDENTIAL_ACCOUNT_BYTES: usize = 2048;

/// Public-safe restore outcome persisted in the bounded private
/// `server-maintenance.json` record. Never carries paths or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceOutcome {
    pub key: String,
    pub message: String,
}

pub fn restore_committed_outcome() -> MaintenanceOutcome {
    MaintenanceOutcome {
        key: "restore_committed".to_string(),
        message: "Workspace restored. Your sign-in password is unchanged; set up your AI key again, \
                  and scheduled sources are off until you enable them."
            .to_string(),
    }
}

pub fn restore_failed_outcome() -> MaintenanceOutcome {
    MaintenanceOutcome {
        key: "restore_failed".to_string(),
        message: "The workspace restore failed. Your original workspace was kept.".to_string(),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintenanceFile {
    version: u32,
    key: String,
    message: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreMaintenanceFile {
    version: u32,
    #[serde(default)]
    old_credential_account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_settings: Option<settings::Settings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    committed_candidate: Option<settings::PathOverrides>,
    // Legacy version-1 fields from earlier commits: decode old files
    // safely instead of blocking retirement/imports forever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_ai: Option<settings::AiPreferences>,
    #[serde(default)]
    old_ai_revision: u64,
}

fn valid_outcome(outcome: &MaintenanceOutcome) -> bool {
    let key_ok = !outcome.key.is_empty()
        && outcome.key.len() <= MAX_OUTCOME_KEY_BYTES
        && outcome
            .key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    let message_ok = !outcome.message.is_empty()
        && outcome.message.len() <= MAX_OUTCOME_MESSAGE_BYTES
        && !outcome.message.chars().any(char::is_control);
    key_ok && message_ok
}

fn read_bounded_private(path: &Path, max: u64) -> Result<Option<Vec<u8>>, StandaloneError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StandaloneError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > max {
        return Err(StandaloneError::InvalidArchive);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(StandaloneError::Io)?
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(StandaloneError::Io)?;
    if bytes.len() as u64 > max {
        return Err(StandaloneError::InvalidArchive);
    }
    Ok(Some(bytes))
}

pub fn load_maintenance_outcome(config: &Path) -> Result<Option<MaintenanceOutcome>, StandaloneError> {
    let Some(bytes) = read_bounded_private(&config.join(SERVER_MAINTENANCE_FILE), MAX_MAINTENANCE_BYTES)? else {
        return Ok(None);
    };
    let file: MaintenanceFile = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidArchive)?;
    if file.version != MAINTENANCE_VERSION {
        return Err(StandaloneError::InvalidArchive);
    }
    let outcome = MaintenanceOutcome {
        key: file.key,
        message: file.message,
    };
    if !valid_outcome(&outcome) {
        return Err(StandaloneError::InvalidArchive);
    }
    Ok(Some(outcome))
}

pub fn store_maintenance_outcome(config: &Path, outcome: &MaintenanceOutcome) -> Result<(), StandaloneError> {
    if !valid_outcome(outcome) {
        return Err(StandaloneError::InvalidArchive);
    }
    let file = MaintenanceFile {
        version: MAINTENANCE_VERSION,
        key: outcome.key.clone(),
        message: outcome.message.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&file).map_err(|_| StandaloneError::InvalidArchive)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_MAINTENANCE_BYTES {
        return Err(StandaloneError::InvalidArchive);
    }
    settings::write_private_atomic(&config.join(SERVER_MAINTENANCE_FILE), &bytes).map_err(StandaloneError::Io)
}

fn valid_credential_account(account: &str) -> bool {
    !account.is_empty() && account.len() <= MAX_CREDENTIAL_ACCOUNT_BYTES && !account.chars().any(char::is_control)
}

fn read_restore_maintenance(config: &Path) -> Result<Option<RestoreMaintenanceFile>, StandaloneError> {
    let Some(bytes) = read_bounded_private(&config.join(RESTORE_MAINTENANCE_FILE), MAX_MAINTENANCE_BYTES)? else {
        return Ok(None);
    };
    let file: RestoreMaintenanceFile = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidArchive)?;
    if file.version != MAINTENANCE_VERSION
        || file
            .old_credential_account
            .as_deref()
            .is_some_and(|account| !valid_credential_account(account))
    {
        return Err(StandaloneError::InvalidArchive);
    }
    Ok(Some(file))
}

fn load_restore_maintenance(config: &Path) -> Result<RestoreMaintenanceFile, StandaloneError> {
    Ok(read_restore_maintenance(config)?.unwrap_or(RestoreMaintenanceFile {
        version: MAINTENANCE_VERSION,
        old_credential_account: None,
        old_settings: None,
        committed_candidate: None,
        old_ai: None,
        old_ai_revision: 0,
    }))
}

fn write_restore_maintenance(config: &Path, file: &RestoreMaintenanceFile) -> Result<(), StandaloneError> {
    if file
        .old_credential_account
        .as_deref()
        .is_some_and(|account| !valid_credential_account(account))
    {
        return Err(StandaloneError::InvalidArchive);
    }
    let mut bytes = serde_json::to_vec_pretty(file).map_err(|_| StandaloneError::InvalidArchive)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_MAINTENANCE_BYTES {
        return Err(StandaloneError::InvalidArchive);
    }
    settings::write_private_atomic(&config.join(RESTORE_MAINTENANCE_FILE), &bytes).map_err(StandaloneError::Io)
}

fn store_restore_maintenance(config: &Path, settings: &settings::Settings) -> Result<(), StandaloneError> {
    let account = destination_credential_account(config, settings);
    if account
        .as_deref()
        .is_some_and(|account| !valid_credential_account(account))
    {
        return Err(StandaloneError::InvalidArchive);
    }
    // Never overwrite an earlier restore's unresolved credential cleanup
    // or committed-restore handoff awaiting admission/finalization.
    if let Some(existing) = read_restore_maintenance(config)?
        && (existing.old_credential_account.is_some() || existing.committed_candidate.is_some())
    {
        return Err(StandaloneError::RestoreFailed);
    }
    let file = RestoreMaintenanceFile {
        version: MAINTENANCE_VERSION,
        old_credential_account: account,
        old_settings: Some(settings.clone()),
        committed_candidate: None,
        old_ai: None,
        old_ai_revision: 0,
    };
    write_restore_maintenance(config, &file)
}

/// Durable handoff: the Healthy/cutover candidate is committed on disk but
/// the restored generation has not yet been admitted and finalized. Kept
/// across failed boots until a serving generation is admitted.
pub fn mark_committed_candidate(config: &Path, candidate: &settings::PathOverrides) -> Result<(), StandaloneError> {
    let mut file = load_restore_maintenance(config)?;
    file.committed_candidate = Some(candidate.clone());
    write_restore_maintenance(config, &file)
}

pub fn committed_restore_candidate(config: &Path) -> Result<Option<settings::PathOverrides>, StandaloneError> {
    Ok(load_restore_maintenance(config)?.committed_candidate)
}

/// Admission/finalization completed: clear the awaiting-admission marker
/// and rollback-only preference snapshot while preserving any old-credential
/// cleanup retry record.
pub fn clear_committed_candidate(config: &Path) -> Result<(), StandaloneError> {
    let Some(mut file) = read_restore_maintenance(config)? else {
        return Ok(());
    };
    file.committed_candidate = None;
    file.old_settings = None;
    file.old_ai = None;
    file.old_ai_revision = 0;
    if file.old_credential_account.is_none() {
        clear_old_credential_record(config)?;
    } else {
        write_restore_maintenance(config, &file)?;
    }
    Ok(())
}

/// Supervisor-only: the destination credential account recorded before
/// provisional cutover and retained until admission or rollback resolves.
pub fn pending_credential_cleanup(config: &Path) -> Result<Option<String>, StandaloneError> {
    Ok(load_restore_maintenance(config)?.old_credential_account)
}

pub fn clear_old_credential_record(config: &Path) -> Result<(), StandaloneError> {
    let path = config.join(RESTORE_MAINTENANCE_FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(StandaloneError::InvalidArchive);
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    sync_dir(config);
    Ok(())
}

fn destination_credential_account(config: &Path, settings: &settings::Settings) -> Option<String> {
    let preferences = settings.ai.as_ref()?;
    let reference = preferences
        .credential_ref
        .as_deref()
        .filter(|reference| !reference.is_empty())?;
    let installation = super::settings::installation_id(config).ok()?;
    Some(super::credentials::account_for(
        &installation,
        preferences.provider,
        preferences.endpoint.as_deref().unwrap_or_default(),
        reference,
    ))
}

/// Retire the destination's previous credential only after the restored
/// generation has been admitted. A deletion failure keeps the private retry
/// record while restored settings have already dropped every credential
/// reference. Rollback/active settings referencing the account never delete
/// it: the stale retry record is simply cleared.
pub fn retire_old_credential(
    config: &Path,
    ops: &dyn super::credentials::CredentialOps,
) -> Result<bool, StandaloneError> {
    let Some(account) = pending_credential_cleanup(config)? else {
        return Ok(false);
    };
    if let Some(journal) = load_journal(config)?
        && journal.stage != RestoreStage::Healthy
    {
        return Err(StandaloneError::RestoreFailed);
    }
    let current = load_settings_or_default(config)?;
    if current.pending_storage.is_some() {
        return Err(StandaloneError::RestoreFailed);
    }
    if destination_credential_account(config, &current).as_deref() == Some(account.as_str()) {
        clear_old_credential_record(config)?;
        return Ok(false);
    }
    ops.delete(&account).map_err(|_| StandaloneError::RestoreFailed)?;
    clear_old_credential_record(config)?;
    Ok(true)
}

// ---- staged restore: journal, apply, import, boot recovery (Task 3) ----

pub(crate) const JOURNAL_FILE: &str = "restore-journal.json";
const JOURNAL_VERSION: u32 = 1;
const MAX_JOURNAL_BYTES: u64 = 1024 * 1024;

/// Stage of the journaled generation switch. `Prepared` is persisted
/// before the settings swap, `Switched` right after it, and `Healthy`
/// at the durable cutover point (new generation passed readiness);
/// clearing the journal after `Healthy` completes the switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreStage {
    Prepared,
    Switched,
    Healthy,
}

/// The supervisor's record of one in-flight generation switch. It may
/// only ever reference supervisor-created staging locations
/// (`.cv-restore-<id>` siblings of the live roots it replaces);
/// anything else, or any disagreement with the settings file, fails
/// closed to the previous workspace. `previous` mirrors the trusted
/// `pending_storage` pointer in settings so a tampered journal can
/// never redirect the rollback.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreJournal {
    pub version: u32,
    pub stage: RestoreStage,
    pub previous: settings::PathOverrides,
    pub candidate: settings::PathOverrides,
    pub digest: String,
    pub staging_id: String,
}

impl RestoreJournal {
    fn valid_structure(&self) -> bool {
        if self.version != JOURNAL_VERSION || !valid_digest(&self.digest) || !valid_staging_id(&self.staging_id) {
            return false;
        }
        let absolute = |path: &Option<PathBuf>| {
            path.as_ref()
                .is_none_or(|path| path.is_absolute() && !path.components().any(|c| c == Component::ParentDir))
        };
        let previous_paths: Vec<&PathBuf> = [
            &self.previous.data,
            &self.previous.cache,
            &self.previous.logs,
            &self.previous.database,
            &self.previous.browser_profile,
            &self.previous.documents,
            &self.previous.media,
            &self.previous.backups,
        ]
        .into_iter()
        .filter_map(|path| path.as_ref())
        .collect();
        let candidate_paths: Vec<&PathBuf> = [
            &self.candidate.data,
            &self.candidate.cache,
            &self.candidate.logs,
            &self.candidate.database,
            &self.candidate.browser_profile,
            &self.candidate.documents,
            &self.candidate.media,
            &self.candidate.backups,
        ]
        .into_iter()
        .filter_map(|path| path.as_ref())
        .collect();
        if !previous_paths.iter().all(|path| absolute(&Some((*path).clone())))
            || !candidate_paths.iter().all(|path| absolute(&Some((*path).clone())))
        {
            return false;
        }
        if !candidate_matches_staging(&self.staging_id, &self.candidate) {
            return false;
        }
        candidate_paths.iter().enumerate().all(|(index, path)| {
            candidate_paths[..index].iter().all(|other| !overlaps(path, other))
                && previous_paths.iter().all(|other| !overlaps(path, other))
        })
    }
}

fn valid_staging_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn candidate_matches_staging(id: &str, candidate: &settings::PathOverrides) -> bool {
    let database_ok = candidate.database.as_ref().is_some_and(|path| {
        path.file_name().map(|name| name == "database.sqlite").unwrap_or(false)
            && path
                .parent()
                .and_then(|parent| parent.file_name())
                .map(|name| name.to_string_lossy() == format!(".cv-restore-{id}"))
                .unwrap_or(false)
    });
    let named = |path: &Option<PathBuf>, suffix: &str| {
        path.as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy() == format!(".cv-restore-{id}{suffix}"))
            .unwrap_or(false)
    };
    database_ok && named(&candidate.documents, "-documents") && named(&candidate.media, "-media")
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub fn journal_present(config: &Path) -> bool {
    fs::symlink_metadata(config.join(JOURNAL_FILE)).is_ok()
}

pub fn store_journal(config: &Path, journal: &RestoreJournal) -> Result<(), StandaloneError> {
    let mut bytes = serde_json::to_vec_pretty(journal).map_err(|_| StandaloneError::InvalidArchive)?;
    bytes.push(b'\n');
    settings::write_private_atomic(&config.join(JOURNAL_FILE), &bytes).map_err(StandaloneError::Io)
}

pub fn load_journal(config: &Path) -> Result<Option<RestoreJournal>, StandaloneError> {
    let path = config.join(JOURNAL_FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => return Err(StandaloneError::InvalidArchive),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .map_err(StandaloneError::Io)?
        .take(MAX_JOURNAL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(StandaloneError::Io)?;
    if bytes.len() as u64 > MAX_JOURNAL_BYTES {
        return Err(StandaloneError::InvalidArchive);
    }
    let journal: RestoreJournal = serde_json::from_slice(&bytes).map_err(|_| StandaloneError::InvalidArchive)?;
    Ok(Some(journal))
}

/// Remove the journal file itself (a fixed supervisor-owned location;
/// removing a symlink there unlinks the link, never its target) and
/// sync the config directory.
pub fn clear_journal(config: &Path) -> Result<(), StandaloneError> {
    match fs::remove_file(config.join(JOURNAL_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(StandaloneError::Io(error)),
    }
    sync_dir(config);
    Ok(())
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn load_settings_or_default(config: &Path) -> Result<settings::Settings, StandaloneError> {
    match settings::Settings::load(config) {
        Ok(settings) => Ok(settings),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(settings::Settings::default()),
        Err(error) => Err(StandaloneError::Io(error)),
    }
}

/// Roll a provisional restore switch back to the trusted previous
/// overrides recorded in settings (`pending_storage`), then clear the
/// journal. Returns whether a rollback write happened.
pub fn rollback_pending(config: &Path) -> Result<bool, StandaloneError> {
    let current = load_settings_or_default(config)?;
    let Some(previous) = current.pending_storage.clone() else {
        return Ok(false);
    };
    let record = read_restore_maintenance(config)?;
    let mut restored = record
        .as_ref()
        .and_then(|record| record.old_settings.clone())
        .unwrap_or_else(|| {
            let mut fallback = current.clone();
            if let Some(record) = record.as_ref() {
                fallback.ai = record.old_ai.clone();
                fallback.ai_revision = record.old_ai_revision;
            }
            fallback
        });
    restored.paths = previous;
    restored.pending_storage = None;
    restored.write(config, current.revision).map_err(StandaloneError::Io)?;
    sync_dir(config);
    clear_journal(config)?;
    clear_old_credential_record(config)?;
    Ok(true)
}

/// Boot-time convergence for interrupted restore switches. Runs before
/// any path is read or migration starts: a switch that never reached
/// the healthy marker rolls back to the previous complete workspace; a
/// healthy/committed switch stays; a tampered journal fails closed to
/// the previous workspace via the settings file's trusted pointer.
/// Candidate paths are only ever opened after the journal structure,
/// the staging-location pattern, and settings agreement all validate.
pub fn recover(config: &Path) -> Result<(), StandaloneError> {
    let journal = match load_journal(config) {
        Ok(Some(journal)) => journal,
        Ok(None) => return Ok(()),
        Err(_) => {
            // A completed rollback already cleared the journal; with
            // no pending switch there is nothing to roll back, so the
            // unreadable journal is cleared here instead of orphaned.
            if !rollback_pending(config)? {
                clear_journal(config)?;
                clear_old_credential_record(config)?;
            }
            return Ok(());
        }
    };
    let current = load_settings_or_default(config)?;
    let pending = current.pending_storage.clone();
    if !journal.valid_structure() {
        if pending.is_some() {
            rollback_pending(config)?;
        } else {
            clear_journal(config)?;
            clear_old_credential_record(config)?;
        }
        return Ok(());
    }
    let at_previous = pending.is_none() && current.paths == journal.previous;
    let at_candidate = current.paths == journal.candidate;
    match journal.stage {
        RestoreStage::Switched if at_candidate && pending.as_ref() == Some(&journal.previous) => {
            rollback_pending(config)?;
        }
        RestoreStage::Healthy if at_candidate => {
            if pending.is_some() {
                let mut committed = current.clone();
                committed.pending_storage = None;
                committed
                    .write(config, committed.revision)
                    .map_err(StandaloneError::Io)?;
                sync_dir(config);
            }
            if super::server::server_root_marked(config) {
                mark_committed_candidate(config, &journal.candidate)?;
            }
            clear_journal(config)?;
        }
        _ if at_previous => {
            clear_journal(config)?;
            clear_old_credential_record(config)?;
        }
        // Cutover's settings write landed before its healthy marker:
        // the new generation had already passed startup health.
        RestoreStage::Switched if at_candidate && pending.is_none() => {
            if super::server::server_root_marked(config) {
                mark_committed_candidate(config, &journal.candidate)?;
            }
            clear_journal(config)?;
        }
        _ => {
            if pending.is_some() {
                rollback_pending(config)?;
            } else {
                clear_journal(config)?;
                clear_old_credential_record(config)?;
            }
        }
    }
    Ok(())
}

/// Validate a provisional (switched, not yet healthy) candidate before
/// a replacement generation may boot against it: journal structure,
/// staging pattern, settings agreement, then — and only then — open
/// the candidate database and roots.
pub fn validate_provisional(config: &Path) -> Result<(), StandaloneError> {
    let journal = load_journal(config)?.ok_or(StandaloneError::InvalidArchive)?;
    if journal.stage != RestoreStage::Switched || !journal.valid_structure() {
        return bad();
    }
    let current = load_settings_or_default(config)?;
    if current.pending_storage.as_ref() != Some(&journal.previous) || current.paths != journal.candidate {
        return bad();
    }
    let database_path = journal
        .candidate
        .database
        .as_ref()
        .ok_or(StandaloneError::InvalidArchive)?;
    database::verify_snapshot(database_path)?;
    for dir in [&journal.candidate.documents, &journal.candidate.media] {
        let path = dir.as_ref().ok_or(StandaloneError::InvalidArchive)?;
        let metadata = fs::symlink_metadata(path).map_err(StandaloneError::Io)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return bad();
        }
    }
    Ok(())
}

/// Durable cutover at the health-proven point (called by the supervisor
/// exactly where the storage path commits): clear the trusted
/// rollback pointer, then persist the healthy journal stage.
pub fn cutover(config: &Path, current: &mut settings::Settings) -> Result<(), StandaloneError> {
    if current.pending_storage.is_none() {
        return Ok(());
    }
    current.pending_storage = None;
    current.write(config, current.revision).map_err(StandaloneError::Io)?;
    current.revision += 1;
    sync_dir(config);
    if let Ok(Some(mut journal)) = load_journal(config) {
        journal.stage = RestoreStage::Healthy;
        store_journal(config, &journal)?;
    }
    if super::server::server_root_marked(config) {
        mark_committed_candidate(config, &current.paths)?;
    }
    Ok(())
}

/// Outcome of a successful `apply`: the provisional settings switch is
/// live, the rescue snapshot is kept in backups, and the supervisor
/// boots the candidate generation to prove it before `cutover`.
pub struct StagedRestore {
    pub staging_id: String,
    pub snapshot: PathBuf,
}

fn owner_id_of(database_path: &Path) -> Result<u64, StandaloneError> {
    let conn = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    conn.busy_timeout(Duration::from_millis(200))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let id: i64 = conn
        .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
            row.get(0)
        })
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    u64::try_from(id).map_err(|_| StandaloneError::InvalidArchive)
}

fn wait_for_import(mut process: std::process::Child) -> Result<(), StandaloneError> {
    let deadline = Instant::now() + Duration::from_secs(35 * 60);
    loop {
        match process.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(StandaloneError::RestoreFailed),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = process.kill();
                let _ = process.wait();
                return Err(StandaloneError::RestoreFailed);
            }
        }
    }
}

/// Stage and provisionally switch to the approved archive. The caller
/// (supervisor) has already drained every service, so no writer holds
/// the live database. This re-verifies the approved record end to end
/// (owner, settings revision, fresh re-inspection digest), consumes
/// it so it can never replay, re-checks staging space for the actual
/// footprint, snapshots the live database as a private rescue copy,
/// migrates + imports into a fresh staging database on the
/// destination volume, extracts documents/media beside their live
/// roots with per-member hash verification, and only then performs
/// the single settings write that swaps all three roots at once.
/// Any failure before that write leaves the live workspace untouched.
pub fn apply(pending_dir: &Path, paths: &Paths, child: &ChildConfig) -> Result<StagedRestore, StandaloneError> {
    let pending = load_pending(pending_dir)?.ok_or(StandaloneError::InvalidArchive)?;
    if !pending.approved || !valid_digest(&pending.digest) {
        return bad();
    }
    let server_restore = super::server::server_root_marked(&paths.config);
    if server_restore && pending_credential_cleanup(&paths.config)?.is_some() {
        return Err(StandaloneError::RestoreFailed);
    }
    // Consume the approval immediately: every later failure (settings
    // load, owner read, fresh inspection) must leave it spent, so a
    // failed attempt can never replay (the user re-previews to retry).
    clear_pending(pending_dir)?;
    let settings = load_settings_or_default(&paths.config)?;
    if owner_id_of(&paths.database)? != pending.owner_id {
        return Err(StandaloneError::InvalidArchive);
    }
    if settings.revision != pending.settings_revision {
        return Err(StandaloneError::RevisionConflict);
    }
    // Fresh preview only: the stored summary/sizes are never trusted.
    let loaded = load_archive(&pending.source, &Limits::default())?;
    let fresh = &loaded.preview;
    if fresh.digest != pending.digest || fresh.version != pending.archive_version {
        return bad();
    }
    if settings.pending_storage.is_some()
        || journal_present(&paths.config)
        || fs::symlink_metadata(paths.config.join(super::storage::JOURNAL)).is_ok()
    {
        return Err(StandaloneError::RevisionConflict);
    }

    let database_parent = paths.database.parent().ok_or(StandaloneError::RestoreFailed)?;
    let documents_parent = paths.documents.parent().ok_or(StandaloneError::RestoreFailed)?;
    let media_parent = paths.media.parent().ok_or(StandaloneError::RestoreFailed)?;
    settings::ensure_private_dir(&paths.backups).map_err(StandaloneError::Io)?;
    let live_len = fs::symlink_metadata(&paths.database)
        .map_err(StandaloneError::Io)?
        .len();
    ensure_staging_space(&paths.backups, fresh.uncompressed_size.saturating_add(live_len))?;
    ensure_staging_space(database_parent, fresh.uncompressed_size)?;
    ensure_staging_space(documents_parent, fresh.uncompressed_size)?;
    ensure_staging_space(media_parent, fresh.uncompressed_size)?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let snapshot = paths
        .backups
        .join(format!("restore-rescue-{stamp}-{}.sqlite", std::process::id()));
    database::snapshot(&paths.database, &snapshot)?;

    let staging_id = preview_id()?;
    let database_dir = database_parent.join(format!(".cv-restore-{staging_id}"));
    let candidate_database = database_dir.join("database.sqlite");
    let candidate_documents = documents_parent.join(format!(".cv-restore-{staging_id}-documents"));
    let candidate_media = media_parent.join(format!(".cv-restore-{staging_id}-media"));
    // Staging roots are siblings of the live roots they replace, so
    // sharing the designated parent directory is expected; equality,
    // containment in any other live root, or a live root inside a
    // candidate would mix generations and is refused.
    for (candidate, parent) in [
        (&database_dir, database_parent),
        (&candidate_documents, documents_parent),
        (&candidate_media, media_parent),
    ] {
        for live in [
            &paths.config,
            &paths.data,
            &paths.cache,
            &paths.logs,
            &paths.database,
            &paths.browser_profile,
            &paths.documents,
            &paths.media,
            &paths.backups,
        ] {
            if candidate == live || (candidate.starts_with(live) && live != parent) || live.starts_with(candidate) {
                return Err(StandaloneError::RestoreFailed);
            }
        }
    }

    let stage = (|| -> Result<StagedRestore, StandaloneError> {
        for dir in [&database_dir, &candidate_documents, &candidate_media] {
            settings::ensure_private_dir(dir).map_err(StandaloneError::Io)?;
        }
        let mut staging_paths = paths.clone();
        staging_paths.database = candidate_database.clone();
        database::bootstrap_fresh_at(&staging_paths, child)?;

        run_import_child(
            child,
            paths,
            &candidate_database,
            &candidate_documents,
            &candidate_media,
            &pending.source,
            &snapshot,
            &fresh.digest,
        )?;

        let loaded = load_archive(&pending.source, &Limits::default())?;
        if loaded.preview.digest != fresh.digest {
            return bad();
        }
        let extracted = extract_files(
            &pending.source,
            &loaded.manifest,
            &candidate_documents,
            &candidate_media,
        )?;
        if extracted != fresh.summary.documents {
            return bad();
        }
        if file_digest(&pending.source)? != fresh.digest {
            return bad();
        }
        database::verify_snapshot(&candidate_database)?;

        let previous = settings.paths.clone();
        let mut candidate = previous.clone();
        candidate.database = Some(candidate_database.clone());
        candidate.documents = Some(candidate_documents.clone());
        candidate.media = Some(candidate_media.clone());
        let mut next = settings.clone();
        next.paths = candidate.clone();
        next.pending_storage = Some(previous.clone());
        next.scheduled_scans = false;
        apply_archive_preferences(&mut next, loaded.records.preferences.as_ref())?;
        if server_restore {
            // Server overrides are reapplied after archive preferences:
            // portable browser window/ports never replace server values.
            next.scheduled_scans = false;
            next.browser_window = settings::BrowserWindowPref::Visible;
            next.ports = super::ports::Ports::default();
            next.port_fallback = false;
            next.open_browser_on_launch = false;
            next.login_startup = false;
            next.notifications = false;
            if let Some(ai) = next.ai.as_mut() {
                ai.credential_ref = None;
                ai.session_id = None;
            }
        }
        if next.invalid_field().is_some() {
            return Err(StandaloneError::RestoreFailed);
        }
        if server_restore {
            store_restore_maintenance(&paths.config, &settings)?;
        }

        let mut journal = RestoreJournal {
            version: JOURNAL_VERSION,
            stage: RestoreStage::Prepared,
            previous: previous.clone(),
            candidate: candidate.clone(),
            digest: fresh.digest.clone(),
            staging_id: staging_id.clone(),
        };
        store_journal(&paths.config, &journal)?;
        next.write(&paths.config, settings.revision)
            .map_err(StandaloneError::Io)?;
        journal.stage = RestoreStage::Switched;
        if let Err(error) = store_journal(&paths.config, &journal) {
            let _ = rollback_pending(&paths.config);
            return Err(error);
        }
        sync_dir(&paths.config);
        sync_dir(database_parent);
        sync_dir(documents_parent);
        sync_dir(media_parent);
        Ok(StagedRestore {
            staging_id: staging_id.clone(),
            snapshot: snapshot.clone(),
        })
    })();

    if stage.is_err() {
        cleanup_stage_failure(
            &paths.config,
            &candidate_database,
            &candidate_documents,
            &candidate_media,
        );
        if server_restore
            && !journal_present(&paths.config)
            && load_settings_or_default(&paths.config).is_ok_and(|current| current.pending_storage.is_none())
        {
            let _ = clear_old_credential_record(&paths.config);
        }
    }
    stage
}

/// Remove a failed attempt's staging roots and journal — but only
/// once settings no longer point at the candidate. A post-swap
/// failure whose rollback also failed leaves settings (and the
/// candidate) live together with the journal's trusted rollback
/// pointer; deleting the candidate then would strand the supervisor
/// over a missing database, so preservation wins and boot-time
/// `recover` converges instead. The rescue snapshot always stays.
pub fn cleanup_stage_failure(
    config: &Path,
    candidate_database: &Path,
    candidate_documents: &Path,
    candidate_media: &Path,
) {
    let still_pointing = load_settings_or_default(config)
        .map(|current| {
            current.paths.database.as_deref() == Some(candidate_database)
                && current.paths.documents.as_deref() == Some(candidate_documents)
                && current.paths.media.as_deref() == Some(candidate_media)
        })
        .unwrap_or(true);
    if still_pointing || staging_dir_id(candidate_database, candidate_documents, candidate_media).is_none() {
        return;
    }
    if let Some(database_dir) = candidate_database.parent() {
        let _ = fs::remove_dir_all(database_dir);
    }
    let _ = fs::remove_dir_all(candidate_documents);
    let _ = fs::remove_dir_all(candidate_media);
    let _ = clear_journal(config);
}

/// The shared staging id of a candidate triple, when all three paths
/// match the supervisor staging pattern for one id.
fn staging_dir_id(candidate_database: &Path, candidate_documents: &Path, candidate_media: &Path) -> Option<String> {
    let candidate = settings::PathOverrides {
        database: Some(candidate_database.to_path_buf()),
        documents: Some(candidate_documents.to_path_buf()),
        media: Some(candidate_media.to_path_buf()),
        ..settings::PathOverrides::default()
    };
    let id = candidate_database
        .parent()?
        .file_name()?
        .to_string_lossy()
        .strip_prefix(".cv-restore-")?
        .to_string();
    if !valid_staging_id(&id) {
        return None;
    }
    candidate_matches_staging(&id, &candidate).then_some(id)
}

fn apply_archive_preferences(
    next: &mut settings::Settings,
    preferences: Option<&super::backup::PreferencesRecord>,
) -> Result<(), StandaloneError> {
    if let Some(preferences) = preferences {
        next.notifications = preferences.notifications;
        next.update_checks_enabled = preferences.update_checks_enabled;
        next.browser_mode =
            settings::BrowserMode::parse(&preferences.browser_mode).map_err(|_| StandaloneError::InvalidArchive)?;
        next.browser_window = settings::BrowserWindowPref::parse(&preferences.browser_window)
            .map_err(|_| StandaloneError::InvalidArchive)?;
        next.browser_timeout_seconds = preferences.browser_timeout_seconds;
        next.browser_settle_ms = preferences.browser_settle_ms;
        next.worker_concurrency = preferences.worker_concurrency;
    }
    // Archive preferences carry provider + model only: the destination
    // must reconfirm the pairing, so any credential reference or AI
    // session from either workspace is dropped, never invented.
    let carried = preferences
        .and_then(|preferences| preferences.ai_provider.as_deref())
        .and_then(|slug| slug.parse::<AiProvider>().ok());
    match (&mut next.ai, carried) {
        (Some(ai), Some(provider)) => {
            let model = preferences
                .and_then(|preferences| preferences.ai_model.clone())
                .unwrap_or_default();
            let changed = ai.provider != provider || ai.model != model;
            if ai.provider != provider {
                ai.endpoint = None;
                ai.effort = None;
            }
            ai.provider = provider;
            ai.model = model;
            ai.credential_ref = None;
            ai.session_id = None;
            if changed {
                next.ai_revision = next.ai_revision.saturating_add(1);
            }
        }
        (Some(ai), None) => {
            ai.credential_ref = None;
            ai.session_id = None;
        }
        (None, Some(provider)) => {
            next.ai = Some(settings::AiPreferences {
                provider,
                model: preferences
                    .and_then(|preferences| preferences.ai_model.clone())
                    .unwrap_or_default(),
                endpoint: None,
                effort: None,
                session_id: None,
                evaluation_timeout_seconds: DEFAULT_EVALUATION_TIMEOUT_SECONDS,
                credential_ref: None,
            });
            next.ai_revision = next.ai_revision.saturating_add(1);
        }
        (None, None) => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_import_child(
    base: &ChildConfig,
    paths: &Paths,
    candidate_database: &Path,
    candidate_documents: &Path,
    candidate_media: &Path,
    source: &Path,
    live_snapshot: &Path,
    digest: &str,
) -> Result<(), StandaloneError> {
    let pair = |config: ChildConfig, key: &str, value: &Path| config.with_env(key, &value.to_string_lossy());
    let config = base
        .clone()
        .with_database_url(database::url(candidate_database, false)?);
    let config = pair(config, "STANDALONE_CONFIG_DIR", &paths.config);
    let config = pair(config, "STANDALONE_DATA_DIR", &paths.data);
    let config = pair(config, "STANDALONE_CACHE_DIR", &paths.cache);
    let config = pair(config, "STANDALONE_LOGS_DIR", &paths.logs);
    let config = pair(config, "STANDALONE_DATABASE_PATH", candidate_database);
    let config = pair(config, "STANDALONE_BACKUPS_DIR", &paths.backups);
    let config = pair(config, "STANDALONE_DOCUMENTS_DIR", candidate_documents);
    let config = pair(config, "BROWSER_PROFILE_DIR", &paths.browser_profile);
    let config = pair(config, "CV_MEDIA_PATH", candidate_media);
    let source_arg = source.to_string_lossy().into_owned();
    let staging_arg = candidate_database.to_string_lossy().into_owned();
    let live_arg = live_snapshot.to_string_lossy().into_owned();
    let process = child::run_with_liveness_registered(
        "workspace:import",
        &[
            "--source",
            &source_arg,
            "--staging-database",
            &staging_arg,
            "--live-database",
            &live_arg,
            "--digest",
            digest,
        ],
        &config,
        None,
        &|_, _| Ok(()),
    )?;
    wait_for_import(process)
}

fn ensure_private_subdir(root: &Path, relative: &Path) -> Result<PathBuf, StandaloneError> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return bad();
        };
        current.push(part);
        settings::ensure_private_dir(&current).map_err(StandaloneError::Io)?;
    }
    Ok(current)
}

/// Stream archive files into the staged roots, hashing every byte
/// written and comparing against the manifest digests from the same
/// validated load. Returns the staged document count.
fn extract_files(
    source: &Path,
    manifest: &Manifest,
    documents_root: &Path,
    media_root: &Path,
) -> Result<u64, StandaloneError> {
    let file = fs::File::open(source).map_err(StandaloneError::Io)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| StandaloneError::InvalidArchive)?;
    let mut documents = 0u64;
    for member in &manifest.members {
        let (root, relative) = match member_kind(&member.name)? {
            MemberKind::Document => {
                let relative = member
                    .name
                    .strip_prefix("files/documents/")
                    .ok_or(StandaloneError::InvalidArchive)?;
                (documents_root, PathBuf::from(relative))
            }
            MemberKind::IntroMedia => {
                let name = member.name.rsplit('/').next().ok_or(StandaloneError::InvalidArchive)?;
                (media_root, PathBuf::from(name))
            }
            _ => continue,
        };
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return bad();
        }
        let parent_relative = relative.parent().map(Path::to_path_buf).unwrap_or_default();
        let parent = if parent_relative.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            ensure_private_subdir(root, &parent_relative)?
        };
        let target = parent.join(relative.file_name().ok_or(StandaloneError::InvalidArchive)?);
        let mut entry = zip.by_name(&member.name).map_err(|_| StandaloneError::InvalidArchive)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut output = options.open(&target).map_err(StandaloneError::Io)?;
        let mut hasher = Sha256::new();
        let mut count = 0u64;
        let mut buffer = [0u8; 8192];
        loop {
            let read = entry.read(&mut buffer).map_err(|_| StandaloneError::InvalidArchive)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read]).map_err(StandaloneError::Io)?;
            hasher.update(&buffer[..read]);
            count += read as u64;
        }
        output.sync_all().map_err(StandaloneError::Io)?;
        drop(output);
        if count != member.bytes || hex(&hasher.finalize()) != member.sha256 {
            return bad();
        }
        if member.name.starts_with("files/documents/") {
            documents += 1;
        }
        sync_dir(&parent);
    }
    sync_dir(documents_root);
    sync_dir(media_root);
    Ok(documents)
}

struct OwnerSnapshot {
    id: i64,
    name: String,
    email: String,
    phone: String,
    email_verified_at: Option<String>,
    role: String,
    password: String,
    remember_token: Option<String>,
    created_at: String,
    updated_at: String,
    password_enabled: bool,
    session_epoch: i64,
    onboarding_step: String,
    workspace_created_at: String,
    workspace_updated_at: String,
}

fn read_owner_snapshot(live_database: &Path) -> Result<OwnerSnapshot, StandaloneError> {
    let conn = rusqlite::Connection::open_with_flags(
        live_database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let (user_id, password_enabled, session_epoch, onboarding_step, ws_created, ws_updated): (
        i64,
        i64,
        i64,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at \
             FROM local_workspaces WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let (name, email, phone, verified, role, password, token, created, updated): (
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        Option<String>,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT name, email, phone, email_verified_at, role, password, remember_token, created_at, updated_at \
             FROM users WHERE id = ?1",
            [user_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    Ok(OwnerSnapshot {
        id: user_id,
        name,
        email,
        phone,
        email_verified_at: verified,
        role,
        password,
        remember_token: token,
        created_at: created,
        updated_at: updated,
        password_enabled: password_enabled != 0,
        session_epoch,
        onboarding_step,
        workspace_created_at: ws_created,
        workspace_updated_at: ws_updated,
    })
}

fn inert_scan_run(status: &str) -> &'static str {
    match status {
        "completed" => "completed",
        _ => "failed",
    }
}

fn inert_assistant(status: &str) -> &'static str {
    match status {
        "complete" => "complete",
        _ => "failed",
    }
}

fn inert_apply(status: &str) -> &'static str {
    match status {
        "failed" => "failed",
        "cancelled" | "ready" => "cancelled",
        _ => "failed",
    }
}

/// Remap the identifier fields this application writes into pipeline
/// payloads and assistant result cards. Values under any other key
/// (external ids in fetched payloads) are left exactly as archived.
fn remap_card_ids(
    value: &mut serde_json::Value,
    pipelines: &HashMap<i64, i64>,
    profiles: &HashMap<u64, i64>,
    scan_runs: &HashMap<i64, i64>,
    sources: &HashMap<i64, i64>,
) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, field) in map.iter_mut() {
                let remapped = match key.as_str() {
                    "pipeline_id" => field.as_i64().and_then(|id| pipelines.get(&id).copied()),
                    "cv_id" | "base_cv_id" => field
                        .as_u64()
                        .or_else(|| field.as_i64().map(|id| id as u64))
                        .and_then(|id| profiles.get(&id).copied()),
                    "scan_run_id" => field.as_i64().and_then(|id| scan_runs.get(&id).copied()),
                    "source_id" => field.as_i64().and_then(|id| sources.get(&id).copied()),
                    _ => None,
                };
                match remapped {
                    Some(new_id) => *field = serde_json::json!(new_id),
                    None => remap_card_ids(field, pipelines, profiles, scan_runs, sources),
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                remap_card_ids(item, pipelines, profiles, scan_runs, sources);
            }
        }
        _ => {}
    }
}

fn json_text<T: Serialize>(value: &T) -> Result<String, StandaloneError> {
    serde_json::to_string(value).map_err(|_| StandaloneError::RestoreFailed)
}

struct KnowledgeBaseline {
    categories: u64,
    topics: u64,
    aliases: u64,
    relations: u64,
    topic_keys: HashSet<String>,
    alias_keys: HashSet<String>,
    relation_keys: HashSet<(String, String)>,
}

fn knowledge_baseline(tx: &rusqlite::Transaction<'_>) -> Result<KnowledgeBaseline, StandaloneError> {
    let count = |table: &str| -> Result<u64, StandaloneError> {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        tx.query_row(&sql, [], |row| row.get::<_, i64>(0))
            .map(|value| value as u64)
            .map_err(|_| StandaloneError::RestoreFailed)
    };
    let categories = count("knowledge_categories")?;
    let topics = count("knowledge_topics")?;
    let aliases = count("knowledge_topic_aliases")?;
    let relations = count("knowledge_topic_relations")?;

    let topic_keys: HashSet<String> = {
        let mut stmt = tx
            .prepare("SELECT name FROM knowledge_topics")
            .map_err(|_| StandaloneError::RestoreFailed)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|_| StandaloneError::RestoreFailed)?;
        rows.map(|row| row.map(|name| key(&name)))
            .collect::<Result<HashSet<_>, _>>()
            .map_err(|_| StandaloneError::RestoreFailed)?
    };
    let alias_keys: HashSet<String> = {
        let mut stmt = tx
            .prepare("SELECT key FROM knowledge_topic_aliases")
            .map_err(|_| StandaloneError::RestoreFailed)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|_| StandaloneError::RestoreFailed)?;
        rows.collect::<Result<HashSet<_>, _>>()
            .map_err(|_| StandaloneError::RestoreFailed)?
    };
    let relation_keys: HashSet<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT p.name, c.name FROM knowledge_topic_relations r \
                 JOIN knowledge_topics p ON p.id = r.parent_id \
                 JOIN knowledge_topics c ON c.id = r.child_id",
            )
            .map_err(|_| StandaloneError::RestoreFailed)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(|_| StandaloneError::RestoreFailed)?;
        rows.map(|row| row.map(|(parent, child)| (key(&parent), key(&child))))
            .collect::<Result<HashSet<_>, _>>()
            .map_err(|_| StandaloneError::RestoreFailed)?
    };
    Ok(KnowledgeBaseline {
        categories,
        topics,
        aliases,
        relations,
        topic_keys,
        alias_keys,
        relation_keys,
    })
}

/// Insert the validated archive into a freshly migrated staging
/// database (the `workspace:import` child body). The destination
/// owner/security snapshot is transferred from the live snapshot
/// database — never from the archive — every record id is remapped
/// into the fresh sequence, executable-looking states are forced
/// inert, and counts/integrity are verified before returning.
pub fn import_records(
    source: &Path,
    staging_database: &Path,
    live_database: &Path,
    expected_digest: &str,
) -> Result<Counts, StandaloneError> {
    if !valid_digest(expected_digest) {
        return bad();
    }
    let loaded = load_archive(source, &Limits::default())?;
    if loaded.preview.digest != expected_digest {
        return bad();
    }
    let records = &loaded.records;
    let owner = read_owner_snapshot(live_database)?;

    let mut conn = rusqlite::Connection::open_with_flags(
        staging_database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    conn.execute("PRAGMA foreign_keys = ON", [])
        .map_err(|_| StandaloneError::InvalidDatabase)?;

    let onboarding = records
        .contact
        .onboarding_step
        .as_deref()
        .filter(|step| {
            matches!(
                *step,
                "welcome" | "profile" | "ai" | "browser" | "preferences" | "complete"
            )
        })
        .map(str::to_string)
        .unwrap_or_else(|| owner.onboarding_step.clone());

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| StandaloneError::RestoreFailed)?;
    // The bootstrap placeholder owner gives way to the destination
    // owner transferred locally; no sessions survive into staging.
    tx.execute("DELETE FROM sessions", [])
        .map_err(|_| StandaloneError::RestoreFailed)?;
    tx.execute("DELETE FROM local_workspaces", [])
        .map_err(|_| StandaloneError::RestoreFailed)?;
    tx.execute("DELETE FROM users", [])
        .map_err(|_| StandaloneError::RestoreFailed)?;
    tx.execute(
        "INSERT INTO users (id, name, email, phone, email_verified_at, role, password, remember_token, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        rusqlite::params![
            owner.id,
            owner.name,
            owner.email,
            owner.phone,
            owner.email_verified_at,
            owner.role,
            owner.password,
            owner.remember_token,
            owner.created_at,
            owner.updated_at
        ],
    )
    .map_err(|_| StandaloneError::RestoreFailed)?;
    tx.execute(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, contact_name, contact_email, contact_phone, created_at, updated_at) \
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            owner.id,
            owner.password_enabled,
            owner.session_epoch.saturating_add(1),
            onboarding,
            records.contact.name,
            records.contact.email,
            records.contact.phone,
            owner.workspace_created_at,
            owner.workspace_updated_at
        ],
    )
    .map_err(|_| StandaloneError::RestoreFailed)?;

    let mut source_map: HashMap<i64, i64> = HashMap::new();
    for source_record in &records.sources {
        tx.execute(
            "INSERT INTO scan_sources (user_id, url, enabled, kind, needs_browser, mapping, body_hash, favicon_path, favicon_type, favicon_attempted_at, last_fetched_at, last_error, scan_interval_seconds, next_fetch_at, fetching_since, created_at, updated_at) \
             VALUES (?1, ?2, 0, ?3, ?4, ?5, NULL, NULL, NULL, NULL, ?6, ?7, ?8, NULL, NULL, ?9, ?10)",
            rusqlite::params![
                owner.id,
                source_record.url,
                source_record.kind,
                source_record.needs_browser,
                source_record.mapping.as_ref().map(json_text).transpose()?,
                source_record.last_fetched_at,
                source_record.last_error,
                source_record.scan_interval_seconds,
                source_record.created_at,
                source_record.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        source_map.insert(source_record.id, tx.last_insert_rowid());
    }
    for item in &records.source_settings {
        tx.execute(
            "INSERT INTO scan_source_settings (scan_source_id, start_folded, tags, pinned_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                source_map.get(&item.source_id),
                item.start_folded,
                json_text(&item.tags)?,
                item.pinned_at,
                item.created_at,
                item.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    let mut pipeline_map: HashMap<i64, i64> = HashMap::new();
    for pipeline in &records.pipelines {
        tx.execute(
            "INSERT INTO pipelines (url, original_url, source_url, status, payload, error, applied_at, fetched_at, evaluated_at, evaluation_started_at, source_id, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11, ?12)",
            rusqlite::params![
                pipeline.url,
                pipeline.original_url,
                pipeline.source_url,
                pipeline.status,
                pipeline.payload.as_ref().map(json_text).transpose()?,
                pipeline.error,
                pipeline.applied_at,
                pipeline.fetched_at,
                pipeline.evaluated_at,
                pipeline.source_id.and_then(|id| source_map.get(&id).copied()),
                pipeline.created_at,
                pipeline.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        pipeline_map.insert(pipeline.id, tx.last_insert_rowid());
    }

    let mut profile_map: HashMap<u64, i64> = HashMap::new();
    for profile in &records.profiles {
        tx.execute(
            "INSERT INTO cvs (cv_type, profile_name, base_cv_id, full_name, role, location, linkedin_url, github_url, summary, work_history, skills, projects, education, certificates, status, pipeline_id, created_at, updated_at) \
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            rusqlite::params![
                profile.cv_type,
                profile.profile.profile_name,
                profile.profile.full_name,
                profile.profile.role,
                profile.profile.location,
                profile.profile.linkedin_url,
                profile.profile.github_url,
                profile.profile.summary,
                json_text(&profile.profile.work_history)?,
                json_text(&profile.profile.skills)?,
                json_text(&profile.profile.projects)?,
                json_text(&profile.profile.education)?,
                json_text(&profile.profile.certificates)?,
                profile.active,
                profile.pipeline_id.and_then(|id| pipeline_map.get(&id).copied()),
                profile.created_at,
                profile.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        profile_map.insert(profile.id, tx.last_insert_rowid());
    }
    for profile in &records.profiles {
        if let Some(base_id) = profile.base_cv_id {
            tx.execute(
                "UPDATE cvs SET base_cv_id = ?1 WHERE id = ?2",
                rusqlite::params![profile_map.get(&base_id), profile_map.get(&profile.id)],
            )
            .map_err(|_| StandaloneError::RestoreFailed)?;
        }
    }

    let mut scan_map: HashMap<i64, i64> = HashMap::new();
    for scan in &records.scans {
        tx.execute(
            "INSERT INTO scans (pipeline_id, cv_id, score, decision, archetype, confidence, summary, evaluation, model, evaluated_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            rusqlite::params![
                pipeline_map.get(&scan.pipeline_id),
                profile_map.get(&scan.cv_id),
                scan.score,
                scan.decision,
                scan.archetype,
                scan.confidence,
                scan.summary,
                json_text(&scan.evaluation)?,
                scan.model,
                scan.evaluated_at,
                scan.created_at,
                scan.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        let new_scan_id = tx.last_insert_rowid();
        scan_map.insert(scan.id, new_scan_id);
        // Keep an early clear effective under the remapped id: the marker
        // suppresses this scan from the review queue until its original
        // retention deadline elapses, exactly as it did before the export.
        if scan.suggestions_cleared {
            tx.execute(
                "INSERT INTO knowledge_cleared_scans (scan_id) VALUES (?1)",
                [new_scan_id],
            )
            .map_err(|_| StandaloneError::RestoreFailed)?;
        }
    }
    for letter in &records.cover_letters {
        tx.execute(
            "INSERT INTO cover_letters (pipeline_id, cv_id, full_name, role, location, linkedin_url, github_url, content, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                pipeline_map.get(&letter.pipeline_id),
                profile_map.get(&letter.cv_id),
                letter.full_name,
                letter.role,
                letter.location,
                letter.linkedin_url,
                letter.github_url,
                json_text(&letter.content)?,
                letter.created_at,
                letter.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    let mut scan_run_map: HashMap<i64, i64> = HashMap::new();
    for run in &records.scan_runs {
        tx.execute(
            "INSERT INTO scan_runs (user_id, cv_id, status, input, force, max_jobs, evaluated, skipped, failed, duplicates, error, started_at, finished_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            rusqlite::params![
                owner.id,
                profile_map.get(&run.cv_id),
                inert_scan_run(&run.status),
                json_text(&run.input)?,
                run.force,
                run.max_jobs,
                run.evaluated,
                run.skipped,
                run.failed,
                run.duplicates,
                run.error,
                run.started_at,
                run.finished_at,
                run.created_at,
                run.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        scan_run_map.insert(run.id, tx.last_insert_rowid());
    }

    for message in &records.assistant_messages {
        let mut results = message.results.clone();
        for result in &mut results {
            let normalized = result.get("kind").and_then(|kind| kind.as_str()) == Some("scan_run");
            if normalized && let Some(status) = result.get_mut("run").and_then(|run| run.get_mut("status")) {
                let current = status.as_str().unwrap_or_default().to_string();
                *status = serde_json::Value::String(inert_scan_run(&current).to_string());
            }
            remap_card_ids(result, &pipeline_map, &profile_map, &scan_run_map, &source_map);
        }
        let activities: Vec<serde_json::Value> = message
            .activities
            .iter()
            .map(|activity| {
                serde_json::json!({
                    "tool": activity.tool,
                    "input": serde_json::Value::Null,
                    "output": serde_json::Value::Null,
                    "error": serde_json::Value::Null,
                })
            })
            .collect();
        tx.execute(
            "INSERT INTO assistant_messages (user_id, role, status, content, reasoning, activities, results, model, error, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, NULL, ?8, ?9)",
            rusqlite::params![
                owner.id,
                message.role,
                inert_assistant(&message.status),
                message.content,
                json_text(&activities)?,
                json_text(&results)?,
                message.model,
                message.created_at,
                message.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    for run in &records.apply_runs {
        let status = inert_apply(&run.status);
        let finished_at = run.finished_at.clone().or_else(|| Some(run.updated_at.clone()));
        tx.execute(
            "INSERT INTO apply_runs (user_id, pipeline_id, workflow_run_id, status, phase, current_url, target_id, application_started, message, error, steps, finished_at, created_at, updated_at) \
             VALUES (?1, ?2, NULL, ?3, ?4, NULL, NULL, ?5, ?6, NULL, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                owner.id,
                pipeline_map.get(&run.pipeline_id),
                status,
                run.phase,
                run.application_started,
                run.message,
                json_text(&run.steps)?,
                finished_at,
                run.created_at,
                run.updated_at
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    // Pipeline payloads last, with every map complete.
    for pipeline in &records.pipelines {
        if let Some(mut payload) = pipeline.payload.clone() {
            remap_card_ids(&mut payload, &pipeline_map, &profile_map, &scan_run_map, &source_map);
            tx.execute(
                "UPDATE pipelines SET payload = ?1 WHERE id = ?2",
                rusqlite::params![json_text(&payload)?, pipeline_map.get(&pipeline.id)],
            )
            .map_err(|_| StandaloneError::RestoreFailed)?;
        }
    }

    let archived_counts = knowledge::validate(records, loaded.manifest.version)?;
    let baseline = knowledge_baseline(&tx)?;
    let (expected_categories, expected_topics, expected_aliases, expected_relations) =
        match (loaded.manifest.version, &records.knowledge) {
            (3, Some(vault)) => (
                vault.categories.as_ref().map(Vec::len).unwrap_or_default() as u64,
                vault.topics.len() as u64,
                vault.aliases.len() as u64,
                vault.relations.len() as u64,
            ),
            (_, Some(vault)) => {
                let topic_keys: HashMap<i64, String> =
                    vault.topics.iter().map(|topic| (topic.id, key(&topic.name))).collect();
                let topics = baseline.topics
                    + vault
                        .topics
                        .iter()
                        .filter(|topic| !baseline.topic_keys.contains(&key(&topic.name)))
                        .count() as u64;
                let aliases = baseline.aliases
                    + vault
                        .aliases
                        .iter()
                        .filter(|alias| !baseline.alias_keys.contains(&alias.key))
                        .count() as u64;
                let relations = baseline.relations
                    + vault
                        .relations
                        .iter()
                        .filter(|relation| {
                            let pair = (
                                topic_keys.get(&relation.parent_id).cloned().unwrap_or_default(),
                                topic_keys.get(&relation.child_id).cloned().unwrap_or_default(),
                            );
                            !baseline.relation_keys.contains(&pair)
                        })
                        .count() as u64;
                (baseline.categories, topics, aliases, relations)
            }
            (_, None) => (
                baseline.categories,
                baseline.topics,
                baseline.aliases,
                baseline.relations,
            ),
        };
    let expected_extractions = archived_counts
        .as_ref()
        .map(|counts| counts.extractions)
        .unwrap_or_default();
    let expected_links = archived_counts.as_ref().map(|counts| counts.links).unwrap_or_default();
    let expected_chapters = archived_counts
        .as_ref()
        .map(|counts| counts.chapters)
        .unwrap_or_default();
    if let Some(vault) = &records.knowledge {
        knowledge::import(&tx, vault, &pipeline_map, &scan_map, loaded.manifest.version)?;
    }

    tx.commit().map_err(|_| StandaloneError::RestoreFailed)?;
    drop(conn);

    database::verify_snapshot(staging_database)?;
    let counts = Counts {
        profiles: records.profiles.len() as u64,
        cover_letters: records.cover_letters.len() as u64,
        pipelines: records.pipelines.len() as u64,
        scans: records.scans.len() as u64,
        scan_runs: records.scan_runs.len() as u64,
        sources: records.sources.len() as u64,
        source_settings: records.source_settings.len() as u64,
        assistant_messages: records.assistant_messages.len() as u64,
        apply_runs: records.apply_runs.len() as u64,
        documents: 0,
        knowledge: archived_counts,
    };
    let check = rusqlite::Connection::open_with_flags(
        staging_database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::InvalidDatabase)?;
    let count = |table: &str| -> Result<u64, StandaloneError> {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        check
            .query_row(&sql, [], |row| row.get::<_, i64>(0))
            .map(|value| value as u64)
            .map_err(|_| StandaloneError::InvalidDatabase)
    };
    let chapter_claims = check
        .query_row(
            "SELECT COUNT(*) FROM knowledge_chapters WHERE state != 'ready'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|value| value as u64)
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let vault_owner_errors = check
        .query_row(
            "SELECT \
               (SELECT COUNT(*) FROM knowledge_topics t \
                LEFT JOIN knowledge_categories c ON c.id = t.category_id WHERE c.id IS NULL) \
             + (SELECT COUNT(*) FROM knowledge_topic_aliases a \
                LEFT JOIN knowledge_topics t ON t.id = a.topic_id WHERE t.id IS NULL) \
             + (SELECT COUNT(*) FROM knowledge_topic_relations r \
                LEFT JOIN knowledge_topics p ON p.id = r.parent_id \
                LEFT JOIN knowledge_topics c ON c.id = r.child_id \
                WHERE p.id IS NULL OR c.id IS NULL OR p.status != 'accepted' OR c.status != 'accepted') \
             + (SELECT COUNT(*) FROM knowledge_topic_pipeline l \
                LEFT JOIN knowledge_topics t ON t.id = l.topic_id \
                LEFT JOIN knowledge_extractions e ON e.id = l.extraction_id \
                LEFT JOIN pipelines p ON p.id = l.pipeline_id \
                LEFT JOIN scans s ON s.id = e.scan_id \
                WHERE t.id IS NULL OR e.id IS NULL OR p.id IS NULL OR s.id IS NULL \
                   OR e.pipeline_id != l.pipeline_id OR s.pipeline_id != l.pipeline_id) \
             + (SELECT COUNT(*) FROM knowledge_chapters c \
                LEFT JOIN knowledge_topics t ON t.id = c.topic_id \
                WHERE t.id IS NULL OR t.status != 'accepted')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|_| StandaloneError::InvalidDatabase)?;
    let catalog_state_ok = check
        .query_row(
            "SELECT COUNT(*) FROM knowledge_catalog_state s \
             JOIN knowledge_categories c ON c.id = s.fallback_category_id \
             WHERE s.id = 1 AND s.revision = 1 AND s.run_id = 0 AND s.after_id = 0 \
               AND s.through_id IS NULL AND s.run_revision IS NULL",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|_| StandaloneError::InvalidDatabase)?
        == 1;
    if count("cvs")? != counts.profiles
        || count("cover_letters")? != counts.cover_letters
        || count("pipelines")? != counts.pipelines
        || count("scans")? != counts.scans
        || count("scan_runs")? != counts.scan_runs
        || count("scan_sources")? != counts.sources
        || count("scan_source_settings")? != counts.source_settings
        || count("assistant_messages")? != counts.assistant_messages
        || count("apply_runs")? != counts.apply_runs
        || count("knowledge_categories")? != expected_categories
        || count("knowledge_topics")? != expected_topics
        || count("knowledge_topic_aliases")? != expected_aliases
        || count("knowledge_topic_relations")? != expected_relations
        || count("knowledge_extractions")? != expected_extractions
        || count("knowledge_topic_pipeline")? != expected_links
        || count("knowledge_chapters")? != expected_chapters
        || chapter_claims != 0
        || vault_owner_errors != 0
        || !catalog_state_ok
        || count("jobs")? != 0
        || count("sessions")? != 0
    {
        return Err(StandaloneError::InvalidDatabase);
    }
    Ok(counts)
}
