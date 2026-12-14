use std::collections::HashSet;

use laravel::prelude::*;
use laravel::validation::invalid;

use crate::actions::scan_runs::{self, ScanStartError};
use crate::http::handlers::admin::requests::scans::StartScan;
use crate::models::User;
use crate::support::cvs;

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<StartScan>,
) -> laravel::Result<Redirect> {
    let mut seen = HashSet::new();
    let urls: Vec<String> = form
        .urls
        .split_whitespace()
        .filter(|url| seen.insert((*url).to_string()))
        .map(str::to_string)
        .collect();

    if urls.is_empty() {
        invalid!(urls => "Enter at least one URL.");
    }

    if urls.len() > 20 {
        invalid!(urls => "Scan at most 20 URLs at a time.");
    }

    let cv = match (form.cv_id, form.cv_type) {
        (Some(_), Some(_)) => invalid!(cv_id => "Choose a base CV profile by ID or legacy type, not both."),
        (Some(id), None) => match cvs::base(id).await? {
            Some(cv) => cv,
            None => invalid!(cv_id => "Choose an existing base CV profile."),
        },
        (None, Some(cv_type)) => match cvs::legacy_profile(cv_type).await? {
            Some(cv) => cv,
            None => invalid!(cv_type => "Choose a CV type that identifies exactly one base profile."),
        },
        (None, None) => invalid!(cv_id => "Choose a base CV profile."),
    };

    match scan_runs::start(
        user.id,
        &cv,
        urls,
        form.force.unwrap_or(false),
        form.max_jobs.unwrap_or(20) as usize,
    )
    .await
    {
        Ok(_) => Ok(Redirect::back()),
        Err(ScanStartError::AlreadyRunning) => {
            invalid!(urls => "A scan is already running. Wait for it to finish.")
        }
        Err(ScanStartError::Queue(_)) => {
            invalid!(urls => "Could not queue the scan. Check the queue connection and worker logs.")
        }
        Err(ScanStartError::Framework(error)) => Err(error),
    }
}
