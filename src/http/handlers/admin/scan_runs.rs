use laravel::prelude::*;

use crate::models::{ScanRun, User};
use crate::support::scan_runs::ScanRunCard;

pub async fn show(scan_run: ScanRun, Authenticated(user): Authenticated<User>) -> laravel::Result<Json<ScanRunCard>> {
    if scan_run.user_id != user.id {
        return Err(laravel::abort(404));
    }

    Ok(Json(ScanRunCard::from(&scan_run)))
}
