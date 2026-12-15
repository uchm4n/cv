#![cfg(feature = "standalone")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use app::config::services::{AiProvider, RuntimePaths};
use app::models::User;
use app::standalone::credentials::{
    AiSubmission, CredentialOps, CredentialStore, FakeBackend, KeyStorage, ai_child_env, apply_submission,
    current_ai_revision, pin_mismatch,
};
use app::standalone::settings::Settings;
use app::standalone::supervisor::Role;
use laravel::db;
use laravel::testing::prelude::*;
use serde_json::json;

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
        api_key: None,
        clear_key: false,
        allow_session: false,
        expected_revision: revision,
    }
}

fn settings_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("settings.json")).expect("settings json")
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
    let saved = apply_submission(&dir, INSTALLATION, &store, first).expect("save first");
    let settings = Settings::load(&dir).expect("settings");
    let queue_env = ai_child_env(&settings, &store, INSTALLATION, Role::Queue);
    let joined = queue_env
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("old-key-canary"), "{joined}");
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
    assert_eq!(
        captured.headers["authorization"].to_ascii_lowercase(),
        "bearer draft-secret-canary"
    );
    let _ = Duration::from_secs(1);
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
