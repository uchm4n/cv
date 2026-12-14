use laravel::http::{Json, StatusCode};
use laravel::prelude::*;

use crate::config::services::Ai;
use crate::http::handlers::admin::requests::cv_imports::{ConfirmCvImport, ImportCvPdf, ImportCvProfile};
use crate::models::User;
use crate::services::ai::AiClient;
use crate::services::cv_import::{self, AiDestination};

/// Validate an uploaded profile file and stage it for review. No database
/// row is created here; the preview form saves through the normal store.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    session: Session,
    Valid(form): Valid<ImportCvProfile>,
) -> laravel::Result<Redirect> {
    let bytes = form.file.bytes().await?;
    let draft = cv_import::parse_profile(&bytes)
        .await
        .map_err(|error| cv_import::file_error(&error))?;
    let handle = cv_import::stage_draft(user.id, &draft).await?;
    cv_import::remember_handle(&session, &handle);

    Ok(Redirect::to(format!("/admin/cv/create?draft={handle}")))
}

/// Discard every staged preview in this session.
pub async fn destroy(session: Session) -> laravel::Result<Redirect> {
    cv_import::clear_session_drafts(&session);
    cv_import::clear_session_pdf_texts(&session);

    Ok(Redirect::to("/admin/cv"))
}

/// Extract text from an uploaded PDF locally and stage the text — never the
/// raw bytes — under a private handle. No provider is contacted here; the
/// summary names the configured destination so consent can be asked first.
pub async fn store_pdf(
    Authenticated(user): Authenticated<User>,
    session: Session,
    Valid(form): Valid<ImportCvPdf>,
) -> laravel::Result<Json<serde_json::Value>> {
    let bytes = form.file.bytes().await?;
    let extracted = laravel::task::spawn_blocking(move || cv_import::extract_pdf(&bytes))
        .await?
        .map_err(|error| cv_import::file_error(&error))?;
    let destination = cv_import::current_destination();
    let handle = cv_import::stage_pdf_text_at(user.id, &extracted, &destination).await?;
    cv_import::remember_pdf_handle(&session, &handle);

    let ai = laravel::config().section::<Ai>().clone();
    let configured = AiClient::new(&ai).is_ok();

    Ok(Json(serde_json::json!({
        "handle": handle,
        "pages": extracted.pages,
        "characters": extracted.text.chars().count(),
        "destination": destination_json(&destination),
        "ai_revision": destination.ai_revision,
        "configured": configured,
    })))
}

fn destination_json(destination: &AiDestination) -> serde_json::Value {
    serde_json::json!({
        "provider": destination.provider,
        "model": destination.model,
        "host": destination.host,
    })
}

fn destination_changed(destination: &AiDestination) -> Response {
    Json(serde_json::json!({
        "error": "destination_changed",
        "destination": destination_json(destination),
        "ai_revision": destination.ai_revision,
    }))
    .into_response()
    .with_status(StatusCode::CONFLICT)
}

fn expired() -> Response {
    Json(serde_json::json!({ "error": "expired" }))
        .into_response()
        .with_status(StatusCode::NOT_FOUND)
}

/// Confirm a disclosed AI destination and generate a reviewable draft
/// from the staged text. The handle is claimed atomically first (so a
/// doubled confirmation cannot send twice); consent, the exact
/// presented revision, and the current destination are then checked
/// against the claimed snapshot. On mismatch nothing is sent: the
/// snapshot is rebound to the current destination under the claim, the
/// claim is released, and the refreshed disclosure is returned for
/// renewed consent. The AI client is built only after that check, from
/// the same config snapshot the check validated. Nothing is written to
/// the database — the draft is only staged.
pub async fn store_draft(
    Authenticated(user): Authenticated<User>,
    session: Session,
    Params(handle): Params<String>,
    Valid(form): Valid<ConfirmCvImport>,
) -> laravel::Result<Response> {
    if !cv_import::session_pdf_handles(&session)
        .iter()
        .any(|staged| staged == &handle)
    {
        return Ok(expired());
    }

    let claimed = match cv_import::claim_pdf_text(user.id, &handle) {
        Ok(claimed) => claimed,
        Err(_) => return Ok(expired()),
    };

    let config = laravel::config().section::<Ai>().clone();
    let current = cv_import::destination_for_config(&config);
    if !cv_import::consent_matches(&claimed.destination, form.ai_revision, &current) {
        cv_import::rebind_pdf_text(&handle, &current);
        cv_import::release_pdf_text(&handle);
        return Ok(destination_changed(&current));
    }

    let ai = match AiClient::new(&config) {
        Ok(ai) => ai,
        Err(_) => {
            cv_import::release_pdf_text(&handle);
            return Ok(Json(serde_json::json!({
                "error": "not_configured",
                "destination": destination_json(&current),
                "ai_revision": current.ai_revision,
            }))
            .into_response()
            .with_status(StatusCode::UNPROCESSABLE_ENTITY));
        }
    };

    match cv_import::draft_from_text(&ai, &claimed.extracted.text).await {
        Ok(_draft) if !cv_import::claimed_pdf_exists(&handle) => Ok(expired()),
        Ok(draft) => {
            let draft_handle = match cv_import::stage_draft(user.id, &draft).await {
                Ok(handle) => handle,
                Err(error) => {
                    cv_import::release_pdf_text(&handle);
                    return Err(error);
                }
            };
            cv_import::complete_pdf_text(&handle);
            cv_import::forget_pdf_handle(&session, &handle);
            cv_import::remember_handle(&session, &draft_handle);

            Ok(Json(serde_json::json!({
                "redirect": format!("/admin/cv/create?draft={draft_handle}"),
            }))
            .into_response())
        }
        Err(error) => {
            cv_import::release_pdf_text(&handle);

            Ok(Json(serde_json::json!({
                "error": "generation_failed",
                "message": error.to_string(),
            }))
            .into_response()
            .with_status(StatusCode::UNPROCESSABLE_ENTITY))
        }
    }
}

/// Cancel a staged PDF text, removing it immediately. Text held by an
/// in-flight generation claim can be cancelled too; its result is then
/// discarded instead of staged when generation returns.
pub async fn destroy_pdf(
    Authenticated(user): Authenticated<User>,
    session: Session,
    Params(handle): Params<String>,
) -> laravel::Result<Json<serde_json::Value>> {
    let staged_or_claimed =
        cv_import::load_pdf_text(user.id, &handle).is_ok() || cv_import::load_claimed_pdf(user.id, &handle).is_ok();
    if staged_or_claimed {
        cv_import::clear_pdf_text(&handle);
        cv_import::forget_pdf_handle(&session, &handle);
        Ok(Json(serde_json::json!({ "ok": true })))
    } else {
        Err(laravel::abort(404))
    }
}
