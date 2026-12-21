use laravel::prelude::*;

use crate::actions::knowledge_catalog::{self, ReclaimInput};
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::ReclaimSuggestion;
use crate::models::User;

pub async fn store(
    Params(topic_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<ReclaimSuggestion>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let merged = form.target_id.is_some();
    knowledge_catalog::reclaim(
        topic_id,
        ReclaimInput {
            target_id: form.target_id,
            revision: form.revision,
        },
    )
    .await?;
    let message = if merged {
        "Suggestion merged. Fresh matching or reindexing saved jobs can recover supporting text still present."
    } else {
        "Suggestion reclaimed. Fresh matching or reindexing saved jobs can recover supporting text still present."
    };
    Ok(Redirect::back().with("status", message))
}
