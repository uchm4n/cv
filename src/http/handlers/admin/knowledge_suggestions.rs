use laravel::prelude::*;
use laravel::validation::InvalidInput;

use crate::actions::knowledge::{self, Review};
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::UpdateSuggestion;
use crate::models::User;

pub async fn update(
    Params(topic_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<UpdateSuggestion>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let decision = match form.action.as_str() {
        "accept" => {
            if form.target_id.is_some() {
                return Err(field_error("target_id", "Only a merge can choose a target subject."));
            }
            Review::Accept
        }
        "dismiss" => {
            if form.target_id.is_some() {
                return Err(field_error("target_id", "Only a merge can choose a target subject."));
            }
            Review::Dismiss
        }
        "merge" => match form.target_id {
            Some(target_id) => Review::Merge(target_id),
            None => return Err(field_error("target_id", "Choose a subject to merge into.")),
        },
        _ => return Err(field_error("action", "Choose accept, merge, or dismiss.")),
    };

    match knowledge::review(topic_id, decision).await {
        Ok(()) => Ok(Redirect::back().with("status", "Suggestion updated.")),
        Err(error) if knowledge::is_stale_review(&error) => Err(field_error(
            "action",
            "This suggestion has already been reviewed. Refresh and try again.",
        )),
        Err(error) => Err(error),
    }
}

fn field_error(field: &str, message: &str) -> laravel::Error {
    let mut errors = InvalidInput::new();
    errors.add(field, message);
    errors.into()
}
