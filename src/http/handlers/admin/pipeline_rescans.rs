use laravel::prelude::*;

use crate::actions::scan_runs::{self, ScanStartError};
use crate::models::{Pipeline, User};
use crate::support::cvs;

pub async fn store(pipeline: Pipeline, Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    let Some(cv) = cvs::scan_profile().await? else {
        return Ok(Redirect::back().with("status", "No base CV profile. Add one in the CV editor."));
    };

    match scan_runs::rescan(user.id, &cv, &pipeline).await {
        Ok(_) => Ok(Redirect::back()),
        Err(ScanStartError::AlreadyRunning) => {
            Ok(Redirect::back().with("status", "A scan is already running. Wait for it to finish."))
        }
        Err(ScanStartError::Queue(_)) => Ok(Redirect::back().with(
            "status",
            "Could not queue the scan. Check the queue connection and worker logs.",
        )),
        Err(ScanStartError::Framework(error)) => Err(error),
    }
}
