use laravel::inertia::{self, Page};
use laravel::prelude::*;

use crate::actions::knowledge_catalog;
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::{KnowledgeQuery, UpdateTopic};
use crate::models::User;
use crate::support::knowledge::{self, EVIDENCE_PAGE_SIZE, EVIDENCE_PREVIEW_SIZE};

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
            categories => page.categories,
            topics => page.topics,
            pagination => page.pagination,
        },
    ))
}

pub async fn show(
    Params(topic_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Query(query): Query<KnowledgeQuery>,
    request: Request,
) -> laravel::Result<Page> {
    ensure_knowledge_access(&user)?;
    let partial_evidence = request.header("x-inertia-partial-component") == Some("admin/Knowledge/Show")
        && request.header("x-inertia-partial-data").is_some_and(|props| {
            let mut props = props.split(',').map(str::trim).filter(|prop| !prop.is_empty());
            props.next() == Some("evidence") && props.next().is_none()
        });
    let per_page = if query.cursor.is_some() {
        EVIDENCE_PAGE_SIZE
    } else {
        EVIDENCE_PREVIEW_SIZE
    };
    if partial_evidence {
        if !knowledge::topic_visible(topic_id).await? {
            return Err(laravel::abort(404));
        }
        let legacy_page = query.page.max(1);
        let evidence = if query.cursor.is_none() && legacy_page > 1 {
            let total = knowledge::evidence_total(topic_id, &query).await?;
            inertia::scroll_with(move || async move {
                knowledge::show_evidence_page(topic_id, &query, legacy_page, total).await
            })
        } else {
            inertia::scroll_with(move || async move { knowledge::show_evidence(topic_id, &query, per_page).await })
        };
        return Ok(inertia::render(
            "admin/Knowledge/Show",
            inertia::props! { evidence => evidence },
        ));
    }

    let page = knowledge::show(topic_id, &query).await?;
    let Some(page) = page else {
        return Err(laravel::abort(404));
    };
    let categories = knowledge::category_names().await?;
    let legacy_page = query.page.max(1);
    let evidence = if legacy_page > 1 {
        let total = page.pagination.total;
        inertia::scroll_with(move || async move {
            knowledge::show_evidence_page(topic_id, &query, legacy_page, total).await
        })
    } else {
        inertia::scroll_with(
            move || async move { knowledge::show_evidence(topic_id, &query, EVIDENCE_PREVIEW_SIZE).await },
        )
    };

    Ok(inertia::render(
        "admin/Knowledge/Show",
        inertia::props! {
            filters => page.filters,
            remaining => page.remaining,
            pending_count => page.pending_count,
            navigation => page.navigation,
            topic => page.topic,
            categories => categories,
            evidence => evidence,
            paths => page.paths,
            resources => page.resources,
            pagination => page.pagination,
            title_matches => page.title_matches,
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
    knowledge_catalog::move_topic(topic_id, &form.category).await?;
    Ok(Redirect::to(format!("/admin/knowledge-vault/topics/{topic_id}")).with("status", "Category saved."))
}
