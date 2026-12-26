use std::time::Duration;

use laravel::config::Section;

use crate::models::CvType;

#[derive(Debug, Clone, Section)]
pub struct Sentry {
    #[env("SENTRY_DSN")]
    pub dsn: Option<String>,
}

#[derive(Debug, Clone, Section)]
pub struct Cv {
    #[env("CV_MEDIA_PATH", default = "storage/cv")]
    pub media_path: String,
    #[env("CV_SEED_DIR", default = "private/cvs")]
    pub seed_dir: String,
    /// Legacy seed selection and the December 6 migration. Runtime resolves `cvs.status`.
    #[env("CV_TYPE", default = CvType::FullStackDeveloper)]
    pub cv_type: CvType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiProtocol {
    Compatible,
    Messages,
    Gemini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiProvider {
    OpenRouter,
    OpenCode,
    OpenCodeGo,
    OpenAi,
    Anthropic,
    Gemini,
    Mistral,
    Groq,
    DeepSeek,
    Xai,
    Custom,
}

impl AiProvider {
    pub const ALL: [Self; 11] = [
        Self::OpenRouter,
        Self::OpenAi,
        Self::OpenCode,
        Self::OpenCodeGo,
        Self::Anthropic,
        Self::Gemini,
        Self::Mistral,
        Self::Groq,
        Self::DeepSeek,
        Self::Xai,
        Self::Custom,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::OpenCode => "opencode",
            Self::OpenCodeGo => "opencode-go",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Mistral => "mistral",
            Self::Groq => "groq",
            Self::DeepSeek => "deepseek",
            Self::Xai => "xai",
            Self::Custom => "custom",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenRouter => "OpenRouter",
            Self::OpenCode => "OpenCode",
            Self::OpenCodeGo => "OpenCode Go",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic (Claude)",
            Self::Gemini => "Google Gemini",
            Self::Mistral => "Mistral AI",
            Self::Groq => "Groq",
            Self::DeepSeek => "DeepSeek",
            Self::Xai => "xAI",
            Self::Custom => "Custom OpenAI-compatible",
        }
    }

    pub const fn preset_url(self) -> Option<&'static str> {
        match self {
            Self::OpenRouter => Some("https://openrouter.ai/api/v1"),
            Self::OpenCode => Some("https://opencode.ai/inference/openai/v1"),
            Self::OpenCodeGo => Some("https://opencode.ai/inference/go/openai/v1"),
            Self::OpenAi => Some("https://api.openai.com/v1"),
            Self::Anthropic => Some("https://api.anthropic.com/v1"),
            Self::Gemini => Some("https://generativelanguage.googleapis.com"),
            Self::Mistral => Some("https://api.mistral.ai/v1"),
            Self::Groq => Some("https://api.groq.com/openai/v1"),
            Self::DeepSeek => Some("https://api.deepseek.com"),
            Self::Xai => Some("https://api.x.ai/v1"),
            Self::Custom => None,
        }
    }

    pub const fn protocol(self) -> AiProtocol {
        match self {
            Self::Anthropic => AiProtocol::Messages,
            Self::Gemini => AiProtocol::Gemini,
            _ => AiProtocol::Compatible,
        }
    }

    /// Kept for existing callers; empty for `Custom`, which has no preset.
    pub const fn default_base_url(self) -> &'static str {
        match self.preset_url() {
            Some(url) => url,
            None => "",
        }
    }

    pub fn from_base_url(url: &str) -> Option<Self> {
        let url = url.trim().trim_end_matches('/');

        Self::ALL
            .into_iter()
            .find(|provider| provider.preset_url() == Some(url))
    }
}

impl std::str::FromStr for AiProvider {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().replace([' ', '-'], "_").as_str() {
            "openrouter" | "open_router" => Ok(Self::OpenRouter),
            "opencode" | "open_code" => Ok(Self::OpenCode),
            "opencode_go" => Ok(Self::OpenCodeGo),
            "openai" | "open_ai" => Ok(Self::OpenAi),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "gemini" | "google" => Ok(Self::Gemini),
            "mistral" => Ok(Self::Mistral),
            "groq" => Ok(Self::Groq),
            "deepseek" => Ok(Self::DeepSeek),
            "xai" | "x_ai" => Ok(Self::Xai),
            "custom" => Ok(Self::Custom),
            _ => Err(format!(
                "unknown AI provider `{value}`; use openrouter, opencode, opencode-go, openai, anthropic, gemini, mistral, groq, deepseek, xai, or custom"
            )),
        }
    }
}

impl serde::Serialize for AiProvider {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.slug())
    }
}

impl<'de> serde::Deserialize<'de> for AiProvider {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ProviderVisitor;

        impl serde::de::Visitor<'_> for ProviderVisitor {
            type Value = AiProvider;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an AI provider slug")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                value.parse().map_err(serde::de::Error::custom)
            }
        }

        deserializer.deserialize_str(ProviderVisitor)
    }
}

pub const DEFAULT_EVALUATION_TIMEOUT_SECONDS: u32 = 300;
pub const MIN_EVALUATION_TIMEOUT_SECONDS: u32 = 60;
pub const MAX_EVALUATION_TIMEOUT_SECONDS: u32 = 900;

#[derive(Debug, Clone, Section)]
pub struct AiEvaluation {
    #[env("AI_EVALUATION_TIMEOUT_SECONDS", default = 300)]
    pub timeout_seconds: u32,
}

impl AiEvaluation {
    pub fn effective_timeout_seconds(&self) -> u32 {
        self.timeout_seconds
            .clamp(MIN_EVALUATION_TIMEOUT_SECONDS, MAX_EVALUATION_TIMEOUT_SECONDS)
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.effective_timeout_seconds() as u64)
    }
}

#[derive(Clone, Section)]
pub struct Ai {
    #[env("AI_PROVIDER", default = AiProvider::OpenRouter)]
    pub provider: AiProvider,
    #[env("AI_API_KEY")]
    pub api_key: Option<String>,
    #[env("AI_MODEL", default = "openai/gpt-4o-mini")]
    pub model: String,
    #[env("AI_BASE_URL")]
    pub base_url: Option<String>,
    #[env("AI_REASONING_EFFORT")]
    pub reasoning_effort: Option<String>,
    #[env("AI_SESSION_ID")]
    pub session_id: Option<String>,
}

pub(crate) fn redacted_url(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(mut url) => {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        Err(_) => "[redacted]".to_string(),
    }
}

impl std::fmt::Debug for Ai {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Ai")
            .field("provider", &self.provider)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("model", &self.model)
            .field("base_url", &self.base_url.as_ref().map(|url| redacted_url(url)))
            .field("reasoning_effort", &self.reasoning_effort)
            .field("session_id", &self.session_id.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

/// Standalone-only endpoint policy, enforced on every new standalone
/// submission *before* any stored key is resolved or staged. Hosted
/// `.env` overrides deliberately keep the historical behavior in
/// [`Ai::resolved_url`] (explicit override wins, known-preset mismatch
/// only warns). Accepted standalone destinations are exactly: the
/// selected provider's preset, or an explicitly custom endpoint under
/// the `custom` provider. Everything else is rejected with a static
/// message that never echoes the submitted URL (it may carry userinfo).
pub fn validate_standalone_endpoint(provider: AiProvider, endpoint: Option<&str>) -> Result<String, String> {
    let raw = endpoint.map(str::trim).filter(|value| !value.is_empty());
    let Some(raw) = raw else {
        return provider
            .preset_url()
            .map(str::to_string)
            .ok_or_else(|| "custom AI provider requires an endpoint".to_string());
    };

    let url = url::Url::parse(raw).map_err(|_| "invalid AI endpoint".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("AI endpoint must not contain credentials".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("AI endpoint must not contain a query or fragment".to_string());
    }
    if let Some(port) = url.port()
        && (port == 0 || (49152..=65535).contains(&port))
    {
        return Err("AI endpoint port is not allowed".to_string());
    }

    let numeric_loopback = match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    match url.scheme() {
        "https" => {}
        "http" if numeric_loopback => {}
        _ => {
            return Err("AI endpoint requires HTTPS (HTTP is allowed only for a numeric loopback address)".to_string());
        }
    }

    let path = url.path().trim_end_matches('/');
    if path.ends_with("/chat/completions")
        || path.ends_with("/messages")
        || path.ends_with("/v1beta/models")
        || path.contains(":generateContent")
    {
        return Err("AI endpoint must be a base URL without an operation suffix".to_string());
    }

    let normalized = url.to_string().trim_end_matches('/').to_string();
    match provider.preset_url() {
        Some(preset) if normalized == preset => Ok(normalized),
        Some(_) if AiProvider::from_base_url(&normalized).is_some() => {
            Err("AI endpoint belongs to another provider; select that provider instead".to_string())
        }
        Some(_) => Err("preset AI providers use their preset endpoint; select Custom for another endpoint".to_string()),
        None if AiProvider::from_base_url(&normalized).is_some() => {
            Err("AI endpoint is a known provider preset; select that provider instead of Custom".to_string())
        }
        None => Ok(normalized),
    }
}

impl Ai {
    pub fn base_url(&self) -> &str {
        match self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => value,
            None => self.provider.default_base_url(),
        }
    }

    pub fn resolved_url(&self) -> Result<url::Url, String> {
        let raw = match self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => value,
            None => self
                .provider
                .preset_url()
                .ok_or_else(|| "custom AI provider requires AI_BASE_URL".to_string())?,
        };
        let url = url::Url::parse(raw).map_err(|_| "invalid AI base URL".to_string())?;

        if !matches!(url.scheme(), "http" | "https") {
            return Err("invalid AI base URL".to_string());
        }

        Ok(url)
    }

    pub fn base_url_provider_mismatch(&self) -> Option<AiProvider> {
        let provider = AiProvider::from_base_url(self.base_url.as_deref()?)?;

        (provider != self.provider).then_some(provider)
    }
}

#[derive(Debug, Clone, Section)]
pub struct Scan {
    #[env("SCAN_FETCHER", default = "auto")]
    pub fetcher: String,
    #[env("BROWSER_WINDOW", default = "minimized")]
    pub window: String,
    #[env("BROWSER_PROFILE_DIR", default = "storage/browser-profile")]
    pub profile_dir: String,
    #[env("BROWSER_PATH")]
    pub executable: Option<String>,
    #[env("BROWSER_WS_URL")]
    pub ws_url: Option<String>,
    #[env("BROWSER_DEBUG_PORT", default = 49739)]
    pub debug_port: u16,
    #[env("BROWSER_TIMEOUT_SECONDS", default = 30)]
    pub timeout_seconds: u64,
    #[env("BROWSER_SETTLE_MS", default = 1200)]
    pub settle_ms: u64,
    #[env("BROWSER_NO_SANDBOX", default = false)]
    pub no_sandbox: bool,
    #[env("BROWSER_USER_AGENT")]
    pub user_agent: Option<String>,
}

/// One-boot nonce handed only to the standalone web child; the boot-proof
/// route returns its digest so the supervisor can verify the listener is
/// its own fresh child. Absent everywhere else (hosted route is inert).
#[derive(Debug, Clone, Section)]
pub struct StandaloneBoot {
    #[env("STANDALONE_ATTEMPT")]
    pub attempt: Option<String>,
    #[env("STANDALONE_BOOT_NONCE")]
    pub nonce: Option<String>,
    /// Per-role post-boot readiness file for queue/scheduler children;
    /// absent everywhere else (see `child::worker_booted`).
    #[env("STANDALONE_READY_FILE")]
    pub ready_file: Option<String>,
    /// Explicit `--server` mode; absent/false on desktop, exported children.
    #[env("STANDALONE_SERVER", default = false)]
    pub server: bool,
    /// Canonical HTTPS origin validated once by the server launcher.
    #[env("STANDALONE_SERVER_ORIGIN")]
    pub server_origin: Option<String>,
    /// Validated optional remote-browser HTTPS origin for server mode.
    #[env("STANDALONE_REMOTE_BROWSER_URL")]
    pub remote_browser_url: Option<String>,
    /// X display inherited from the service environment (`DISPLAY=:1`).
    #[env("DISPLAY")]
    pub display: Option<String>,
}

pub fn boot_nonce() -> Option<String> {
    laravel::config()
        .section::<StandaloneBoot>()
        .nonce
        .clone()
        .filter(|nonce| !nonce.is_empty())
}

/// Whether this process is a server-mode standalone child. Always false in
/// hosted builds even if an ambient variable is present, and false outside an
/// application context (for example in the supervisor process, which has no
/// Laravel configuration and tracks `--server` explicitly).
pub fn server_mode() -> bool {
    #[cfg(feature = "standalone")]
    {
        if laravel::context::Context::current().is_none() {
            return false;
        }
        laravel::config().section::<StandaloneBoot>().server
    }
    #[cfg(not(feature = "standalone"))]
    {
        false
    }
}

/// Canonical HTTPS origin for the current server-mode web child, validated
/// again here so malformed launch input never reaches shared page props.
pub fn server_origin() -> Option<String> {
    #[cfg(feature = "standalone")]
    {
        if !server_mode() {
            return None;
        }
        let boot = laravel::config().section::<StandaloneBoot>().clone();
        let raw = boot.server_origin.as_deref().filter(|value| !value.is_empty())?;
        let parsed = crate::standalone::ServerConfig::parse(raw, None, None).ok()?;
        Some(parsed.origin.origin().ascii_serialization())
    }
    #[cfg(not(feature = "standalone"))]
    {
        None
    }
}

/// Optional validated remote-browser HTTPS origin from launch configuration.
/// Never accepted from a route, workspace or request field.
pub fn remote_browser_url() -> Option<String> {
    #[cfg(feature = "standalone")]
    {
        if !server_mode() {
            return None;
        }
        let boot = laravel::config().section::<StandaloneBoot>().clone();
        let origin = boot.server_origin.as_deref().filter(|value| !value.is_empty())?;
        let remote = boot.remote_browser_url.as_deref().filter(|value| !value.is_empty())?;
        let parsed = crate::standalone::ServerConfig::parse(origin, Some(remote), None).ok()?;
        Some(parsed.remote_browser?.origin().ascii_serialization())
    }
    #[cfg(not(feature = "standalone"))]
    {
        None
    }
}

/// Canonical local X display name (`:1`, optionally `.screen`). Arbitrary
/// environment values are rejected rather than serialized.
pub fn canonical_display(raw: &str) -> Option<String> {
    let value = raw.trim();
    let rest = value.strip_prefix(':')?;
    let (number, screen) = match rest.split_once('.') {
        Some((number, screen)) => (number, Some(screen)),
        None => (rest, None),
    };
    let valid_digits = |part: &str| !part.is_empty() && part.len() <= 4 && part.bytes().all(|b| b.is_ascii_digit());
    if !valid_digits(number) || !screen.is_none_or(valid_digits) {
        return None;
    }
    Some(value.to_owned())
}

/// Configured local X display for server diagnostics. Only a canonical
/// local display name (`:1`, optionally `.screen`) is exposed; arbitrary
/// environment values are ignored rather than serialized.
pub fn server_display() -> Option<String> {
    #[cfg(feature = "standalone")]
    {
        if !server_mode() {
            return None;
        }
        let raw = laravel::config().section::<StandaloneBoot>().display.clone()?;
        canonical_display(&raw)
    }
    #[cfg(not(feature = "standalone"))]
    {
        None
    }
}

/// Absolute runtime overrides supplied by the standalone supervisor. Absent
/// means the exact hosted layout under the application base path.
#[derive(Debug, Clone, Section)]
pub struct RuntimePaths {
    #[env("STANDALONE_CACHE_DIR")]
    pub cache_dir: Option<String>,
    #[env("STANDALONE_APPLY_DIR")]
    pub apply_dir: Option<String>,
    #[env("STANDALONE_DOCUMENTS_DIR")]
    pub documents_dir: Option<String>,
    /// Private standalone config root holding generation-scoped handoff tickets.
    #[env("STANDALONE_CONFIG_DIR")]
    pub standalone_config_dir: Option<String>,
    /// Serving generation the standalone web child belongs to; launch
    /// tickets are scoped to exactly this generation.
    #[env("STANDALONE_GENERATION")]
    pub standalone_generation: Option<String>,
    /// Locator of the supervisor's private credential IPC socket (Unix
    /// path, or `\\.\pipe\…` name on Windows). Only the web child that
    /// serves settings receives it, together with the per-boot token.
    #[env("STANDALONE_CREDENTIAL_LOCATOR")]
    pub standalone_credential_locator: Option<String>,
    #[env("STANDALONE_CREDENTIAL_TOKEN")]
    pub standalone_credential_token: Option<String>,
    /// The `ai_revision` this child was spawned with (its AI env was
    /// derived at exactly this revision). Worker-side pin checks
    /// compare a job's pin against this spawn-time value, never only
    /// against the settings file.
    #[env("STANDALONE_AI_REVISION")]
    pub standalone_ai_revision: Option<String>,
    /// Test seam: test fixtures set this so a settings save never
    /// touches real OS login-startup registration from the harness.
    #[env("CV_DISABLE_STARTUP_REGISTRATION")]
    pub disable_startup_registration: Option<String>,
    /// Standalone data/logs/database locations handed down by the
    /// supervisor so the web child can report storage paths without
    /// rediscovering account roots.
    #[env("STANDALONE_DATA_DIR")]
    pub standalone_data_dir: Option<String>,
    #[env("STANDALONE_LOGS_DIR")]
    pub standalone_logs_dir: Option<String>,
    #[env("STANDALONE_DATABASE_PATH")]
    pub standalone_database_path: Option<String>,
    /// Private backups root handed only to the one-shot workspace
    /// export child (its snapshot copies belong there).
    #[env("STANDALONE_BACKUPS_DIR")]
    pub standalone_backups_dir: Option<String>,
    /// Non-secret public release repository slug (`<owner>/<repo>`)
    /// handed down by the supervisor when update checks are configured.
    #[env("CV_RELEASE_REPOSITORY")]
    pub release_repository: Option<String>,
}

impl RuntimePaths {
    pub fn cache_root(&self, base: &std::path::Path) -> std::path::PathBuf {
        resolve_dir(base, &self.cache_dir, "storage/app")
    }

    pub fn pdf_cache_dir(&self, base: &std::path::Path, kind: &str) -> std::path::PathBuf {
        self.cache_root(base).join(kind)
    }

    pub fn picker_dir(&self, base: &std::path::Path) -> std::path::PathBuf {
        self.cache_root(base).join("picker")
    }

    pub fn favicon_dir(&self, base: &std::path::Path) -> std::path::PathBuf {
        self.cache_root(base).join("favicons")
    }

    pub fn apply_dir(&self, base: &std::path::Path) -> std::path::PathBuf {
        resolve_dir(base, &self.apply_dir, "storage/app/apply")
    }

    pub fn documents_dir(&self, base: &std::path::Path) -> std::path::PathBuf {
        resolve_dir(base, &self.documents_dir, "storage/app/documents")
    }

    /// Resolve a stored favicon path. Stored names are the legacy relative
    /// `storage/app/favicons/<file>`; under a cache override they map into
    /// the override favicon dir, otherwise the hosted path is unchanged.
    /// Absolute or parent-traversing stored names are rejected.
    pub fn favicon_file(&self, base: &std::path::Path, stored: &str) -> Option<std::path::PathBuf> {
        let relative = validated_relative(std::path::Path::new(stored))?;
        if let Ok(rest) = relative.strip_prefix("storage/app/favicons") {
            return Some(self.favicon_dir(base).join(rest));
        }
        if self.cache_dir.is_some() {
            return Some(self.favicon_dir(base).join(&relative));
        }
        Some(base.join(&relative))
    }
}

fn resolve_dir(base: &std::path::Path, override_dir: &Option<String>, hosted: &str) -> std::path::PathBuf {
    match override_dir {
        Some(value) if !value.trim().is_empty() => {
            let path = std::path::PathBuf::from(value);
            if path.is_absolute() { path } else { base.join(path) }
        }
        _ => base.join(hosted),
    }
}

/// A stored relative name is safe to join only when every component is a
/// plain name (no absolute root, prefix or parent reference).
pub fn validated_relative(path: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::path::Component;

    if path.is_absolute() || path.as_os_str().is_empty() {
        return None;
    }
    let mut clean = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

pub fn local_generation() -> Option<String> {
    laravel::config()
        .section::<RuntimePaths>()
        .standalone_generation
        .clone()
        .filter(|generation| !generation.is_empty())
}

pub fn local_config_dir() -> Option<std::path::PathBuf> {
    laravel::config()
        .section::<RuntimePaths>()
        .standalone_config_dir
        .clone()
        .filter(|dir| !dir.trim().is_empty())
        .map(std::path::PathBuf::from)
}

fn runtime_paths() -> RuntimePaths {
    laravel::config().section::<RuntimePaths>().clone()
}

pub fn file_cache_dir(kind: &str) -> std::path::PathBuf {
    runtime_paths().pdf_cache_dir(&laravel::config().app.base_path, kind)
}

pub fn picker_dir() -> std::path::PathBuf {
    runtime_paths().picker_dir(&laravel::config().app.base_path)
}

pub fn favicon_dir() -> std::path::PathBuf {
    runtime_paths().favicon_dir(&laravel::config().app.base_path)
}

pub fn stored_favicon_path(stored: &str) -> Option<std::path::PathBuf> {
    runtime_paths().favicon_file(&laravel::config().app.base_path, stored)
}

pub fn apply_dir() -> std::path::PathBuf {
    runtime_paths().apply_dir(&laravel::config().app.base_path)
}

pub fn documents_dir() -> std::path::PathBuf {
    runtime_paths().documents_dir(&laravel::config().app.base_path)
}
