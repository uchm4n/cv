use laravel::prelude::*;

use crate::actions::knowledge;
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::{AdvanceKnowledgeReindex, StartKnowledgeReindex};
use crate::models::User;

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<StartKnowledgeReindex>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    knowledge::start_reindex(form.revision).await?;
    Ok(Redirect::back().with("status", "Reindex started."))
}

pub async fn update(
    Params(run_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<AdvanceKnowledgeReindex>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let indexed = knowledge::reindex_batch(run_id, form.after_id).await?;
    let status = match indexed {
        1 => "Reindexed 1 saved job.".to_string(),
        count => format!("Reindexed {count} saved jobs."),
    };
    Ok(Redirect::back().with("status", status))
}
