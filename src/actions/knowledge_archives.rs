use std::collections::HashMap;

use laravel::db::{self, col, values};
use laravel::time::{Dates, Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

use crate::actions::knowledge_catalog::{advance_revision, invalid};
use crate::actions::knowledge_chapters::CLAIM_EXPIRY_SECONDS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveKind {
    Subject,
    Chapter,
}

impl ArchiveKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "subject" => Some(Self::Subject),
            "chapter" => Some(Self::Chapter),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Subject => "subject",
            Self::Chapter => "chapter",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveImpact {
    pub aliases: u64,
    pub links: u64,
    pub relations: u64,
    pub resources: u64,
    pub outlines: u64,
    pub lessons: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PurgeInput {
    pub revision: i64,
    pub confirmed: bool,
    pub impact: ArchiveImpact,
}

#[derive(db::FromRow)]
struct TopicStateRow {
    status: String,
    archived_at: Option<Timestamp>,
}

#[derive(db::FromRow)]
struct ChapterStateRow {
    topic_id: i64,
    kind: String,
    state: String,
    archived_at: Option<Timestamp>,
    revision: i64,
}

#[derive(db::FromRow)]
struct ImpactCountRow {
    topic_id: i64,
    total: i64,
}

#[derive(db::FromRow)]
struct ImpactChapterRow {
    topic_id: i64,
    kind: String,
    total: i64,
}

pub(crate) async fn subject_impacts(ids: &[i64]) -> laravel::Result<HashMap<i64, ArchiveImpact>> {
    let mut impacts: HashMap<i64, ArchiveImpact> = ids.iter().map(|&id| (id, ArchiveImpact::default())).collect();
    if ids.is_empty() {
        return Ok(impacts);
    }
    let aliases: Vec<ImpactCountRow> = db::table("knowledge_topic_aliases")
        .select((
            db::raw!("topic_id").alias("topic_id"),
            db::raw!("count(*)").alias("total"),
        ))
        .filter(col("topic_id").is_in(ids))
        .group_by(["topic_id"])
        .get()
        .await?;
    for row in aliases {
        if let Some(impact) = impacts.get_mut(&row.topic_id) {
            impact.aliases = row.total.max(0) as u64;
        }
    }
    let links: Vec<ImpactCountRow> = db::table("knowledge_topic_pipeline")
        .select((
            db::raw!("topic_id").alias("topic_id"),
            db::raw!("count(*)").alias("total"),
        ))
        .filter(col("topic_id").is_in(ids))
        .group_by(["topic_id"])
        .get()
        .await?;
    for row in links {
        if let Some(impact) = impacts.get_mut(&row.topic_id) {
            impact.links = row.total.max(0) as u64;
        }
    }
    let relations: Vec<(i64, i64)> = db::table("knowledge_topic_relations")
        .select(["parent_id", "child_id"])
        .filter(db::any([col("parent_id").is_in(ids), col("child_id").is_in(ids)]))
        .get()
        .await?;
    for (parent_id, child_id) in relations {
        if let Some(impact) = impacts.get_mut(&parent_id) {
            impact.relations += 1;
        }
        if child_id != parent_id
            && let Some(impact) = impacts.get_mut(&child_id)
        {
            impact.relations += 1;
        }
    }
    let resources: Vec<ImpactCountRow> = db::table("knowledge_resources")
        .select((
            db::raw!("topic_id").alias("topic_id"),
            db::raw!("count(*)").alias("total"),
        ))
        .filter(col("topic_id").is_in(ids))
        .group_by(["topic_id"])
        .get()
        .await?;
    for row in resources {
        if let Some(impact) = impacts.get_mut(&row.topic_id) {
            impact.resources = row.total.max(0) as u64;
        }
    }
    let chapters: Vec<ImpactChapterRow> = db::table("knowledge_chapters")
        .select((
            db::raw!("topic_id").alias("topic_id"),
            db::raw!("kind").alias("kind"),
            db::raw!("count(*)").alias("total"),
        ))
        .filter(col("topic_id").is_in(ids))
        .group_by(["topic_id", "kind"])
        .get()
        .await?;
    for row in chapters {
        if let Some(impact) = impacts.get_mut(&row.topic_id) {
            let total = row.total.max(0) as u64;
            if row.kind == "outline" {
                impact.outlines = total;
            } else if row.kind == "lesson" {
                impact.lessons = total;
            }
        }
    }
    Ok(impacts)
}

pub async fn impact(kind: ArchiveKind, id: i64) -> laravel::Result<ArchiveImpact> {
    match kind {
        ArchiveKind::Subject => {
            if !db::table("knowledge_topics").filter(col("id").eq(id)).exists().await? {
                return Err(laravel::abort(404));
            }
            let aliases = db::table("knowledge_topic_aliases")
                .filter(col("topic_id").eq(id))
                .count()
                .await? as u64;
            let links = db::table("knowledge_topic_pipeline")
                .filter(col("topic_id").eq(id))
                .count()
                .await? as u64;
            let relations = db::table("knowledge_topic_relations")
                .filter(db::any([col("parent_id").eq(id), col("child_id").eq(id)]))
                .count()
                .await? as u64;
            let resources = db::table("knowledge_resources")
                .filter(col("topic_id").eq(id))
                .count()
                .await? as u64;
            let outlines = db::table("knowledge_chapters")
                .filter(col("topic_id").eq(id))
                .filter(col("kind").eq("outline"))
                .count()
                .await? as u64;
            let lessons = db::table("knowledge_chapters")
                .filter(col("topic_id").eq(id))
                .filter(col("kind").eq("lesson"))
                .count()
                .await? as u64;
            Ok(ArchiveImpact {
                aliases,
                links,
                relations,
                resources,
                outlines,
                lessons,
            })
        }
        ArchiveKind::Chapter => {
            let Some(kind) = db::table("knowledge_chapters")
                .select(["kind"])
                .filter(col("id").eq(id))
                .value("kind")
                .await?
            else {
                return Err(laravel::abort(404));
            };
            let kind: String = kind;
            Ok(ArchiveImpact {
                aliases: 0,
                links: 0,
                relations: 0,
                resources: 0,
                outlines: u64::from(kind == "outline"),
                lessons: u64::from(kind == "lesson"),
            })
        }
    }
}

pub async fn archive(kind: ArchiveKind, id: i64, revision: i64) -> laravel::Result<()> {
    db::transaction_with_attempts(3, async move |_| match kind {
        ArchiveKind::Subject => archive_subject(id, revision).await,
        ArchiveKind::Chapter => archive_chapter(id, revision).await,
    })
    .await
}

pub async fn restore(kind: ArchiveKind, id: i64, revision: i64) -> laravel::Result<()> {
    db::transaction_with_attempts(3, async move |_| match kind {
        ArchiveKind::Subject => restore_subject(id, revision).await,
        ArchiveKind::Chapter => restore_chapter(id, revision).await,
    })
    .await
}

pub async fn purge(kind: ArchiveKind, id: i64, input: PurgeInput) -> laravel::Result<()> {
    db::transaction_with_attempts(3, async move |_| match kind {
        ArchiveKind::Subject => purge_subject(id, input).await,
        ArchiveKind::Chapter => purge_chapter(id, input).await,
    })
    .await
}

async fn topic_state(id: i64) -> laravel::Result<Option<TopicStateRow>> {
    db::table("knowledge_topics")
        .select(["status", "archived_at"])
        .filter(col("id").eq(id))
        .first::<TopicStateRow>()
        .await
}

async fn chapter_state(id: i64) -> laravel::Result<Option<ChapterStateRow>> {
    db::table("knowledge_chapters")
        .select(["topic_id", "kind", "state", "archived_at", "revision"])
        .filter(col("id").eq(id))
        .first::<ChapterStateRow>()
        .await
}

async fn require_live_parent(topic_id: i64) -> laravel::Result<()> {
    match topic_state(topic_id).await? {
        Some(parent) if parent.status == "accepted" && parent.archived_at.is_none() => Ok(()),
        _ => Err(invalid("revision", "Restore the parent subject first.")),
    }
}

async fn archive_subject(id: i64, revision: i64) -> laravel::Result<()> {
    advance_revision(Some(revision)).await?;
    let Some(topic) = topic_state(id).await? else {
        return Err(laravel::abort(404));
    };
    if topic.status != "accepted" {
        return Err(invalid("revision", "Only accepted subjects can be archived."));
    }
    if topic.archived_at.is_some() {
        return Err(invalid(
            "revision",
            "This subject is already archived. Refresh and try again.",
        ));
    }
    let now = laravel::now().timestamp();
    let cutoff = laravel::now().minus(CLAIM_EXPIRY_SECONDS.seconds()).timestamp();
    let live_claim = db::table("knowledge_chapters")
        .filter(col("topic_id").eq(id))
        .filter(col("state").eq("pending"))
        .filter(col("started_at").is_not_null())
        .filter(col("started_at").gt(cutoff))
        .exists()
        .await?;
    if live_claim {
        return Err(invalid(
            "chapters",
            "A chapter is still being generated. Wait for it to finish before archiving this subject.",
        ));
    }
    db::table("knowledge_chapters")
        .filter(col("topic_id").eq(id))
        .filter(col("state").eq("pending"))
        .filter(db::any([col("started_at").is_null(), col("started_at").le(cutoff)]))
        .update(values! {
            state: "failed",
            content: None::<db::Json<serde_json::Value>>,
            model: None::<String>,
            generated_at: None::<Timestamp>,
            updated_at: now,
        })
        .await?;
    let updated = db::table("knowledge_topics")
        .filter(col("id").eq(id))
        .filter(col("status").eq("accepted"))
        .filter(col("archived_at").is_null())
        .update(values! {
            archived_at: Some(now),
            updated_at: now,
        })
        .await?;
    if updated != 1 {
        return Err(invalid("revision", "This subject changed. Refresh and try again."));
    }
    Ok(())
}

async fn restore_subject(id: i64, revision: i64) -> laravel::Result<()> {
    advance_revision(Some(revision)).await?;
    let Some(topic) = topic_state(id).await? else {
        return Err(laravel::abort(404));
    };
    if topic.status != "accepted" || topic.archived_at.is_none() {
        return Err(invalid(
            "revision",
            "Only archived subjects can be restored. Refresh and try again.",
        ));
    }
    let updated = db::table("knowledge_topics")
        .filter(col("id").eq(id))
        .filter(col("status").eq("accepted"))
        .filter(col("archived_at").is_not_null())
        .update(values! {
            archived_at: None::<Timestamp>,
            updated_at: laravel::now(),
        })
        .await?;
    if updated != 1 {
        return Err(invalid("revision", "This subject changed. Refresh and try again."));
    }
    Ok(())
}

async fn archive_chapter(id: i64, revision: i64) -> laravel::Result<()> {
    let Some(chapter) = chapter_state(id).await? else {
        return Err(laravel::abort(404));
    };
    if chapter.kind != "lesson" {
        return Err(invalid("revision", "Only ready lessons can be archived."));
    }
    if chapter.revision != revision {
        return Err(invalid("revision", "The chapter changed. Refresh and try again."));
    }
    require_live_parent(chapter.topic_id).await?;
    if chapter.archived_at.is_some() {
        return Err(invalid(
            "revision",
            "This lesson is already archived. Refresh and try again.",
        ));
    }
    if chapter.state != "ready" {
        return Err(invalid("revision", "Only ready lessons can be archived."));
    }
    let now = laravel::now().timestamp();
    let updated = db::table("knowledge_chapters")
        .filter(col("id").eq(id))
        .filter(col("kind").eq("lesson"))
        .filter(col("state").eq("ready"))
        .filter(col("revision").eq(revision))
        .filter(col("archived_at").is_null())
        .update(values! {
            archived_at: Some(now),
            revision: revision + 1,
            updated_at: now,
        })
        .await?;
    if updated != 1 {
        return Err(invalid("revision", "The chapter changed. Refresh and try again."));
    }
    Ok(())
}

async fn restore_chapter(id: i64, revision: i64) -> laravel::Result<()> {
    let Some(chapter) = chapter_state(id).await? else {
        return Err(laravel::abort(404));
    };
    if chapter.kind != "lesson" {
        return Err(invalid("revision", "Only archived lessons can be restored."));
    }
    if chapter.revision != revision {
        return Err(invalid("revision", "The chapter changed. Refresh and try again."));
    }
    require_live_parent(chapter.topic_id).await?;
    if chapter.archived_at.is_none() || chapter.state != "ready" {
        return Err(invalid(
            "revision",
            "Only archived lessons can be restored. Refresh and try again.",
        ));
    }
    let now = laravel::now().timestamp();
    let updated = db::table("knowledge_chapters")
        .filter(col("id").eq(id))
        .filter(col("kind").eq("lesson"))
        .filter(col("state").eq("ready"))
        .filter(col("revision").eq(revision))
        .filter(col("archived_at").is_not_null())
        .update(values! {
            archived_at: None::<Timestamp>,
            revision: revision + 1,
            updated_at: now,
        })
        .await?;
    if updated != 1 {
        return Err(invalid("revision", "The chapter changed. Refresh and try again."));
    }
    Ok(())
}

async fn purge_subject(id: i64, input: PurgeInput) -> laravel::Result<()> {
    advance_revision(Some(input.revision)).await?;
    let Some(topic) = topic_state(id).await? else {
        return Err(laravel::abort(404));
    };
    if topic.status != "accepted" || topic.archived_at.is_none() {
        return Err(invalid(
            "revision",
            "Only archived subjects can be permanently deleted.",
        ));
    }
    if !input.confirmed {
        return Err(invalid(
            "confirmed",
            "Confirm that you want to permanently delete this subject.",
        ));
    }
    let current = impact(ArchiveKind::Subject, id).await?;
    if current != input.impact {
        return Err(invalid(
            "impact",
            "The affected records changed. Review the impact and try again.",
        ));
    }
    let deleted = db::table("knowledge_topics")
        .filter(col("id").eq(id))
        .filter(col("status").eq("accepted"))
        .filter(col("archived_at").is_not_null())
        .delete()
        .await?;
    if deleted == 0 {
        return Err(invalid("revision", "This subject changed. Refresh and try again."));
    }
    Ok(())
}

async fn purge_chapter(id: i64, input: PurgeInput) -> laravel::Result<()> {
    let Some(chapter) = chapter_state(id).await? else {
        return Err(laravel::abort(404));
    };
    if chapter.kind != "lesson" {
        return Err(invalid("revision", "Only archived lessons can be permanently deleted."));
    }
    if chapter.revision != input.revision {
        return Err(invalid("revision", "The chapter changed. Refresh and try again."));
    }
    require_live_parent(chapter.topic_id).await?;
    if chapter.archived_at.is_none() {
        return Err(invalid("revision", "Only archived lessons can be permanently deleted."));
    }
    if !input.confirmed {
        return Err(invalid(
            "confirmed",
            "Confirm that you want to permanently delete this lesson.",
        ));
    }
    let current = impact(ArchiveKind::Chapter, id).await?;
    if current != input.impact {
        return Err(invalid(
            "impact",
            "The affected records changed. Review the impact and try again.",
        ));
    }
    let deleted = db::table("knowledge_chapters")
        .filter(col("id").eq(id))
        .filter(col("kind").eq("lesson"))
        .filter(col("revision").eq(input.revision))
        .filter(col("archived_at").is_not_null())
        .delete()
        .await?;
    if deleted == 0 {
        return Err(invalid("revision", "The chapter changed. Refresh and try again."));
    }
    Ok(())
}
