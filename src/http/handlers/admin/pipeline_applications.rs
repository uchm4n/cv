use laravel::http::{Json, StatusCode};
use laravel::prelude::*;

use crate::actions::application;
use crate::models::{Pipeline, User};
use crate::services::application::ApplyError;
use crate::support::apply_runs::ApplyRunCard;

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
