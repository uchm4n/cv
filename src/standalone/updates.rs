use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::settings::{Settings, write_private_atomic};
use super::update_install::Install;

pub const UPDATES_FILE: &str = "updates.json";
const STATE_VERSION: u32 = 1;
const DAY_SECONDS: i64 = 86_400;
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_RETRY_SECONDS: i64 = 7 * DAY_SECONDS;

pub type ReleaseKey = [u64; 3];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub id: String,
    pub version: String,
    pub asset: String,
    pub sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
#[error("update failed: {self:?}")]
pub enum Failure {
    Check,
    Network,
    Integrity,
    Package,
    Location,
    Backup,
    Install,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading {
        id: String,
        received: u64,
        total: Option<u64>,
    },
    Ready(Stage),
    Failed(Failure),
    Installing {
        install: Install,
        helper_pid: u32,
        helper_started: u64,
    },
    Installed {
        id: String,
        version: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DownloadJob {
    pub slug: String,
    pub target: Target,
    pub version: String,
}

/// A release target. `asset_name()` values are the exact packaging contract
/// Task 5 (`packaging/package.py`) must produce verbatim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    MacArm64,
    MacX64,
    WindowsX64,
    LinuxX64,
    LinuxArm64,
}

impl Target {
    pub(super) const ALL: [Self; 5] = [
        Self::MacArm64,
        Self::MacX64,
        Self::WindowsX64,
        Self::LinuxX64,
        Self::LinuxArm64,
    ];

    pub const fn asset_name(self) -> &'static str {
        match self {
            Self::MacArm64 => "cv-macos-arm64.zip",
            Self::MacX64 => "cv-macos-x64.zip",
            Self::WindowsX64 => "cv-windows-x64.exe",
            Self::LinuxX64 => "cv-linux-x64",
            Self::LinuxArm64 => "cv-linux-arm64",
        }
    }

    pub(super) fn is_mac(self) -> bool {
        matches!(self, Self::MacArm64 | Self::MacX64)
    }

    pub fn current() -> Option<Self> {
        if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
            Some(Self::MacArm64)
        } else if cfg!(target_os = "macos") && cfg!(target_arch = "x86_64") {
            Some(Self::MacX64)
        } else if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
            Some(Self::WindowsX64)
        } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
            Some(Self::LinuxX64)
        } else if cfg!(target_os = "linux") && cfg!(target_arch = "aarch64") {
            Some(Self::LinuxArm64)
        } else {
            None
        }
    }
}

/// One GitHub release asset as reported by the API. Only `name` is ever
/// consulted; `browser_download_url` is deliberately ignored so a hostile
/// or surprised API payload can never steer the download link.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    #[serde(default)]
    pub browser_download_url: Option<String>,
}

/// The subset of a GitHub release object the update policy reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// A newer stable release the user may act on manually. Links are built
/// locally from the validated repository slug, tag, and exact asset name;
/// no server-supplied URL is ever trusted verbatim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateNotice {
    pub version: String,
    pub notes_url: String,
    pub download_url: String,
}

/// Persisted update-check state (`updates.json` in the config root).
/// Kept out of `settings.json` so background attempts never churn the
/// settings revision the web forms are bound to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateState {
    #[serde(default)]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<UpdateNotice>,
    #[serde(default)]
    pub phase: Phase,
    /// Confirmed-install cleanup record, kept until every generated file of
    /// that attempt is gone. Defaults for older state files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<Install>,
}

impl UpdateState {
    /// Whether the stored phase blocks a new update check/transfer. Once a
    /// confirmed install's cleanup completes, `Installed` becomes checkable
    /// again (and a new check replaces it with Checking/Idle).
    pub(super) fn checks_blocked(&self) -> bool {
        match &self.phase {
            Phase::Checking | Phase::Downloading { .. } | Phase::Ready(_) | Phase::Installing { .. } => true,
            Phase::Installed { .. } => self.cleanup.is_some(),
            Phase::Idle | Phase::Failed(_) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    /// No valid repository slug is configured; updates are unavailable.
    Unavailable,
    /// The user opted out; no request was made.
    Disabled,
    /// The 24 h background interval has not elapsed.
    NotDue,
    /// A server retry deadline is still in the future (manual included).
    RetryAfter,
    /// The server rate-limited the check; a retry deadline was persisted.
    RateLimited,
    /// The check failed silently (offline, timeout, malformed payload).
    Failed,
    /// The check completed; carries the selected notice, if any.
    Checked(Option<UpdateNotice>),
}

/// Whether a background check may run now: enabled, first attempt, or at
/// least 24 h since the last attempt. A clock that moved backwards is
/// never due, so a shifted clock cannot trigger a busy retry loop.
pub fn due(now: i64, last_attempt: Option<i64>, enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    match last_attempt {
        None => true,
        Some(last) => now >= last && now.saturating_sub(last) >= DAY_SECONDS,
    }
}

/// Validate an `<owner>/<repo>` slug shape. Anything else (URLs, extra
/// segments, traversal) is rejected before it can reach a request URL.
pub fn validate_slug(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (owner, repo) = raw.split_once('/')?;
    if repo.contains('/') || !valid_slug_part(owner) || !valid_slug_part(repo) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn valid_slug_part(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= 100
        && part != "."
        && part != ".."
        && !part.starts_with('.')
        && !part.ends_with('.')
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// The configured release repository: the slug baked into release builds
/// (`CV_RELEASE_REPOSITORY` at compile time) wins, then a runtime value
/// the caller supplies (supervisor process env, or the `RuntimePaths`
/// section in web children). Unset or malformed means unavailable.
pub fn compiled_repository() -> Option<String> {
    option_env!("CV_RELEASE_REPOSITORY").and_then(validate_slug)
}

pub(super) fn download_repository() -> Option<String> {
    let compiled = compiled_repository();
    #[cfg(any(test, debug_assertions))]
    {
        // Debug/test builds may point the fixture supervisor at a local
        // repository slug; release builds retain the compiled-only gate.
        let runtime = std::env::var("CV_RELEASE_REPOSITORY").ok();
        compiled.or_else(|| runtime.as_deref().and_then(validate_slug)).or({
            #[cfg(test)]
            {
                validate_slug("owner/cv")
            }
            #[cfg(not(test))]
            {
                None
            }
        })
    }
    #[cfg(not(any(test, debug_assertions)))]
    {
        compiled
    }
}

pub fn configured_repository(runtime: Option<&str>) -> Option<String> {
    compiled_repository().or_else(|| runtime.and_then(validate_slug))
}

pub fn repository() -> Option<String> {
    configured_repository(std::env::var("CV_RELEASE_REPOSITORY").ok().as_deref()).or({
        #[cfg(test)]
        {
            validate_slug("owner/cv")
        }
        #[cfg(not(test))]
        {
            None
        }
    })
}

/// Canonical GitHub release page for a failed update's manual Download CV
/// action, built only from validated repository/version data.
pub(super) fn release_page_for(state: &UpdateState, version: &str) -> Option<String> {
    let tag = format!("v{version}");
    if let Some(notice) = state.notice.as_ref()
        && notice.version == version
        && let Some(slug) = slug_from_release_url(&notice.notes_url, &tag)
    {
        return Some(format!("https://github.com/{slug}/releases/tag/{tag}"));
    }
    let slug = repository()?;
    stable_version(version)?;
    Some(format!("https://github.com/{slug}/releases/tag/{tag}"))
}

pub fn current_version() -> Option<semver::Version> {
    semver::Version::parse(env!("CARGO_PKG_VERSION")).ok()
}

pub fn release_key(version: &str) -> Option<ReleaseKey> {
    let version = stable_version(version)?;
    Some([version.major, version.minor, version.patch])
}

fn stable_version(version: &str) -> Option<semver::Version> {
    let version = semver::Version::parse(version).ok()?;
    (version.pre.is_empty() && version.build.is_empty()).then_some(version)
}

fn slug_from_release_url(html_url: &str, tag: &str) -> Option<String> {
    let url = url::Url::parse(html_url).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    if segments.len() != 5 || segments[2] != "releases" || segments[3] != "tag" || segments[4] != tag {
        return None;
    }
    validate_slug(&format!("{}/{}", segments[0], segments[1]))
}

/// Select an update notice from a release payload: published, stable,
/// `v<semver>` strictly newer than the installed version, carrying the
/// exact asset for `target`. Links are rebuilt locally from the
/// validated repository in the canonical tag URL; server-supplied asset
/// URLs are never used. Any deviation fails closed to `None`.
pub fn select(current: &semver::Version, target: Target, release: &Release) -> Option<UpdateNotice> {
    if release.draft || release.prerelease {
        return None;
    }
    if !release.assets.iter().any(|asset| asset.name == target.asset_name()) {
        return None;
    }
    let version = release.tag_name.strip_prefix('v')?;
    let slug = slug_from_release_url(release.html_url.as_deref()?, &release.tag_name)?;
    canonical_notice(version, &slug, current, target)
}

/// Dismissal hides the prompt, but only the cached version identifies the update.
pub fn available_notice(
    state: &UpdateState,
    slug: &str,
    current: &semver::Version,
    target: Target,
) -> Option<UpdateNotice> {
    let version = &state.notice.as_ref()?.version;
    canonical_notice(version, slug, current, target)
}

pub(super) fn newer_stable(version: &str, current: &semver::Version) -> bool {
    stable_version(version).is_some_and(|version| version > *current)
}

pub(super) fn canonical_notice(
    version: &str,
    slug: &str,
    current: &semver::Version,
    target: Target,
) -> Option<UpdateNotice> {
    let slug = validate_slug(slug)?;
    if !newer_stable(version, current) {
        return None;
    }
    Some(UpdateNotice {
        version: version.to_string(),
        notes_url: format!("https://github.com/{slug}/releases/tag/v{version}"),
        download_url: format!(
            "https://github.com/{slug}/releases/download/v{version}/{}",
            target.asset_name()
        ),
    })
}

static STATE_LOCK: Mutex<()> = Mutex::new(());

fn state_guard() -> MutexGuard<'static, ()> {
    STATE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn load_state_unlocked(config: &Path) -> UpdateState {
    let text = match std::fs::read_to_string(config.join(UPDATES_FILE)) {
        Ok(text) => text,
        Err(_) => return UpdateState::default(),
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_state_unlocked(config: &Path, state: &UpdateState) -> io::Result<()> {
    let mut stored = state.clone();
    stored.version = STATE_VERSION;
    let mut bytes = serde_json::to_vec_pretty(&stored)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "update state is invalid"))?;
    bytes.push(b'\n');
    write_private_atomic(&config.join(UPDATES_FILE), &bytes)
}

pub fn load_state(config: &Path) -> UpdateState {
    let _guard = state_guard();
    load_state_unlocked(config)
}

pub fn save_state(config: &Path, state: &UpdateState) -> io::Result<()> {
    let _guard = state_guard();
    save_state_unlocked(config, state)
}

pub(super) fn begin_download(config: &Path, key: ReleaseKey, id: &str) -> io::Result<Option<DownloadJob>> {
    let _guard = state_guard();
    if !settings_enabled(config) {
        return Ok(None);
    }
    let Some(slug) = download_repository() else {
        return Ok(None);
    };
    let Some(current) = current_version() else {
        return Ok(None);
    };
    let Some(target) = Target::current() else {
        return Ok(None);
    };
    let mut state = load_state_unlocked(config);
    let Some(notice) = available_notice(&state, &slug, &current, target) else {
        return Ok(None);
    };
    if release_key(&notice.version) != Some(key) {
        return Ok(None);
    }
    if !retry_allows(&state, now_secs()) {
        return Ok(None);
    }
    if !matches!(state.phase, Phase::Idle | Phase::Failed(_)) {
        return Ok(None);
    }
    state.phase = Phase::Downloading {
        id: id.to_owned(),
        received: 0,
        total: None,
    };
    state.dismissed_version = None;
    save_state_unlocked(config, &state)?;
    Ok(Some(DownloadJob {
        slug,
        target,
        version: notice.version,
    }))
}

pub(super) fn download_authorized(config: &Path, key: ReleaseKey, id: &str, version: &str) -> bool {
    let _guard = state_guard();
    if !settings_enabled(config) {
        return false;
    }
    let Some(slug) = download_repository() else {
        return false;
    };
    let Some(current) = current_version() else {
        return false;
    };
    let Some(target) = Target::current() else {
        return false;
    };
    let state = load_state_unlocked(config);
    let Some(notice) = available_notice(&state, &slug, &current, target) else {
        return false;
    };
    if notice.version != version || release_key(&notice.version) != Some(key) {
        return false;
    }
    retry_allows(&state, now_secs()) && matches!(&state.phase, Phase::Downloading { id: active, .. } if active == id)
}

pub(super) fn save_download_progress(config: &Path, id: &str, received: u64, total: Option<u64>) -> io::Result<bool> {
    let _guard = state_guard();
    let mut state = load_state_unlocked(config);
    if !matches!(&state.phase, Phase::Downloading { id: active, .. } if active == id) {
        return Ok(false);
    }
    state.phase = Phase::Downloading {
        id: id.to_owned(),
        received,
        total,
    };
    save_state_unlocked(config, &state)?;
    Ok(true)
}

pub(super) fn finish_download(config: &Path, id: &str, stage: Stage) -> io::Result<bool> {
    let _guard = state_guard();
    let mut state = load_state_unlocked(config);
    if !matches!(&state.phase, Phase::Downloading { id: active, .. } if active == id) {
        return Ok(false);
    }
    state.phase = Phase::Ready(stage);
    save_state_unlocked(config, &state)?;
    Ok(true)
}

pub(super) fn fail_download(config: &Path, id: &str, failure: Failure) -> io::Result<bool> {
    let _guard = state_guard();
    let mut state = load_state_unlocked(config);
    if !matches!(&state.phase, Phase::Downloading { id: active, .. } if active == id) {
        return Ok(false);
    }
    state.phase = Phase::Failed(failure);
    save_state_unlocked(config, &state)?;
    Ok(true)
}

pub(super) fn cancel_download(config: &Path, id: &str) -> io::Result<bool> {
    let _guard = state_guard();
    let mut state = load_state_unlocked(config);
    if !matches!(&state.phase, Phase::Downloading { id: active, .. } if active == id) {
        return Ok(false);
    }
    state.phase = Phase::Idle;
    save_state_unlocked(config, &state)?;
    Ok(true)
}

pub(super) fn recover_on_boot(config: &Path, exe: &Path) -> io::Result<()> {
    let _guard = state_guard();
    let mut state = load_state_unlocked(config);
    let mut changed = false;
    match state.phase.clone() {
        Phase::Checking => {
            state.phase = Phase::Idle;
            changed = true;
        }
        Phase::Downloading { id, .. } => {
            remove_abandoned_partial(exe, &id);
            state.phase = Phase::Idle;
            changed = true;
        }
        Phase::Ready(stage) => {
            if let Some(failure) = ready_failure(&state, &stage, exe) {
                remove_abandoned_partial(exe, &stage.id);
                state.phase = Phase::Failed(failure);
                changed = true;
            }
        }
        Phase::Idle | Phase::Failed(_) | Phase::Installing { .. } | Phase::Installed { .. } => {}
    }
    if changed {
        save_state_unlocked(config, &state)?;
    }
    Ok(())
}

fn ready_failure(state: &UpdateState, stage: &Stage, exe: &Path) -> Option<Failure> {
    let Some(target) = Target::current() else {
        return Some(Failure::Location);
    };
    let Some(current) = current_version() else {
        return Some(Failure::Integrity);
    };
    let Some(slug) = download_repository() else {
        return Some(Failure::Integrity);
    };
    let Some(notice) = available_notice(state, &slug, &current, target) else {
        return Some(Failure::Integrity);
    };
    if notice.version != stage.version {
        return Some(Failure::Integrity);
    }
    match super::update_download::verify_staged(exe, target, stage) {
        Ok(_) => None,
        Err(Failure::Location) => Some(Failure::Integrity),
        Err(failure) => Some(failure),
    }
}

fn remove_abandoned_partial(exe: &Path, id: &str) {
    let Some(target) = Target::current() else {
        return;
    };
    let Ok(dir) = super::update_download::stage_dir(exe, target, id) else {
        return;
    };
    let Ok(meta) = std::fs::symlink_metadata(&dir) else {
        return;
    };
    if meta.is_dir() && !meta.file_type().is_symlink() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The notice to surface: the selected one unless the user dismissed
/// exactly that version (a newer version surfaces again).
pub fn visible_notice(state: &UpdateState) -> Option<UpdateNotice> {
    let notice = state.notice.as_ref()?;
    if state.dismissed_version.as_deref() == Some(notice.version.as_str()) {
        return None;
    }
    let dismissed = state
        .dismissed_version
        .as_deref()
        .map(semver::Version::parse)
        .transpose()
        .ok()
        .flatten();
    if let (Some(dismissed), Ok(notice_version)) = (dismissed, semver::Version::parse(&notice.version))
        && dismissed >= notice_version
    {
        return None;
    }
    Some(notice.clone())
}

/// Dismiss the currently selected notice only when the caller named its
/// version.
pub fn dismiss_key(config: &Path, key: ReleaseKey) -> io::Result<Option<String>> {
    let _guard = state_guard();
    let mut state = load_state_unlocked(config);
    let Some(version) = state.notice.as_ref().map(|notice| notice.version.clone()) else {
        return Ok(None);
    };
    if release_key(&version) != Some(key) {
        return Ok(None);
    }
    state.dismissed_version = Some(version.clone());
    save_state_unlocked(config, &state)?;
    Ok(Some(version))
}

/// Whether the server retry deadline (if any) permits a request at `now`.
pub fn retry_allows(state: &UpdateState, now: i64) -> bool {
    state.retry_after.is_none_or(|deadline| now >= deadline)
}

/// Opt-out gate for the check paths. Fail closed: any settings-load
/// error (missing or corrupt file, IO) means disabled — the supervisor
/// owns a bootstrapped settings file, so an unreadable one is never a
/// reason to make requests anyway.
pub fn settings_enabled(config: &Path) -> bool {
    match Settings::load(config) {
        Ok(settings) => settings.update_checks_enabled,
        Err(_) => false,
    }
}

/// Synchronous background gate (no network): enabled, configured, past
/// any retry deadline, and due. The supervisor polls this before it
/// spawns the application scope that performs the request.
pub fn background_due(config: &Path, now: i64) -> bool {
    if !settings_enabled(config) || repository().is_none() {
        return false;
    }
    let state = load_state(config);
    if state.checks_blocked() {
        return false;
    }
    retry_allows(&state, now) && due(now, state.last_attempt, true)
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

/// Accumulate a streamed body retaining at most `cap + 1` bytes: each
/// chunk is truncated to the remaining room and reading aborts the
/// moment the total exceeds `cap` (the returned buffer then holds
/// exactly `cap + 1` bytes). Returns `(body, complete)`; `complete` is
/// false on oversize, on a chunk error, or when `deadline` passes —
/// the caller must not parse an incomplete body. The request timeout
/// only bounds each chunk wait, so the overall deadline is enforced
/// here between chunks.
pub async fn read_bounded<S, B, E>(mut chunks: S, cap: usize, deadline: std::time::Instant) -> (Vec<u8>, bool)
where
    S: futures::Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    use futures::StreamExt as _;

    let limit = cap.saturating_add(1);
    let mut body: Vec<u8> = Vec::with_capacity(limit.min(8192));
    loop {
        if std::time::Instant::now() >= deadline {
            return (body, false);
        }
        match chunks.next().await {
            None => return (body, true),
            Some(Err(_)) => return (body, false),
            Some(Ok(chunk)) => {
                let bytes = chunk.as_ref();
                let room = limit.saturating_sub(body.len());
                body.extend_from_slice(&bytes[..room.min(bytes.len())]);
                if body.len() > cap {
                    return (body, false);
                }
            }
        }
    }
}

/// Production check: slug and opt-out resolved from configuration.
pub async fn check(config: &Path, manual: bool, now: i64) -> CheckOutcome {
    let (Some(current), target) = (current_version(), Target::current()) else {
        return CheckOutcome::Unavailable;
    };
    check_with(
        config,
        repository().as_deref(),
        settings_enabled(config),
        manual,
        now,
        &current,
        target,
    )
    .await
}

/// The full check with every input explicit (tests inject slug, version,
/// target, and the framework HTTP fake; no real network is reachable).
/// Background checks run at most once per 24 h; a manual check bypasses
/// the interval but never the opt-out, the repository gate, or a server
/// retry deadline. The attempt is persisted before the request so an
/// offline failure cannot busy-retry. Nothing is ever downloaded or
/// executed beyond this one bounded metadata GET.
pub async fn check_with(
    config: &Path,
    slug: Option<&str>,
    enabled: bool,
    manual: bool,
    now: i64,
    current: &semver::Version,
    target: Option<Target>,
) -> CheckOutcome {
    use laravel::http::client::{self, reqwest};

    let Some(slug) = slug.and_then(validate_slug) else {
        return CheckOutcome::Unavailable;
    };
    if !enabled {
        return CheckOutcome::Disabled;
    }
    let state = load_state(config);
    if !retry_allows(&state, now) {
        return CheckOutcome::RetryAfter;
    }
    if !manual && !due(now, state.last_attempt, true) {
        return CheckOutcome::NotDue;
    }
    if state.checks_blocked() {
        return CheckOutcome::NotDue;
    }

    {
        let _guard = state_guard();
        let mut state = load_state_unlocked(config);
        state.last_attempt = Some(now);
        if state.retry_after.is_some_and(|deadline| now >= deadline) {
            state.retry_after = None;
        }
        state.phase = Phase::Checking;
        // The attempt must be durably recorded before any request leaves:
        // if it cannot be persisted, abort with zero requests sent rather
        // than risk an unthrottled retry loop on the next poll.
        if save_state_unlocked(config, &state).is_err() {
            return CheckOutcome::Failed;
        }
    }

    let url = format!("https://api.github.com/repos/{slug}/releases/latest");
    let user_agent = format!("CV-UpdateCheck/{}", env!("CARGO_PKG_VERSION"));
    // Streaming dispatch: status and headers arrive before the body, so
    // redirect/rate-limit handling never buffers anything, and the body
    // is accumulated under an explicit byte cap (see `read_bounded`)
    // instead of the client's whole-body buffering. The 5 s budget
    // covers the whole consumption via the deadline below (the request
    // timeout itself only bounds each individual wait).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let response = client::get(&url)
        .header("User-Agent", &user_agent)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(5))
        .configure_transport(|transport| transport.redirect(reqwest::redirect::Policy::none()))
        .stream()
        .await;

    let response = match response {
        Ok(response) => response,
        Err(_) => return fail_check(config, manual),
    };

    // Fail closed on any redirect or unexpected final origin: with the
    // pinned no-redirect policy a 3xx arrives as-is, and a followed
    // response must still land on the API host over HTTPS.
    let final_url = url::Url::parse(response.url()).ok();
    if response.redirect()
        || final_url
            .as_ref()
            .is_none_or(|url| url.scheme() != "https" || url.host_str() != Some("api.github.com"))
    {
        return fail_check(config, manual);
    }

    if response.status() == 403 || response.status() == 429 {
        let wait = retry_after_seconds(&response).unwrap_or(3600).min(MAX_RETRY_SECONDS);
        let _guard = state_guard();
        let mut state = load_state_unlocked(config);
        state.retry_after = Some(now.saturating_add(wait.max(0)));
        if state.phase == Phase::Checking {
            state.phase = Phase::Idle;
        }
        let _ = save_state_unlocked(config, &state);
        return CheckOutcome::RateLimited;
    }
    if !response.successful() {
        return fail_check(config, manual);
    }
    let (body, complete) = read_bounded(response.chunks(), MAX_RESPONSE_BYTES, deadline).await;
    if !complete {
        return fail_check(config, manual);
    }

    let release: Release = match serde_json::from_slice(&body) {
        Ok(release) => release,
        Err(_) => return fail_check(config, manual),
    };
    // The release must belong to the configured repository, not merely
    // to some well-formed GitHub tag URL.
    let release_slug = release
        .html_url
        .as_deref()
        .and_then(|html_url| slug_from_release_url(html_url, &release.tag_name));
    if !release_slug
        .as_deref()
        .is_some_and(|release_slug| release_slug.eq_ignore_ascii_case(slug.as_str()))
    {
        return fail_check(config, manual);
    }

    let selected = target.and_then(|target| select(current, target, &release));
    {
        let _guard = state_guard();
        let mut state = load_state_unlocked(config);
        state.notice = selected.clone();
        state.last_success = Some(now);
        state.retry_after = None;
        if state.phase == Phase::Checking {
            state.phase = Phase::Idle;
        }
        let _ = save_state_unlocked(config, &state);
    }
    CheckOutcome::Checked(selected)
}

fn fail_check(config: &Path, manual: bool) -> CheckOutcome {
    let _guard = state_guard();
    let mut state = load_state_unlocked(config);
    if state.phase == Phase::Checking {
        state.phase = if manual {
            Phase::Failed(Failure::Check)
        } else {
            Phase::Idle
        };
        let _ = save_state_unlocked(config, &state);
    }
    CheckOutcome::Failed
}

fn retry_after_seconds(response: &laravel::http::client::StreamedResponse) -> Option<i64> {
    if let Some(seconds) = response
        .header("Retry-After")
        .and_then(|value| value.trim().parse::<i64>().ok())
    {
        return Some(seconds);
    }
    let reset = response.header("X-RateLimit-Reset")?.trim().parse::<i64>().ok()?;
    Some(reset.saturating_sub(now_secs()))
}
