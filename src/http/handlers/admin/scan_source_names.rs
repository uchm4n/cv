use laravel::model::update;
use laravel::prelude::*;
use serde::Serialize;

use crate::http::handlers::admin::requests::scan_sources::UpdateScanSourceName;
use crate::models::{ScanSource, User};

#[derive(Serialize)]
pub struct SavedName {
    pub name: Option<String>,
}

pub async fn update(
    mut scan_source: ScanSource,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<UpdateScanSourceName>,
) -> laravel::Result<Json<SavedName>> {
    if scan_source.user_id != user.id {
        return Err(laravel::abort(404));
    }

    let name = form
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);

    update!(scan_source { name: name.clone() }).await?;

    Ok(Json(SavedName { name }))
}
