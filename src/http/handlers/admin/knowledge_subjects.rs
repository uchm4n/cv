use laravel::prelude::*;

use crate::actions::knowledge_catalog::{self, SubjectInput};
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::SaveSubject;
use crate::models::User;

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<SaveSubject>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    knowledge_catalog::save_subject(
        None,
        SubjectInput {
            name: form.name,
            category_id: form.category_id,
            aliases: form.aliases.into_iter().map(Option::unwrap_or_default).collect(),
            keep_old_name: form.keep_old_name,
            recognize_versions: form.recognize_versions,
            case_sensitive: form.case_sensitive,
            require_review: form.require_review,
            revision: form.revision,
        },
    )
    .await?;
    Ok(Redirect::back().with("status", "Subject created."))
}

pub async fn update(
    Params(subject_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<SaveSubject>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    knowledge_catalog::save_subject(
        Some(subject_id),
        SubjectInput {
            name: form.name,
            category_id: form.category_id,
            aliases: form.aliases.into_iter().map(Option::unwrap_or_default).collect(),
            keep_old_name: form.keep_old_name,
            recognize_versions: form.recognize_versions,
            case_sensitive: form.case_sensitive,
            require_review: form.require_review,
            revision: form.revision,
        },
    )
    .await?;
    Ok(Redirect::back().with("status", "Subject saved."))
}
