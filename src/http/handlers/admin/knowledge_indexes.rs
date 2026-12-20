use laravel::prelude::*;

use crate::actions::knowledge;
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::IndexSavedJobs;
use crate::models::User;

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(_form): Valid<IndexSavedJobs>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let indexed = knowledge::index_batch().await?;
    let status = match indexed {
        1 => "Indexed 1 saved job.".to_string(),
        count => format!("Indexed {count} saved jobs."),
    };
    Ok(Redirect::back().with("status", status))
}
