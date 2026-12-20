use laravel::inertia::{self, Page};
use laravel::prelude::*;

use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::KnowledgeQuery;
use crate::models::User;
use crate::support::knowledge;

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<KnowledgeQuery>,
) -> laravel::Result<Page> {
    ensure_knowledge_access(&user)?;
    let page = knowledge::index(&query).await?;

    Ok(inertia::render(
        "admin/Knowledge/Index",
        inertia::props! {
            filters => page.filters,
            remaining => page.remaining,
            pending_count => page.pending_count,
            navigation => page.navigation,
            topics => page.topics,
            pagination => page.pagination,
        },
    ))
}

pub async fn show(
    Params(topic_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Query(query): Query<KnowledgeQuery>,
) -> laravel::Result<Page> {
    ensure_knowledge_access(&user)?;
    let Some(page) = knowledge::show(topic_id, &query).await? else {
        return Err(laravel::abort(404));
    };

    Ok(inertia::render(
        "admin/Knowledge/Show",
        inertia::props! {
            filters => page.filters,
            remaining => page.remaining,
            pending_count => page.pending_count,
            navigation => page.navigation,
            topic => page.topic,
            evidence => page.evidence,
            paths => page.paths,
            resources => page.resources,
            pagination => page.pagination,
            ai_configured => page.ai_configured,
            outline => page.outline,
            chapters => page.chapters,
            chapter => page.chapter,
        },
    ))
}
