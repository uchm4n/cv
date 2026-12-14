use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::StandaloneError;
use super::control::{GENERATIONS_DIR, valid_generation_id};
use super::settings;

pub const HANDOFF_DIR: &str = "handoff";
const TICKET_BYTES: usize = 32;
const TICKET_TTL_SECS: u64 = 60;
const RECORD_VERSION: u32 = 1;
const MAX_TICKET_LEN: usize = 128;
const MAX_RECORD_BYTES: usize = 16 * 1024;

/// Fixed browser destinations a launch ticket may select. The path is
/// chosen by the server from this enum only — never from input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Dashboard,
    Cv,
    Settings,
}

impl Destination {
    pub fn path(self) -> &'static str {
        match self {
            Destination::Dashboard => "/admin",
            Destination::Cv => "/",
            Destination::Settings => "/admin/settings",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Destination::Dashboard => "dashboard",
            Destination::Cv => "cv",
            Destination::Settings => "settings",
        }
    }

    fn from_slug(slug: &str) -> Option<Self> {
        match slug {
            "dashboard" => Some(Destination::Dashboard),
            "cv" => Some(Destination::Cv),
            "settings" => Some(Destination::Settings),
            _ => None,
        }
    }
}

/// On-disk ticket record. Only the ticket hash is persisted — the raw
/// ticket exists solely in the issued URL fragment.
#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    hash: String,
    target: String,
    generation: String,
    expires_at: u64,
}

/// Issue a one-use ticket for `target` in `generation`, returning the
/// loopback launch URL with the raw ticket in its fragment (never the
/// query string, so it cannot reach server logs through the request URI).
pub fn issue(target: Destination, generation: &str) -> Result<url::Url, StandaloneError> {
    // The config root comes from the supervisor-resolved location
    // (`STANDALONE_CONFIG_DIR`, handed to children from `Paths.config`),
    // never from rediscovering account roots: a supervisor booted with
    // explicit roots must issue into its own generations tree.
    let config = config_dir()?;
    let dir = super::control::generation_dir(&config, generation)?;
    let authority = serving_authority(&dir)?;
    issue_at(&config, &authority, target, generation)
}

pub fn issue_at(
    config: &Path,
    authority: &str,
    target: Destination,
    generation: &str,
) -> Result<url::Url, StandaloneError> {
    issue_record(
        config,
        authority,
        target,
        generation,
        now_secs().saturating_add(TICKET_TTL_SECS),
    )
    .map(|(url, _)| url)
}

/// Issue a ticket and persist its script-free redirect document
/// (`<hash>.html`, meta-refresh to the launch URL, no scripts, no
/// referrer). The OS receives only this local file path — the bearer
/// URL itself never reaches any OS dispatch, helper argv, or URL
/// handler template. The document is created exclusively, owner-only,
/// and purged on exchange, expiry, revocation, and boot sweep.
pub fn issue_html_at(
    config: &Path,
    authority: &str,
    target: Destination,
    generation: &str,
) -> Result<PathBuf, StandaloneError> {
    let (url, hash) = issue_record(
        config,
        authority,
        target,
        generation,
        now_secs().saturating_add(TICKET_TTL_SECS),
    )?;
    let dir = handoff_dir(config, generation)?;
    let path = dir.join(format!("{hash}.html"));
    write_exclusive_html(&path, url.as_str())?;
    Ok(path)
}

/// Write an allowlisted redirect document under a caller-chosen stem
/// (used for the non-secret login target, which has no ticket hash).
pub fn write_redirect_html(
    config: &Path,
    generation: &str,
    target_url: &str,
    stem: &str,
) -> Result<PathBuf, StandaloneError> {
    let dir = handoff_dir(config, generation)?;
    settings::ensure_private_dir(&dir)?;
    let path = dir.join(format!("{stem}.html"));
    write_exclusive_html(&path, target_url)?;
    Ok(path)
}

fn write_exclusive_html(path: &Path, target_url: &str) -> Result<(), StandaloneError> {
    if target_url.contains(['"', '<', '>', '\n', '\r']) {
        return Err(StandaloneError::InvalidHandoff);
    }
    let html = format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\">\
         <meta name=\"referrer\" content=\"no-referrer\">\
         <meta http-equiv=\"refresh\" content=\"0; url={target_url}\">\
         <title>CV</title></head><body></body></html>\n"
    );
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(StandaloneError::Io)?;
    file.write_all(html.as_bytes()).map_err(StandaloneError::Io)?;
    file.sync_all().map_err(StandaloneError::Io)
}

fn issue_record(
    config: &Path,
    authority: &str,
    target: Destination,
    generation: &str,
    expires_at: u64,
) -> Result<(url::Url, String), StandaloneError> {
    let mut url =
        url::Url::parse(&format!("http://{authority}/local/launch")).map_err(|_| StandaloneError::InvalidHandoff)?;
    if url.authority() != authority {
        return Err(StandaloneError::InvalidHandoff);
    }

    let dir = handoff_dir(config, generation)?;
    settings::ensure_private_dir(&dir)?;
    purge_expired(&dir, now_secs());

    let mut bytes = [0u8; TICKET_BYTES];
    getrandom::fill(&mut bytes).map_err(|_| StandaloneError::InvalidHandoff)?;
    let ticket = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let hash = hash_ticket(&ticket);

    let record = Record {
        version: RECORD_VERSION,
        hash: hash.clone(),
        target: target.slug().to_owned(),
        generation: generation.to_owned(),
        expires_at,
    };
    let mut payload = serde_json::to_vec(&record).map_err(|_| StandaloneError::InvalidHandoff)?;
    payload.push(b'\n');
    settings::write_private_atomic(&dir.join(format!("{hash}.json")), &payload)?;

    url.set_fragment(Some(&ticket));
    Ok((url, hash))
}

/// Consume a ticket exactly once for `generation`. The ticket file is
/// atomically claimed by rename before it is read, so concurrent or
/// repeated redemptions can succeed at most once, and a claimed ticket
/// is always destroyed — even when expired, mistargeted, or stale.
pub fn consume(ticket: &str, generation: &str) -> Result<Destination, StandaloneError> {
    let config = config_dir()?;
    consume_at(&config, ticket, generation)
}

pub fn consume_at(config: &Path, ticket: &str, generation: &str) -> Result<Destination, StandaloneError> {
    if ticket.is_empty()
        || ticket.len() > MAX_TICKET_LEN
        || !ticket
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(StandaloneError::InvalidHandoff);
    }
    let dir = handoff_dir(config, generation)?;
    purge_expired(&dir, now_secs());

    let hash = hash_ticket(ticket);
    let claimed = dir.join(format!("{hash}.claimed-{}.json", random_suffix()?));
    std::fs::rename(dir.join(format!("{hash}.json")), &claimed).map_err(|_| StandaloneError::InvalidHandoff)?;

    let result = read_claimed(&claimed, &hash, generation);
    let _ = std::fs::remove_file(&claimed);
    // The bearer redirect document dies with its ticket, win or lose.
    let _ = std::fs::remove_file(dir.join(format!("{hash}.html")));
    result
}

/// Revoke every outstanding ticket for `generation` (lock and password
/// transitions). Claimed records belong to an in-flight redemption and
/// are left to their owner; everything else unissued is destroyed.
pub fn revoke_all_at(config: &Path, generation: &str) -> Result<(), StandaloneError> {
    let dir = handoff_dir(config, generation)?;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(());
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_html = name.ends_with(".html");
        if (!name.ends_with(".json") && !is_html) || name.contains(".claimed-") {
            continue;
        }
        let _ = std::fs::remove_file(entry.path());
    }
    Ok(())
}

/// Boot sweep after a crash/restart: bearer redirect documents from
/// dead generations can never be redeemed again (tickets are scoped
/// to their serving generation), so every `*.html` under every
/// generation's handoff directory is destroyed. Ticket records are
/// left to the normal expiry purge.
pub fn purge_all_handoff_html(config: &Path) {
    let generations = config.join(GENERATIONS_DIR);
    let Ok(entries) = std::fs::read_dir(&generations) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let generation = entry.file_name().to_string_lossy().into_owned();
        if !valid_generation_id(&generation) {
            continue;
        }
        let Ok(dir) = handoff_dir(config, &generation) else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for file in files.filter_map(Result::ok) {
            if file.file_name().to_string_lossy().ends_with(".html") {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

fn read_claimed(path: &Path, hash: &str, generation: &str) -> Result<Destination, StandaloneError> {
    let invalid = || StandaloneError::InvalidHandoff;
    let metadata = std::fs::symlink_metadata(path).map_err(|_| invalid())?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| invalid())?
        .take((MAX_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(invalid());
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if record.version != RECORD_VERSION || record.hash != hash || record.generation != generation {
        return Err(invalid());
    }
    if record.expires_at <= now_secs() {
        return Err(invalid());
    }
    Destination::from_slug(&record.target).ok_or_else(invalid)
}

fn handoff_dir(config: &Path, generation: &str) -> Result<PathBuf, StandaloneError> {
    if !valid_generation_id(generation) {
        return Err(StandaloneError::InvalidHandoff);
    }
    Ok(config.join(GENERATIONS_DIR).join(generation).join(HANDOFF_DIR))
}

fn config_dir() -> Result<PathBuf, StandaloneError> {
    if let Some(dir) = std::env::var_os("STANDALONE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(super::Roots::discover()?.config)
}

/// The serving HTTP authority recorded in the generation status the
/// supervisor published after validated readiness.
fn serving_authority(generation_dir: &Path) -> Result<String, StandaloneError> {
    let path = generation_dir.join(super::control::STATUS_FILE);
    let metadata = std::fs::symlink_metadata(&path).map_err(|_| StandaloneError::InvalidHandoff)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 64 * 1024 {
        return Err(StandaloneError::InvalidHandoff);
    }
    let text = std::fs::read_to_string(&path).map_err(|_| StandaloneError::InvalidHandoff)?;
    let status: serde_json::Value = serde_json::from_str(&text).map_err(|_| StandaloneError::InvalidHandoff)?;
    let port = status
        .pointer("/ports/http")
        .and_then(serde_json::Value::as_u64)
        .ok_or(StandaloneError::InvalidHandoff)?;
    let port = u16::try_from(port).map_err(|_| StandaloneError::InvalidHandoff)?;
    Ok(format!("127.0.0.1:{port}"))
}

fn purge_expired(dir: &Path, now: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") || name.contains(".claimed-") {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_RECORD_BYTES as u64 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(record) = serde_json::from_slice::<Record>(&bytes)
            && record.expires_at <= now
        {
            let _ = std::fs::remove_file(&path);
            // The companion document path derives from the validated
            // record **filename** (a bare 64-hex stem in this
            // directory), never from the unchecked on-disk
            // `record.hash`, which could otherwise point deletion
            // outside the handoff directory.
            if let Some(stem) = name.strip_suffix(".json")
                && stem.len() == 64
                && stem
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            {
                let _ = std::fs::remove_file(dir.join(format!("{stem}.html")));
            }
        }
    }
}

fn hash_ticket(ticket: &str) -> String {
    Sha256::digest(ticket.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn random_suffix() -> Result<String, StandaloneError> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|_| StandaloneError::InvalidHandoff)?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERATION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const AUTHORITY: &str = "127.0.0.1:7000";

    fn raw_ticket(url: &url::Url) -> String {
        url.fragment().expect("fragment").to_owned()
    }

    #[test]
    fn issue_consume_round_trip_returns_fixed_destination() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");

        for (destination, path) in [
            (Destination::Dashboard, "/admin"),
            (Destination::Cv, "/"),
            (Destination::Settings, "/admin/settings"),
        ] {
            assert_eq!(destination.path(), path);
            let url = issue_at(&config, AUTHORITY, destination, GENERATION).expect("issue");
            assert!(url.query().is_none());
            let consumed = consume_at(&config, &raw_ticket(&url), GENERATION).expect("consume");
            assert_eq!(consumed, destination);
        }
    }

    #[test]
    fn raw_ticket_is_never_persisted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let url = issue_at(&config, AUTHORITY, Destination::Dashboard, GENERATION).expect("issue");
        let raw = raw_ticket(&url);

        let handoff = handoff_dir(&config, GENERATION).expect("dir");
        let mut persisted = String::new();
        for entry in std::fs::read_dir(&handoff).expect("handoff entries") {
            let entry = entry.expect("entry");
            persisted.push_str(&entry.file_name().to_string_lossy());
            persisted.push_str(&std::fs::read_to_string(entry.path()).expect("record"));
        }
        assert!(!persisted.contains(&raw), "only the ticket hash may be persisted");
        assert!(persisted.contains(&hash_ticket(&raw)));
    }

    #[test]
    fn ticket_is_single_use_under_concurrency() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let url = issue_at(&config, AUTHORITY, Destination::Dashboard, GENERATION).expect("issue");
        let raw = raw_ticket(&url);

        let successes = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let raw = raw.clone();
                    let config = config.clone();
                    scope.spawn(move || consume_at(&config, &raw, GENERATION).is_ok())
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("thread"))
                .filter(|ok| *ok)
                .count()
        });
        assert_eq!(successes, 1);
        assert!(consume_at(&config, &raw, GENERATION).is_err());
    }

    #[test]
    fn expired_previous_generation_and_tampered_tickets_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");

        let (expired, _) = issue_record(
            &config,
            AUTHORITY,
            Destination::Cv,
            GENERATION,
            now_secs().saturating_sub(1),
        )
        .expect("issue expired");
        assert!(consume_at(&config, &raw_ticket(&expired), GENERATION).is_err());

        let url = issue_at(&config, AUTHORITY, Destination::Cv, GENERATION).expect("issue");
        let raw = raw_ticket(&url);
        assert!(consume_at(&config, &raw, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").is_err());
        // The wrong-generation attempt did not touch this generation's ticket.
        assert_eq!(consume_at(&config, &raw, GENERATION).expect("consume"), Destination::Cv);

        let url = issue_at(&config, AUTHORITY, Destination::Cv, GENERATION).expect("issue");
        let mut tampered = raw_ticket(&url);
        let last = tampered.pop().expect("ticket char");
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(consume_at(&config, &tampered, GENERATION).is_err());
    }

    #[test]
    fn html_handoff_file_is_exclusive_and_purged_everywhere() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");

        let html_path = issue_html_at(&config, AUTHORITY, Destination::Dashboard, GENERATION).expect("html issue");
        let text = std::fs::read_to_string(&html_path).expect("html read");
        assert!(text.contains("http-equiv=\"refresh\""), "{text}");
        assert!(!text.contains("<script"), "{text}");
        assert!(text.contains(&format!("http://{AUTHORITY}/local/launch#")), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&html_path).expect("meta").permissions().mode() & 0o777,
                0o600,
                "handoff html is owner-only"
            );
        }
        let ticket = text
            .split('#')
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("ticket")
            .to_owned();

        // Exchange purges the bearer file.
        assert_eq!(
            consume_at(&config, &ticket, GENERATION).expect("consume"),
            Destination::Dashboard
        );
        assert!(!html_path.exists(), "purged on exchange");

        // Lock revocation purges bearer files.
        let second = issue_html_at(&config, AUTHORITY, Destination::Cv, GENERATION).expect("second html");
        revoke_all_at(&config, GENERATION).expect("revoke");
        assert!(!second.exists(), "purged on revocation");

        // Boot sweep (crash restart) removes bearer files from every
        // generation while leaving ticket records untouched.
        let third = issue_html_at(&config, AUTHORITY, Destination::Cv, GENERATION).expect("third html");
        let record = third.with_extension("json");
        assert!(record.exists());
        purge_all_handoff_html(&config);
        assert!(!third.exists(), "purged on boot sweep");
        assert!(record.exists(), "ticket records are not swept");
    }

    #[test]
    fn expired_purge_never_deletes_outside_handoff_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let handoff = handoff_dir(&config, GENERATION).expect("dir");
        std::fs::create_dir_all(&handoff).expect("handoff dir");

        // Sentinel outside the handoff directory, reachable only via
        // a traversal hash field ("../../../sentinel.html" resolves
        // from config/generations/<gen>/handoff to config/).
        let sentinel = config.join("sentinel.html");
        std::fs::write(&sentinel, b"precious").expect("sentinel");
        let write_record = |file_stem: &str, hash: &str, expires_at: u64| {
            let record = Record {
                version: RECORD_VERSION,
                hash: hash.to_string(),
                target: "cv".to_string(),
                generation: GENERATION.to_string(),
                expires_at,
            };
            let mut bytes = serde_json::to_vec(&record).expect("record");
            bytes.push(b'\n');
            std::fs::write(handoff.join(format!("{file_stem}.json")), bytes).expect("record file");
        };
        // Malicious expired record: hash points outside the handoff dir.
        write_record(&"a".repeat(64), "../../../sentinel", 1);
        // Unrelated files that must survive any purge.
        let unrelated_html = handoff.join("unrelated.html");
        std::fs::write(&unrelated_html, b"keep").expect("unrelated html");
        let unrelated_json = handoff.join("other.json");
        std::fs::write(&unrelated_json, b"{}").expect("unrelated json");

        // Legitimate expired pair: hash == record filename stem.
        let legit_stem = "b".repeat(64);
        write_record(&legit_stem, &legit_stem, 1);
        let legit_html = handoff.join(format!("{legit_stem}.html"));
        std::fs::write(&legit_html, b"expired").expect("legit html");
        write_record(&"c".repeat(64), &"c".repeat(64), u64::MAX);
        let fresh_html = handoff.join(format!("{}.html", "c".repeat(64)));
        std::fs::write(&fresh_html, b"fresh").expect("fresh html");

        purge_expired(&handoff, now_secs());

        assert_eq!(
            std::fs::read(&sentinel).expect("sentinel survives"),
            b"precious",
            "record.hash must never direct deletion outside the handoff dir"
        );
        assert!(unrelated_html.exists(), "unrelated html untouched");
        assert!(unrelated_json.exists(), "unrelated json untouched");
        assert!(!legit_html.exists(), "legitimate expired companion removed");
        assert!(
            !handoff.join(format!("{legit_stem}.json")).exists(),
            "legitimate expired record removed"
        );
        assert!(fresh_html.exists(), "unexpired companion untouched");
    }
}
