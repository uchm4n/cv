use laravel::db;
use serde::Serialize;

use crate::http::handlers::admin::requests::knowledge::{KnowledgeQuery, KnowledgeScope, SettingsQuery};
use crate::support::knowledge::{self, KnowledgeFilters, Navigation};

#[derive(Clone, Debug, Serialize)]
pub struct SettingsCategoryRow {
    pub id: i64,
    pub name: String,
    pub source_label: Option<String>,
    pub is_fallback: bool,
    pub member_count: u64,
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
}

#[derive(db::FromRow)]
struct CategoryRow {
    id: i64,
    name: String,
    source_label: Option<String>,
    member_count: i64,
}

pub async fn index(query: &SettingsQuery) -> laravel::Result<SettingsPage> {
    let section = query
        .section
        .as_deref()
        .map(str::trim)
        .filter(|value| *value == "categories")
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
    Ok(SettingsPage {
        filters,
        pending_count,
        navigation,
        section,
        revision,
        categories,
        rows,
    })
}
