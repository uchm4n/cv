use laravel::prelude::*;

use crate::actions::knowledge_catalog::{self, CategoryInput, DeleteCategory};
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::{DeleteCategoryInput, SaveCategory};
use crate::models::User;

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<SaveCategory>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    knowledge_catalog::save_category(
        None,
        CategoryInput {
            name: form.name,
            make_fallback: form.make_fallback,
            revision: form.revision,
        },
    )
    .await?;
    Ok(Redirect::back().with("status", "Category created."))
}

pub async fn update(
    Params(category_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<SaveCategory>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    knowledge_catalog::save_category(
        Some(category_id),
        CategoryInput {
            name: form.name,
            make_fallback: form.make_fallback,
            revision: form.revision,
        },
    )
    .await?;
    Ok(Redirect::back().with("status", "Category saved."))
}

pub async fn destroy(
    Params(category_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<DeleteCategoryInput>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    knowledge_catalog::delete_category(
        category_id,
        DeleteCategory {
            destination_id: form.destination_id,
            revision: form.revision,
            confirmed: form.confirmed,
        },
    )
    .await?;
    Ok(Redirect::back().with("status", "Category deleted."))
}
