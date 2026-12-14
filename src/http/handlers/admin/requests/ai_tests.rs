/// Draft AI destination for the connection test. The draft is probed
/// in memory only and never persisted; `api_key` may be omitted to
/// probe with the stored key for the *same* destination. Validation
/// errors for this payload must never echo the key back.
#[laravel::input]
#[validate(authenticated)]
pub struct AiTestDraft {
    #[validate(required, max_length(64))]
    pub provider: String,
    #[validate(required, max_length(200))]
    pub model: String,
    pub endpoint: Option<String>,
    pub effort: Option<String>,
    pub session_id: Option<String>,
    pub api_key: Option<String>,
}
