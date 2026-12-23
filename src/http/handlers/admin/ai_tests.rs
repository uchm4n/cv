use laravel::auth::Auth;
use laravel::prelude::*;
use laravel::validation::{InvalidInput, ValidRequest};

use crate::config::services::{Ai, AiProvider, RuntimePaths, validate_standalone_endpoint};
use crate::http::handlers::admin::requests::ai_tests::AiTestDraft;
use crate::models::{LocalWorkspace, User};
use crate::services::job_scan::ai::{AiClient, AiError, ProbeDetail, ProbeReason, ProbeReport, ProbeStatus};
use crate::standalone::credentials::{self, CredentialError, CredentialOps};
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
        None => match stored_key(&endpoint, provider).await {
            Ok(key) => key,
            Err(_) => {
                return Ok(Json(unavailable_before_probe(
                    "The credential store is unavailable. Restore the original backend selection and remove the old credential before switching backends, then retry.",
                )));
            }
        },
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
        Err(AiError::MissingKey) => Ok(Json(failed_before_probe(
            ProbeReason::Unauthorized,
            Some("No API key is available for this provider and endpoint."),
        ))),
        Err(AiError::InvalidReasoningEffort(_)) => {
            let mut errors = InvalidInput::new();
            errors.add(
                "effort",
                "The reasoning effort is invalid or unsupported for this provider.",
            );
            Err(errors.into())
        }
        Err(AiError::Request(message)) => Ok(Json(failed_before_probe(ProbeReason::InvalidRequest, Some(&message)))),
        Err(_) => Ok(Json(failed_before_probe(ProbeReason::Unsupported, None))),
    }
}

fn failed_before_probe(reason: ProbeReason, message: Option<&str>) -> ProbeReport {
    ProbeReport {
        structured: ProbeStatus::Failed,
        tools: ProbeStatus::Skipped,
        structured_reason: Some(reason),
        tools_reason: Some(reason),
        structured_detail: message.map(|message| ProbeDetail {
            message: Some(message.to_string()),
            ..Default::default()
        }),
        tools_detail: None,
    }
}

fn unavailable_before_probe(message: &str) -> ProbeReport {
    ProbeReport {
        structured: ProbeStatus::Unavailable,
        tools: ProbeStatus::Skipped,
        structured_reason: Some(ProbeReason::ServiceUnavailable),
        tools_reason: Some(ProbeReason::ServiceUnavailable),
        structured_detail: Some(ProbeDetail {
            message: Some(message.to_string()),
            ..Default::default()
        }),
        tools_detail: None,
    }
}

/// The stored key for exactly the saved destination, resolved through
/// the supervisor-owned credential channel. Destination drift or no
/// saved reference yields `Ok(None)` (generic absence); a store or
/// channel failure propagates as unavailable and is never reported as
/// "no key".
async fn stored_key(endpoint: &str, provider: AiProvider) -> Result<Option<String>, CredentialError> {
    let paths = laravel::config().section::<RuntimePaths>().clone();
    let Some(dir) = paths.standalone_config_dir.clone() else {
        return Ok(None);
    };
    let Ok(settings) = Settings::load(std::path::Path::new(&dir)) else {
        return Ok(None);
    };
    let Some(preferences) = settings.ai else {
        return Ok(None);
    };
    if preferences.provider != provider
        || preferences.endpoint.as_deref() != Some(endpoint)
        || preferences.credential_ref.is_none()
    {
        return Ok(None);
    }
    let locator = paths
        .standalone_credential_locator
        .clone()
        .ok_or(CredentialError::Unavailable)?;
    let token = paths
        .standalone_credential_token
        .clone()
        .ok_or(CredentialError::Unavailable)?;
    let installation = crate::standalone::settings::installation_id(std::path::Path::new(&dir))
        .map_err(|_| CredentialError::Unavailable)?;
    let account = credentials::account_for(
        &installation,
        provider,
        endpoint,
        preferences.credential_ref.as_deref().unwrap_or_default(),
    );
    let client = credentials::IpcClient::new(locator, token);
    // The channel is a blocking local socket; this handler runs on the
    // framework runtime, and the supervisor answers in milliseconds.
    client.get(&account)
}
