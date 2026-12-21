use laravel::inertia::{self, Page};
use laravel::prelude::*;

use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::SettingsQuery;
use crate::models::User;
use crate::support::knowledge_settings;

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<SettingsQuery>,
) -> laravel::Result<Page> {
    ensure_knowledge_access(&user)?;
    let page = knowledge_settings::index(&query).await?;

    Ok(inertia::render(
        "admin/Knowledge/Settings",
        inertia::props! {
            filters => page.filters,
            pending_count => page.pending_count,
            navigation => page.navigation,
            section => page.section,
            revision => page.revision,
            categories => page.categories,
            rows => page.rows,
            subjects => page.subjects,
            subject_pagination => page.subject_pagination,
            selected_subject => page.selected_subject,
            subject_targets => page.subject_targets,
            archive => page.archive,
            archive_pagination => page.archive_pagination,
            reindex => page.reindex,
        },
    ))
}
