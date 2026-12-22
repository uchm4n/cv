use laravel::prelude::*;
use laravel::validation::InvalidInput;

use crate::actions::knowledge;
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::ResolveKnowledgeMatch;
use crate::models::User;

pub async fn update(
    Params((topic_id, pipeline_id)): Params<(i64, i64)>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<ResolveKnowledgeMatch>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;

    match knowledge::resolve(topic_id, pipeline_id, form.extraction_id, form.decision).await {
        Ok(()) => Ok(Redirect::back().with("status", "Match decision saved.")),
        Err(error) if knowledge::is_stale_review(&error) => {
            let mut errors = InvalidInput::new();
            errors.add("extraction_id", "This match has changed. Refresh and try again.");
            Err(errors.into())
        }
        Err(error) => Err(error),
    }
}
