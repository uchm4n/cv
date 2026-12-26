use laravel::hash::Password;

/// One section-scoped settings update. Every section rides the same
/// shape: `revision` is the precondition the caller last saw, and only
/// the fields that section owns are applied — absent fields keep the
/// current values, so a section form can never clobber another
/// section's preferences. No arbitrary environment keys exist here.
#[laravel::input]
#[validate(authenticated)]
pub struct UpdateSettings {
    pub revision: Option<u64>,
    /// Server-mode owner reconfirmation for AI provider/endpoint/key
    /// changes; typed as `Password` so it never flashes to the session.
    pub current_password: Option<Password>,
    // General / applicant contact (persisted on the workspace row).
    #[validate(max_length(255))]
    pub contact_name: Option<String>,
    #[validate(email, max_length(255))]
    pub contact_email: Option<String>,
    #[validate(max_length(50))]
    pub contact_phone: Option<String>,
    pub open_browser_on_launch: Option<bool>,
    pub login_startup: Option<bool>,
    pub notifications: Option<bool>,
    pub scheduled_scans: Option<bool>,
    pub update_checks_enabled: Option<bool>,
    // AI (secret JSON handled by the handler through the credential
    // channel; an empty/absent key retains only for the same
    // destination, `clear_key` removes it).
    #[validate(max_length(64))]
    pub provider: Option<String>,
    #[validate(max_length(200))]
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub effort: Option<String>,
    pub session_id: Option<String>,
    #[validate(min_value(60), max_value(900))]
    pub evaluation_timeout_seconds: Option<u32>,
    pub api_key: Option<String>,
    pub clear_key: Option<bool>,
    pub allow_session: Option<bool>,
    // Browser.
    #[validate(max_length(32))]
    pub browser_mode: Option<String>,
    #[validate(max_length(32))]
    pub browser_window: Option<String>,
    #[validate(min_value(1), max_value(120))]
    pub browser_timeout_seconds: Option<u32>,
    #[validate(max_value(10000))]
    pub browser_settle_ms: Option<u32>,
    // Network & services.
    #[validate(min_value(49152), max_value(65535))]
    pub http_port: Option<u16>,
    #[validate(min_value(49152), max_value(65535))]
    pub reverb_port: Option<u16>,
    #[validate(min_value(49152), max_value(65535))]
    pub chrome_port: Option<u16>,
    pub port_fallback: Option<bool>,
    #[validate(min_value(1), max_value(8))]
    pub worker_concurrency: Option<u32>,
}

/// An allowlisted supervisor/browser action. Unknown actions are
/// rejected by the handler; there is no arbitrary-command surface.
/// The restore-confirmation fields echo the server-issued preview
/// binding (id, digest, revision); no server path is ever accepted.
#[laravel::input]
#[validate(authenticated)]
pub struct ServiceAction {
    #[validate(required, max_length(64))]
    pub action: String,
    #[validate(max_length(64))]
    pub preview_id: Option<String>,
    #[validate(max_length(64))]
    pub digest: Option<String>,
    pub revision: Option<u64>,
    /// Server-only workspace transfer handle that backs the pending
    /// preview. Desktop ignores it; server confirmation requires it.
    #[validate(max_length(64))]
    pub transfer_id: Option<String>,
    /// Current-password confirmation for workspace replacement or
    /// server service restart (desktop keeps the 256-char shape limit).
    #[validate(max_length(256))]
    pub current_password: Option<String>,
    /// Displayed update version for version-bound update commands
    /// (`download-update`, `install-update`, `dismiss-update`); parsed as
    /// an unprefixed stable release key.
    #[validate(max_length(64))]
    pub update_version: Option<String>,
}
