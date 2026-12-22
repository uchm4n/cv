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
    let Some(page) = knowledge_settings::index(&query).await? else {
        return Err(laravel::abort(404));
    };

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
            chapters => page.chapters,
            chapter_pagination => page.chapter_pagination,
            selected_chapter => page.selected_chapter,
            chapter_objective => page.chapter_objective,
            archive => page.archive,
            archive_pagination => page.archive_pagination,
            reindex => page.reindex,
        },
    ))
}
