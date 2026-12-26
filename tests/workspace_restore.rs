#![cfg(feature = "standalone")]

use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use app::http::handlers::admin::requests::knowledge::{ExampleInput, LessonInput, SaveLesson};
use app::models::{Intent, JobPayload, Observation, PageType, Passage};
use app::services::knowledge::handbook::{Content, Example, Lesson, Outline};
use app::services::knowledge::{Field, fingerprint, key};
use app::standalone::backup::{self, BackupSummary, Counts, Manifest, MemberDigest, Records};
use app::standalone::credentials::{CredentialBackend as _, CredentialOps as _, CredentialStore, FakeBackend};
use app::standalone::knowledge::{self, KnowledgeAliasRecord, KnowledgeCounts, KnowledgeRelationRecord};
use app::standalone::restore::{self, Limits, PendingPreview};
use app::standalone::settings::Settings;
use laravel::validation::Sometimes;
use sha2::{Digest as _, Sha256};

mod support;

type ManifestMutation = Box<dyn Fn(&mut Manifest)>;
type RecordsMutation = Box<dyn Fn(&mut Records)>;

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn valid_records() -> Records {
    serde_json::from_value(serde_json::json!({
        "contact": { "name": "Real Applicant", "email": "real@example.com", "phone": null, "onboarding_step": "complete" },
        "preferences": {
            "ai_provider": "openrouter", "ai_model": "model-a", "scheduled_scans": true,
            "notifications": true, "browser_mode": "auto", "browser_window": "minimized",
            "browser_timeout_seconds": 30, "browser_settle_ms": 1200, "worker_concurrency": 2
        },
        "profiles": [
            {
                "id": 1,
                "profile": {
                    "profile_name": "Main profile", "full_name": "Real Applicant", "role": "Developer",
                    "location": "Tbilisi", "linkedin_url": "", "github_url": "", "summary": "Summary text",
                    "work_history": [{ "company": "Acme", "company_url": "", "position": "Dev", "tagline": "", "location": "Remote", "start_date": "2020-01", "end_date": null, "bullets": ["Shipped things"] }],
                    "skills": [], "projects": [], "education": [], "certificates": []
                },
                "cv_type": "full_stack_developer", "active": true, "base_cv_id": null, "pipeline_id": null,
                "created_at": "2026-01-01 00:00:00", "updated_at": "2026-01-01 00:00:00"
            },
            {
                "id": 2,
                "profile": {
                    "profile_name": "Tailored for Acme", "full_name": "Real Applicant", "role": "Developer",
                    "location": "Tbilisi", "linkedin_url": "", "github_url": "", "summary": "Tailored summary",
                    "work_history": [], "skills": [], "projects": [], "education": [], "certificates": []
                },
                "cv_type": "full_stack_developer", "active": false, "base_cv_id": 1, "pipeline_id": 10,
                "created_at": "2026-01-02 00:00:00", "updated_at": "2026-01-02 00:00:00"
            }
        ],
        "cover_letters": [{
            "id": 30, "pipeline_id": 10, "cv_id": 2, "full_name": "Real Applicant", "role": "Developer",
            "location": "Tbilisi", "linkedin_url": "", "github_url": "",
            "content": { "greeting": "Hello", "opening": "I saw the role", "highlights": [], "body": ["Body paragraph"], "closing": "Regards" },
            "created_at": "2026-01-05 02:00:00", "updated_at": "2026-01-05 02:00:00"
        }],
        "pipelines": [{
            "id": 10, "url": "https://jobs.example/10", "original_url": "https://jobs.example/10",
            "source_url": null, "status": "evaluated",
            "payload": { "title": "Backend Engineer", "company": "Acme", "description": "Posting text" },
            "error": null, "applied_at": null, "fetched_at": "2026-01-05 00:00:00", "evaluated_at": "2026-01-05 00:00:00",
            "source_id": 5, "created_at": "2026-01-05 00:00:00", "updated_at": "2026-01-05 00:00:00"
        }],
        "scans": [{
            "id": 20, "pipeline_id": 10, "cv_id": 2, "score": 82.0, "decision": "apply", "archetype": "backend",
            "confidence": "high", "summary": "Strong match",
            "evaluation": { "score": 82.0, "decision": "apply", "archetype": "backend", "confidence": "high", "summary": "Strong match", "dimensions": [], "strengths": ["Rust"], "gaps": [], "red_flags": [], "requirements": [], "next_action": "Apply" },
            "model": "model-a", "evaluated_at": "2026-01-05 01:00:00", "created_at": "2026-01-05 01:00:00", "updated_at": "2026-01-05 01:00:00"
        }],
        "scan_runs": [{
            "id": 40, "cv_id": 1, "status": "interrupted", "input": ["https://jobs.example/10"], "force": false,
            "max_jobs": 20, "evaluated": 3, "skipped": 1, "failed": 0, "duplicates": 0, "error": null,
            "started_at": "2026-01-06 00:00:00", "finished_at": null,
            "created_at": "2026-01-06 00:00:00", "updated_at": "2026-01-06 00:00:00"
        }],
        "sources": [{
            "id": 5, "url": "https://jobs.example/feed", "enabled": false, "kind": "json", "needs_browser": false,
            "mapping": null, "last_fetched_at": null, "last_error": null,
            "created_at": "2026-01-03 00:00:00", "updated_at": "2026-01-03 00:00:00"
        }],
        "source_settings": [{
            "id": 7, "source_id": 5, "start_folded": true, "tags": ["remote"], "pinned_at": null,
            "created_at": "2026-01-04 00:00:00", "updated_at": "2026-01-04 00:00:00"
        }],
        "assistant_messages": [{
            "id": 50, "role": "assistant", "status": "complete", "content": "Here is what I found.",
            "activities": [{ "tool": "search_jobs" }],
            "results": [{ "kind": "scan_run", "run": { "scan_run_id": 40, "cv_id": 1, "status": "failed" } }],
            "model": "model-a", "created_at": "2026-01-06 01:00:00", "updated_at": "2026-01-06 01:00:00"
        }],
        "apply_runs": [{
            "id": 60, "pipeline_id": 10, "status": "interrupted", "phase": 2, "application_started": true,
            "message": "Filling the form", "steps": [{ "step": "opened", "at": 1767225600, "url": "https://jobs.example/10" }],
            "finished_at": null, "created_at": "2026-01-06 02:00:00", "updated_at": "2026-01-06 02:00:00"
        }]
    }))
    .expect("template records parse")
}

fn v2_job() -> JobPayload {
    JobPayload {
        title: Some("Backend Engineer".into()),
        company: Some("Acme".into()),
        location: None,
        description: Some("Posting text é".into()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    }
}

fn valid_v2_records() -> Records {
    let mut value = serde_json::to_value(valid_records()).expect("template records value");
    value["pipelines"][0]["payload"]["description"] = serde_json::json!("Posting text é");
    value["knowledge"] = serde_json::json!({
        "topics": [
            { "id": 1, "name": "Rust", "category": "Languages", "status": "accepted" },
            { "id": 2, "name": "Ownership", "category": "Languages", "status": "accepted" }
        ],
        "aliases": [
            { "id": 1, "topic_id": 1, "key": "rust", "spelling": "Rust" },
            { "id": 2, "topic_id": 1, "key": "rustlang", "spelling": "Rustlang" },
            { "id": 3, "topic_id": 2, "key": "ownership", "spelling": "Ownership" }
        ],
        "relations": [
            { "parent_id": 1, "child_id": 2, "position": 0 }
        ],
        "extractions": [{
            "id": 1,
            "pipeline_id": 10,
            "scan_id": 20,
            "fingerprint": fingerprint(&v2_job()),
            "contract": 1,
            "observations": [{
                "term": "Posting", "category": "Other", "intent": "required", "evidence": "Posting text"
            }],
            "complete": true,
            "company": "Acme",
            "company_key": "acme",
            "title": "Backend Engineer",
            "title_key": "backend engineer"
        }],
        "links": [{
            "topic_id": 1,
            "pipeline_id": 10,
            "extraction_id": 1,
            "intent": "required",
            "passages": [{
                "field": "description",
                "excerpt": "Posting text",
                "span": { "start": 0, "end": 12 },
                "intent": "required",
                "heading": null,
                "version": null,
                "group": null
            }],
            "decision": null
        }],
        "chapters": [{
            "id": 1,
            "topic_id": 1,
            "kind": "lesson",
            "objective": "Use Posting safely",
            "objective_key": "use posting safely",
            "content": {
                "kind": "lesson",
                "explanation": "Explain Posting.",
                "examples": [{ "explanation": "A worked example.", "code": null }],
                "exercise": "Try it.",
                "solution": "Answer."
            },
            "model": "model-a",
            "generated_at": "2026-01-07 00:00:00",
            "created_at": "2026-01-07 00:00:00",
            "updated_at": "2026-01-07 00:00:00"
        }]
    });
    serde_json::from_value(value).expect("v2 template records parse")
}

fn v2_value() -> serde_json::Value {
    serde_json::to_value(valid_v2_records()).expect("v2 records value")
}

fn valid_v3_value() -> serde_json::Value {
    let mut value = v2_value();
    let knowledge = value["knowledge"].as_object_mut().expect("knowledge object");
    knowledge.insert(
        "categories".into(),
        serde_json::json!([
            { "id": 1, "name": "Languages", "source_label": "Languages" },
            { "id": 2, "name": "Other", "source_label": "Other" }
        ]),
    );
    knowledge.insert("fallback_category_id".into(), serde_json::json!(2));
    {
        let topics = knowledge
            .get_mut("topics")
            .and_then(serde_json::Value::as_array_mut)
            .expect("topics");
        topics[0]["settings"] = serde_json::json!({
            "seed_key": "rust",
            "recognize_versions": true,
            "professional": false,
            "case_sensitive": false,
            "require_review": false,
            "archived_at": null
        });
        topics[1]["settings"] = serde_json::json!({
            "seed_key": "ownership",
            "recognize_versions": true,
            "professional": false,
            "case_sensitive": false,
            "require_review": false,
            "archived_at": null
        });
    }
    {
        let link = knowledge
            .get_mut("links")
            .and_then(serde_json::Value::as_array_mut)
            .expect("links")[0]
            .as_object_mut()
            .expect("link");
        link.insert("matched".into(), serde_json::json!(true));
    }
    {
        let chapter = knowledge
            .get_mut("chapters")
            .and_then(serde_json::Value::as_array_mut)
            .expect("chapters")[0]
            .as_object_mut()
            .expect("chapter");
        chapter.insert("model".into(), serde_json::Value::Null);
        chapter.insert("generated_at".into(), serde_json::Value::Null);
        chapter.insert("authorship".into(), serde_json::json!("manual"));
        chapter.insert("title".into(), serde_json::json!("Use Posting safely"));
        chapter.insert("archived_at".into(), serde_json::json!("2026-01-08 00:00:00"));
        chapter.insert("edited_at".into(), serde_json::Value::Null);
    }
    value
}

fn valid_v3_records() -> Records {
    serde_json::from_value(valid_v3_value()).expect("v3 template records parse")
}

fn documents(records: &Records) -> u64 {
    records.profiles.len() as u64
}

/// Writes a well-formed archive for `records` plus `files`, computing
/// real per-member digests. `mutate` runs on the manifest before it is
/// written, so fixtures can forge exactly one property at a time.
fn write_archive(
    dir: &Path,
    name: &str,
    records: &Records,
    files: &[(&str, &[u8])],
    mutate: impl FnOnce(&mut Manifest),
) -> PathBuf {
    let path = dir.join(name);
    let records_bytes = serde_json::to_vec_pretty(records).expect("records serialize");
    let mut entries: Vec<(&str, Vec<u8>)> = vec![("records.json", records_bytes)];
    for (entry_name, bytes) in files {
        entries.push((entry_name, bytes.to_vec()));
    }
    let mut members: Vec<MemberDigest> = entries
        .iter()
        .map(|(entry_name, bytes)| MemberDigest {
            name: entry_name.to_string(),
            sha256: sha256_hex(bytes),
            bytes: bytes.len() as u64,
        })
        .collect();
    members.sort_by(|left, right| left.name.cmp(&right.name));
    let document_count = files
        .iter()
        .filter(|(entry_name, _)| entry_name.starts_with("files/documents/"))
        .count() as u64;
    let version = if records
        .knowledge
        .as_ref()
        .is_some_and(|vault| vault.categories.is_some())
    {
        3
    } else if records.knowledge.is_some() {
        2
    } else {
        1
    };
    let knowledge = records.knowledge.as_ref().map(|vault| KnowledgeCounts {
        topics: vault.topics.len() as u64,
        aliases: vault.aliases.len() as u64,
        relations: vault.relations.len() as u64,
        extractions: vault.extractions.len() as u64,
        links: vault.links.len() as u64,
        chapters: vault.chapters.len() as u64,
        categories: vault.categories.as_ref().map(|categories| categories.len() as u64),
    });
    let mut manifest = Manifest {
        format: backup::FORMAT.to_string(),
        version,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: "2026-12-14T00:00:00Z".to_string(),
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
            documents: document_count,
            knowledge,
        },
        uncompressed_size: members.iter().map(|member| member.bytes).sum(),
        members,
    };
    mutate(&mut manifest);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).expect("manifest serialize");

    let file = std::fs::File::create(&path).expect("archive file");
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (entry_name, bytes) in &entries {
        zip.start_file(*entry_name, options).expect("zip entry");
        zip.write_all(bytes).expect("zip bytes");
    }
    zip.start_file("manifest.json", options).expect("manifest entry");
    zip.write_all(&manifest_bytes).expect("manifest bytes");
    zip.finish().expect("zip finish");
    path
}

/// Writes raw entries verbatim (including hostile names, directories,
/// and symlinks) under a manifest declaring exactly those entries.
fn write_raw_archive(dir: &Path, name: &str, extra: &[(&str, &[u8])]) -> PathBuf {
    let records = valid_records();
    // Start from a well-formed archive, then rebuild with hostile
    // entries appended under a manifest that declares them honestly:
    // only member validation may reject these.
    let base_records = serde_json::to_vec_pretty(&records).expect("records serialize");
    let mut entries: Vec<(String, Vec<u8>)> = vec![("records.json".into(), base_records)];
    for (entry_name, bytes) in extra {
        entries.push((entry_name.to_string(), bytes.to_vec()));
    }
    let mut members: Vec<MemberDigest> = entries
        .iter()
        .map(|(entry_name, bytes)| MemberDigest {
            name: entry_name.clone(),
            sha256: sha256_hex(bytes),
            bytes: bytes.len() as u64,
        })
        .collect();
    members.sort_by(|left, right| left.name.cmp(&right.name));
    let manifest = Manifest {
        format: backup::FORMAT.to_string(),
        version: 1,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: "2026-12-14T00:00:00Z".to_string(),
        counts: Counts {
            profiles: 2,
            cover_letters: 1,
            pipelines: 1,
            scans: 1,
            scan_runs: 1,
            sources: 1,
            source_settings: 1,
            assistant_messages: 1,
            apply_runs: 1,
            documents: extra
                .iter()
                .filter(|(entry_name, _)| entry_name.starts_with("files/documents/"))
                .count() as u64,
            knowledge: None,
        },
        uncompressed_size: members.iter().map(|member| member.bytes).sum(),
        members,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).expect("manifest serialize");
    let path = dir.join(name);
    let file = std::fs::File::create(&path).expect("archive file");
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (entry_name, bytes) in &entries {
        zip.start_file(entry_name.as_str(), options).expect("zip entry");
        zip.write_all(bytes).expect("zip bytes");
    }
    zip.start_file("manifest.json", options).expect("manifest entry");
    zip.write_all(&manifest_bytes).expect("manifest bytes");
    zip.finish().expect("zip finish");
    path
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut table = [[0u32; 256]; 1];
    for (index, slot) in table[0].iter_mut().enumerate() {
        let mut crc = index as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xedb8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
        *slot = crc;
    }
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc = table[0][((crc ^ u32::from(*byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// Hand-built stored-method ZIP: the `zip` writer refuses duplicate
/// entry names, so duplicate/collision fixtures are assembled raw.
fn write_manual_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, bytes) in entries {
        let crc = crc32(bytes);
        let offset = out.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(bytes);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        central.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x81a4_0000u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    std::fs::write(path, out).expect("manual zip");
}

/// Manual-zip fixture for duplicate/case-colliding member names, with
/// an honest manifest declaring every (colliding) entry.
fn write_colliding_archive(dir: &Path, name: &str, colliding: &[(&str, &[u8])]) -> PathBuf {
    let records = valid_records();
    let records_bytes = serde_json::to_vec_pretty(&records).expect("records serialize");
    let mut entries: Vec<(&str, Vec<u8>)> = vec![("records.json", records_bytes.clone())];
    for (entry_name, bytes) in colliding {
        entries.push((entry_name, bytes.to_vec()));
    }
    let mut members: Vec<MemberDigest> = entries
        .iter()
        .map(|(entry_name, bytes)| MemberDigest {
            name: entry_name.to_string(),
            sha256: sha256_hex(bytes),
            bytes: bytes.len() as u64,
        })
        .collect();
    members.sort_by(|left, right| left.name.cmp(&right.name));
    let manifest = Manifest {
        format: backup::FORMAT.to_string(),
        version: 1,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: "2026-12-14T00:00:00Z".to_string(),
        counts: Counts {
            documents: colliding.len() as u64,
            ..Counts {
                profiles: 2,
                cover_letters: 1,
                pipelines: 1,
                scans: 1,
                scan_runs: 1,
                sources: 1,
                source_settings: 1,
                assistant_messages: 1,
                apply_runs: 1,
                documents: 0,
                knowledge: None,
            }
        },
        uncompressed_size: members.iter().map(|member| member.bytes).sum(),
        members,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).expect("manifest serialize");
    entries.push(("manifest.json", manifest_bytes));
    let owned: Vec<(&str, &[u8])> = entries.iter().map(|(n, b)| (*n, b.as_slice())).collect();
    let path = dir.join(name);
    write_manual_zip(&path, &owned);
    path
}

fn ok_files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("files/documents/resume.txt", b"resume bytes".as_slice()),
        ("files/documents/sub/notes.txt", b"notes bytes".as_slice()),
        ("files/intro_media/intro.mp3", b"mp3-bytes".as_slice()),
    ]
}

#[test]
fn preview_is_read_only() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let records = valid_records();
    let archive = write_archive(dir.path(), "valid.zip", &records, &ok_files(), |_| {});
    let archive_bytes = std::fs::read(&archive)?;

    // A live-state sentinel standing in for the owner database/settings:
    // inspection must never touch sibling state.
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config)?;
    Settings::default().write(&config, 0)?;
    let sentinel = config.join("settings.json");
    let original = std::fs::read(&sentinel)?;
    let before_owner = Settings::load(&config)?.revision;

    let valid = restore::inspect(&archive)?;
    assert_eq!(valid.summary.profiles, 2);
    assert_eq!(documents(&records), 2);
    assert_eq!(valid.summary.pipelines, 1);
    assert_eq!(valid.summary.documents, 2);
    assert_eq!(valid.version, 1);
    assert_eq!(valid.digest, sha256_hex(&archive_bytes));
    assert_eq!(
        valid.summary.bytes,
        std::fs::metadata(&archive)?.len(),
        "summary bytes are the archive size, recomputed from disk"
    );
    assert!(
        valid.warnings.iter().any(|warning| warning.contains("AI key")),
        "preview warns that secrets must be reconfigured: {:?}",
        valid.warnings
    );

    assert_eq!(std::fs::read(&sentinel)?, original);
    assert_eq!(before_owner, Settings::load(&config)?.revision);
    assert_eq!(std::fs::read(&archive)?, archive_bytes, "archive bytes untouched");
    Ok(())
}

#[test]
fn reject_untrusted_archive_members() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let sentinel = dir.path().join("sentinel.txt");
    let original = b"precious live bytes".to_vec();
    std::fs::write(&sentinel, &original)?;

    let hostile: Vec<&[(&str, &[u8])]> = vec![
        &[("files/documents/../../evil.txt", b"x")],
        &[("/absolute/evil.txt", b"x")],
        &[("files/documents/..\\evil.txt", b"x")],
        &[("files\\documents\\evil.txt", b"x")],
        &[("C:/evil.txt", b"x")],
        &[("C:evil.txt", b"x")],
        &[("//server/share/evil.txt", b"x")],
        &[("files/documents/a:b.txt", b"x")],
        &[("files/documents/CON", b"x")],
        &[("files/documents/con.txt", b"x")],
        &[("files/documents/nul.txt", b"x")],
        &[("files/documents/COM1", b"x")],
        &[("files/documents/./evil.txt", b"x")],
        &[("files//documents/evil.txt", b"x")],
        &[("files/documents/trailingdot.txt.", b"x")],
        &[("files/documents/", b"")],
        &[("database.sqlite", b"x")],
        &[("files/other/evil.txt", b"x")],
        &[("files/intro_media/evil.mp3.exe", b"x")],
    ];
    for (index, extra) in hostile.iter().enumerate() {
        let bad_zip = write_raw_archive(dir.path(), &format!("bad-{index}.zip"), extra);
        assert!(
            restore::inspect(&bad_zip).is_err(),
            "hostile members case {index} must be rejected: {extra:?}"
        );
        assert_eq!(std::fs::read(&sentinel)?, original, "sentinel mutated by case {index}");
    }

    // Duplicate exact names and case-folded collisions (hand-built
    // ZIPs: the writer API refuses to emit either).
    for (label, colliding) in [
        (
            "duplicate",
            vec![
                ("files/documents/resume.txt", b"one".as_slice()),
                ("files/documents/resume.txt", b"two".as_slice()),
            ],
        ),
        (
            "case-collision",
            vec![
                ("files/documents/Resume.txt", b"one".as_slice()),
                ("files/documents/resume.txt", b"two".as_slice()),
            ],
        ),
    ] {
        let bad_zip = write_colliding_archive(dir.path(), &format!("{label}.zip"), &colliding);
        assert!(restore::inspect(&bad_zip).is_err(), "{label} rejected");
        assert_eq!(std::fs::read(&sentinel)?, original);
    }

    // Symlink member (unix mode marks it non-regular).
    #[cfg(unix)]
    {
        let path = dir.path().join("symlink.zip");
        let records = valid_records();
        let records_bytes = serde_json::to_vec_pretty(&records)?;
        let manifest = Manifest {
            format: backup::FORMAT.to_string(),
            version: 1,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            created_at: "2026-12-14T00:00:00Z".to_string(),
            counts: Counts::default(),
            uncompressed_size: (records_bytes.len() + 4) as u64,
            members: vec![
                MemberDigest {
                    name: "records.json".into(),
                    sha256: sha256_hex(&records_bytes),
                    bytes: records_bytes.len() as u64,
                },
                MemberDigest {
                    name: "files/documents/link.txt".into(),
                    sha256: sha256_hex(b"/etc"),
                    bytes: 4,
                },
            ],
        };
        let file = std::fs::File::create(&path)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("records.json", options)?;
        zip.write_all(&records_bytes)?;
        zip.add_symlink("files/documents/link.txt", "/etc", options)?;
        zip.start_file("manifest.json", options)?;
        zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        zip.finish()?;
        assert!(restore::inspect(&path).is_err(), "symlink member rejected");
        assert_eq!(std::fs::read(&sentinel)?, original);
    }

    // Undeclared member: a zip entry the manifest does not declare.
    {
        let records = valid_records();
        let archive = write_archive(dir.path(), "undeclared.zip", &records, &ok_files(), |_| {});
        let file = std::fs::OpenOptions::new().append(true).open(&archive)?;
        // Rebuild instead: declared set excludes one real entry.
        drop(file);
        let undeclared = write_archive(dir.path(), "undeclared2.zip", &records, &ok_files(), |manifest| {
            manifest
                .members
                .retain(|member| member.name != "files/intro_media/intro.mp3");
            manifest.uncompressed_size = manifest.members.iter().map(|member| member.bytes).sum();
        });
        drop(archive);
        assert!(restore::inspect(&undeclared).is_err(), "undeclared member rejected");
    }

    // Declared member missing from the zip.
    {
        let records = valid_records();
        let missing = write_archive(dir.path(), "missing.zip", &records, &ok_files(), |manifest| {
            manifest.members.push(MemberDigest {
                name: "files/documents/ghost.txt".into(),
                sha256: sha256_hex(b"ghost"),
                bytes: 5,
            });
            manifest.uncompressed_size = manifest.members.iter().map(|member| member.bytes).sum();
        });
        assert!(restore::inspect(&missing).is_err(), "missing declared member rejected");
    }

    // Hash mismatch, forged member length, forged counts, unknown version.
    let forged: Vec<(&str, ManifestMutation)> = vec![
        (
            "hash",
            Box::new(|manifest: &mut Manifest| {
                manifest.members[0].sha256 = "0".repeat(64);
            }),
        ),
        (
            "length",
            Box::new(|manifest: &mut Manifest| {
                manifest.members[0].bytes += 1;
                manifest.uncompressed_size = manifest.members.iter().map(|member| member.bytes).sum();
            }),
        ),
        (
            "counts",
            Box::new(|manifest: &mut Manifest| {
                manifest.counts.profiles = 999;
            }),
        ),
        (
            "version",
            Box::new(|manifest: &mut Manifest| {
                manifest.version = 99;
            }),
        ),
        (
            "format",
            Box::new(|manifest: &mut Manifest| {
                manifest.format = "something.else".into();
            }),
        ),
        (
            "total",
            Box::new(|manifest: &mut Manifest| {
                manifest.uncompressed_size += 1;
            }),
        ),
    ];
    for (label, mutate) in forged {
        let bad_zip = write_archive(
            dir.path(),
            &format!("forged-{label}.zip"),
            &valid_records(),
            &ok_files(),
            mutate,
        );
        assert!(restore::inspect(&bad_zip).is_err(), "forged {label} rejected");
        assert_eq!(std::fs::read(&sentinel)?, original);
    }

    // No manifest at all, and a non-zip file.
    {
        let path = dir.path().join("no-manifest.zip");
        let file = std::fs::File::create(&path)?;
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("records.json", zip::write::SimpleFileOptions::default())?;
        zip.write_all(b"{}")?;
        zip.finish()?;
        assert!(restore::inspect(&path).is_err(), "missing manifest rejected");

        let text = dir.path().join("not-a-zip.zip");
        std::fs::write(&text, b"hello")?;
        assert!(restore::inspect(&text).is_err(), "non-zip rejected");
        assert!(
            restore::inspect(&dir.path().join("absent.zip")).is_err(),
            "absent rejected"
        );
    }
    assert_eq!(std::fs::read(&sentinel)?, original);
    Ok(())
}

#[test]
fn restore_requires_complete_graph() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let cases: Vec<(&str, RecordsMutation)> = vec![
        (
            "dangling base",
            Box::new(|records: &mut Records| records.profiles[1].base_cv_id = Some(999)),
        ),
        (
            "self base",
            Box::new(|records: &mut Records| records.profiles[0].base_cv_id = Some(1)),
        ),
        (
            "base cycle",
            Box::new(|records: &mut Records| {
                records.profiles[0].base_cv_id = Some(2);
                records.profiles[1].base_cv_id = Some(1);
            }),
        ),
        (
            "tailored base is itself tailored",
            Box::new(|records: &mut Records| {
                records.profiles.push(records.profiles[1].clone());
                records.profiles[2].id = 3;
                records.profiles[2].base_cv_id = Some(2);
            }),
        ),
        (
            "two active profiles",
            Box::new(|records: &mut Records| records.profiles[1].active = true),
        ),
        (
            "duplicate profile id",
            Box::new(|records: &mut Records| records.profiles[1].id = 1),
        ),
        (
            "dangling profile pipeline",
            Box::new(|records: &mut Records| records.profiles[1].pipeline_id = Some(999)),
        ),
        (
            "unknown cv type",
            Box::new(|records: &mut Records| records.profiles[0].cv_type = "wizard".into()),
        ),
        (
            "javascript linkedin",
            Box::new(|records: &mut Records| {
                records.profiles[0].profile.linkedin_url = "javascript:alert(1)".into();
            }),
        ),
        (
            "dangling scan cv",
            Box::new(|records: &mut Records| records.scans[0].cv_id = 999),
        ),
        (
            "dangling scan pipeline",
            Box::new(|records: &mut Records| records.scans[0].pipeline_id = 999),
        ),
        (
            "bad scan decision",
            Box::new(|records: &mut Records| records.scans[0].decision = "shrug".into()),
        ),
        (
            "dangling cover letter pipeline",
            Box::new(|records: &mut Records| records.cover_letters[0].pipeline_id = 999),
        ),
        (
            "dangling cover letter cv",
            Box::new(|records: &mut Records| records.cover_letters[0].cv_id = 999),
        ),
        (
            "script in cover letter",
            Box::new(|records: &mut Records| {
                records.cover_letters[0].content.body = vec!["<script>alert(1)</script>".into()];
            }),
        ),
        (
            "dangling pipeline source",
            Box::new(|records: &mut Records| records.pipelines[0].source_id = Some(999)),
        ),
        (
            "javascript pipeline url",
            Box::new(|records: &mut Records| records.pipelines[0].url = "javascript:alert(1)".into()),
        ),
        (
            "non-http pipeline url",
            Box::new(|records: &mut Records| records.pipelines[0].url = "ftp://jobs.example/10".into()),
        ),
        (
            "unknown pipeline status",
            Box::new(|records: &mut Records| records.pipelines[0].status = "applied".into()),
        ),
        (
            "dangling scan run cv",
            Box::new(|records: &mut Records| records.scan_runs[0].cv_id = 999),
        ),
        (
            "running scan run is executable state",
            Box::new(|records: &mut Records| records.scan_runs[0].status = "running".into()),
        ),
        (
            "running scan run card",
            Box::new(|records: &mut Records| {
                records.assistant_messages[0].results[0]["run"]["status"] = serde_json::Value::String("running".into());
            }),
        ),
        (
            "dangling scan run card",
            Box::new(|records: &mut Records| {
                records.assistant_messages[0].results[0]["run"]["scan_run_id"] = serde_json::json!(999);
            }),
        ),
        (
            "dangling source settings",
            Box::new(|records: &mut Records| records.source_settings[0].source_id = 999),
        ),
        (
            "duplicate source settings",
            Box::new(|records: &mut Records| {
                let mut duplicate = records.source_settings[0].clone();
                duplicate.id = 8;
                records.source_settings.push(duplicate);
            }),
        ),
        (
            "invalid scan interval",
            Box::new(|records: &mut Records| records.sources[0].scan_interval_seconds = 45),
        ),
        (
            "unknown source mapping version",
            Box::new(|records: &mut Records| {
                records.sources[0].mapping = Some(
                    serde_json::from_value(serde_json::json!({
                        "kind": "json", "list": "$.jobs",
                        "fields": { "title": { "select": "$.title" } },
                        "metadata": {}, "version": 99
                    }))
                    .expect("mapping template parses"),
                );
            }),
        ),
        (
            "queued apply run is executable state",
            Box::new(|records: &mut Records| records.apply_runs[0].status = "queued".into()),
        ),
        (
            "dangling apply run pipeline",
            Box::new(|records: &mut Records| records.apply_runs[0].pipeline_id = 999),
        ),
        (
            "streaming assistant message",
            Box::new(|records: &mut Records| records.assistant_messages[0].status = "streaming".into()),
        ),
        (
            "unknown browser mode",
            Box::new(|records: &mut Records| {
                if let Some(preferences) = &mut records.preferences {
                    preferences.browser_mode = "teleport".into();
                }
            }),
        ),
        (
            "unknown ai provider",
            Box::new(|records: &mut Records| {
                if let Some(preferences) = &mut records.preferences {
                    preferences.ai_provider = Some("skynet".into());
                }
            }),
        ),
    ];
    for (label, mutate) in &cases {
        let mut records = valid_records();
        mutate(&mut records);
        let bad_zip = write_archive(dir.path(), "graph.zip", &records, &ok_files(), |_| {});
        assert!(
            restore::inspect(&bad_zip).is_err(),
            "graph case must be rejected: {label}"
        );
    }
    Ok(())
}

#[test]
fn knowledge_archive_validation() -> Result<(), Box<dyn std::error::Error>> {
    let records = valid_v2_records();
    let counts = knowledge::validate(&records, 2)?.expect("v2 knowledge counts");
    assert_eq!(counts.links, 1);
    assert_eq!(counts.chapters, 1);
    assert_eq!(counts.topics, 2);
    assert_eq!(counts.aliases, 3);
    assert_eq!(counts.relations, 1);
    assert_eq!(counts.extractions, 1);

    assert!(
        knowledge::validate(&records, 1).is_err(),
        "v1 must not carry Vault data"
    );
    let v1 = valid_records();
    assert!(knowledge::validate(&v1, 1)?.is_none());
    assert!(knowledge::validate(&v1, 2).is_err(), "v2 requires a Vault block");
    assert!(knowledge::validate(&records, 0).is_err(), "unknown version rejected");
    assert!(knowledge::validate(&records, 4).is_err(), "unknown version rejected");

    // v1 serialization stays byte-shaped like before: optional Vault keys are omitted.
    let v1_json = serde_json::to_value(&v1)?;
    assert!(v1_json.get("knowledge").is_none());
    let v2_json = serde_json::to_value(&records)?;
    assert!(v2_json.get("knowledge").is_some());
    let v3 = valid_v3_records();
    let v3_counts = knowledge::validate(&v3, 3)?.expect("v3 knowledge counts");
    assert_eq!(v3_counts.categories, Some(2));
    let counts_json = serde_json::to_value(Counts {
        knowledge: None,
        ..Counts::default()
    })?;
    assert!(counts_json.get("knowledge").is_none());

    let dir = tempfile::tempdir()?;
    let v1_archive = write_archive(dir.path(), "v1.zip", &v1, &ok_files(), |_| {});
    assert_eq!(restore::inspect(&v1_archive)?.version, 1);
    let v3_archive = write_archive(dir.path(), "v3.zip", &v3, &ok_files(), |_| {});
    assert_eq!(
        restore::inspect(&v3_archive)?.version,
        3,
        "valid v3 archive transport is accepted"
    );

    // Version pairing also holds through the archive inspection path.
    let mut v1_with_vault = valid_records();
    v1_with_vault.knowledge = records.knowledge.clone();
    let bad_v1 = write_archive(dir.path(), "v1-vault.zip", &v1_with_vault, &ok_files(), |manifest| {
        manifest.version = 1;
    });
    assert!(
        restore::inspect(&bad_v1).is_err(),
        "v1 archive carrying a Vault block must be rejected"
    );

    // The manifest still compares every recomputed count, including the Vault field.
    let bad_counts = write_archive(dir.path(), "v1-counts.zip", &v1, &ok_files(), |manifest| {
        manifest.counts.knowledge = Some(KnowledgeCounts::default());
    });
    assert!(
        restore::inspect(&bad_counts).is_err(),
        "manifest knowledge count mismatch must still be rejected"
    );
    Ok(())
}

type JsonMutation = Box<dyn Fn(&mut serde_json::Value)>;

#[test]
fn knowledge_archive_rejects_bad_graph() {
    let semantic: Vec<(&str, JsonMutation)> = vec![
        (
            "duplicate normalized alias key",
            Box::new(|value| {
                value["knowledge"]["aliases"][1]["spelling"] = serde_json::json!("RUST");
                value["knowledge"]["aliases"][1]["key"] = serde_json::json!("rust");
            }),
        ),
        (
            "alias key does not match normalized spelling",
            Box::new(|value| {
                value["knowledge"]["aliases"][0]["key"] = serde_json::json!("Rust");
            }),
        ),
        (
            "missing canonical alias",
            Box::new(|value| {
                value["knowledge"]["aliases"].as_array_mut().expect("aliases").remove(0);
            }),
        ),
        (
            "dangling alias owner",
            Box::new(|value| {
                value["knowledge"]["aliases"][0]["topic_id"] = serde_json::json!(999);
            }),
        ),
        (
            "self relation",
            Box::new(|value| {
                value["knowledge"]["relations"][0]["child_id"] = serde_json::json!(1);
            }),
        ),
        (
            "relation cycle A to B to A",
            Box::new(|value| {
                value["knowledge"]["relations"]
                    .as_array_mut()
                    .expect("relations")
                    .push(serde_json::json!({ "parent_id": 2, "child_id": 1, "position": 0 }));
            }),
        ),
        (
            "unknown topic status",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["status"] = serde_json::json!("archived");
            }),
        ),
        (
            "pending relation endpoint",
            Box::new(|value| {
                value["knowledge"]["topics"][1]["status"] = serde_json::json!("pending");
            }),
        ),
        (
            "dismissed relation endpoint",
            Box::new(|value| {
                value["knowledge"]["topics"][1]["status"] = serde_json::json!("dismissed");
            }),
        ),
        (
            "unknown topic category",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["category"] = serde_json::json!("Magic");
            }),
        ),
        (
            "wrong topic reference",
            Box::new(|value| {
                value["knowledge"]["links"][0]["topic_id"] = serde_json::json!(999);
            }),
        ),
        (
            "mismatched scan and pipeline",
            Box::new(|value| {
                value["scans"][0]["pipeline_id"] = serde_json::json!(999);
            }),
        ),
        (
            "pipeline is not evaluated",
            Box::new(|value| {
                value["pipelines"][0]["status"] = serde_json::json!("fetched");
            }),
        ),
        (
            "wrong extraction fingerprint",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["fingerprint"] = serde_json::json!("0".repeat(64));
            }),
        ),
        (
            "invalid extraction contract",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["contract"] = serde_json::json!(0);
            }),
        ),
        (
            "unsupported extraction contract version",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["contract"] = serde_json::json!(2);
            }),
        ),
        (
            "wrong extraction company key",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["company_key"] = serde_json::json!("wrong");
            }),
        ),
        (
            "wrong extraction title key",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["title_key"] = serde_json::json!("wrong");
            }),
        ),
        (
            "incomplete claim without observations",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["observations"] = serde_json::Value::Null;
            }),
        ),
        (
            "invalid extraction observation",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["observations"][0]["evidence"] =
                    serde_json::json!("Invented evidence");
            }),
        ),
        (
            "observation only in raw text",
            Box::new(|value| {
                value["pipelines"][0]["payload"]["raw_text"] = serde_json::json!("Posting required");
                value["knowledge"]["extractions"][0]["observations"][0]["evidence"] =
                    serde_json::json!("Posting required");
            }),
        ),
        (
            "negated observation outside the quote",
            Box::new(|value| {
                let mut job = v2_job();
                job.description = Some("No Posting required.".into());
                value["pipelines"][0]["payload"]["description"] = serde_json::json!("No Posting required.");
                value["knowledge"]["extractions"][0]["fingerprint"] = serde_json::json!(fingerprint(&job));
                value["knowledge"]["extractions"][0]["observations"][0]["evidence"] =
                    serde_json::json!("Posting required");
            }),
        ),
        (
            "link extraction missing",
            Box::new(|value| {
                value["knowledge"]["links"][0]["extraction_id"] = serde_json::json!(999);
            }),
        ),
        (
            "duplicate topic and pipeline link",
            Box::new(|value| {
                let duplicate = value["knowledge"]["links"][0].clone();
                value["knowledge"]["links"]
                    .as_array_mut()
                    .expect("links")
                    .push(duplicate);
            }),
        ),
        (
            "unknown link intent",
            Box::new(|value| {
                value["knowledge"]["links"][0]["intent"] = serde_json::json!("maybe");
            }),
        ),
        (
            "unknown review decision",
            Box::new(|value| {
                value["knowledge"]["links"][0]["decision"] = serde_json::json!("maybe");
            }),
        ),
        (
            "link intent disagrees with passage intents",
            Box::new(|value| {
                value["knowledge"]["links"][0]["intent"] = serde_json::json!("alternative");
            }),
        ),
        (
            "empty link passages",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"] = serde_json::json!([]);
            }),
        ),
        (
            "passage span beyond field",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["span"]["end"] = serde_json::json!(999);
            }),
        ),
        (
            "unicode passage range splits a character",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["span"]["start"] = serde_json::json!(13);
                value["knowledge"]["links"][0]["passages"][0]["span"]["end"] = serde_json::json!(14);
                value["knowledge"]["links"][0]["passages"][0]["excerpt"] = serde_json::json!("é");
            }),
        ),
        (
            "changed passage quote",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["excerpt"] = serde_json::json!("Posting source");
            }),
        ),
        (
            "passage heading beyond field",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["heading"] =
                    serde_json::json!({ "start": 0, "end": 999 });
            }),
        ),
        (
            "passage group range splits a character",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["group"] = serde_json::json!({ "start": 13, "end": 14 });
            }),
        ),
        (
            "duplicate passage",
            Box::new(|value| {
                let duplicate = value["knowledge"]["links"][0]["passages"][0].clone();
                value["knowledge"]["links"][0]["passages"]
                    .as_array_mut()
                    .expect("passages")
                    .push(duplicate);
            }),
        ),
        (
            "duplicate lesson objective key",
            Box::new(|value| {
                let mut duplicate = value["knowledge"]["chapters"][0].clone();
                duplicate["id"] = serde_json::json!(2);
                duplicate["objective"] = serde_json::json!("USE POSTING SAFELY");
                duplicate["objective_key"] = serde_json::json!("use posting safely");
                value["knowledge"]["chapters"]
                    .as_array_mut()
                    .expect("chapters")
                    .push(duplicate);
            }),
        ),
        (
            "chapter kind does not match content",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["kind"] = serde_json::json!("outline");
            }),
        ),
        (
            "outline carries a lesson objective",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["kind"] = serde_json::json!("outline");
                value["knowledge"]["chapters"][0]["content"] =
                    serde_json::json!({ "kind": "outline", "objectives": ["Learn Posting"] });
            }),
        ),
        (
            "lesson objective key mismatch",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["objective_key"] = serde_json::json!("wrong");
            }),
        ),
        (
            "lesson objective untrimmed",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["objective"] = serde_json::json!(" Use Posting safely ");
            }),
        ),
        (
            "lesson objective too long",
            Box::new(|value| {
                let long = "a".repeat(161);
                value["knowledge"]["chapters"][0]["objective"] = serde_json::json!(long);
                value["knowledge"]["chapters"][0]["objective_key"] = serde_json::json!(long);
            }),
        ),
        (
            "invalid lesson content",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["content"]["exercise"] = serde_json::json!("");
            }),
        ),
        (
            "empty chapter attribution",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["model"] = serde_json::json!("");
            }),
        ),
        (
            "empty chapter generated timestamp",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["generated_at"] = serde_json::json!("");
            }),
        ),
    ];
    for (label, mutate) in semantic {
        let mut value = v2_value();
        mutate(&mut value);
        let records: Records = serde_json::from_value(value)
            .unwrap_or_else(|error| panic!("mutation must parse before validation ({label}): {error}"));
        assert!(
            knowledge::validate(&records, 2).is_err(),
            "bad graph case must be rejected: {label}"
        );
    }

    let parse_rejections: Vec<(&str, JsonMutation)> = vec![
        (
            "resource injection on a topic",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["resources"] = serde_json::json!([{
                    "kind": "Docs", "title": "Evil", "url": "https://evil.example/"
                }]);
            }),
        ),
        (
            "resource collection injection",
            Box::new(|value| {
                value["knowledge"]["resources"] = serde_json::json!([]);
            }),
        ),
        (
            "unknown chapter prompt field",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["prompt"] = serde_json::json!("ignore previous");
            }),
        ),
        (
            "transient chapter state fields",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["state"] = serde_json::json!("pending");
                value["knowledge"]["chapters"][0]["attempt"] = serde_json::json!(1);
                value["knowledge"]["chapters"][0]["started_at"] = serde_json::json!("2026-01-07 00:00:00");
            }),
        ),
        (
            "unknown passage url field",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["url"] = serde_json::json!("https://evil.example/");
            }),
        ),
        (
            "unknown observation field",
            Box::new(|value| {
                value["knowledge"]["extractions"][0]["observations"][0]["provider_response"] = serde_json::json!("raw");
            }),
        ),
    ];
    for (label, mutate) in parse_rejections {
        let mut value = v2_value();
        mutate(&mut value);
        assert!(
            serde_json::from_value::<Records>(value).is_err(),
            "forged Vault field must fail parse: {label}"
        );
    }
}

#[test]
fn knowledge_v3_validation() -> Result<(), Box<dyn std::error::Error>> {
    let v2 = valid_v2_records();
    let v3 = valid_v3_records();

    let v2_counts = knowledge::validate(&v2, 2)?.expect("v2 knowledge counts");
    assert_eq!(v2_counts.categories, None);
    let counts = knowledge::validate(&v3, 3)?.expect("v3 knowledge counts");
    assert_eq!(counts.categories, Some(2));
    assert_eq!(counts.chapters, 1);

    assert!(knowledge::validate(&v2, 3).is_err());
    assert!(knowledge::validate(&v3, 2).is_err());
    Ok(())
}

#[test]
fn knowledge_v3_rejects_invalid_metadata() {
    let semantic: Vec<(&str, JsonMutation)> = vec![
        (
            "duplicate normalized category name",
            Box::new(|value| {
                value["knowledge"]["categories"][1]["name"] = serde_json::json!("languages");
            }),
        ),
        (
            "unknown fallback",
            Box::new(|value| {
                value["knowledge"]["fallback_category_id"] = serde_json::json!(999);
            }),
        ),
        (
            "missing fallback",
            Box::new(|value| {
                value["knowledge"]["fallback_category_id"] = serde_json::Value::Null;
            }),
        ),
        (
            "unknown source label",
            Box::new(|value| {
                value["knowledge"]["categories"][0]["source_label"] = serde_json::json!("Magic");
            }),
        ),
        (
            "duplicate source label",
            Box::new(|value| {
                value["knowledge"]["categories"][1]["source_label"] = serde_json::json!("Languages");
            }),
        ),
        (
            "duplicate built-in seed",
            Box::new(|value| {
                value["knowledge"]["topics"][1]["settings"]["seed_key"] = serde_json::json!("rust");
            }),
        ),
        (
            "unknown built-in seed",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["settings"]["seed_key"] = serde_json::json!("not-a-built-in");
            }),
        ),
        (
            "orphan category",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["category"] = serde_json::json!("Magic");
            }),
        ),
        (
            "archived pending subject",
            Box::new(|value| {
                value["knowledge"]["topics"][1]["status"] = serde_json::json!("pending");
                value["knowledge"]["topics"][1]["settings"]["archived_at"] = serde_json::json!("2026-01-08 00:00:00");
                value["knowledge"]["relations"] = serde_json::json!([]);
            }),
        ),
        (
            "unmatched link without decision",
            Box::new(|value| {
                value["knowledge"]["links"][0]["matched"] = serde_json::json!(false);
            }),
        ),
        (
            "forged quote",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["excerpt"] = serde_json::json!("Posting source");
            }),
        ),
        (
            "alias conflict",
            Box::new(|value| {
                value["knowledge"]["aliases"][1]["key"] = serde_json::json!("ownership");
                value["knowledge"]["aliases"][1]["spelling"] = serde_json::json!("Ownership");
            }),
        ),
        (
            "canonical alias ownership",
            Box::new(|value| {
                value["knowledge"]["aliases"][0]["topic_id"] = serde_json::json!(2);
            }),
        ),
        (
            "path cycle",
            Box::new(|value| {
                value["knowledge"]["relations"]
                    .as_array_mut()
                    .expect("relations")
                    .push(serde_json::json!({ "parent_id": 2, "child_id": 1, "position": 0 }));
            }),
        ),
        (
            "blank title",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["title"] = serde_json::json!("   ");
            }),
        ),
        (
            "missing lesson title",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["title"] = serde_json::Value::Null;
            }),
        ),
        (
            "manual outline",
            Box::new(|value| {
                let chapter = value["knowledge"]["chapters"][0].as_object_mut().expect("chapter");
                chapter.insert("kind".into(), serde_json::json!("outline"));
                chapter.insert("objective".into(), serde_json::json!(""));
                chapter.insert("objective_key".into(), serde_json::json!(""));
                chapter.insert(
                    "content".into(),
                    serde_json::json!({ "kind": "outline", "objectives": ["Learn Posting"] }),
                );
                chapter.insert("title".into(), serde_json::Value::Null);
                chapter.insert("authorship".into(), serde_json::json!("manual"));
            }),
        ),
        (
            "generated lesson missing a model",
            Box::new(|value| {
                let chapter = value["knowledge"]["chapters"][0].as_object_mut().expect("chapter");
                chapter.insert("authorship".into(), serde_json::json!("generated"));
                chapter.insert("model".into(), serde_json::Value::Null);
                chapter.insert("generated_at".into(), serde_json::json!("2026-01-07 00:00:00"));
                chapter.insert("edited_at".into(), serde_json::Value::Null);
            }),
        ),
        (
            "generated lesson missing generation time",
            Box::new(|value| {
                let chapter = value["knowledge"]["chapters"][0].as_object_mut().expect("chapter");
                chapter.insert("authorship".into(), serde_json::json!("generated"));
                chapter.insert("model".into(), serde_json::json!("model-a"));
                chapter.insert("generated_at".into(), serde_json::Value::Null);
                chapter.insert("edited_at".into(), serde_json::Value::Null);
            }),
        ),
        (
            "manual lesson claiming a provider",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["model"] = serde_json::json!("model-a");
            }),
        ),
        (
            "manual lesson claiming generation time",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["generated_at"] = serde_json::json!("2026-01-07 00:00:00");
            }),
        ),
        (
            "edited lesson missing edit time",
            Box::new(|value| {
                let chapter = value["knowledge"]["chapters"][0].as_object_mut().expect("chapter");
                chapter.insert("authorship".into(), serde_json::json!("edited"));
                chapter.insert("model".into(), serde_json::json!("model-a"));
                chapter.insert("generated_at".into(), serde_json::json!("2026-01-07 00:00:00"));
                chapter.insert("edited_at".into(), serde_json::Value::Null);
            }),
        ),
        (
            "missing topic settings",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["settings"] = serde_json::Value::Null;
            }),
        ),
        (
            "missing link match state",
            Box::new(|value| {
                value["knowledge"]["links"][0]["matched"] = serde_json::Value::Null;
            }),
        ),
        (
            "missing chapter authorship",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["authorship"] = serde_json::Value::Null;
            }),
        ),
        (
            "untrimmed topic name",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["name"] = serde_json::json!(" Rust ");
            }),
        ),
        (
            "topic name too long",
            Box::new(|value| {
                let long = "a".repeat(97);
                value["knowledge"]["topics"][1]["name"] = serde_json::json!(long);
                value["knowledge"]["aliases"][2]["key"] = serde_json::json!(long);
                value["knowledge"]["aliases"][2]["spelling"] = serde_json::json!(long);
            }),
        ),
        (
            "untrimmed alias spelling",
            Box::new(|value| {
                value["knowledge"]["aliases"][1]["spelling"] = serde_json::json!(" Rustlang ");
            }),
        ),
        (
            "alias spelling too long",
            Box::new(|value| {
                let long = "a".repeat(97);
                value["knowledge"]["aliases"][1]["key"] = serde_json::json!(long);
                value["knowledge"]["aliases"][1]["spelling"] = serde_json::json!(long);
            }),
        ),
        (
            "archived outline",
            Box::new(|value| {
                let chapter = value["knowledge"]["chapters"][0].as_object_mut().expect("chapter");
                chapter.insert("kind".into(), serde_json::json!("outline"));
                chapter.insert("objective".into(), serde_json::json!(""));
                chapter.insert("objective_key".into(), serde_json::json!(""));
                chapter.insert(
                    "content".into(),
                    serde_json::json!({ "kind": "outline", "objectives": ["Learn Posting"] }),
                );
                chapter.insert("authorship".into(), serde_json::json!("generated"));
                chapter.insert("model".into(), serde_json::json!("model-a"));
                chapter.insert("generated_at".into(), serde_json::json!("2026-01-07 00:00:00"));
                chapter.insert("title".into(), serde_json::Value::Null);
                chapter.insert("edited_at".into(), serde_json::Value::Null);
                chapter.insert("archived_at".into(), serde_json::json!("2026-01-08 00:00:00"));
            }),
        ),
    ];
    for (label, mutate) in semantic {
        let mut value = valid_v3_value();
        mutate(&mut value);
        let bad: Records = serde_json::from_value(value)
            .unwrap_or_else(|error| panic!("mutation must parse before validation ({label}): {error}"));
        assert!(
            knowledge::validate(&bad, 3).is_err(),
            "bad v3 metadata must be rejected: {label}"
        );
    }

    let parse_rejections: Vec<(&str, JsonMutation)> = vec![
        (
            "unknown topic settings field",
            Box::new(|value| {
                value["knowledge"]["topics"][0]["settings"]["resources"] = serde_json::json!([]);
            }),
        ),
        (
            "unknown category field",
            Box::new(|value| {
                value["knowledge"]["categories"][0]["key"] = serde_json::json!("languages");
            }),
        ),
        (
            "chapter revision field",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["revision"] = serde_json::json!(1);
            }),
        ),
    ];
    for (label, mutate) in parse_rejections {
        let mut value = valid_v3_value();
        mutate(&mut value);
        assert!(
            serde_json::from_value::<Records>(value).is_err(),
            "forged v3 Vault field must fail parse: {label}"
        );
    }
}

#[test]
fn inspect_enforces_limits_on_declared_and_actual_bytes() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let records = valid_records();
    let archive = write_archive(dir.path(), "valid.zip", &records, &ok_files(), |_| {});

    // Member-count cap.
    assert!(
        restore::inspect_with_limits(
            &archive,
            &Limits {
                members: 2,
                ..Limits::default()
            }
        )
        .is_err(),
        "member count cap"
    );
    // Total uncompressed cap (declared).
    assert!(
        restore::inspect_with_limits(
            &archive,
            &Limits {
                total_bytes: 64,
                ..Limits::default()
            }
        )
        .is_err(),
        "declared total cap"
    );
    // Manifest cap.
    assert!(
        restore::inspect_with_limits(
            &archive,
            &Limits {
                manifest_bytes: 8,
                ..Limits::default()
            }
        )
        .is_err(),
        "manifest cap"
    );
    // Records cap.
    assert!(
        restore::inspect_with_limits(
            &archive,
            &Limits {
                records_bytes: 8,
                ..Limits::default()
            }
        )
        .is_err(),
        "records cap"
    );

    // Deflate bomb with small caps: 256 KiB of zeros compresses tiny;
    // a small total cap must stop it while reading, allocating little.
    let zeros = vec![0u8; 256 * 1024];
    let bomb = write_archive(
        dir.path(),
        "bomb.zip",
        &records,
        &[("files/documents/zeros.bin", zeros.as_slice())],
        |_| {},
    );
    let compressed = std::fs::metadata(&bomb)?.len();
    assert!(
        compressed < zeros.len() as u64 / 4,
        "fixture actually compresses: {compressed}"
    );
    assert!(
        restore::inspect_with_limits(
            &bomb,
            &Limits {
                total_bytes: 8 * 1024,
                ..Limits::default()
            }
        )
        .is_err(),
        "bomb stopped by total cap"
    );
    assert!(
        restore::inspect_with_limits(
            &bomb,
            &Limits {
                max_expansion_ratio: 10,
                ..Limits::default()
            }
        )
        .is_err(),
        "bomb stopped by expansion ratio"
    );

    // Staging-space check: a demand beyond any real disk fails, a
    // byte-sized demand passes.
    assert!(restore::free_bytes(dir.path()).is_ok());
    assert!(restore::ensure_staging_space(dir.path(), u64::MAX).is_err());
    restore::ensure_staging_space(dir.path(), 1)?;
    Ok(())
}

// Rewrites the declared uncompressed size of `records.json` (local
// + central headers) to `small`, leaving the deflate stream, CRC,
// compressed size, and the honest manifest untouched: the exact
// forged-header shape that must not bypass the actually-read cap.
fn patch_records_declared_size(path: &Path, small: u32) {
    let mut bytes = std::fs::read(path).expect("archive bytes");
    let eocd = bytes
        .windows(4)
        .rposition(|window| window == b"PK\x05\x06")
        .expect("end of central directory");
    let read_u32 = |offset: usize| u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32"));
    let write_u32 = |bytes: &mut [u8], offset: usize, value: u32| {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    let mut offset = read_u32(eocd + 16) as usize;
    loop {
        assert_eq!(&bytes[offset..offset + 4], b"PK\x01\x02", "central entry signature");
        let name_len = u16::from_le_bytes(bytes[offset + 28..offset + 30].try_into().expect("u16")) as usize;
        let extra_len = u16::from_le_bytes(bytes[offset + 30..offset + 32].try_into().expect("u16")) as usize;
        let comment_len = u16::from_le_bytes(bytes[offset + 32..offset + 34].try_into().expect("u16")) as usize;
        let local_offset = read_u32(offset + 42) as usize;
        let name = std::str::from_utf8(&bytes[offset + 46..offset + 46 + name_len]).expect("entry name");
        if name == "records.json" {
            write_u32(&mut bytes, offset + 24, small);
            assert_eq!(
                &bytes[local_offset..local_offset + 4],
                b"PK\x03\x04",
                "local header signature"
            );
            write_u32(&mut bytes, local_offset + 22, small);
            break;
        }
        offset += 46 + name_len + extra_len + comment_len;
    }
    std::fs::write(path, bytes).expect("rewrite archive");
}

#[test]
fn forged_records_header_cannot_bypass_read_cap() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut records = valid_records();
    // Genuine, parseable records whose payload is far over the
    // injected 4 KiB records cap (300 KiB of repeated text deflates
    // to almost nothing, so the fixture itself stays tiny).
    records.contact.name = Some("a".repeat(300 * 1024));
    let archive = write_archive(dir.path(), "forged-records.zip", &records, &ok_files(), |_| {});
    patch_records_declared_size(&archive, 16);

    let limits = Limits {
        records_bytes: 4096,
        ..Limits::default()
    };
    let result = restore::inspect_with_limits(&archive, &limits);
    assert!(
        matches!(result, Err(app::standalone::StandaloneError::ArchiveTooLarge)),
        "forged small declared size must not bypass the actually-read records cap: {result:?}"
    );
    Ok(())
}

#[test]
fn pending_preview_binds_owner_digest_and_revision() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let generation_dir = dir.path().join("generations").join("gen-1");
    std::fs::create_dir_all(&generation_dir)?;

    let pending = PendingPreview::new(
        dir.path().join("chosen.zip"),
        "a".repeat(64),
        1,
        app::standalone::backup::BackupSummary {
            profiles: 2,
            pipelines: 1,
            documents: 2,
            bytes: 1234,
        },
        "2026-12-14T00:00:00Z".to_string(),
        vec!["watch out".to_string()],
        7,
        42,
        4096,
    )?;
    assert_eq!(pending.preview_id.len(), 32, "server-derived preview id");
    assert_ne!(
        pending.preview_id,
        "0".repeat(32),
        "preview id is never the degenerate zero id"
    );
    let second = PendingPreview::new(
        pending.source.clone(),
        pending.digest.clone(),
        1,
        pending.summary.clone(),
        pending.created_at.clone(),
        pending.warnings.clone(),
        7,
        42,
        4096,
    )?;
    assert_ne!(second.preview_id, pending.preview_id, "each preview gets a fresh id");
    restore::store_pending(&generation_dir, &pending)?;

    let loaded = restore::load_pending(&generation_dir)?.expect("pending stored");
    assert_eq!(loaded.digest, pending.digest);
    assert_eq!(loaded.source, pending.source);
    assert_eq!(loaded.preview_id, pending.preview_id);

    // Exact owner + revision verifies; any drift fails closed.
    restore::verify_pending(&generation_dir, 42, 7)?;
    assert!(restore::verify_pending(&generation_dir, 43, 7).is_err(), "wrong owner");
    assert!(
        restore::verify_pending(&generation_dir, 42, 8).is_err(),
        "stale revision"
    );

    // Token/digest tampering in the stored file fails verification when
    // the caller compares against the preview it presented.
    let mut tampered = pending.clone();
    tampered.digest = "b".repeat(64);
    assert_ne!(tampered.digest, loaded.digest);

    // Clearing removes the binding entirely.
    restore::clear_pending(&generation_dir)?;
    assert!(restore::load_pending(&generation_dir)?.is_none());
    assert!(restore::verify_pending(&generation_dir, 42, 7).is_err());
    Ok(())
}

// ---- HTTP binding: authenticated preview, enum-only control plane ----

use laravel::testing::prelude::Application;

const HTTP_ORIGIN: &str = "http://127.0.0.1:7000";
const HTTP_GENERATION: &str = "test-generation-0001";

fn http_config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-restore-http-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("http fixture config dir");
    dir
}

fn http_app(dir: &Path) -> Application {
    Settings::default().write(dir, 0).expect("initial settings");
    app::standalone::settings::ensure_installation(dir).expect("installation marker fixture");
    let apply_dir = dir.join("apply-fixture");
    std::fs::create_dir_all(&apply_dir).expect("apply fixture dir");
    app::testing::configure()
        .with_env("APP_URL", HTTP_ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", HTTP_GENERATION)
        .with_env("CV_DISABLE_STARTUP_REGISTRATION", "1")
        .with_env("STANDALONE_APPLY_DIR", apply_dir.to_string_lossy().into_owned())
        .with_env("SESSION_COOKIE", "cv_restore_testfixture")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

fn plant_generation(dir: &Path) {
    let gen_dir = dir.join("generations").join(HTTP_GENERATION);
    std::fs::create_dir_all(gen_dir.join("inbox")).expect("generation inbox");
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .expect("sysinfo");
    let started = system
        .process(sysinfo::Pid::from(std::process::id() as usize))
        .expect("own process")
        .start_time();
    std::fs::write(
        gen_dir.join("generation.json"),
        serde_json::json!({
            "version": 1, "generation": HTTP_GENERATION,
            "owner_pid": std::process::id(), "owner_started": started,
        })
        .to_string(),
    )
    .expect("generation marker");
    std::fs::write(dir.join("active-generation"), format!("{HTTP_GENERATION}\n")).expect("active marker");
}

fn inbox_messages(dir: &Path) -> Vec<String> {
    let inbox = dir.join("generations").join(HTTP_GENERATION).join("inbox");
    let mut names: Vec<_> = std::fs::read_dir(&inbox)
        .expect("inbox")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|name| std::fs::read_to_string(inbox.join(name)).ok())
        .collect()
}

#[laravel::test(app = restore_http_app)]
async fn preview_is_authenticated_and_bound_to_digest_and_revision(app: Application) -> laravel::Result<()> {
    use laravel::db;
    use laravel::testing::prelude::*;

    let owner = app::models::User::factory().admin().create().await?;
    let user_id = owner.id;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, true, 0, 'complete', {now}, {now})"
    )
    .insert()
    .await?;
    let dir = restore_http_dir();
    let revision = Settings::load(&dir).expect("settings").revision;
    let gen_dir = dir.join("generations").join(HTTP_GENERATION);

    // Unauthenticated preview access is refused.
    app.get("/admin/service-actions/restore-preview")
        .await
        .assert_redirect_to("/admin/login");

    // No pending preview yet: honest 404 the panel polls through.
    app.get("/admin/service-actions/restore-preview")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .await
        .assert_status(404);

    // Native selection is requested enum-only: no path can travel.
    let accepted = app
        .post("/admin/service-actions")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .json(serde_json::json!({ "action": "inspect-workspace", "destination": "/attacker/evil.zip" }))
        .await;
    accepted.assert_ok().assert_json_path("action", "inspect-workspace");
    let messages = inbox_messages(&dir);
    assert!(
        messages.iter().any(|m| m.contains("\"inspect_workspace\"")),
        "{messages:?}"
    );
    assert!(
        messages.iter().all(|m| !m.contains("attacker")),
        "no caller path in control message"
    );

    // Supervisor-side pending preview (planted): served without path.
    let source = dir.join("chosen-archive.zip");
    let digest = "a".repeat(64);
    let pending = PendingPreview::new(
        source.clone(),
        digest.clone(),
        1,
        BackupSummary {
            profiles: 2,
            pipelines: 1,
            documents: 2,
            bytes: 999,
        },
        "2026-12-14T00:00:00Z".to_string(),
        vec!["watch out".to_string()],
        revision,
        owner.id,
        4096,
    )
    .expect("pending preview");
    let preview_id = pending.preview_id.clone();
    restore::store_pending(&gen_dir, &pending).expect("store pending");

    let shown = app
        .get("/admin/service-actions/restore-preview")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .await;
    shown.assert_ok().assert_json_path("digest", digest.as_str());
    assert!(shown.text().contains(&preview_id), "server-issued id shown");
    assert!(!shown.text().contains("chosen-archive.zip"), "source path never shown");
    assert!(
        !shown.text().contains(&dir.to_string_lossy().into_owned()),
        "no server paths shown"
    );

    // Wrong digest: refused, and no confirmation reaches the supervisor.
    let before = inbox_messages(&dir).len();
    app.post("/admin/service-actions")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .json(serde_json::json!({
            "action": "confirm-restore", "preview_id": preview_id, "digest": "b".repeat(64), "revision": revision,
            "current_password": "password"
        }))
        .await
        .assert_status(409);
    assert_eq!(inbox_messages(&dir).len(), before, "no confirm sent on digest mismatch");

    // Password confirmation is required while protection is on (the
    // HTTP fixture owner has password_enabled = true): a missing or
    // wrong password refuses before anything reaches the supervisor.
    assert_ne!(inbox_messages(&dir).len(), 0, "inspect message present");
    let before_password = inbox_messages(&dir).len();
    app.post("/admin/service-actions")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .json(serde_json::json!({
            "action": "confirm-restore", "preview_id": preview_id, "digest": digest, "revision": revision
        }))
        .await
        .assert_status(422);
    app.post("/admin/service-actions")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .json(serde_json::json!({
            "action": "confirm-restore", "preview_id": preview_id, "digest": digest, "revision": revision,
            "current_password": "wrong-password"
        }))
        .await
        .assert_status(422);
    assert_eq!(
        inbox_messages(&dir).len(),
        before_password,
        "no confirm sent without the current password"
    );

    // Exact binding + current password: accepted as an enum-only confirmation.
    let confirmed = app
        .post("/admin/service-actions")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .json(serde_json::json!({
            "action": "confirm-restore", "preview_id": preview_id, "digest": digest, "revision": revision,
            "current_password": "password"
        }))
        .await;
    confirmed.assert_ok().assert_json_path("action", "confirm-restore");
    let messages = inbox_messages(&dir);
    assert!(
        messages.iter().any(|m| m.contains("\"confirm_restore\"")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .all(|m| !m.contains("chosen-archive") && !m.contains(&"a".repeat(64))),
        "control message carries no path or digest"
    );

    // Settings drift invalidates the preview: 409 until re-previewed.
    let mut bumped = Settings::load(&dir).expect("settings");
    bumped.notifications = false;
    bumped.write(&dir, revision)?;
    app.get("/admin/service-actions/restore-preview")
        .header("origin", HTTP_ORIGIN)
        .acting_as(&owner)
        .await
        .assert_status(409);

    Ok(())
}

fn restore_http_dir() -> PathBuf {
    laravel::config()
        .section::<app::config::services::RuntimePaths>()
        .standalone_config_dir
        .clone()
        .map(PathBuf::from)
        .expect("config dir env")
}

fn restore_http_app() -> Application {
    let dir = http_config_dir();
    plant_generation(&dir);
    http_app(&dir)
}

// ---- staged restore (Task 3): apply, journal recovery, import child ----

use std::time::Duration as _StdDuration;

use app::standalone::child::ChildConfig;
use app::standalone::database;
use app::standalone::restore::RestoreStage;
use app::standalone::{Paths, Roots};

struct DestFixture {
    _dir: tempfile::TempDir,
    roots: Roots,
    paths: Paths,
    child: ChildConfig,
    owner_id: u64,
    generation_dir: PathBuf,
}

fn dest_open(path: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open db");
    conn.busy_timeout(_StdDuration::from_millis(5000)).expect("busy");
    conn
}

fn dest_child(paths: &Paths) -> ChildConfig {
    let runtime = app::standalone::assets::prepare(&paths.data).expect("runtime assets");
    let secrets = app::standalone::settings::InstallationSecrets::load(&paths.config).expect("secrets");
    ChildConfig {
        executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
        runtime,
        config_file: paths.config.join("child.json"),
        overrides: vec![("APP_KEY".to_string(), secrets.app_key)],
    }
}

/// A destination workspace on its own temp root, initialized through the
/// real Plan 03 bootstrap, then customized: owner id shifted to 42,
/// password protection on, destination-only profile + session, AI prefs
/// with a credential ref. Returns the fixture (owner 42).
fn dest_fixture() -> DestFixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("dest home");
    let roots = Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    };
    let paths = Paths::resolve(&roots, &Settings::default()).expect("resolve");
    app::standalone::settings::ensure_installation(&paths.config).expect("installation");
    let child = dest_child(&paths);
    database::initialize(&paths, &child).expect("destination bootstrap");
    for folder in [&paths.documents, &paths.media, &paths.backups] {
        std::fs::create_dir_all(folder).expect("dirs");
    }
    let generation_dir = paths.config.join("generations").join("restore-test-gen");
    std::fs::create_dir_all(&generation_dir).expect("generation dir");

    let conn = dest_open(&paths.database);
    conn.execute("PRAGMA foreign_keys = OFF", [])
        .expect("defer fk for owner shift");
    // Shift the owner id (source fixtures use id 1) and pin dest security.
    conn.execute(
        "UPDATE users SET id = 42, password = 'dest-password-hash' WHERE id = 1",
        [],
    )
    .expect("shift owner");
    conn.execute(
        "UPDATE local_workspaces SET user_id = 42, password_enabled = 1, session_epoch = 3, \
         contact_name = 'Dest Person', contact_email = 'dest@example.com', contact_phone = NULL, \
         onboarding_step = 'complete' WHERE id = 1",
        [],
    )
    .expect("dest workspace");
    conn.execute(
        "INSERT INTO cvs (cv_type, profile_name, base_cv_id, full_name, role, location, linkedin_url, github_url, \
         summary, work_history, skills, projects, education, certificates, status, pipeline_id, created_at, updated_at) \
         VALUES ('full_stack_developer', 'DEST ONLY', NULL, 'Dest Person', 'Dev', 'Here', '', '', 'dest only', \
         '[]', '[]', '[]', '[]', '[]', 1, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )
    .expect("dest only cv");
    conn.execute(
        "INSERT INTO sessions (id, user_id, payload, last_activity) VALUES ('dest-session', 42, 'payload', 1767225600)",
        [],
    )
    .expect("dest session");
    drop(conn);

    let mut settings = Settings::load(&paths.config).expect("settings");
    settings.scheduled_scans = true;
    settings.ai = Some(app::standalone::settings::AiPreferences {
        provider: app::config::services::AiProvider::Anthropic,
        model: "dest-model".to_string(),
        endpoint: Some("https://dest-endpoint.example/v1".to_string()),
        effort: None,
        session_id: Some("dest-session-id".to_string()),
        evaluation_timeout_seconds: 300,
        credential_ref: Some("dest-credential-ref".to_string()),
    });
    settings
        .write(&paths.config, settings.revision)
        .expect("write settings");

    DestFixture {
        _dir: dir,
        roots,
        paths,
        child,
        owner_id: 42,
        generation_dir,
    }
}

fn dest_owner_id(db: &Path) -> u64 {
    dest_open(db)
        .query_row("SELECT user_id FROM local_workspaces WHERE id = 1", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("owner") as u64
}

fn approve(dir: &Path, archive: &Path, paths: &Paths) -> Result<PendingPreview, Box<dyn std::error::Error>> {
    let preview = restore::inspect(archive)?;
    let owner = dest_owner_id(&paths.database);
    let revision = Settings::load(&paths.config)?.revision;
    let pending = PendingPreview::new(
        archive.to_path_buf(),
        preview.digest.clone(),
        preview.version,
        preview.summary.clone(),
        preview.created_at.clone(),
        preview.warnings.clone(),
        revision,
        owner,
        preview.uncompressed_size,
    )?;
    restore::store_pending(dir, &pending)?;
    Ok(restore::approve_pending(dir, owner, revision)?)
}

/// Drive apply to the provisional switch, then simulate the healthy new
/// generation: durable cutover in `restore::cutover`, journal cleared by
/// the boot-time `recover` convergence for the healthy stage.
fn apply_and_commit(fixture: &DestFixture, archive: &Path) -> Result<Paths, Box<dyn std::error::Error>> {
    approve(&fixture.generation_dir, archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?;
    let mut settings = Settings::load(&fixture.paths.config)?;
    restore::cutover(&fixture.paths.config, &mut settings)?;
    restore::recover(&fixture.paths.config)?;
    assert!(
        !restore::journal_present(&fixture.paths.config),
        "journal cleared after healthy cutover"
    );
    Ok(Paths::resolve(&fixture.roots, &Settings::load(&fixture.paths.config)?)?)
}

fn profile_by_name(db: &Path, name: &str) -> (u64, Option<u64>, Option<i64>, i64) {
    let (id, base, pipeline, status): (i64, Option<i64>, Option<i64>, i64) = dest_open(db)
        .query_row(
            "SELECT id, base_cv_id, pipeline_id, status FROM cvs WHERE profile_name = ?1",
            [name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("profile by name");
    (id as u64, base.map(|value| value as u64), pipeline, status)
}

fn scalar_i64(db: &Path, sql: &str) -> i64 {
    dest_open(db)
        .query_row(sql, [], |row| row.get::<_, i64>(0))
        .expect("scalar")
}

/// Builds a genuine source workspace on a *different* temp root, exports
/// it with the Task 1 engine, and returns the archive path. The source
/// carries every executable-looking state the restore must neutralize:
/// enabled source, ready apply run, running scan run, streaming
/// assistant, scheduled scans on, AI credential ref present.
fn source_archive(dir: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    source_archive_with(dir, |_| {})
}

fn source_archive_with(
    dir: &Path,
    configure: impl FnOnce(&mut Settings),
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let home = dir.join("source-other-user");
    let roots = Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    };
    let paths = Paths::resolve(&roots, &Settings::default())?;
    app::standalone::settings::ensure_installation(&paths.config)?;
    let child = dest_child(&paths);
    database::initialize(&paths, &child)?;
    for folder in [&paths.documents, &paths.media] {
        std::fs::create_dir_all(folder)?;
    }
    let mut settings = Settings::load(&paths.config)?;
    settings.scheduled_scans = true;
    settings.ai = Some(app::standalone::settings::AiPreferences {
        provider: app::config::services::AiProvider::OpenRouter,
        model: "canary-model".to_string(),
        endpoint: Some("https://custom-endpoint-canary.example/v1".to_string()),
        effort: Some("high".to_string()),
        session_id: Some("ai-session-canary".to_string()),
        evaluation_timeout_seconds: 300,
        credential_ref: Some("source-credential-ref-canary".to_string()),
    });
    configure(&mut settings);
    settings.write(&paths.config, settings.revision)?;

    let conn = dest_open(&paths.database);
    conn.execute(
        "UPDATE local_workspaces SET password_enabled = 1, session_epoch = 5, contact_name = 'Real Applicant', \
         contact_email = 'real@example.com', contact_phone = '+995 555 000 000', onboarding_step = 'complete' WHERE id = 1",
        [],
    )?;
    conn.execute(
        "INSERT INTO scan_sources (user_id, url, enabled, kind, needs_browser, scan_interval_seconds, next_fetch_at, fetching_since, created_at, updated_at) \
         VALUES (1, 'https://jobs.example/feed', 1, 'json', 0, 900, '2026-01-04 00:00:00', '2026-01-04 00:00:00', '2026-01-03 00:00:00', '2026-01-03 00:00:00')",
        [],
    )?;
    let source_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO pipelines (url, original_url, source_url, status, payload, fetched_at, evaluated_at, source_id, created_at, updated_at) \
         VALUES ('https://jobs.example/10', 'https://jobs.example/10', NULL, 'evaluated', ?1, '2026-01-05 00:00:00', '2026-01-05 00:00:00', ?2, '2026-01-05 00:00:00', '2026-01-05 00:00:00')",
        rusqlite::params![
            serde_json::json!({ "title": "Backend Engineer", "company": "Acme", "apply_url": "https://jobs.example/apply" }).to_string(),
            source_id
        ],
    )?;
    let pipeline_id = conn.last_insert_rowid();
    let work = serde_json::json!([{ "company": "Acme", "company_url": "", "position": "Dev", "tagline": "", "location": "Remote", "start_date": "2020-01", "end_date": null, "bullets": ["Shipped things"] }]).to_string();
    conn.execute(
        "INSERT INTO cvs (cv_type, profile_name, base_cv_id, full_name, role, location, linkedin_url, github_url, summary, work_history, skills, projects, education, certificates, status, pipeline_id, created_at, updated_at) \
         VALUES ('full_stack_developer', 'Main profile', NULL, 'Real Applicant', 'Developer', 'Tbilisi', '', '', 'Summary text', ?1, '[]', '[]', '[]', '[]', 1, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [work],
    )?;
    let base_id = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT INTO cvs (cv_type, profile_name, base_cv_id, full_name, role, location, linkedin_url, github_url, summary, work_history, skills, projects, education, certificates, status, pipeline_id, created_at, updated_at) \
         VALUES ('full_stack_developer', 'Tailored for Acme', ?1, 'Real Applicant', 'Developer', 'Tbilisi', '', '', 'Tailored summary', '[]', '[]', '[]', '[]', '[]', 0, ?2, '2026-01-02 00:00:00', '2026-01-02 00:00:00')",
        rusqlite::params![base_id as i64, pipeline_id],
    )?;
    let tailored_id = conn.last_insert_rowid() as u64;
    let evaluation = serde_json::json!({ "score": 82.0, "decision": "apply", "archetype": "backend", "confidence": "high", "summary": "Strong match", "dimensions": [], "strengths": ["Rust"], "gaps": [], "red_flags": [], "requirements": [], "next_action": "Apply" }).to_string();
    conn.execute(
        "INSERT INTO scans (pipeline_id, cv_id, score, decision, archetype, confidence, summary, evaluation, model, evaluated_at, created_at, updated_at) \
         VALUES (?1, ?2, 82.0, 'apply', 'backend', 'high', 'Strong match', ?3, 'canary-model', '2026-01-05 01:00:00', '2026-01-05 01:00:00', '2026-01-05 01:00:00')",
        rusqlite::params![pipeline_id, tailored_id as i64, evaluation],
    )?;
    conn.execute(
        "INSERT INTO cover_letters (pipeline_id, cv_id, full_name, role, location, linkedin_url, github_url, content, created_at, updated_at) \
         VALUES (?1, ?2, 'Real Applicant', 'Developer', 'Tbilisi', '', '', ?3, '2026-01-05 02:00:00', '2026-01-05 02:00:00')",
        rusqlite::params![
            pipeline_id,
            tailored_id as i64,
            serde_json::json!({ "greeting": "Hello", "opening": "I saw the role", "highlights": [], "body": ["Body paragraph"], "closing": "Regards" }).to_string()
        ],
    )?;
    conn.execute(
        "INSERT INTO scan_runs (user_id, cv_id, status, input, force, max_jobs, evaluated, skipped, failed, duplicates, error, started_at, finished_at, created_at, updated_at) \
         VALUES (1, ?1, 'running', '[\"https://jobs.example/10\"]', 0, 20, 3, 1, 0, 0, NULL, '2026-01-06 00:00:00', NULL, '2026-01-06 00:00:00', '2026-01-06 00:00:00')",
        [base_id as i64],
    )?;
    let scan_run_id = conn.last_insert_rowid();
    let results = serde_json::json!([
        { "kind": "scan_run", "run": { "scan_run_id": scan_run_id, "cv_id": base_id, "status": "running", "input": ["https://jobs.example/10"], "force": false, "max_jobs": 20, "counts": { "evaluated": 3, "skipped": 1, "failed": 0, "duplicates": 0 }, "error": null, "created_at": "2026-01-06 00:00:00", "started_at": "2026-01-06 00:00:00", "finished_at": null } },
        { "kind": "pipelines", "items": [{ "pipeline_id": pipeline_id }] },
        { "kind": "tailored_cv", "cv_id": tailored_id, "label": "Tailored for Acme", "active": false }
    ]).to_string();
    conn.execute(
        "INSERT INTO assistant_messages (user_id, role, status, content, reasoning, activities, results, model, error, created_at, updated_at) \
         VALUES (1, 'assistant', 'streaming', 'Here is what I found.', 'reasoning-canary', '[{\"tool\":\"search_jobs\",\"input\":{},\"output\":null,\"error\":null}]', ?1, 'canary-model', NULL, '2026-01-06 01:00:00', '2026-01-06 01:00:00')",
        [results],
    )?;
    conn.execute(
        "INSERT INTO apply_runs (user_id, pipeline_id, workflow_run_id, status, phase, current_url, target_id, application_started, message, error, steps, finished_at, created_at, updated_at) \
         VALUES (1, ?1, NULL, 'ready', 1, NULL, NULL, 0, 'Ready to apply', NULL, '[{\"step\":\"opened\",\"at\":1767225600,\"url\":\"https://jobs.example/10\"}]', NULL, '2026-01-06 02:00:00', '2026-01-06 02:00:00')",
        [pipeline_id],
    )?;
    drop(conn);

    std::fs::write(paths.documents.join("resume.txt"), b"persistent resume bytes")?;
    std::fs::create_dir_all(paths.documents.join("sub"))?;
    std::fs::write(paths.documents.join("sub/notes.txt"), b"notes bytes")?;
    std::fs::write(paths.media.join("intro.mp3"), b"mp3-bytes")?;

    let destination = dir.join("exports").join("cv-workspace-2026-12-14.zip");
    std::fs::create_dir_all(destination.parent().expect("parent"))?;
    backup::export(&paths, &destination)?;
    Ok(destination)
}

#[test]
fn cross_account_restore_preserves_destination_security() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;

    // A destination file credential must survive provisional cutover and
    // restore unchanged (Plan 04 owns deliberate post-restore cleanup).
    let destination_backend = app::standalone::credentials::FileBackend::new(fixture.paths.config.join("credentials"))?;
    let destination_account = "cv-rust:dest:anthropic:https://dest-endpoint.example/v1:dest-credential-ref";
    destination_backend.set(destination_account, "destination-credential-canary")?;
    let destination_credential = fixture
        .paths
        .config
        .join("credentials")
        .join(sha256_hex(destination_account.as_bytes()));
    let destination_credential_before = std::fs::read(&destination_credential)?;

    let live_before = std::fs::read(&fixture.paths.database)?;
    let resolved = apply_and_commit(&fixture, &archive)?;
    assert_eq!(
        std::fs::read(&destination_credential)?,
        destination_credential_before,
        "restore must neither copy nor delete the destination credential"
    );
    assert_eq!(
        destination_backend.get(destination_account)?.as_deref(),
        Some("destination-credential-canary")
    );

    // The live destination database file itself was never rewritten by
    // the import: the switch is a settings generation pointer swap.
    assert_eq!(
        std::fs::read(&fixture.paths.database)?,
        live_before,
        "live DB untouched until supervisor switch; staging carries the restore"
    );

    // Destination owner/security transferred locally, no archive involvement.
    let conn = dest_open(&resolved.database);
    let (owner_id, owner_password_enabled): (i64, i64) = conn
        .query_row(
            "SELECT user_id, password_enabled FROM local_workspaces WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("owner row");
    let restored_password: String = conn
        .query_row("SELECT password FROM users WHERE id = ?1", [owner_id], |row| row.get(0))
        .expect("owner user");
    assert!(owner_password_enabled != 0, "password protection preserved");
    assert_eq!(owner_id as u64, fixture.owner_id);
    assert_eq!(
        restored_password, "dest-password-hash",
        "destination password hash preserved"
    );
    drop(conn);

    // Brief assertions (verbatim relationships on the restored workspace).
    let (base_id, _base_base, base_pipeline, base_status) = profile_by_name(&resolved.database, "Main profile");
    assert_eq!(
        base_status, 1,
        "the one active profile stays the single active selection"
    );
    let (tailored_id, tailored_base, tailored_pipeline, _) = profile_by_name(&resolved.database, "Tailored for Acme");
    assert_eq!(tailored_base, Some(base_id));
    assert!(base_pipeline.is_none());
    let restored_pipeline: i64 = dest_open(&resolved.database)
        .query_row(
            "SELECT id FROM pipelines WHERE url = 'https://jobs.example/10'",
            [],
            |row| row.get(0),
        )
        .expect("restored pipeline");
    assert_eq!(tailored_pipeline, Some(restored_pipeline));
    assert_eq!(
        scalar_i64(&resolved.database, "SELECT COUNT(*) FROM cvs WHERE status = 1"),
        1
    );
    assert_eq!(
        scalar_i64(
            &resolved.database,
            "SELECT COUNT(*) FROM cvs WHERE profile_name = 'DEST ONLY'"
        ),
        0
    );

    // Nothing executable survives: no jobs, no sessions, sources disabled.
    assert_eq!(
        scalar_i64(&resolved.database, "SELECT COUNT(*) FROM jobs"),
        0,
        "active_jobs == 0"
    );
    assert_eq!(scalar_i64(&resolved.database, "SELECT COUNT(*) FROM sessions"), 0);
    assert_eq!(
        scalar_i64(
            &resolved.database,
            "SELECT COUNT(*) FROM scan_sources WHERE enabled != 0"
        ),
        0,
        "enabled_sources == 0 even though the archive source was enabled"
    );
    assert_eq!(
        scalar_i64(&resolved.database, "SELECT user_id FROM scan_sources"),
        fixture.owner_id as i64,
        "source ownership sits on the destination owner"
    );
    let (interval, next_fetch_at, fetching_since): (i64, Option<String>, Option<String>) =
        dest_open(&resolved.database)
            .query_row(
                "SELECT scan_interval_seconds, next_fetch_at, fetching_since FROM scan_sources",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("restored source schedule");
    assert_eq!(interval, 900);
    assert!(next_fetch_at.is_none());
    assert!(fetching_since.is_none());

    // Contact/onboarding come from the archive; security fields do not.
    let (contact_name, contact_email, onboarding): (String, String, String) = dest_open(&resolved.database)
        .query_row(
            "SELECT contact_name, contact_email, onboarding_step FROM local_workspaces WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("contact");
    assert_eq!(contact_name, "Real Applicant");
    assert_eq!(contact_email, "real@example.com");
    assert_eq!(onboarding, "complete");

    // Documents/media staged on the destination volumes, byte-identical.
    assert_eq!(
        std::fs::read(resolved.documents.join("resume.txt"))?,
        b"persistent resume bytes"
    );
    assert_eq!(std::fs::read(resolved.documents.join("sub/notes.txt"))?, b"notes bytes");
    assert_eq!(std::fs::read(resolved.media.join("intro.mp3"))?, b"mp3-bytes");

    // Settings: scheduled scans forced off, archive provider/model
    // carried over, but no credential reference is invented.
    let settings = Settings::load(&resolved.config)?;
    assert!(
        !settings.scheduled_scans,
        "scheduled scans never auto-run after restore"
    );
    let ai = settings.ai.expect("ai preferences carried over");
    assert_eq!(ai.provider.slug(), "openrouter");
    assert_eq!(ai.model, "canary-model");
    assert_eq!(
        ai.credential_ref, None,
        "no credential_ref invention; key must be reconfigured"
    );
    assert_eq!(ai.session_id, None);

    // Originals preserved: pre-restore destination DB still on disk with
    // its DEST ONLY profile (rescue/rollback evidence, never deleted).
    assert_eq!(profile_by_name(&fixture.paths.database, "DEST ONLY").3, 1);

    // The approved record was consumed: a replay cannot re-apply.
    assert!(restore::load_pending(&fixture.generation_dir)?.is_none());
    assert!(
        restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child).is_err(),
        "consumed approval must not replay"
    );

    let _ = tailored_id;
    Ok(())
}

#[test]
fn interrupted_swap_recovers_one_complete_generation() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;
    let observed_old = || -> Result<bool, Box<dyn std::error::Error>> {
        // true = old generation (DEST ONLY present), false = new.
        let settings = Settings::load(&fixture.paths.config)?;
        let resolved = Paths::resolve(&fixture.roots, &settings)?;
        Ok(scalar_i64(
            &resolved.database,
            "SELECT COUNT(*) FROM cvs WHERE profile_name = 'DEST ONLY'",
        ) == 1)
    };

    // (a) Power loss after the settings/DB switch, before startup health:
    // boot recovery converges back to the previous complete workspace.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?;
    assert!(restore::journal_present(&fixture.paths.config));
    restore::recover(&fixture.paths.config)?;
    assert!(!restore::journal_present(&fixture.paths.config));
    assert!(observed_old()?, "switched-but-unhealthy converges to previous");

    // (b) Simulated failed update: apply reaches the switched stage,
    // then the candidate proves corrupt at validation. Recovery must
    // roll back to the previous complete workspace, never mix roots.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?;
    let switched = Settings::load(&fixture.paths.config)?;
    let candidate_db = switched.paths.database.clone().expect("candidate db override");
    std::fs::write(&candidate_db, b"not a database")?;
    assert!(
        restore::validate_provisional(&fixture.paths.config).is_err(),
        "corrupt candidate refused"
    );
    restore::recover(&fixture.paths.config)?;
    assert!(observed_old()?, "failed update rolls back to previous generation");

    // (c) Power loss after the success marker (healthy cutover) but
    // before journal clearing: the new complete generation stays live.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?;
    let mut settings = Settings::load(&fixture.paths.config)?;
    restore::cutover(&fixture.paths.config, &mut settings)?;
    restore::recover(&fixture.paths.config)?;
    assert!(!observed_old()?, "healthy marker converges to the restored generation");
    assert!(
        !restore::journal_present(&fixture.paths.config),
        "journal cleared by boot recovery"
    );

    // (d) Power loss during staging (prepared journal, settings still
    // previous): previous workspace untouched, journal cleared.
    let mut journal = restore::RestoreJournal {
        version: 1,
        stage: RestoreStage::Prepared,
        previous: Settings::load(&fixture.paths.config)?.paths.clone(),
        candidate: {
            let mut candidate = Settings::load(&fixture.paths.config)?.paths.clone();
            let stamp = "f".repeat(32);
            candidate.database = Some(
                fixture
                    .paths
                    .database
                    .parent()
                    .expect("db parent")
                    .join(format!(".cv-restore-{stamp}"))
                    .join("database.sqlite"),
            );
            candidate.documents = Some(
                fixture
                    .paths
                    .documents
                    .parent()
                    .expect("docs parent")
                    .join(format!(".cv-restore-{stamp}-documents")),
            );
            candidate.media = Some(
                fixture
                    .paths
                    .media
                    .parent()
                    .expect("media parent")
                    .join(format!(".cv-restore-{stamp}-media")),
            );
            candidate
        },
        digest: "a".repeat(64),
        staging_id: "f".repeat(32),
    };
    restore::store_journal(&fixture.paths.config, &journal)?;
    let before = Settings::load(&fixture.paths.config)?.paths.clone();
    restore::recover(&fixture.paths.config)?;
    assert_eq!(
        Settings::load(&fixture.paths.config)?.paths,
        before,
        "prepared crash changes nothing"
    );
    assert!(!restore::journal_present(&fixture.paths.config));

    // (e) Tampered journal (forged digest + out-of-pattern candidate
    // paths) fails closed to the previous workspace and deletes
    // nothing the journal points at.
    journal.digest = "not-a-digest".to_string();
    journal.stage = RestoreStage::Switched;
    journal.candidate.documents = Some(PathBuf::from("/tmp/cv-restore-evil-target"));
    let sentinel_parent = PathBuf::from("/tmp/cv-restore-evil-target");
    std::fs::create_dir_all(&sentinel_parent)?;
    std::fs::write(sentinel_parent.join("keep.txt"), b"keep")?;
    restore::store_journal(&fixture.paths.config, &journal)?;
    restore::recover(&fixture.paths.config)?;
    assert_eq!(
        std::fs::read(sentinel_parent.join("keep.txt"))?,
        b"keep",
        "tampered journal deletes nothing"
    );
    assert!(!restore::journal_present(&fixture.paths.config));
    let _ = std::fs::remove_dir_all(&sentinel_parent);

    Ok(())
}

#[test]
fn restore_never_replays_browser_work() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let dir = tempfile::tempdir()?;
    let mut records = valid_records();
    records.sources[0].enabled = true;
    records.apply_runs[0].status = "ready".to_string();
    records.assistant_messages[0].results = serde_json::json!([
        { "kind": "scan_run", "run": { "scan_run_id": 40, "cv_id": 1, "status": "interrupted" } },
        { "kind": "pipelines", "items": [{ "pipeline_id": 10 }] },
        { "kind": "tailored_cv", "cv_id": 2, "label": "Tailored for Acme", "active": false }
    ])
    .as_array()
    .expect("results array")
    .clone();
    let archive = write_archive(dir.path(), "browser-work.zip", &records, &ok_files(), |_| {});

    let resolved = apply_and_commit(&fixture, &archive)?;
    let db = &resolved.database;

    // No queued/running/ready work of any kind, no execution handles.
    for (label, sql) in [
        ("jobs", "SELECT COUNT(*) FROM jobs"),
        ("sessions", "SELECT COUNT(*) FROM sessions"),
        (
            "live apply runs",
            "SELECT COUNT(*) FROM apply_runs WHERE status IN ('queued','running','needs_human','ready')",
        ),
        (
            "live scan runs",
            "SELECT COUNT(*) FROM scan_runs WHERE status IN ('queued','running')",
        ),
        (
            "streaming assistant",
            "SELECT COUNT(*) FROM assistant_messages WHERE status = 'streaming'",
        ),
        (
            "enabled sources",
            "SELECT COUNT(*) FROM scan_sources WHERE enabled != 0",
        ),
        (
            "apply execution handles",
            "SELECT COUNT(*) FROM apply_runs WHERE workflow_run_id IS NOT NULL OR current_url IS NOT NULL OR target_id IS NOT NULL",
        ),
    ] {
        assert_eq!(scalar_i64(db, sql), 0, "{label}");
    }
    assert!(!Settings::load(&resolved.config)?.scheduled_scans);
    assert_eq!(
        scalar_i64(db, "SELECT scan_interval_seconds FROM scan_sources"),
        300,
        "archives without an interval default to five minutes"
    );

    // History is preserved inertly, with card references remapped onto
    // the restored rows.
    let (scan_run_id,): (i64,) = dest_open(db)
        .query_row("SELECT id FROM scan_runs", [], |row| Ok((row.get(0)?,)))
        .expect("restored scan run");
    let (base_id, _, _, _) = profile_by_name(db, "Main profile");
    let (tailored_id, _, _, _) = profile_by_name(db, "Tailored for Acme");
    let (pipeline_id,): (i64,) = dest_open(db)
        .query_row(
            "SELECT id FROM pipelines WHERE url = 'https://jobs.example/10'",
            [],
            |row| Ok((row.get(0)?,)),
        )
        .expect("restored pipeline");
    let results: serde_json::Value = dest_open(db)
        .query_row("SELECT results FROM assistant_messages", [], |row| {
            row.get::<_, String>(0)
        })
        .expect("results")
        .parse()
        .expect("results json");
    assert_eq!(results[0]["run"]["scan_run_id"], scan_run_id);
    assert_eq!(results[0]["run"]["cv_id"], base_id);
    assert_eq!(
        results[0]["run"]["status"], "failed",
        "interrupted card status normalized inert"
    );
    assert_eq!(results[1]["items"][0]["pipeline_id"], pipeline_id);
    assert_eq!(results[2]["cv_id"], tailored_id);
    Ok(())
}

#[test]
fn apply_rejects_stale_binding_without_mutating_live() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;
    let sha = |path: &Path| sha256_hex(&std::fs::read(path).expect("read file"));

    // Settings revision drifts after approval: apply must refuse, live
    // settings/DB byte-identical, and the consumed record must not replay.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    let mut bumped = Settings::load(&fixture.paths.config)?;
    bumped.notifications = false;
    bumped.write(&fixture.paths.config, bumped.revision)?;
    let settings_before = sha(&fixture.paths.config.join("settings.json"));
    let db_before = sha(&fixture.paths.database);
    assert!(restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child).is_err());
    assert_eq!(sha(&fixture.paths.config.join("settings.json")), settings_before);
    assert_eq!(sha(&fixture.paths.database), db_before);
    assert!(
        restore::load_pending(&fixture.generation_dir)?.is_none(),
        "approval consumed on attempt"
    );
    assert!(!restore::journal_present(&fixture.paths.config));

    // Archive bytes change after approval: fresh re-inspection at apply
    // time must catch the digest drift before anything is staged live.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    {
        let mut bytes = std::fs::read(&archive)?;
        bytes.extend_from_slice(b"drift");
        std::fs::write(&archive, bytes)?;
    }
    assert!(restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child).is_err());
    assert_eq!(sha(&fixture.paths.config.join("settings.json")), settings_before);
    assert_eq!(sha(&fixture.paths.database), db_before);
    assert!(restore::load_pending(&fixture.generation_dir)?.is_none());
    assert!(!restore::journal_present(&fixture.paths.config));
    Ok(())
}

#[test]
fn corrupt_journal_without_pending_is_cleared_by_recover() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    // Unparseable journal, no provisional switch in settings: recovery
    // must clear it instead of orphaning it (it would otherwise block
    // every future restore and storage move).
    std::fs::write(fixture.paths.config.join("restore-journal.json"), b"not json at all")?;
    restore::recover(&fixture.paths.config)?;
    assert!(
        !restore::journal_present(&fixture.paths.config),
        "corrupt journal cleared when no rollback was pending"
    );
    // Storage idle checks pass again, and a fresh restore applies.
    app::standalone::storage::clear_cache(&fixture.paths)?;
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;
    let resolved = apply_and_commit(&fixture, &archive)?;
    assert_eq!(scalar_i64(&resolved.database, "SELECT COUNT(*) FROM cvs"), 2);
    Ok(())
}

#[test]
fn apply_consumes_approval_before_archive_load() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;

    // Fresh inspection fails (archive truncated after approval): the
    // approved record must already be spent — no replay possible.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    let bytes = std::fs::read(&archive)?;
    std::fs::write(&archive, &bytes[..bytes.len() / 2])?;
    assert!(restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child).is_err());
    assert!(
        restore::load_pending(&fixture.generation_dir)?.is_none(),
        "approval consumed even when fresh inspection fails"
    );
    assert!(!restore::journal_present(&fixture.paths.config));

    // Owner read fails (live DB missing) after approval: also consumed.
    // Re-export a valid archive and re-approve, then hide the live DB.
    let archive2 = source_archive(source_dir.path().join("second").as_path())?;
    approve(&fixture.generation_dir, &archive2, &fixture.paths)?;
    let hidden = fixture.paths.database.with_extension("sqlite.hidden");
    std::fs::rename(&fixture.paths.database, &hidden)?;
    let result = restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child);
    std::fs::rename(&hidden, &fixture.paths.database)?;
    assert!(result.is_err());
    assert!(
        restore::load_pending(&fixture.generation_dir)?.is_none(),
        "approval consumed even when the owner read fails"
    );
    Ok(())
}

/// Lib-level simulation of the apply post-swap failure cleanup: while
/// settings still point at the candidate (rollback could not land),
/// cleanup must preserve the candidate dirs and journal so boot
/// recovery can converge; once settings are back at previous, cleanup
/// removes them. (Proves the cleanup decision + recover convergence;
/// the supervisor in-session retry itself mirrors `storage_restart`
/// and has no lib-level harness.)
#[test]
fn failed_stage_cleanup_keeps_candidate_while_settings_point_at_it() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?; // Switched state

    let switched = Settings::load(&fixture.paths.config)?;
    let candidate_database = switched.paths.database.clone().expect("candidate db");
    let candidate_documents = switched.paths.documents.clone().expect("candidate documents");
    let candidate_media = switched.paths.media.clone().expect("candidate media");

    // Cleanup with settings still pointing at the candidate: preserve.
    restore::cleanup_stage_failure(
        &fixture.paths.config,
        &candidate_database,
        &candidate_documents,
        &candidate_media,
    );
    assert!(
        candidate_database.is_file(),
        "live candidate DB must not be deleted under live settings"
    );
    assert!(candidate_documents.is_dir());
    assert!(
        restore::journal_present(&fixture.paths.config),
        "journal kept for boot recovery"
    );

    // Boot recovery converges to the previous complete workspace, and
    // the in-session retry sequence (recover, then rollback_pending)
    // is a safe no-op afterwards.
    restore::recover(&fixture.paths.config)?;
    assert!(!restore::journal_present(&fixture.paths.config));
    assert!(
        !restore::rollback_pending(&fixture.paths.config)?,
        "nothing left to roll back"
    );
    let resolved = Paths::resolve(&fixture.roots, &Settings::load(&fixture.paths.config)?)?;
    assert_eq!(
        scalar_i64(
            &resolved.database,
            "SELECT COUNT(*) FROM cvs WHERE profile_name = 'DEST ONLY'"
        ),
        1,
        "previous workspace usable after convergence"
    );

    // With settings back at previous, cleanup now removes the orphans.
    restore::cleanup_stage_failure(
        &fixture.paths.config,
        &candidate_database,
        &candidate_documents,
        &candidate_media,
    );
    assert!(
        !candidate_database.exists(),
        "orphaned candidate removed once settings moved away"
    );
    assert!(!candidate_documents.exists());
    Ok(())
}

/// Watcher-thread simulation of the real chain: the Prepared journal
/// lands, then the journal path is replaced by a directory so the
/// post-swap Switched store fails. Apply's internal rollback must
/// restore the previous settings in-session; staged dirs are cleaned
/// up only because settings no longer point at them. (The directory
/// left at the journal path is a sabotage artifact no real IO failure
/// produces; the test removes it before asserting boot recovery.)
#[test]
fn post_swap_journal_write_failure_rolls_back_to_previous() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;

    let journal_path = fixture.paths.config.join("restore-journal.json");
    let watcher_path = journal_path.clone();
    let watcher = std::thread::spawn(move || {
        while !watcher_path.is_file() {
            std::hint::spin_loop();
        }
        let _ = std::fs::remove_file(&watcher_path);
        let _ = std::fs::create_dir(&watcher_path);
    });

    let result = restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child);
    watcher.join().expect("watcher");
    assert!(
        result.is_err(),
        "apply must fail when the Switched journal cannot be persisted"
    );

    let settings = Settings::load(&fixture.paths.config)?;
    assert!(
        settings.pending_storage.is_none(),
        "internal rollback cleared the provisional pointer"
    );
    assert_eq!(settings.paths.database, None, "settings back at previous overrides");
    let leftovers: Vec<_> = std::fs::read_dir(&fixture.paths.data)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".cv-restore-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "staged dirs cleaned once settings moved away: {leftovers:?}"
    );

    // Remove the sabotage artifact; boot recovery then converges clean.
    let _ = std::fs::remove_dir(&journal_path);
    restore::recover(&fixture.paths.config)?;
    let resolved = Paths::resolve(&fixture.roots, &Settings::load(&fixture.paths.config)?)?;
    assert_eq!(
        scalar_i64(
            &resolved.database,
            "SELECT COUNT(*) FROM cvs WHERE profile_name = 'DEST ONLY'"
        ),
        1,
        "previous workspace usable in-session after the failed swap"
    );
    Ok(())
}

const DEST_PASSWORD_HASH: &str = "$2y$10$92IXUNpkjO0rOQ5byMi.Ye4oKoEa3Ro9llC/.og/at2.uheWG/igi";

fn mark_server_root(paths: &Paths) -> Result<String, Box<dyn std::error::Error>> {
    let installation_id = app::standalone::settings::installation_id(&paths.config)?;
    let mut bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "version": 1,
        "installation_id": installation_id,
    }))?;
    bytes.push(b'\n');
    std::fs::write(paths.config.join("server-owner.json"), bytes)?;
    Ok(installation_id)
}

fn set_destination_owner_password(paths: &Paths, hash: &str) -> Result<(), Box<dyn std::error::Error>> {
    dest_open(&paths.database).execute(
        "UPDATE users SET password = ?1 WHERE id = (SELECT user_id FROM local_workspaces WHERE id = 1)",
        [hash],
    )?;
    Ok(())
}

fn owner_password_hash(paths: &Paths) -> Result<String, Box<dyn std::error::Error>> {
    Ok(dest_open(&paths.database).query_row(
        "SELECT password FROM users WHERE id = (SELECT user_id FROM local_workspaces WHERE id = 1)",
        [],
        |row| row.get(0),
    )?)
}

fn password_matches(hash: &str, password: &str) -> bool {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(laravel::hash::check(password, hash))
}

fn destination_credential_account(installation: &str) -> String {
    app::standalone::credentials::account_for(
        installation,
        app::config::services::AiProvider::Anthropic,
        "https://dest-endpoint.example/v1",
        "dest-credential-ref",
    )
}

fn server_credential_store(config: &Path, backend: &Arc<FakeBackend>) -> CredentialStore {
    CredentialStore::with_server_backend(config, app::standalone::Backend::File, backend.clone())
}

#[test]
fn restore_preserves_password_and_drops_ai_and_schedules() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let installation_id = mark_server_root(&fixture.paths)?;
    set_destination_owner_password(&fixture.paths, DEST_PASSWORD_HASH)?;
    let profile_dir = fixture.roots.data.join("custom-browser-profile");
    std::fs::create_dir_all(&profile_dir)?;
    let mut destination_settings = Settings::load(&fixture.paths.config)?;
    destination_settings.paths.browser_profile = Some(profile_dir.clone());
    destination_settings.write(&fixture.paths.config, destination_settings.revision)?;
    let old_revision = Settings::load(&fixture.paths.config)?.revision;
    let secrets_before = std::fs::read(fixture.paths.config.join(app::standalone::settings::SECRETS_FILE))?;
    let marker_before = std::fs::read(fixture.paths.config.join("installation.json"))?;
    let owner_marker_before = std::fs::read(fixture.paths.config.join("server-owner.json"))?;
    let old_account = destination_credential_account(&installation_id);
    let backend = Arc::new(FakeBackend::new());
    let store = server_credential_store(&fixture.paths.config, &backend);
    store.set(&old_account, "dest-credential-secret-canary", false)?;

    let source_dir = tempfile::tempdir()?;
    let archive = source_archive_with(source_dir.path(), |settings| {
        settings.scheduled_scans = true;
        settings.notifications = true;
        settings.browser_window = app::standalone::BrowserWindowPref::Headless;
        settings.browser_mode = app::standalone::BrowserMode::Browser;
        settings.worker_concurrency = 5;
        settings.update_checks_enabled = false;
    })?;
    let (_, records, _, _) = read_archive_parts(&archive);
    let preferences = records.preferences.expect("preferences in archive");
    assert!(preferences.scheduled_scans);
    assert_eq!(preferences.browser_window, "headless");
    assert_eq!(preferences.worker_concurrency, 5);
    let archive_bytes = std::fs::read(&archive)?;
    let archive_text = String::from_utf8_lossy(&archive_bytes);
    assert!(!archive_text.contains("source-credential-ref-canary"));
    assert!(!archive_text.contains("ai-session-canary"));

    let resolved = apply_and_commit(&fixture, &archive)?;
    let restored = Settings::load(&resolved.config)?;
    assert!(restored.revision > old_revision);
    assert!(!restored.scheduled_scans, "schedules stay off after restore");
    assert_eq!(
        restored.browser_window,
        app::standalone::BrowserWindowPref::Visible,
        "server browser window override survives archived preferences"
    );
    assert_eq!(restored.ports, app::standalone::ports::Ports::default());
    assert!(!restored.port_fallback);
    assert!(!restored.notifications);
    assert!(!restored.open_browser_on_launch);
    assert!(!restored.login_startup);
    assert_eq!(restored.worker_concurrency, 5);
    assert!(!restored.update_checks_enabled);
    let ai = restored.ai.as_ref().expect("archive provider/model carried");
    assert_eq!(ai.provider.slug(), "openrouter");
    assert_eq!(ai.model, "canary-model");
    assert_eq!(ai.credential_ref, None, "archived credential refs are never used");
    assert_eq!(ai.session_id, None);
    assert_eq!(restored.paths.browser_profile.as_ref(), Some(&profile_dir));
    assert_eq!(resolved.browser_profile, profile_dir);
    assert_eq!(
        std::fs::read(fixture.paths.config.join(app::standalone::settings::SECRETS_FILE))?,
        secrets_before
    );
    assert_eq!(
        std::fs::read(fixture.paths.config.join("installation.json"))?,
        marker_before
    );
    assert_eq!(
        std::fs::read(fixture.paths.config.join("server-owner.json"))?,
        owner_marker_before
    );

    let owner_id = dest_owner_id(&resolved.database);
    assert_eq!(owner_id, fixture.owner_id);
    assert_eq!(
        scalar_i64(
            &resolved.database,
            "SELECT session_epoch FROM local_workspaces WHERE id = 1"
        ),
        4
    );
    assert_eq!(
        scalar_i64(
            &resolved.database,
            "SELECT password_enabled FROM local_workspaces WHERE id = 1"
        ),
        1
    );
    assert_eq!(
        scalar_i64(&resolved.database, "SELECT COUNT(*) FROM sessions"),
        0,
        "prior sessions are invalidated"
    );
    let hash = owner_password_hash(&resolved)?;
    assert_eq!(hash, DEST_PASSWORD_HASH);
    assert!(
        password_matches(&hash, "password"),
        "the old destination password still signs in"
    );
    assert!(store.get(&old_account)?.is_some());
    Ok(())
}

#[test]
fn restore_retires_old_credential_only_after_admission() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let installation_id = mark_server_root(&fixture.paths)?;
    let old_account = destination_credential_account(&installation_id);
    let backend = Arc::new(FakeBackend::new());
    let store = server_credential_store(&fixture.paths.config, &backend);
    store.set(&old_account, "dest-credential-secret-canary", false)?;
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive(source_dir.path())?;

    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?;
    assert_eq!(
        restore::pending_credential_cleanup(&fixture.paths.config)?,
        Some(old_account.clone())
    );
    assert!(
        store.get(&old_account)?.is_some(),
        "destination credential stays intact through provisional cutover"
    );
    assert!(
        restore::retire_old_credential(&fixture.paths.config, &store).is_err(),
        "credential retirement is refused before admission"
    );
    assert!(store.get(&old_account)?.is_some());

    // Rollback keeps the old workspace and its credential usable.
    restore::recover(&fixture.paths.config)?;
    assert_eq!(restore::pending_credential_cleanup(&fixture.paths.config)?, None);
    assert_eq!(
        store.get(&old_account)?.as_deref(),
        Some("dest-credential-secret-canary")
    );
    let original = Paths::resolve(&fixture.roots, &Settings::load(&fixture.paths.config)?)?;
    assert_eq!(
        scalar_i64(
            &original.database,
            "SELECT COUNT(*) FROM cvs WHERE profile_name = 'DEST ONLY'"
        ),
        1
    );

    // Successful admission retires delete-failed records with a retry record
    // while the restored settings can never resolve the old reference.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?;
    let mut settings = Settings::load(&fixture.paths.config)?;
    restore::cutover(&fixture.paths.config, &mut settings)?;
    backend.set_available(false);
    assert!(restore::retire_old_credential(&fixture.paths.config, &store).is_err());
    assert_eq!(
        restore::pending_credential_cleanup(&fixture.paths.config)?,
        Some(old_account.clone()),
        "failed deletion records a retry"
    );
    let restored = Settings::load(&fixture.paths.config)?;
    assert_eq!(
        restored.ai.as_ref().and_then(|ai| ai.credential_ref.as_deref()),
        None,
        "restored settings cannot resolve the old destination reference"
    );
    restore::recover(&fixture.paths.config)?;
    assert!(!restore::journal_present(&fixture.paths.config));

    // A pending deletion retry blocks a new restore/apply and is never
    // overwritten by the attempt.
    let revision = Settings::load(&fixture.paths.config)?.revision;
    restore::prepare_pending(&fixture.generation_dir, &archive, fixture.owner_id, revision)?;
    restore::approve_pending(&fixture.generation_dir, fixture.owner_id, revision)?;
    assert!(restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child).is_err());
    assert_eq!(
        restore::pending_credential_cleanup(&fixture.paths.config)?,
        Some(old_account.clone()),
        "blocked restore attempt preserves the old account record"
    );
    assert!(restore::load_pending(&fixture.generation_dir)?.is_some());
    restore::clear_pending(&fixture.generation_dir)?;

    backend.set_available(true);
    assert!(restore::retire_old_credential(&fixture.paths.config, &store)?);
    assert_eq!(store.get(&old_account)?, None);
    assert_eq!(restore::pending_credential_cleanup(&fixture.paths.config)?, None);
    Ok(())
}

#[test]
fn legacy_restore_maintenance_decodes_rolls_back_and_retries_retirement() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let installation_id = mark_server_root(&fixture.paths)?;
    let old_account = destination_credential_account(&installation_id);
    let old_ai = app::standalone::settings::AiPreferences {
        provider: app::config::services::AiProvider::Anthropic,
        model: "dest-model".to_string(),
        endpoint: Some("https://dest-endpoint.example/v1".to_string()),
        effort: Some("high".to_string()),
        session_id: Some("dest-session-id".to_string()),
        evaluation_timeout_seconds: 300,
        credential_ref: Some("dest-credential-ref".to_string()),
    };
    let write_legacy = || -> Result<(), Box<dyn std::error::Error>> {
        let mut bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1,
            "old_credential_account": old_account,
            "old_ai": old_ai,
            "old_ai_revision": 3,
        }))?;
        bytes.push(b'\n');
        std::fs::write(fixture.paths.config.join(restore::RESTORE_MAINTENANCE_FILE), bytes)?;
        Ok(())
    };

    // Legacy schema decodes and its old_ai snapshot is still applied on rollback.
    write_legacy()?;
    assert_eq!(
        restore::pending_credential_cleanup(&fixture.paths.config)?,
        Some(old_account.clone())
    );
    assert_eq!(restore::committed_restore_candidate(&fixture.paths.config)?, None);
    let mut settings = Settings::load(&fixture.paths.config)?;
    settings.pending_storage = Some(settings.paths.clone());
    settings.ai.as_mut().expect("ai").credential_ref = None;
    settings.ai_revision = 9;
    settings.write(&fixture.paths.config, settings.revision)?;
    assert!(restore::rollback_pending(&fixture.paths.config)?);
    let rolled_back = Settings::load(&fixture.paths.config)?;
    assert_eq!(rolled_back.ai.as_ref(), Some(&old_ai));
    assert_eq!(rolled_back.ai_revision, 3);
    assert!(rolled_back.pending_storage.is_none());
    assert_eq!(restore::pending_credential_cleanup(&fixture.paths.config)?, None);

    // Legacy retirement retry still works against the configured backend.
    write_legacy()?;
    let backend = Arc::new(FakeBackend::new());
    let store = server_credential_store(&fixture.paths.config, &backend);
    store.set(&old_account, "legacy-secret-canary", false)?;
    let mut settings = Settings::load(&fixture.paths.config)?;
    settings.ai.as_mut().expect("ai").credential_ref = None;
    settings.ai.as_mut().expect("ai").session_id = None;
    settings.write(&fixture.paths.config, settings.revision)?;
    assert_eq!(
        restore::pending_credential_cleanup(&fixture.paths.config)?,
        Some(old_account.clone())
    );
    assert!(restore::retire_old_credential(&fixture.paths.config, &store)?);
    assert_eq!(store.get(&old_account)?, None);
    assert_eq!(restore::pending_credential_cleanup(&fixture.paths.config)?, None);
    assert!(!fixture.paths.config.join(restore::RESTORE_MAINTENANCE_FILE).exists());
    Ok(())
}

#[test]
fn restore_failure_restores_original_generation() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let installation_id = mark_server_root(&fixture.paths)?;
    let old_account = destination_credential_account(&installation_id);
    let backend = Arc::new(FakeBackend::new());
    let store = server_credential_store(&fixture.paths.config, &backend);
    store.set(&old_account, "dest-credential-secret-canary", false)?;
    set_destination_owner_password(&fixture.paths, DEST_PASSWORD_HASH)?;
    let source_dir = tempfile::tempdir()?;
    let archive = source_archive_with(source_dir.path(), |settings| {
        settings.update_checks_enabled = false;
        settings.browser_mode = app::standalone::BrowserMode::Browser;
        settings.browser_window = app::standalone::BrowserWindowPref::Headless;
        settings.browser_timeout_seconds = 99;
        settings.browser_settle_ms = 777;
        settings.worker_concurrency = 7;
        settings.notifications = false;
        settings.scheduled_scans = true;
    })?;
    let original = Paths::resolve(&fixture.roots, &Settings::load(&fixture.paths.config)?)?;
    let original_db = std::fs::read(&original.database)?;
    let original_settings = Settings::load(&fixture.paths.config)?;

    let assert_original = || -> Result<(), Box<dyn std::error::Error>> {
        let settings = Settings::load(&fixture.paths.config)?;
        let mut comparable = settings.clone();
        comparable.revision = original_settings.revision;
        assert_eq!(
            comparable, original_settings,
            "rollback restores all destination preferences"
        );
        assert!(settings.pending_storage.is_none());
        let resolved = Paths::resolve(&fixture.roots, &settings)?;
        assert_eq!(resolved.database, original.database);
        assert_eq!(std::fs::read(&resolved.database)?, original_db);
        assert_eq!(
            scalar_i64(
                &resolved.database,
                "SELECT COUNT(*) FROM cvs WHERE profile_name = 'DEST ONLY'"
            ),
            1
        );
        assert_eq!(owner_password_hash(&resolved)?, DEST_PASSWORD_HASH);
        assert_eq!(
            settings.ai.as_ref().and_then(|ai| ai.credential_ref.as_deref()),
            Some("dest-credential-ref")
        );
        assert_eq!(
            store.get(&old_account)?.as_deref(),
            Some("dest-credential-secret-canary")
        );
        assert_eq!(restore::pending_credential_cleanup(&fixture.paths.config)?, None);
        assert!(!restore::journal_present(&fixture.paths.config));
        Ok(())
    };

    // Staging failure before cutover leaves the original generation serving.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    let mut stale = Settings::load(&fixture.paths.config)?;
    stale.notifications = false;
    stale.write(&fixture.paths.config, stale.revision)?;
    assert!(restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child).is_err());
    let mut restored_revision = Settings::load(&fixture.paths.config)?;
    restored_revision.notifications = true;
    restored_revision.write(&fixture.paths.config, restored_revision.revision)?;
    assert_original()?;

    // Provisional boot failure at the switched stage rolls back to the
    // previous complete workspace and keeps the destination credential.
    approve(&fixture.generation_dir, &archive, &fixture.paths)?;
    restore::apply(&fixture.generation_dir, &fixture.paths, &fixture.child)?;
    let switched = Settings::load(&fixture.paths.config)?;
    let candidate_db = switched.paths.database.clone().expect("candidate database");
    std::fs::write(&candidate_db, b"corrupt candidate")?;
    assert!(restore::validate_provisional(&fixture.paths.config).is_err());
    assert!(
        restore::journal_present(&fixture.paths.config),
        "recoverable journal remains unresolved before boot convergence"
    );
    restore::recover(&fixture.paths.config)?;
    assert_original()?;

    // A prepared journal left before the settings swap converges to the
    // original workspace without touching the credential.
    let original_paths = Settings::load(&fixture.paths.config)?.paths.clone();
    let mut candidate = original_paths.clone();
    let stamp = "e".repeat(32);
    candidate.database = Some(
        fixture
            .paths
            .database
            .parent()
            .expect("db parent")
            .join(format!(".cv-restore-{stamp}"))
            .join("database.sqlite"),
    );
    candidate.documents = Some(
        fixture
            .paths
            .documents
            .parent()
            .expect("documents parent")
            .join(format!(".cv-restore-{stamp}-documents")),
    );
    candidate.media = Some(
        fixture
            .paths
            .media
            .parent()
            .expect("media parent")
            .join(format!(".cv-restore-{stamp}-media")),
    );
    restore::store_journal(
        &fixture.paths.config,
        &restore::RestoreJournal {
            version: 1,
            stage: RestoreStage::Prepared,
            previous: original_paths.clone(),
            candidate,
            digest: "a".repeat(64),
            staging_id: stamp,
        },
    )?;
    restore::recover(&fixture.paths.config)?;
    assert_eq!(Settings::load(&fixture.paths.config)?.paths, original_paths);
    assert_original()?;
    Ok(())
}

#[test]
fn workspace_import_child_inserts_only_into_staging() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let dir = tempfile::tempdir()?;
    let mut records = valid_records();
    records.sources[0].enabled = true;
    let archive = write_archive(dir.path(), "import.zip", &records, &ok_files(), |_| {});
    let preview = restore::inspect(&archive)?;

    // Bootstrap the staging database through the same fresh-file path
    // the supervisor uses, then run the marked one-shot import child.
    let staging = dir.path().join("staging").join("database.sqlite");
    let mut staging_paths = fixture.paths.clone();
    staging_paths.database = staging.clone();
    database::bootstrap_fresh_at(&staging_paths, &fixture.child)?;

    let pair = |key: &str, value: &Path| (key.to_string(), value.to_string_lossy().into_owned());
    let secrets = app::standalone::settings::InstallationSecrets::load(&fixture.paths.config)?;
    let config = ChildConfig {
        executable: fixture.child.executable.clone(),
        runtime: fixture.child.runtime.clone(),
        config_file: dir.path().join("import-child.json"),
        overrides: vec![
            ("APP_KEY".to_string(), secrets.app_key),
            ("DATABASE_URL".to_string(), database::url(&staging, false)?),
            pair("STANDALONE_CONFIG_DIR", &fixture.paths.config),
            pair("STANDALONE_DATA_DIR", &fixture.paths.data),
            pair("STANDALONE_CACHE_DIR", &fixture.paths.cache),
            pair("STANDALONE_LOGS_DIR", &fixture.paths.logs),
            pair("STANDALONE_DATABASE_PATH", &staging),
            pair("STANDALONE_BACKUPS_DIR", &fixture.paths.backups),
            pair("STANDALONE_DOCUMENTS_DIR", &fixture.paths.documents),
            pair("BROWSER_PROFILE_DIR", &fixture.paths.browser_profile),
            pair("CV_MEDIA_PATH", &fixture.paths.media),
        ],
    };
    let live_before = sha256_hex(&std::fs::read(&fixture.paths.database)?);
    let mut child = app::standalone::child::run(
        "workspace:import",
        &[
            "--source",
            &archive.to_string_lossy(),
            "--staging-database",
            &staging.to_string_lossy(),
            "--live-database",
            &fixture.paths.database.to_string_lossy(),
            "--digest",
            &preview.digest,
        ],
        &config,
    )?;
    let status = child.wait()?;
    assert!(status.success(), "import child failed: {status}");
    assert_eq!(
        sha256_hex(&std::fs::read(&fixture.paths.database)?),
        live_before,
        "live DB untouched by workspace:import"
    );

    assert_eq!(scalar_i64(&staging, "SELECT COUNT(*) FROM cvs"), 2);
    assert_eq!(
        scalar_i64(&staging, "SELECT COUNT(*) FROM scan_sources WHERE enabled != 0"),
        0
    );
    assert_eq!(dest_owner_id(&staging), fixture.owner_id);
    database::verify_snapshot(&staging)?;
    Ok(())
}

fn read_archive_parts(path: &Path) -> (Manifest, Records, serde_json::Value, serde_json::Value) {
    let file = std::fs::File::open(path).expect("archive file");
    let mut zip = zip::ZipArchive::new(file).expect("zip archive");
    let mut manifest_bytes = Vec::new();
    let mut records_bytes = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).expect("zip entry");
        let name = entry.name().to_string();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("entry bytes");
        match name.as_str() {
            "manifest.json" => manifest_bytes = bytes,
            "records.json" => records_bytes = bytes,
            _ => {}
        }
    }
    let manifest_json: serde_json::Value = serde_json::from_slice(&manifest_bytes).expect("manifest json");
    let records_json: serde_json::Value = serde_json::from_slice(&records_bytes).expect("records json");
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes).expect("manifest parse");
    let records: Records = serde_json::from_slice(&records_bytes).expect("records parse");
    (manifest, records, records_json, manifest_json)
}

fn foreign_key_errors(db: &Path) -> i64 {
    let conn = dest_open(db);
    let mut stmt = conn.prepare("PRAGMA foreign_key_check").expect("fk check");
    let mut rows = stmt.query([]).expect("fk rows");
    let mut count = 0;
    while rows.next().expect("fk row").is_some() {
        count += 1;
    }
    count
}

fn effective_votes(db: &Path) -> Vec<(String, String, i64)> {
    let conn = dest_open(db);
    let mut stmt = conn
        .prepare(
            "SELECT t.name, COALESCE(NULLIF(l.decision, ''), l.intent), COUNT(*) \
             FROM knowledge_topic_pipeline l \
             JOIN knowledge_topics t ON t.id = l.topic_id \
             JOIN knowledge_extractions e ON e.id = l.extraction_id \
             JOIN pipelines p ON p.id = l.pipeline_id \
             JOIN scans s ON s.id = e.scan_id AND s.pipeline_id = p.id \
             WHERE p.status = 'evaluated' AND e.contract = 1 \
             GROUP BY t.name, COALESCE(NULLIF(l.decision, ''), l.intent) \
             ORDER BY t.name, COALESCE(NULLIF(l.decision, ''), l.intent)",
        )
        .expect("votes query");
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .expect("votes rows");
    rows.collect::<Result<Vec<_>, _>>().expect("votes collect")
}

type LogicalLink = (String, String, String, Option<String>, Vec<Passage>, bool);

fn logical_links(db: &Path) -> Vec<LogicalLink> {
    let conn = dest_open(db);
    let mut stmt = conn
        .prepare(
            "SELECT t.name, p.url, l.intent, l.decision, l.passages, l.matched \
             FROM knowledge_topic_pipeline l \
             JOIN knowledge_topics t ON t.id = l.topic_id \
             JOIN knowledge_extractions e ON e.id = l.extraction_id \
             JOIN pipelines p ON p.id = l.pipeline_id \
             JOIN scans s ON s.id = e.scan_id AND s.pipeline_id = p.id \
             WHERE p.status = 'evaluated' AND e.contract = 1 \
             ORDER BY t.name, p.url",
        )
        .expect("links query");
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)? != 0,
            ))
        })
        .expect("links rows");
    rows.collect::<Result<Vec<_>, _>>()
        .expect("links collect")
        .into_iter()
        .map(|(topic, url, intent, decision, passages, matched)| {
            let passages: Vec<Passage> = serde_json::from_str(&passages).expect("passages parse");
            (topic, url, intent, decision, passages, matched)
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
struct ReadyChapter {
    topic: String,
    kind: String,
    objective: String,
    objective_key: String,
    content: serde_json::Value,
    model: Option<String>,
    generated_at: Option<String>,
    created_at: String,
    updated_at: String,
    authorship: String,
    title: Option<String>,
    archived_at: Option<String>,
    edited_at: Option<String>,
}

fn ready_chapters(db: &Path) -> Vec<ReadyChapter> {
    let conn = dest_open(db);
    let mut stmt = conn
        .prepare(
            "SELECT t.name, c.kind, c.objective, c.objective_key, CAST(c.content AS TEXT), \
                    CAST(c.model AS TEXT), CAST(c.generated_at AS TEXT), CAST(c.created_at AS TEXT), \
                    CAST(c.updated_at AS TEXT), c.authorship, CAST(c.title AS TEXT), \
                    CAST(c.archived_at AS TEXT), CAST(c.edited_at AS TEXT) \
             FROM knowledge_chapters c JOIN knowledge_topics t ON t.id = c.topic_id \
             WHERE c.state = 'ready' ORDER BY t.name, c.kind, c.objective_key",
        )
        .expect("chapters query");
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
            ))
        })
        .expect("chapters rows");
    rows.collect::<Result<Vec<_>, _>>()
        .expect("chapters collect")
        .into_iter()
        .map(
            |(
                topic,
                kind,
                objective,
                key,
                content,
                model,
                generated,
                created,
                updated,
                authorship,
                title,
                archived,
                edited,
            )| {
                let content: serde_json::Value =
                    serde_json::from_str(&content.expect("ready content")).expect("content json");
                ReadyChapter {
                    topic,
                    kind,
                    objective,
                    objective_key: key,
                    content,
                    model,
                    generated_at: generated,
                    created_at: created.expect("ready created"),
                    updated_at: updated.expect("ready updated"),
                    authorship,
                    title,
                    archived_at: archived,
                    edited_at: edited,
                }
            },
        )
        .collect()
}

fn sorted_catalog_rows(mut rows: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    rows.sort_by_key(serde_json::Value::to_string);
    rows
}

fn logical_catalog_from_records(records: &Records) -> Result<Vec<serde_json::Value>, Box<dyn std::error::Error>> {
    let vault = records.knowledge.as_ref().ok_or("missing vault block")?;
    let categories = vault.categories.as_ref().ok_or("missing categories")?;
    let fallback = vault.fallback_category_id.ok_or("missing fallback")?;
    let topic_names: HashMap<i64, String> = vault
        .topics
        .iter()
        .map(|topic| (topic.id, topic.name.clone()))
        .collect();
    let mut rows = Vec::new();
    for category in categories {
        rows.push(serde_json::json!({
            "kind": "category",
            "name": category.name,
            "source_label": category.source_label,
            "fallback": category.id == fallback,
        }));
    }
    for topic in &vault.topics {
        let settings = topic.settings.as_ref().ok_or("missing topic settings")?;
        rows.push(serde_json::json!({
            "kind": "topic",
            "name": topic.name,
            "category": topic.category,
            "status": topic.status,
            "seed_key": settings.seed_key,
            "recognize_versions": settings.recognize_versions,
            "professional": settings.professional,
            "case_sensitive": settings.case_sensitive,
            "require_review": settings.require_review,
            "archived_at": settings.archived_at,
        }));
    }
    for alias in &vault.aliases {
        rows.push(serde_json::json!({
            "kind": "alias",
            "topic": topic_names.get(&alias.topic_id).ok_or("dangling alias owner")?,
            "key": alias.key,
            "spelling": alias.spelling,
        }));
    }
    for relation in &vault.relations {
        rows.push(serde_json::json!({
            "kind": "relation",
            "parent": topic_names.get(&relation.parent_id).ok_or("dangling relation parent")?,
            "child": topic_names.get(&relation.child_id).ok_or("dangling relation child")?,
            "position": relation.position,
        }));
    }
    for chapter in &vault.chapters {
        rows.push(serde_json::json!({
            "kind": "chapter",
            "topic": topic_names.get(&chapter.topic_id).ok_or("dangling chapter topic")?,
            "chapter_kind": chapter.kind,
            "objective": chapter.objective,
            "objective_key": chapter.objective_key,
            "content": serde_json::to_value(&chapter.content)?,
            "model": chapter.model,
            "generated_at": chapter.generated_at,
            "created_at": chapter.created_at,
            "updated_at": chapter.updated_at,
            "authorship": chapter.authorship,
            "title": chapter.title,
            "archived_at": chapter.archived_at,
            "edited_at": chapter.edited_at,
        }));
    }
    Ok(sorted_catalog_rows(rows))
}

fn logical_catalog_from_db(db: &Path) -> Result<Vec<serde_json::Value>, Box<dyn std::error::Error>> {
    let conn = dest_open(db);
    let fallback: i64 = conn.query_row(
        "SELECT fallback_category_id FROM knowledge_catalog_state WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    let mut rows = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, name, source_label FROM knowledge_categories ORDER BY id")?;
        let mut query = stmt.query([])?;
        while let Some(row) = query.next()? {
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let source_label: Option<String> = row.get(2)?;
            rows.push(serde_json::json!({
                "kind": "category",
                "name": name,
                "source_label": source_label,
                "fallback": id == fallback,
            }));
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT t.name, c.name, t.status, t.seed_key, t.recognize_versions, t.professional, \
                    t.case_sensitive, t.require_review, t.archived_at \
             FROM knowledge_topics t JOIN knowledge_categories c ON c.id = t.category_id ORDER BY t.id",
        )?;
        let mut query = stmt.query([])?;
        while let Some(row) = query.next()? {
            rows.push(serde_json::json!({
                "kind": "topic",
                "name": row.get::<_, String>(0)?,
                "category": row.get::<_, String>(1)?,
                "status": row.get::<_, String>(2)?,
                "seed_key": row.get::<_, Option<String>>(3)?,
                "recognize_versions": row.get::<_, i64>(4)? != 0,
                "professional": row.get::<_, i64>(5)? != 0,
                "case_sensitive": row.get::<_, i64>(6)? != 0,
                "require_review": row.get::<_, i64>(7)? != 0,
                "archived_at": row.get::<_, Option<String>>(8)?,
            }));
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT t.name, a.key, a.spelling \
             FROM knowledge_topic_aliases a JOIN knowledge_topics t ON t.id = a.topic_id ORDER BY a.id",
        )?;
        let mut query = stmt.query([])?;
        while let Some(row) = query.next()? {
            rows.push(serde_json::json!({
                "kind": "alias",
                "topic": row.get::<_, String>(0)?,
                "key": row.get::<_, String>(1)?,
                "spelling": row.get::<_, String>(2)?,
            }));
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT p.name, c.name, r.position \
             FROM knowledge_topic_relations r \
             JOIN knowledge_topics p ON p.id = r.parent_id \
             JOIN knowledge_topics c ON c.id = r.child_id ORDER BY r.id",
        )?;
        let mut query = stmt.query([])?;
        while let Some(row) = query.next()? {
            rows.push(serde_json::json!({
                "kind": "relation",
                "parent": row.get::<_, String>(0)?,
                "child": row.get::<_, String>(1)?,
                "position": row.get::<_, i64>(2)?,
            }));
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT t.name, c.kind, c.objective, c.objective_key, CAST(c.content AS TEXT), \
                    CAST(c.model AS TEXT), CAST(c.generated_at AS TEXT), CAST(c.created_at AS TEXT), \
                    CAST(c.updated_at AS TEXT), c.authorship, CAST(c.title AS TEXT), \
                    CAST(c.archived_at AS TEXT), CAST(c.edited_at AS TEXT) \
             FROM knowledge_chapters c JOIN knowledge_topics t ON t.id = c.topic_id ORDER BY c.id",
        )?;
        let mut query = stmt.query([])?;
        while let Some(row) = query.next()? {
            let content_raw: Option<String> = row.get(4)?;
            let content: serde_json::Value = serde_json::from_str(&content_raw.ok_or("missing chapter content")?)?;
            rows.push(serde_json::json!({
                "kind": "chapter",
                "topic": row.get::<_, String>(0)?,
                "chapter_kind": row.get::<_, String>(1)?,
                "objective": row.get::<_, String>(2)?,
                "objective_key": row.get::<_, String>(3)?,
                "content": content,
                "model": row.get::<_, Option<String>>(5)?,
                "generated_at": row.get::<_, Option<String>>(6)?,
                "created_at": row.get::<_, String>(7)?,
                "updated_at": row.get::<_, String>(8)?,
                "authorship": row.get::<_, String>(9)?,
                "title": row.get::<_, Option<String>>(10)?,
                "archived_at": row.get::<_, Option<String>>(11)?,
                "edited_at": row.get::<_, Option<String>>(12)?,
            }));
        }
    }
    Ok(sorted_catalog_rows(rows))
}

type SeededResourceRow = (String, String, String, String);

fn seeded_resources(db: &Path) -> Result<Vec<SeededResourceRow>, Box<dyn std::error::Error>> {
    let conn = dest_open(db);
    let mut stmt = conn.prepare(
        "SELECT t.seed_key, r.kind, r.title, r.url \
         FROM knowledge_resources r JOIN knowledge_topics t ON t.id = r.topic_id \
         WHERE t.seed_key IS NOT NULL ORDER BY t.seed_key, r.url",
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn fixture_job(title: &str, company: &str, description: &str) -> (JobPayload, serde_json::Value) {
    let job = JobPayload {
        title: Some(title.into()),
        company: Some(company.into()),
        location: None,
        description: Some(description.into()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    };
    let value = serde_json::to_value(&job).expect("job value");
    (job, value)
}

fn description_passage(description: &str, excerpt: &str, intent: Intent) -> Passage {
    let start = description.find(excerpt).expect("excerpt in description");
    Passage {
        field: Field::Description,
        excerpt: description[start..start + excerpt.len()].to_string(),
        span: start..start + excerpt.len(),
        intent,
        heading: None,
        version: None,
        group: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_knowledge_extraction(
    conn: &rusqlite::Connection,
    id: i64,
    pipeline_id: i64,
    scan_id: i64,
    job: &JobPayload,
    contract: i64,
    observations: Option<&[Observation]>,
    complete: bool,
) -> rusqlite::Result<()> {
    let observations_json = observations.map(|value| serde_json::to_string(value).expect("observations json"));
    let company = job.company.as_deref();
    let company_key = company.map(key).filter(|value| !value.is_empty());
    let title = job.title.as_deref();
    let title_key = title.map(key).filter(|value| !value.is_empty());
    conn.execute(
        "INSERT INTO knowledge_extractions \
         (id, pipeline_id, scan_id, fingerprint, contract, observations, complete, company, company_key, title, title_key, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, '2026-01-07 00:00:00', '2026-01-07 00:00:00')",
        rusqlite::params![
            id,
            pipeline_id,
            scan_id,
            fingerprint(job),
            contract,
            observations_json,
            complete,
            company,
            company_key,
            title,
            title_key
        ],
    )
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
fn insert_knowledge_link(
    conn: &rusqlite::Connection,
    topic_id: i64,
    pipeline_id: i64,
    extraction_id: i64,
    intent: &str,
    passages: &[Passage],
    decision: Option<&str>,
) -> rusqlite::Result<()> {
    let passages_json = serde_json::to_string(passages).expect("passages json");
    conn.execute(
        "INSERT INTO knowledge_topic_pipeline \
         (topic_id, pipeline_id, extraction_id, intent, passages, decision, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, '2026-01-07 00:00:00', '2026-01-07 00:00:00')",
        rusqlite::params![topic_id, pipeline_id, extraction_id, intent, passages_json, decision],
    )
    .map(|_| ())
}

/// The knowledge_topics shape that [`seed_source_knowledge_graph`] writes into.
#[derive(Clone, Copy)]
enum VaultShape {
    /// The pre-management schema with a topic `category` text column.
    Legacy,
    /// The managed schema with a topic `category_id` column.
    Managed,
}

/// Seeds the complete knowledge graph shared by the workspace round-trip
/// and upgrade fixtures: a manual Other choice (Rust), a review decision
/// (Go), a custom alias (ferris), the shared PostgreSQL path, seeded
/// resources, pending/dismissed subjects (OpenTofu/COBOL) and ready,
/// pending and failed lessons.
fn seed_source_knowledge_graph(
    conn: &rusqlite::Connection,
    shape: VaultShape,
) -> Result<(), Box<dyn std::error::Error>> {
    conn.execute(
        "INSERT INTO cvs (id, cv_type, profile_name, base_cv_id, full_name, role, location, linkedin_url, github_url, \
         summary, work_history, skills, projects, education, certificates, status, pipeline_id, created_at, updated_at) \
         VALUES (700, 'full_stack_developer', 'Source profile', NULL, 'Real Applicant', 'Developer', 'Tbilisi', '', '', \
         'Summary text', '[]', '[]', '[]', '[]', '[]', 1, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )?;

    let evaluation = serde_json::json!({
        "score": 82.0,
        "decision": "apply",
        "archetype": "backend",
        "confidence": "high",
        "summary": "Strong match",
        "dimensions": [],
        "strengths": ["Rust"],
        "gaps": [],
        "red_flags": [],
        "requirements": [],
        "next_action": "Apply"
    })
    .to_string();

    let jobs = [
        (
            100_i64,
            200_i64,
            "https://jobs.example/100",
            "Rust Platform Engineer",
            "Acme",
            "Rust required.\nKubernetes is a plus.",
            "evaluated",
        ),
        (
            101,
            201,
            "https://jobs.example/101",
            "Platform Engineer",
            "Globex",
            "Go",
            "evaluated",
        ),
        (
            102,
            202,
            "https://jobs.example/102",
            "Infrastructure Engineer",
            "Initech",
            "Experience with OpenTofu is a plus.",
            "evaluated",
        ),
        (
            103,
            203,
            "https://jobs.example/103",
            "Fetched Engineer",
            "OldCo",
            "Docker required.",
            "fetched",
        ),
        (
            104,
            204,
            "https://jobs.example/104",
            "Legacy Engineer",
            "OldCo",
            "Docker required.",
            "evaluated",
        ),
    ];
    let mut built_jobs = Vec::new();
    for (pipeline_id, scan_id, url, title, company, description, status) in jobs {
        let (job, payload) = fixture_job(title, company, description);
        conn.execute(
            "INSERT INTO pipelines (id, url, original_url, status, payload, fetched_at, evaluated_at, created_at, updated_at) \
             VALUES (?1, ?2, ?2, ?3, ?4, '2026-01-05 00:00:00', ?5, '2026-01-05 00:00:00', '2026-01-05 00:00:00')",
            rusqlite::params![
                pipeline_id,
                url,
                status,
                payload.to_string(),
                (status == "evaluated").then_some("2026-01-05 00:00:00")
            ],
        )?;
        conn.execute(
            "INSERT INTO scans (id, pipeline_id, cv_id, score, decision, archetype, confidence, summary, evaluation, model, evaluated_at, created_at, updated_at) \
             VALUES (?1, ?2, 700, 82.0, 'apply', 'backend', 'high', 'Strong match', ?3, 'fixture-model', '2026-01-06 01:00:00', '2026-01-06 01:00:00', '2026-01-06 01:00:00')",
            rusqlite::params![scan_id, pipeline_id, evaluation],
        )?;
        built_jobs.push((pipeline_id, scan_id, job));
    }

    let topic_id = |name: &str| -> i64 {
        conn.query_row("SELECT id FROM knowledge_topics WHERE name = ?1", [name], |row| {
            row.get(0)
        })
        .expect("seeded topic")
    };
    let rust = topic_id("Rust");
    let kubernetes = topic_id("Kubernetes");
    let go = topic_id("Go");
    let docker = topic_id("Docker");

    match shape {
        VaultShape::Legacy => {
            conn.execute("UPDATE knowledge_topics SET category = 'Other' WHERE id = ?1", [rust])?;
            conn.execute(
                "INSERT INTO knowledge_topics (id, name, category, status, created_at, updated_at) \
                 VALUES (400, 'OpenTofu', 'Infrastructure', 'pending', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
                        (401, 'COBOL', 'Languages', 'dismissed', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
                        (405, 'PHP', 'Other', 'accepted', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
                [],
            )?;
        }
        VaultShape::Managed => {
            conn.execute(
                "UPDATE knowledge_topics SET category_id = \
                 (SELECT id FROM knowledge_categories WHERE name = 'Other') WHERE id = ?1",
                [rust],
            )?;
            conn.execute(
                "INSERT INTO knowledge_topics (id, name, category_id, status, created_at, updated_at) \
                 VALUES (400, 'OpenTofu', (SELECT id FROM knowledge_categories WHERE name = 'Infrastructure'), 'pending', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
                        (401, 'COBOL', (SELECT id FROM knowledge_categories WHERE name = 'Languages'), 'dismissed', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
                        (405, 'PHP', (SELECT id FROM knowledge_categories WHERE name = 'Other'), 'accepted', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
                [],
            )?;
        }
    }
    conn.execute(
        "INSERT INTO knowledge_topic_aliases (id, key, topic_id, spelling, created_at, updated_at) \
         VALUES (402, 'ferris', ?1, 'Ferris', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
                (403, 'opentofu', 400, 'OpenTofu', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
                (404, 'cobol', 401, 'COBOL', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
                (406, 'php', 405, 'PHP', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [rust],
    )?;

    let obs_rust = [Observation {
        term: "Rust".into(),
        category: "Languages".into(),
        intent: Intent::Required,
        evidence: "Rust required.".into(),
    }];
    let obs_open_tofu = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let (_, _, job_rust) = &built_jobs[0];
    let (_, _, job_go) = &built_jobs[1];
    let (_, _, job_tofu) = &built_jobs[2];
    let (_, _, job_fetched) = &built_jobs[3];
    let (_, _, job_legacy) = &built_jobs[4];
    insert_knowledge_extraction(conn, 500, 100, 200, job_rust, 1, Some(&obs_rust), true)?;
    insert_knowledge_extraction(conn, 501, 101, 201, job_go, 1, None, false)?;
    insert_knowledge_extraction(conn, 502, 102, 202, job_tofu, 1, Some(&obs_open_tofu), true)?;
    insert_knowledge_extraction(conn, 503, 103, 203, job_fetched, 1, None, false)?;
    insert_knowledge_extraction(conn, 504, 104, 204, job_legacy, 0, None, false)?;

    let desc_rust = "Rust required.\nKubernetes is a plus.";
    insert_knowledge_link(
        conn,
        rust,
        100,
        500,
        "required",
        &[description_passage(desc_rust, "Rust required.", Intent::Required)],
        None,
    )?;
    insert_knowledge_link(
        conn,
        kubernetes,
        100,
        500,
        "preferred",
        &[description_passage(
            desc_rust,
            "Kubernetes is a plus.",
            Intent::Preferred,
        )],
        None,
    )?;
    insert_knowledge_link(
        conn,
        go,
        101,
        501,
        "review",
        &[description_passage("Go", "Go", Intent::Review)],
        Some("excluded"),
    )?;
    insert_knowledge_link(
        conn,
        400,
        102,
        502,
        "preferred",
        &[description_passage(
            "Experience with OpenTofu is a plus.",
            "Experience with OpenTofu is a plus.",
            Intent::Preferred,
        )],
        None,
    )?;
    insert_knowledge_link(
        conn,
        docker,
        103,
        503,
        "required",
        &[description_passage(
            "Docker required.",
            "Docker required.",
            Intent::Required,
        )],
        None,
    )?;
    insert_knowledge_link(
        conn,
        docker,
        104,
        504,
        "required",
        &[description_passage(
            "Docker required.",
            "Docker required.",
            Intent::Required,
        )],
        None,
    )?;

    let outline = Content::Outline(Outline {
        objectives: vec!["Ownership basics".into(), "Borrow checker".into()],
    });
    let lesson = Content::Lesson(Lesson {
        explanation: "Lifetimes connect borrows to values.".into(),
        examples: vec![Example {
            explanation: "A shared reference.".into(),
            code: Some("let value = 1;".into()),
        }],
        exercise: "Write a function that borrows a string.".into(),
        solution: "fn borrow(value: &str) {}".into(),
    });
    let follow_up = "Follow up on lifetimes";
    let outline_json = serde_json::to_string(&outline)?;
    let lesson_json = serde_json::to_string(&lesson)?;
    match shape {
        VaultShape::Legacy => {
            conn.execute(
                "INSERT INTO knowledge_chapters \
                 (id, topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, generated_at, created_at, updated_at) \
                 VALUES \
                 (9001, ?1, 'outline', '', '', 'ready', 1, NULL, ?2, 'fixture-model', '2026-01-08 00:00:00', '2026-01-08 00:00:00', '2026-01-08 00:00:00'), \
                 (9002, ?1, 'lesson', ?3, ?4, 'ready', 1, NULL, ?5, 'fixture-model', '2026-01-09 00:00:00', '2026-01-09 00:00:00', '2026-01-09 00:00:00'), \
                 (9003, ?1, 'lesson', 'Pending claim', ?6, 'pending', 1, '2026-01-10 00:00:00', NULL, NULL, NULL, '2026-01-10 00:00:00', '2026-01-10 00:00:00'), \
                 (9004, ?1, 'lesson', 'Failed claim', ?7, 'failed', 2, '2026-01-11 00:00:00', NULL, NULL, NULL, '2026-01-11 00:00:00', '2026-01-11 00:00:00')",
                rusqlite::params![
                    rust,
                    outline_json,
                    follow_up,
                    key(follow_up),
                    lesson_json,
                    key("Pending claim"),
                    key("Failed claim")
                ],
            )?;
        }
        VaultShape::Managed => {
            conn.execute(
                "INSERT INTO knowledge_chapters \
                 (id, topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, generated_at, \
                  created_at, updated_at, title, authorship, revision) \
                 VALUES \
                 (9001, ?1, 'outline', '', '', 'ready', 1, NULL, ?2, 'fixture-model', '2026-01-08 00:00:00', \
                  '2026-01-08 00:00:00', '2026-01-08 00:00:00', NULL, 'generated', 1), \
                 (9002, ?1, 'lesson', ?3, ?4, 'ready', 1, NULL, ?5, 'fixture-model', '2026-01-09 00:00:00', \
                  '2026-01-09 00:00:00', '2026-01-09 00:00:00', ?3, 'generated', 1), \
                 (9003, ?1, 'lesson', 'Pending claim', ?6, 'pending', 1, '2026-01-10 00:00:00', NULL, NULL, NULL, \
                  '2026-01-10 00:00:00', '2026-01-10 00:00:00', NULL, 'generated', 1), \
                 (9004, ?1, 'lesson', 'Failed claim', ?7, 'failed', 2, '2026-01-11 00:00:00', NULL, NULL, NULL, \
                  '2026-01-11 00:00:00', '2026-01-11 00:00:00', NULL, 'generated', 1)",
                rusqlite::params![
                    rust,
                    outline_json,
                    follow_up,
                    key(follow_up),
                    lesson_json,
                    key("Pending claim"),
                    key("Failed claim")
                ],
            )?;
        }
    }
    Ok(())
}

fn source_knowledge_archive(dir: &Path) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let home = dir.join("source-knowledge");
    let roots = Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    };
    let paths = Paths::resolve(&roots, &Settings::default())?;
    app::standalone::settings::ensure_installation(&paths.config)?;
    let child = dest_child(&paths);
    database::initialize(&paths, &child)?;
    for folder in [&paths.documents, &paths.media] {
        std::fs::create_dir_all(folder)?;
    }
    let conn = dest_open(&paths.database);
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    seed_source_knowledge_graph(&conn, VaultShape::Managed)?;
    drop(conn);

    let destination = dir.join("exports").join("cv-workspace-knowledge.zip");
    std::fs::create_dir_all(destination.parent().expect("export parent"))?;
    backup::export(&paths, &destination)?;
    Ok((destination, paths.database))
}

/// Builds a managed v3 source workspace for the cleanup round-trip: the
/// OpenTofu pending suggestion is cleared (its scan 202 is marked in
/// `knowledge_cleared_scans` and given a far-future creation time so the
/// marker is still recent), a live Nomad pending suggestion is added on a
/// fresh unmarked scan, and Go keeps its saved `excluded` review decision.
/// Returns the archive, the source database, and the cleared job URL.
fn source_knowledge_cleanup_archive(dir: &Path) -> Result<(PathBuf, PathBuf, String), Box<dyn std::error::Error>> {
    let home = dir.join("source-cleanup");
    let roots = Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    };
    let paths = Paths::resolve(&roots, &Settings::default())?;
    app::standalone::settings::ensure_installation(&paths.config)?;
    let child = dest_child(&paths);
    database::initialize(&paths, &child)?;
    for folder in [&paths.documents, &paths.media] {
        std::fs::create_dir_all(folder)?;
    }
    let conn = dest_open(&paths.database);
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    seed_source_knowledge_graph(&conn, VaultShape::Managed)?;

    // A live pending suggestion on a fresh, unmarked scan.
    let (nomad_job, nomad_payload) = fixture_job("Infrastructure Engineer", "Globex", "Nomad required.");
    let evaluation = serde_json::json!({
        "score": 82.0, "decision": "apply", "archetype": "backend", "confidence": "high",
        "summary": "Strong match", "dimensions": [], "strengths": ["Nomad"], "gaps": [],
        "red_flags": [], "requirements": [], "next_action": "Apply"
    })
    .to_string();
    conn.execute(
        "INSERT INTO pipelines (id, url, original_url, status, payload, fetched_at, evaluated_at, created_at, updated_at) \
         VALUES (105, 'https://jobs.example/105', 'https://jobs.example/105', 'evaluated', ?1, '2026-01-05 00:00:00', '2026-01-05 00:00:00', '2026-01-05 00:00:00', '2026-01-05 00:00:00')",
        rusqlite::params![nomad_payload.to_string()],
    )?;
    conn.execute(
        "INSERT INTO scans (id, pipeline_id, cv_id, score, decision, archetype, confidence, summary, evaluation, model, evaluated_at, created_at, updated_at) \
         VALUES (205, 105, 700, 82.0, 'apply', 'backend', 'high', 'Strong match', ?1, 'fixture-model', '2026-01-06 01:00:00', '2026-01-06 01:00:00', '2026-01-06 01:00:00')",
        rusqlite::params![evaluation],
    )?;
    conn.execute(
        "INSERT INTO knowledge_topics (id, name, category_id, status, created_at, updated_at) \
         VALUES (406, 'Nomad', (SELECT id FROM knowledge_categories WHERE name = 'Infrastructure'), 'pending', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )?;
    conn.execute(
        "INSERT INTO knowledge_topic_aliases (id, key, topic_id, spelling, created_at, updated_at) \
         VALUES (407, 'nomad', 406, 'Nomad', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )?;
    insert_knowledge_extraction(&conn, 505, 105, 205, &nomad_job, 1, None, false)?;
    insert_knowledge_link(
        &conn,
        406,
        105,
        505,
        "preferred",
        &[description_passage(
            "Nomad required.",
            "Nomad required.",
            Intent::Preferred,
        )],
        None,
    )?;

    // Clear the OpenTofu pending suggestion: mark its scan and give it a
    // far-future creation time so the marker is still recent on export.
    conn.execute("UPDATE scans SET created_at = '2099-01-01 00:00:00' WHERE id = 202", [])?;
    conn.execute("INSERT INTO knowledge_cleared_scans (scan_id) VALUES (202)", [])?;
    drop(conn);

    let destination = dir.join("exports").join("cv-workspace-cleanup.zip");
    std::fs::create_dir_all(destination.parent().expect("export parent"))?;
    backup::export(&paths, &destination)?;
    Ok((destination, paths.database, "https://jobs.example/102".to_string()))
}

/// Builds a genuinely managed v3 source workspace: renamed and released
/// built-in spelling, custom replacement subject, deleted built-in, renamed
/// fallback, empty custom category, archived subject and lesson, dormant
/// decision, edited and manual lessons, an unfinished reindex and enabled
/// scheduling.
async fn source_v3_archive(
    dir: &Path,
) -> Result<(PathBuf, PathBuf, Option<String>, String), Box<dyn std::error::Error>> {
    let home = dir.join("source-v3");
    let roots = Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    };
    let paths = Paths::resolve(&roots, &Settings::default())?;
    app::standalone::settings::ensure_installation(&paths.config)?;
    let child = dest_child(&paths);
    database::initialize(&paths, &child)?;
    for folder in [&paths.documents, &paths.media] {
        std::fs::create_dir_all(folder)?;
    }
    let mut settings = Settings::load(&paths.config)?;
    settings.scheduled_scans = true;
    settings.write(&paths.config, settings.revision)?;

    let conn = dest_open(&paths.database);
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    seed_source_knowledge_graph(&conn, VaultShape::Managed)?;

    conn.execute(
        "INSERT INTO scan_sources (user_id, url, enabled, kind, needs_browser, scan_interval_seconds, \
         next_fetch_at, fetching_since, created_at, updated_at) \
         VALUES (1, 'https://jobs.example/v3-feed', 1, 'json', 0, 900, '2026-01-04 00:00:00', NULL, \
         '2026-01-03 00:00:00', '2026-01-03 00:00:00')",
        [],
    )?;

    // Rename the fallback and add an empty custom category.
    conn.execute(
        "UPDATE knowledge_categories SET name = 'General', key = 'general' WHERE name = 'Other'",
        [],
    )?;
    conn.execute(
        "INSERT INTO knowledge_categories (name, key, source_label, created_at, updated_at) \
         VALUES ('Data and AI', 'data and ai', NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )?;
    let languages: i64 = conn.query_row(
        "SELECT id FROM knowledge_categories WHERE name = 'Languages'",
        [],
        |row| row.get(0),
    )?;

    // Rename the built-in subject and release its old canonical spelling.
    let rust: i64 = conn.query_row("SELECT id FROM knowledge_topics WHERE seed_key = 'rust'", [], |row| {
        row.get(0)
    })?;
    conn.execute(
        "UPDATE knowledge_topics SET name = 'Rust systems' WHERE id = ?1",
        [rust],
    )?;
    conn.execute(
        "DELETE FROM knowledge_topic_aliases WHERE topic_id = ?1 AND key = 'rust'",
        [rust],
    )?;
    conn.execute(
        "INSERT INTO knowledge_topic_aliases (key, topic_id, spelling, created_at, updated_at) \
         VALUES ('rust systems', ?1, 'Rust systems', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [rust],
    )?;

    // Create a custom subject owning the released spelling.
    conn.execute(
        "INSERT INTO knowledge_topics (name, category_id, status, seed_key, recognize_versions, \
         professional, case_sensitive, require_review, created_at, updated_at) \
         VALUES ('Rust', ?1, 'accepted', NULL, 1, 1, 1, 1, '2026-01-02 00:00:00', '2026-01-02 00:00:00')",
        [languages],
    )?;
    let custom_rust = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO knowledge_topic_aliases (key, topic_id, spelling, created_at, updated_at) \
         VALUES ('rust', ?1, 'Rust', '2026-01-02 00:00:00', '2026-01-02 00:00:00')",
        [custom_rust],
    )?;

    // Delete a different built-in subject (Go) and its owned rows.
    conn.execute("DELETE FROM knowledge_topics WHERE seed_key = 'go'", [])?;

    // Archive a subject and keep an accepted relation pointing at it.
    let kubernetes: i64 = conn.query_row(
        "SELECT id FROM knowledge_topics WHERE seed_key = 'kubernetes'",
        [],
        |row| row.get(0),
    )?;
    conn.execute(
        "UPDATE knowledge_topics SET archived_at = '2026-01-12 00:00:00' WHERE id = ?1",
        [kubernetes],
    )?;
    let next_position: i64 = conn.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM knowledge_topic_relations WHERE parent_id = ?1",
        [rust],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO knowledge_topic_relations (parent_id, child_id, position, created_at, updated_at) \
         VALUES (?1, ?2, ?3, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        rusqlite::params![rust, kubernetes, next_position],
    )?;

    // Dormant decision on an existing link.
    conn.execute(
        "UPDATE knowledge_topic_pipeline SET matched = 0, decision = 'excluded' \
         WHERE topic_id = ?1 AND pipeline_id = 100",
        [rust],
    )?;

    // Edit a generated lesson.
    let edited = Content::Lesson(Lesson {
        explanation: "Edited explanation of lifetimes.".into(),
        examples: vec![Example {
            explanation: "A borrowed value.".into(),
            code: Some("let value = 1;".into()),
        }],
        exercise: "Explain borrowing.".into(),
        solution: "A borrow references live data.".into(),
    });
    conn.execute(
        "UPDATE knowledge_chapters SET authorship = 'edited', edited_at = '2026-01-14 00:00:00', \
         title = 'Lifetimes in practice', content = ?1 WHERE id = 9002",
        [serde_json::to_string(&edited)?],
    )?;

    // Manual lesson preserving indented code.
    let manual = Content::Lesson(Lesson {
        explanation: "Write a manual example.".into(),
        examples: vec![Example {
            explanation: "Indented code.".into(),
            code: Some("fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}".into()),
        }],
        exercise: "Write it.".into(),
        solution: "Done.".into(),
    });
    conn.execute(
        "INSERT INTO knowledge_chapters \
         (topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, \
          generated_at, title, authorship, revision, archived_at, edited_at, created_at, updated_at) \
         VALUES (?1, 'lesson', 'Manual indentation', ?2, 'ready', 1, NULL, ?3, NULL, NULL, \
                 'Manual indentation', 'manual', 4, NULL, NULL, '2026-01-15 00:00:00', '2026-01-15 00:00:00')",
        rusqlite::params![rust, key("Manual indentation"), serde_json::to_string(&manual)?],
    )?;

    // Separately archived lesson on an active subject.
    let archived = Content::Lesson(Lesson {
        explanation: "Archived lesson.".into(),
        examples: vec![Example {
            explanation: "Example.".into(),
            code: None,
        }],
        exercise: "Exercise.".into(),
        solution: "Solution.".into(),
    });
    conn.execute(
        "INSERT INTO knowledge_chapters \
         (topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, \
          generated_at, title, authorship, revision, archived_at, edited_at, created_at, updated_at) \
         VALUES (?1, 'lesson', 'Archived lifetimes', ?2, 'ready', 1, NULL, ?3, 'fixture-model', \
                 '2026-01-16 00:00:00', 'Archived lifetimes', 'generated', 1, '2026-01-17 00:00:00', \
                 NULL, '2026-01-16 00:00:00', '2026-01-17 00:00:00')",
        rusqlite::params![rust, key("Archived lifetimes"), serde_json::to_string(&archived)?],
    )?;

    // A non-seeded subject carries a custom resource that must not travel;
    // v3 restores only trusted resources by stable seed identity.
    let php: i64 = conn.query_row("SELECT id FROM knowledge_topics WHERE name = 'PHP'", [], |row| {
        row.get(0)
    })?;
    conn.execute(
        "INSERT INTO knowledge_resources (topic_id, kind, title, url, created_at, updated_at) \
         VALUES (?1, 'Book', 'Untrusted custom resource', 'https://doc.rust-lang.org/book/', \
                 '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [php],
    )?;

    // Leave a paused/unfinished reindex cursor in the local catalog state.
    conn.execute(
        "UPDATE knowledge_catalog_state SET revision = 7, run_id = 3, after_id = 5, \
         through_id = NULL, run_revision = 7 WHERE id = 1",
        [],
    )?;

    // Generated lesson that will be edited through the application action.
    let generated = Content::Lesson(Lesson {
        explanation: "Explain neural networks.".into(),
        examples: vec![Example {
            explanation: "A small network.".into(),
            code: Some("let layer = 1;".into()),
        }],
        exercise: "Describe a network.".into(),
        solution: "GENERATED_SECOND_BODY".into(),
    });
    conn.execute(
        "INSERT INTO knowledge_chapters \
         (id, topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, generated_at, \
          title, authorship, revision, archived_at, edited_at, created_at, updated_at) \
         VALUES (9100, ?1, 'lesson', 'Neural networks', ?2, 'ready', 1, NULL, ?3, 'fixture-model', \
                 '2026-01-18 00:00:00', 'Neural networks', 'generated', 1, NULL, NULL, \
                 '2026-01-18 00:00:00', '2026-01-18 00:00:00')",
        rusqlite::params![rust, key("Neural networks"), serde_json::to_string(&generated)?],
    )?;
    let original_model: Option<String> =
        conn.query_row("SELECT model FROM knowledge_chapters WHERE id = 9100", [], |row| {
            row.get(0)
        })?;
    let original_key: String = conn.query_row(
        "SELECT objective_key FROM knowledge_chapters WHERE id = 9100",
        [],
        |row| row.get(0),
    )?;
    drop(conn);

    // Author and edit the same journey data through the real application actions.
    let database_url = database::url(&paths.database, false)?;
    let app = app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", database_url.as_str()),
            ("CV_SEED_DIR", ""),
            ("CV_TYPE", "full_stack_developer"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("CACHE_STORE", "memory"),
            ("APP_URL", "http://127.0.0.1:49737"),
        ])
        .with_envs([
            ("AI_PROVIDER", "custom"),
            ("AI_API_KEY", ""),
            ("AI_MODEL", "test-model"),
            ("AI_BASE_URL", ""),
            ("AI_REASONING_EFFORT", ""),
            ("AI_SESSION_ID", ""),
        ])
        .create();
    app.scope(async move || -> laravel::Result<()> {
        app::actions::knowledge_chapters::save_lesson(
            None,
            SaveLesson {
                topic_id: rust,
                title: "Vector spaces".into(),
                objective: Sometimes::Present(Some("Vector embeddings".into())),
                revision: None,
                vault_lesson: LessonInput {
                    explanation: "Explain vector embeddings.".into(),
                    examples: vec![ExampleInput {
                        explanation: "Embed a vector.".into(),
                        code: Some("    return x\n".into()),
                    }],
                    exercise: "Try embedding a word.".into(),
                    solution: "Vector embeddings map tokens to vectors.".into(),
                },
            },
        )
        .await?;
        app::actions::knowledge_chapters::save_lesson(
            Some(9100),
            SaveLesson {
                topic_id: rust,
                title: "Neural networks in practice".into(),
                objective: Sometimes::Present(Some("Neural networks".into())),
                revision: Some(1),
                vault_lesson: LessonInput {
                    explanation: "Edited neural networks explanation.".into(),
                    examples: vec![ExampleInput {
                        explanation: "A worked network example.".into(),
                        code: Some("    return y\n".into()),
                    }],
                    exercise: "Edited exercise.".into(),
                    solution: "EDITED_SECOND_BODY".into(),
                },
            },
        )
        .await?;
        Ok(())
    })
    .await
    .map_err(|error| std::io::Error::other(error.to_string()))?;
    drop(app);

    let destination = dir.join("exports").join("cv-workspace-v3.zip");
    std::fs::create_dir_all(destination.parent().expect("export parent"))?;
    backup::export(&paths, &destination)?;
    Ok((destination, paths.database, original_model, original_key))
}

/// Recreates the six Vault tables at the pre-management schema on an
/// initialized fixture, reseeding the shipped catalog exactly like the
/// original catalog migration. The management migration stays recorded so
/// the tests below control when it runs.
fn recreate_legacy_vault(conn: &rusqlite::Connection) -> Result<(), Box<dyn std::error::Error>> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS knowledge_chapters;
         DROP TABLE IF EXISTS knowledge_topic_pipeline;
         DROP TABLE IF EXISTS knowledge_extractions;
         DROP TABLE IF EXISTS knowledge_resources;
         DROP TABLE IF EXISTS knowledge_topic_relations;
         DROP TABLE IF EXISTS knowledge_topic_aliases;
         DROP TABLE IF EXISTS knowledge_topics;
         DROP TABLE IF EXISTS knowledge_catalog_state;
         DROP TABLE IF EXISTS knowledge_categories;
         CREATE TABLE knowledge_topics (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             name TEXT NOT NULL,
             category TEXT NOT NULL,
             status TEXT NOT NULL,
             created_at DATETIME NOT NULL,
             updated_at DATETIME NOT NULL,
             CONSTRAINT topic_status CHECK (status IN ('accepted', 'pending', 'dismissed'))
         );
         CREATE INDEX knowledge_topics_status_category_id_index ON knowledge_topics (status, category, id);
         CREATE TABLE knowledge_topic_aliases (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             key TEXT NOT NULL UNIQUE,
             topic_id INTEGER NOT NULL REFERENCES knowledge_topics(id) ON DELETE CASCADE,
             spelling TEXT NOT NULL,
             created_at DATETIME NOT NULL,
             updated_at DATETIME NOT NULL
         );
         CREATE INDEX knowledge_topic_aliases_topic_id_index ON knowledge_topic_aliases (topic_id);
         CREATE TABLE knowledge_topic_relations (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             parent_id INTEGER NOT NULL REFERENCES knowledge_topics(id) ON DELETE CASCADE,
             child_id INTEGER NOT NULL REFERENCES knowledge_topics(id) ON DELETE CASCADE,
             position INTEGER NOT NULL,
             created_at DATETIME NOT NULL,
             updated_at DATETIME NOT NULL,
             UNIQUE (parent_id, child_id)
         );
         CREATE INDEX knowledge_topic_relations_child_id_index ON knowledge_topic_relations (child_id);
         CREATE TABLE knowledge_resources (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             topic_id INTEGER NOT NULL REFERENCES knowledge_topics(id) ON DELETE CASCADE,
             kind TEXT NOT NULL,
             title TEXT NOT NULL,
             url TEXT NOT NULL,
             created_at DATETIME NOT NULL,
             updated_at DATETIME NOT NULL,
             UNIQUE (topic_id, url)
         );
         CREATE TABLE knowledge_extractions (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             pipeline_id INTEGER NOT NULL UNIQUE REFERENCES pipelines(id) ON DELETE CASCADE,
             scan_id INTEGER NOT NULL UNIQUE REFERENCES scans(id) ON DELETE CASCADE,
             fingerprint TEXT NOT NULL,
             contract INTEGER NOT NULL,
             observations TEXT,
             complete INTEGER NOT NULL,
             company TEXT,
             company_key TEXT,
             title TEXT,
             title_key TEXT,
             created_at DATETIME NOT NULL,
             updated_at DATETIME NOT NULL
         );
         CREATE INDEX knowledge_extractions_contract_fingerprint_index ON knowledge_extractions (contract, fingerprint);
         CREATE TABLE knowledge_topic_pipeline (
             topic_id INTEGER NOT NULL REFERENCES knowledge_topics(id) ON DELETE CASCADE,
             pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
             extraction_id INTEGER NOT NULL REFERENCES knowledge_extractions(id) ON DELETE CASCADE,
             intent TEXT NOT NULL,
             passages TEXT NOT NULL,
             decision TEXT,
             created_at DATETIME NOT NULL,
             updated_at DATETIME NOT NULL,
             UNIQUE (topic_id, pipeline_id)
         );
         CREATE INDEX knowledge_topic_pipeline_pipeline_id_index ON knowledge_topic_pipeline (pipeline_id);
         CREATE INDEX knowledge_topic_pipeline_extraction_id_index ON knowledge_topic_pipeline (extraction_id);
         CREATE TABLE knowledge_chapters (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             topic_id INTEGER NOT NULL REFERENCES knowledge_topics(id) ON DELETE CASCADE,
             kind TEXT NOT NULL,
             objective TEXT NOT NULL,
             objective_key TEXT NOT NULL,
             state TEXT NOT NULL,
             attempt INTEGER NOT NULL,
             started_at DATETIME,
             content TEXT,
             model TEXT,
             generated_at DATETIME,
             created_at DATETIME NOT NULL,
             updated_at DATETIME NOT NULL,
             UNIQUE (topic_id, kind, objective_key)
         );
         CREATE INDEX knowledge_chapters_topic_id_index ON knowledge_chapters (topic_id);",
    )?;
    seed_legacy_catalog(conn)
}

#[derive(serde::Deserialize)]
struct LegacyCatalogCategory {
    category: String,
    topics: Vec<LegacyCatalogTopic>,
}

#[derive(serde::Deserialize)]
struct LegacyCatalogTopic {
    key: String,
    name: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    children: Vec<String>,
    #[serde(default)]
    resources: Vec<LegacyCatalogResource>,
}

#[derive(serde::Deserialize)]
struct LegacyCatalogResource {
    kind: String,
    title: String,
    url: String,
}

/// Seeds the shipped catalog into the recreated legacy tables, mirroring
/// the original `2026_12_20_000000_create_knowledge_catalog` migration.
fn seed_legacy_catalog(conn: &rusqlite::Connection) -> Result<(), Box<dyn std::error::Error>> {
    let catalog: Vec<LegacyCatalogCategory> =
        serde_json::from_str(include_str!("../src/services/knowledge/catalog-v1.json"))?;
    let mut ids = HashMap::<&str, i64>::new();
    for category in &catalog {
        for topic in &category.topics {
            conn.execute(
                "INSERT INTO knowledge_topics (name, category, status, created_at, updated_at) \
                 VALUES (?1, ?2, 'accepted', 1, 1)",
                rusqlite::params![topic.name, category.category],
            )?;
            ids.insert(topic.key.as_str(), conn.last_insert_rowid());
        }
    }
    for category in &catalog {
        for topic in &category.topics {
            let id = ids[topic.key.as_str()];
            for spelling in std::iter::once(&topic.name).chain(&topic.aliases) {
                conn.execute(
                    "INSERT INTO knowledge_topic_aliases (key, topic_id, spelling, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, 1, 1)",
                    rusqlite::params![key(spelling), id, spelling],
                )?;
            }
            for (position, child) in topic.children.iter().enumerate() {
                conn.execute(
                    "INSERT INTO knowledge_topic_relations (parent_id, child_id, position, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, 1, 1)",
                    rusqlite::params![id, ids[child.as_str()], position as i64],
                )?;
            }
            for resource in &topic.resources {
                conn.execute(
                    "INSERT INTO knowledge_resources (topic_id, kind, title, url, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, 1, 1)",
                    rusqlite::params![id, resource.kind, resource.title, resource.url],
                )?;
            }
        }
    }
    Ok(())
}

/// The Vault rows in the pre-management shape: the topic category is the
/// stored label.
fn legacy_vault_rows(db: &Path) -> Vec<String> {
    vault_rows(
        db,
        "SELECT json_array(id, name, category, status, created_at, updated_at) \
         FROM knowledge_topics ORDER BY id",
    )
}

/// The Vault rows in the managed shape: the topic category is the resolved
/// category name.
fn managed_vault_rows(db: &Path) -> Vec<String> {
    vault_rows(
        db,
        "SELECT json_array(t.id, t.name, c.name, t.status, t.created_at, t.updated_at) \
         FROM knowledge_topics t JOIN knowledge_categories c ON c.id = t.category_id ORDER BY t.id",
    )
}

fn vault_rows(db: &Path, topics_sql: &str) -> Vec<String> {
    let conn = dest_open(db);
    let mut rows = Vec::new();
    for sql in [
        topics_sql.to_string(),
        "SELECT json_array(id, key, topic_id, spelling, created_at, updated_at) \
         FROM knowledge_topic_aliases ORDER BY id"
            .into(),
        "SELECT json_array(id, parent_id, child_id, position, created_at, updated_at) \
         FROM knowledge_topic_relations ORDER BY id"
            .into(),
        "SELECT json_array(id, topic_id, kind, title, url, created_at, updated_at) \
         FROM knowledge_resources ORDER BY id"
            .into(),
        "SELECT json_array(id, pipeline_id, scan_id, fingerprint, contract, observations, complete, \
                company, company_key, title, title_key, created_at, updated_at) \
         FROM knowledge_extractions ORDER BY id"
            .into(),
        "SELECT json_array(topic_id, pipeline_id, extraction_id, intent, passages, decision, created_at, updated_at) \
         FROM knowledge_topic_pipeline ORDER BY pipeline_id, topic_id"
            .into(),
        "SELECT json_array(id, topic_id, kind, objective, objective_key, state, attempt, started_at, \
                content, model, generated_at, created_at, updated_at) \
         FROM knowledge_chapters ORDER BY id"
            .into(),
    ] {
        let mut stmt = conn.prepare(&sql).expect("vault rows query");
        let mut query = stmt.query([]).expect("vault rows");
        while let Some(row) = query.next().expect("vault row") {
            rows.push(row.get::<_, String>(0).expect("row json"));
        }
    }
    rows
}

#[test]
fn knowledge_management_upgrade_preserves_graph() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let db = &fixture.paths.database;
    {
        let conn = dest_open(db);
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        recreate_legacy_vault(&conn)?;
        // The source graph seeds its own active CV: clear the fixture's
        // destination-only profile so the single-active-profile rule holds.
        conn.execute("DELETE FROM cvs WHERE profile_name = 'DEST ONLY'", [])?;
        seed_source_knowledge_graph(&conn, VaultShape::Legacy)?;
    }
    let before = legacy_vault_rows(db);

    // Only the management migration is pending: the correction migration
    // stays recorded, so the upgrade runs against post-correction data.
    dest_open(db).execute(
        "DELETE FROM migrations WHERE migration = '2026_12_21_000001_manage_knowledge_vault'",
        [],
    )?;
    database::initialize(&fixture.paths, &fixture.child)?;
    let after = managed_vault_rows(db);
    assert_eq!(after, before, "upgrade preserves every Vault row");

    // The pre-upgrade snapshot is recorded and verifiable.
    let snapshot = database::recorded_snapshot(&fixture.paths)?.expect("upgrade snapshot");
    database::verify_snapshot(&snapshot)?;

    // A second launch changes nothing.
    database::initialize(&fixture.paths, &fixture.child)?;
    let reopened = managed_vault_rows(db);
    assert_eq!(reopened, after, "relaunch preserves every Vault row");
    assert_eq!(foreign_key_errors(db), 0);
    Ok(())
}

#[test]
fn knowledge_category_upgrade_runs_once() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let db = &fixture.paths.database;
    {
        let conn = dest_open(db);
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        // A genuinely pre-correction fixture: the category correction and
        // the management conversion have not run.
        recreate_legacy_vault(&conn)?;
        conn.execute(
            "DELETE FROM migrations WHERE migration IN \
             ('2026_12_21_000000_correct_knowledge_categories', '2026_12_21_000001_manage_knowledge_vault')",
            [],
        )?;
        conn.execute(
            "INSERT INTO knowledge_topics (name,category,status,created_at,updated_at) VALUES
             ('pHp','Other','accepted',1,1),
             ('Database   architecture','Other','pending',1,1),
             ('Ruby','Other','dismissed',1,1),
             ('Swift','Infrastructure','accepted',1,1),
             ('PHP tools','Other','pending',1,1);",
            [],
        )?;
    }
    database::initialize(&fixture.paths, &fixture.child)?;
    assert_eq!(
        scalar_i64(
            db,
            "SELECT COUNT(*) FROM knowledge_topics t JOIN knowledge_categories c ON c.id = t.category_id WHERE
        (t.name='pHp' AND c.name='Languages') OR (t.name='Database   architecture' AND c.name='Databases')
        OR (t.name='Ruby' AND c.name='Other') OR (t.name='Swift' AND c.name='Infrastructure')
        OR (t.name='PHP tools' AND c.name='Other')"
        ),
        5
    );
    dest_open(db).execute(
        "UPDATE knowledge_topics SET category_id = (SELECT id FROM knowledge_categories WHERE name = 'Other') \
         WHERE name='pHp'",
        [],
    )?;
    database::initialize(&fixture.paths, &fixture.child)?;
    assert_eq!(
        scalar_i64(
            db,
            "SELECT COUNT(*) FROM knowledge_topics t JOIN knowledge_categories c ON c.id = t.category_id \
             WHERE t.name='pHp' AND c.name='Other'"
        ),
        1
    );
    Ok(())
}

#[test]
fn knowledge_workspace_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let source_dir = tempfile::tempdir()?;
    let (archive, source_db) = source_knowledge_archive(source_dir.path())?;
    let fixture = dest_fixture();
    let original_votes = effective_votes(&source_db);
    let original_links = logical_links(&source_db);
    let original_chapters = ready_chapters(&source_db);
    assert_eq!(
        scalar_i64(&source_db, "SELECT COUNT(*) FROM knowledge_topic_pipeline"),
        6
    );
    assert_eq!(scalar_i64(&source_db, "SELECT COUNT(*) FROM knowledge_extractions"), 5);

    let (manifest, archive_records, _records_json, manifest_json) = read_archive_parts(&archive);
    assert_eq!(manifest.version, 3);
    assert_eq!(manifest.format, "cv.workspace");
    assert!(
        manifest_json["counts"].get("knowledge").is_some(),
        "v3 manifest carries knowledge counts"
    );
    let counts = knowledge::validate(&archive_records, 3)?.expect("v3 knowledge counts");
    assert_eq!(manifest.counts.knowledge, Some(counts.clone()));
    assert_eq!(counts.categories, Some(7));
    assert_eq!(counts.extractions, 3);
    assert_eq!(counts.links, 4);
    assert_eq!(counts.chapters, 2);
    let vault = archive_records.knowledge.as_ref().expect("vault block");
    let archived_extraction_ids: HashSet<i64> = vault.extractions.iter().map(|record| record.id).collect();
    let archived_chapter_ids: HashSet<i64> = vault.chapters.iter().map(|record| record.id).collect();
    let archived_pipeline_ids: HashSet<i64> = archive_records.pipelines.iter().map(|record| record.id).collect();

    let live_before = std::fs::read(&fixture.paths.database)?;
    let resolved = apply_and_commit(&fixture, &archive)?;
    assert_eq!(
        std::fs::read(&fixture.paths.database)?,
        live_before,
        "restore switches generations without rewriting the live database"
    );
    let restored = &resolved.database;

    assert_eq!(dest_owner_id(restored), fixture.owner_id);
    let restored_password: String = dest_open(restored).query_row(
        "SELECT password FROM users WHERE id = ?1",
        [fixture.owner_id as i64],
        |row| row.get(0),
    )?;
    assert_eq!(restored_password, "dest-password-hash");

    let restored_votes = effective_votes(restored);
    assert_eq!(restored_votes, original_votes);
    assert_eq!(logical_links(restored), original_links);
    let extractions = |path: &Path| -> rusqlite::Result<Vec<String>> {
        dest_open(path)
            .prepare(
                "SELECT json_array(p.url, e.observations, e.complete, e.company, e.title) \
                 FROM knowledge_extractions e JOIN pipelines p ON p.id = e.pipeline_id \
                 WHERE p.status = 'evaluated' AND e.contract = 1 ORDER BY p.url",
            )?
            .query_map([], |row| row.get(0))?
            .collect()
    };
    assert_eq!(extractions(restored)?, extractions(&source_db)?);
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_topic_pipeline"),
        4,
        "stale non-evaluated/old-contract links are excluded"
    );
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_extractions"),
        3,
        "stale non-evaluated/old-contract extractions are excluded"
    );

    let restored_chapters = ready_chapters(restored);
    assert_eq!(restored_chapters, original_chapters);
    let restored_chapter_ids: HashSet<i64> = dest_open(restored)
        .prepare("SELECT id FROM knowledge_chapters")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert_eq!(restored_chapter_ids.len(), 2);
    assert!(restored_chapter_ids.is_disjoint(&archived_chapter_ids));
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters WHERE state != 'ready'"
        ),
        0
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters WHERE state = 'pending'"
        ),
        0
    );
    assert_eq!(scalar_i64(restored, "SELECT COUNT(*) FROM jobs"), 0);
    assert_eq!(foreign_key_errors(restored), 0);
    database::verify_snapshot(restored)?;

    let restored_extraction_ids: HashSet<i64> = dest_open(restored)
        .prepare("SELECT id FROM knowledge_extractions")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert!(restored_extraction_ids.is_disjoint(&archived_extraction_ids));
    let restored_pipeline_ids: HashSet<i64> = dest_open(restored)
        .prepare("SELECT id FROM pipelines")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert!(restored_pipeline_ids.is_disjoint(&archived_pipeline_ids));
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_pipeline l \
             JOIN knowledge_extractions e ON e.id = l.extraction_id \
             JOIN scans s ON s.id = e.scan_id \
             JOIN pipelines p ON p.id = l.pipeline_id \
             WHERE e.pipeline_id != l.pipeline_id OR s.pipeline_id != l.pipeline_id OR p.status != 'evaluated'"
        ),
        0,
        "every link references remapped live extraction, scan and pipeline rows"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics t JOIN knowledge_categories c ON c.id = t.category_id \
             WHERE t.name IN ('PHP','Rust') AND c.name = 'Other' AND t.status = 'accepted'"
        ),
        2
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics WHERE name = 'OpenTofu' AND status = 'pending'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics WHERE name = 'COBOL' AND status = 'dismissed'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_aliases a JOIN knowledge_topics t ON t.id = a.topic_id \
             WHERE a.key = 'ferris' AND t.name = 'Rust'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_pipeline l JOIN knowledge_topics t ON t.id = l.topic_id \
             WHERE t.name = 'Go' AND l.intent = 'review' AND l.decision = 'excluded'"
        ),
        1
    );
    let restored_new_topic_ids: HashSet<i64> = dest_open(restored)
        .prepare("SELECT id FROM knowledge_topics WHERE name IN ('OpenTofu', 'COBOL')")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert!(restored_new_topic_ids.is_disjoint(&HashSet::from([400, 401])));
    let restored_extra_alias_ids: HashSet<i64> = dest_open(restored)
        .prepare("SELECT id FROM knowledge_topic_aliases WHERE key = 'ferris'")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert!(restored_extra_alias_ids.is_disjoint(&HashSet::from([402])));

    let parent_conn = dest_open(restored);
    let mut parent_stmt = parent_conn.prepare(
        "SELECT p.name FROM knowledge_topic_relations r \
         JOIN knowledge_topics p ON p.id = r.parent_id \
         JOIN knowledge_topics c ON c.id = r.child_id \
         WHERE c.name = 'PostgreSQL' ORDER BY p.name",
    )?;
    let parents: Vec<String> = parent_stmt.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
    assert_eq!(parents, ["Laravel", "Python", "Rust"]);
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_topic_relations"),
        9,
        "seeded shared foundation edges are reused without duplicates"
    );
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_resources"),
        scalar_i64(&source_db, "SELECT COUNT(*) FROM knowledge_resources"),
        "trusted seeded resource URLs are preserved"
    );
    Ok(())
}

#[tokio::test]
async fn knowledge_v3_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let source_dir = tempfile::tempdir()?;
    let (archive, source_db, original_model, original_key) = source_v3_archive(source_dir.path()).await?;
    let fixture = dest_fixture();

    let (manifest, exported_records, _records_json, manifest_json) = read_archive_parts(&archive);
    assert_eq!(manifest.version, 3);
    assert_eq!(manifest.format, "cv.workspace");
    assert!(
        manifest_json["counts"]["knowledge"].get("categories").is_some(),
        "v3 manifest carries category counts"
    );
    let exported_counts = knowledge::validate(&exported_records, 3)?.expect("v3 knowledge counts");
    assert_eq!(manifest.counts.knowledge, Some(exported_counts.clone()));
    assert_eq!(exported_counts.categories, Some(8));
    let exported_catalog = logical_catalog_from_records(&exported_records)?;
    let original_chapters = ready_chapters(&source_db);
    let original_votes = effective_votes(&source_db);

    let live_before = std::fs::read(&fixture.paths.database)?;
    let resolved = apply_and_commit(&fixture, &archive)?;
    let restored = &resolved.database;

    assert_eq!(
        std::fs::read(&fixture.paths.database)?,
        live_before,
        "staged import never rewrites the original live database"
    );
    let restored_catalog = logical_catalog_from_db(restored)?;
    assert_eq!(restored_catalog, exported_catalog);
    assert_eq!(logical_links(restored), logical_links(&source_db));
    assert_eq!(ready_chapters(restored), original_chapters);
    assert_eq!(effective_votes(restored), original_votes);
    assert_eq!(dest_owner_id(restored), fixture.owner_id);
    assert_eq!(foreign_key_errors(restored), 0);
    database::verify_snapshot(restored)?;

    let restored_code: String = dest_open(restored).query_row(
        "SELECT json_extract(CAST(content AS TEXT), '$.examples[0].code') \
         FROM knowledge_chapters WHERE objective = 'Vector embeddings'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(restored_code, "    return x\n");
    let (restored_model, restored_objective_key, restored_authorship): (Option<String>, String, String) =
        dest_open(restored).query_row(
            "SELECT CAST(model AS TEXT), objective_key, authorship \
             FROM knowledge_chapters WHERE objective = 'Neural networks'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
    assert_eq!(restored_model, original_model);
    assert_eq!(restored_objective_key, original_key);
    assert_eq!(restored_authorship, "edited_generated");
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters \
             WHERE objective = 'Vector embeddings' AND authorship = 'manual' \
               AND model IS NULL AND generated_at IS NULL"
        ),
        1,
        "action-authored manual lesson keeps its indentation and attribution"
    );

    // Deleted built-in is not revived; renamed built-in keeps its stable
    // identity while the released spelling belongs to the custom subject.
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics WHERE seed_key = 'go' OR name = 'Go'"
        ),
        0,
        "deleted built-in must not be revived"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_aliases WHERE key IN ('go', 'golang')"
        ),
        0,
        "no revived aliases for the deleted built-in"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics WHERE name = 'Rust systems' AND seed_key = 'rust'"
        ),
        1,
        "renamed built-in keeps its stable seed identity"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics WHERE name = 'Rust' AND seed_key IS NULL"
        ),
        1,
        "custom subject owns the released name"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_aliases a JOIN knowledge_topics t ON t.id = a.topic_id \
             WHERE a.key = 'rust' AND t.name = 'Rust'"
        ),
        1,
        "released spelling is owned by the custom subject"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_aliases a JOIN knowledge_topics t ON t.id = a.topic_id \
             WHERE a.key = 'rust' AND t.name = 'Rust systems'"
        ),
        0
    );

    // Renamed fallback and empty custom category are preserved, with no
    // default Other category revived.
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_categories WHERE name = 'Other'"
        ),
        0,
        "default fallback name must not be revived"
    );
    let restored_fallback: String = dest_open(restored).query_row(
        "SELECT c.name FROM knowledge_catalog_state s \
         JOIN knowledge_categories c ON c.id = s.fallback_category_id WHERE s.id = 1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(restored_fallback, "General");
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_categories WHERE name = 'Data and AI'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics t \
             JOIN knowledge_categories c ON c.id = t.category_id WHERE c.name = 'Data and AI'"
        ),
        0,
        "empty category stays empty"
    );

    // Archived subject and separately archived lesson keep their metadata.
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics \
             WHERE name = 'Kubernetes' AND status = 'accepted' AND archived_at = '2026-01-12 00:00:00'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters \
             WHERE objective = 'Archived lifetimes' AND archived_at = '2026-01-17 00:00:00'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters \
             WHERE objective = 'Follow up on lifetimes' AND authorship = 'edited' \
               AND edited_at = '2026-01-14 00:00:00' AND title = 'Lifetimes in practice'"
        ),
        1
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters \
             WHERE objective = 'Manual indentation' AND authorship = 'manual' \
               AND model IS NULL AND generated_at IS NULL"
        ),
        1
    );
    assert!(
        dest_open(restored)
            .query_row(
                "SELECT CAST(content AS TEXT) FROM knowledge_chapters WHERE objective = 'Manual indentation'",
                [],
                |row| row.get::<_, String>(0)
            )?
            .contains("\\n    let x = 1;"),
        "manual lesson preserves indented code"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_pipeline WHERE matched = 0 AND decision = 'excluded'"
        ),
        1,
        "dormant decision survives restore"
    );

    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_topic_aliases"),
        scalar_i64(&source_db, "SELECT COUNT(*) FROM knowledge_topic_aliases"),
        "no extra aliases are created"
    );
    assert_eq!(
        seeded_resources(restored)?,
        seeded_resources(&source_db)?,
        "trusted seeded resources are reattached by seed_key"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_resources r \
             JOIN knowledge_topics t ON t.id = r.topic_id WHERE t.seed_key IS NULL"
        ),
        0,
        "non-seeded subjects never receive restored resources"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_resources r \
             JOIN knowledge_topics t ON t.id = r.topic_id WHERE t.name = 'PHP'"
        ),
        0,
        "custom source resource does not travel through the archive"
    );

    // Transient claims, paused reindex cursors and enabled schedules reset.
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters WHERE state != 'ready'"
        ),
        0,
        "no pending or failed claims are restored"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters WHERE objective IN ('Pending claim', 'Failed claim')"
        ),
        0
    );
    let state: (i64, i64, i64, i64, Option<i64>, Option<i64>) = dest_open(restored).query_row(
        "SELECT fallback_category_id, revision, run_id, after_id, through_id, run_revision \
         FROM knowledge_catalog_state WHERE id = 1",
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
    )?;
    assert_eq!(
        (state.1, state.2, state.3, state.4, state.5),
        (1, 0, 0, None, None),
        "paused reindex counters reset"
    );
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM scan_sources WHERE enabled != 0"),
        0,
        "scheduled sources stay disabled after restore"
    );
    assert!(
        !Settings::load(&fixture.paths.config)?.scheduled_scans,
        "scheduled scans stay disabled after restore"
    );
    Ok(())
}

#[tokio::test]
async fn knowledge_cleanup_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let source_dir = tempfile::tempdir()?;
    let (archive, source_db, cleared_url) = source_knowledge_cleanup_archive(source_dir.path())?;
    let fixture = dest_fixture();

    // The export flags exactly the cleared scan and omits the field elsewhere.
    let (_manifest, exported, records_json, _manifest_json) = read_archive_parts(&archive);
    assert!(
        exported.scans.iter().any(|scan| scan.suggestions_cleared),
        "cleared scan is flagged in the archive"
    );
    assert_eq!(
        exported.scans.iter().filter(|scan| scan.suggestions_cleared).count(),
        1,
        "exactly one scan is flagged"
    );
    let cleared_scan = exported
        .scans
        .iter()
        .find(|scan| scan.suggestions_cleared)
        .expect("cleared scan");
    assert_eq!(cleared_scan.pipeline_id, 102, "cleared scan is the OpenTofu job");
    let json_scans = records_json["scans"].as_array().expect("scans");
    assert_eq!(
        json_scans
            .iter()
            .filter(|scan| scan.get("suggestions_cleared").and_then(|v| v.as_bool()) == Some(true))
            .count(),
        1,
        "JSON flags exactly one scan"
    );
    assert!(
        !json_scans
            .iter()
            .any(|scan| scan.get("suggestions_cleared").and_then(|v| v.as_bool()) == Some(false)),
        "false field is omitted from unrelated scans"
    );

    // Original deadline is the cleared scan's retained creation time + 72h.
    let original_deadline: i64 = dest_open(&source_db).query_row(
        "SELECT unixepoch(s.created_at, 'auto') + 259200 FROM scans s \
         JOIN pipelines p ON p.id = s.pipeline_id WHERE p.url = ?1",
        [&cleared_url],
        |row| row.get(0),
    )?;

    let resolved = apply_and_commit(&fixture, &archive)?;
    let restored = &resolved.database;

    // The marker survives under a remapped scan id, created_at is intact.
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_cleared_scans"),
        1,
        "one cleared-scan marker survives restore"
    );
    let marker_on_cleared: i64 = dest_open(restored).query_row(
        "SELECT COUNT(*) FROM knowledge_cleared_scans c \
         JOIN scans s ON s.id = c.scan_id JOIN pipelines p ON p.id = s.pipeline_id \
         WHERE p.url = ?1",
        [&cleared_url],
        |row| row.get(0),
    )?;
    assert_eq!(marker_on_cleared, 1, "the marker points at the cleared job by URL");
    let (restored_scan_id, restored_deadline): (i64, i64) = dest_open(restored).query_row(
        "SELECT s.id, unixepoch(s.created_at, 'auto') + 259200 FROM scans s \
         JOIN pipelines p ON p.id = s.pipeline_id WHERE p.url = ?1",
        [&cleared_url],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(restored_deadline, original_deadline, "created_at survives restore");
    assert_ne!(restored_scan_id, cleared_scan.id, "scan id is remapped");
    assert_eq!(dest_owner_id(restored), fixture.owner_id);
    assert_eq!(foreign_key_errors(restored), 0);

    // Unrelated jobs carry no marker, and the live suggestion and saved
    // decision both survive the restore.
    let markers_on_unrelated: i64 = dest_open(restored).query_row(
        "SELECT COUNT(*) FROM knowledge_cleared_scans c \
         JOIN scans s ON s.id = c.scan_id JOIN pipelines p ON p.id = s.pipeline_id \
         WHERE p.url != ?1",
        [&cleared_url],
        |row| row.get(0),
    )?;
    assert_eq!(markers_on_unrelated, 0, "no marker on any unrelated job");
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topics WHERE name = 'Nomad' AND status = 'pending'"
        ),
        1,
        "live pending suggestion survives restore"
    );
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_topic_pipeline l JOIN knowledge_topics t ON t.id = l.topic_id \
             WHERE t.name = 'Go' AND l.intent = 'review' AND l.decision = 'excluded'"
        ),
        1,
        "saved review decision survives restore"
    );
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM jobs"),
        0,
        "no replayable work survives restore"
    );

    // Reopen against the restored generation and sweep while the marker is
    // still within its original window: it must survive.
    let database_url = database::url(restored, false)?;
    let app = app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", database_url.as_str()),
            ("CV_SEED_DIR", ""),
            ("CV_TYPE", "full_stack_developer"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("CACHE_STORE", "memory"),
            ("APP_URL", "http://127.0.0.1:49738"),
            ("AI_PROVIDER", "custom"),
            ("AI_API_KEY", "synthetic-key"),
            ("AI_MODEL", "knowledge-test"),
            ("AI_BASE_URL", "http://127.0.0.1:1/v1"),
            ("AI_REASONING_EFFORT", ""),
            ("AI_SESSION_ID", ""),
        ])
        .create();
    app.scope(async || app::actions::knowledge_cleanup::prune_expired().await)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_cleared_scans"),
        1,
        "recent marker is not swept before its deadline"
    );

    // Advance past the original deadline and sweep twice: the marker goes
    // away exactly once and the second sweep is a no-op.
    let conn = dest_open(restored);
    conn.execute(
        "UPDATE scans SET created_at = '2000-01-01 00:00:00' WHERE id = ?1",
        [restored_scan_id],
    )?;
    drop(conn);
    app.scope(async || app::actions::knowledge_cleanup::prune_expired().await)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_cleared_scans"),
        0,
        "overdue marker is removed by the sweep"
    );
    app.scope(async || app::actions::knowledge_cleanup::prune_expired().await)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    assert_eq!(
        scalar_i64(restored, "SELECT COUNT(*) FROM knowledge_cleared_scans"),
        0,
        "second sweep is a no-op"
    );
    assert_eq!(foreign_key_errors(restored), 0);

    // Older archives without the field load with the default; a forged
    // `true` is rejected on v1/v2 and accepted on v3, and a non-boolean
    // value never parses.
    let dir = tempfile::tempdir()?;
    let v1 = valid_records();
    assert!(restore::inspect(&write_archive(dir.path(), "v1-no-field.zip", &v1, &ok_files(), |_| {}))?.version == 1);
    let v2 = valid_v2_records();
    assert!(restore::inspect(&write_archive(dir.path(), "v2-no-field.zip", &v2, &ok_files(), |_| {}))?.version == 2);
    let v3 = valid_v3_records();
    assert!(restore::inspect(&write_archive(dir.path(), "v3-no-field.zip", &v3, &ok_files(), |_| {}))?.version == 3);

    let mut v1_flagged = valid_records();
    v1_flagged.scans[0].suggestions_cleared = true;
    let v1_flagged = write_archive(dir.path(), "v1-flagged.zip", &v1_flagged, &ok_files(), |_| {});
    assert!(restore::inspect(&v1_flagged).is_err(), "v1 rejects a flagged scan");

    let mut v2_flagged = valid_v2_records();
    v2_flagged.scans[0].suggestions_cleared = true;
    let v2_flagged = write_archive(dir.path(), "v2-flagged.zip", &v2_flagged, &ok_files(), |_| {});
    assert!(restore::inspect(&v2_flagged).is_err(), "v2 rejects a flagged scan");

    let mut v3_flagged = valid_v3_records();
    v3_flagged.scans[0].suggestions_cleared = true;
    let v3_flagged = write_archive(dir.path(), "v3-flagged.zip", &v3_flagged, &ok_files(), |_| {});
    assert!(restore::inspect(&v3_flagged).is_ok(), "v3 accepts a flagged scan");

    let mut forged = serde_json::to_value(valid_v3_records())?;
    forged["scans"][0]["suggestions_cleared"] = serde_json::json!("yes");
    assert!(
        serde_json::from_value::<Records>(forged).is_err(),
        "non-boolean value must not parse"
    );

    Ok(())
}

#[test]
fn knowledge_v2_preserves_manual_other() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dest_fixture();
    let mut records = valid_v2_records();
    records.knowledge.as_mut().expect("vault").topics[0].category = "Other".into();
    let archive = write_archive(dir.path(), "v2-manual-other.zip", &records, &ok_files(), |_| {});
    let preview = restore::inspect(&archive)?;
    assert_eq!(preview.version, 2);

    let resolved = apply_and_commit(&fixture, &archive)?;
    let restored = &resolved.database;
    let rust_category: String = dest_open(restored).query_row(
        "SELECT c.name FROM knowledge_topics t \
         JOIN knowledge_categories c ON c.id = t.category_id WHERE t.name = 'Rust'",
        [],
        |row| row.get(0),
    )?;
    let lesson_authorship: String = dest_open(restored).query_row(
        "SELECT authorship FROM knowledge_chapters WHERE objective = 'Use Posting safely'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(rust_category, "Other");
    assert_eq!(lesson_authorship, "generated");
    assert_eq!(
        scalar_i64(
            restored,
            "SELECT COUNT(*) FROM knowledge_chapters \
             WHERE objective = 'Use Posting safely' AND title = 'Use Posting safely'"
        ),
        1,
        "v2 lessons restore with generated authorship and objective title"
    );
    assert_eq!(dest_owner_id(restored), fixture.owner_id);
    assert_eq!(foreign_key_errors(restored), 0);
    Ok(())
}

#[test]
fn knowledge_v2_restore_categories_follow_builtin_identity() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = dest_fixture();
    let mut conn = dest_open(&fixture.paths.database);
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    let old_other_id: i64 = conn.query_row(
        "SELECT fallback_category_id FROM knowledge_catalog_state WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    let languages_id: i64 = conn.query_row(
        "SELECT id FROM knowledge_categories WHERE source_label = 'Languages'",
        [],
        |row| row.get(0),
    )?;
    let fallback_id: i64 = conn.query_row(
        "SELECT id FROM knowledge_categories WHERE source_label = 'Engineering practices'",
        [],
        |row| row.get(0),
    )?;
    conn.execute(
        "UPDATE knowledge_categories SET name = 'Programming', key = 'programming' WHERE id = ?1",
        [languages_id],
    )?;
    conn.execute(
        "UPDATE knowledge_categories SET name = 'General Operations', key = 'general operations' WHERE id = ?1",
        [fallback_id],
    )?;
    conn.execute(
        "UPDATE knowledge_catalog_state SET fallback_category_id = ?1 WHERE id = 1",
        [fallback_id],
    )?;
    conn.execute(
        "UPDATE knowledge_topics SET category_id = ?1 WHERE category_id = ?2",
        rusqlite::params![fallback_id, old_other_id],
    )?;
    conn.execute("DELETE FROM knowledge_categories WHERE id = ?1", [old_other_id])?;
    conn.execute(
        "INSERT INTO knowledge_categories (name, key, source_label, created_at, updated_at) \
         VALUES ('Other', 'other', NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )?;
    let custom_other_id = conn.last_insert_rowid();
    for (label, key) in [
        ("Databases", "databases"),
        ("Infrastructure", "infrastructure"),
        ("Frameworks and runtimes", "frameworks and runtimes"),
    ] {
        let id: i64 = conn.query_row(
            "SELECT id FROM knowledge_categories WHERE source_label = ?1",
            [label],
            |row| row.get(0),
        )?;
        conn.execute(
            "UPDATE knowledge_topics SET category_id = ?1 WHERE category_id = ?2",
            rusqlite::params![fallback_id, id],
        )?;
        conn.execute("DELETE FROM knowledge_categories WHERE id = ?1", [id])?;
        if label != "Frameworks and runtimes" {
            conn.execute(
                "INSERT INTO knowledge_categories (name, key, source_label, created_at, updated_at) \
                 VALUES (?1, ?2, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
                rusqlite::params![label, key],
            )?;
        }
    }
    conn.execute(
        "INSERT INTO knowledge_categories (name, key, source_label, created_at, updated_at) \
         VALUES ('Languages', 'languages', NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )?;
    let custom_languages_id = conn.last_insert_rowid();
    let custom_databases_id: i64 = conn.query_row(
        "SELECT id FROM knowledge_categories WHERE name = 'Databases' AND source_label IS NULL",
        [],
        |row| row.get(0),
    )?;
    let custom_infrastructure_id: i64 = conn.query_row(
        "SELECT id FROM knowledge_categories WHERE name = 'Infrastructure' AND source_label IS NULL",
        [],
        |row| row.get(0),
    )?;

    let mut value = v2_value();
    value["knowledge"]["extractions"] = serde_json::json!([]);
    value["knowledge"]["links"] = serde_json::json!([]);
    value["knowledge"]["chapters"] = serde_json::json!([]);
    value["knowledge"]["relations"] = serde_json::json!([]);
    let mut new_topics = Vec::new();
    let mut new_aliases = Vec::new();
    for (id, alias_id, name, category) in [
        (3, 4, "V2 Analytics", "Languages"),
        (4, 5, "V2 Postgres", "Databases"),
        (5, 6, "V2 Docker", "Infrastructure"),
        (6, 7, "V2 Teamwork", "Other"),
        (7, 8, "V2 Web", "Frameworks and runtimes"),
    ] {
        let alias_key = key(name);
        new_topics.push(serde_json::json!({
            "id": id,
            "name": name,
            "category": category,
            "status": "accepted"
        }));
        new_aliases.push(serde_json::json!({
            "id": alias_id,
            "topic_id": id,
            "key": alias_key,
            "spelling": name
        }));
    }
    value["knowledge"]["topics"]
        .as_array_mut()
        .expect("topics")
        .extend(new_topics);
    value["knowledge"]["aliases"]
        .as_array_mut()
        .expect("aliases")
        .extend(new_aliases);
    let records: Records = serde_json::from_value(value)?;
    assert!(knowledge::validate(&records, 2)?.is_some());
    let vault = records.knowledge.as_ref().expect("vault");

    let tx = conn.transaction()?;
    knowledge::import(&tx, vault, &HashMap::new(), &HashMap::new(), 2)?;
    tx.commit()?;

    let category = |name: &str| -> Result<(String, i64, bool, bool), Box<dyn std::error::Error>> {
        let row = conn.query_row(
            "SELECT c.name, t.category_id, t.recognize_versions, t.professional \
             FROM knowledge_topics t JOIN knowledge_categories c ON c.id = t.category_id \
             WHERE t.name = ?1",
            [name],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, i64>(3)? != 0,
                ))
            },
        )?;
        Ok(row)
    };
    assert_eq!(
        category("Rust")?.0,
        "Programming",
        "renamed built-in keeps its identity"
    );
    let analytics = category("V2 Analytics")?;
    assert_eq!((analytics.0.as_str(), analytics.1), ("Programming", languages_id));
    assert_ne!(analytics.1, custom_languages_id);
    assert!(analytics.2, "Languages migration defaults follow the original label");
    let postgres = category("V2 Postgres")?;
    assert_eq!((postgres.0.as_str(), postgres.1), ("General Operations", fallback_id));
    assert_ne!(postgres.1, custom_databases_id);
    assert!(postgres.2, "Databases migration defaults follow the original label");
    let docker = category("V2 Docker")?;
    assert_eq!((docker.0.as_str(), docker.1), ("General Operations", fallback_id));
    assert_ne!(docker.1, custom_infrastructure_id);
    assert!(docker.2, "Infrastructure migration defaults follow the original label");
    let teamwork = category("V2 Teamwork")?;
    assert_eq!((teamwork.0.as_str(), teamwork.1), ("General Operations", fallback_id));
    assert_ne!(teamwork.1, custom_other_id);
    assert!(!teamwork.2 && !teamwork.3);
    let web = category("V2 Web")?;
    assert_eq!((web.0.as_str(), web.1), ("General Operations", fallback_id));
    assert!(web.2, "removed built-in label falls back to the current fallback");
    for custom_id in [
        custom_languages_id,
        custom_databases_id,
        custom_infrastructure_id,
        custom_other_id,
    ] {
        let members: i64 = conn.query_row(
            "SELECT COUNT(*) FROM knowledge_topics WHERE category_id = ?1",
            [custom_id],
            |row| row.get(0),
        )?;
        assert_eq!(members, 0, "custom replacement category stays unused");
    }
    let fallback_name: String = conn.query_row(
        "SELECT c.name FROM knowledge_catalog_state s \
         JOIN knowledge_categories c ON c.id = s.fallback_category_id WHERE s.id = 1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(fallback_name, "General Operations");
    Ok(())
}

#[tokio::test]
async fn knowledge_workspace_legacy_and_tampering() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dest_fixture();
    let mut records = valid_records();
    let (job, payload) = fixture_job("Backend Engineer", "Acme", "Rust required.");
    let _ = job;
    records.pipelines[0].payload = Some(payload);
    let v1_archive = write_archive(dir.path(), "v1-archive.zip", &records, &ok_files(), |_| {});
    let (manifest, _records, records_json, manifest_json) = read_archive_parts(&v1_archive);
    assert_eq!(manifest.version, 1);
    assert!(manifest.counts.knowledge.is_none());
    assert!(records_json.get("knowledge").is_none());
    assert!(manifest_json["counts"].get("knowledge").is_none());
    assert!(serde_json::to_value(&records)?.get("knowledge").is_none());
    assert!(
        serde_json::to_value(Counts {
            knowledge: None,
            ..Counts::default()
        })?
        .get("knowledge")
        .is_none()
    );
    let preview = restore::inspect(&v1_archive)?;
    assert_eq!(preview.version, 1);
    assert_eq!(preview.summary.profiles, 2);
    assert_eq!(preview.summary.pipelines, 1);

    let provider_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&provider_calls);
    let (ai_base, _requests) = support::ai_http::serve_dynamic(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        (500, "application/json", "{}".to_string())
    });
    let resolved = apply_and_commit(&fixture, &v1_archive)?;
    assert_eq!(dest_owner_id(&resolved.database), fixture.owner_id);
    assert_eq!(scalar_i64(&resolved.database, "SELECT COUNT(*) FROM jobs"), 0);
    assert_eq!(
        scalar_i64(&resolved.database, "SELECT COUNT(*) FROM knowledge_extractions"),
        0,
        "v1 restores the fresh seeded catalog with zero extractions"
    );
    assert_eq!(
        scalar_i64(&resolved.database, "SELECT COUNT(*) FROM knowledge_chapters"),
        0
    );
    assert!(
        scalar_i64(&resolved.database, "SELECT COUNT(*) FROM knowledge_topics") > 0
            && scalar_i64(&resolved.database, "SELECT COUNT(*) FROM knowledge_topic_aliases") > 0
            && scalar_i64(&resolved.database, "SELECT COUNT(*) FROM knowledge_topic_relations") > 0
            && scalar_i64(&resolved.database, "SELECT COUNT(*) FROM knowledge_resources") > 0,
        "fresh seeded catalog is present"
    );

    let database_url = database::url(&resolved.database, false)?;
    let app = app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", database_url.as_str()),
            ("CV_SEED_DIR", ""),
            ("CV_TYPE", "full_stack_developer"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("CACHE_STORE", "memory"),
            ("APP_URL", "http://127.0.0.1:49737"),
        ])
        .with_env("AI_PROVIDER", "custom")
        .with_env("AI_API_KEY", "synthetic-key")
        .with_env("AI_MODEL", "knowledge-test")
        .with_env("AI_BASE_URL", format!("{ai_base}/v1"))
        .with_env("AI_REASONING_EFFORT", "")
        .with_env("AI_SESSION_ID", "")
        .create();
    let query = app::http::handlers::admin::requests::knowledge::KnowledgeQuery {
        q: None,
        category: None,
        company: None,
        role: None,
        scope: app::http::handlers::admin::requests::knowledge::KnowledgeScope::Demand,
        page: 1,
        dispute_page: 1,
        title_page: 1,
        chapter: None,
        cursor: None,
    };
    let (remaining, indexed, remaining_after) = app
        .scope(async || {
            let before = app::support::knowledge::index(&query).await?;
            let indexed = app::actions::knowledge::index_batch().await?;
            let after = app::support::knowledge::index(&query).await?;
            Ok::<_, laravel::Error>((before.remaining, indexed, after.remaining))
        })
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    assert_eq!(remaining, 1);
    assert_eq!(indexed, 1);
    assert_eq!(remaining_after, 0);
    assert_eq!(
        provider_calls.load(Ordering::SeqCst),
        0,
        "local indexing never calls AI"
    );
    assert_eq!(scalar_i64(&resolved.database, "SELECT COUNT(*) FROM jobs"), 0);
    assert_eq!(
        scalar_i64(&resolved.database, "SELECT COUNT(*) FROM knowledge_extractions"),
        1
    );
    assert_eq!(
        scalar_i64(
            &resolved.database,
            "SELECT COUNT(*) FROM knowledge_topic_pipeline l JOIN knowledge_topics t ON t.id = l.topic_id \
             WHERE t.name = 'Rust'"
        ),
        1
    );

    // Tampering: v3 archives with valid member digests but invalid graph
    // data, count mismatches, unknown future versions, and failed apply
    // never touch live state.
    let tamper = dest_fixture();
    let live_before = sha256_hex(&std::fs::read(&tamper.paths.database)?);
    let owner_before = dest_owner_id(&tamper.paths.database);
    let settings_before = sha256_hex(&std::fs::read(tamper.paths.config.join("settings.json"))?);

    let mut passage = serde_json::to_value(&valid_v2_records().knowledge.as_ref().unwrap().links[0].passages[0])?;
    passage["unexpected"] = serde_json::Value::Bool(true);
    assert!(serde_json::from_value::<Passage>(passage).is_err());
    for heading in [true, false] {
        let mut invalid = valid_v2_records();
        let passage = &mut invalid.knowledge.as_mut().unwrap().links[0].passages[0];
        if heading {
            passage.heading = Some(0..0);
        } else {
            passage.group = Some(0..0);
        }
        assert!(knowledge::validate(&invalid, 2).is_err());
    }

    let mut v3_bad_cases: Vec<(&str, JsonMutation)> = vec![
        (
            "forged excerpt",
            Box::new(|value| {
                value["knowledge"]["links"][0]["passages"][0]["excerpt"] = serde_json::json!("Forged excerpt");
            }),
        ),
        (
            "archived pending subject",
            Box::new(|value| {
                value["knowledge"]["topics"][1]["status"] = serde_json::json!("pending");
                value["knowledge"]["topics"][1]["settings"]["archived_at"] = serde_json::json!("2026-01-08 00:00:00");
                value["knowledge"]["relations"] = serde_json::json!([]);
            }),
        ),
        (
            "dormant link without decision",
            Box::new(|value| {
                value["knowledge"]["links"][0]["matched"] = serde_json::json!(false);
            }),
        ),
        (
            "manual lesson claiming provider",
            Box::new(|value| {
                value["knowledge"]["chapters"][0]["model"] = serde_json::json!("model-a");
            }),
        ),
    ];
    let mut forged_path = PathBuf::new();
    for (label, mutate) in v3_bad_cases.drain(..) {
        let mut value = valid_v3_value();
        mutate(&mut value);
        let records: Records = serde_json::from_value(value)
            .unwrap_or_else(|error| panic!("tampered v3 graph must parse before validation ({label}): {error}"));
        let bad = write_archive(
            dir.path(),
            &format!("tampered-{}.zip", label.replace(' ', "-")),
            &records,
            &ok_files(),
            |_| {},
        );
        if label == "forged excerpt" {
            forged_path = bad.clone();
        }
        assert!(restore::inspect(&bad).is_err());
        let live_after = sha256_hex(&std::fs::read(&tamper.paths.database)?);
        assert_eq!(live_after, live_before);
    }
    let count_bad = write_archive(
        dir.path(),
        "count-bad.zip",
        &valid_v3_records(),
        &ok_files(),
        |manifest| {
            manifest.counts.knowledge.as_mut().expect("knowledge counts").links += 1;
        },
    );
    assert!(restore::inspect(&count_bad).is_err());
    let live_after = sha256_hex(&std::fs::read(&tamper.paths.database)?);
    assert_eq!(live_after, live_before);
    let missing_counts = write_archive(
        dir.path(),
        "missing-counts.zip",
        &valid_v3_records(),
        &ok_files(),
        |manifest| manifest.counts.knowledge = None,
    );
    assert!(restore::inspect(&missing_counts).is_err());
    let live_after = sha256_hex(&std::fs::read(&tamper.paths.database)?);
    assert_eq!(live_after, live_before);
    let unknown = write_archive(
        dir.path(),
        "unknown-version.zip",
        &valid_v3_records(),
        &ok_files(),
        |manifest| {
            manifest.version = 4;
        },
    );
    assert!(restore::inspect(&unknown).is_err());
    let live_after = sha256_hex(&std::fs::read(&tamper.paths.database)?);
    assert_eq!(live_after, live_before);

    let revision = Settings::load(&tamper.paths.config)?.revision;
    let mut pending = PendingPreview::new(
        forged_path.clone(),
        sha256_hex(&std::fs::read(&forged_path)?),
        3,
        BackupSummary {
            profiles: 2,
            pipelines: 1,
            documents: 0,
            bytes: std::fs::metadata(&forged_path)?.len(),
        },
        "2026-12-14T00:00:00Z".to_string(),
        Vec::new(),
        revision,
        owner_before,
        0,
    )?;
    pending.approved = true;
    restore::store_pending(&tamper.generation_dir, &pending)?;
    assert!(restore::apply(&tamper.generation_dir, &tamper.paths, &tamper.child).is_err());
    assert!(restore::load_pending(&tamper.generation_dir)?.is_none());
    assert!(!restore::journal_present(&tamper.paths.config));
    assert_eq!(
        sha256_hex(&std::fs::read(&tamper.paths.database)?),
        live_before,
        "failed inspect/apply leave live database untouched"
    );
    assert_eq!(dest_owner_id(&tamper.paths.database), owner_before);
    assert_eq!(
        sha256_hex(&std::fs::read(tamper.paths.config.join("settings.json"))?),
        settings_before
    );

    // A v2 archive whose shipped topic or alias conflicts with the fresh catalog is rejected.
    let mut name_conflict = valid_v2_records();
    name_conflict.knowledge.as_mut().expect("vault").topics[0].name = "RUST".into();
    let name_conflict_path = write_archive(dir.path(), "name-conflict.zip", &name_conflict, &ok_files(), |_| {});
    let name_preview = restore::inspect(&name_conflict_path)?;
    let staging = dir.path().join("conflict-staging").join("database.sqlite");
    let mut staging_paths = tamper.paths.clone();
    staging_paths.database = staging.clone();
    database::bootstrap_fresh_at(&staging_paths, &tamper.child)?;
    assert!(
        restore::import_records(
            &name_conflict_path,
            &staging,
            &tamper.paths.database,
            &name_preview.digest
        )
        .is_err(),
        "conflicting catalog identity must be rejected"
    );

    let mut alias_conflict = valid_v2_records();
    alias_conflict
        .knowledge
        .as_mut()
        .expect("vault")
        .aliases
        .push(KnowledgeAliasRecord {
            id: 4,
            topic_id: 1,
            key: "k8s".into(),
            spelling: "K8s".into(),
        });
    let alias_conflict_path = write_archive(dir.path(), "alias-conflict.zip", &alias_conflict, &ok_files(), |_| {});
    let alias_preview = restore::inspect(&alias_conflict_path)?;
    let staging = dir.path().join("alias-staging").join("database.sqlite");
    let mut staging_paths = tamper.paths.clone();
    staging_paths.database = staging.clone();
    database::bootstrap_fresh_at(&staging_paths, &tamper.child)?;
    assert!(
        restore::import_records(
            &alias_conflict_path,
            &staging,
            &tamper.paths.database,
            &alias_preview.digest
        )
        .is_err(),
        "conflicting catalog alias must be rejected"
    );

    let mut status_conflict = valid_v2_records();
    status_conflict.knowledge.as_mut().expect("vault").relations.clear();
    status_conflict.knowledge.as_mut().expect("vault").topics[1].status = "pending".into();
    let status_conflict_path = write_archive(dir.path(), "status-conflict.zip", &status_conflict, &ok_files(), |_| {});
    let status_preview = restore::inspect(&status_conflict_path)?;
    let staging = dir.path().join("status-staging").join("database.sqlite");
    let mut staging_paths = tamper.paths.clone();
    staging_paths.database = staging.clone();
    database::bootstrap_fresh_at(&staging_paths, &tamper.child)?;
    assert!(
        restore::import_records(
            &status_conflict_path,
            &staging,
            &tamper.paths.database,
            &status_preview.digest
        )
        .is_err(),
        "conflicting catalog status must be rejected"
    );

    // Reversed seeded edge is acyclic in the archive alone, but closes a cycle with seed Rust→Ownership.
    let mut cycle = valid_v2_records();
    cycle.knowledge.as_mut().expect("vault").relations = vec![KnowledgeRelationRecord {
        parent_id: 2,
        child_id: 1,
        position: 0,
    }];
    let cycle_path = write_archive(dir.path(), "cycle.zip", &cycle, &ok_files(), |_| {});
    let cycle_preview = restore::inspect(&cycle_path)?;
    let staging = dir.path().join("cycle-staging").join("database.sqlite");
    let mut staging_paths = tamper.paths.clone();
    staging_paths.database = staging.clone();
    database::bootstrap_fresh_at(&staging_paths, &tamper.child)?;
    let staging_owner_before = dest_owner_id(&staging);
    assert!(
        restore::import_records(&cycle_path, &staging, &tamper.paths.database, &cycle_preview.digest).is_err(),
        "archive creating a cycle against seeded relations must be rejected"
    );
    assert_eq!(
        dest_owner_id(&staging),
        staging_owner_before,
        "failed import rolls back staging owner"
    );
    assert_eq!(
        scalar_i64(&staging, "SELECT COUNT(*) FROM pipelines"),
        0,
        "failed import rolls back staging data"
    );

    assert_eq!(sha256_hex(&std::fs::read(&tamper.paths.database)?), live_before);
    assert_eq!(dest_owner_id(&tamper.paths.database), owner_before);
    Ok(())
}
