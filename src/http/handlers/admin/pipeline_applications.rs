use laravel::http::{Json, StatusCode};
use laravel::prelude::*;

use crate::actions::application;
use crate::models::{Pipeline, PipelineStatus, User};
use crate::services::application::ApplyError;
use crate::support::apply_runs::{self, ApplyRunCard};

pub async fn store(Authenticated(user): Authenticated<User>, pipeline: Pipeline) -> laravel::Result<Response> {
    match application::start(&user, &pipeline).await {
        Ok(run) => Ok(Json(serde_json::json!({ "run": ApplyRunCard::from(&run) }))
            .into_response()
            .with_status(StatusCode::ACCEPTED)),
        Err(error) => {
            let status = match &error {
                ApplyError::AlreadyRunning { .. } | ApplyError::AlreadyApplied => StatusCode::CONFLICT,
                ApplyError::MissingEvaluation
                | ApplyError::NoCv
                | ApplyError::ProfileMismatch
                | ApplyError::Headless
                | ApplyError::NonPublicUrl => StatusCode::UNPROCESSABLE_ENTITY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            let mut body = serde_json::json!({ "message": error.to_string() });

            if let ApplyError::AlreadyRunning { run_id } = error {
                body["run_id"] = serde_json::json!(run_id);
            }

            Ok(Json(body).into_response().with_status(status))
        }
    }
}

pub async fn mark_applied(pipeline: Pipeline) -> laravel::Result<Response> {
    if pipeline.applied_at.is_none() && pipeline.status != PipelineStatus::Evaluated {
        return Ok(Json(serde_json::json!({
            "message": "Only evaluated jobs can be marked as applied."
        }))
        .into_response()
        .with_status(StatusCode::UNPROCESSABLE_ENTITY));
    }

    apply_runs::mark_applied(pipeline.id).await?;
    let pipeline = Pipeline::find_or_fail(pipeline.id).await?;

    Ok(Json(serde_json::json!({ "applied_at": pipeline.applied_at })).into_response())
}
