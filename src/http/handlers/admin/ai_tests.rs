use laravel::auth::Auth;
use laravel::prelude::*;
use laravel::validation::{InvalidInput, ValidRequest};

use crate::config::services::{Ai, AiProvider, RuntimePaths, validate_standalone_endpoint};
use crate::http::handlers::admin::requests::ai_tests::AiTestDraft;
use crate::models::{LocalWorkspace, User};
use crate::services::job_scan::ai::{AiClient, AiError, ProbeReason, ProbeReport, ProbeStatus};
use crate::standalone::credentials::{self, CredentialOps};
use crate::standalone::settings::Settings;

/// Probe a draft AI destination without saving anything. JSON-only and
/// CSRF-protected by the web group. The standalone endpoint policy is
/// enforced before any stored key is resolved, an omitted draft key
/// resolves only for the saved destination, and validation failures
/// never echo secret-bearing input.
pub async fn store(auth: Auth<User>, input: ValidRequest<AiTestDraft>) -> laravel::Result<Json<ProbeReport>> {
    let (draft, request) = input.into_parts();
    if !request
        .header("accept")
        .is_some_and(|accept| accept.contains("application/json"))
    {
        laravel::abort!(406);
    }

    let Some(user) = auth.user().await? else {
        laravel::abort!(403);
    };
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }

    let provider: AiProvider = match draft.provider.parse() {
        Ok(provider) => provider,
        Err(_) => {
            let mut errors = InvalidInput::new();
            errors.add("provider", "Select a known AI provider.");
            return Err(errors.into());
        }
    };

    let endpoint = match validate_standalone_endpoint(provider, draft.endpoint.as_deref()) {
        Ok(endpoint) => endpoint,
        Err(message) => {
            let mut errors = InvalidInput::new();
            errors.add("endpoint", message);
            return Err(errors.into());
        }
    };

    // A supplied draft key is format-checked here so a malformed key
    // fails as a field error without ever reaching logs or responses.
    let draft_key = draft.api_key.as_deref().map(str::trim).filter(|key| !key.is_empty());
    if let Some(key) = draft_key
        && (key.chars().count() > 4096 || !key.is_ascii() || key.chars().any(char::is_control))
    {
        let mut errors = InvalidInput::new();
        errors.add("api_key", "The API key is invalid.");
        return Err(errors.into());
    }

    let api_key = match draft_key {
        Some(key) => Some(key.to_string()),
        None => stored_key(&endpoint, provider).await,
    };

    let config = Ai {
        provider,
        api_key,
        model: draft.model,
        base_url: Some(endpoint),
        reasoning_effort: draft.effort,
        session_id: draft.session_id,
    };

    match AiClient::new(&config) {
        Ok(client) => Ok(Json(client.probe().await)),
        Err(AiError::MissingKey) => Ok(Json(ProbeReport {
            structured: ProbeStatus::Failed,
            tools: ProbeStatus::Skipped,
            structured_reason: Some(ProbeReason::Unauthorized),
            tools_reason: None,
        })),
        Err(AiError::InvalidReasoningEffort(_)) => {
            let mut errors = InvalidInput::new();
            errors.add(
                "effort",
                "The reasoning effort is invalid or unsupported for this provider.",
            );
            Err(errors.into())
        }
        Err(AiError::Request(_)) => Ok(Json(ProbeReport {
            structured: ProbeStatus::Failed,
            tools: ProbeStatus::Skipped,
            structured_reason: Some(ProbeReason::Unsupported),
            tools_reason: None,
        })),
        Err(_) => Ok(Json(ProbeReport {
            structured: ProbeStatus::Failed,
            tools: ProbeStatus::Skipped,
            structured_reason: Some(ProbeReason::Unsupported),
            tools_reason: None,
        })),
    }
}

/// The stored key for exactly the saved destination, resolved through
/// the supervisor-owned credential channel. Any destination drift (or
/// a missing channel) yields no key — a saved secret is never offered
/// to another origin.
async fn stored_key(endpoint: &str, provider: AiProvider) -> Option<String> {
    let paths = laravel::config().section::<RuntimePaths>().clone();
    let dir = paths.standalone_config_dir.clone()?;
    let settings = Settings::load(std::path::Path::new(&dir)).ok()?;
    let preferences = settings.ai?;
    if preferences.provider != provider
        || preferences.endpoint.as_deref() != Some(endpoint)
        || preferences.credential_ref.is_none()
    {
        return None;
    }
    let locator = paths.standalone_credential_locator.clone()?;
    let token = paths.standalone_credential_token.clone()?;
    let installation = crate::standalone::settings::installation_id(std::path::Path::new(&dir)).ok()?;
    let account = credentials::account_for(
        &installation,
        provider,
        endpoint,
        preferences.credential_ref.as_deref().unwrap_or_default(),
    );
    let client = credentials::IpcClient::new(locator, token);
    // The channel is a blocking local socket; this handler runs on the
    // framework runtime, and the supervisor answers in milliseconds.
    client.get(&account).ok().flatten()
}
