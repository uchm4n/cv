use laravel::inertia::{self, Page};
use laravel::prelude::*;
use laravel::validation::InvalidInput;

use crate::actions::knowledge::{self, Review};
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::{ClearSuggestions, KnowledgeQuery, UpdateSuggestion};
use crate::models::User;
use crate::support::knowledge as knowledge_pages;

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(mut query): Query<KnowledgeQuery>,
) -> laravel::Result<Page> {
    ensure_knowledge_access(&user)?;
    query.category = None;
    query.company = None;
    query.role = None;
    query.scope = Default::default();
    let page = knowledge_pages::suggestions(&query).await?;
    let categories = knowledge_pages::category_names().await?;

    Ok(inertia::render(
        "admin/Knowledge/Suggestions",
        inertia::props! {
            filters => page.filters,
            remaining => page.remaining,
            pending_count => page.pending_count,
            navigation => page.navigation,
            suggestions => page.suggestions,
            categories => categories,
            disputes => page.disputes,
            merge_targets => page.merge_targets,
            pagination => page.pagination,
            dispute_pagination => page.dispute_pagination,
            server_now => page.server_now,
            next_expiry => page.next_expiry,
            cleanup_snapshot => page.cleanup_snapshot,
        },
    ))
}

pub async fn update(
    Params(topic_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<UpdateSuggestion>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    if form.action != "accept" && !form.category.is_missing() {
        return Err(field_error("category", "Only acceptance can set a category."));
    }
    let decision = match form.action.as_str() {
        "accept" => {
            if form.target_id.is_some() {
                return Err(field_error("target_id", "Only a merge can choose a target subject."));
            }
            Review::Accept(form.category.present().map(String::as_str))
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

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<ClearSuggestions>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    crate::actions::knowledge_cleanup::clear_all(&form.snapshot).await?;
    Ok(Redirect::to("/admin/knowledge-vault/suggestions").with("status", "Suggestions cleared."))
}
