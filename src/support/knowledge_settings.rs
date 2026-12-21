use laravel::db;
use laravel::time::Timestamp;
use serde::Serialize;

use crate::http::handlers::admin::requests::knowledge::{KnowledgeQuery, KnowledgeScope, SettingsQuery};
use crate::services::knowledge::key;
use crate::support::knowledge::{self, KnowledgeFilters, Navigation, PAGE_SIZE, Pagination};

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
    key: String,
    spelling: String,
}

#[derive(db::FromRow)]
struct SubjectTargetRow {
    id: i64,
    name: String,
}

pub async fn index(query: &SettingsQuery) -> laravel::Result<SettingsPage> {
    let section = query
        .section
        .as_deref()
        .map(str::trim)
        .filter(|value| matches!(*value, "categories" | "subjects"))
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
        for row in read_rows {
            subjects.push(subject_row(row).await?);
        }

        if let Some(topic_id) = query.topic_id {
            let row = subject_list_query()
                .filter(db::col("knowledge_topics.id").eq(topic_id))
                .filter(db::col("knowledge_topics.status").eq("accepted"))
                .first::<SubjectReadRow>()
                .await?;
            if let Some(row) = row {
                selected_subject = Some(subject_row(row).await?);
            }
        }

        let targets: Vec<SubjectTargetRow> = db::table("knowledge_topics")
            .select(["id", "name"])
            .filter(db::col("status").eq("accepted"))
            .filter(db::col("archived_at").is_null())
            .order_by(db::col("name").asc())
            .order_by(db::col("id").asc())
            .get()
            .await?;
        subject_targets = targets
            .into_iter()
            .map(|row| SettingsSubjectTarget {
                id: row.id,
                name: row.name,
            })
            .collect();
    }

    Ok(SettingsPage {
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
    })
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

async fn subject_row(row: SubjectReadRow) -> laravel::Result<SettingsSubjectRow> {
    let canonical_key = key(&row.name);
    let aliases: Vec<String> = db::table("knowledge_topic_aliases")
        .select(["key", "spelling"])
        .filter(db::col("topic_id").eq(row.id))
        .order_by(db::col("id").asc())
        .get::<SubjectAliasReadRow>()
        .await?
        .into_iter()
        .filter(|alias| alias.key != canonical_key)
        .map(|alias| alias.spelling)
        .collect();
    Ok(SettingsSubjectRow {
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
    })
}
