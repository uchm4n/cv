use laravel::prelude::*;
use serde::Deserialize;

use crate::http::handlers::admin::requests::scan_sources::CreatePickerSession;
use crate::models::{SourceMapping, User};
use crate::services::job_scan::mapping::validate_picked_mapping;
use crate::support::picker::{self, PickerData, PickerPreview, PickerSessionView};

#[derive(Deserialize, laravel::validation::Validate)]
pub struct PreviewMapping {
    pub mapping: serde_json::Value,
}

pub async fn create_session(
    Authenticated(_user): Authenticated<User>,
    Valid(form): Valid<CreatePickerSession>,
) -> laravel::Result<Json<PickerSessionView>> {
    match picker::create_session(&form.url, form.kind).await {
        Ok(session) => Ok(Json(session)),
        Err(message) => Err(laravel::abort_with(400, message)),
    }
}

pub async fn page(Params(id): Params<String>, Authenticated(_user): Authenticated<User>) -> laravel::Result<Response> {
    match picker::load_session_page(&id) {
        Some(html) => Ok(html
            .into_response()
            .with_header("content-type", "text/html; charset=utf-8")
            .with_header("cache-control", "no-store")),
        None => Err(laravel::abort(404)),
    }
}

pub async fn data(
    Params(id): Params<String>,
    Authenticated(_user): Authenticated<User>,
) -> laravel::Result<Json<PickerData>> {
    match picker::load_session_data(&id) {
        Some(data) => Ok(Json(data)),
        None => Err(laravel::abort(404)),
    }
}

pub async fn preview(
    Params(id): Params<String>,
    Authenticated(_user): Authenticated<User>,
    Json(form): Json<PreviewMapping>,
) -> laravel::Result<Json<PickerPreview>> {
    let mut mapping: SourceMapping = match serde_json::from_value(form.mapping) {
        Ok(mapping) => mapping,
        Err(error) => return Err(laravel::abort_with(422, format!("invalid mapping: {error}"))),
    };
    if let Err(message) = validate_picked_mapping(&mut mapping) {
        return Err(laravel::abort_with(422, message));
    }

    match picker::preview_mapping(&id, &mapping) {
        Some(preview) => Ok(Json(preview)),
        None => Err(laravel::abort(404)),
    }
}
