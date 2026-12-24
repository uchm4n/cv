#![cfg(feature = "standalone")]

use std::fs;
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use app::config::services::RuntimePaths;
use app::models::{LocalSession, User};
use app::standalone::backup::MAX_TOTAL_BYTES;
use app::standalone::restore::{self, InspectionResult, PendingPreview};
use app::standalone::server::{MaintenanceLock, MaintenanceOperation};
use app::standalone::settings::{InstallationSecrets, Settings};
use app::standalone::transfer::{
    MAX_CHUNK_BYTES, MAX_RETAINED_TERMINAL_SLOTS, MAX_TRANSFER_BYTES, TRANSFER_TTL, TransferError, TransferKind,
    TransferState, TransferStore, TransferView,
};
use app::standalone::{ChildConfig, assets};
use laravel::db;
use laravel::hash;
use laravel::http::client::Attachment;
use laravel::model::update;
use laravel::testing::prelude::*;
use laravel::testing::{TestRequest, TestResponse};
use laravel::time::ToSpan;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const HOST: &str = "cv.example.com";
const ORIGIN: &str = "https://cv.example.com";
const CLIENT_IP: &str = "203.0.113.7";
const GENERATION: &str = "server-transfer-generation-0001";
const PASSWORD: &str = "correct horse battery staple";
const AUDIENCE_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const AUDIENCE_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-workspace-transfers-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    fs::create_dir_all(&dir).expect("fixture config dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("private config dir");
    }
    dir
}

fn server_app() -> Application {
    let dir = config_dir();
    Settings::default().write(&dir, 0).expect("initial settings");
    app::standalone::settings::ensure_installation(&dir).expect("installation marker fixture");
    let generation = dir.join("generations").join(GENERATION);
    fs::create_dir_all(generation.join("inbox")).expect("generation inbox");
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    )
    .expect("sysinfo");
    let started = system
        .process(sysinfo::Pid::from(std::process::id() as usize))
        .expect("own process")
        .start_time();
    fs::write(
        generation.join("generation.json"),
        json!({
            "version": 1,
            "generation": GENERATION,
            "owner_pid": std::process::id(),
            "owner_started": started,
        })
        .to_string(),
    )
    .expect("generation marker");
    fs::write(dir.join("active-generation"), GENERATION).expect("active generation");
    fs::write(generation.join("active-attempt"), "1").expect("active attempt");
    let apply_dir = dir.join("apply-fixture");
    fs::create_dir_all(&apply_dir).expect("apply fixture");
    app::testing::configure()
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("STANDALONE_ATTEMPT", "1")
        .with_env("CV_DISABLE_STARTUP_REGISTRATION", "1")
        .with_env("STANDALONE_APPLY_DIR", apply_dir.to_string_lossy().into_owned())
        .with_env("SESSION_COOKIE", "__Host-cv_testfixture")
        .with_env("SESSION_SECURE_COOKIE", "true")
        .with_env("SESSION_HTTP_ONLY", "true")
        .with_env("SESSION_PATH", "/")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

fn dir_of() -> PathBuf {
    laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .map(PathBuf::from)
        .expect("config dir env")
}

fn ingress(request: TestRequest) -> TestRequest {
    request
        .header("host", HOST)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", CLIENT_IP)
}

async fn owner() -> laravel::Result<User> {
    let mut owner = User::factory().admin().create().await?;
    let password_hash = hash::make(PASSWORD).await?;
    update!(owner {
        password: password_hash
    })
    .await?;
    let user_id = owner.id;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, true, 0, 'complete', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(owner)
}

async fn login(app: &Application) -> TestResponse {
    let response = ingress(app.post("/admin/login"))
        .header("origin", ORIGIN)
        .from("/admin/login")
        .form([("password", PASSWORD)])
        .await;
    response.assert_redirect_to("/admin");
    response
}

fn authed(app: &Application, method: &str, path: &str, session: &TestResponse) -> TestRequest {
    let request = match method {
        "GET" => app.get(path),
        "POST" => app.post(path),
        "PATCH" => app.patch(path),
        "DELETE" => app.delete(path),
        _ => panic!("unsupported test method"),
    };
    ingress(request)
        .header("origin", ORIGIN)
        .header("accept", "application/json")
        .with_cookies_from(session)
}

fn json_body(response: &TestResponse) -> Value {
    serde_json::from_str(&response.text()).expect("JSON response")
}

fn assert_private(response: &TestResponse) {
    let cache = response
        .headers()
        .get("cache-control")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(
        cache.contains("private") && cache.contains("no-store"),
        "expected private no-store, got {cache:?}"
    );
}

fn chunk(len: usize, seed: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut state = seed as u32;
    for _ in 0..len {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        out.push((state >> 24) as u8);
    }
    out
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

struct StoreFixture {
    _dir: tempfile::TempDir,
    config: PathBuf,
    generation: String,
    store: TransferStore,
}

fn store_fixture() -> StoreFixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let generation = "gen-transfer-0001".to_string();
    fs::create_dir_all(config.join("generations").join(&generation)).expect("generation dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o700)).expect("private config");
    }
    let store = TransferStore::new(&config, &generation).expect("transfer store");
    StoreFixture {
        _dir: dir,
        config,
        generation,
        store,
    }
}

fn begin_import(store: &TransferStore, size: u64) -> TransferView {
    store.begin_import(7, AUDIENCE_A, 3, 5, size).expect("begin import")
}

fn upload_temp_file(fixture: &StoreFixture, bytes: &[u8]) -> PathBuf {
    let path = fixture._dir.path().join(format!("upload-{}.part", bytes.len()));
    fs::write(&path, bytes).expect("upload temp fixture");
    path
}

#[test]
fn limit_export_and_import_store_preconditions_write_nothing() {
    assert_eq!(MAX_CHUNK_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_TRANSFER_BYTES, MAX_TOTAL_BYTES + 16 * 1024 * 1024);
    assert_eq!(TRANSFER_TTL, Duration::from_secs(30 * 60));

    let fixture = store_fixture();
    let root = fixture.config.join("transfers");

    assert!(
        fixture.store.begin_export(7, AUDIENCE_A, 3, 5, false).is_err(),
        "export requires a checked owner password"
    );
    assert!(!root.exists(), "unconfirmed export writes nothing");

    assert!(fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 0).is_err());
    assert!(
        fixture
            .store
            .begin_import(7, AUDIENCE_A, 3, 5, MAX_TRANSFER_BYTES + 1)
            .is_err()
    );
    assert!(!root.exists(), "invalid sizes write nothing");

    let view = fixture
        .store
        .begin_import(7, AUDIENCE_A, 3, 5, 1024)
        .expect("valid import");
    assert_eq!(view.kind, TransferKind::Import);
    assert_eq!(view.state, TransferState::Uploading);
    assert_eq!(view.offset, 0);
    assert_eq!(view.size, 1024);
    assert_eq!(view.revision, 5);
    assert_eq!(view.error, None);

    let slot = root.join(&view.id);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&slot).unwrap().permissions().mode() & 0o777, 0o700);
        for name in ["transfer.json", "upload.part"] {
            assert_eq!(
                fs::metadata(slot.join(name)).unwrap().permissions().mode() & 0o777,
                0o600,
                "{name} is private"
            );
        }
    }
    let metadata = fs::read_to_string(slot.join("transfer.json")).expect("metadata");
    assert!(!metadata.contains("password"), "no password material in metadata");
    assert!(!metadata.contains(PASSWORD));

    assert!(
        fixture.store.begin_import(8, AUDIENCE_A, 3, 5, 1).is_err(),
        "only one active slot per installation"
    );
    assert!(
        fixture.store.begin_import(7, AUDIENCE_B, 3, 5, 1).is_err(),
        "another active login's slot stays a foreign binding"
    );
    assert!(
        fixture.store.begin_export(7, AUDIENCE_A, 3, 5, true).is_err(),
        "ready/preparing slot blocks another begin"
    );

    // Cancellation during upload keeps the bytes until cleanup owns them.
    let cancelled = fixture.store.request_cancel(&view.id).expect("cancel upload");
    assert_eq!(cancelled.state, TransferState::Cancelled);
    assert!(slot.join("upload.part").is_file());
    assert!(slot.join("transfer.json").is_file());

    // Helper-claimed states are deferred, never destructive.
    let export = fixture
        .store
        .begin_export(7, AUDIENCE_A, 3, 5, true)
        .expect("export begins preparing");
    assert_eq!(export.kind, TransferKind::Export);
    assert_eq!(export.state, TransferState::Preparing);
    let export_slot = root.join(&export.id);
    let deferred = fixture.store.request_cancel(&export.id).expect("defer export cancel");
    assert_eq!(deferred.state, TransferState::Preparing);
    assert!(export_slot.join("transfer.json").is_file());
    assert!(
        fixture.store.remove_ready(&export.id).is_err(),
        "helper-claimed export cannot be deleted"
    );
    assert!(export_slot.join("transfer.json").is_file());
    let export_metadata = fs::read_to_string(export_slot.join("transfer.json")).expect("export metadata");
    assert!(!export_metadata.contains("password"));
    assert!(!export_metadata.contains(PASSWORD));
}

#[test]
fn transfer_recovery_never_resurrects_bytes() {
    let fixture = store_fixture();
    let size = 20 * 1024 * 1024u64;
    let view = begin_import(&fixture.store, size);
    let slot = fixture.config.join("transfers").join(&view.id);

    let first = chunk(8 * 1024 * 1024, 1);
    let second = chunk(8 * 1024 * 1024, 2);
    let final_chunk = chunk(4 * 1024 * 1024, 3);

    let after_first = fixture.store.append(&view.id, 0, &first).expect("first chunk");
    assert_eq!(after_first.offset, 8 * 1024 * 1024);
    assert_eq!(after_first.state, TransferState::Uploading);

    let second_path = upload_temp_file(&fixture, &second);
    // Simulated request restart: a fresh store instance sees the same slot.
    let store = TransferStore::new(&fixture.config, &fixture.generation).expect("restarted store");
    let after_second = store
        .append(&view.id, 8 * 1024 * 1024, &second_path)
        .expect("second chunk from uploaded temp path");
    assert_eq!(after_second.offset, 16 * 1024 * 1024);
    assert_eq!(after_second.state, TransferState::Uploading);

    // Simulate an uncommitted tail beyond the durable offset.
    {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(slot.join("upload.part"))
            .expect("open upload.part");
        file.write_all(&[0xEE; 4096]).expect("uncommitted tail");
        file.sync_all().expect("sync tail");
    }
    assert_eq!(
        fs::metadata(slot.join("upload.part")).unwrap().len(),
        16 * 1024 * 1024 + 4096
    );

    // Duplicate, out-of-order, oversized final and short final chunks never move state.
    assert!(store.append(&view.id, 0, &first).is_err(), "duplicate offset");
    assert!(
        store.append(&view.id, 8 * 1024 * 1024, &final_chunk).is_err(),
        "out of order"
    );
    assert!(
        store
            .append(&view.id, 16 * 1024 * 1024, chunk(5 * 1024 * 1024, 4))
            .is_err(),
        "oversized final chunk"
    );
    assert!(
        store
            .append(&view.id, 16 * 1024 * 1024, chunk(4 * 1024 * 1024 - 1, 4))
            .is_err(),
        "final chunk must match remainder"
    );
    let unchanged = store.view(&view.id).expect("view unchanged");
    assert_eq!(unchanged.offset, 16 * 1024 * 1024);
    assert_eq!(unchanged.state, TransferState::Uploading);
    assert_eq!(
        fs::metadata(slot.join("upload.part")).unwrap().len(),
        16 * 1024 * 1024 + 4096,
        "failed appends do not rewrite upload.part"
    );

    let recovered = store.recover_tail(&view.id).expect("recover tail");
    assert_eq!(recovered.offset, 16 * 1024 * 1024);
    assert_eq!(
        fs::metadata(slot.join("upload.part")).unwrap().len(),
        16 * 1024 * 1024,
        "uncommitted tail truncated to persisted offset"
    );

    let completed = store
        .append(&view.id, 16 * 1024 * 1024, &final_chunk)
        .expect("final chunk");
    assert_eq!(completed.state, TransferState::Inspecting);
    assert_eq!(completed.offset, size);
    assert_eq!(completed.size, size);
    assert!(!slot.join("upload.part").exists());
    assert!(slot.join("upload.zip").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(slot.join("upload.zip")).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let mut expected = Vec::with_capacity(size as usize);
    expected.extend_from_slice(&first);
    expected.extend_from_slice(&second);
    expected.extend_from_slice(&final_chunk);
    let written = fs::read(slot.join("upload.zip")).expect("completed upload");
    assert_eq!(written.len(), size as usize);
    assert_eq!(digest(&written), digest(&expected), "exact archive digest");

    // Shorter-than-persisted upload.part is rejected on recovery and failed cleanly.
    let fixture = store_fixture();
    let view = begin_import(&fixture.store, 12 * 1024 * 1024);
    let slot = fixture.config.join("transfers").join(&view.id);
    fixture
        .store
        .append(&view.id, 0, chunk(8 * 1024 * 1024, 5))
        .expect("first chunk");
    fs::OpenOptions::new()
        .write(true)
        .open(slot.join("upload.part"))
        .expect("open upload.part")
        .set_len(8 * 1024 * 1024 - 1)
        .expect("truncate below persisted offset");
    assert!(fixture.store.recover_tail(&view.id).is_err());
    assert_eq!(
        fs::metadata(slot.join("upload.part")).unwrap().len(),
        8 * 1024 * 1024 - 1
    );
    let failed = fixture.store.view(&view.id).expect("failed view retained");
    assert_eq!(failed.state, TransferState::Failed);
    assert!(failed.error.is_some());

    // Failed slots are swept before a new begin reserves the active slot.
    let next = begin_import(&fixture.store, 1);
    assert_ne!(next.id, view.id);
    assert!(!slot.exists());

    // Disk write failure leaves the prior durable offset and truncates the file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = store_fixture();
        let view = begin_import(&fixture.store, 12 * 1024 * 1024);
        let slot = fixture.config.join("transfers").join(&view.id);
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o500)).expect("read-only slot");
        let result = fixture.store.append(&view.id, 0, chunk(8 * 1024 * 1024, 6));
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o700)).expect("restore slot perms");
        assert!(result.is_err(), "metadata commit failure is reported");
        let view_after = fixture.store.view(&view.id).expect("view after failure");
        assert_eq!(view_after.offset, 0);
        assert_eq!(view_after.state, TransferState::Uploading);
        assert_eq!(fs::metadata(slot.join("upload.part")).unwrap().len(), 0);
    }
}

#[test]
fn transfer_store_bindings_generation_expiry_and_permissions() {
    let fixture = store_fixture();
    let view = fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 1024).expect("begin");
    let id = view.id.clone();

    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));

    // Current only reveals the owner/audience slot.
    assert_eq!(
        fixture.store.current(7, AUDIENCE_A).unwrap().map(|view| view.id),
        Some(id.clone())
    );
    assert!(fixture.store.current(8, AUDIENCE_A).unwrap().is_none(), "foreign owner");
    assert!(
        fixture.store.current(7, AUDIENCE_B).unwrap().is_none(),
        "wrong audience"
    );

    // Full caller binding checks.
    assert!(fixture.store.view_for(&id, 7, AUDIENCE_A, 3, 5).is_ok());
    assert!(
        fixture.store.view_for(&id, 8, AUDIENCE_A, 3, 5).is_err(),
        "foreign owner"
    );
    assert!(
        fixture.store.view_for(&id, 7, AUDIENCE_B, 3, 5).is_err(),
        "wrong audience"
    );
    assert!(fixture.store.view_for(&id, 7, AUDIENCE_A, 4, 5).is_err(), "wrong epoch");
    assert_eq!(
        fixture
            .store
            .view_for(&id, 7, AUDIENCE_A, 3, 6)
            .expect("status view ignores settings revision")
            .revision,
        5
    );
    assert!(
        matches!(
            fixture.store.append_for(&id, 0, [1u8; 1], 7, AUDIENCE_A, 3, 6),
            Err(TransferError::RevisionConflict)
        ),
        "append stays bound to the exact settings revision"
    );
    assert!(fixture.store.append_for(&id, 0, [1u8; 1], 8, AUDIENCE_A, 3, 5).is_err());
    assert_eq!(fixture.store.view(&id).unwrap().offset, 0);

    // Missing and malformed slot IDs never traverse the filesystem.
    let root = fixture.config.join("transfers");
    let missing = "f".repeat(32);
    assert!(fixture.store.view(&missing).is_err());
    assert!(fixture.store.request_cancel(&missing).is_err());
    assert!(fixture.store.remove_ready(&missing).is_err());
    for bad in [
        "",
        "abc",
        "../escape",
        &id.to_uppercase(),
        &format!("{id}0"),
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
    ] {
        assert!(fixture.store.view(bad).is_err(), "invalid id {bad:?}");
    }
    assert!(!fixture.config.join("escape").exists());

    // Deleting the bound generation stops new work in that generation.
    fs::remove_dir_all(fixture.config.join("generations").join(&fixture.generation)).unwrap();
    assert!(TransferStore::new(&fixture.config, &fixture.generation).is_err());
    assert!(
        fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 1).is_err(),
        "deleted generation cannot begin work"
    );
    // Existing config-level slot remains addressable across generation replacement.
    assert!(fixture.store.view(&id).is_ok());
    fs::create_dir_all(fixture.config.join("generations").join("gen-next-0002")).unwrap();
    let next_store = TransferStore::new(&fixture.config, "gen-next-0002").expect("next generation store");
    assert!(next_store.view(&id).is_ok());
    assert!(next_store.current(7, AUDIENCE_A).unwrap().is_some());

    // Crossing 30 minutes expires the inactive upload and frees the active slot.
    let later = SystemTime::now() + TRANSFER_TTL + Duration::from_secs(2);
    next_store.sweep_expired(later).expect("sweep expired");
    assert!(next_store.view(&id).is_err());
    assert!(!root.join(&id).exists());
    assert!(next_store.begin_import(7, AUDIENCE_A, 3, 5, 1).is_ok());

    // Symlinks and non-regular entries are refused and never followed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let fixture = store_fixture();
        let outside = fixture._dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("keep.txt");
        fs::write(&sentinel, b"keep").unwrap();

        // Root symlink.
        fs::create_dir_all(fixture.config.join("transfers")).unwrap();
        symlink(&outside, fixture.config.join("transfers").join("linked-root-target")).unwrap();
        symlink(&outside, fixture.config.join("transfers-root-link")).unwrap();
        fs::remove_dir_all(fixture.config.join("transfers")).unwrap();
        symlink(&outside, fixture.config.join("transfers")).unwrap();
        assert!(fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 1).is_err());
        assert!(!outside.join("transfer.json").exists());
        fs::remove_file(fixture.config.join("transfers")).unwrap();

        // Slot directory, metadata and upload.part symlinks.
        let fixture = store_fixture();
        let valid = "1".repeat(32);
        fs::create_dir_all(fixture.config.join("transfers")).unwrap();
        symlink(&outside, fixture.config.join("transfers").join(&valid)).unwrap();
        assert!(fixture.store.view(&valid).is_err());
        assert!(!outside.join("transfer.json").exists());
        fs::remove_file(fixture.config.join("transfers").join(&valid)).unwrap();

        let view = begin_import(&fixture.store, 1024);
        let slot = fixture.config.join("transfers").join(&view.id);
        fs::remove_file(slot.join("upload.part")).unwrap();
        symlink(&sentinel, slot.join("upload.part")).unwrap();
        assert!(fixture.store.append(&view.id, 0, [1u8; 1]).is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
        fs::remove_file(slot.join("upload.part")).unwrap();

        // Unknown files are ignored by sweep.
        let unknown_root = fixture.config.join("transfers").join("unknown.txt");
        fs::write(&unknown_root, b"unknown").unwrap();
        let later = SystemTime::now() + TRANSFER_TTL + Duration::from_secs(2);
        fixture.store.sweep_expired(later).expect("sweep");
        assert_eq!(fs::read(&unknown_root).unwrap(), b"unknown");
        assert!(!slot.exists());

        // Unknown file inside an expired slot is preserved, never deleted.
        let fixture = store_fixture();
        let view = begin_import(&fixture.store, 1);
        let slot = fixture.config.join("transfers").join(&view.id);
        fs::write(slot.join("keep-me.txt"), b"user data").unwrap();
        let later = SystemTime::now() + TRANSFER_TTL + Duration::from_secs(2);
        fixture.store.sweep_expired(later).expect("sweep");
        assert_eq!(fs::read(slot.join("keep-me.txt")).unwrap(), b"user data");
        assert!(slot.exists());
    }
}

#[test]
fn cleanup_refuses_missing_or_foreign_binding() {
    let fixture = store_fixture();
    let missing = "a".repeat(32);
    assert!(fixture.store.remove_ready(&missing).is_err());
    assert!(fixture.store.view_for(&missing, 7, AUDIENCE_A, 3, 5).is_err());

    let view = begin_import(&fixture.store, 4 * 1024 * 1024);
    let slot = fixture.config.join("transfers").join(&view.id);

    // A helper/unfinished slot cannot be removed, even with the right binding.
    assert!(fixture.store.remove_ready(&view.id).is_err());
    assert!(fixture.store.remove_ready_for(&view.id, 7, AUDIENCE_A, 3, 5).is_err());
    assert!(slot.join("transfer.json").is_file());
    assert!(slot.join("upload.part").is_file());

    // Foreign owner/audience/epoch/revision cleanup never removes the slot.
    assert!(fixture.store.remove_ready_for(&view.id, 8, AUDIENCE_A, 3, 5).is_err());
    assert!(fixture.store.remove_ready_for(&view.id, 7, AUDIENCE_B, 3, 5).is_err());
    assert!(fixture.store.remove_ready_for(&view.id, 7, AUDIENCE_A, 4, 5).is_err());
    assert!(fixture.store.remove_ready_for(&view.id, 7, AUDIENCE_A, 3, 6).is_err());
    assert!(slot.join("transfer.json").is_file());

    // A cancelled terminal slot is removed only by matching cleanup ownership.
    let cancelled = fixture.store.request_cancel(&view.id).expect("cancel");
    assert_eq!(cancelled.state, TransferState::Cancelled);
    assert!(slot.exists());
    assert!(fixture.store.remove_ready_for(&view.id, 8, AUDIENCE_A, 3, 5).is_err());
    assert!(slot.exists());
    fixture
        .store
        .remove_ready_for(&view.id, 7, AUDIENCE_A, 3, 5)
        .expect("matching cleanup removes cancelled slot");
    assert!(!slot.exists());
    assert!(fixture.store.remove_ready(&view.id).is_err());

    // Inspecting is helper-claimed: cancel is deferred and cleanup refuses it.
    let fixture = store_fixture();
    let view = begin_import(&fixture.store, 1);
    let slot = fixture.config.join("transfers").join(&view.id);
    let final_view = fixture.store.append(&view.id, 0, [9u8]).expect("final chunk");
    assert_eq!(final_view.state, TransferState::Inspecting);
    let deferred = fixture.store.request_cancel(&view.id).expect("deferred cancel");
    assert_eq!(deferred.state, TransferState::Inspecting);
    assert!(slot.join("upload.zip").is_file());
    assert!(fixture.store.remove_ready(&view.id).is_err());
    assert!(slot.join("upload.zip").is_file());
}

#[cfg(unix)]
#[laravel::test(app = server_app)]
async fn transfer_http_maps_storage_failure_to_503(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app).await;
    let config = dir_of();
    let outside = config.join("outside-transfers");
    fs::create_dir_all(&outside)?;
    std::os::unix::fs::symlink(&outside, config.join("transfers"))?;

    let response = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    response.assert_status(503);
    assert_private(&response);
    assert!(!response.text().contains(&config.to_string_lossy().into_owned()));
    assert!(fs::read_dir(&outside)?.next().is_none());
    Ok(())
}

#[test]
fn management_binding_ignores_revision_and_stale_slots_sweep_on_begin() {
    let fixture = store_fixture();
    let upload = fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 1024).expect("begin");
    let slot = fixture.config.join("transfers").join(&upload.id);
    let shown = fixture
        .store
        .view_for(&upload.id, 7, AUDIENCE_A, 3, 6)
        .expect("status view ignores settings revision");
    assert_eq!(shown.revision, 5);
    assert!(matches!(
        fixture
            .store
            .append_for(&upload.id, 0, chunk(1024, 51), 7, AUDIENCE_A, 3, 6),
        Err(TransferError::RevisionConflict)
    ));
    assert_eq!(fixture.store.view(&upload.id).unwrap().offset, 0);
    let cancelled = fixture
        .store
        .request_cancel_for(&upload.id, 7, AUDIENCE_A, 3, 6)
        .expect("cancel ignores settings revision");
    assert_eq!(cancelled.state, TransferState::Cancelled);
    fixture
        .store
        .remove_ready_for(&upload.id, 7, AUDIENCE_A, 3, 6)
        .expect("delete ignores settings revision");
    assert!(!slot.exists());

    // Same-owner stale epoch or revision Uploading/Ready slots are reclaimed
    // when the owner begins a fresh transfer.
    for (epoch, revision) in [(4, 5), (3, 6)] {
        let fixture = store_fixture();
        let stale = fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 16).unwrap();
        let stale_slot = fixture.config.join("transfers").join(&stale.id);
        let next = fixture
            .store
            .begin_import(7, AUDIENCE_A, epoch, revision, 16)
            .expect("stale upload swept on begin");
        assert_ne!(next.id, stale.id, "{epoch}/{revision}");
        assert!(!stale_slot.exists(), "{epoch}/{revision}");
    }
    let fixture = store_fixture();
    let ready = fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 1).unwrap();
    let ready = fixture.store.append(&ready.id, 0, [9u8]).unwrap();
    assert_eq!(ready.state, TransferState::Inspecting);
    fixture.store.complete_import(&ready.id).unwrap();
    let ready_slot = fixture.config.join("transfers").join(&ready.id);
    let next = fixture
        .store
        .begin_import(7, AUDIENCE_A, 3, 6, 16)
        .expect("stale Ready swept on begin");
    assert_ne!(next.id, ready.id);
    assert!(!ready_slot.exists());

    // Helper-owned Preparing and foreign-owner active slots stay intact.
    let fixture = store_fixture();
    let helper = fixture.store.begin_export(7, AUDIENCE_A, 3, 5, true).unwrap();
    let helper_slot = fixture.config.join("transfers").join(&helper.id);
    assert!(matches!(
        fixture.store.begin_import(7, AUDIENCE_A, 3, 6, 16),
        Err(TransferError::Active)
    ));
    assert!(helper_slot.exists(), "helper-owned slot preserved");

    let fixture = store_fixture();
    let foreign = fixture.store.begin_import(99, AUDIENCE_A, 3, 5, 16).unwrap();
    let foreign_slot = fixture.config.join("transfers").join(&foreign.id);
    assert!(matches!(
        fixture.store.begin_import(7, AUDIENCE_A, 3, 6, 16),
        Err(TransferError::Active)
    ));
    assert!(foreign_slot.exists(), "foreign binding preserved");

    let fixture = store_fixture();
    let other_login = fixture.store.begin_import(7, AUDIENCE_B, 3, 5, 16).unwrap();
    let other_slot = fixture.config.join("transfers").join(&other_login.id);
    assert!(matches!(
        fixture.store.begin_import(7, AUDIENCE_A, 3, 5, 16),
        Err(TransferError::Active)
    ));
    assert!(other_slot.exists(), "concurrent login's upload stays intact");
}

#[laravel::test(app = server_app)]
async fn settings_revision_change_during_upload_and_ready_allows_cancel_and_reselect(
    app: Application,
) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app).await;
    let config = dir_of();
    let revision = Settings::load(&config)?.revision;
    let created = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    created.assert_status(202);
    let upload_id = json_body(&created)["id"].as_str().unwrap().to_owned();
    let upload_slot = config.join("transfers").join(&upload_id);

    let changed = authed(&app, "PATCH", "/admin/settings/general", &session)
        .json(json!({ "revision": revision, "contact_name": "Changed During Upload" }))
        .await;
    changed.assert_redirect_to("/admin/settings");
    let revision_upload = Settings::load(&config)?.revision;
    assert!(revision_upload > revision);

    let current = authed(&app, "GET", "/admin/workspace-transfers/current", &session).await;
    current.assert_ok();
    assert_eq!(json_body(&current)["id"], upload_id.as_str());
    let shown = authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{upload_id}"),
        &session,
    )
    .await;
    shown.assert_ok();
    assert_eq!(json_body(&shown)["state"], "uploading");
    let chunk_path = format!("/admin/workspace-transfers/{upload_id}/chunks");
    authed(&app, "POST", &chunk_path, &session)
        .form([("offset", "0")])
        .attach("chunk", Attachment::from_data(chunk(1024, 52), "chunk.bin"))
        .await
        .assert_status(409);
    assert_eq!(
        json_body(
            &authed(
                &app,
                "GET",
                &format!("/admin/workspace-transfers/{upload_id}"),
                &session
            )
            .await
        )["offset"],
        0
    );
    authed(
        &app,
        "DELETE",
        &format!("/admin/workspace-transfers/{upload_id}"),
        &session,
    )
    .await
    .assert_no_content();
    authed(
        &app,
        "DELETE",
        &format!("/admin/workspace-transfers/{upload_id}"),
        &session,
    )
    .await
    .assert_no_content();
    assert!(!upload_slot.exists());

    let fresh = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    fresh.assert_status(202);
    let ready_id = json_body(&fresh)["id"].as_str().unwrap().to_owned();
    let ready_slot = config.join("transfers").join(&ready_id);
    authed(
        &app,
        "POST",
        &format!("/admin/workspace-transfers/{ready_id}/chunks"),
        &session,
    )
    .form([("offset", "0")])
    .attach("chunk", Attachment::from_data(chunk(1024, 53), "chunk.bin"))
    .await
    .assert_status(202);
    let store = TransferStore::new(&config, GENERATION)?;
    assert_eq!(store.complete_import(&ready_id)?.state, TransferState::Ready);

    let changed_ready = authed(&app, "PATCH", "/admin/settings/general", &session)
        .json(json!({ "revision": revision_upload, "contact_name": "Changed During Ready" }))
        .await;
    changed_ready.assert_redirect_to("/admin/settings");
    let revision_ready = Settings::load(&config)?.revision;
    assert!(revision_ready > revision_upload);

    let ready_current = authed(&app, "GET", "/admin/workspace-transfers/current", &session).await;
    ready_current.assert_ok();
    assert_eq!(json_body(&ready_current)["state"], "ready");
    authed(&app, "GET", &format!("/admin/workspace-transfers/{ready_id}"), &session)
        .await
        .assert_ok();
    authed(
        &app,
        "DELETE",
        &format!("/admin/workspace-transfers/{ready_id}"),
        &session,
    )
    .await
    .assert_no_content();
    assert!(!ready_slot.exists());
    let reselect = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 16 }))
        .await;
    reselect.assert_status(202);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn logout_and_epoch_rotation_sweep_stale_upload_on_begin(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let config = dir_of();
    let first = login(&app).await;
    let created = authed(&app, "POST", "/admin/workspace-transfers", &first)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    created.assert_status(202);
    let first_id = json_body(&created)["id"].as_str().unwrap().to_owned();
    let first_slot = config.join("transfers").join(&first_id);
    let logout = ingress(app.post("/admin/logout"))
        .header("origin", ORIGIN)
        .with_cookies_from(&first)
        .await;
    logout.assert_redirect_to("/admin/login");
    let second = login(&app).await;
    let after_logout = authed(&app, "POST", "/admin/workspace-transfers", &second)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    after_logout.assert_status(202);
    let second_id = json_body(&after_logout)["id"].as_str().unwrap().to_owned();
    assert_ne!(first_id, second_id);
    assert!(!first_slot.exists(), "logged-out session upload swept on new begin");
    let second_slot = config.join("transfers").join(&second_id);
    assert!(second_slot.is_dir());

    db::query!("UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1")
        .update()
        .await?;
    let third = login(&app).await;
    let after_epoch = authed(&app, "POST", "/admin/workspace-transfers", &third)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    after_epoch.assert_status(202);
    let third_id = json_body(&after_epoch)["id"].as_str().unwrap().to_owned();
    assert_ne!(second_id, third_id);
    assert!(!second_slot.exists(), "old-epoch upload swept on new begin");
    assert!(config.join("transfers").join(&third_id).is_dir());
    Ok(())
}

#[laravel::test(app = server_app)]
async fn transfer_http_cancel_after_partial_upload_keeps_then_removes_slot(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app).await;
    let config = dir_of();
    let created = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 12 * 1024 * 1024 }))
        .await;
    created.assert_status(202);
    let id = json_body(&created)["id"].as_str().unwrap().to_owned();
    let chunk_path = format!("/admin/workspace-transfers/{id}/chunks");
    authed(&app, "POST", &chunk_path, &session)
        .form([("offset", "0")])
        .attach("chunk", Attachment::from_data(chunk(8 * 1024 * 1024, 21), "chunk.bin"))
        .await
        .assert_status(200);

    let cancelled = authed(&app, "DELETE", &format!("/admin/workspace-transfers/{id}"), &session).await;
    cancelled.assert_no_content();
    assert_private(&cancelled);
    let kept = authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &session).await;
    kept.assert_ok();
    let kept_body = json_body(&kept);
    assert_eq!(kept_body["state"], "cancelled");
    assert_eq!(kept_body["offset"], 8 * 1024 * 1024);
    let slot = config.join("transfers").join(&id);
    assert_eq!(
        fs::metadata(slot.join("upload.part")).expect("kept upload part").len(),
        8 * 1024 * 1024
    );

    let removed = authed(&app, "DELETE", &format!("/admin/workspace-transfers/{id}"), &session).await;
    removed.assert_no_content();
    authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &session)
        .await
        .assert_status(404);
    authed(&app, "GET", "/admin/workspace-transfers/current", &session)
        .await
        .assert_status(404);
    authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await
        .assert_status(202);
    Ok(())
}

fn minimal_archive_with(
    version: u32,
    mutate_manifest: impl FnOnce(&mut Value),
    docs: &[(&str, &[u8])],
    extra_member: Option<(&str, &[u8])>,
) -> Vec<u8> {
    let records = serde_json::to_vec(&json!({
        "contact": { "name": null, "email": null, "phone": null, "onboarding_step": "complete" },
        "preferences": null,
        "profiles": [],
        "cover_letters": [],
        "pipelines": [],
        "scans": [],
        "scan_runs": [],
        "sources": [],
        "source_settings": [],
        "assistant_messages": [],
        "apply_runs": [],
        "knowledge": {
            "topics": [],
            "aliases": [],
            "relations": [],
            "extractions": [],
            "links": [],
            "chapters": [],
            "categories": [{ "id": 7, "name": "Other", "source_label": null }],
            "fallback_category_id": 7
        }
    }))
    .expect("records json");
    let mut manifest_members = Vec::new();
    let mut entries: Vec<(String, Vec<u8>)> = vec![("records.json".to_string(), records.clone())];
    manifest_members.push(json!({
        "name": "records.json",
        "sha256": digest(&records),
        "bytes": records.len(),
    }));
    let mut uncompressed = records.len() as u64;
    for (name, bytes) in docs {
        let member = format!("files/documents/{name}");
        uncompressed += bytes.len() as u64;
        manifest_members.push(json!({
            "name": member,
            "sha256": digest(bytes),
            "bytes": bytes.len(),
        }));
        entries.push((member, bytes.to_vec()));
    }
    let mut manifest = json!({
        "format": "cv.workspace",
        "version": version,
        "app_version": "0.1.17",
        "created_at": "2026-01-01 00:00:00",
        "counts": {
            "profiles": 0,
            "cover_letters": 0,
            "pipelines": 0,
            "scans": 0,
            "scan_runs": 0,
            "sources": 0,
            "source_settings": 0,
            "assistant_messages": 0,
            "apply_runs": 0,
            "documents": docs.len(),
            "knowledge": {
                "topics": 0, "aliases": 0, "relations": 0, "extractions": 0,
                "links": 0, "chapters": 0, "categories": 1
            },
        },
        "uncompressed_size": uncompressed,
        "members": manifest_members,
    });
    mutate_manifest(&mut manifest);
    let manifest_bytes = serde_json::to_vec(&manifest).expect("manifest json");
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", options).expect("manifest entry");
        zip.write_all(&manifest_bytes).expect("manifest bytes");
        for (name, bytes) in &entries {
            zip.start_file(name.as_str(), options).expect("entry");
            zip.write_all(bytes).expect("entry bytes");
        }
        if let Some((name, bytes)) = extra_member {
            zip.start_file(name, options).expect("extra entry");
            zip.write_all(bytes).expect("extra bytes");
        }
        zip.finish().expect("finish zip");
    }
    cursor.into_inner()
}

fn minimal_archive() -> Vec<u8> {
    minimal_archive_with(3, |_| {}, &[], None)
}

fn inspect_child(fixture: &StoreFixture, source: &Path, result: &Path) -> bool {
    let runtime = assets::prepare(&fixture._dir.path().join("runtime-data")).expect("runtime");
    let secrets = InstallationSecrets::generate().expect("secrets");
    let config = ChildConfig {
        executable: PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
        runtime,
        config_file: fixture._dir.path().join("inspect-child.json"),
        overrides: vec![
            ("APP_KEY".to_string(), secrets.app_key),
            ("DATABASE_URL".to_string(), "sqlite::memory:".to_string()),
            (
                "STANDALONE_CONFIG_DIR".to_string(),
                fixture.config.to_string_lossy().into_owned(),
            ),
        ],
    };
    let source = source.to_string_lossy().into_owned();
    let result = result.to_string_lossy().into_owned();
    let mut child = app::standalone::child::run(
        "workspace:inspect",
        &["--source", &source, "--result", &result],
        &config,
    )
    .expect("spawn inspect child");
    child.wait().expect("inspect child exits").success()
}

fn upload_archive(store: &TransferStore, bytes: &[u8]) -> TransferView {
    let view = store
        .begin_import(7, AUDIENCE_A, 3, 5, bytes.len() as u64)
        .expect("begin import");
    store.append(&view.id, 0, bytes).expect("upload archive")
}

#[test]
fn inspect_rejects_tampered_archive_before_preview_ready() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("corrupt zip", b"not a zip archive".to_vec()),
        (
            "oversized member",
            minimal_archive_with(
                3,
                |manifest| {
                    manifest["uncompressed_size"] = json!(MAX_TOTAL_BYTES + 1);
                    manifest["members"][0]["bytes"] = json!(MAX_TOTAL_BYTES + 1);
                },
                &[],
                None,
            ),
        ),
        (
            "traversal",
            minimal_archive_with(3, |_| {}, &[], Some(("../escape.txt", b"escape"))),
        ),
        (
            "wrong checksum",
            minimal_archive_with(
                3,
                |manifest| {
                    manifest["members"][0]["sha256"] = json!("0".repeat(64));
                },
                &[],
                None,
            ),
        ),
        ("wrong format version", minimal_archive_with(4, |_| {}, &[], None)),
    ];
    for (label, bytes) in cases {
        let fixture = store_fixture();
        let view = upload_archive(&fixture.store, &bytes);
        assert_eq!(view.state, TransferState::Inspecting, "{label}");
        let slot = fixture.config.join("transfers").join(&view.id);
        let source = slot.join("upload.zip");
        let result = slot.join("preview.json");
        assert!(!inspect_child(&fixture, &source, &result), "{label}: helper rejects");
        assert!(!result.exists(), "{label}: no advisory preview written");
        assert_eq!(
            fixture.store.view(&view.id).expect("view").state,
            TransferState::Inspecting,
            "{label}: preview never becomes ready"
        );
        let generation_dir = fixture.config.join("generations").join(&fixture.generation);
        assert!(
            restore::load_pending(&generation_dir).expect("load pending").is_none(),
            "{label}: no pending preview stored"
        );
        assert!(
            restore::prepare_pending(&generation_dir, &source, 7, 5).is_err(),
            "{label}"
        );
        assert!(
            restore::load_pending(&generation_dir)
                .expect("load pending after failure")
                .is_none(),
            "{label}: failed preparation stores nothing"
        );
    }

    // Missing transfer settings revision/binding is refused by the store and
    // never produces pending preview state.
    let fixture = store_fixture();
    let bytes = minimal_archive();
    let view = upload_archive(&fixture.store, &bytes);
    let slot = fixture.config.join("transfers").join(&view.id);
    let metadata_path = slot.join("transfer.json");
    let mut metadata: Value = serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    metadata.as_object_mut().unwrap().remove("revision");
    fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    assert!(fixture.store.view(&view.id).is_err(), "missing config revision corrupt");
    assert!(fixture.store.pending_job().expect("pending scan").is_none());

    // Bounded result schema/fixed paths/digest: malformed output is refused
    // even when the slot is private.
    let fixture = store_fixture();
    let slot = fixture.config.join("transfers").join("c".repeat(32));
    fs::create_dir_all(&slot).unwrap();
    let source = slot.join("upload.zip");
    let result_path = slot.join("preview.json");
    fs::write(&source, &bytes).unwrap();
    for bad in [
        "not json",
        &serde_json::to_string(&json!({
            "schema": 1, "source": source, "output": result_path, "digest": "not-a-digest",
            "archive_version": 3, "summary": {"profiles":0,"pipelines":0,"documents":0,"bytes":1},
            "warnings": [], "created_at": "2026-01-01 00:00:00", "uncompressed_size": 0,
        }))
        .unwrap(),
        &serde_json::to_string(&json!({
            "schema": 1, "source": source, "output": result_path, "digest": digest(&bytes),
            "archive_version": 3, "summary": {"profiles":0,"pipelines":0,"documents":0,"bytes":1},
            "warnings": [], "created_at": "2026-01-01 00:00:00", "uncompressed_size": 0,
            "extra": true,
        }))
        .unwrap(),
    ] {
        fs::write(&result_path, bad).unwrap();
        assert!(InspectionResult::load(&result_path, &source, &result_path).is_err());
    }
    // Wrong fixed path is rejected even with a well-formed schema.
    let preview = restore::inspect(&source).expect("valid minimal archive");
    let wrong = InspectionResult::from_preview(
        PathBuf::from("/foreign/upload.zip"),
        result_path.clone(),
        preview.clone(),
    );
    wrong.write(&result_path).unwrap();
    assert!(InspectionResult::load(&result_path, &source, &result_path).is_err());
    // Secret content in the archive never leaks into advisory/pending JSON.
    let canary = "archive-secret-canary-7f3a";
    let archive = minimal_archive_with(3, |_| {}, &[("note.txt", canary.as_bytes())], None);
    let fixture = store_fixture();
    let view = upload_archive(&fixture.store, &archive);
    let slot = fixture.config.join("transfers").join(&view.id);
    let source = slot.join("upload.zip");
    let result_path = slot.join("preview.json");
    assert!(inspect_child(&fixture, &source, &result_path));
    let result_text = fs::read_to_string(&result_path).unwrap();
    assert!(!result_text.contains(canary));
    let generation_dir = fixture.config.join("generations").join(&fixture.generation);
    let pending = restore::prepare_pending(&generation_dir, &source, 7, 5).expect("prepare preview");
    assert_eq!(pending.digest, restore::inspect(&source).unwrap().digest);
    let pending_text = fs::read_to_string(generation_dir.join("restore-preview.json")).unwrap();
    assert!(!pending_text.contains(canary));
}

#[test]
fn ready_export_download_handle_survives_expiry_race() {
    let fixture = store_fixture();
    let archive = minimal_archive();
    let view = fixture
        .store
        .begin_export(7, AUDIENCE_A, 3, 5, true)
        .expect("begin export");
    let slot = fixture.config.join("transfers").join(&view.id);
    fs::write(slot.join("export.zip.tmp"), &archive).unwrap();
    let ready = fixture.store.complete_export(&view.id).expect("complete export");
    assert_eq!(ready.state, TransferState::Ready);
    assert_eq!(ready.size, archive.len() as u64);
    let (mut handle, size) = fixture
        .store
        .open_ready_export_for_download(&view.id, 7, AUDIENCE_A, 3, 5)
        .expect("open ready export");
    assert_eq!(size, archive.len() as u64);
    let later = SystemTime::now() + TRANSFER_TTL + Duration::from_secs(5);
    fixture.store.sweep_expired(later).expect("expire slot");
    assert!(!slot.exists(), "slot expired and swept");
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut handle, &mut bytes).expect("open handle still reads");
    assert_eq!(bytes, archive);
}

#[laravel::test(app = server_app)]
async fn download_serves_ready_export_and_delete_removes_slot(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app).await;
    let second_login = login(&app).await;
    let config = dir_of();
    let created = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "export", "current_password": PASSWORD }))
        .await;
    created.assert_status(202);
    let id = json_body(&created)["id"].as_str().unwrap().to_owned();
    let archive = minimal_archive();
    let slot = config.join("transfers").join(&id);
    fs::write(slot.join("export.zip.tmp"), &archive)?;
    let store = TransferStore::new(&config, GENERATION).expect("store");
    assert_eq!(
        store.complete_export(&id).expect("complete export").state,
        TransferState::Ready
    );

    // Foreign sessions cannot see or download the slot.
    authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{id}/download"),
        &second_login,
    )
    .await
    .assert_status(404);

    let download = authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{id}/download"),
        &session,
    )
    .header("accept-encoding", "identity")
    .await;
    download.assert_ok();
    assert_private(&download);
    let disposition = download
        .headers()
        .get("content-disposition")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let expected_len = "cv-workspace-YYYY-MM-DD.zip".len() + "filename=\"\"".len();
    assert!(
        disposition.contains("attachment")
            && disposition.contains("cv-workspace-")
            && disposition.ends_with(".zip\"")
            && disposition.len() == "attachment; ".len() + expected_len,
        "unexpected disposition {disposition:?}"
    );
    assert_eq!(
        download.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    assert_eq!(download.bytes(), archive.as_slice());
    assert!(!download.text().contains(&config.to_string_lossy().into_owned()));

    // Ready retry works and does not clear the slot; DELETE removes it.
    let again = authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{id}/download"),
        &session,
    )
    .await;
    again.assert_ok();
    assert_eq!(again.bytes(), archive.as_slice());
    assert!(slot.join("export.zip").is_file());
    let mut changed = Settings::load(&config)?;
    changed.notifications = false;
    changed.write(&config, changed.revision)?;
    authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{id}/download"),
        &session,
    )
    .await
    .assert_status(409);
    authed(&app, "DELETE", &format!("/admin/workspace-transfers/{id}"), &session)
        .await
        .assert_no_content();
    authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{id}/download"),
        &session,
    )
    .await
    .assert_status(404);
    assert!(!slot.exists());
    Ok(())
}

#[laravel::test(app = server_app)]
async fn helper_failure_is_visible_without_paths(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app).await;
    let config = dir_of();
    let archive = minimal_archive();
    let created = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": archive.len() }))
        .await;
    created.assert_status(202);
    let id = json_body(&created)["id"].as_str().unwrap().to_owned();
    let chunk_path = format!("/admin/workspace-transfers/{id}/chunks");
    authed(&app, "POST", &chunk_path, &session)
        .form([("offset", "0")])
        .attach("chunk", Attachment::from_data(archive.clone(), "workspace.zip"))
        .await
        .assert_status(202);
    let store = TransferStore::new(&config, GENERATION).expect("store");
    let failed = store.fail_job(&id, "inspection_failed").expect("helper failure");
    assert_eq!(failed.state, TransferState::Failed);
    assert_eq!(failed.error.as_deref(), Some("inspection_failed"));
    let shown = authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &session).await;
    shown.assert_ok();
    assert_private(&shown);
    let body = json_body(&shown);
    assert_eq!(body["state"], "failed");
    assert_eq!(body["error"], "inspection_failed");
    let text = shown.text();
    for forbidden in [
        config.to_string_lossy().as_ref(),
        "transfers",
        "upload.zip",
        "upload.part",
        "preview.json",
        "restore-preview.json",
        PASSWORD,
    ] {
        assert!(!text.contains(forbidden), "failure response leaked {forbidden}: {text}");
    }
    authed(&app, "DELETE", &format!("/admin/workspace-transfers/{id}"), &session)
        .await
        .assert_no_content();
    assert!(!config.join("transfers").join(&id).exists());

    // Export helper failures use the same static, path-free error channel.
    let export = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "export", "current_password": PASSWORD }))
        .await;
    export.assert_status(202);
    let export_id = json_body(&export)["id"].as_str().unwrap().to_owned();
    store.fail_job(&export_id, "export_failed").expect("export failure");
    let shown = authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{export_id}"),
        &session,
    )
    .await;
    shown.assert_ok();
    assert_private(&shown);
    let body = json_body(&shown);
    assert_eq!(body["state"], "failed");
    assert_eq!(body["error"], "export_failed");
    assert!(!shown.text().contains(&config.to_string_lossy().into_owned()));
    Ok(())
}

#[test]
fn transfer_crash_after_final_rename_fails_without_resurrection() {
    for (label, size, pre_chunks) in [
        ("zero offset", 1024u64, Vec::<usize>::new()),
        ("nonzero offset", 12 * 1024 * 1024, vec![8 * 1024 * 1024]),
    ] {
        let fixture = store_fixture();
        let view = begin_import(&fixture.store, size);
        let slot = fixture.config.join("transfers").join(&view.id);
        let mut uploaded = Vec::new();
        let mut offset = 0u64;
        for (index, len) in pre_chunks.into_iter().enumerate() {
            let data = chunk(len, 30 + index as u8);
            offset += data.len() as u64;
            uploaded.extend_from_slice(&data);
            fixture
                .store
                .append(&view.id, offset - data.len() as u64, data)
                .expect("pre chunk");
        }
        let final_bytes = chunk((size - offset) as usize, 39);
        uploaded.extend_from_slice(&final_bytes);
        fs::write(slot.join("upload.part"), &uploaded).expect("write completed upload.part");
        // Simulate a crash after upload.part -> upload.zip rename but before
        // the metadata commit to Inspecting.
        fs::rename(slot.join("upload.part"), slot.join("upload.zip")).expect("rename crash state");
        assert!(!slot.join("upload.part").exists());
        assert_eq!(fs::read(slot.join("upload.zip")).unwrap(), uploaded, "{label}");

        let recover = fixture.store.recover_tail(&view.id);
        assert!(recover.is_err(), "{label}: recovery rejects crash state");
        let failed = fixture.store.view(&view.id).expect("failed view");
        assert_eq!(failed.state, TransferState::Failed, "{label}");
        assert!(failed.error.is_some(), "{label}");
        assert!(!slot.join("upload.part").exists(), "{label}: no resurrection");
        assert_eq!(fs::read(slot.join("upload.zip")).unwrap(), uploaded, "{label}");
        assert!(
            fixture.store.append(&view.id, failed.offset, [1u8; 1]).is_err(),
            "{label}: append rejects failed slot"
        );
        assert!(!slot.join("upload.part").exists(), "{label}: append no resurrection");
        assert_eq!(fs::read(slot.join("upload.zip")).unwrap(), uploaded, "{label}");

        fixture.store.remove_ready(&view.id).expect("cleanup failed slot");
        assert!(!slot.exists(), "{label}: cleanup removes slot");
        begin_import(&fixture.store, 1);
    }

    // Append alone also detects the crash state and marks Failed; the next
    // begin sweeps that failed slot rather than wedging.
    let fixture = store_fixture();
    let view = begin_import(&fixture.store, 1024);
    let slot = fixture.config.join("transfers").join(&view.id);
    let uploaded = chunk(1024, 44);
    fs::write(slot.join("upload.part"), &uploaded).unwrap();
    fs::rename(slot.join("upload.part"), slot.join("upload.zip")).unwrap();
    assert!(fixture.store.append(&view.id, 0, [2u8; 1]).is_err());
    let failed = fixture.store.view(&view.id).expect("failed");
    assert_eq!(failed.state, TransferState::Failed);
    assert!(!slot.join("upload.part").exists());
    assert_eq!(fs::read(slot.join("upload.zip")).unwrap(), uploaded);
    let next = begin_import(&fixture.store, 1);
    assert_ne!(next.id, view.id);
    assert!(!slot.exists(), "failed crash slot swept by next begin");

    // Direct cancellation of the corrupt upload state marks Failed (never
    // resurrects or needs two DELETE passes to become removable).
    let fixture = store_fixture();
    let view = begin_import(&fixture.store, 1024);
    let slot = fixture.config.join("transfers").join(&view.id);
    fs::write(slot.join("upload.part"), chunk(1024, 45)).unwrap();
    fs::rename(slot.join("upload.part"), slot.join("upload.zip")).unwrap();
    let cancelled = fixture.store.request_cancel(&view.id).expect("cancel corrupt upload");
    assert_eq!(cancelled.state, TransferState::Failed);
    assert!(!slot.join("upload.part").exists());
    fixture.store.remove_ready(&view.id).expect("one cleanup pass");
    assert!(!slot.exists());
}

#[test]
fn transfer_begin_prefers_active_conflict_and_sweeps_before_space_check() {
    let fixture = store_fixture();
    let active = begin_import(&fixture.store, 1024);
    let err = fixture
        .store
        .begin_import(7, AUDIENCE_A, 3, 5, MAX_TRANSFER_BYTES)
        .expect_err("active slot wins over size/space checks");
    assert!(matches!(err, TransferError::Active), "got {err:?}");
    assert!(fixture.config.join("transfers").join(&active.id).exists());

    // Expired stale slot is reclaimed before the space check for a large
    // valid request (whether or not the volume can satisfy it).
    let fixture = store_fixture();
    let stale = begin_import(&fixture.store, 1024);
    let stale_slot = fixture.config.join("transfers").join(&stale.id);
    let metadata_path = stale_slot.join("transfer.json");
    let mut metadata: Value = serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    metadata["updated_at"] = json!(0);
    fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    match fixture.store.begin_import(7, AUDIENCE_A, 3, 5, MAX_TRANSFER_BYTES) {
        Ok(view) => assert_ne!(view.id, stale.id),
        Err(TransferError::InsufficientSpace) => {}
        Err(other) => panic!("unexpected large begin error: {other:?}"),
    }
    assert!(!stale_slot.exists(), "stale expired slot reclaimed first");
}

#[test]
fn terminal_cleanup_removes_known_helper_temps_but_refuses_unknown_and_links() {
    let fixture = store_fixture();
    let ready = begin_import(&fixture.store, 1);
    let ready = fixture.store.append(&ready.id, 0, [1u8]).expect("upload");
    assert_eq!(ready.state, TransferState::Inspecting);
    fixture.store.complete_import(&ready.id).expect("ready");
    let slot = fixture.config.join("transfers").join(&ready.id);
    fs::write(slot.join(".preview.json.tmp-crash-1"), b"partial preview").unwrap();
    fs::write(slot.join(".cv-workspace-export-stamp-123.zip.tmp"), b"partial export").unwrap();
    fixture
        .store
        .remove_ready(&ready.id)
        .expect("helper temps in terminal slot cleaned");
    assert!(!slot.exists());

    let fixture = store_fixture();
    let ready = begin_import(&fixture.store, 1);
    let ready = fixture.store.append(&ready.id, 0, [2u8]).unwrap();
    fixture.store.complete_import(&ready.id).unwrap();
    let slot = fixture.config.join("transfers").join(&ready.id);
    fs::write(slot.join(".preview.json.tmp-crash-2"), b"partial").unwrap();
    fs::write(slot.join(".cv-workspace-export-other.zip.tmp"), b"partial").unwrap();
    let metadata_path = slot.join("transfer.json");
    let mut metadata: Value = serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    metadata["updated_at"] = json!(0);
    fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    fixture
        .store
        .sweep_expired(SystemTime::now() + TRANSFER_TTL + Duration::from_secs(2))
        .expect("sweep");
    assert!(!slot.exists(), "expired terminal slot with helper temps swept");

    let fixture = store_fixture();
    let ready = begin_import(&fixture.store, 1);
    let ready = fixture.store.append(&ready.id, 0, [3u8]).unwrap();
    fixture.store.complete_import(&ready.id).unwrap();
    let slot = fixture.config.join("transfers").join(&ready.id);
    fs::write(slot.join("keep.bin"), b"keep").unwrap();
    assert!(matches!(
        fixture.store.remove_ready(&ready.id),
        Err(TransferError::Unsafe)
    ));
    assert!(slot.join("keep.bin").exists());
    fs::remove_file(slot.join("keep.bin")).unwrap();
    #[cfg(unix)]
    {
        let outside = fixture._dir.path().join("outside-helper");
        fs::write(&outside, b"sentinel").unwrap();
        std::os::unix::fs::symlink(&outside, slot.join(".preview.json.tmp-link")).unwrap();
        assert!(matches!(
            fixture.store.remove_ready(&ready.id),
            Err(TransferError::Unsafe)
        ));
        assert_eq!(fs::read(&outside).unwrap(), b"sentinel");
        assert!(slot.exists());
    }
}

#[test]
fn transfer_sweep_bounds_orphans_and_terminal_slots() {
    let fixture = store_fixture();
    let root = fixture.config.join("transfers");
    let later = SystemTime::now() + TRANSFER_TTL + Duration::from_secs(5);

    // Orphans with missing or corrupt metadata are reclaimed after TTL when
    // they contain only known regular files; unknown files are preserved.
    let missing = root.join("1".repeat(32));
    fs::create_dir_all(&missing).unwrap();
    fs::write(missing.join("upload.part"), b"orphan").unwrap();
    let corrupt = root.join("2".repeat(32));
    fs::create_dir_all(&corrupt).unwrap();
    fs::write(corrupt.join("transfer.json"), b"not json").unwrap();
    let unknown_orphan = root.join("3".repeat(32));
    fs::create_dir_all(&unknown_orphan).unwrap();
    fs::write(unknown_orphan.join("keep.txt"), b"keep").unwrap();
    let unknown_root = root.join("ignored.bin");
    fs::write(&unknown_root, b"keep").unwrap();

    fixture.store.sweep_expired(later).expect("sweep orphans");
    assert!(!missing.exists());
    assert!(!corrupt.exists());
    assert!(unknown_orphan.join("keep.txt").exists(), "unknown slot file preserved");
    assert_eq!(fs::read(&unknown_root).unwrap(), b"keep");

    // Terminal slots for the active generation are capped; a terminal slot
    // bound to another generation is left alone.
    let fixture = store_fixture();
    let old = begin_import(&fixture.store, 1024);
    let old_cancelled = fixture.store.request_cancel(&old.id).unwrap();
    assert_eq!(old_cancelled.state, TransferState::Cancelled);
    let old_slot = fixture.config.join("transfers").join(&old.id);
    assert!(old_slot.exists());
    let next_generation = "gen-transfer-0002";
    fs::create_dir_all(fixture.config.join("generations").join(next_generation)).unwrap();
    let store = TransferStore::new(&fixture.config, next_generation).expect("next generation store");
    let mut ids = Vec::new();
    for _ in 0..(MAX_RETAINED_TERMINAL_SLOTS + 5) {
        let view = store
            .begin_import(7, AUDIENCE_A, 3, 5, 1024)
            .expect("begin after cancel");
        store.request_cancel(&view.id).expect("cancel");
        ids.push(view.id);
    }
    let mut retained_current = 0usize;
    for entry in fs::read_dir(fixture.config.join("transfers")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.len() != 32 {
            continue;
        }
        let metadata: Value =
            serde_json::from_str(&fs::read_to_string(entry.path().join("transfer.json")).unwrap()).unwrap();
        if metadata["generation"] == next_generation {
            retained_current += 1;
        }
    }
    assert!(
        retained_current <= MAX_RETAINED_TERMINAL_SLOTS,
        "terminal slots capped, got {retained_current}"
    );
    assert!(old_slot.exists(), "other generation binding retained");
    let remaining = ids
        .iter()
        .filter(|id| fixture.config.join("transfers").join(*id).exists())
        .count();
    assert_eq!(remaining, MAX_RETAINED_TERMINAL_SLOTS);
    assert_eq!(ids.len(), MAX_RETAINED_TERMINAL_SLOTS + 5);
}

#[laravel::test(app = server_app)]
async fn transfer_chunks_require_current_session_and_exact_offset(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let first_login = login(&app).await;
    let second_login = login(&app).await;
    let other = User::factory().create().await?;
    let config = dir_of();
    let revision = Settings::load(&config)?.revision;
    let size = 12 * 1024 * 1024u64;

    let created = authed(&app, "POST", "/admin/workspace-transfers", &first_login)
        .json(json!({ "kind": "import", "size": size }))
        .await;
    created.assert_status(202);
    assert_private(&created);
    let body = json_body(&created);
    assert_eq!(body["kind"], "import");
    assert_eq!(body["state"], "uploading");
    assert_eq!(body["offset"], 0);
    assert_eq!(body["size"], size);
    assert_eq!(body["revision"], revision);
    let id = body["id"].as_str().expect("transfer id").to_owned();
    assert_eq!(id.len(), 32);
    assert!(!created.text().contains(&config.to_string_lossy().into_owned()));
    assert!(!created.text().contains("transfer.json"));
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    for required in ["id", "kind", "state", "offset", "size", "revision", "error"] {
        assert!(keys.contains(&required), "missing field {required}: {keys:?}");
    }
    assert!(!body.to_string().contains("path"));
    assert!(!body.to_string().contains("upload."));

    // Current is registered before {id} and is login-bound, not just owner-bound.
    let current = authed(&app, "GET", "/admin/workspace-transfers/current", &first_login).await;
    current.assert_ok();
    assert_eq!(json_body(&current)["id"], id);
    let other_session_current = authed(&app, "GET", "/admin/workspace-transfers/current", &second_login).await;
    other_session_current.assert_status(404);

    let chunk_path = "/admin/workspace-transfers/{id}/chunks".replace("{id}", &id);
    let first_bytes = chunk(8 * 1024 * 1024, 10);
    let uploaded = authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "0")])
        .attach("chunk", Attachment::from_data(first_bytes.clone(), "chunk.bin"))
        .await;
    uploaded.assert_status(200);
    assert_private(&uploaded);
    let uploaded_body = json_body(&uploaded);
    assert_eq!(uploaded_body["state"], "uploading");
    assert_eq!(uploaded_body["offset"], 8 * 1024 * 1024);

    // Duplicate and out-of-order offsets conflict without moving progress.
    for offset in ["0", "8388609"] {
        authed(&app, "POST", &chunk_path, &first_login)
            .form([("offset", offset)])
            .attach("chunk", Attachment::from_data(chunk(4 * 1024 * 1024, 11), "chunk.bin"))
            .await
            .assert_status(409);
    }
    // A non-final remainder shorter than the exact 8 MiB chunk is invalid.
    authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::from_data(chunk(2 * 1024 * 1024, 11), "chunk.bin"))
        .await
        .assert_status(422);
    // Oversized final bytes beyond the declared archive size are refused.
    authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::from_data(chunk(5 * 1024 * 1024, 11), "chunk.bin"))
        .await
        .assert_status(413);

    // Exact multipart shape: extra fields, duplicate files and malformed offset are rejected.
    let extra = authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "8388608"), ("path", "/attacker/evil.zip")])
        .attach("chunk", Attachment::from_data(chunk(1024, 12), "chunk.bin"))
        .await;
    extra.assert_status(422);
    assert!(!extra.text().contains("attacker"));

    let duplicate_files = authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::from_data(chunk(1024, 12), "one.bin"))
        .attach("chunk", Attachment::from_data(chunk(1024, 13), "two.bin"))
        .await;
    duplicate_files.assert_status(422);

    let bad_offset = authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "not-a-number")])
        .attach("chunk", Attachment::from_data(chunk(1024, 12), "chunk.bin"))
        .await;
    bad_offset.assert_status(422);

    // A chunk above 8 MiB is refused within the 9 MiB upload limit.
    let too_big_chunk = authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "8388608")])
        .attach(
            "chunk",
            Attachment::from_data(chunk(8 * 1024 * 1024 + 1, 14), "chunk.bin"),
        )
        .await;
    too_big_chunk.assert_status(413);

    // The route-level 9 MiB limit rejects larger bodies before the handler.
    let too_big_request = authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::fake("huge.bin", 10 * 1024))
        .await;
    too_big_request.assert_status(413);

    let unchanged = authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &first_login).await;
    unchanged.assert_ok();
    assert_eq!(json_body(&unchanged)["offset"], 8 * 1024 * 1024);

    // A second login for the same owner cannot observe, append or delete the slot.
    authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &second_login)
        .await
        .assert_status(404);
    authed(&app, "POST", &chunk_path, &second_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::from_data(chunk(4 * 1024 * 1024, 15), "chunk.bin"))
        .await
        .assert_status(404);
    authed(
        &app,
        "DELETE",
        &format!("/admin/workspace-transfers/{id}"),
        &second_login,
    )
    .await
    .assert_status(404);

    // Cross-site/cross-origin and missing CSRF token are refused before mutation.
    ingress(app.post(&chunk_path))
        .header("origin", ORIGIN)
        .header("sec-fetch-site", "cross-site")
        .with_cookies_from(&first_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::from_data(chunk(4 * 1024 * 1024, 15), "chunk.bin"))
        .await
        .assert_status(403);
    ingress(app.post(&chunk_path))
        .header("origin", "https://evil.example")
        .with_cookies_from(&first_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::from_data(chunk(4 * 1024 * 1024, 15), "chunk.bin"))
        .await
        .assert_status(403);

    // Guest and foreign-owner access is refused.
    ingress(app.get(format!("/admin/workspace-transfers/{id}")))
        .await
        .assert_redirect_to("/admin/login");
    ingress(app.post("/admin/workspace-transfers"))
        .header("origin", ORIGIN)
        .json(json!({ "kind": "import", "size": 1 }))
        .await
        .assert_status(401);
    ingress(app.get(format!("/admin/workspace-transfers/{id}")))
        .acting_as(&other)
        .await
        .assert_status(403);

    // Exact final remainder transitions to Inspecting and returns 202.
    let final_bytes = chunk(4 * 1024 * 1024, 16);
    let final_upload = authed(&app, "POST", &chunk_path, &first_login)
        .form([("offset", "8388608")])
        .attach("chunk", Attachment::from_data(final_bytes.clone(), "chunk.bin"))
        .await;
    final_upload.assert_status(202);
    let final_body = json_body(&final_upload);
    assert_eq!(final_body["state"], "inspecting");
    assert_eq!(final_body["offset"], size);
    assert_eq!(final_body["size"], size);
    assert!(!final_upload.text().contains(&config.to_string_lossy().into_owned()));

    let shown = authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &first_login).await;
    shown.assert_ok();
    assert_private(&shown);
    assert_eq!(json_body(&shown)["state"], "inspecting");

    let slot = config.join("transfers").join(&id);
    let mut expected = Vec::with_capacity(size as usize);
    expected.extend_from_slice(&first_bytes);
    expected.extend_from_slice(&final_bytes);
    assert_eq!(
        digest(&fs::read(slot.join("upload.zip")).expect("uploaded archive")),
        digest(&expected)
    );

    // The upload never retains the owner password or a caller path.
    let metadata = fs::read_to_string(slot.join("transfer.json")).expect("metadata");
    assert!(!metadata.contains(PASSWORD));
    assert!(!metadata.contains("password"));

    let _ = owner;
    Ok(())
}

#[laravel::test(app = server_app)]
async fn limit_export_and_import_before_write(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app).await;
    let config = dir_of();
    let root = config.join("transfers");

    // Missing/wrong export password and malformed imports write no slot.
    for body in [
        json!({ "kind": "export" }),
        json!({ "kind": "export", "current_password": "wrong horse battery staple" }),
        json!({ "kind": "import" }),
        json!({ "kind": "import", "size": 0 }),
        json!({ "kind": "import", "size": -1 }),
        json!({ "kind": "import", "size": "not-a-number" }),
        json!({ "kind": "import", "size": 1, "path": "/attacker/evil.zip" }),
        json!({ "kind": "other", "size": 1 }),
    ] {
        let response = authed(&app, "POST", "/admin/workspace-transfers", &session)
            .json(body)
            .await;
        response.assert_status(422);
        assert!(!response.text().contains("attacker"));
        assert!(!root.exists(), "invalid begin must not create transfer files");
    }
    let too_large = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": MAX_TRANSFER_BYTES + 1 }))
        .await;
    too_large.assert_status(413);
    assert!(!root.exists());

    let started = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    started.assert_status(202);
    let id = json_body(&started)["id"].as_str().unwrap().to_owned();
    let slot = root.join(&id);
    assert!(slot.join("upload.part").is_file());

    // A second begin (including a password-confirmed export) conflicts without creating another slot.
    authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1 }))
        .await
        .assert_status(409);
    authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "export", "current_password": PASSWORD }))
        .await
        .assert_status(409);
    let slot_count = fs::read_dir(&root)
        .expect("transfers root")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .count();
    assert_eq!(slot_count, 1);

    // Cancel during upload keeps the slot until cleanup.
    let cancelled = authed(&app, "DELETE", &format!("/admin/workspace-transfers/{id}"), &session).await;
    cancelled.assert_no_content();
    assert_private(&cancelled);
    let kept = authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &session).await;
    kept.assert_ok();
    assert_eq!(json_body(&kept)["state"], "cancelled");
    assert!(slot.join("upload.part").is_file());
    Ok(())
}

async fn epoch_of() -> laravel::Result<i64> {
    Ok(db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?
        .expect("workspace epoch"))
}

async fn new_login_with_audience(
    app: &Application,
    owner_id: u64,
    known: &mut Vec<String>,
) -> laravel::Result<(TestResponse, String)> {
    let session = login(app).await;
    let active = LocalSession::active_audiences(owner_id).await?;
    let audience = active
        .into_iter()
        .find(|audience| !known.contains(audience))
        .expect("fresh login audience");
    known.push(audience.clone());
    Ok((session, audience))
}

fn seed_ready_import_preview(
    config: &Path,
    archive: &[u8],
    owner_id: u64,
    audience: &str,
    epoch: i64,
    revision: u64,
) -> (TransferView, PendingPreview) {
    let store = TransferStore::new(config, GENERATION).expect("transfer store");
    let generation_dir = config.join("generations").join(GENERATION);
    fs::create_dir_all(&generation_dir).expect("generation dir");
    let view = store
        .begin_import(owner_id, audience, epoch, revision, archive.len() as u64)
        .expect("begin import");
    let view = store.append(&view.id, 0, archive).expect("append archive");
    let slot = store.slot_paths(&view.id).expect("slot paths");
    let pending = restore::prepare_pending(&generation_dir, &slot.upload_zip, owner_id, revision)
        .expect("prepare pending preview");
    let view = store.complete_import(&view.id).expect("publish ready import");
    (view, pending)
}

fn inbox_text(config: &Path) -> Vec<String> {
    let inbox = config.join("generations").join(GENERATION).join("inbox");
    let mut names: Vec<_> = fs::read_dir(&inbox)
        .expect("inbox")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|name| fs::read_to_string(inbox.join(name)).ok())
        .collect()
}

fn confirm_body(pending: &PendingPreview, transfer_id: &str, password: Option<&str>) -> Value {
    let mut body = json!({
        "action": "confirm-restore",
        "preview_id": pending.preview_id,
        "digest": pending.digest,
        "revision": pending.settings_revision,
        "transfer_id": transfer_id,
    });
    if let Some(password) = password {
        body["current_password"] = json!(password);
    }
    body
}

#[laravel::test(app = server_app)]
async fn server_restore_requires_matching_preview_and_password(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let other = User::factory().create().await?;
    let config = dir_of();
    let mut known = Vec::new();
    let (session_a, audience_a) = new_login_with_audience(&app, owner.id, &mut known).await?;
    let epoch = epoch_of().await?;
    let revision_a = Settings::load(&config)?.revision;
    let archive_a = minimal_archive_with(3, |_| {}, &[("first.txt", b"preview one")], None);
    let (transfer_a, pending_a) =
        seed_ready_import_preview(&config, &archive_a, owner.id, &audience_a, epoch, revision_a);
    let (session_b, audience_b) = new_login_with_audience(&app, owner.id, &mut known).await?;

    // Preview visibility is bound to the initiating login and never carries paths.
    let preview_a = authed(&app, "GET", "/admin/service-actions/restore-preview", &session_a).await;
    preview_a.assert_ok();
    assert_private(&preview_a);
    assert_eq!(json_body(&preview_a)["id"], pending_a.preview_id.as_str());
    assert!(!preview_a.text().contains(&config.to_string_lossy().into_owned()));
    assert!(!preview_a.text().contains("upload.zip"));
    authed(&app, "GET", "/admin/service-actions/restore-preview", &session_b)
        .await
        .assert_status(404);

    // Every mismatch is refused without enqueueing a restore.
    let missing_password = authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(confirm_body(&pending_a, &transfer_a.id, None))
        .await;
    missing_password.assert_status(422);
    let wrong_password = authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(confirm_body(
            &pending_a,
            &transfer_a.id,
            Some("wrong horse battery staple"),
        ))
        .await;
    wrong_password.assert_status(422);
    let missing_transfer = authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(json!({
            "action": "confirm-restore",
            "preview_id": pending_a.preview_id,
            "digest": pending_a.digest,
            "revision": pending_a.settings_revision,
            "current_password": PASSWORD,
        }))
        .await;
    missing_transfer.assert_status(422);
    let mut digest_body = confirm_body(&pending_a, &transfer_a.id, Some(PASSWORD));
    digest_body["digest"] = json!("0".repeat(64));
    authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(digest_body)
        .await
        .assert_status(409);
    let mut preview_body = confirm_body(&pending_a, &transfer_a.id, Some(PASSWORD));
    preview_body["preview_id"] = json!("0".repeat(32));
    authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(preview_body)
        .await
        .assert_status(409);
    let mut revision_body = confirm_body(&pending_a, &transfer_a.id, Some(PASSWORD));
    revision_body["revision"] = json!(pending_a.settings_revision + 1);
    authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(revision_body)
        .await
        .assert_status(409);
    authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(confirm_body(&pending_a, &"f".repeat(32), Some(PASSWORD)))
        .await
        .assert_status(404);
    authed(&app, "POST", "/admin/service-actions", &session_b)
        .json(confirm_body(&pending_a, &transfer_a.id, Some(PASSWORD)))
        .await
        .assert_status(404);
    let generation_dir = config.join("generations").join(GENERATION);
    let mut foreign_pending = pending_a.clone();
    foreign_pending.owner_id = other.id;
    restore::store_pending(&generation_dir, &foreign_pending)?;
    authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(confirm_body(&pending_a, &transfer_a.id, Some(PASSWORD)))
        .await
        .assert_status(409);
    restore::store_pending(&generation_dir, &pending_a)?;
    assert!(inbox_text(&config).is_empty(), "mismatches enqueue no restore");

    // Changing settings after the preview invalidates both preview and confirm.
    let mut changed = Settings::load(&config)?;
    changed.notifications = false;
    changed.write(&config, revision_a)?;
    authed(&app, "GET", "/admin/service-actions/restore-preview", &session_a)
        .await
        .assert_status(409);
    authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(confirm_body(&pending_a, &transfer_a.id, Some(PASSWORD)))
        .await
        .assert_status(409);
    assert!(inbox_text(&config).is_empty(), "stale preview enqueues no restore");

    // A second login owns a second, distinct preview under the new revision.
    let store = TransferStore::new(&config, GENERATION)?;
    store.remove_ready(&transfer_a.id)?;
    let revision_b = Settings::load(&config)?.revision;
    let archive_b = minimal_archive_with(3, |_| {}, &[("second.txt", b"preview two")], None);
    let (transfer_b, pending_b) =
        seed_ready_import_preview(&config, &archive_b, owner.id, &audience_b, epoch, revision_b);
    assert_ne!(pending_a.preview_id, pending_b.preview_id);
    assert_ne!(pending_a.digest, pending_b.digest);
    assert_ne!(transfer_a.id, transfer_b.id);
    authed(&app, "GET", "/admin/service-actions/restore-preview", &session_a)
        .await
        .assert_status(404);
    authed(&app, "POST", "/admin/service-actions", &session_a)
        .json(confirm_body(&pending_b, &transfer_b.id, Some(PASSWORD)))
        .await
        .assert_status(404);
    assert!(inbox_text(&config).is_empty());

    // Wrong passwords consume the shared per-owner confirmation quota; an
    // expired quota allows one correct confirmation.
    for _ in 0..5 {
        authed(&app, "POST", "/admin/service-actions", &session_b)
            .json(confirm_body(
                &pending_b,
                &transfer_b.id,
                Some("wrong horse battery staple"),
            ))
            .await
            .assert_status(422);
    }
    authed(&app, "POST", "/admin/service-actions", &session_b)
        .json(confirm_body(&pending_b, &transfer_b.id, Some(PASSWORD)))
        .await
        .assert_too_many_requests();
    assert!(inbox_text(&config).is_empty());
    assert_eq!(store.view(&transfer_b.id)?.state, TransferState::Ready);
    app.travel(61.seconds());
    let accepted = authed(&app, "POST", "/admin/service-actions", &session_b)
        .json(confirm_body(&pending_b, &transfer_b.id, Some(PASSWORD)))
        .await;
    accepted.assert_ok();
    assert_private(&accepted);
    assert_eq!(json_body(&accepted)["action"], "confirm-restore");
    assert_eq!(json_body(&accepted)["status"], "accepted");
    assert!(!accepted.text().contains(PASSWORD));
    assert!(!accepted.text().contains(&pending_b.digest));
    assert!(!accepted.text().contains(&config.to_string_lossy().into_owned()));
    assert_eq!(store.view(&transfer_b.id)?.state, TransferState::Restoring);
    let messages = inbox_text(&config);
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("\"confirm_restore\""));
    assert!(!messages[0].contains(PASSWORD));
    assert!(!messages[0].contains(&pending_b.digest));
    assert!(!messages[0].contains(&config.to_string_lossy().into_owned()));
    // Duplicate confirmation is refused and never enqueues a second restore.
    authed(&app, "POST", "/admin/service-actions", &session_b)
        .json(confirm_body(&pending_b, &transfer_b.id, Some(PASSWORD)))
        .await
        .assert_status(409);
    assert_eq!(inbox_text(&config).len(), 1);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn confirm_restore_is_claimed_once(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let config = dir_of();
    let mut known = Vec::new();
    let (session, audience) = new_login_with_audience(&app, owner.id, &mut known).await?;
    let epoch = epoch_of().await?;
    let revision = Settings::load(&config)?.revision;
    let archive = minimal_archive();
    let (transfer, pending) = seed_ready_import_preview(&config, &archive, owner.id, &audience, epoch, revision);
    let body = confirm_body(&pending, &transfer.id, Some(PASSWORD));
    let accepted = authed(&app, "POST", "/admin/service-actions", &session)
        .json(body.clone())
        .await;
    accepted.assert_ok();
    assert_private(&accepted);
    let store = TransferStore::new(&config, GENERATION)?;
    assert_eq!(store.view(&transfer.id)?.state, TransferState::Restoring);
    assert_eq!(inbox_text(&config).len(), 1);
    let duplicate = authed(&app, "POST", "/admin/service-actions", &session)
        .json(body)
        .await;
    duplicate.assert_status(409);
    assert_eq!(inbox_text(&config).len(), 1, "duplicate confirmation is refused");
    assert_eq!(store.view(&transfer.id)?.state, TransferState::Restoring);

    // A dropped connection before the response leaves an outcome addressable
    // through the public transfer view after the restore invalidates the login.
    store.complete_restore(&transfer.id)?;
    restore::store_maintenance_outcome(&config, &restore::restore_committed_outcome())?;
    db::query!("UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1")
        .update()
        .await?;
    db::query!("DELETE FROM sessions").delete().await?;
    authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{}", transfer.id),
        &session,
    )
    .await
    .assert_status(401);
    let fresh = login(&app).await;
    let shown = authed(
        &app,
        "GET",
        &format!("/admin/workspace-transfers/{}", transfer.id),
        &fresh,
    )
    .await;
    shown.assert_ok();
    assert_private(&shown);
    let view = json_body(&shown);
    assert_eq!(view["state"], "committed");
    let text = shown.text();
    assert!(!text.contains(PASSWORD));
    assert!(!text.contains(&config.to_string_lossy().into_owned()));
    assert!(!text.contains(&pending.digest));
    let outcome = restore::load_maintenance_outcome(&config)?.expect("maintenance outcome");
    assert_eq!(outcome.key, "restore_committed");
    assert!(!outcome.message.contains(&config.to_string_lossy().into_owned()));
    authed(
        &app,
        "DELETE",
        &format!("/admin/workspace-transfers/{}", transfer.id),
        &fresh,
    )
    .await
    .assert_no_content();
    Ok(())
}

#[laravel::test(app = server_app)]
async fn failed_credential_cleanup_blocks_new_import_and_confirm(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let config = dir_of();
    let mut known = Vec::new();
    let (session, _audience) = new_login_with_audience(&app, owner.id, &mut known).await?;
    let old_account = "cv-rust:test:anthropic:https://example.invalid/v1:retry-ref";
    let mut record = serde_json::to_vec_pretty(&json!({
        "version": 1,
        "old_credential_account": old_account,
        "old_ai": {
            "provider": "anthropic",
            "model": "legacy-model",
            "endpoint": "https://example.invalid/v1",
            "effort": null,
            "session_id": "legacy-session",
            "credential_ref": "retry-ref",
        },
        "old_ai_revision": 3,
    }))?;
    record.push(b'\n');
    fs::write(config.join(restore::RESTORE_MAINTENANCE_FILE), record)?;
    assert_eq!(
        restore::pending_credential_cleanup(&config)?,
        Some(old_account.to_string())
    );

    let import = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    import.assert_status(409);
    assert_private(&import);
    assert!(!import.text().contains(old_account));
    assert!(!import.text().contains(&config.to_string_lossy().into_owned()));
    assert!(!config.join("transfers").exists());

    let confirm = authed(&app, "POST", "/admin/service-actions", &session)
        .json(json!({ "action": "confirm-restore", "current_password": PASSWORD }))
        .await;
    confirm.assert_status(409);
    assert_private(&confirm);
    assert!(!confirm.text().contains(old_account));
    assert!(!confirm.text().contains(PASSWORD));
    assert!(!confirm.text().contains(&config.to_string_lossy().into_owned()));
    assert!(inbox_text(&config).is_empty());
    assert_eq!(
        restore::pending_credential_cleanup(&config)?,
        Some(old_account.to_string()),
        "blocked requests never overwrite the cleanup retry record"
    );

    // Exports remain allowed while only import/restore confirmation is gated.
    let export = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "export", "current_password": PASSWORD }))
        .await;
    export.assert_status(202);
    assert_private(&export);
    let export_id = json_body(&export)["id"].as_str().expect("export id").to_owned();
    let store = TransferStore::new(&config, GENERATION)?;
    store.fail_job(&export_id, "export_failed")?;
    store.remove_ready(&export_id)?;

    restore::clear_old_credential_record(&config)?;
    authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await
        .assert_status(202);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn transfer_http_binds_epoch_current_password_and_private_errors(app: Application) -> laravel::Result<()> {
    let _owner = owner().await?;
    let session = login(&app).await;
    let config = dir_of();

    // Export confirmation is consumed through the shared limiter and never stored.
    let export = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "export", "current_password": PASSWORD }))
        .await;
    export.assert_status(202);
    assert_private(&export);
    let body = json_body(&export);
    assert_eq!(body["kind"], "export");
    assert_eq!(body["state"], "preparing");
    assert_eq!(body["offset"], 0);
    assert_eq!(body["size"], 0);
    let id = body["id"].as_str().unwrap().to_owned();
    assert!(!export.text().contains(PASSWORD));
    assert!(!export.text().contains(&config.to_string_lossy().into_owned()));
    let metadata = fs::read_to_string(config.join("transfers").join(&id).join("transfer.json"))?;
    assert!(!metadata.contains(PASSWORD));
    assert!(!metadata.contains("current_password"));

    // Conflict errors stay typed and private, without filesystem paths.
    let conflict = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1 }))
        .await;
    conflict.assert_status(409);
    assert_private(&conflict);
    assert!(!conflict.text().contains(&config.to_string_lossy().into_owned()));

    // Session epoch rotation invalidates the old login handle.
    db::query!("UPDATE local_workspaces SET session_epoch = session_epoch + 1 WHERE id = 1")
        .update()
        .await?;
    let stale = authed(&app, "GET", &format!("/admin/workspace-transfers/{id}"), &session).await;
    stale.assert_status(401);
    assert!(!stale.text().contains(&config.to_string_lossy().into_owned()));
    Ok(())
}

#[laravel::test(app = server_app)]
async fn confirm_restore_maintenance_check_precedes_password_quota(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let config = dir_of();
    let mut known = Vec::new();
    let (session, audience) = new_login_with_audience(&app, owner.id, &mut known).await?;
    let epoch = epoch_of().await?;
    let revision = Settings::load(&config)?.revision;
    let archive = minimal_archive();
    let (transfer, pending) = seed_ready_import_preview(&config, &archive, owner.id, &audience, epoch, revision);
    let guard = MaintenanceLock::try_begin_operation(&config, MaintenanceOperation::Restore)?;
    for _ in 0..6 {
        let response = authed(&app, "POST", "/admin/service-actions", &session)
            .json(confirm_body(&pending, &transfer.id, Some("wrong horse battery staple")))
            .await;
        response.assert_status(409);
    }
    assert!(inbox_text(&config).is_empty());
    assert_eq!(
        TransferStore::new(&config, GENERATION)?.view(&transfer.id)?.state,
        TransferState::Ready
    );
    drop(guard);
    authed(&app, "POST", "/admin/service-actions", &session)
        .json(confirm_body(&pending, &transfer.id, Some("wrong horse battery staple")))
        .await
        .assert_status(422);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn maintenance_operations_are_mutually_exclusive(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let config = dir_of();
    let mut known = Vec::new();
    let (session, audience) = new_login_with_audience(&app, owner.id, &mut known).await?;
    let epoch = epoch_of().await?;
    let revision = Settings::load(&config)?.revision;
    let guard = MaintenanceLock::try_begin_operation(&config, MaintenanceOperation::Restore)?;
    assert!(matches!(
        MaintenanceLock::try_acquire(&config),
        Err(app::standalone::server::MaintenanceError::Busy)
    ));
    assert!(matches!(
        MaintenanceLock::try_begin_operation(&config, MaintenanceOperation::Update),
        Err(app::standalone::server::MaintenanceError::Busy)
    ));

    let settings_before = Settings::load(&config)?;
    let blocked_settings = authed(&app, "PATCH", "/admin/settings/general", &session)
        .json(json!({
            "revision": revision,
            "contact_name": "Changed Owner",
            "scheduled_scans": false,
        }))
        .await;
    blocked_settings.assert_status(409);
    assert_private(&blocked_settings);
    assert!(!blocked_settings.text().contains(&config.to_string_lossy().into_owned()));
    let settings_after = Settings::load(&config)?;
    assert_eq!(settings_after.revision, settings_before.revision);
    assert_eq!(settings_after.scheduled_scans, settings_before.scheduled_scans);
    let contact: Option<String> =
        db::query!("SELECT COALESCE(contact_name, '') AS contact_name FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?;
    assert_ne!(contact.as_deref(), Some("Changed Owner"), "no partial settings update");
    authed(&app, "PATCH", "/admin/settings/browser", &session)
        .json(json!({
            "revision": revision,
            "browser_mode": "http",
            "browser_timeout_seconds": 45,
            "browser_settle_ms": 500,
        }))
        .await
        .assert_status(409);
    assert_eq!(
        Settings::load(&config)?.browser_timeout_seconds,
        settings_before.browser_timeout_seconds
    );

    for body in [
        json!({ "kind": "import", "size": 1024 }),
        json!({ "kind": "export", "current_password": PASSWORD }),
    ] {
        let blocked = authed(&app, "POST", "/admin/workspace-transfers", &session)
            .json(body)
            .await;
        blocked.assert_status(409);
        assert_private(&blocked);
        assert!(!blocked.text().contains(PASSWORD));
        assert!(!blocked.text().contains(&config.to_string_lossy().into_owned()));
        assert!(!config.join("transfers").exists());
    }

    for body in [
        json!({ "action": "check-updates" }),
        json!({ "action": "download-update", "update_version": "1.10.0" }),
        json!({ "action": "install-update", "update_version": "1.10.0" }),
    ] {
        authed(&app, "POST", "/admin/service-actions", &session)
            .json(body)
            .await
            .assert_status(409);
    }

    let archive = minimal_archive();
    let (transfer, pending) = seed_ready_import_preview(&config, &archive, owner.id, &audience, epoch, revision);
    let confirm = authed(&app, "POST", "/admin/service-actions", &session)
        .json(confirm_body(&pending, &transfer.id, Some(PASSWORD)))
        .await;
    confirm.assert_status(409);
    assert!(inbox_text(&config).is_empty());
    assert_eq!(
        TransferStore::new(&config, GENERATION)?.view(&transfer.id)?.state,
        TransferState::Ready
    );

    let status = authed(&app, "GET", "/admin/server-maintenance", &session).await;
    status.assert_ok();
    assert_private(&status);
    assert_eq!(json_body(&status)["pending"], "restore");

    authed(
        &app,
        "DELETE",
        &format!("/admin/workspace-transfers/{}", transfer.id),
        &session,
    )
    .await
    .assert_no_content();
    drop(guard);
    assert!(MaintenanceLock::read_operation_marker(&config)?.is_none());
    let saved = authed(&app, "PATCH", "/admin/settings/general", &session)
        .json(json!({ "revision": revision, "contact_name": "Changed Owner" }))
        .await;
    saved.assert_redirect_to("/admin/settings");
    assert_eq!(Settings::load(&config)?.revision, revision + 1);

    let started = authed(&app, "POST", "/admin/workspace-transfers", &session)
        .json(json!({ "kind": "import", "size": 1024 }))
        .await;
    started.assert_status(202);
    let id = json_body(&started)["id"].as_str().unwrap().to_owned();
    let probe = MaintenanceLock::try_acquire(&config)?;
    drop(probe);
    authed(&app, "DELETE", &format!("/admin/workspace-transfers/{id}"), &session)
        .await
        .assert_no_content();
    Ok(())
}

#[laravel::test(app = server_app)]
async fn password_and_onboarding_changes_are_rejected_while_maintenance_pending(
    app: Application,
) -> laravel::Result<()> {
    let owner = owner().await?;
    let config = dir_of();
    let session = login(&app).await;
    let epoch_before: Option<i64> = db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?;
    let step_before: Option<String> = db::query!("SELECT onboarding_step FROM local_workspaces WHERE id = 1")
        .scalar()
        .await?;
    let owner_id = owner.id;
    let hash_before: Option<String> = db::query!("SELECT password FROM users WHERE id = {owner_id}")
        .scalar()
        .await?;
    let sessions_before: i64 = db::query!("SELECT COUNT(*) FROM sessions")
        .scalar()
        .await?
        .unwrap_or_default();

    let guard = MaintenanceLock::try_begin_operation(&config, MaintenanceOperation::Restore)?;
    let password_change = ingress(app.put("/admin/settings/password"))
        .header("origin", ORIGIN)
        .with_cookies_from(&session)
        .form([
            ("current_password", PASSWORD),
            ("password", "new correct horse battery staple"),
            ("password_confirmation", "new correct horse battery staple"),
        ])
        .await;
    password_change.assert_status(409);
    assert_private(&password_change);
    assert!(!password_change.text().contains(PASSWORD));
    assert!(!password_change.text().contains("new correct horse battery staple"));
    assert!(!password_change.text().contains(&config.to_string_lossy().into_owned()));

    let onboarding_change = authed(&app, "PATCH", "/admin/onboarding", &session)
        .json(json!({ "expected_step": "complete", "action": "reopen" }))
        .await;
    onboarding_change.assert_status(409);
    assert_private(&onboarding_change);
    assert!(
        !onboarding_change
            .text()
            .contains(&config.to_string_lossy().into_owned())
    );

    assert_eq!(
        db::query!("SELECT session_epoch FROM local_workspaces WHERE id = 1")
            .scalar::<i64>()
            .await?,
        epoch_before
    );
    assert_eq!(
        db::query!("SELECT onboarding_step FROM local_workspaces WHERE id = 1")
            .scalar::<String>()
            .await?,
        step_before
    );
    assert_eq!(
        db::query!("SELECT password FROM users WHERE id = {owner_id}")
            .scalar::<String>()
            .await?,
        hash_before
    );
    assert_eq!(
        db::query!("SELECT COUNT(*) FROM sessions")
            .scalar::<i64>()
            .await?
            .unwrap_or_default(),
        sessions_before
    );
    ingress(app.get("/admin")).with_cookies_from(&session).await.assert_ok();
    drop(guard);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn settings_change_is_rejected_while_restore_pending(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let config = dir_of();
    let mut known = Vec::new();
    let (session, audience) = new_login_with_audience(&app, owner.id, &mut known).await?;
    let epoch = epoch_of().await?;
    let revision = Settings::load(&config)?.revision;
    let archive = minimal_archive();
    let (transfer, pending) = seed_ready_import_preview(&config, &archive, owner.id, &audience, epoch, revision);
    let before_contact: Option<String> =
        db::query!("SELECT COALESCE(contact_name, '') AS contact_name FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?;
    let before = Settings::load(&config)?;
    let accepted = authed(&app, "POST", "/admin/service-actions", &session)
        .json(confirm_body(&pending, &transfer.id, Some(PASSWORD)))
        .await;
    accepted.assert_ok();
    assert_eq!(
        MaintenanceLock::read_operation_marker(&config)?,
        Some(MaintenanceOperation::Restore)
    );

    let blocked = authed(&app, "PATCH", "/admin/settings/general", &session)
        .json(json!({
            "revision": revision,
            "contact_name": "Pending Restore Contact",
            "scheduled_scans": false,
        }))
        .await;
    blocked.assert_status(409);
    assert_private(&blocked);
    assert!(!blocked.text().contains(&config.to_string_lossy().into_owned()));
    assert_eq!(Settings::load(&config)?.revision, before.revision);
    assert_eq!(Settings::load(&config)?.scheduled_scans, before.scheduled_scans);
    let after_contact: Option<String> =
        db::query!("SELECT COALESCE(contact_name, '') AS contact_name FROM local_workspaces WHERE id = 1")
            .scalar()
            .await?;
    assert_eq!(after_contact, before_contact);

    authed(&app, "PATCH", "/admin/settings/browser", &session)
        .json(json!({
            "revision": revision,
            "browser_mode": "http",
            "browser_timeout_seconds": 45,
            "browser_settle_ms": 500,
        }))
        .await
        .assert_status(409);
    authed(&app, "GET", "/admin/settings", &session).await.assert_ok();
    let status = authed(&app, "GET", "/admin/server-maintenance", &session).await;
    status.assert_ok();
    assert_eq!(json_body(&status)["pending"], "restore");

    let store = TransferStore::new(&config, GENERATION)?;
    store.fail_restore(&transfer.id, "restore_failed")?;
    MaintenanceLock::clear_marker_if(&config, MaintenanceOperation::Restore);
    let saved = authed(&app, "PATCH", "/admin/settings/general", &session)
        .json(json!({ "revision": revision, "contact_name": "Resolved Restore Contact" }))
        .await;
    saved.assert_redirect_to("/admin/settings");
    assert_eq!(Settings::load(&config)?.revision, revision + 1);
    Ok(())
}

#[laravel::test(app = server_app)]
async fn last_result_contains_no_paths_or_secrets(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let session = login(&app).await;
    let config = dir_of();

    let initial = authed(&app, "GET", "/admin/server-maintenance", &session).await;
    initial.assert_ok();
    assert_private(&initial);
    assert_eq!(json_body(&initial)["last_result"], Value::Null);
    assert_eq!(json_body(&initial)["credential_cleanup_pending"], false);

    for outcome in [restore::restore_failed_outcome(), restore::restore_committed_outcome()] {
        restore::store_maintenance_outcome(&config, &outcome)?;
        let response = authed(&app, "GET", "/admin/server-maintenance", &session).await;
        response.assert_ok();
        assert_private(&response);
        let body = json_body(&response);
        let result = body["last_result"].as_object().expect("last_result object");
        assert_eq!(body["last_result"]["key"], outcome.key);
        assert_eq!(body["last_result"]["message"], outcome.message);
        assert_eq!(result.len(), 2, "only key/message leave the server");
        let text = response.text();
        for forbidden in [
            config.to_string_lossy().as_ref(),
            "transfers",
            "upload.zip",
            "restore-journal",
            "server-maintenance.json",
            PASSWORD,
            "secret-canary",
            "provider",
            "api_key",
            "current_password",
        ] {
            assert!(
                !text.contains(forbidden),
                "maintenance result leaked {forbidden}: {text}"
            );
        }
    }

    let cleanup_account = "old-credential-account-canary";
    let mut record = serde_json::to_vec_pretty(&json!({
        "version": 1,
        "old_credential_account": cleanup_account,
    }))?;
    record.push(b'\n');
    fs::write(config.join(restore::RESTORE_MAINTENANCE_FILE), record)?;
    let cleanup = authed(&app, "GET", "/admin/server-maintenance", &session).await;
    cleanup.assert_ok();
    assert_private(&cleanup);
    assert_eq!(json_body(&cleanup)["credential_cleanup_pending"], true);
    assert!(!cleanup.text().contains(cleanup_account));

    let guest = ingress(app.get("/admin/server-maintenance"))
        .header("accept", "application/json")
        .await;
    guest.assert_status(401);
    let _ = owner;
    Ok(())
}
