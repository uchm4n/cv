#![cfg(feature = "standalone")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use app::config::services::{AiProvider, RuntimePaths};
use app::models::User;
use app::standalone::Backend;
use app::standalone::credentials::{
    AiSubmission, CredentialBackend, CredentialError, CredentialOps, CredentialStore, FakeBackend, FileBackend,
    KeyStorage, ai_child_env, apply_submission, current_ai_revision, pin_mismatch,
};
use app::standalone::settings::Settings;
use app::standalone::supervisor::Role;
use laravel::db;
use laravel::testing::prelude::*;
use serde_json::json;
use sha2::{Digest as _, Sha256};

mod support;

use support::ai_http::{serve_ok, serve_responses};

const INSTALLATION: &str = "installation-test-0001";
const ORIGIN: &str = "http://127.0.0.1:7000";

fn config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-cred-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("credentials fixture config dir");
    dir
}

/// Per-fixture credential socket: production locators are scoped to
/// the installation (one supervisor per installation under the account
/// lock), but parallel tests share the INSTALLATION constant while
/// each owns a unique config dir — seed the locator from it instead.
fn fixture_locator(dir: &Path) -> String {
    // Hex seed from the unique tail of the fixture name: the Windows
    // pipe branch uses seed characters verbatim, so a raw path would
    // make an invalid pipe name there.
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.to_string_lossy().into_owned());
    let start = name.len().saturating_sub(16);
    let seed: String = name.as_bytes()[start..]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    app::standalone::credentials::locator_for(dir, &seed)
}

fn init_settings(dir: &Path) -> Settings {
    Settings::default().write(dir, 0).expect("initial settings");
    Settings::load(dir).expect("load settings")
}

fn submission(provider: AiProvider, model: &str, revision: u64) -> AiSubmission {
    AiSubmission {
        provider,
        model: model.to_string(),
        endpoint: None,
        effort: None,
        session_id: None,
        evaluation_timeout_seconds: None,
        api_key: None,
        clear_key: false,
        allow_session: false,
        expected_revision: revision,
    }
}

fn settings_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("settings.json")).expect("settings json")
}

fn private_config_dir() -> PathBuf {
    let dir = config_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("private fixture config dir");
    }
    dir
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn names_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn tree_contains_bytes(dir: &Path, needle: &[u8]) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file()
                && let Ok(bytes) = std::fs::read(&path)
                && bytes.windows(needle.len()).any(|window| window == needle)
            {
                return true;
            }
        }
    }
    false
}

#[cfg(unix)]
fn assert_mode(path: &Path, expected: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::symlink_metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, expected, "unexpected mode for {}", path.display());
}

#[test]
fn file_credentials_require_private_account_paths() {
    let dir = private_config_dir();
    let root = dir.join("credentials");
    let backend = FileBackend::new(root.clone()).expect("file backend");
    #[cfg(unix)]
    assert_mode(&root, 0o700);

    let account = "cv-rust:install-test:custom:https://provider.example/v1:ref-one";
    let secret = "file-secret-canary-value";
    backend.set(account, secret).expect("write credential");
    let expected_name = sha256_hex(account.as_bytes());
    let names = names_in(&root);
    assert_eq!(names, vec![expected_name.clone()], "one hashed account file");
    assert!(names.iter().all(|name| name.len() == 64
        && name.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !name.contains("cv-rust")
        && !name.contains("provider.example")));
    let path = root.join(&expected_name);
    #[cfg(unix)]
    assert_mode(&path, 0o600);
    assert_eq!(std::fs::read_to_string(&path).expect("secret file"), secret);

    // Reads survive constructing another store over the same root.
    let reopened = FileBackend::new(root.clone()).expect("reopen file backend");
    assert_eq!(
        reopened.get(account).expect("read after reopen").as_deref(),
        Some(secret)
    );

    // Deleting one account leaves every other account intact.
    let other = "cv-rust:install-test:openrouter:https://openrouter.ai/api/v1:ref-two";
    reopened.set(other, "other-secret-canary").expect("second credential");
    reopened.delete(account).expect("delete first credential");
    assert_eq!(reopened.get(account).expect("deleted account"), None);
    assert_eq!(
        reopened.get(other).expect("other account").as_deref(),
        Some("other-secret-canary")
    );
    reopened.delete(other).expect("delete second credential");

    // An oversized secret is rejected before creating or replacing any file.
    reopened.set(account, "old-bytes-canary").expect("old credential");
    let names_before_oversized = names_in(&root);
    let oversized = "x".repeat(16 * 1024 + 1);
    let error = reopened.set(account, &oversized).expect_err("oversized secret refused");
    assert!(matches!(error, CredentialError::InvalidKey), "{error}");
    assert_eq!(names_in(&root), names_before_oversized);
    assert_eq!(
        reopened.get(account).expect("old remains").as_deref(),
        Some("old-bytes-canary")
    );

    // A failed replacement leaves the previous bytes untouched and the
    // diagnostic never carries the secret or account string.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if unsafe { libc::geteuid() } != 0 {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500)).expect("lock root");
            let error = reopened
                .set(account, "new-secret-canary")
                .expect_err("failure keeps old");
            assert!(!error.to_string().contains("new-secret-canary"), "{error}");
            assert!(!error.to_string().contains(account), "{error}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("old bytes"),
                "old-bytes-canary",
                "atomic replacement must preserve old bytes until rename"
            );
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).expect("unlock root");
            assert_eq!(
                reopened.get(account).expect("old credential").as_deref(),
                Some("old-bytes-canary")
            );
        }
    }

    // Loose file permissions are refused for read, write and delete.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("loose mode");
        assert!(reopened.get(account).is_err(), "loose file read must fail");
        assert!(
            reopened.set(account, "replacement").is_err(),
            "loose file write must fail"
        );
        assert!(reopened.delete(account).is_err(), "loose file delete must fail");
        assert_eq!(std::fs::read_to_string(&path).expect("untouched"), "old-bytes-canary");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("private mode");
    }

    // Symlinks at the credential path are refused and never followed.
    #[cfg(unix)]
    {
        std::fs::remove_file(&path).expect("remove credential");
        let outside = dir.join("outside-sentinel");
        std::fs::write(&outside, b"outside-canary").expect("outside file");
        std::os::unix::fs::symlink(&outside, &path).expect("credential symlink");
        assert!(reopened.get(account).is_err());
        assert!(reopened.set(account, "symlink-write").is_err());
        assert!(reopened.delete(account).is_err());
        assert_eq!(std::fs::read(&outside).expect("outside untouched"), b"outside-canary");
        std::fs::remove_file(&path).expect("remove symlink");
    }

    // A directory planted at the account path is a foreign file and is refused.
    std::fs::create_dir(&path).expect("planted directory");
    assert!(reopened.get(account).is_err());
    assert!(reopened.set(account, "directory-write").is_err());
    assert!(reopened.delete(account).is_err());
    std::fs::remove_dir(&path).expect("remove planted directory");

    // A hard-linked foreign file at the account path is refused.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let outside = dir.join("hardlink-target");
        std::fs::write(&outside, b"hardlink-canary").expect("hardlink target");
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).expect("private target");
        std::fs::hard_link(&outside, &path).expect("foreign hardlink");
        assert!(reopened.get(account).is_err());
        assert!(reopened.set(account, "hardlink-write").is_err());
        assert!(reopened.delete(account).is_err());
        assert_eq!(std::fs::read(&outside).expect("target untouched"), b"hardlink-canary");
        std::fs::remove_file(&path).expect("remove hardlink");
        std::fs::remove_file(&outside).expect("remove target");
    }

    // Loose or linked roots are refused at construction.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let loose_root = dir.join("loose-root");
        std::fs::create_dir(&loose_root).expect("loose root");
        std::fs::set_permissions(&loose_root, std::fs::Permissions::from_mode(0o755)).expect("loose dir mode");
        assert!(FileBackend::new(loose_root).is_err(), "loose directory must be refused");
        let linked_root = dir.join("linked-root");
        std::os::unix::fs::symlink(&root, &linked_root).expect("linked root");
        assert!(FileBackend::new(linked_root).is_err(), "symlink root must be refused");
        let linked_parent = dir.join("linked-parent");
        std::os::unix::fs::symlink(&dir, &linked_parent).expect("linked parent");
        assert!(
            FileBackend::new(linked_parent.join("credentials")).is_err(),
            "symlink parent must not be traversed"
        );
    }

    // Concurrent writers are serialized and leave no temporary files.
    let shared = Arc::new(FileBackend::new(root.clone()).expect("concurrent backend"));
    let mut handles = Vec::new();
    for index in 0..8 {
        let shared = shared.clone();
        let account = account.to_string();
        handles.push(std::thread::spawn(move || {
            shared
                .set(&account, &format!("thread-secret-{index}"))
                .expect("threaded write");
        }));
    }
    for handle in handles {
        handle.join().expect("writer thread");
    }
    let final_secret = shared.get(account).expect("read final").expect("credential present");
    assert!(final_secret.starts_with("thread-secret-"), "{final_secret}");
    assert!(names_in(&root).iter().all(|name| name.len() == 64));
}

#[test]
fn server_store_never_uses_session_fallback() {
    let dir = private_config_dir();
    let store = CredentialStore::open_server(&dir, Backend::File);
    let account = "cv-rust:server-session-test:custom:https://provider.example/v1:ref";
    let state = store.state(account).expect("initial state");
    assert!(!state.has_key && !state.unavailable && state.storage == KeyStorage::None);

    // Session-only fallback is refused before anything is stored.
    let refused = store
        .set(account, "session-secret-canary", true)
        .expect_err("session refused");
    assert!(!refused.to_string().contains("session-secret-canary"));
    assert!(!dir.join("server-credentials.json").exists());
    assert!(!dir.join("credentials").exists() || names_in(&dir.join("credentials")).is_empty());
    assert_eq!(store.get(account).expect("get empty"), None);

    // The file backend persists the key and only then records the backend marker.
    let storage = store.set(account, "file-secret-canary", false).expect("file save");
    assert_eq!(storage, KeyStorage::File);
    let marker_path = dir.join("server-credentials.json");
    #[cfg(unix)]
    assert_mode(&marker_path, 0o600);
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&marker_path).expect("marker")).expect("marker json");
    assert_eq!(marker["version"], 1);
    assert_eq!(marker["backend"], "file");
    let state = store.state(account).expect("file state");
    assert!(state.has_key);
    assert_eq!(state.storage, KeyStorage::File);
    assert!(!state.unavailable);

    // Process restart retains the persisted credential, never a session value.
    drop(store);
    let reopened = CredentialStore::open_server(&dir, Backend::File);
    let state = reopened.state(account).expect("restarted state");
    assert!(state.has_key);
    assert_eq!(state.storage, KeyStorage::File);
    assert_eq!(
        reopened.get(account).expect("restarted read").as_deref(),
        Some("file-secret-canary")
    );
    assert!(reopened.set("cv-rust:other", "other-session", true).is_err());
    assert_eq!(reopened.get("cv-rust:other").expect("other absent"), None);

    // A failing/unavailable server backend fails writes without plaintext,
    // success reporting, marker creation or session fallback.
    let fail_dir = private_config_dir();
    let failing = Arc::new(FakeBackend::new());
    failing.set_available(false);
    let failing_store = CredentialStore::with_server_backend(&fail_dir, Backend::File, failing.clone());
    let error = failing_store
        .set("cv-rust:fail", "plaintext-canary", false)
        .expect_err("unavailable write must fail");
    assert!(!error.to_string().contains("plaintext-canary"));
    assert!(failing_store.set("cv-rust:fail", "plaintext-canary", true).is_err());
    assert_eq!(failing.len(), 0);
    assert!(!fail_dir.join("server-credentials.json").exists());
    assert!(!tree_contains_bytes(&fail_dir, b"plaintext-canary"));
    assert!(
        failing_store.get("cv-rust:fail").is_err(),
        "retrieval failure must not masquerade as absence"
    );
    assert!(
        failing_store.state("cv-rust:fail").is_err(),
        "state failure must not masquerade as no key"
    );

    // A marker persistence failure happens before the secret is written, so
    // it cannot strand plaintext.
    let blocked_dir = private_config_dir();
    let blocked_store = CredentialStore::open_server(&blocked_dir, Backend::File);
    std::fs::create_dir(blocked_dir.join("server-credentials.json")).expect("block marker path");
    let error = blocked_store
        .set("cv-rust:blocked", "blocked-secret-canary", false)
        .expect_err("marker write failure");
    assert!(!error.to_string().contains("blocked-secret-canary"), "{error}");
    assert!(
        !blocked_dir.join("credentials").exists() || names_in(&blocked_dir.join("credentials")).is_empty(),
        "failed marker write must not store plaintext"
    );
    assert!(!tree_contains_bytes(&blocked_dir, b"blocked-secret-canary"));
}

#[test]
fn credential_backend_change_is_not_absence() {
    let dir = private_config_dir();
    let _ = init_settings(&dir);
    let store = CredentialStore::open_server(&dir, Backend::File);
    let endpoint = "https://provider.example/v1";
    let mut first = submission(AiProvider::Custom, "model-a", 1);
    first.endpoint = Some(endpoint.into());
    first.api_key = Some("secret-file-canary".into());
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save file credential");
    assert_eq!(saved.credential.storage, KeyStorage::File);
    let reference = saved.preferences.credential_ref.clone().expect("credential ref");
    let account = app::standalone::credentials::account_for(INSTALLATION, AiProvider::Custom, endpoint, &reference);
    let credential_path = dir.join("credentials").join(sha256_hex(account.as_bytes()));
    let credential_bytes = std::fs::read(&credential_path).expect("credential bytes");
    let marker_path = dir.join("server-credentials.json");
    let marker_bytes = std::fs::read(&marker_path).expect("marker bytes");
    let entries_before = names_in(&dir.join("credentials"));
    let settings_before = settings_text(&dir);

    // Restarting with the other backend selection must not inspect that
    // backend and must never report the stored reference as absent.
    let unselected = Arc::new(FakeBackend::new());
    let mismatched = CredentialStore::with_server_backend(&dir, Backend::Os, unselected.clone());
    let state = mismatched.state(&account).expect("mismatch state");
    assert!(state.unavailable);
    assert!(!state.has_key);
    let recovery = state.recovery.expect("recovery instruction");
    let lower = recovery.to_ascii_lowercase();
    assert!(lower.contains("restore"), "{recovery}");
    assert!(lower.contains("remove"), "{recovery}");
    assert_eq!(unselected.get_calls(), 0, "unselected backend must not be read");
    assert_eq!(unselected.len(), 0, "unselected backend must not be written");
    assert!(matches!(mismatched.get(&account), Err(CredentialError::Unavailable)));
    assert!(matches!(
        mismatched.set(&account, "new-secret-canary", false),
        Err(CredentialError::Unavailable)
    ));
    assert!(matches!(mismatched.delete(&account), Err(CredentialError::Unavailable)));
    assert_eq!(unselected.get_calls(), 0);
    assert_eq!(unselected.len(), 0);

    // Ordinary key omission and explicit clear both preserve the settings
    // reference and both stores while the selected backend is mismatched.
    let mut model_change = submission(AiProvider::Custom, "model-b", saved.revision);
    model_change.endpoint = Some(endpoint.into());
    let error = apply_submission(&dir, INSTALLATION, &mismatched, model_change).expect_err("unavailable");
    assert!(matches!(error, CredentialError::Unavailable), "{error}");
    assert_eq!(settings_text(&dir), settings_before);
    let mut clear = submission(AiProvider::Custom, "model-b", saved.revision);
    clear.endpoint = Some(endpoint.into());
    clear.clear_key = true;
    let error = apply_submission(&dir, INSTALLATION, &mismatched, clear).expect_err("unavailable clear");
    assert!(matches!(error, CredentialError::Unavailable), "{error}");
    assert_eq!(settings_text(&dir), settings_before);
    assert_eq!(
        Settings::load(&dir)
            .expect("settings")
            .ai
            .expect("ai")
            .credential_ref
            .as_deref(),
        Some(reference.as_str())
    );
    assert_eq!(
        std::fs::read(&credential_path).expect("credential untouched"),
        credential_bytes
    );
    assert_eq!(names_in(&dir.join("credentials")), entries_before);
    assert_eq!(std::fs::read(&marker_path).expect("marker untouched"), marker_bytes);
    assert_eq!(unselected.len(), 0);

    // The real open_server path with the other selection is unavailable too.
    let real_mismatch = CredentialStore::open_server(&dir, Backend::Os);
    let state = real_mismatch.state(&account).expect("real mismatch state");
    assert!(state.unavailable);
    assert_eq!(
        std::fs::read(&credential_path).expect("credential untouched"),
        credential_bytes
    );
    assert_eq!(std::fs::read(&marker_path).expect("marker untouched"), marker_bytes);

    // Restoring the original selection lets the owner retire the key.
    let restored = CredentialStore::open_server(&dir, Backend::File);
    let mut retire = submission(AiProvider::Custom, "model-b", saved.revision);
    retire.endpoint = Some(endpoint.into());
    retire.clear_key = true;
    let cleared = apply_submission(&dir, INSTALLATION, &restored, retire).expect("retire after restore");
    assert_eq!(cleared.preferences.credential_ref, None);
    assert_eq!(restored.get(&account).expect("deleted key"), None);
    assert!(!credential_path.exists(), "retired credential file removed");
    assert!(
        !marker_path.exists(),
        "removing the last credential retires the backend marker"
    );
    assert!(names_in(&dir.join("credentials")).is_empty());

    // After retirement, selecting the other backend works and writes a new
    // backend marker without resurrecting the old credential.
    let switched_backend = Arc::new(FakeBackend::new());
    let switched = CredentialStore::with_server_backend(&dir, Backend::Os, switched_backend.clone());
    assert!(switched.is_server_ready(), "switch must not remain mismatched");
    assert_eq!(
        switched
            .set("cv-rust:switched", "new-backend-secret", false)
            .expect("switch save"),
        KeyStorage::Os
    );
    assert_eq!(
        switched_backend
            .get("cv-rust:switched")
            .expect("new backend read")
            .as_deref(),
        Some("new-backend-secret")
    );
    let switched_marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&marker_path).expect("new marker")).expect("new marker json");
    assert_eq!(switched_marker["version"], 1);
    assert_eq!(switched_marker["backend"], "os");
    assert!(!credential_path.exists(), "old credential never recreated");

    // Direct removal of the last file credential also retires the marker.
    let direct_dir = private_config_dir();
    let _ = init_settings(&direct_dir);
    let direct = CredentialStore::open_server(&direct_dir, Backend::File);
    direct
        .set("cv-rust:direct", "direct-secret", false)
        .expect("direct save");
    let direct_marker = direct_dir.join("server-credentials.json");
    assert!(direct_marker.exists());
    direct.delete("cv-rust:direct").expect("direct delete");
    assert!(!direct_marker.exists(), "last direct delete retires marker");
    assert!(
        CredentialStore::with_server_backend(&direct_dir, Backend::Os, Arc::new(FakeBackend::new())).is_server_ready()
    );
}

#[test]
fn invalid_backend_marker_is_unavailable_without_touching_stores() {
    let dir = private_config_dir();
    let backend = FileBackend::new(dir.join("credentials")).expect("file backend");
    backend.set("acct", "secret-marker-canary").expect("write");
    let marker = dir.join("server-credentials.json");
    std::fs::write(&marker, b"{ not json").expect("corrupt marker");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).expect("private marker mode");
    }
    let credential_path = dir.join("credentials").join(sha256_hex(b"acct"));
    let before = std::fs::read(&credential_path).expect("credential bytes");
    let store = CredentialStore::open_server(&dir, Backend::File);
    let state = store.state("acct").expect("corrupt marker state");
    assert!(state.unavailable);
    assert!(matches!(store.get("acct"), Err(CredentialError::Unavailable)));
    assert!(matches!(
        store.set("acct", "new", false),
        Err(CredentialError::Unavailable)
    ));
    assert_eq!(std::fs::read(&credential_path).expect("untouched"), before);
}

#[test]
fn provider_switch_isolates_keys() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend.clone());
    let current = init_settings(&dir);

    let mut first = submission(AiProvider::OpenRouter, "openai/gpt-4o-mini", current.revision);
    first.api_key = Some("secret-canary".into());
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save openrouter key");
    assert!(saved.credential.has_key);
    assert_eq!(saved.credential.storage, KeyStorage::Os);
    assert!(!settings_text(&dir).contains("secret-canary"));

    // Switching destination with the draft key omitted must not offer the
    // previously saved key to the new origin.
    let switch = submission(AiProvider::Anthropic, "claude-test", saved.revision);
    let changed = apply_submission(&dir, INSTALLATION, &store, switch).expect("switch provider");
    assert!(!changed.credential.has_key);
    assert_eq!(changed.preferences.credential_ref, None);
    assert_eq!(changed.preferences.provider, AiProvider::Anthropic);
    assert!(!settings_text(&dir).contains("secret-canary"));
    assert_eq!(backend.len(), 0, "old destination credential removed after commit");

    // Re-submitting with the same destination retains the key.
    let mut again = submission(AiProvider::Anthropic, "claude-other", changed.revision);
    again.api_key = Some("anthropic-canary".into());
    let saved = apply_submission(&dir, INSTALLATION, &store, again).expect("save anthropic key");
    assert!(saved.credential.has_key);
    let mut model_only = submission(AiProvider::Anthropic, "claude-third", saved.revision);
    model_only.effort = Some("none".into());
    let retained = apply_submission(&dir, INSTALLATION, &store, model_only).expect("retain same destination");
    assert!(retained.credential.has_key);
    assert!(!settings_text(&dir).contains("anthropic-canary"));
}

#[test]
fn locked_keyring_falls_back_only_by_choice() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    backend.set_available(false);
    let store = CredentialStore::with_backend(backend.clone());
    let current = init_settings(&dir);
    let before = settings_text(&dir);

    let mut refused = submission(AiProvider::OpenRouter, "model-a", current.revision);
    refused.api_key = Some("secret-canary".into());
    let error = apply_submission(&dir, INSTALLATION, &store, refused).unwrap_err();
    assert!(!error.to_string().contains("secret-canary"), "{error}");
    assert_eq!(settings_text(&dir), before, "refused fallback writes nothing");
    assert_eq!(backend.len(), 0);

    let mut chosen = submission(AiProvider::OpenRouter, "model-a", current.revision);
    chosen.api_key = Some("secret-canary".into());
    chosen.allow_session = true;
    let saved = apply_submission(&dir, INSTALLATION, &store, chosen).expect("explicit session fallback");
    assert!(saved.credential.has_key);
    assert_eq!(saved.credential.storage, KeyStorage::Session);
    assert!(!settings_text(&dir).contains("secret-canary"));

    // Supervisor quit drops session-only material.
    let account = app::standalone::credentials::account_for(
        INSTALLATION,
        saved.preferences.provider,
        saved.preferences.endpoint.as_deref().unwrap(),
        saved.preferences.credential_ref.as_deref().unwrap(),
    );
    drop(store);
    let after_quit = CredentialStore::with_backend(backend.clone());
    // The backend is still down here: presence is unknown (retryable
    // Unavailable), never a confirmed absence.
    assert!(matches!(
        after_quit.state(&account),
        Err(app::standalone::credentials::CredentialError::Unavailable)
    ));
    backend.set_available(true);
    let session_store_after_quit = after_quit.state(&account).expect("state after quit");
    assert!(!session_store_after_quit.has_key);
    assert_eq!(session_store_after_quit.storage, KeyStorage::None);
}

#[test]
fn transient_store_error_keeps_credential_reference() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend.clone());
    let current = init_settings(&dir);

    let mut first = submission(AiProvider::OpenRouter, "model-a", current.revision);
    first.api_key = Some("secret-canary".into());
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save key");
    let account = app::standalone::credentials::account_for(
        INSTALLATION,
        saved.preferences.provider,
        saved.preferences.endpoint.as_deref().unwrap(),
        saved.preferences.credential_ref.as_deref().unwrap(),
    );
    let before = settings_text(&dir);

    // The OS store becomes unavailable (locked / IPC hiccup) exactly
    // when a same-destination, key-omitted submission tries to retain
    // the credential. That must fail closed: no settings write, no
    // dropped reference, no deleted account.
    backend.set_available(false);
    let model_change = submission(AiProvider::OpenRouter, "model-b", saved.revision);
    let error = apply_submission(&dir, INSTALLATION, &store, model_change).unwrap_err();
    assert!(
        matches!(error, app::standalone::credentials::CredentialError::Unavailable),
        "{error}"
    );
    assert!(!error.to_string().contains("secret-canary"), "{error}");
    assert_eq!(
        settings_text(&dir),
        before,
        "transient store error must not rewrite settings"
    );

    backend.set_available(true);
    assert_eq!(
        store.get(&account).expect("get after recovery").as_deref(),
        Some("secret-canary")
    );
    let settings = Settings::load(&dir).expect("settings");
    assert_eq!(
        settings.ai,
        Some(saved.preferences.clone()),
        "credential reference intact"
    );
    assert_eq!(settings.ai_revision, saved.ai_revision);
}

#[test]
fn invalid_key_never_flashed() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend.clone());
    let current = init_settings(&dir);

    let mut bad = submission(AiProvider::OpenRouter, "model-a", current.revision);
    bad.api_key = Some("secret-canary\u{1}value".into());
    let error = apply_submission(&dir, INSTALLATION, &store, bad).unwrap_err();
    assert!(!error.to_string().contains("secret-canary"), "{error}");
    assert!(!settings_text(&dir).contains("secret-canary"));
    assert_eq!(backend.len(), 0);

    // Stale settings revisions are rejected before any key is staged.
    let mut stale = submission(AiProvider::OpenRouter, "model-a", current.revision + 9);
    stale.api_key = Some("secret-canary".into());
    let error = apply_submission(&dir, INSTALLATION, &store, stale).unwrap_err();
    assert!(!error.to_string().contains("secret-canary"), "{error}");
    assert_eq!(backend.len(), 0);
}

#[test]
fn ai_revision_changes_only_for_destination_model_or_key() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend.clone());
    let current = init_settings(&dir);

    let mut first = submission(AiProvider::OpenRouter, "model-a", current.revision);
    first.api_key = Some("key-one".into());
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save");
    let base_revision = saved.ai_revision;
    assert!(base_revision > 0);

    // Effort/session-only changes bump the settings revision, not ai_revision.
    let mut effort_only = submission(AiProvider::OpenRouter, "model-a", saved.revision);
    effort_only.effort = Some("low".into());
    let effort_saved = apply_submission(&dir, INSTALLATION, &store, effort_only).expect("effort change");
    assert_eq!(effort_saved.ai_revision, base_revision);
    assert_eq!(effort_saved.revision, saved.revision + 1);
    assert!(effort_saved.credential.has_key, "same destination retains key");

    // Model change bumps ai_revision.
    let model_change = submission(AiProvider::OpenRouter, "model-b", effort_saved.revision);
    let model_saved = apply_submission(&dir, INSTALLATION, &store, model_change).expect("model change");
    assert_eq!(model_saved.ai_revision, base_revision + 1);

    // Key replacement at the same destination bumps ai_revision.
    let mut key_change = submission(AiProvider::OpenRouter, "model-b", model_saved.revision);
    key_change.api_key = Some("key-two".into());
    let key_saved = apply_submission(&dir, INSTALLATION, &store, key_change).expect("key change");
    assert_eq!(key_saved.ai_revision, base_revision + 2);
    assert_eq!(backend.len(), 1, "replaced key leaves exactly one stored credential");

    // Explicit clear removes the key and bumps ai_revision.
    let mut clear = submission(AiProvider::OpenRouter, "model-b", key_saved.revision);
    clear.clear_key = true;
    let cleared = apply_submission(&dir, INSTALLATION, &store, clear).expect("clear key");
    assert_eq!(cleared.ai_revision, base_revision + 3);
    assert!(!cleared.credential.has_key);
    assert_eq!(backend.len(), 0);
}

#[test]
fn endpoint_policy_runs_before_key_resolution() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend.clone());
    let current = init_settings(&dir);

    for (provider, endpoint) in [
        (AiProvider::OpenAi, Some("https://openrouter.ai/api/v1")),
        (AiProvider::OpenAi, Some("https://example.com/v1")),
        (AiProvider::Custom, Some("http://user:pass@example.com/v1")),
        (AiProvider::Custom, Some("https://example.com/v1?token=x")),
        (AiProvider::Custom, Some("https://example.com/v1#frag")),
        (AiProvider::Custom, Some("http://example.com/v1")),
        (AiProvider::Custom, Some("http://localhost:11434/v1")),
        (AiProvider::Custom, Some("https://example.com/v1/chat/completions")),
        (AiProvider::Custom, Some("https://example.com:49737/v1")),
    ] {
        let mut bad = submission(provider, "model-a", current.revision);
        bad.endpoint = endpoint.map(str::to_string);
        bad.api_key = Some("secret-canary".into());
        let error = apply_submission(&dir, INSTALLATION, &store, bad).unwrap_err();
        assert!(!error.to_string().contains("secret-canary"), "{endpoint:?}: {error}");
        assert!(!error.to_string().contains("user:pass"), "{endpoint:?}: {error}");
    }
    assert_eq!(backend.len(), 0, "no key staged for rejected endpoints");
    assert_eq!(
        backend.get_calls(),
        0,
        "stored keys never resolved for rejected endpoints"
    );
    assert!(!settings_text(&dir).contains("secret-canary"));

    // Supervisor child derivation likewise refuses a tampered destination
    // before resolving its stored key.
    let mut tampered = Settings::load(&dir).expect("settings");
    tampered.ai = Some(app::standalone::settings::AiPreferences {
        provider: AiProvider::OpenAi,
        model: "model-a".into(),
        endpoint: Some("https://openrouter.ai/api/v1".into()),
        effort: None,
        session_id: None,
        evaluation_timeout_seconds: 300,
        credential_ref: Some("ref-1".into()),
    });
    let tampered_env = ai_child_env(&tampered, &store, INSTALLATION, Role::Queue);
    assert!(
        tampered_env.iter().all(|(name, _)| name == "STANDALONE_AI_REVISION"),
        "tampered destination yields spawn revision only, no AI overrides: {tampered_env:?}"
    );
    assert_eq!(backend.get_calls(), 0);
}

#[test]
fn supervisor_rederives_child_env_after_switch() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend.clone());
    let current = init_settings(&dir);

    let mut first = submission(AiProvider::OpenRouter, "model-a", current.revision);
    first.api_key = Some("old-key-canary".into());
    first.evaluation_timeout_seconds = Some(420);
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save first");
    let settings = Settings::load(&dir).expect("settings");
    let queue_env = ai_child_env(&settings, &store, INSTALLATION, Role::Queue);
    let joined = queue_env
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("old-key-canary"), "{joined}");
    assert!(
        joined.contains("AI_EVALUATION_TIMEOUT_SECONDS=420"),
        "child env must carry the saved evaluation timeout: {joined}"
    );
    assert!(ai_child_env(&settings, &store, INSTALLATION, Role::Reverb).is_empty());
    assert!(ai_child_env(&settings, &store, INSTALLATION, Role::Scheduler).is_empty());

    let mut switch = submission(AiProvider::Anthropic, "claude-test", saved.revision);
    switch.api_key = Some("new-key-canary".into());
    apply_submission(&dir, INSTALLATION, &store, switch).expect("switch");
    let settings = Settings::load(&dir).expect("settings");
    let queue_env = ai_child_env(&settings, &store, INSTALLATION, Role::Queue);
    let joined = queue_env
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("new-key-canary"), "{joined}");
    assert!(
        !joined.contains("old-key-canary"),
        "old key must not leak into re-derived child env: {joined}"
    );
    assert!(joined.contains("api.anthropic.com"), "{joined}");
    assert!(
        joined.contains(&format!("STANDALONE_AI_REVISION={}", settings.ai_revision)),
        "child env must carry its spawn-time ai_revision: {joined}"
    );
}

#[test]
fn evaluation_timeout_persists_defaults_and_validates() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend);
    let current = init_settings(&dir);

    let mut first = submission(AiProvider::OpenRouter, "model-a", current.revision);
    first.api_key = Some("key-canary".into());
    first.evaluation_timeout_seconds = Some(420);
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save first");
    assert_eq!(saved.preferences.evaluation_timeout_seconds, 420);
    let settings = Settings::load(&dir).expect("settings");
    assert_eq!(settings.ai.as_ref().expect("ai prefs").evaluation_timeout_seconds, 420);

    let mut follow = submission(AiProvider::OpenRouter, "model-a", saved.revision);
    follow.evaluation_timeout_seconds = None;
    let followed = apply_submission(&dir, INSTALLATION, &store, follow).expect("follow-up");
    assert_eq!(followed.preferences.evaluation_timeout_seconds, 420);
    assert_eq!(followed.ai_revision, saved.ai_revision);
    assert!(!followed.restart_required);

    let mut change = submission(AiProvider::OpenRouter, "model-a", followed.revision);
    change.evaluation_timeout_seconds = Some(600);
    let changed = apply_submission(&dir, INSTALLATION, &store, change).expect("timeout change");
    assert_eq!(changed.preferences.evaluation_timeout_seconds, 600);
    assert_eq!(changed.ai_revision, saved.ai_revision);
    assert!(changed.restart_required);
    let settings = Settings::load(&dir).expect("settings");
    let queue_env = ai_child_env(&settings, &store, INSTALLATION, Role::Queue);
    assert!(
        queue_env
            .iter()
            .any(|(name, value)| name == "AI_EVALUATION_TIMEOUT_SECONDS" && value == "600"),
        "child env must carry the timeout: {queue_env:?}"
    );

    for invalid in [0, 59, 901] {
        let mut bad = submission(AiProvider::OpenRouter, "model-a", changed.revision);
        bad.evaluation_timeout_seconds = Some(invalid);
        let error = apply_submission(&dir, INSTALLATION, &store, bad).expect_err("invalid timeout must fail");
        assert!(
            matches!(error, CredentialError::Validation(ref message) if message.contains("evaluation")),
            "unexpected error for {invalid}: {error:?}"
        );
    }
    assert_eq!(
        Settings::load(&dir)
            .expect("settings")
            .ai
            .expect("ai")
            .evaluation_timeout_seconds,
        600
    );

    let fresh_dir = config_dir();
    let fresh_current = init_settings(&fresh_dir);
    let mut fresh = submission(AiProvider::OpenRouter, "model-a", fresh_current.revision);
    fresh.api_key = Some("fresh-key".into());
    fresh.evaluation_timeout_seconds = None;
    let fresh_outcome = apply_submission(&fresh_dir, INSTALLATION, &store, fresh).expect("fresh save");
    assert_eq!(fresh_outcome.preferences.evaluation_timeout_seconds, 300);
    assert_eq!(
        Settings::load(&fresh_dir)
            .expect("settings")
            .ai
            .expect("ai")
            .evaluation_timeout_seconds,
        300
    );

    let migration_dir = config_dir();
    let mut raw = serde_json::to_value(Settings::default()).expect("settings json");
    raw["ai"] = json!({ "provider": "openrouter", "model": "model-a" });
    std::fs::write(
        migration_dir.join("settings.json"),
        serde_json::to_vec(&raw).expect("json"),
    )
    .expect("migration settings");
    let migrated = Settings::load(&migration_dir).expect("load migrated");
    assert_eq!(migrated.ai.expect("ai").evaluation_timeout_seconds, 300);
}

#[test]
fn no_prefs_spawn_env_carries_revision_zero() {
    // Fresh-install regression: with no AI preferences saved yet,
    // dispatch still pins Some(0), so AI children must carry
    // STANDALONE_AI_REVISION=0 at spawn — otherwise every pinned job
    // is blocked by the spawn-env direction with a "restart" remedy
    // that cannot cure it.
    let backend = Arc::new(FakeBackend::new());
    let store = CredentialStore::with_backend(backend);
    for role in [Role::Http, Role::Queue] {
        let env = ai_child_env(&Settings::default(), &store, INSTALLATION, role);
        assert!(
            env.iter()
                .any(|(name, value)| name == "STANDALONE_AI_REVISION" && value == "0"),
            "{role:?} spawn env must carry revision 0: {env:?}"
        );
        assert!(
            env.iter().all(|(name, _)| name == "STANDALONE_AI_REVISION"),
            "{role:?} no-prefs env must not invent AI overrides: {env:?}"
        );
    }
    assert!(ai_child_env(&Settings::default(), &store, INSTALLATION, Role::Reverb).is_empty());
    assert!(ai_child_env(&Settings::default(), &store, INSTALLATION, Role::Scheduler).is_empty());
}

#[test]
fn ipc_credential_channel_requires_token() {
    let dir = config_dir();
    let backend = Arc::new(FakeBackend::new());
    let store = Arc::new(CredentialStore::with_backend(backend));
    let locator = fixture_locator(&dir);
    let server = app::standalone::credentials::serve(store, "test-token".into(), locator.clone()).expect("ipc server");

    let client = app::standalone::credentials::IpcClient::new(locator.clone(), "test-token".into());
    let wrong = app::standalone::credentials::IpcClient::new(locator.clone(), "wrong-token".into());
    assert!(wrong.set("acct", "secret-canary", false).is_err());

    assert_eq!(client.set("acct", "secret-canary", false).expect("set"), KeyStorage::Os);
    assert_eq!(client.get("acct").expect("get").as_deref(), Some("secret-canary"));
    assert!(client.state("acct").expect("state").has_key);
    client.delete("acct").expect("delete");
    assert!(!client.state("acct").expect("state").has_key);
    server.stop();
}

#[cfg(unix)]
#[test]
fn locator_for_deep_config_path_stays_within_unix_socket_limit() {
    let deep = PathBuf::from(format!(
        "/private/var/folders/{}/T/tmp.XXXXXX/home/Library/Application Support/CV/config",
        "a".repeat(40)
    ));
    assert!(
        deep.join("c.sock").to_string_lossy().len() >= 121,
        "fixture must reproduce the over-limit path"
    );
    let locator = app::standalone::credentials::locator_for(&deep, INSTALLATION);
    assert!(
        locator.len() <= 100,
        "locator must fit the Unix socket limit, got {} bytes: {locator}",
        locator.len()
    );
    assert!(locator.ends_with(".sock"), "locator keeps socket suffix: {locator}");
    assert!(locator.contains("cvcred-"), "locator is temp-dir based: {locator}");
}

#[cfg(unix)]
#[test]
fn serve_replaces_stale_socket_file() {
    // Stale regular file at the locator (crashed prior supervisor).
    let dir = config_dir();
    let locator_path = dir.join("stale.sock");
    std::fs::write(&locator_path, b"stale").expect("stale regular file");
    let locator = locator_path.to_string_lossy().into_owned();
    let store = Arc::new(CredentialStore::with_backend(Arc::new(FakeBackend::new())));
    let server = app::standalone::credentials::serve(store, "test-token".into(), locator.clone())
        .expect("serve over stale regular file");
    let client = app::standalone::credentials::IpcClient::new(locator.clone(), "test-token".into());
    assert_eq!(client.set("acct", "secret-canary", false).expect("set"), KeyStorage::Os);
    assert_eq!(client.get("acct").expect("get").as_deref(), Some("secret-canary"));
    server.stop();
    drop(server);

    // Stale socket file left by a dropped listener.
    let dir = config_dir();
    let locator_path = dir.join("stale.sock");
    let listener = std::os::unix::net::UnixListener::bind(&locator_path).expect("bind stale socket fixture");
    drop(listener);
    assert!(locator_path.exists(), "dropped listener leaves its socket file");
    let locator = locator_path.to_string_lossy().into_owned();
    let store = Arc::new(CredentialStore::with_backend(Arc::new(FakeBackend::new())));
    let server = app::standalone::credentials::serve(store, "test-token".into(), locator.clone())
        .expect("serve over stale socket file");
    let client = app::standalone::credentials::IpcClient::new(locator, "test-token".into());
    assert_eq!(client.set("acct", "secret-canary", false).expect("set"), KeyStorage::Os);
    server.stop();

    // Stale symlink at the locator: the link is replaced, its target kept.
    let dir = config_dir();
    let target = dir.join("target.txt");
    std::fs::write(&target, b"keep-me").expect("symlink target");
    let locator_path = dir.join("stale.sock");
    std::os::unix::fs::symlink(&target, &locator_path).expect("stale symlink fixture");
    let locator = locator_path.to_string_lossy().into_owned();
    let store = Arc::new(CredentialStore::with_backend(Arc::new(FakeBackend::new())));
    let server = app::standalone::credentials::serve(store, "test-token".into(), locator.clone())
        .expect("serve over stale symlink");
    let client = app::standalone::credentials::IpcClient::new(locator, "test-token".into());
    assert_eq!(client.set("acct", "secret-canary", false).expect("set"), KeyStorage::Os);
    server.stop();
    assert_eq!(std::fs::read(&target).expect("symlink target after serve"), b"keep-me");
}

#[cfg(unix)]
#[test]
fn serve_over_directory_fails_closed() {
    let dir = config_dir();
    let locator_path = dir.join("dir.sock");
    std::fs::create_dir(&locator_path).expect("directory fixture");
    let locator = locator_path.to_string_lossy().into_owned();
    let store = Arc::new(CredentialStore::with_backend(Arc::new(FakeBackend::new())));
    assert!(
        app::standalone::credentials::serve(store, "test-token".into(), locator).is_err(),
        "a directory at the locator must never be removed or bound over"
    );
    assert!(locator_path.is_dir(), "directory fixture untouched");
}

#[cfg(unix)]
#[test]
fn locator_for_scopes_to_config_path() {
    let first = PathBuf::from("/tmp/cv-cred-scope-a/config");
    let second = PathBuf::from("/tmp/cv-cred-scope-b/config");
    let locator = app::standalone::credentials::locator_for(&first, INSTALLATION);
    assert_eq!(locator, app::standalone::credentials::locator_for(&first, INSTALLATION));
    assert_ne!(
        locator,
        app::standalone::credentials::locator_for(&second, INSTALLATION),
        "cloned config dirs must not share one credential socket"
    );
}

#[cfg(unix)]
#[test]
fn ipc_client_refuses_unverified_socket() {
    use std::os::unix::fs::PermissionsExt as _;

    // Missing locator: fail closed, nothing to write to.
    let missing = config_dir().join("missing.sock");
    let client =
        app::standalone::credentials::IpcClient::new(missing.to_string_lossy().into_owned(), "test-token".into());
    assert!(client.set("acct", "secret-canary", false).is_err());

    // Regular file at the locator: not a socket, refuse and leave it intact.
    let dir = config_dir();
    let regular = dir.join("regular.sock");
    std::fs::write(&regular, b"not-a-socket").expect("regular file fixture");
    let client =
        app::standalone::credentials::IpcClient::new(regular.to_string_lossy().into_owned(), "test-token".into());
    assert!(client.set("acct", "secret-canary", false).is_err());
    assert_eq!(
        std::fs::read(&regular).expect("regular file after client"),
        b"not-a-socket"
    );

    // Impersonator: live listener at the locator with world-accessible
    // mode, ready to fake an ok response. The client must refuse before
    // connecting, so the listener receives no connection and no bytes
    // (the request carries the token and the submitted secret).
    let dir = config_dir();
    let path = dir.join("attacker.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("attacker listener");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).expect("attacker mode");
    listener.set_nonblocking(true).expect("attacker nonblocking");
    let attacker = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Accepted streams inherit the listener's
                    // nonblocking mode; block so the read waits for
                    // (and records) whatever the client actually sends.
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut received = vec![0u8; 4096];
                    let count = stream.read(&mut received).unwrap_or(0);
                    received.truncate(count);
                    let _ = stream.write_all(b"{\"ok\":true,\"secret\":null,\"has_key\":true,\"storage\":\"os\"}\n");
                    return received;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        Vec::new()
    });
    let client = app::standalone::credentials::IpcClient::new(path.to_string_lossy().into_owned(), "test-token".into());
    assert!(
        client.set("acct", "secret-canary", false).is_err(),
        "client must refuse a world-accessible socket it cannot own-verify"
    );
    let received = attacker.join().expect("attacker thread");
    assert!(
        received.is_empty(),
        "nothing (token/secret) may be written to an unverified socket: {}",
        String::from_utf8_lossy(&received)
    );
}

fn chat_body(content: &str) -> String {
    json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 0,
        "model": "custom-model",
        "choices": [{ "index": 0, "message": { "role": "assistant", "content": content }, "finish_reason": "stop" }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
    .to_string()
}

fn openai_chunk(delta: serde_json::Value, finish: Option<&str>) -> String {
    format!(
        "data: {}\n\n",
        json!({ "id": "x", "object": "chat.completion.chunk", "created": 0, "model": "custom-model", "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
    )
}

fn echo_step1() -> String {
    [
        openai_chunk(json!({ "role": "assistant", "content": "working" }), None),
        openai_chunk(
            json!({ "tool_calls": [{ "index": 0, "id": "call_probe", "type": "function", "function": { "name": "echo_probe", "arguments": "{\"value\":" } }] }),
            None,
        ),
        openai_chunk(
            json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "\"probe\"}" } }] }),
            None,
        ),
        openai_chunk(json!({}), Some("tool_calls")),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat()
}

fn echo_final() -> String {
    [
        openai_chunk(json!({ "content": "probe complete" }), None),
        openai_chunk(json!({}), Some("stop")),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat()
}

fn local_app() -> Application {
    local_app_with_revision("1")
}

fn fresh_local_app() -> Application {
    local_app_with_revision("0")
}

fn local_app_with_revision(spawn_revision: &str) -> Application {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
    let dir = std::env::temp_dir().join(format!(
        "cv-cred-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("http fixture dir");
    init_settings(&dir);
    let locator = fixture_locator(&dir);
    app::testing::configure()
        .with_env("APP_URL", "http://127.0.0.1:7000")
        .with_env("STANDALONE_CONFIG_DIR", dir.to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", "test-generation-0001")
        .with_env("STANDALONE_CREDENTIAL_LOCATOR", locator)
        .with_env("STANDALONE_CREDENTIAL_TOKEN", "http-token")
        // Simulated worker spawn revision: this process stands in for a
        // queue child spawned at `spawn_revision` (1 = the value the
        // first save in the queued test commits; 0 = fresh install).
        .with_env("STANDALONE_AI_REVISION", spawn_revision)
        .with_env("SESSION_COOKIE", "cv_local_testfixture")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

async fn owner() -> laravel::Result<User> {
    let owner = User::factory().admin().create().await?;
    let user_id = owner.id;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, false, 0, 'welcome', {now}, {now})"
    )
    .insert()
    .await?;
    Ok(owner)
}

#[laravel::test(app = fresh_local_app)]
async fn fresh_install_pinned_zero_job_is_not_blocked_by_spawn_env(_app: Application) -> laravel::Result<()> {
    // Fresh install: no AI preferences saved, dispatch pins Some(0),
    // and this worker was spawned carrying STANDALONE_AI_REVISION=0.
    // The pin check must pass in both directions; the provider call
    // itself may still fail later at client construction (no key).
    assert_eq!(current_ai_revision(), Some(0));
    assert_eq!(
        app::standalone::credentials::spawn_ai_revision(),
        Some(0),
        "spawn env must carry revision 0"
    );
    assert_eq!(
        pin_mismatch(Some(0)),
        None,
        "pinned-0 job must not be blocked on a fresh-install worker"
    );
    Ok(())
}

#[laravel::test(app = local_app)]
async fn queued_ai_cannot_silently_change_destination(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let dir = laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .map(PathBuf::from)
        .expect("config dir");
    let backend = Arc::new(FakeBackend::new());
    let store = Arc::new(CredentialStore::with_backend(backend));
    let locator = fixture_locator(&dir);
    let server = app::standalone::credentials::serve(store.clone(), "http-token".into(), locator).expect("server");

    let (old_base, old_requests) = serve_ok(chat_body("{\"ok\":true}"));
    let (new_base, new_requests) = serve_ok(chat_body("{\"ok\":true}"));

    let mut first = submission(AiProvider::Custom, "model-a", 1);
    first.endpoint = Some(format!("{old_base}/v1"));
    first.api_key = Some("old-key-canary".into());
    let saved = apply_submission(&dir, INSTALLATION, &*store, first).expect("save old destination");
    let pinned = current_ai_revision().expect("standalone pin");
    assert_eq!(pinned, saved.ai_revision);
    assert_eq!(pin_mismatch(Some(pinned)), None);

    let mut switch = submission(AiProvider::Custom, "model-a", saved.revision);
    switch.endpoint = Some(format!("{new_base}/v1"));
    switch.api_key = Some("new-key-canary".into());
    let changed = apply_submission(&dir, INSTALLATION, &*store, switch).expect("switch destination");
    assert!(changed.ai_revision_changed);

    // The guarded job path: mismatch is reported before any provider call,
    // so neither the old nor the new endpoint sees the stale job's content.
    let blocked = pin_mismatch(Some(pinned));
    assert!(blocked.is_some(), "stale pinned job must stop for a user restart");
    assert!(
        blocked.unwrap().contains("restart"),
        "message must name the restart remedy"
    );

    // Stale-env worker: a job dispatched after the commit (new pin)
    // that lands on this still-old worker (spawn revision 1) must also
    // stop, even though its pin matches the settings file — the worker
    // itself would call the old endpoint with the old key.
    let stale_env = pin_mismatch(Some(changed.ai_revision));
    assert!(
        stale_env.is_some(),
        "new-pin job on a stale-env worker must stop before its first provider call"
    );
    assert_eq!(old_requests.try_recv().map_err(|_| ()).map(|_| 1).unwrap_or(0), 0);
    assert_eq!(new_requests.try_recv().map_err(|_| ()).map(|_| 1).unwrap_or(0), 0);
    let _ = owner;
    let _ = app;
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn ai_test_endpoint_probes_draft_without_saving(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let dir = laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .map(PathBuf::from)
        .expect("config dir");
    let backend = Arc::new(FakeBackend::new());
    let store = Arc::new(CredentialStore::with_backend(backend));
    let locator = fixture_locator(&dir);
    let server = app::standalone::credentials::serve(store.clone(), "http-token".into(), locator).expect("server");
    let before = settings_text(&dir);

    let (base_url, requests) = serve_responses(vec![
        (200, "application/json", chat_body("{\"ok\":true}")),
        (200, "text/event-stream", echo_step1()),
        (200, "text/event-stream", echo_final()),
    ]);

    let response = app
        .post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "provider": "custom",
            "model": "custom-model",
            "endpoint": format!("{base_url}/v1"),
            "api_key": "draft-secret-canary",
        }))
        .await;
    response
        .assert_ok()
        .assert_json_path("structured", "ok")
        .assert_json_path("tools", "ok");
    assert!(!response.text().contains("draft-secret-canary"));
    assert_eq!(settings_text(&dir), before, "probe must never persist a draft");
    let captured = requests.try_recv().expect("probe request");
    assert!(
        !captured.path.contains("draft-secret-canary"),
        "provider key must never enter the request URL/path: {}",
        captured.path
    );
    assert_eq!(
        captured.headers["authorization"].to_ascii_lowercase(),
        "bearer draft-secret-canary"
    );
    let _ = Duration::from_secs(1);
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn connection_test_distinguishes_unavailable_store_from_absent_key(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let dir = laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .map(PathBuf::from)
        .expect("config dir");
    let endpoint = "https://provider.example/v1";

    // Absent saved reference: generic no-key result.
    let absent = app
        .post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint,
        }))
        .await;
    absent
        .assert_ok()
        .assert_json_path("structured", "failed")
        .assert_json_path("structured_reason", "unauthorized");
    assert!(absent.text().contains("No API key is available"));

    // Persist a reference and file credential, then restart the credential
    // channel with the other backend selection.
    let installation = app::standalone::settings::ensure_installation(&dir)
        .expect("installation")
        .0
        .installation_id;
    let file_store = CredentialStore::open_server(&dir, Backend::File);
    let current = Settings::load(&dir).expect("settings");
    let mut sub = submission(AiProvider::Custom, "model-a", current.revision);
    sub.endpoint = Some(endpoint.into());
    sub.api_key = Some("stored-secret-canary".into());
    let saved = apply_submission(&dir, &installation, &file_store, sub).expect("save stored key");
    let reference = saved.preferences.credential_ref.expect("credential ref");
    let account = app::standalone::credentials::account_for(&installation, AiProvider::Custom, endpoint, &reference);
    let credential_path = dir.join("credentials").join(sha256_hex(account.as_bytes()));
    assert!(credential_path.exists());
    let marker_path = dir.join("server-credentials.json");
    let marker_bytes = std::fs::read(&marker_path).expect("marker bytes");

    let fake_os = Arc::new(FakeBackend::new());
    let mismatched = Arc::new(CredentialStore::with_server_backend(&dir, Backend::Os, fake_os.clone()));
    let locator = fixture_locator(&dir);
    let server = app::standalone::credentials::serve(mismatched, "http-token".into(), locator.clone())
        .expect("mismatched credential channel");
    let unavailable = app
        .post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint,
        }))
        .await;
    unavailable
        .assert_ok()
        .assert_json_path("structured", "unavailable")
        .assert_json_path("tools", "skipped")
        .assert_json_path("structured_reason", "service_unavailable");
    let unavailable_text = unavailable.text();
    assert!(
        !unavailable_text.contains("No API key is available"),
        "unavailable store must not collapse into absence: {unavailable_text}"
    );
    assert!(!unavailable_text.contains("stored-secret-canary"));
    assert!(!unavailable_text.contains(&dir.to_string_lossy().into_owned()));
    assert!(
        unavailable_text.to_ascii_lowercase().contains("restore"),
        "{unavailable_text}"
    );
    assert!(
        unavailable_text.to_ascii_lowercase().contains("remove"),
        "{unavailable_text}"
    );
    assert_eq!(fake_os.get_calls(), 0, "unselected backend must not be inspected");
    assert_eq!(std::fs::read(&marker_path).expect("marker unchanged"), marker_bytes);
    assert!(!settings_text(&dir).contains("stored-secret-canary"));
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn connection_test_missing_referenced_key_stays_absence(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let dir = laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .map(PathBuf::from)
        .expect("config dir");
    let endpoint = "https://provider.example/v1";
    let installation = app::standalone::settings::ensure_installation(&dir)
        .expect("installation")
        .0
        .installation_id;
    let file_store = CredentialStore::open_server(&dir, Backend::File);
    let current = Settings::load(&dir).expect("settings");
    let mut sub = submission(AiProvider::Custom, "model-a", current.revision);
    sub.endpoint = Some(endpoint.into());
    sub.api_key = Some("stored-secret-canary".into());
    let saved = apply_submission(&dir, &installation, &file_store, sub).expect("save stored key");
    let reference = saved.preferences.credential_ref.expect("credential ref");
    let account = app::standalone::credentials::account_for(&installation, AiProvider::Custom, endpoint, &reference);
    let credential_path = dir.join("credentials").join(sha256_hex(account.as_bytes()));
    std::fs::remove_file(&credential_path).expect("remove credential file");

    let ready = Arc::new(CredentialStore::open_server(&dir, Backend::File));
    assert!(ready.is_server_ready(), "file backend marker must match");
    assert_eq!(ready.get(&account).expect("readable missing key"), None);
    let locator = fixture_locator(&dir);
    let server =
        app::standalone::credentials::serve(ready, "http-token".into(), locator).expect("file credential channel");
    let missing = app
        .post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "provider": "custom",
            "model": "model-a",
            "endpoint": endpoint,
        }))
        .await;
    missing
        .assert_ok()
        .assert_json_path("structured", "failed")
        .assert_json_path("structured_reason", "unauthorized");
    assert!(missing.text().contains("No API key is available"));
    assert!(!missing.text().contains("stored-secret-canary"));
    server.stop();
    Ok(())
}

#[laravel::test(app = local_app)]
async fn ai_test_endpoint_rejects_bad_destination_and_key(app: Application) -> laravel::Result<()> {
    let owner = owner().await?;

    let bad_key = app
        .post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "provider": "openrouter",
            "model": "model-a",
            "api_key": "secret-canary\u{1}value",
        }))
        .await;
    bad_key.assert_status(422);
    assert!(
        !bad_key.text().contains("secret-canary"),
        "invalid key must never be echoed"
    );

    let bad_endpoint = app
        .post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "provider": "custom",
            "model": "model-a",
            "endpoint": "https://user:secret-canary@example.com/v1",
            "api_key": "draft-secret",
        }))
        .await;
    bad_endpoint.assert_status(422);
    assert!(!bad_endpoint.text().contains("secret-canary"));
    assert!(!bad_endpoint.text().contains("draft-secret"));

    let mismatch = app
        .post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .acting_as(&owner)
        .json(json!({
            "provider": "openai",
            "model": "model-a",
            "endpoint": "https://openrouter.ai/api/v1",
            "api_key": "draft-secret",
        }))
        .await;
    mismatch.assert_status(422);
    assert!(!mismatch.text().contains("draft-secret"));

    // Guests cannot probe (JSON callers get 401, not a login redirect).
    app.post("/admin/settings/ai-tests")
        .header("origin", ORIGIN)
        .json(json!({ "provider": "openrouter", "model": "model-a", "api_key": "x" }))
        .await
        .assert_status(401);

    Ok(())
}

#[test]
fn server_file_root_failure_is_serving_unavailable_with_recovery() {
    let dir = private_config_dir();
    let _ = init_settings(&dir);
    let endpoint = "https://provider.example/v1";
    let mut prefs = Settings::load(&dir).expect("settings");
    prefs.ai = Some(app::standalone::settings::AiPreferences {
        provider: AiProvider::Custom,
        model: "model-a".into(),
        endpoint: Some(endpoint.into()),
        effort: None,
        session_id: None,
        evaluation_timeout_seconds: 300,
        credential_ref: Some("stored-ref".into()),
    });
    prefs.write(&dir, prefs.revision).expect("settings write");
    let settings_before = settings_text(&dir);

    let root = dir.join("credentials");
    std::fs::create_dir(&root).expect("credentials root");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("loose root");
    }

    let store = CredentialStore::open_server(&dir, Backend::File);
    assert!(!store.is_server_ready());
    assert!(
        !store.server_startup_fatal(),
        "selected file root failure stays serving unavailable"
    );
    let account = app::standalone::credentials::account_for(INSTALLATION, AiProvider::Custom, endpoint, "stored-ref");
    let state = store.state(&account).expect("unavailable state");
    assert!(state.unavailable && !state.has_key);
    let recovery = state.recovery.expect("recovery copy");
    let lower = recovery.to_ascii_lowercase();
    assert!(lower.contains("directory"), "{recovery}");
    assert!(lower.contains("permissions"), "{recovery}");
    for forbidden in [dir.to_string_lossy().as_ref(), "stored-ref", "secret"] {
        assert!(!recovery.contains(forbidden), "recovery leaked {forbidden}: {recovery}");
    }
    assert!(matches!(store.get(&account), Err(CredentialError::Unavailable)));
    assert!(matches!(
        store.set(&account, "new-secret-canary", false),
        Err(CredentialError::Unavailable)
    ));
    assert!(matches!(store.delete(&account), Err(CredentialError::Unavailable)));
    assert!(!tree_contains_bytes(&dir, b"new-secret-canary"));
    assert_eq!(settings_text(&dir), settings_before, "stored reference retained");
    let settings = Settings::load(&dir).expect("settings");
    let env = ai_child_env(&settings, &store, INSTALLATION, Role::Queue);
    assert!(
        env.iter().all(|(name, _)| name != "AI_API_KEY"),
        "unavailable store disables AI without leaking: {env:?}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).expect("private root");
    }
    let reopened = CredentialStore::open_server(&dir, Backend::File);
    assert!(reopened.is_server_ready(), "restored private root becomes ready");
}

#[test]
fn orphan_credential_marker_is_cleaned_and_cleanup_failures_retry() {
    let dir = private_config_dir();
    let _ = init_settings(&dir);
    let marker = dir.join("server-credentials.json");
    let marker_bytes = serde_json::to_vec_pretty(&json!({ "version": 1, "backend": "file" })).expect("marker json");
    std::fs::write(&marker, marker_bytes).expect("orphan marker");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).expect("private marker");
    }
    let store = CredentialStore::open_server(&dir, Backend::File);
    assert!(store.is_server_ready());
    let state = store.state("cv-rust:store-status").expect("empty state");
    assert!(!state.unavailable && !state.has_key);
    assert!(!marker.exists(), "state probe removes an orphan marker");
    let switched = CredentialStore::with_server_backend(&dir, Backend::Os, Arc::new(FakeBackend::new()));
    assert!(
        switched.is_server_ready(),
        "orphan marker no longer blocks a backend switch"
    );

    // Cleanup failure is visible and retried; it never reports a false absence.
    let dir2 = private_config_dir();
    let _ = init_settings(&dir2);
    let marker2 = dir2.join("server-credentials.json");
    std::fs::write(
        &marker2,
        serde_json::to_vec_pretty(&json!({ "version": 1, "backend": "file" })).unwrap(),
    )
    .expect("orphan marker 2");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&marker2, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let store2 = CredentialStore::open_server(&dir2, Backend::File);
    assert!(store2.is_server_ready());
    std::fs::remove_file(&marker2).expect("remove marker file");
    std::fs::create_dir(&marker2).expect("block marker removal with directory");
    assert!(matches!(
        store2.state("cv-rust:store-status"),
        Err(CredentialError::Store)
    ));
    std::fs::remove_dir(&marker2).expect("unblock marker removal");
    let recovered = store2.state("cv-rust:store-status").expect("retry state");
    assert!(!recovered.unavailable);
    assert!(!marker2.exists(), "later state retries marker cleanup");
}

#[test]
fn superseded_credential_cleanup_failure_is_visible_and_retryable() {
    let dir = private_config_dir();
    let _ = init_settings(&dir);
    let store = CredentialStore::open_server(&dir, Backend::File);
    let endpoint = "https://provider.example/v1";
    let revision = Settings::load(&dir).expect("settings").revision;
    let mut first = submission(AiProvider::Custom, "model-a", revision);
    first.endpoint = Some(endpoint.into());
    first.api_key = Some("secret-cleanup-canary".into());
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save file credential");
    let account = app::standalone::credentials::account_for(
        INSTALLATION,
        AiProvider::Custom,
        endpoint,
        saved.preferences.credential_ref.as_deref().expect("reference"),
    );
    let marker = dir.join("server-credentials.json");
    assert!(marker.exists());
    std::fs::remove_file(&marker).expect("remove marker");
    std::fs::create_dir(&marker).expect("block marker retirement");

    let mut clear = submission(AiProvider::Custom, "model-b", saved.revision);
    clear.endpoint = Some(endpoint.into());
    clear.clear_key = true;
    let cleared = apply_submission(&dir, INSTALLATION, &store, clear).expect("settings commit stands");
    assert!(cleared.cleanup_pending, "delete failure is surfaced in outcome");
    assert_eq!(cleared.preferences.credential_ref, None);
    assert_eq!(store.get(&account).expect("secret removed"), None);
    assert!(marker.is_dir(), "failed marker retirement remains for retry");

    std::fs::remove_dir(&marker).expect("unblock marker retirement");
    let state = store.state("cv-rust:store-status").expect("state cleanup retry");
    assert!(!state.unavailable);
    assert!(!marker.exists(), "state pass clears the retired marker");
    let switched = CredentialStore::with_server_backend(&dir, Backend::Os, Arc::new(FakeBackend::new()));
    assert!(switched.is_server_ready(), "retired marker no longer blocks switching");
}
