#![cfg(feature = "standalone")]

use std::io::Read as _;
use std::path::{Path, PathBuf};

use app::models::{Intent, JobPayload, PageType, Passage};
use app::services::cv_import;
use app::services::knowledge::handbook::{Content, Example, Lesson};
use app::services::knowledge::{Field, fingerprint, key};
use app::standalone::backup::{self, Manifest, Records};
use app::standalone::credentials::CredentialBackend;
use app::standalone::knowledge::KnowledgeCounts;
use app::standalone::restore::{self, InspectionResult};
use app::standalone::settings::{AiPreferences, InstallationSecrets, Settings};
use app::standalone::transfer::{TransferState, TransferStore};
use app::standalone::{ChildConfig, Paths, Roots, update_install};
use laravel::testing::prelude::*;
use sha2::{Digest as _, Sha256};

struct Fixture {
    _dir: tempfile::TempDir,
    paths: Paths,
    canaries: Vec<String>,
    destination: PathBuf,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("ünïcode home #1");
    let roots = Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    };
    let paths = Paths::resolve(&roots, &Settings::default()).expect("resolve paths");
    for folder in [
        &paths.data,
        &paths.documents,
        &paths.media,
        &paths.config,
        &paths.backups,
    ] {
        std::fs::create_dir_all(folder).expect("fixture dirs");
    }

    // Installation secrets + identity + AI preference canaries: none of
    // these may ever reach the archive.
    let secrets = InstallationSecrets::generate().expect("secrets");
    secrets.write(&paths.config).expect("write secrets");
    let installation_id = "installation-canary-id-1234".to_string();
    std::fs::write(
        paths.config.join("installation.json"),
        serde_json::json!({ "version": 1, "installation_id": installation_id, "state": "ready" }).to_string(),
    )
    .expect("marker");
    let settings = Settings {
        browser_executable: Some(PathBuf::from("/canary/browser/Chrome-canary")),
        ai: Some(AiPreferences {
            provider: app::config::services::AiProvider::OpenRouter,
            model: "canary-model".to_string(),
            endpoint: Some("https://custom-endpoint-canary.example/v1".to_string()),
            effort: Some("high".to_string()),
            session_id: Some("ai-session-canary".to_string()),
            evaluation_timeout_seconds: 300,
            credential_ref: Some("credential-ref-canary".to_string()),
        }),
        ..Settings::default()
    };
    settings.write(&paths.config, 0).expect("write settings");

    let mut canaries = vec![
        secrets.app_key.clone(),
        secrets.reverb_app_id.clone(),
        secrets.reverb_app_key.clone(),
        secrets.reverb_app_secret.clone(),
        installation_id,
        "custom-endpoint-canary.example".to_string(),
        "ai-session-canary".to_string(),
        "credential-ref-canary".to_string(),
        "/canary/browser/Chrome-canary".to_string(),
        "job-payload-canary".to_string(),
        "session-cookie-canary".to_string(),
        "reasoning-canary".to_string(),
        "workflow-run-canary".to_string(),
        "target-id-canary".to_string(),
        "apply-current-url-canary".to_string(),
        "symlink-target-canary".to_string(),
    ];
    for path in [
        &paths.data,
        &paths.config,
        &paths.documents,
        &paths.media,
        &paths.database,
        &paths.cache,
        &paths.browser_profile,
    ] {
        canaries.push(path.to_string_lossy().into_owned());
    }

    // ---- database (only the tables the export reads, plus decoy
    // executable-work tables that must never be exported) ----
    let conn = rusqlite::Connection::open(&paths.database).expect("open db");
    conn.execute_batch(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, email TEXT, phone TEXT, role TEXT, password TEXT, remember_token TEXT, email_verified_at TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE local_workspaces (id INTEGER PRIMARY KEY, user_id INTEGER, password_enabled INTEGER, session_epoch INTEGER, onboarding_step TEXT, contact_name TEXT, contact_email TEXT, contact_phone TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE cvs (id INTEGER PRIMARY KEY, cv_type TEXT, profile_name TEXT, base_cv_id INTEGER, full_name TEXT, role TEXT, location TEXT, linkedin_url TEXT, github_url TEXT, summary TEXT, work_history TEXT, skills TEXT, projects TEXT, education TEXT, certificates TEXT, status INTEGER, pipeline_id INTEGER, created_at TEXT, updated_at TEXT);
         CREATE TABLE cover_letters (id INTEGER PRIMARY KEY, pipeline_id INTEGER, cv_id INTEGER, full_name TEXT, role TEXT, location TEXT, linkedin_url TEXT, github_url TEXT, content TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE pipelines (id INTEGER PRIMARY KEY, url TEXT, original_url TEXT, source_url TEXT, status TEXT, payload TEXT, error TEXT, applied_at TEXT, fetched_at TEXT, evaluated_at TEXT, evaluation_started_at TEXT, source_id INTEGER, created_at TEXT, updated_at TEXT);
         CREATE TABLE scans (id INTEGER PRIMARY KEY, pipeline_id INTEGER, cv_id INTEGER, score REAL, decision TEXT, archetype TEXT, confidence TEXT, summary TEXT, evaluation TEXT, model TEXT, evaluated_at TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE knowledge_cleared_scans (scan_id INTEGER PRIMARY KEY REFERENCES scans(id) ON DELETE CASCADE);
         CREATE TABLE scan_runs (id INTEGER PRIMARY KEY, user_id INTEGER, cv_id INTEGER, status TEXT, input TEXT, force INTEGER, max_jobs INTEGER, evaluated INTEGER, skipped INTEGER, failed INTEGER, duplicates INTEGER, error TEXT, started_at TEXT, finished_at TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE scan_sources (id INTEGER PRIMARY KEY, user_id INTEGER, url TEXT, enabled INTEGER, kind TEXT, needs_browser INTEGER, mapping TEXT, body_hash TEXT, favicon_path TEXT, favicon_type TEXT, favicon_attempted_at TEXT, last_fetched_at TEXT, last_error TEXT, created_at TEXT, updated_at TEXT, scan_interval_seconds INTEGER, next_fetch_at TEXT, fetching_since TEXT);
         CREATE TABLE scan_source_settings (id INTEGER PRIMARY KEY, scan_source_id INTEGER, start_folded INTEGER, tags TEXT, pinned_at TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE assistant_messages (id INTEGER PRIMARY KEY, user_id INTEGER, role TEXT, status TEXT, content TEXT, reasoning TEXT, activities TEXT, results TEXT, model TEXT, error TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE apply_runs (id INTEGER PRIMARY KEY, user_id INTEGER, pipeline_id INTEGER, workflow_run_id TEXT, status TEXT, phase INTEGER, current_url TEXT, target_id TEXT, application_started INTEGER, message TEXT, error TEXT, steps TEXT, finished_at TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE jobs (id INTEGER PRIMARY KEY, queue TEXT, payload TEXT);
         CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id INTEGER, ip_address TEXT, user_agent TEXT, payload TEXT, last_activity TEXT);
         CREATE TABLE cache (key TEXT PRIMARY KEY, value TEXT);
         CREATE TABLE knowledge_categories (id INTEGER PRIMARY KEY, name TEXT, key TEXT, source_label TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE knowledge_catalog_state (id INTEGER PRIMARY KEY, fallback_category_id INTEGER, revision INTEGER, run_id INTEGER, after_id INTEGER, through_id INTEGER, run_revision INTEGER);
         CREATE TABLE knowledge_topics (id INTEGER PRIMARY KEY, name TEXT, category_id INTEGER, status TEXT, created_at TEXT, updated_at TEXT, seed_key TEXT, archived_at TEXT, recognize_versions INTEGER NOT NULL DEFAULT 0, professional INTEGER NOT NULL DEFAULT 0, case_sensitive INTEGER NOT NULL DEFAULT 0, require_review INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE knowledge_topic_aliases (id INTEGER PRIMARY KEY, key TEXT, topic_id INTEGER, spelling TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE knowledge_topic_relations (id INTEGER PRIMARY KEY, parent_id INTEGER, child_id INTEGER, position INTEGER, created_at TEXT, updated_at TEXT);
         CREATE TABLE knowledge_resources (id INTEGER PRIMARY KEY, topic_id INTEGER, kind TEXT, title TEXT, url TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE knowledge_extractions (id INTEGER PRIMARY KEY, pipeline_id INTEGER, scan_id INTEGER, fingerprint TEXT, contract INTEGER, observations TEXT, complete INTEGER, company TEXT, company_key TEXT, title TEXT, title_key TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE knowledge_topic_pipeline (topic_id INTEGER, pipeline_id INTEGER, extraction_id INTEGER, intent TEXT, passages TEXT, decision TEXT, created_at TEXT, updated_at TEXT, matched INTEGER NOT NULL DEFAULT 1);
         CREATE TABLE knowledge_chapters (id INTEGER PRIMARY KEY, topic_id INTEGER, kind TEXT, objective TEXT, objective_key TEXT, state TEXT, attempt INTEGER, started_at TEXT, content TEXT, model TEXT, generated_at TEXT, created_at TEXT, updated_at TEXT, title TEXT, edited_at TEXT, archived_at TEXT, authorship TEXT NOT NULL DEFAULT 'generated', revision INTEGER NOT NULL DEFAULT 1);",
    )
    .expect("schema");

    let work = serde_json::json!([{ "company": "Acme", "company_url": "", "position": "Dev", "tagline": "", "location": "Remote", "start_date": "2020-01", "end_date": null, "bullets": ["Shipped things"] }]).to_string();
    let empty_list = "[]";
    conn.execute(
        "INSERT INTO users VALUES (1, 'Login Name', 'owner@local.invalid', '', 'admin', 'password-hash-canary', NULL, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )
    .expect("user");
    conn.execute(
        "INSERT INTO local_workspaces VALUES (1, 1, 1, 3, 'complete', 'Real Applicant', 'real@example.com', '+995 555 000 000', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )
    .expect("workspace");
    conn.execute(
        "INSERT INTO cvs VALUES (1, 'full_stack_developer', 'Same profile', NULL, 'Real Applicant', 'Developer', 'Tbilisi', '', '', 'Summary text', ?1, '[]', '[]', '[]', '[]', 1, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        rusqlite::params![work],
    )
    .expect("base cv");
    conn.execute(
        "INSERT INTO cvs VALUES (2, 'full_stack_developer', 'Same profile', 1, 'Real Applicant', 'Developer', 'Tbilisi', '', '', 'Tailored summary', ?1, '[]', '[]', '[]', '[]', 0, 10, '2026-01-02 00:00:00', '2026-01-02 00:00:00')",
        rusqlite::params![empty_list],
    )
    .expect("tailored cv");
    conn.execute(
        "INSERT INTO scan_sources VALUES (5, 1, 'https://jobs.example/feed', 0, 'json', 0, NULL, 'body-hash-canary', '/canary/favicon.ico', 'image/png', NULL, '2026-01-03 00:00:00', NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00', 900, '2026-01-04 00:00:00', NULL)",
        [],
    )
    .expect("paused source");
    conn.execute(
        "INSERT INTO scan_source_settings VALUES (7, 5, 1, '[\"remote\"]', '2026-01-04 00:00:00', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )
    .expect("source settings");
    let payload = serde_json::json!({ "title": "Backend Engineer", "company": "Acme", "url": "https://jobs.example/10", "raw_text": "Posting text" }).to_string();
    conn.execute(
        "INSERT INTO pipelines VALUES (10, 'https://jobs.example/10', 'https://jobs.example/10', NULL, 'fetched', ?1, NULL, NULL, '2026-01-05 00:00:00', NULL, '2026-01-05 00:00:00', 5, '2026-01-05 00:00:00', '2026-01-05 00:00:00')",
        rusqlite::params![payload],
    )
    .expect("pipeline evaluated");
    conn.execute(
        "INSERT INTO pipelines VALUES (11, 'https://jobs.example/11', 'https://jobs.example/11', NULL, 'fetched', NULL, NULL, NULL, '2026-01-06 00:00:00', NULL, NULL, 5, '2026-01-06 00:00:00', '2026-01-06 00:00:00')",
        [],
    )
    .expect("pipeline pending evaluation");
    let evaluation = serde_json::json!({
        "score": 82.0, "decision": "apply", "archetype": "backend", "confidence": "high",
        "summary": "Strong match", "dimensions": [], "strengths": ["Rust"], "gaps": [],
        "red_flags": [], "requirements": [], "next_action": "Apply"
    })
    .to_string();
    conn.execute(
        "INSERT INTO scans VALUES (20, 10, 2, 82.0, 'apply', 'backend', 'high', 'Strong match', ?1, 'canary-model', '2026-01-05 01:00:00', '2026-01-05 01:00:00', '2026-01-05 01:00:00')",
        rusqlite::params![evaluation],
    )
    .expect("scan");
    let letter = serde_json::json!({ "greeting": "Hello", "opening": "I saw the role", "highlights": [], "body": ["Body paragraph"], "closing": "Regards" }).to_string();
    conn.execute(
        "INSERT INTO cover_letters VALUES (30, 10, 2, 'Real Applicant', 'Developer', 'Tbilisi', '', '', ?1, '2026-01-05 02:00:00', '2026-01-05 02:00:00')",
        rusqlite::params![letter],
    )
    .expect("cover letter");
    conn.execute(
        "INSERT INTO scan_runs VALUES (40, 1, 1, 'running', '[\"https://jobs.example/10\"]', 0, 20, 3, 1, 0, 0, NULL, '2026-01-06 00:00:00', NULL, '2026-01-06 00:00:00', '2026-01-06 00:00:00')",
        [],
    )
    .expect("running scan run");
    let activities =
        serde_json::json!([{ "tool": "search_jobs", "input": { "q": "rust" }, "output": null, "error": null }])
            .to_string();
    conn.execute(
        "INSERT INTO assistant_messages VALUES (50, 1, 'assistant', 'streaming', 'Here is what I found.', 'reasoning-canary', ?1, '[]', 'canary-model', 'provider-error-canary', '2026-01-06 01:00:00', '2026-01-06 01:00:00')",
        rusqlite::params![activities],
    )
    .expect("assistant message");
    conn.execute(
        "INSERT INTO assistant_messages VALUES (51, 1, 'user', 'complete', 'Find remote Rust roles', NULL, '[]', '[]', NULL, NULL, '2026-01-06 00:59:00', '2026-01-06 00:59:00')",
        [],
    )
    .expect("user message");
    let steps =
        serde_json::json!([{ "step": "opened", "at": 1767225600, "url": "https://jobs.example/10" }]).to_string();
    conn.execute(
        "INSERT INTO apply_runs VALUES (60, 1, 10, 'workflow-run-canary', 'running', 2, 'https://apply-current-url-canary.example/', 'target-id-canary', 1, 'Filling the form', 'apply-error-canary', ?1, NULL, '2026-01-06 02:00:00', '2026-01-06 02:00:00')",
        rusqlite::params![steps],
    )
    .expect("running apply run");
    conn.execute("INSERT INTO jobs VALUES (1, 'apply', 'job-payload-canary')", [])
        .expect("pending job");
    conn.execute(
        "INSERT INTO sessions VALUES ('s1', 1, '127.0.0.1', 'UA', 'session-cookie-canary', '2026-01-06 00:00:00')",
        [],
    )
    .expect("session");
    conn.execute("INSERT INTO cache VALUES ('k', 'cache-canary')", [])
        .expect("cache");
    conn.execute(
        "INSERT INTO knowledge_categories (id, name, key, source_label, created_at, updated_at) VALUES \
         (1, 'Languages', 'languages', 'Languages', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
         (2, 'Frameworks and runtimes', 'frameworks and runtimes', 'Frameworks and runtimes', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
         (3, 'Databases', 'databases', 'Databases', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
         (4, 'Infrastructure', 'infrastructure', 'Infrastructure', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
         (5, 'Engineering practices', 'engineering practices', 'Engineering practices', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
         (6, 'Professional skills', 'professional skills', 'Professional skills', '2026-01-01 00:00:00', '2026-01-01 00:00:00'), \
         (7, 'Other', 'other', 'Other', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )
    .expect("categories");
    conn.execute(
        "INSERT INTO knowledge_catalog_state VALUES (1, 7, 1, 0, 0, NULL, NULL)",
        [],
    )
    .expect("catalog state");
    drop(conn);

    // ---- user files ----
    std::fs::write(paths.documents.join("resume.txt"), b"persistent resume bytes").expect("doc");
    std::fs::create_dir_all(paths.documents.join("sub")).expect("doc subdir");
    std::fs::write(paths.documents.join("sub/notes.txt"), b"notes bytes").expect("doc sub");
    #[cfg(unix)]
    {
        let outside = home.join("outside.txt");
        std::fs::write(&outside, b"symlink-target-canary").expect("outside");
        std::os::unix::fs::symlink(&outside, paths.documents.join("evil-link.txt")).expect("symlink");
    }
    std::fs::write(paths.media.join("intro.mp3"), b"mp3-bytes").expect("intro mp3");
    std::fs::write(paths.media.join("intro.mp4"), b"mp4-bytes").expect("intro mp4");
    std::fs::write(paths.media.join("other.txt"), b"not exported").expect("other media");

    let destination = home.join("exports").join("cv-workspace-2026-12-14.zip");
    std::fs::create_dir_all(destination.parent().expect("parent")).expect("export dir");

    // Server file credentials live beneath config and must never enter the archive.
    {
        use std::os::unix::fs::PermissionsExt as _;
        let config_mode = std::fs::metadata(&paths.config)
            .expect("config metadata")
            .permissions()
            .mode()
            & 0o777;
        if config_mode != 0o700 {
            std::fs::set_permissions(&paths.config, std::fs::Permissions::from_mode(0o700))
                .expect("private config mode");
        }
    }
    let credential_backend =
        app::standalone::credentials::FileBackend::new(paths.config.join("credentials")).expect("file backend");
    let credential_account = "cv-rust:backup-canary:custom:https://provider.example/v1:ref";
    credential_backend
        .set(credential_account, "credential-secret-canary")
        .expect("file credential fixture");
    canaries.push("credential-secret-canary".to_string());

    Fixture {
        _dir: dir,
        paths,
        canaries,
        destination,
    }
}

fn read_archive(destination: &Path) -> (Vec<String>, Vec<u8>, Manifest, Records) {
    let file = std::fs::File::open(destination).expect("archive file");
    let mut zip = zip::ZipArchive::new(file).expect("zip archive");
    let mut names = Vec::new();
    let mut all = Vec::new();
    let mut manifest_bytes = Vec::new();
    let mut records_bytes = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).expect("zip entry");
        let name = entry.name().to_string();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("entry bytes");
        match name.as_str() {
            "manifest.json" => manifest_bytes = bytes.clone(),
            "records.json" => records_bytes = bytes.clone(),
            _ => {}
        }
        all.extend_from_slice(&bytes);
        names.push(name);
    }
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes).expect("manifest parses");
    let records: Records = serde_json::from_slice(&records_bytes).expect("records parse");
    (names, all, manifest, records)
}

fn seed_valid_vault(fixture: &Fixture) {
    let job = JobPayload {
        title: Some("Backend Engineer".into()),
        company: Some("Acme".into()),
        location: None,
        description: Some("Posting text".into()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    };
    let passage = Passage {
        field: Field::Description,
        excerpt: "Posting text".into(),
        span: 0..12,
        intent: Intent::Required,
        heading: None,
        version: None,
        group: None,
    };
    let lesson = Content::Lesson(Lesson {
        explanation: "Explain Rust.".into(),
        examples: vec![Example {
            explanation: "Example.".into(),
            code: None,
        }],
        exercise: "Try it.".into(),
        solution: "Answer.".into(),
    });
    let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open vault fixture");
    conn.execute(
        "UPDATE pipelines SET status = 'evaluated', payload = ?1 WHERE id = 10",
        [serde_json::to_string(&job).expect("job payload")],
    )
    .expect("evaluated pipeline");
    conn.execute(
        "INSERT INTO knowledge_topics \
         (id, name, category_id, status, created_at, updated_at, seed_key, recognize_versions) \
         VALUES (1, 'Rust', 1, 'accepted', '2026-01-01 00:00:00', '2026-01-01 00:00:00', 'rust', 1)",
        [],
    )
    .expect("topic");
    conn.execute(
        "INSERT INTO knowledge_topic_aliases VALUES (1, 'rust', 1, 'Rust', '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        [],
    )
    .expect("alias");
    conn.execute(
        "INSERT INTO knowledge_extractions \
         (id, pipeline_id, scan_id, fingerprint, contract, observations, complete, company, company_key, title, title_key, created_at, updated_at) \
         VALUES (1, 10, 20, ?1, 1, NULL, 0, 'Acme', 'acme', 'Backend Engineer', 'backend engineer', '2026-01-07 00:00:00', '2026-01-07 00:00:00')",
        [fingerprint(&job)],
    )
    .expect("extraction");
    conn.execute(
        "INSERT INTO knowledge_topic_pipeline \
         (topic_id, pipeline_id, extraction_id, intent, passages, decision, created_at, updated_at, matched) \
         VALUES (1, 10, 1, 'required', ?1, NULL, '2026-01-07 00:00:00', '2026-01-07 00:00:00', 1)",
        [serde_json::to_string(&vec![passage]).expect("passages")],
    )
    .expect("link");
    conn.execute(
        "INSERT INTO knowledge_chapters \
         (id, topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, generated_at, \
          created_at, updated_at, title, authorship, revision) \
         VALUES (1, 1, 'lesson', 'Learn Rust', ?1, 'ready', 1, NULL, ?2, 'fixture-model', '2026-01-08 00:00:00', \
                 '2026-01-08 00:00:00', '2026-01-08 00:00:00', 'Learn Rust', 'generated', 1)",
        rusqlite::params![key("Learn Rust"), serde_json::to_string(&lesson).expect("lesson")],
    )
    .expect("chapter");
}

fn assert_export_fails_without_artifacts(fixture: &Fixture) {
    let result = backup::export(&fixture.paths, &fixture.destination);
    assert!(result.is_err(), "corrupt current Vault row must fail export");
    assert!(!fixture.destination.exists(), "no partial archive left behind");
    let parent = fixture.destination.parent().expect("destination parent");
    let exports: Vec<_> = std::fs::read_dir(parent)
        .expect("export dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(exports.is_empty(), "no temp archive left behind: {exports:?}");
    let backups: Vec<_> = std::fs::read_dir(&fixture.paths.backups)
        .expect("backups dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(backups.is_empty(), "no snapshot left behind: {backups:?}");
}

#[test]
fn knowledge_export_rejects_corrupt_current_rows() {
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute("UPDATE knowledge_chapters SET model = '' WHERE id = 1", [])
            .expect("corrupt model");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        let passages = serde_json::json!([{
            "field": "description",
            "excerpt": "Forged excerpt",
            "span": { "start": 0, "end": 12 },
            "intent": "required",
            "heading": null,
            "version": null,
            "group": null
        }])
        .to_string();
        conn.execute(
            "UPDATE knowledge_topic_pipeline SET passages = ?1 WHERE pipeline_id = 10",
            [passages],
        )
        .expect("corrupt passage");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute(
            "UPDATE knowledge_topic_pipeline SET passages = 'not json' WHERE pipeline_id = 10",
            [],
        )
        .expect("malformed passage");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        let observations = serde_json::json!([{
            "term": "Posting",
            "category": "Other",
            "intent": "required",
            "evidence": "Invented evidence"
        }])
        .to_string();
        conn.execute(
            "UPDATE knowledge_extractions SET observations = ?1, complete = 1 WHERE id = 1",
            [observations],
        )
        .expect("invalid observations");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute(
            "UPDATE knowledge_extractions SET fingerprint = ?1 WHERE id = 1",
            ["0".repeat(64)],
        )
        .expect("invalid fingerprint");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute("UPDATE knowledge_chapters SET model = NULL WHERE id = 1", [])
            .expect("missing generated model");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute("UPDATE knowledge_chapters SET authorship = 'robot' WHERE id = 1", [])
            .expect("invalid authorship");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute("UPDATE knowledge_chapters SET authorship = 'manual' WHERE id = 1", [])
            .expect("manual lesson claiming model");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute(
            "UPDATE knowledge_topic_pipeline SET matched = 0, decision = NULL WHERE pipeline_id = 10",
            [],
        )
        .expect("dormant link without decision");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute(
            "UPDATE knowledge_topics SET status = 'pending', archived_at = '2026-01-08 00:00:00' WHERE id = 1",
            [],
        )
        .expect("archived pending subject");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute(
            "UPDATE knowledge_topics SET seed_key = 'not-a-built-in' WHERE id = 1",
            [],
        )
        .expect("unknown built-in seed");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
    {
        let fixture = fixture();
        seed_valid_vault(&fixture);
        let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
        conn.execute(
            "UPDATE knowledge_catalog_state SET fallback_category_id = 999 WHERE id = 1",
            [],
        )
        .expect("invalid fallback");
        drop(conn);
        assert_export_fails_without_artifacts(&fixture);
    }
}

#[test]
fn knowledge_export_excludes_stale_and_pending_rows() {
    let fixture = fixture();
    seed_valid_vault(&fixture);
    let conn = rusqlite::Connection::open(&fixture.paths.database).expect("open");
    conn.execute(
        "INSERT INTO knowledge_extractions \
         (id, pipeline_id, scan_id, fingerprint, contract, observations, complete, company, company_key, title, title_key, created_at, updated_at) \
         VALUES (2, 10, 20, 'old-contract', 0, NULL, 0, 'Acme', 'acme', 'Backend Engineer', 'backend engineer', '2026-01-07 00:00:00', '2026-01-07 00:00:00')",
        [],
    )
    .expect("old contract extraction");
    conn.execute(
        "INSERT INTO knowledge_topic_pipeline \
         (topic_id, pipeline_id, extraction_id, intent, passages, decision, created_at, updated_at) \
         VALUES (1, 10, 2, 'required', '[]', NULL, '2026-01-07 00:00:00', '2026-01-07 00:00:00')",
        [],
    )
    .expect("old contract link");
    conn.execute(
        "INSERT INTO knowledge_chapters \
         (id, topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, generated_at, created_at, updated_at) \
         VALUES \
         (2, 1, 'lesson', 'Pending row', 'pending row', 'pending', 1, '2026-01-09 00:00:00', NULL, NULL, NULL, '2026-01-09 00:00:00', '2026-01-09 00:00:00'), \
         (3, 1, 'lesson', 'Failed row', 'failed row', 'failed', 2, '2026-01-10 00:00:00', NULL, NULL, NULL, '2026-01-10 00:00:00', '2026-01-10 00:00:00')",
        [],
    )
    .expect("pending and failed claims");
    drop(conn);

    backup::export(&fixture.paths, &fixture.destination).expect("stale rows export cleanly");
    let (_entries, _all, manifest, exported) = read_archive(&fixture.destination);
    assert_eq!(manifest.version, 3);
    let vault = exported.knowledge.expect("vault block");
    assert_eq!(vault.topics.len(), 1);
    assert_eq!(
        vault.topics[0]
            .settings
            .as_ref()
            .and_then(|settings| settings.seed_key.as_deref()),
        Some("rust")
    );
    assert_eq!(vault.categories.as_ref().map(Vec::len), Some(7));
    assert_eq!(vault.fallback_category_id, Some(7));
    assert_eq!(vault.aliases.len(), 1);
    assert_eq!(vault.extractions.len(), 1);
    assert_eq!(vault.extractions[0].id, 1);
    assert_eq!(vault.links.len(), 1);
    assert_eq!(vault.links[0].extraction_id, 1);
    assert_eq!(vault.links[0].matched, Some(true));
    assert_eq!(vault.chapters.len(), 1);
    assert_eq!(vault.chapters[0].objective, "Learn Rust");
    assert_eq!(vault.chapters[0].authorship.as_deref(), Some("generated"));
    assert_eq!(vault.chapters[0].title.as_deref(), Some("Learn Rust"));
}

#[test]
fn workspace_archive_is_logical_and_secret_free() {
    let fixture = fixture();
    let summary = backup::export(&fixture.paths, &fixture.destination).expect("export");

    assert_eq!(summary.profiles, 2);
    assert_eq!(summary.pipelines, 2);
    assert_eq!(summary.documents, 2);
    assert_eq!(
        summary.bytes,
        std::fs::metadata(&fixture.destination).expect("metadata").len()
    );

    // The real export must pass restore inspection unchanged (Task 2
    // contract): recomputed digest/counts, profiles == 2.
    let inspected = app::standalone::restore::inspect(&fixture.destination).expect("export inspects");
    assert_eq!(inspected.summary.profiles, 2);
    assert_eq!(inspected.summary.documents, 2);
    assert_eq!(inspected.digest.len(), 64);

    let (entries, all_bytes, manifest, exported) = read_archive(&fixture.destination);
    assert!(
        entries
            .iter()
            .all(|name| !name.contains("credential") && !name.contains("server-credentials")),
        "credential files never enter the workspace archive: {entries:?}"
    );
    assert!(
        !all_bytes
            .windows(b"credential-secret-canary".len())
            .any(|window| window == b"credential-secret-canary"),
        "credential secret never enters the workspace archive"
    );
    assert_eq!(manifest.format, "cv.workspace");
    assert_eq!(manifest.version, 3);
    assert_eq!(
        manifest.counts.knowledge,
        Some(KnowledgeCounts {
            categories: Some(7),
            ..KnowledgeCounts::default()
        })
    );
    assert_eq!(
        exported.knowledge.as_ref().map(|vault| (
            vault.topics.len(),
            vault.aliases.len(),
            vault.relations.len(),
            vault.extractions.len(),
            vault.links.len(),
            vault.chapters.len(),
            vault.categories.as_ref().map(Vec::len),
            vault.fallback_category_id,
        )),
        Some((0, 0, 0, 0, 0, 0, Some(7), Some(7)))
    );
    assert!(entries.iter().any(|name| name == "records.json"));
    assert!(!entries.iter().any(|name| name == "database.sqlite"));
    for canary in &fixture.canaries {
        assert!(
            !all_bytes
                .windows(canary.len())
                .any(|window| window == canary.as_bytes()),
            "secret/path canary leaked into archive: {canary}"
        );
        assert!(
            !entries.iter().any(|name| name.contains(canary)),
            "canary leaked into an entry name: {canary}"
        );
    }
    assert_eq!(exported.source_settings[0].tags, ["remote"]);

    // Manifest digests recompute from the archived bytes.
    let file = std::fs::File::open(&fixture.destination).expect("archive file");
    let mut zip = zip::ZipArchive::new(file).expect("zip archive");
    for member in &manifest.members {
        let mut entry = zip.by_name(&member.name).expect("member entry");
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("member bytes");
        assert_eq!(sha256_hex(&bytes), member.sha256, "digest mismatch for {}", member.name);
        assert_eq!(bytes.len() as u64, member.bytes);
    }
    assert_eq!(
        manifest.uncompressed_size,
        manifest.members.iter().map(|member| member.bytes).sum::<u64>()
    );

    // No snapshot or sibling temp is left behind, and nothing executable
    // (queued/running work) is present in any form.
    let backups: Vec<_> = std::fs::read_dir(&fixture.paths.backups)
        .expect("backups dir")
        .filter_map(Result::ok)
        .collect();
    assert!(backups.is_empty(), "snapshot temp leaked: {backups:?}");
    let exports: Vec<_> = std::fs::read_dir(fixture.destination.parent().expect("parent"))
        .expect("export dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(exports, ["cv-workspace-2026-12-14.zip"]);
}

/// The internal CLI role: a marked one-shot child with a read-only
/// snapshot URL and supervisor-handed paths writes the same archive.
/// (An unmarked invocation never reaches the command in standalone
/// builds — `main` launches the supervisor instead, Plan 03 rules.)
#[test]
fn workspace_export_child_writes_archive() {
    let fixture = fixture();
    let runtime = app::standalone::assets::prepare(&fixture.paths.data).expect("prepare runtime");
    let secrets = InstallationSecrets::load(&fixture.paths.config).expect("secrets");
    let pair = |key: &str, value: &Path| (key.to_string(), value.to_string_lossy().into_owned());
    let config = app::standalone::ChildConfig {
        executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
        runtime,
        config_file: fixture.paths.data.join("export-child.json"),
        overrides: vec![
            ("APP_KEY".to_string(), secrets.app_key.clone()),
            (
                "DATABASE_URL".to_string(),
                app::standalone::database::read_only_url(&fixture.paths.database).expect("ro url"),
            ),
            pair("STANDALONE_CONFIG_DIR", &fixture.paths.config),
            pair("STANDALONE_DATA_DIR", &fixture.paths.data),
            pair("STANDALONE_CACHE_DIR", &fixture.paths.cache),
            pair("STANDALONE_LOGS_DIR", &fixture.paths.logs),
            pair("STANDALONE_DATABASE_PATH", &fixture.paths.database),
            pair("STANDALONE_BACKUPS_DIR", &fixture.paths.backups),
            pair("STANDALONE_DOCUMENTS_DIR", &fixture.paths.documents),
            pair("BROWSER_PROFILE_DIR", &fixture.paths.browser_profile),
            pair("CV_MEDIA_PATH", &fixture.paths.media),
        ],
    };
    let destination = fixture.destination.to_string_lossy().into_owned();
    let mut child = app::standalone::child::run("workspace:export", &["--destination", &destination], &config)
        .expect("spawn export child");
    let status = child.wait().expect("export child exits");
    assert!(status.success(), "export child failed: {status}");
    let (_entries, _all, manifest, exported) = read_archive(&fixture.destination);
    assert_eq!(manifest.format, "cv.workspace");
    assert_eq!(exported.profiles.len(), 2);
}

fn server_child_config(
    paths: &Paths,
    runtime: PathBuf,
    config_file: PathBuf,
    live_database: Option<&Path>,
) -> ChildConfig {
    let secrets = InstallationSecrets::load(&paths.config).expect("secrets");
    let pair = |key: &str, value: &Path| (key.to_string(), value.to_string_lossy().into_owned());
    let mut overrides = vec![
        ("APP_KEY".to_string(), secrets.app_key.clone()),
        ("DATABASE_URL".to_string(), "sqlite::memory:".to_string()),
        pair("STANDALONE_CONFIG_DIR", &paths.config),
        pair("STANDALONE_DATA_DIR", &paths.data),
        pair("STANDALONE_CACHE_DIR", &paths.cache),
        pair("STANDALONE_LOGS_DIR", &paths.logs),
        pair("STANDALONE_BACKUPS_DIR", &paths.backups),
        pair("STANDALONE_DOCUMENTS_DIR", &paths.documents),
        pair("BROWSER_PROFILE_DIR", &paths.browser_profile),
        pair("CV_MEDIA_PATH", &paths.media),
    ];
    if let Some(database) = live_database {
        overrides.push(pair("STANDALONE_DATABASE_PATH", database));
    }
    ChildConfig {
        executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
        runtime,
        config_file,
        overrides,
    }
}

#[test]
fn server_export_is_a_valid_v3_archive_and_survives_update_retry() {
    let fixture = fixture();
    let generation = "server-export-generation-0001";
    let generation_dir = fixture.paths.config.join("generations").join(generation);
    std::fs::create_dir_all(&generation_dir).expect("generation dir");
    let revision = Settings::load(&fixture.paths.config).expect("settings").revision;
    let audience = "a".repeat(32);
    let store = TransferStore::new(&fixture.paths.config, generation).expect("transfer store");
    let view = store
        .begin_export(1, &audience, 3, revision, true)
        .expect("begin export");
    let slot = store.slot_paths(&view.id).expect("slot paths");

    // The tracked helper owns the live-consistent snapshot/export itself.
    let runtime = app::standalone::assets::prepare(&fixture.paths.data).expect("prepare runtime");
    let config = server_child_config(
        &fixture.paths,
        runtime.clone(),
        fixture.paths.data.join("server-export-child.json"),
        Some(&fixture.paths.database),
    );
    let destination = slot.export_zip_tmp.to_string_lossy().into_owned();
    let mut child = app::standalone::child::run("workspace:export", &["--destination", &destination], &config)
        .expect("spawn export child");
    assert!(
        child.wait().expect("export child exits").success(),
        "real export child writes the slot temp archive"
    );
    let export_artifacts: Vec<String> = std::fs::read_dir(&fixture.paths.backups)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("export-") || name.starts_with(".export-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        export_artifacts.is_empty(),
        "export helper cleaned its snapshot: {export_artifacts:?}"
    );

    let ready = store.complete_export(&view.id).expect("publish export");
    assert_eq!(ready.state, TransferState::Ready);
    assert!(ready.size > 0);
    assert_eq!(ready.size, std::fs::metadata(&slot.export_zip).unwrap().len());

    // Existing validator reads the exact bytes: v3, same counts, no secrets.
    let inspected = restore::inspect(&slot.export_zip).expect("server export validates");
    assert_eq!(inspected.version, 3);
    assert_eq!(inspected.summary.profiles, 2);
    assert_eq!(inspected.summary.pipelines, 2);
    assert_eq!(inspected.summary.documents, 2);
    assert_eq!(inspected.summary.bytes, ready.size);
    let (entries, all_bytes, manifest, exported) = read_archive(&slot.export_zip);
    assert_eq!(manifest.format, "cv.workspace");
    assert_eq!(manifest.version, 3);
    assert_eq!(manifest.counts.profiles, 2);
    assert_eq!(manifest.counts.pipelines, 2);
    assert_eq!(exported.profiles.len() as u64, manifest.counts.profiles);
    for canary in &fixture.canaries {
        assert!(
            !all_bytes
                .windows(canary.len())
                .any(|window| window == canary.as_bytes()),
            "secret canary leaked into server export: {canary}"
        );
        assert!(
            !entries.iter().any(|name| name.contains(canary)),
            "secret canary leaked into entry name: {canary}"
        );
    }
    assert!(!entries.iter().any(|name| name.contains("password")));

    // Repeated downloads stay available from the same session binding.
    for _ in 0..2 {
        let (mut file, size) = store
            .open_ready_export_for_download(&view.id, 1, &audience, 3, revision)
            .expect("ready export downloads");
        assert_eq!(size, ready.size);
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut bytes).expect("read download");
        assert_eq!(
            sha256_hex(&bytes),
            sha256_hex(&std::fs::read(&slot.export_zip).unwrap())
        );
    }
    store.remove_ready(&view.id).expect("remove ready export");

    // A partial/failed helper output never becomes Ready; retrying the
    // export in a fresh slot succeeds and produces the same valid archive.
    let retry = store
        .begin_export(1, &audience, 3, revision, true)
        .expect("begin retry export");
    let retry_slot = store.slot_paths(&retry.id).expect("retry slot");
    std::fs::write(&retry_slot.export_zip_tmp, b"partial").expect("partial output");
    assert!(store.complete_export(&retry.id).is_err(), "partial output rejected");
    assert!(!retry_slot.export_zip.exists(), "failed publish leaves no archive");
    let failed = store.fail_job(&retry.id, "export_failed").expect("mark failed");
    assert_eq!(failed.state, TransferState::Failed);
    assert_eq!(failed.error.as_deref(), Some("export_failed"));
    store.remove_ready(&retry.id).expect("clean failed slot");
    let retried = store
        .begin_export(1, &audience, 3, revision, true)
        .expect("begin third export");
    let retried_slot = store.slot_paths(&retried.id).expect("retried slot");
    let destination = retried_slot.export_zip_tmp.to_string_lossy().into_owned();
    let mut child = app::standalone::child::run("workspace:export", &["--destination", &destination], &config)
        .expect("spawn retry export child");
    assert!(child.wait().expect("retry child exits").success());
    let retried_ready = store.complete_export(&retried.id).expect("retry completes");
    assert_eq!(retried_ready.state, TransferState::Ready);
    assert!(restore::inspect(&retried_slot.export_zip).is_ok());
    assert!(retried_slot.export_zip.is_file());
    assert!(!retry_slot.export_zip_tmp.exists());
}

#[test]
fn server_inspect_helper_and_native_prepare_pending_share_preview() {
    let fixture = fixture();
    backup::export(&fixture.paths, &fixture.destination).expect("export fixture");
    let generation = "server-inspect-generation-0001";
    let generation_dir = fixture.paths.config.join("generations").join(generation);
    std::fs::create_dir_all(&generation_dir).expect("generation dir");
    let slot = fixture.paths.config.join("transfers").join("b".repeat(32));
    std::fs::create_dir_all(&slot).expect("slot dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).expect("slot mode");
    }
    let source = slot.join("upload.zip");
    let result_path = slot.join("preview.json");
    std::fs::copy(&fixture.destination, &source).expect("copy upload");

    let runtime = app::standalone::assets::prepare(&fixture.paths.data).expect("prepare runtime");
    let config = server_child_config(
        &fixture.paths,
        runtime,
        fixture.paths.data.join("server-inspect-child.json"),
        None,
    );
    let live_database = fixture.paths.database.to_string_lossy().into_owned();
    assert!(
        config
            .overrides
            .iter()
            .all(|(key, value)| key != "STANDALONE_DATABASE_PATH" && !value.contains(&live_database)),
        "archive helper config carries no live database path: {:?}",
        config.overrides
    );
    let env_value = |key: &str| {
        config
            .overrides
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(env_value("DATABASE_URL"), Some("sqlite::memory:"));
    assert_eq!(
        env_value("STANDALONE_CONFIG_DIR"),
        Some(fixture.paths.config.to_string_lossy().as_ref())
    );
    #[cfg(unix)]
    let original_db_mode = {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&fixture.paths.database)
            .expect("database metadata")
            .permissions()
            .mode()
            & 0o777;
        std::fs::set_permissions(&fixture.paths.database, std::fs::Permissions::from_mode(0o000))
            .expect("hide live database");
        mode
    };
    let source_arg = source.to_string_lossy().into_owned();
    let result_arg = result_path.to_string_lossy().into_owned();
    let mut child = app::standalone::child::run(
        "workspace:inspect",
        &["--source", &source_arg, "--result", &result_arg],
        &config,
    )
    .expect("spawn inspect child");
    assert!(
        child.wait().expect("inspect child exits").success(),
        "real inspect child writes the advisory result without live DB access"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&result_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let result = InspectionResult::load(&result_path, &source, &result_path).expect("bounded result schema");
    let preview = restore::inspect(&source).expect("existing validator");
    assert_eq!(result.digest, preview.digest);
    assert_eq!(result.archive_version, preview.version);
    assert_eq!(result.summary, preview.summary);
    assert_eq!(result.created_at, preview.created_at);
    assert_eq!(result.uncompressed_size, preview.uncompressed_size);

    // Shared preparation helper produces the same preview as direct native
    // preparation; live DB remains inaccessible and no secrets leak.
    let owner_arg = "1";
    let revision_arg = "9";
    let mut prepare = app::standalone::child::run(
        "workspace:prepare",
        &[
            "--source",
            &source_arg,
            "--generation",
            generation,
            "--owner",
            owner_arg,
            "--revision",
            revision_arg,
        ],
        &config,
    )
    .expect("spawn prepare child");
    assert!(
        prepare.wait().expect("prepare child exits").success(),
        "real prepare helper writes the pending preview without live DB access"
    );
    let pending = restore::load_pending(&generation_dir)
        .expect("load pending")
        .expect("pending preview");
    assert_eq!(pending.digest, preview.digest);
    assert_eq!(pending.digest, result.digest);
    assert_eq!(pending.archive_version, preview.version);
    assert_eq!(pending.summary, preview.summary);
    assert_eq!(pending.warnings, preview.warnings);
    assert_eq!(pending.uncompressed_size, preview.uncompressed_size);
    assert_eq!(pending.owner_id, 1);
    assert_eq!(pending.settings_revision, 9);
    assert_eq!(pending.preview_id.len(), 32);
    let native_dir = fixture.paths.config.join("generations/native-inspect-generation");
    std::fs::create_dir_all(&native_dir).expect("native generation dir");
    let native = restore::prepare_pending(&native_dir, &source, 1, 9).expect("native prepare pending");
    assert_eq!(native.digest, pending.digest);
    assert_eq!(native.archive_version, pending.archive_version);
    assert_eq!(native.summary, pending.summary);
    assert_eq!(native.warnings, pending.warnings);
    assert_eq!(native.uncompressed_size, pending.uncompressed_size);
    assert_eq!(native.owner_id, pending.owner_id);
    assert_eq!(native.settings_revision, pending.settings_revision);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            &fixture.paths.database,
            std::fs::Permissions::from_mode(original_db_mode),
        )
        .expect("restore live database mode");
    }
    let result_json = std::fs::read_to_string(&result_path).expect("result json");
    let pending_json = std::fs::read_to_string(generation_dir.join("restore-preview.json")).expect("pending json");
    for canary in fixture.canaries.iter().filter(|canary| !canary.starts_with('/')) {
        assert!(!result_json.contains(canary), "preview result leaked canary: {canary}");
        assert!(
            !pending_json.contains(canary),
            "pending preview leaked canary: {canary}"
        );
    }
}

#[test]
fn archive_includes_reviewable_history() {
    let fixture = fixture();
    backup::export(&fixture.paths, &fixture.destination).expect("export");
    let (entries, _all, _manifest, exported) = read_archive(&fixture.destination);

    // Profiles keep editable content plus logical links.
    let base = exported
        .profiles
        .iter()
        .find(|profile| profile.id == 1)
        .expect("base profile");
    assert!(base.active);
    assert_eq!(base.profile.full_name, "Real Applicant");
    assert_eq!(base.profile.work_history[0].company, "Acme");
    let tailored = exported
        .profiles
        .iter()
        .find(|profile| profile.id == 2)
        .expect("tailored profile");
    assert_eq!(tailored.base_cv_id, Some(1));
    assert_eq!(tailored.pipeline_id, Some(10));

    // History: scans, runs, sources, conversation, apply timeline, letter.
    assert_eq!(exported.scans[0].summary, "Strong match");
    assert_eq!(exported.scans[0].evaluation.strengths, ["Rust"]);
    assert_eq!(exported.scan_runs[0].status, "interrupted");
    assert_eq!(exported.scan_runs[0].evaluated, 3);
    assert_eq!(exported.cover_letters[0].content.body, ["Body paragraph"]);
    assert_eq!(exported.pipelines.len(), 2);
    assert!(
        exported
            .pipelines
            .iter()
            .any(|pipeline| pipeline.id == 11 && pipeline.evaluated_at.is_none())
    );
    assert_eq!(exported.assistant_messages[0].status, "interrupted");
    assert_eq!(exported.assistant_messages[0].content, "Here is what I found.");
    assert!(
        !serde_json::to_string(&exported.assistant_messages[0])
            .expect("assistant record serializes")
            .contains("reasoning")
    );
    assert_eq!(exported.apply_runs[0].status, "interrupted");
    assert_eq!(exported.apply_runs[0].steps[0].step, "opened");

    // The paused source stays reviewable with its original enabled state.
    assert!(!exported.sources[0].enabled);
    assert_eq!(exported.sources[0].scan_interval_seconds, 900);
    assert!(exported.source_settings[0].start_folded);
    assert!(exported.source_settings[0].pinned_at.is_some());

    // Contact is the real applicant contact; preferences carry only the
    // provider slug and model (no endpoint, session, or credential ref).
    assert_eq!(exported.contact.name.as_deref(), Some("Real Applicant"));
    assert_eq!(exported.contact.email.as_deref(), Some("real@example.com"));
    let preferences = exported.preferences.expect("preferences");
    assert_eq!(preferences.ai_provider.as_deref(), Some("openrouter"));
    assert_eq!(preferences.ai_model.as_deref(), Some("canary-model"));

    // User files: persistent documents and intro media only.
    assert!(entries.iter().any(|name| name == "files/documents/resume.txt"));
    assert!(entries.iter().any(|name| name == "files/documents/sub/notes.txt"));
    assert!(entries.iter().any(|name| name == "files/intro_media/intro.mp3"));
    assert!(entries.iter().any(|name| name == "files/intro_media/intro.mp4"));
    assert!(!entries.iter().any(|name| name.contains("evil-link")));
    assert!(!entries.iter().any(|name| name.contains("other.txt")));
}

#[laravel::test]
async fn update_profiles_import_from_last_saved_snapshot(_app: Application) -> laravel::Result<()> {
    let fixture = fixture();
    let paths = &fixture.paths;
    let canaries = &fixture.canaries;
    let id = "11111111111111111111111111111111";

    let wal = rusqlite::Connection::open(&paths.database).expect("wal connection");
    wal.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .expect("enable wal");
    wal.execute(
        "UPDATE cvs SET summary = ?1 WHERE id = 1",
        rusqlite::params!["Saved after download"],
    )
    .expect("late edit in WAL");

    let snapshot = update_install::save_recovery(paths, id).await?;
    drop(wal);
    assert_eq!(snapshot, paths.backups.join("update").join(id).join("database.sqlite"));

    let snapshot_conn = rusqlite::Connection::open_with_flags(&snapshot, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("snapshot opens read-only");
    let saved_summary: String = snapshot_conn
        .query_row("SELECT summary FROM cvs WHERE id = 1", [], |row| row.get(0))
        .expect("snapshot captured late WAL edit");
    assert_eq!(saved_summary, "Saved after download");
    drop(snapshot_conn);

    let profiles_dir = paths.backups.join("update").join(id).join("profiles");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&profiles_dir)
        .expect("profiles dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    files.sort();
    assert_eq!(files.len(), 2);
    assert_eq!(
        files[0].file_name().and_then(|name| name.to_str()),
        Some("profile-1.json")
    );
    assert_eq!(
        files[1].file_name().and_then(|name| name.to_str()),
        Some("profile-2.json")
    );
    let first = std::fs::read(&files[0]).expect("first profile");
    let second = std::fs::read(&files[1]).expect("second profile");

    assert_eq!(cv_import::parse_profile(&first).await?.summary, "Saved after download");
    assert!(cv_import::parse_profile(&second).await.is_ok());
    let first_draft = cv_import::parse_profile(&first).await?;
    let second_draft = cv_import::parse_profile(&second).await?;
    assert_eq!(first_draft.profile_name, "Same profile");
    assert_eq!(second_draft.profile_name, "Same profile");
    assert_eq!(second_draft.summary, "Tailored summary");
    let json: serde_json::Value = serde_json::from_slice(&first).expect("profile json");
    assert_eq!(json["format"], "cv.profile");
    assert_eq!(json["version"], 1);
    assert!(json["profile"].get("pipeline_id").is_none());
    assert!(
        canaries
            .iter()
            .all(|secret| !json.to_string().contains(secret.as_str()))
    );
    let second_json: serde_json::Value = serde_json::from_slice(&second).expect("second profile json");
    assert!(
        fixture
            .canaries
            .iter()
            .all(|secret| !second_json.to_string().contains(secret.as_str()))
    );
    Ok(())
}

#[laravel::test]
async fn update_recovery_is_all_or_stop(_app: Application) -> laravel::Result<()> {
    let empty = fixture();
    let empty_conn = rusqlite::Connection::open(&empty.paths.database).expect("empty db");
    empty_conn.execute("DELETE FROM cvs", []).expect("clear cvs");
    drop(empty_conn);
    let empty_id = "22222222222222222222222222222222";
    let empty_snapshot = update_install::save_recovery(&empty.paths, empty_id).await?;
    assert_eq!(
        empty_snapshot,
        empty
            .paths
            .backups
            .join("update")
            .join(empty_id)
            .join("database.sqlite")
    );
    let empty_profile_count = std::fs::read_dir(empty.paths.backups.join("update").join(empty_id).join("profiles"))
        .expect("empty profiles dir")
        .count();
    assert_eq!(empty_profile_count, 0);

    let oversized_fixture = fixture();
    let older_id = "33333333333333333333333333333333";
    let older_snapshot = update_install::save_recovery(&oversized_fixture.paths, older_id).await?;
    let older_profile = oversized_fixture
        .paths
        .backups
        .join("update")
        .join(older_id)
        .join("profiles/profile-1.json");
    let oversized_conn = rusqlite::Connection::open(&oversized_fixture.paths.database).expect("oversized db");
    oversized_conn
        .execute(
            "INSERT INTO cvs VALUES (3, 'full_stack_developer', 'Same profile', NULL, 'Real Applicant', 'Developer', 'Tbilisi', '', '', ?1, '[]', '[]', '[]', '[]', '[]', 0, NULL, '2026-01-03 00:00:00', '2026-01-03 00:00:00')",
            rusqlite::params!["x".repeat(cv_import::MAX_BYTES)],
        )
        .expect("oversized cv");
    drop(oversized_conn);
    let oversized_id = "44444444444444444444444444444444";
    let oversized_export = update_install::save_recovery(&oversized_fixture.paths, oversized_id).await;
    assert!(
        !oversized_fixture
            .paths
            .backups
            .join("update")
            .join(oversized_id)
            .join("profiles/profile-3.json")
            .exists()
    );
    assert!(older_snapshot.is_file() && older_profile.is_file());

    let blocked_fixture = fixture();
    let blocked_id = "55555555555555555555555555555555";
    let blocked_dir = blocked_fixture.paths.backups.join("update").join(blocked_id);
    std::fs::create_dir_all(&blocked_dir).expect("existing attempt dir");
    let sentinel = blocked_dir.join("sentinel.txt");
    std::fs::write(&sentinel, b"untouched").expect("sentinel");
    let blocked_export = update_install::save_recovery(&blocked_fixture.paths, blocked_id).await;
    assert!(oversized_export.is_err() && blocked_export.is_err());
    assert_eq!(std::fs::read(&sentinel).expect("sentinel read"), b"untouched");
    assert!(!blocked_dir.join("database.sqlite").exists());

    let existing = fixture();
    let existing_id = "66666666666666666666666666666666";
    let existing_snapshot = update_install::save_recovery(&existing.paths, existing_id).await?;
    let snapshot_before = std::fs::read(&existing_snapshot).expect("snapshot bytes");
    let existing_profile = existing
        .paths
        .backups
        .join("update")
        .join(existing_id)
        .join("profiles/profile-1.json");
    let profile_before = std::fs::read(&existing_profile).expect("profile bytes");
    assert!(
        update_install::save_recovery(&existing.paths, existing_id)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(&existing_snapshot).expect("snapshot after collision"),
        snapshot_before
    );
    assert_eq!(
        std::fs::read(&existing_profile).expect("profile after collision"),
        profile_before
    );

    let uppercase = existing_id.to_uppercase();
    let too_long = format!("{existing_id}0");
    for bad_id in ["", "abc", "../escape", uppercase.as_str(), too_long.as_str()] {
        assert!(update_install::save_recovery(&existing.paths, bad_id).await.is_err());
    }
    assert!(!existing.paths.backups.join("escape").exists());

    let root_blocked = fixture();
    std::fs::write(root_blocked.paths.backups.join("update"), b"blocked").expect("blocked root");
    assert!(
        update_install::save_recovery(&root_blocked.paths, "77777777777777777777777777777777")
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(root_blocked.paths.backups.join("update")).expect("blocked root read"),
        b"blocked"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let linked = fixture();
        let elsewhere = linked._dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::write(elsewhere.join("keep.txt"), b"keep").expect("keep");
        let link_id = "88888888888888888888888888888888";
        std::fs::create_dir_all(linked.paths.backups.join("update")).expect("update root");
        symlink(&elsewhere, linked.paths.backups.join("update").join(link_id)).expect("attempt link");
        assert!(update_install::save_recovery(&linked.paths, link_id).await.is_err());
        assert!(!elsewhere.join("database.sqlite").exists());

        let root_linked = fixture();
        let elsewhere_root = root_linked._dir.path().join("elsewhere-root");
        std::fs::create_dir_all(&elsewhere_root).expect("elsewhere root");
        symlink(&elsewhere_root, root_linked.paths.backups.join("update")).expect("root link");
        assert!(
            update_install::save_recovery(&root_linked.paths, link_id)
                .await
                .is_err()
        );
        assert!(!elsewhere_root.join(link_id).exists());
    }
    Ok(())
}
