use laravel::http::{Json, StatusCode};
use laravel::prelude::*;
use laravel::workflow::{self, Resumed};

use crate::models::{ApplyRun, ApplyRunStatus, User};
use crate::services::application::{ApplyError, ambiguous_tabs_message};
use crate::support::apply_runs::{self, ApplyTabState};
use crate::workflows::{ApplyCommand, apply_resume_token};

pub async fn resume(Authenticated(user): Authenticated<User>, apply_run: ApplyRun) -> laravel::Result<Response> {
    if apply_run.user_id != user.id {
        return Err(laravel::abort(404));
    }

    if apply_run.status != ApplyRunStatus::NeedsHuman {
        return Ok(
            Json(serde_json::json!({ "message": "This run is not waiting for you." }))
                .into_response()
                .with_status(StatusCode::CONFLICT),
        );
    }

    let tab_state = apply_runs::live_tab_state(&apply_run).await;
    if tab_state != ApplyTabState::Live {
        let message = match tab_state {
            ApplyTabState::Missing => {
                let message = ApplyError::TabClosed.to_string();
                apply_runs::set_status(apply_run.id, ApplyRunStatus::NeedsHuman, Some(&message), None).await?;
                message
            }
            ApplyTabState::Ambiguous => {
                let message = ambiguous_tabs_message();
                apply_runs::set_status(apply_run.id, ApplyRunStatus::NeedsHuman, Some(&message), None).await?;
                message
            }
            ApplyTabState::Unavailable => {
                if crate::config::services::server_mode() {
                    "The automation browser is unavailable; check the server display and retry.".to_string()
                } else {
                    "The automation browser is unavailable; check the browser window and retry.".to_string()
                }
            }
            ApplyTabState::Live => unreachable!(),
        };

        return Ok(Json(serde_json::json!({ "message": message, "tab_state": tab_state }))
            .into_response()
            .with_status(StatusCode::CONFLICT));
    }

    match workflow::resume(
        apply_resume_token(apply_run.id),
        ApplyCommand::Resume { phase: apply_run.phase },
    )
    .await?
    {
        Resumed::Delivered | Resumed::Pending => Ok(StatusCode::ACCEPTED.into_response()),
        Resumed::NotFound => Ok(Json(
            serde_json::json!({ "message": "The run is no longer waiting. Start Apply again." }),
        )
        .into_response()
        .with_status(StatusCode::CONFLICT)),
        // `Resumed` is #[non_exhaustive]; a future outcome still delivered the resume.
        _ => Ok(StatusCode::ACCEPTED.into_response()),
    }
}

pub async fn cancel(Authenticated(user): Authenticated<User>, apply_run: ApplyRun) -> laravel::Result<Response> {
    if apply_run.user_id != user.id {
        return Err(laravel::abort(404));
    }

    if !apply_run.status.is_active() {
        return Ok(Json(serde_json::json!({ "message": "This run has already finished." }))
            .into_response()
            .with_status(StatusCode::CONFLICT));
    }

    apply_runs::set_status(apply_run.id, ApplyRunStatus::Cancelled, Some("Cancelled."), None).await?;

    if let Some(run_id) = apply_run.workflow_run_id
        && let Err(error) = workflow::cancel(run_id).reason("Cancelled from the drawer.").await
    {
        tracing::warn!(%error, "apply workflow cancel failed");
    }

    Ok(StatusCode::ACCEPTED.into_response())
}
