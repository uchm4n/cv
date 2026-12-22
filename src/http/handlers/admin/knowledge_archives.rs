use laravel::prelude::*;

use crate::actions::knowledge_archives::{self, ArchiveImpact, ArchiveKind, PurgeInput};
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::{ArchiveRevisionInput, PurgeArchiveInput};
use crate::models::User;

fn parse_kind(kind: &str) -> laravel::Result<ArchiveKind> {
    ArchiveKind::parse(kind).ok_or_else(|| laravel::abort(404))
}

pub async fn store(
    Params((kind, id)): Params<(String, i64)>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<ArchiveRevisionInput>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let kind = parse_kind(&kind)?;
    knowledge_archives::archive(kind, id, form.revision).await?;
    let status = match kind {
        ArchiveKind::Subject => "Subject archived.",
        ArchiveKind::Chapter => "Lesson archived.",
    };
    Ok(Redirect::back().with("status", status))
}

pub async fn update(
    Params((kind, id)): Params<(String, i64)>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<ArchiveRevisionInput>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let kind = parse_kind(&kind)?;
    knowledge_archives::restore(kind, id, form.revision).await?;
    let status = match kind {
        ArchiveKind::Subject => "Subject restored.",
        ArchiveKind::Chapter => "Lesson restored.",
    };
    Ok(Redirect::back().with("status", status))
}

pub async fn destroy(
    Params((kind, id)): Params<(String, i64)>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<PurgeArchiveInput>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let kind = parse_kind(&kind)?;
    knowledge_archives::purge(
        kind,
        id,
        PurgeInput {
            revision: form.revision,
            confirmed: form.confirmed,
            impact: ArchiveImpact {
                aliases: form.impact.aliases,
                links: form.impact.links,
                relations: form.impact.relations,
                resources: form.impact.resources,
                outlines: form.impact.outlines,
                lessons: form.impact.lessons,
            },
        },
    )
    .await?;
    let status = match kind {
        ArchiveKind::Subject => "Subject permanently deleted.",
        ArchiveKind::Chapter => "Lesson permanently deleted.",
    };
    Ok(Redirect::back().with("status", status))
}
