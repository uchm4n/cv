use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::settings::{Settings, write_private_atomic};

pub const UPDATES_FILE: &str = "updates.json";
const STATE_VERSION: u32 = 1;
const DAY_SECONDS: i64 = 86_400;
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_RETRY_SECONDS: i64 = 7 * DAY_SECONDS;

pub type ReleaseKey = [u64; 3];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
pub fn configured_repository(runtime: Option<&str>) -> Option<String> {
    if let Some(baked) = option_env!("CV_RELEASE_REPOSITORY")
        && let Some(slug) = validate_slug(baked)
    {
        return Some(slug);
    }
    runtime.and_then(validate_slug)
}

pub fn repository() -> Option<String> {
    configured_repository(std::env::var("CV_RELEASE_REPOSITORY").ok().as_deref())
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

pub fn load_state(config: &Path) -> UpdateState {
    let text = match std::fs::read_to_string(config.join(UPDATES_FILE)) {
        Ok(text) => text,
        Err(_) => return UpdateState::default(),
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_state(config: &Path, state: &UpdateState) -> io::Result<()> {
    let mut stored = state.clone();
    stored.version = STATE_VERSION;
    let mut bytes = serde_json::to_vec_pretty(&stored)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "update state is invalid"))?;
    bytes.push(b'\n');
    write_private_atomic(&config.join(UPDATES_FILE), &bytes)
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

/// Dismiss the currently selected notice until a newer version appears.
pub fn dismiss(config: &Path) -> io::Result<Option<String>> {
    let mut state = load_state(config);
    let version = state.notice.as_ref().map(|notice| notice.version.clone());
    if let Some(version) = &version {
        state.dismissed_version = Some(version.clone());
        save_state(config, &state)?;
    }
    Ok(version)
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
    let mut state = load_state(config);
    if !retry_allows(&state, now) {
        return CheckOutcome::RetryAfter;
    }
    if !manual && !due(now, state.last_attempt, true) {
        return CheckOutcome::NotDue;
    }

    state.last_attempt = Some(now);
    if state.retry_after.is_some_and(|deadline| now >= deadline) {
        state.retry_after = None;
    }
    // The attempt must be durably recorded before any request leaves:
    // if it cannot be persisted, abort with zero requests sent rather
    // than risk an unthrottled retry loop on the next poll.
    if save_state(config, &state).is_err() {
        return CheckOutcome::Failed;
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
        Err(_) => return CheckOutcome::Failed,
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
        return CheckOutcome::Failed;
    }

    if response.status() == 403 || response.status() == 429 {
        let wait = retry_after_seconds(&response).unwrap_or(3600).min(MAX_RETRY_SECONDS);
        state.retry_after = Some(now.saturating_add(wait.max(0)));
        let _ = save_state(config, &state);
        return CheckOutcome::RateLimited;
    }
    if !response.successful() {
        return CheckOutcome::Failed;
    }
    let (body, complete) = read_bounded(response.chunks(), MAX_RESPONSE_BYTES, deadline).await;
    if !complete {
        return CheckOutcome::Failed;
    }

    let release: Release = match serde_json::from_slice(&body) {
        Ok(release) => release,
        Err(_) => return CheckOutcome::Failed,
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
        return CheckOutcome::Failed;
    }

    let selected = target.and_then(|target| select(current, target, &release));
    state.notice = selected.clone();
    state.last_success = Some(now);
    state.retry_after = None;
    let _ = save_state(config, &state);
    CheckOutcome::Checked(selected)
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
