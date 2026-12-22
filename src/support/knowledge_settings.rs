use std::collections::HashMap;

use laravel::db;
use laravel::time::{Dates, Timestamp, ToSpan};
use serde::Serialize;

use crate::actions::knowledge_archives::{self, ArchiveImpact};
use crate::actions::knowledge_chapters::CLAIM_EXPIRY_SECONDS;
use crate::http::handlers::admin::requests::knowledge::{KnowledgeQuery, KnowledgeScope, SettingsQuery};
use crate::services::knowledge::key;
use crate::support::knowledge::{
    self, CHAPTER_READ_COLUMNS, ChapterReadRow, ChapterView, KnowledgeFilters, Navigation, PAGE_SIZE, Pagination,
};

#[derive(Clone, Debug, Serialize)]
pub struct SettingsCategoryRow {
    pub id: i64,
    pub name: String,
    pub source_label: Option<String>,
    pub is_fallback: bool,
    pub member_count: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsSubjectRow {
    pub id: i64,
    pub name: String,
    pub category_id: i64,
    pub category: String,
    pub status: String,
    pub archived: bool,
    pub aliases: Vec<String>,
    pub recognize_versions: bool,
    pub case_sensitive: bool,
    pub require_review: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsSubjectTarget {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsArchiveRow {
    pub kind: String,
    pub id: i64,
    pub name: String,
    pub detail: String,
    pub archived_at: Option<Timestamp>,
    pub revision: i64,
    pub parent_archived: bool,
    pub impact: ArchiveImpact,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsChapterRow {
    pub id: i64,
    pub topic_id: i64,
    pub subject: String,
    pub title: String,
    pub objective: String,
    pub source: String,
    pub state: String,
    pub revision: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsReindex {
    pub run_id: i64,
    pub after_id: i64,
    pub through_id: Option<i64>,
    pub remaining: u64,
    pub stale: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsPage {
    pub filters: KnowledgeFilters,
    pub pending_count: u64,
    pub navigation: Navigation,
    pub section: String,
    pub revision: i64,
    pub categories: Vec<String>,
    pub rows: Vec<SettingsCategoryRow>,
    pub subjects: Vec<SettingsSubjectRow>,
    pub subject_pagination: Pagination,
    pub selected_subject: Option<SettingsSubjectRow>,
    pub subject_targets: Vec<SettingsSubjectTarget>,
    pub chapters: Vec<SettingsChapterRow>,
    pub chapter_pagination: Pagination,
    pub selected_chapter: Option<ChapterView>,
    pub chapter_objective: Option<String>,
    pub archive: Vec<SettingsArchiveRow>,
    pub archive_pagination: Pagination,
    pub reindex: SettingsReindex,
}

#[derive(db::FromRow)]
struct CategoryRow {
    id: i64,
    name: String,
    source_label: Option<String>,
    member_count: i64,
}

#[derive(db::FromRow)]
struct SubjectReadRow {
    id: i64,
    name: String,
    category_id: i64,
    category: String,
    status: String,
    archived_at: Option<Timestamp>,
    recognize_versions: i64,
    case_sensitive: i64,
    require_review: i64,
}

#[derive(db::FromRow)]
struct SubjectAliasReadRow {
    topic_id: i64,
    key: String,
    spelling: String,
}

#[derive(db::FromRow)]
struct SubjectTargetRow {
    id: i64,
    name: String,
}

#[derive(db::FromRow)]
struct SubjectTopicStateRow {
    status: String,
    archived_at: Option<Timestamp>,
}

#[derive(db::FromRow)]
struct ArchivedSubjectRow {
    id: i64,
    name: String,
    category: String,
    archived_at: Option<Timestamp>,
}

#[derive(db::FromRow)]
struct ChapterSettingsReadRow {
    id: i64,
    topic_id: i64,
    subject: String,
    kind: String,
    objective: String,
    objective_key: String,
    state: String,
    started_at: Option<Timestamp>,
    content: Option<String>,
    model: Option<String>,
    generated_at: Option<Timestamp>,
    title: Option<String>,
    authorship: String,
    edited_at: Option<Timestamp>,
    revision: i64,
    archived_at: Option<Timestamp>,
    parent_archived_at: Option<Timestamp>,
}

#[derive(db::FromRow)]
struct ArchivedLessonRow {
    id: i64,
    subject: String,
    title: Option<String>,
    objective: String,
    revision: i64,
    archived_at: Option<Timestamp>,
    parent_archived: i64,
}

pub async fn index(query: &SettingsQuery) -> laravel::Result<Option<SettingsPage>> {
    let section = query
        .section
        .as_deref()
        .map(str::trim)
        .filter(|value| matches!(*value, "categories" | "subjects" | "chapters" | "archive"))
        .unwrap_or("categories")
        .to_string();
    let filters_query = KnowledgeQuery {
        q: query.q.clone(),
        category: None,
        company: None,
        role: None,
        scope: KnowledgeScope::Demand,
        page: query.page.max(1),
        dispute_page: 1,
        title_page: 1,
        chapter: None,
        cursor: None,
    };
    let (filters, navigation) = knowledge::navigation_for(&filters_query).await?;
    let pending_count = knowledge::pending_count().await?;
    let revision: i64 = db::table("knowledge_catalog_state")
        .filter(db::col("id").eq(1))
        .value("revision")
        .await?
        .unwrap_or_default();
    let reindex = crate::actions::knowledge::reindex_status().await?;
    let fallback_id: Option<i64> = db::table("knowledge_catalog_state")
        .filter(db::col("id").eq(1))
        .value("fallback_category_id")
        .await?;
    let rows: Vec<CategoryRow> = db::table("knowledge_categories")
        .left_join(
            "knowledge_topics",
            db::col("knowledge_topics.category_id").eq(db::col("knowledge_categories.id")),
        )
        .select((
            "knowledge_categories.id",
            "knowledge_categories.name",
            "knowledge_categories.source_label",
            db::raw!("count(knowledge_topics.id)").alias("member_count"),
        ))
        .group_by([
            "knowledge_categories.id",
            "knowledge_categories.name",
            "knowledge_categories.source_label",
        ])
        .order_by(db::col("knowledge_categories.id").asc())
        .get()
        .await?;
    let rows: Vec<SettingsCategoryRow> = rows
        .into_iter()
        .map(|row| SettingsCategoryRow {
            id: row.id,
            name: row.name,
            source_label: row.source_label,
            is_fallback: fallback_id == Some(row.id),
            member_count: row.member_count.max(0) as u64,
        })
        .collect();
    let categories = rows.iter().map(|row| row.name.clone()).collect();

    let mut subjects = Vec::new();
    let mut subject_pagination = Pagination {
        page: query.page.max(1),
        per_page: PAGE_SIZE,
        total: 0,
        last_page: 1,
    };
    let mut selected_subject = None;
    let mut subject_targets = Vec::new();
    let mut chapters = Vec::new();
    let mut chapter_pagination = Pagination {
        page: query.page.max(1),
        per_page: PAGE_SIZE,
        total: 0,
        last_page: 1,
    };
    let mut selected_chapter = None;
    let mut chapter_objective = None;
    let mut archive = Vec::new();
    let mut archive_pagination = Pagination {
        page: query.page.max(1),
        per_page: PAGE_SIZE,
        total: 0,
        last_page: 1,
    };

    if section == "subjects" {
        let raw_q = query.q.as_deref().unwrap_or_default().trim();
        let q_key = key(raw_q);
        let mut subject_query = subject_list_query();
        if !q_key.is_empty() {
            let aliases = db::table("knowledge_topic_aliases")
                .select(["id"])
                .filter(db::col("knowledge_topic_aliases.topic_id").eq(db::col("knowledge_topics.id")))
                .filter(db::raw!("instr(knowledge_topic_aliases.key, {q_key}) > 0"));
            subject_query = subject_query
                .filter(db::raw!("instr(lower(knowledge_topics.name), {q_key}) > 0") | db::exists(aliases));
        }
        let total = subject_query.count().await?;
        let page = query.page.max(1);
        subject_pagination = Pagination {
            page,
            per_page: PAGE_SIZE,
            total,
            last_page: total.div_ceil(PAGE_SIZE as u64).max(1),
        };
        let read_rows: Vec<SubjectReadRow> = subject_query
            .order_by(db::col("knowledge_topics.name").asc())
            .order_by(db::col("knowledge_topics.id").asc())
            .for_page(page as u64, PAGE_SIZE as u64)
            .get()
            .await?;
        subjects = subject_rows(read_rows).await?;

        if let Some(topic_id) = query.topic_id {
            let row = subject_list_query()
                .filter(db::col("knowledge_topics.id").eq(topic_id))
                .filter(db::col("knowledge_topics.status").eq("accepted"))
                .first::<SubjectReadRow>()
                .await?;
            if let Some(row) = row {
                selected_subject = subject_rows(vec![row]).await?.into_iter().next();
            }
        }

        subject_targets = active_subject_targets().await?;
    }

    if section == "chapters" {
        subject_targets = active_subject_targets().await?;
        if let Some(chapter_id) = query.chapter_id {
            let Some(chapter_row) = db::table("knowledge_chapters")
                .select(CHAPTER_READ_COLUMNS)
                .filter(db::col("id").eq(chapter_id))
                .first::<ChapterReadRow>()
                .await?
            else {
                return Ok(None);
            };
            if let Some(topic_id) = query.topic_id
                && topic_id != chapter_row.topic_id
            {
                return Ok(None);
            }
            let Some(topic) = db::table("knowledge_topics")
                .select(["id", "status", "archived_at"])
                .filter(db::col("id").eq(chapter_row.topic_id))
                .first::<SubjectTopicStateRow>()
                .await?
            else {
                return Ok(None);
            };
            if topic.status != "accepted" || topic.archived_at.is_some() {
                return Ok(None);
            }
            let rows: Vec<ChapterReadRow> = db::table("knowledge_chapters")
                .select(CHAPTER_READ_COLUMNS)
                .filter(db::col("topic_id").eq(chapter_row.topic_id))
                .filter(db::col("archived_at").is_null())
                .order_by(db::col("id").asc())
                .get()
                .await?;
            let Some(chapter) = knowledge::chapter_view(chapter_id, rows)? else {
                return Ok(None);
            };
            selected_chapter = Some(chapter);
            let row = subject_list_query()
                .filter(db::col("knowledge_topics.id").eq(chapter_row.topic_id))
                .filter(db::col("knowledge_topics.status").eq("accepted"))
                .first::<SubjectReadRow>()
                .await?;
            if let Some(row) = row {
                selected_subject = subject_rows(vec![row]).await?.into_iter().next();
            }
        } else if let Some(topic_id) = query.topic_id {
            let row = subject_list_query()
                .filter(db::col("knowledge_topics.id").eq(topic_id))
                .filter(db::col("knowledge_topics.status").eq("accepted"))
                .first::<SubjectReadRow>()
                .await?;
            if let Some(row) = row {
                selected_subject = subject_rows(vec![row]).await?.into_iter().next();
            }
        }

        let raw_q = query.q.as_deref().unwrap_or_default().trim();
        let q_key = key(raw_q);
        let selections: Vec<db::Selection> = vec![
            "knowledge_chapters.id".into(),
            "knowledge_chapters.topic_id".into(),
            db::raw!("knowledge_topics.name").alias("subject"),
            "knowledge_chapters.kind".into(),
            "knowledge_chapters.objective".into(),
            "knowledge_chapters.objective_key".into(),
            "knowledge_chapters.state".into(),
            "knowledge_chapters.started_at".into(),
            "knowledge_chapters.content".into(),
            "knowledge_chapters.model".into(),
            "knowledge_chapters.generated_at".into(),
            "knowledge_chapters.title".into(),
            "knowledge_chapters.authorship".into(),
            "knowledge_chapters.edited_at".into(),
            "knowledge_chapters.revision".into(),
            "knowledge_chapters.archived_at".into(),
            db::raw!("knowledge_topics.archived_at").alias("parent_archived_at"),
        ];
        let mut chapter_query = db::table("knowledge_chapters")
            .join(
                "knowledge_topics",
                db::col("knowledge_topics.id").eq(db::col("knowledge_chapters.topic_id")),
            )
            .select(selections)
            .filter(db::col("knowledge_chapters.kind").eq("lesson"))
            .filter(db::col("knowledge_topics.status").eq("accepted"));
        if !q_key.is_empty() {
            let title_key = q_key.clone();
            let subject_key = q_key.clone();
            chapter_query = chapter_query.filter(
                db::raw!(
                    "instr(lower(coalesce(knowledge_chapters.title, knowledge_chapters.objective)), {title_key}) > 0"
                ) | db::raw!("instr(lower(knowledge_topics.name), {subject_key}) > 0"),
            );
        }
        let total = chapter_query.count().await?;
        let page = query.page.max(1);
        chapter_pagination = Pagination {
            page,
            per_page: PAGE_SIZE,
            total,
            last_page: total.div_ceil(PAGE_SIZE as u64).max(1),
        };
        let read_rows: Vec<ChapterSettingsReadRow> = chapter_query
            .order_by(db::col("knowledge_topics.name").asc())
            .order_by(db::col("knowledge_chapters.id").asc())
            .for_page(page as u64, PAGE_SIZE as u64)
            .get()
            .await?;
        let cutoff = laravel::now().minus(CLAIM_EXPIRY_SECONDS.seconds()).timestamp();
        for row in read_rows {
            let read_row = ChapterReadRow {
                id: row.id,
                topic_id: row.topic_id,
                kind: row.kind.clone(),
                objective: row.objective.clone(),
                objective_key: row.objective_key.clone(),
                state: row.state.clone(),
                started_at: row.started_at,
                content: row.content.clone(),
                model: row.model.clone(),
                generated_at: row.generated_at,
                title: row.title.clone(),
                authorship: row.authorship.clone(),
                edited_at: row.edited_at,
                revision: row.revision,
            };
            let archived = row.archived_at.is_some() || row.parent_archived_at.is_some();
            let state = if archived {
                "archived".to_string()
            } else {
                knowledge::chapter_row_state(&read_row, cutoff).to_string()
            };
            let title = row
                .title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| row.objective.clone());
            let source = knowledge::canonical_authorship(&row.authorship)
                .unwrap_or("generated")
                .to_string();
            chapters.push(SettingsChapterRow {
                id: row.id,
                topic_id: row.topic_id,
                subject: row.subject,
                title,
                objective: row.objective,
                source,
                state,
                revision: row.revision,
            });
        }
        chapter_objective = query
            .objective
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
    }

    if section == "archive" {
        let archived_subjects: Vec<ArchivedSubjectRow> = db::table("knowledge_topics")
            .join(
                "knowledge_categories",
                db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
            )
            .select((
                "knowledge_topics.id",
                "knowledge_topics.name",
                db::raw!("knowledge_categories.name").alias("category"),
                "knowledge_topics.archived_at",
            ))
            .filter(db::col("knowledge_topics.status").eq("accepted"))
            .filter(db::col("knowledge_topics.archived_at").is_not_null())
            .order_by(db::col("knowledge_topics.id").asc())
            .get()
            .await?;
        let archived_lessons: Vec<ArchivedLessonRow> = db::table("knowledge_chapters")
            .join(
                "knowledge_topics",
                db::col("knowledge_topics.id").eq(db::col("knowledge_chapters.topic_id")),
            )
            .select((
                "knowledge_chapters.id",
                db::raw!("knowledge_topics.name").alias("subject"),
                "knowledge_chapters.title",
                "knowledge_chapters.objective",
                "knowledge_chapters.revision",
                "knowledge_chapters.archived_at",
                db::raw!("case when knowledge_topics.archived_at is not null then 1 else 0 end")
                    .alias("parent_archived"),
            ))
            .filter(db::col("knowledge_chapters.kind").eq("lesson"))
            .filter(db::col("knowledge_chapters.archived_at").is_not_null())
            .filter(db::col("knowledge_topics.status").eq("accepted"))
            .order_by(db::col("knowledge_chapters.id").asc())
            .get()
            .await?;
        let total = (archived_subjects.len() + archived_lessons.len()) as u64;
        let mut page = query.page.max(1);
        if let Some(chapter_id) = query.chapter_id
            && let Some(position) = archived_lessons.iter().position(|lesson| lesson.id == chapter_id)
        {
            page = ((archived_subjects.len() + position) / PAGE_SIZE + 1) as u32;
        } else if let Some(topic_id) = query.topic_id
            && let Some(position) = archived_subjects.iter().position(|subject| subject.id == topic_id)
        {
            page = (position / PAGE_SIZE + 1) as u32;
        }
        archive_pagination = Pagination {
            page,
            per_page: PAGE_SIZE,
            total,
            last_page: total.div_ceil(PAGE_SIZE as u64).max(1),
        };
        let start = (page.saturating_sub(1) as usize).saturating_mul(PAGE_SIZE);
        let subject_start = start.min(archived_subjects.len());
        let subject_end = (start + PAGE_SIZE).min(archived_subjects.len());
        let page_subjects = &archived_subjects[subject_start..subject_end];
        let page_subject_ids: Vec<i64> = page_subjects.iter().map(|subject| subject.id).collect();
        let subject_impacts = knowledge_archives::subject_impacts(&page_subject_ids).await?;
        for subject in page_subjects {
            archive.push(SettingsArchiveRow {
                kind: "subject".to_string(),
                id: subject.id,
                name: subject.name.clone(),
                detail: subject.category.clone(),
                archived_at: subject.archived_at,
                revision,
                parent_archived: false,
                impact: subject_impacts.get(&subject.id).cloned().unwrap_or_default(),
            });
        }
        let remaining = PAGE_SIZE - archive.len();
        if remaining > 0 {
            let lesson_start = start
                .saturating_sub(archived_subjects.len())
                .min(archived_lessons.len());
            let lesson_end = (lesson_start + remaining).min(archived_lessons.len());
            for lesson in &archived_lessons[lesson_start..lesson_end] {
                archive.push(SettingsArchiveRow {
                    kind: "chapter".to_string(),
                    id: lesson.id,
                    name: lesson.title.clone().unwrap_or_else(|| lesson.objective.clone()),
                    detail: lesson.subject.clone(),
                    archived_at: lesson.archived_at,
                    revision: lesson.revision,
                    parent_archived: lesson.parent_archived != 0,
                    impact: ArchiveImpact {
                        lessons: 1,
                        ..ArchiveImpact::default()
                    },
                });
            }
        }
    }

    Ok(Some(SettingsPage {
        filters,
        pending_count,
        navigation,
        section,
        revision,
        categories,
        rows,
        subjects,
        subject_pagination,
        selected_subject,
        subject_targets,
        chapters,
        chapter_pagination,
        selected_chapter,
        chapter_objective,
        archive,
        archive_pagination,
        reindex: SettingsReindex {
            run_id: reindex.run_id,
            after_id: reindex.after_id,
            through_id: reindex.through_id,
            remaining: reindex.remaining,
            stale: reindex.stale,
        },
    }))
}

async fn active_subject_targets() -> laravel::Result<Vec<SettingsSubjectTarget>> {
    let targets: Vec<SubjectTargetRow> = db::table("knowledge_topics")
        .select(["id", "name"])
        .filter(db::col("status").eq("accepted"))
        .filter(db::col("archived_at").is_null())
        .order_by(db::col("name").asc())
        .order_by(db::col("id").asc())
        .get()
        .await?;
    Ok(targets
        .into_iter()
        .map(|row| SettingsSubjectTarget {
            id: row.id,
            name: row.name,
        })
        .collect())
}

fn subject_list_query() -> db::Builder {
    db::table("knowledge_topics")
        .join(
            "knowledge_categories",
            db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
        )
        .select((
            "knowledge_topics.id",
            "knowledge_topics.name",
            "knowledge_topics.category_id",
            db::raw!("knowledge_categories.name").alias("category"),
            "knowledge_topics.status",
            "knowledge_topics.archived_at",
            "knowledge_topics.recognize_versions",
            "knowledge_topics.case_sensitive",
            "knowledge_topics.require_review",
        ))
        .filter(db::col("knowledge_topics.archived_at").is_null())
}

async fn subject_rows(rows: Vec<SubjectReadRow>) -> laravel::Result<Vec<SettingsSubjectRow>> {
    let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    let mut by_topic: HashMap<i64, Vec<SubjectAliasReadRow>> = HashMap::new();
    if !ids.is_empty() {
        let aliases: Vec<SubjectAliasReadRow> = db::table("knowledge_topic_aliases")
            .select(["topic_id", "key", "spelling"])
            .filter(db::col("topic_id").is_in(&ids))
            .order_by(db::col("id").asc())
            .get()
            .await?;
        for alias in aliases {
            by_topic.entry(alias.topic_id).or_default().push(alias);
        }
    }
    Ok(rows
        .into_iter()
        .map(|row| {
            let canonical_key = key(&row.name);
            let aliases = by_topic
                .remove(&row.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|alias| alias.key != canonical_key)
                .map(|alias| alias.spelling)
                .collect();
            SettingsSubjectRow {
                id: row.id,
                name: row.name,
                category_id: row.category_id,
                category: row.category,
                status: row.status,
                archived: row.archived_at.is_some(),
                aliases,
                recognize_versions: row.recognize_versions != 0,
                case_sensitive: row.case_sensitive != 0,
                require_review: row.require_review != 0,
            }
        })
        .collect())
}
