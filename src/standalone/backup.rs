use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zip::write::SimpleFileOptions;

use super::Paths;
use super::StandaloneError;
use super::database;
use super::knowledge::{self, KnowledgeCounts, KnowledgeRecords};
use super::settings::{InstallationSecrets, Settings};
use crate::models::{ApplyRunStep, CoverLetterContent, Evaluation, SourceMapping};
use crate::services::cv_import::ProfileDraft;

pub const FORMAT: &str = "cv.workspace";
pub const VERSION: u32 = 3;

/// Archive size ceilings, enforced on export here and on inspect in
/// `restore` (declared and actually-read bytes alike).
pub const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_RECORDS_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_MEMBERS: u64 = 10_000;
pub const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupSummary {
    pub profiles: u64,
    pub pipelines: u64,
    pub documents: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberDigest {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub profiles: u64,
    pub cover_letters: u64,
    pub pipelines: u64,
    pub scans: u64,
    pub scan_runs: u64,
    pub sources: u64,
    pub source_settings: u64,
    pub assistant_messages: u64,
    pub apply_runs: u64,
    pub documents: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<KnowledgeCounts>,
}

/// Archive manifest. `uncompressed_size` is the sum of member sizes
/// EXCLUDING `manifest.json` itself, and `members` excludes
/// `manifest.json`: consumers recompute both exactly that way (Task 2
/// inspect rejects any mismatch) instead of trusting these values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub app_version: String,
    pub created_at: String,
    pub counts: Counts,
    pub uncompressed_size: u64,
    pub members: Vec<MemberDigest>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactRecord {
    pub name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub onboarding_step: Option<String>,
}

fn default_enabled() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreferencesRecord {
    pub ai_provider: Option<String>,
    pub ai_model: Option<String>,
    pub scheduled_scans: bool,
    pub notifications: bool,
    #[serde(default = "default_enabled")]
    pub update_checks_enabled: bool,
    pub browser_mode: String,
    pub browser_window: String,
    pub browser_timeout_seconds: u32,
    pub browser_settle_ms: u32,
    pub worker_concurrency: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileRecord {
    pub id: u64,
    pub profile: ProfileDraft,
    pub cv_type: String,
    pub active: bool,
    pub base_cv_id: Option<u64>,
    pub pipeline_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoverLetterRecord {
    pub id: u64,
    pub pipeline_id: i64,
    pub cv_id: u64,
    pub full_name: String,
    pub role: String,
    pub location: String,
    pub linkedin_url: String,
    pub github_url: String,
    pub content: CoverLetterContent,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PipelineRecord {
    pub id: i64,
    pub url: String,
    pub original_url: String,
    pub source_url: Option<String>,
    pub status: String,
    pub payload: Option<serde_json::Value>,
    pub error: Option<String>,
    pub applied_at: Option<String>,
    pub fetched_at: Option<String>,
    pub evaluated_at: Option<String>,
    pub source_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScanRecord {
    pub id: i64,
    pub pipeline_id: i64,
    pub cv_id: u64,
    pub score: f64,
    pub decision: String,
    pub archetype: String,
    pub confidence: String,
    pub summary: String,
    pub evaluation: Evaluation,
    pub model: String,
    pub evaluated_at: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub suggestions_cleared: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanRunRecord {
    pub id: i64,
    pub cv_id: u64,
    pub status: String,
    pub input: Vec<String>,
    pub force: bool,
    pub max_jobs: i64,
    pub evaluated: i64,
    pub skipped: i64,
    pub failed: i64,
    pub duplicates: i64,
    pub error: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: i64,
    pub url: String,
    pub enabled: bool,
    pub kind: Option<String>,
    pub needs_browser: bool,
    pub mapping: Option<SourceMapping>,
    pub last_fetched_at: Option<String>,
    pub last_error: Option<String>,
    #[serde(default = "default_scan_interval_seconds")]
    pub scan_interval_seconds: i64,
    pub created_at: String,
    pub updated_at: String,
}

fn default_scan_interval_seconds() -> i64 {
    crate::support::scan_sources::DEFAULT_SCAN_INTERVAL_SECONDS
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSettingsRecord {
    pub id: i64,
    pub source_id: i64,
    pub start_folded: bool,
    pub tags: Vec<String>,
    pub pinned_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRecord {
    pub tool: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantRecord {
    pub id: i64,
    pub role: String,
    pub status: String,
    pub content: String,
    pub activities: Vec<ActivityRecord>,
    pub results: Vec<serde_json::Value>,
    pub model: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyRunRecord {
    pub id: i64,
    pub pipeline_id: i64,
    pub status: String,
    pub phase: i64,
    pub application_started: bool,
    pub message: Option<String>,
    pub steps: Vec<ApplyRunStep>,
    pub finished_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// The complete logical content of `records.json`. Every field is an
/// explicit DTO: identities stay as logical references between records,
/// and no secret, path, session, queue payload, or execution handle has
/// a field to travel in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Records {
    pub contact: ContactRecord,
    pub preferences: Option<PreferencesRecord>,
    pub profiles: Vec<ProfileRecord>,
    pub cover_letters: Vec<CoverLetterRecord>,
    pub pipelines: Vec<PipelineRecord>,
    pub scans: Vec<ScanRecord>,
    pub scan_runs: Vec<ScanRunRecord>,
    pub sources: Vec<SourceRecord>,
    pub source_settings: Vec<SourceSettingsRecord>,
    pub assistant_messages: Vec<AssistantRecord>,
    pub apply_runs: Vec<ApplyRunRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<KnowledgeRecords>,
}

/// Export logical workspace records from a consistent Plan 03 snapshot
/// of `paths.database` into a deflate ZIP at `destination`: streamed to
/// a private sibling temp file, verified against its manifest digests,
/// then atomically renamed into place. The snapshot copy is always
/// removed; on failure neither an archive nor a snapshot is left behind.
pub fn export(paths: &Paths, destination: &Path) -> Result<BackupSummary, StandaloneError> {
    export_inner(paths, destination)
}

fn export_inner(paths: &Paths, destination: &Path) -> Result<BackupSummary, StandaloneError> {
    if !destination.is_absolute() {
        return Err(StandaloneError::ExportFailed);
    }
    let parent = destination.parent().ok_or(StandaloneError::ExportFailed)?;
    if !parent.is_dir() {
        return Err(StandaloneError::ExportFailed);
    }

    let snapshot = paths.backups.join(format!(
        "export-snapshot-{}-{}.sqlite",
        unique_stamp(),
        std::process::id()
    ));
    let snapshot_result = database::snapshot(&paths.database, &snapshot);
    let result = snapshot_result.and_then(|()| export_from_snapshot(paths, &snapshot, destination));
    remove_database_files(&snapshot);
    result
}

fn export_from_snapshot(paths: &Paths, snapshot: &Path, destination: &Path) -> Result<BackupSummary, StandaloneError> {
    let conn = Connection::open_with_flags(
        snapshot,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| StandaloneError::ExportFailed)?;
    let records = read_records(&conn, paths)?;
    drop(conn);
    knowledge::validate(&records, VERSION).map_err(|_| StandaloneError::ExportFailed)?;

    let records_bytes = serde_json::to_vec_pretty(&records).map_err(|_| StandaloneError::ExportFailed)?;
    refuse_secret_leak(paths, &records_bytes)?;

    let documents = document_files(&paths.documents)?;
    let media = intro_media_files(&paths.media);
    let mut total_bytes = records_bytes.len() as u64;
    for (_, source) in documents.iter().chain(media.iter()) {
        total_bytes = total_bytes
            .checked_add(fs::metadata(source).map_err(StandaloneError::Io)?.len())
            .ok_or(StandaloneError::ArchiveTooLarge)?;
    }
    check_export_limits(
        records_bytes.len() as u64,
        (documents.len() + media.len() + 2) as u64,
        total_bytes,
    )?;

    let parent = destination.parent().ok_or(StandaloneError::ExportFailed)?;
    let temp = parent.join(format!(
        ".cv-workspace-export-{}-{}.zip.tmp",
        unique_stamp(),
        std::process::id()
    ));
    let staged = write_archive(&temp, &records, &records_bytes, &documents, &media);
    let summary = staged.and_then(|()| {
        verify_archive(&temp)?;
        let bytes = fs::metadata(&temp).map_err(StandaloneError::Io)?.len();
        fs::rename(&temp, destination).map_err(StandaloneError::Io)?;
        sync_dir(parent);
        Ok(BackupSummary {
            profiles: records.profiles.len() as u64,
            pipelines: records.pipelines.len() as u64,
            documents: documents.len() as u64,
            bytes,
        })
    });
    if summary.is_err() {
        let _ = fs::remove_file(&temp);
    }
    summary
}

fn write_archive(
    temp: &Path,
    records: &Records,
    records_bytes: &[u8],
    documents: &[(String, PathBuf)],
    media: &[(String, PathBuf)],
) -> Result<(), StandaloneError> {
    let file = fs::File::create(temp).map_err(StandaloneError::Io)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(fixed_zip_time());
    let mut members = Vec::new();

    zip.start_file("records.json", options).map_err(zip_error)?;
    write_hashed(&mut zip, records_bytes, "records.json", &mut members)?;

    for (name, source) in documents.iter().chain(media.iter()) {
        zip.start_file(name, options).map_err(zip_error)?;
        let mut source_file = fs::File::open(source).map_err(StandaloneError::Io)?;
        let mut hasher = HashingWriter {
            inner: &mut zip,
            hasher: Sha256::new(),
            bytes: 0,
        };
        io::copy(&mut source_file, &mut hasher).map_err(StandaloneError::Io)?;
        let HashingWriter { hasher, bytes, .. } = hasher;
        members.push(MemberDigest {
            name: name.clone(),
            sha256: hex(&hasher.finalize()),
            bytes,
        });
    }

    members.sort_by(|left, right| left.name.cmp(&right.name));
    let manifest = Manifest {
        format: FORMAT.to_string(),
        version: VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: rfc3339_utc(now_seconds()),
        counts: Counts {
            profiles: records.profiles.len() as u64,
            cover_letters: records.cover_letters.len() as u64,
            pipelines: records.pipelines.len() as u64,
            scans: records.scans.len() as u64,
            scan_runs: records.scan_runs.len() as u64,
            sources: records.sources.len() as u64,
            source_settings: records.source_settings.len() as u64,
            assistant_messages: records.assistant_messages.len() as u64,
            apply_runs: records.apply_runs.len() as u64,
            documents: documents.len() as u64,
            knowledge: knowledge::validate(records, VERSION).map_err(|_| StandaloneError::ExportFailed)?,
        },
        uncompressed_size: members.iter().map(|member| member.bytes).sum(),
        members,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|_| StandaloneError::ExportFailed)?;
    if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(StandaloneError::ArchiveTooLarge);
    }
    zip.start_file("manifest.json", options).map_err(zip_error)?;
    zip.write_all(&manifest_bytes).map_err(StandaloneError::Io)?;
    let file = zip.finish().map_err(zip_error)?;
    file.sync_all().map_err(StandaloneError::Io)?;
    Ok(())
}

fn check_export_limits(records_bytes: u64, members: u64, total_bytes: u64) -> Result<(), StandaloneError> {
    if records_bytes > MAX_RECORDS_BYTES || members > MAX_MEMBERS || total_bytes > MAX_TOTAL_BYTES {
        return Err(StandaloneError::ArchiveTooLarge);
    }
    Ok(())
}

fn verify_archive(temp: &Path) -> Result<(), StandaloneError> {
    let file = fs::File::open(temp).map_err(StandaloneError::Io)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| StandaloneError::ExportFailed)?;
    let mut manifest_bytes = Vec::new();
    {
        let mut entry = zip
            .by_name("manifest.json")
            .map_err(|_| StandaloneError::ExportFailed)?;
        entry.read_to_end(&mut manifest_bytes).map_err(StandaloneError::Io)?;
    }
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes).map_err(|_| StandaloneError::ExportFailed)?;
    if manifest.format != FORMAT || manifest.version != VERSION {
        return Err(StandaloneError::ExportFailed);
    }
    if zip.len() != manifest.members.len() + 1 {
        return Err(StandaloneError::ExportFailed);
    }
    let mut total = 0u64;
    for member in &manifest.members {
        let mut entry = zip.by_name(&member.name).map_err(|_| StandaloneError::ExportFailed)?;
        let mut hasher = Sha256::new();
        let mut read = [0u8; 8192];
        let mut bytes = 0u64;
        loop {
            let count = entry.read(&mut read).map_err(StandaloneError::Io)?;
            if count == 0 {
                break;
            }
            hasher.update(&read[..count]);
            bytes += count as u64;
        }
        if bytes != member.bytes || hex(&hasher.finalize()) != member.sha256 {
            return Err(StandaloneError::ExportFailed);
        }
        total += bytes;
    }
    if total != manifest.uncompressed_size {
        return Err(StandaloneError::ExportFailed);
    }
    let mut records_entry = zip.by_name("records.json").map_err(|_| StandaloneError::ExportFailed)?;
    let mut records_bytes = Vec::new();
    records_entry
        .read_to_end(&mut records_bytes)
        .map_err(StandaloneError::Io)?;
    let records: Records = serde_json::from_slice(&records_bytes).map_err(|_| StandaloneError::ExportFailed)?;
    let expected = Counts {
        profiles: records.profiles.len() as u64,
        cover_letters: records.cover_letters.len() as u64,
        pipelines: records.pipelines.len() as u64,
        scans: records.scans.len() as u64,
        scan_runs: records.scan_runs.len() as u64,
        sources: records.sources.len() as u64,
        source_settings: records.source_settings.len() as u64,
        assistant_messages: records.assistant_messages.len() as u64,
        apply_runs: records.apply_runs.len() as u64,
        documents: manifest
            .members
            .iter()
            .filter(|member| member.name.starts_with("files/documents/"))
            .count() as u64,
        knowledge: knowledge::validate(&records, VERSION).map_err(|_| StandaloneError::ExportFailed)?,
    };
    if expected != manifest.counts {
        return Err(StandaloneError::ExportFailed);
    }
    Ok(())
}

fn write_hashed<W: Write>(
    writer: &mut W,
    bytes: &[u8],
    name: &str,
    members: &mut Vec<MemberDigest>,
) -> Result<(), StandaloneError> {
    writer.write_all(bytes).map_err(StandaloneError::Io)?;
    members.push(MemberDigest {
        name: name.to_string(),
        sha256: hex(&Sha256::digest(bytes)),
        bytes: bytes.len() as u64,
    });
    Ok(())
}

struct HashingWriter<'a, W: Write> {
    inner: &'a mut W,
    hasher: Sha256,
    bytes: u64,
}

impl<W: Write> Write for HashingWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn zip_error(_: zip::result::ZipError) -> StandaloneError {
    StandaloneError::ExportFailed
}

fn fixed_zip_time() -> zip::DateTime {
    zip::DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).expect("fixed zip epoch")
}

/// Defense in depth behind the DTO shape: installation secrets, the
/// installation identity, the AI key reference, and absolute account
/// paths must not appear anywhere in the serialized records (the area
/// free text could otherwise smuggle them through).
fn refuse_secret_leak(paths: &Paths, records_bytes: &[u8]) -> Result<(), StandaloneError> {
    let mut canaries: Vec<String> = [
        paths.data.to_string_lossy().into_owned(),
        paths.config.to_string_lossy().into_owned(),
        paths.documents.to_string_lossy().into_owned(),
        paths.media.to_string_lossy().into_owned(),
        paths.database.to_string_lossy().into_owned(),
        paths.cache.to_string_lossy().into_owned(),
        paths.browser_profile.to_string_lossy().into_owned(),
        paths.backups.to_string_lossy().into_owned(),
    ]
    .to_vec();
    if let Ok(secrets) = InstallationSecrets::load(&paths.config) {
        canaries.push(secrets.app_key.clone());
        if let Some(encoded) = secrets.app_key.strip_prefix("base64:") {
            canaries.push(encoded.to_string());
        }
        canaries.push(secrets.reverb_app_id);
        canaries.push(secrets.reverb_app_key);
        canaries.push(secrets.reverb_app_secret);
    }
    if let Ok(installation_id) = super::settings::installation_id(&paths.config) {
        canaries.push(installation_id);
    }
    if let Ok(settings) = Settings::load(&paths.config)
        && let Some(reference) = settings.ai.and_then(|ai| ai.credential_ref)
    {
        canaries.push(reference);
    }
    for canary in canaries.iter().filter(|canary| canary.len() >= 8) {
        if leaks_canary(records_bytes, canary) {
            return Err(StandaloneError::ExportFailed);
        }
    }
    Ok(())
}

/// Raw scan plus the JSON-escaped forms serde actually writes: a
/// Windows path's backslashes serialize doubled (`C:\\Users\\...`),
/// so scanning only the raw string would never match in the bytes.
fn leaks_canary(bytes: &[u8], canary: &str) -> bool {
    if contains_slice(bytes, canary.as_bytes()) {
        return true;
    }
    if let Ok(quoted) = serde_json::to_string(canary)
        && let Some(escaped) = quoted.strip_prefix('"').and_then(|text| text.strip_suffix('"'))
        && escaped != canary
        && contains_slice(bytes, escaped.as_bytes())
    {
        return true;
    }
    let doubled = canary.replace('\\', "\\\\");
    doubled != canary && contains_slice(bytes, doubled.as_bytes())
}

fn contains_slice(bytes: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && needle.len() <= bytes.len() && bytes.windows(needle.len()).any(|window| window == needle)
}

fn read_records(conn: &Connection, paths: &Paths) -> Result<Records, StandaloneError> {
    let contact = optional_row(
        conn,
        "SELECT contact_name, contact_email, contact_phone, onboarding_step FROM local_workspaces WHERE id = 1",
        |row| {
            Ok(ContactRecord {
                name: row.get::<_, Option<String>>(0)?,
                email: row.get::<_, Option<String>>(1)?,
                phone: row.get::<_, Option<String>>(2)?,
                onboarding_step: row.get::<_, Option<String>>(3)?,
            })
        },
    )?
    .unwrap_or_default();

    let preferences = Settings::load(&paths.config).ok().map(|settings| {
        let (ai_provider, ai_model) = match &settings.ai {
            Some(ai) => (Some(ai.provider.slug().to_string()), Some(ai.model.clone())),
            None => (None, None),
        };
        PreferencesRecord {
            ai_provider,
            ai_model,
            scheduled_scans: settings.scheduled_scans,
            notifications: settings.notifications,
            update_checks_enabled: settings.update_checks_enabled,
            browser_mode: settings.browser_mode.as_str().to_string(),
            browser_window: settings.browser_window.as_str().to_string(),
            browser_timeout_seconds: settings.browser_timeout_seconds,
            browser_settle_ms: settings.browser_settle_ms,
            worker_concurrency: settings.worker_concurrency,
        }
    });

    let profiles = read_profiles(conn)?;

    let cover_letters = collect(
        conn,
        "SELECT id, pipeline_id, cv_id, full_name, role, location, linkedin_url, github_url, content, created_at, updated_at FROM cover_letters ORDER BY id",
        |row| {
            Ok(CoverLetterRecord {
                id: row.get::<_, i64>(0)? as u64,
                pipeline_id: int(&row.get(1)?),
                cv_id: int(&row.get(2)?) as u64,
                full_name: text(&row.get(3)?),
                role: text(&row.get(4)?),
                location: text(&row.get(5)?),
                linkedin_url: text(&row.get(6)?),
                github_url: text(&row.get(7)?),
                content: json(&row.get(8)?)?,
                created_at: text(&row.get(9)?),
                updated_at: text(&row.get(10)?),
            })
        },
    )?;

    let pipelines = collect(
        conn,
        "SELECT id, url, original_url, source_url, status, payload, error, applied_at, fetched_at, evaluated_at, source_id, created_at, updated_at FROM pipelines ORDER BY id",
        |row| {
            Ok(PipelineRecord {
                id: int(&row.get(0)?),
                url: text(&row.get(1)?),
                original_url: text(&row.get(2)?),
                source_url: opt_text(&row.get(3)?),
                status: text(&row.get(4)?),
                payload: opt_json(&row.get(5)?)?,
                error: opt_text(&row.get(6)?),
                applied_at: opt_text(&row.get(7)?),
                fetched_at: opt_text(&row.get(8)?),
                evaluated_at: opt_text(&row.get(9)?),
                source_id: opt_int(&row.get(10)?),
                created_at: text(&row.get(11)?),
                updated_at: text(&row.get(12)?),
            })
        },
    )?;

    let scans = collect(
        conn,
        "SELECT id, pipeline_id, cv_id, score, decision, archetype, confidence, summary, evaluation, model, evaluated_at, created_at, updated_at, \
                EXISTS (SELECT 1 FROM knowledge_cleared_scans c WHERE c.scan_id = scans.id) \
         FROM scans ORDER BY id",
        |row| {
            Ok(ScanRecord {
                id: int(&row.get(0)?),
                pipeline_id: int(&row.get(1)?),
                cv_id: int(&row.get(2)?) as u64,
                score: float(&row.get(3)?),
                decision: text(&row.get(4)?),
                archetype: text(&row.get(5)?),
                confidence: text(&row.get(6)?),
                summary: text(&row.get(7)?),
                evaluation: json(&row.get(8)?)?,
                model: text(&row.get(9)?),
                evaluated_at: text(&row.get(10)?),
                created_at: text(&row.get(11)?),
                updated_at: text(&row.get(12)?),
                suggestions_cleared: boolean(&row.get(13)?),
            })
        },
    )?;

    let scan_runs = collect(
        conn,
        "SELECT id, cv_id, status, input, force, max_jobs, evaluated, skipped, failed, duplicates, error, started_at, finished_at, created_at, updated_at FROM scan_runs ORDER BY id",
        |row| {
            let status = text(&row.get(2)?);
            Ok(ScanRunRecord {
                id: int(&row.get(0)?),
                cv_id: int(&row.get(1)?) as u64,
                status: interrupted(&status, &["queued", "running"]),
                input: json(&row.get(3)?)?,
                force: boolean(&row.get(4)?),
                max_jobs: int(&row.get(5)?),
                evaluated: int(&row.get(6)?),
                skipped: int(&row.get(7)?),
                failed: int(&row.get(8)?),
                duplicates: int(&row.get(9)?),
                error: opt_text(&row.get(10)?),
                started_at: opt_text(&row.get(11)?),
                finished_at: opt_text(&row.get(12)?),
                created_at: text(&row.get(13)?),
                updated_at: text(&row.get(14)?),
            })
        },
    )?;

    let sources = collect(
        conn,
        "SELECT id, url, enabled, kind, needs_browser, mapping, last_fetched_at, last_error, scan_interval_seconds, created_at, updated_at FROM scan_sources ORDER BY id",
        |row| {
            Ok(SourceRecord {
                id: int(&row.get(0)?),
                url: text(&row.get(1)?),
                enabled: boolean(&row.get(2)?),
                kind: opt_text(&row.get(3)?),
                needs_browser: boolean(&row.get(4)?),
                mapping: opt_json(&row.get(5)?)?,
                last_fetched_at: opt_text(&row.get(6)?),
                last_error: opt_text(&row.get(7)?),
                scan_interval_seconds: int(&row.get(8)?),
                created_at: text(&row.get(9)?),
                updated_at: text(&row.get(10)?),
            })
        },
    )?;

    let source_settings = collect(
        conn,
        "SELECT id, scan_source_id, start_folded, tags, pinned_at, created_at, updated_at FROM scan_source_settings ORDER BY id",
        |row| {
            Ok(SourceSettingsRecord {
                id: int(&row.get(0)?),
                source_id: int(&row.get(1)?),
                start_folded: boolean(&row.get(2)?),
                tags: json(&row.get(3)?)?,
                pinned_at: opt_text(&row.get(4)?),
                created_at: text(&row.get(5)?),
                updated_at: text(&row.get(6)?),
            })
        },
    )?;

    let assistant_messages = collect(
        conn,
        "SELECT id, role, status, content, activities, results, model, created_at, updated_at FROM assistant_messages ORDER BY id",
        |row| {
            let activities: serde_json::Value = json(&row.get(4)?)?;
            let results: serde_json::Value = json(&row.get(5)?)?;
            Ok(AssistantRecord {
                id: int(&row.get(0)?),
                role: text(&row.get(1)?),
                status: interrupted(&text(&row.get(2)?), &["streaming"]),
                content: text(&row.get(3)?),
                activities: activities
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.get("tool").and_then(serde_json::Value::as_str))
                            .map(|tool| ActivityRecord { tool: tool.to_string() })
                            .collect()
                    })
                    .unwrap_or_default(),
                results: sanitize_results(&results),
                model: opt_text(&row.get(6)?),
                created_at: text(&row.get(7)?),
                updated_at: text(&row.get(8)?),
            })
        },
    )?;

    let apply_runs = collect(
        conn,
        "SELECT id, pipeline_id, status, phase, application_started, message, steps, finished_at, created_at, updated_at FROM apply_runs ORDER BY id",
        |row| {
            Ok(ApplyRunRecord {
                id: int(&row.get(0)?),
                pipeline_id: int(&row.get(1)?),
                status: interrupted(&text(&row.get(2)?), &["queued", "running", "needs_human"]),
                phase: int(&row.get(3)?),
                application_started: boolean(&row.get(4)?),
                message: opt_text(&row.get(5)?),
                steps: json(&row.get(6)?)?,
                finished_at: opt_text(&row.get(7)?),
                created_at: text(&row.get(8)?),
                updated_at: text(&row.get(9)?),
            })
        },
    )?;

    Ok(Records {
        contact,
        preferences,
        profiles,
        cover_letters,
        pipelines,
        scans,
        scan_runs,
        sources,
        source_settings,
        assistant_messages,
        apply_runs,
        knowledge: Some(knowledge::export(conn)?),
    })
}

pub fn read_profiles(conn: &Connection) -> Result<Vec<ProfileRecord>, StandaloneError> {
    collect(
        conn,
        "SELECT id, cv_type, profile_name, base_cv_id, full_name, role, location, linkedin_url, github_url, summary, work_history, skills, projects, education, certificates, status, pipeline_id, created_at, updated_at FROM cvs ORDER BY id",
        |row| {
            Ok(ProfileRecord {
                id: row.get::<_, i64>(0)? as u64,
                profile: ProfileDraft {
                    profile_name: text(&row.get(2)?),
                    full_name: text(&row.get(4)?),
                    role: text(&row.get(5)?),
                    location: text(&row.get(6)?),
                    linkedin_url: text(&row.get(7)?),
                    github_url: text(&row.get(8)?),
                    summary: text(&row.get(9)?),
                    work_history: json(&row.get(10)?)?,
                    skills: json(&row.get(11)?)?,
                    projects: json(&row.get(12)?)?,
                    education: json(&row.get(13)?)?,
                    certificates: json(&row.get(14)?)?,
                },
                cv_type: text(&row.get(1)?),
                active: int(&row.get::<_, rusqlite::types::Value>(15)?) == 1,
                base_cv_id: opt_int(&row.get(3)?).map(|value| value as u64),
                pipeline_id: opt_int(&row.get(16)?),
                created_at: text(&row.get(17)?),
                updated_at: text(&row.get(18)?),
            })
        },
    )
}

/// Results are user-visible cards, except error text (which can carry raw
/// provider data) and any in-flight scan-run status, both normalized
/// here. Unknown result kinds are dropped rather than passed through.
fn sanitize_results(results: &serde_json::Value) -> Vec<serde_json::Value> {
    let Some(items) = results.as_array() else {
        return Vec::new();
    };
    let mut sanitized = Vec::new();
    for item in items {
        match item.get("kind").and_then(serde_json::Value::as_str) {
            Some("pipelines" | "pipeline" | "tailored_cv") => sanitized.push(item.clone()),
            Some("scan_run") => {
                let mut item = item.clone();
                if let Some(status) = item.get_mut("run").and_then(|run| run.get_mut("status"))
                    && matches!(status.as_str(), Some("queued" | "running"))
                {
                    *status = serde_json::Value::String("failed".to_string());
                }
                sanitized.push(item);
            }
            Some("error") => sanitized.push(serde_json::json!({
                "kind": "error",
                "message": "The assistant run failed.",
            })),
            _ => {}
        }
    }
    sanitized
}

fn interrupted(status: &str, active: &[&str]) -> String {
    if active.contains(&status) {
        "interrupted".to_string()
    } else {
        status.to_string()
    }
}

pub(crate) fn collect<T>(
    conn: &Connection,
    sql: &str,
    mut map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, StandaloneError> {
    let mut stmt = conn.prepare(sql).map_err(|_| StandaloneError::ExportFailed)?;
    let rows = stmt
        .query_map([], |row| map(row))
        .map_err(|_| StandaloneError::ExportFailed)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|_| StandaloneError::ExportFailed)
}

fn optional_row<T>(
    conn: &Connection,
    sql: &str,
    map: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Option<T>, StandaloneError> {
    conn.query_row(sql, [], map)
        .optional()
        .map_err(|_| StandaloneError::ExportFailed)
}

trait Optional<T> {
    fn optional(self) -> rusqlite::Result<Option<T>>;
}

impl<T> Optional<T> for rusqlite::Result<T> {
    fn optional(self) -> rusqlite::Result<Option<T>> {
        match self {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

pub(crate) fn text(value: &rusqlite::types::Value) -> String {
    match value {
        rusqlite::types::Value::Text(text) => text.clone(),
        rusqlite::types::Value::Integer(int) => int.to_string(),
        rusqlite::types::Value::Real(real) => real.to_string(),
        rusqlite::types::Value::Blob(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        rusqlite::types::Value::Null => String::new(),
    }
}

pub(crate) fn opt_text(value: &rusqlite::types::Value) -> Option<String> {
    match value {
        rusqlite::types::Value::Null => None,
        other => Some(text(other)),
    }
}

pub(crate) fn int(value: &rusqlite::types::Value) -> i64 {
    match value {
        rusqlite::types::Value::Integer(int) => *int,
        rusqlite::types::Value::Real(real) => *real as i64,
        rusqlite::types::Value::Text(text) => text.parse().unwrap_or_default(),
        _ => 0,
    }
}

fn opt_int(value: &rusqlite::types::Value) -> Option<i64> {
    match value {
        rusqlite::types::Value::Null => None,
        other => Some(int(other)),
    }
}

fn float(value: &rusqlite::types::Value) -> f64 {
    match value {
        rusqlite::types::Value::Real(real) => *real,
        rusqlite::types::Value::Integer(int) => *int as f64,
        rusqlite::types::Value::Text(text) => text.parse().unwrap_or_default(),
        _ => 0.0,
    }
}

pub(crate) fn boolean(value: &rusqlite::types::Value) -> bool {
    match value {
        rusqlite::types::Value::Integer(int) => *int != 0,
        rusqlite::types::Value::Text(text) => matches!(text.as_str(), "1" | "true"),
        _ => false,
    }
}

fn json<T: serde::de::DeserializeOwned>(value: &rusqlite::types::Value) -> rusqlite::Result<T> {
    serde_json::from_str(&text(value))
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error)))
}

fn opt_json<T: serde::de::DeserializeOwned>(value: &rusqlite::types::Value) -> rusqlite::Result<Option<T>> {
    match value {
        rusqlite::types::Value::Null => Ok(None),
        other => json(other).map(Some),
    }
}

/// Persistent documents under `documents`, as `(entry name, source)` in
/// entry-name order. Regular files only: symlinks, directories-as-files,
/// and anything outside the tree never enter the archive.
fn document_files(documents: &Path) -> Result<Vec<(String, PathBuf)>, StandaloneError> {
    let mut found = Vec::new();
    let mut stack = vec![documents.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(StandaloneError::Io(error)),
        };
        for entry in entries {
            let entry = entry.map_err(StandaloneError::Io)?;
            let metadata = entry.metadata().map_err(StandaloneError::Io)?;
            let path = entry.path();
            if metadata.file_type().is_symlink() {
                continue;
            } else if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file() {
                let relative = path
                    .strip_prefix(documents)
                    .map_err(|_| StandaloneError::ExportFailed)?;
                if !safe_relative(relative) {
                    continue;
                }
                found.push((format!("files/documents/{}", slash_path(relative)), path));
            }
        }
    }
    found.sort();
    found.dedup_by(|left, right| left.0 == right.0);
    Ok(found)
}

fn intro_media_files(media: &Path) -> Vec<(String, PathBuf)> {
    ["intro.mp3", "intro.mp4"]
        .into_iter()
        .filter_map(|name| {
            let path = media.join(name);
            let metadata = fs::symlink_metadata(&path).ok()?;
            (!metadata.file_type().is_symlink() && metadata.is_file())
                .then(|| (format!("files/intro_media/{name}"), path))
        })
        .collect()
}

fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn remove_database_files(path: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
        let _ = fs::remove_file(candidate);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unique_stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default()
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

/// `YYYY-MM-DD` (UTC) for the current day — the Save dialog's suggested
/// archive name (`cv-workspace-<stamp>.zip`).
pub(crate) fn today_stamp() -> String {
    let (year, month, day, _, _, _) = civil_from_seconds(now_seconds());
    format!("{year:04}-{month:02}-{day:02}")
}

fn rfc3339_utc(seconds: i64) -> String {
    let (year, month, day, hour, minute, second) = civil_from_seconds(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_seconds(seconds: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (
        (day_seconds / 3600) as u32,
        ((day_seconds % 3600) / 60) as u32,
        (day_seconds % 60) as u32,
    );
    // Howard Hinnant's civil-from-days algorithm (public domain).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day, hour, minute, second)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canary_scan_matches_json_escaped_windows_paths() {
        // Serde writes backslashes doubled; the raw Windows path must
        // still be detected inside serialized JSON bytes.
        let canary = r"C:\Users\canary\cv-data";
        let serialized = serde_json::to_vec(&serde_json::json!({ "path": canary })).expect("json");
        assert!(leaks_canary(&serialized, canary));
        assert!(leaks_canary(canary.as_bytes(), canary), "raw bytes still match");
        assert!(!leaks_canary(b"some innocent records text", canary));
        assert!(!leaks_canary(&serialized, r"D:\other\place"));
    }

    #[test]
    fn export_limits_reject_oversized_archives() {
        assert!(check_export_limits(MAX_RECORDS_BYTES, MAX_MEMBERS, MAX_TOTAL_BYTES).is_ok());
        assert!(check_export_limits(MAX_RECORDS_BYTES + 1, 1, 1).is_err());
        assert!(check_export_limits(1, MAX_MEMBERS + 1, 1).is_err());
        assert!(check_export_limits(1, 1, MAX_TOTAL_BYTES + 1).is_err());
    }

    #[test]
    fn civil_conversion_matches_known_instants() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_767_225_600), "2026-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_796_515_200), "2026-12-06T00:00:00Z");
        let (_, month, day, ..) = civil_from_seconds(1_709_164_800);
        assert_eq!((month, day), (2, 29), "2024 leap day");
    }
}
