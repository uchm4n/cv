use laravel::db::{self, values};
use laravel::inertia::{self, Page};
use laravel::prelude::*;

use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::{KnowledgeQuery, UpdateTopic};
use crate::models::User;
use crate::services::knowledge::CATEGORIES;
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
            categories => CATEGORIES,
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

pub async fn update(
    Params(topic_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<UpdateTopic>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let updated = db::table("knowledge_topics")
        .filter(db::col("id").eq(topic_id))
        .filter(db::col("status").eq("accepted"))
        .update(values! { category: form.category, updated_at: laravel::now() })
        .await?;
    if updated == 0 {
        return Err(laravel::abort(404));
    }
    Ok(Redirect::to(format!("/admin/knowledge-vault/topics/{topic_id}")).with("status", "Category saved."))
}
