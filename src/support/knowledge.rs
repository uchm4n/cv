use std::collections::{HashMap, HashSet};
use std::ops::Range;

use laravel::db;
use laravel::pagination::{CursorPaginator, Paginator};
use laravel::time::{Dates, Timestamp, ToSpan};
use serde::Serialize;

use crate::actions::knowledge_chapters::CLAIM_EXPIRY_SECONDS;
use crate::config::services::Ai;
use crate::http::handlers::admin::requests::knowledge::{KnowledgeQuery, KnowledgeScope};
use crate::models::{ChapterAuthorship, ChapterKind, KnowledgeCategory, Passage};
use crate::services::ai::AiClient;
use crate::services::job_scan::mapping::body_hash;
use crate::services::knowledge::handbook::{self, Content};
use crate::services::knowledge::{EXTRACTION_CONTRACT, Field, key};

pub const PAGE_SIZE: usize = 25;
pub const EVIDENCE_PREVIEW_SIZE: u64 = 3;
pub const EVIDENCE_PAGE_SIZE: u64 = 25;
pub(crate) const RETENTION_SECONDS: i64 = 259_200;

const DECISIONS: [&str; 3] = ["accept", "merge", "dismiss"];
const MATCH_DECISIONS: [&str; 5] = ["required", "alternative", "preferred", "responsibility", "excluded"];

#[derive(Clone, Debug, Default, Serialize)]
pub struct TopicCounts {
    pub postings: u64,
    pub companies: u64,
    pub required: u64,
    pub alternative: u64,
    pub preferred: u64,
    pub responsibility: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TopicSummary {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub counts: TopicCounts,
}

#[derive(Clone, Debug, Serialize)]
pub struct KnowledgeFilters {
    pub q: String,
    pub category: String,
    pub company: String,
    pub role: String,
    pub scope: KnowledgeScope,
}

#[derive(Clone, Debug, Serialize)]
pub struct Navigation {
    pub categories: Vec<NavigationCategory>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NavigationCategory {
    pub name: String,
    pub topics: Vec<NavigationTopic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NavigationTopic {
    pub id: i64,
    pub name: String,
    pub postings: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Pagination {
    pub page: u32,
    pub per_page: usize,
    pub total: u64,
    pub last_page: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct IndexPage {
    pub filters: KnowledgeFilters,
    pub remaining: u64,
    pub pending_count: u64,
    pub navigation: Navigation,
    pub categories: Vec<String>,
    pub topics: Vec<TopicSummary>,
    pub pagination: Pagination,
}

#[derive(Clone, Debug, Serialize)]
pub struct EvidencePassage {
    pub heading: Option<String>,
    pub quote: String,
    pub version: Option<String>,
    pub group: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EvidenceRow {
    pub pipeline_id: i64,
    pub company: Option<String>,
    pub title: Option<String>,
    pub evaluated_at: Timestamp,
    pub intent: String,
    pub passages: Vec<EvidencePassage>,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct TitleMatchRow {
    pub pipeline_id: i64,
    pub company: Option<String>,
    pub title: Option<String>,
    pub evaluated_at: Timestamp,
}

#[derive(Clone, Debug, Serialize)]
pub struct TitleMatches {
    pub rows: Vec<TitleMatchRow>,
    pub pagination: Pagination,
}

#[derive(Clone, Debug, Serialize)]
pub struct TopicLink {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResourceView {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct OutlineObjectiveView {
    pub objective: String,
    pub chapter_id: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct OutlineView {
    pub id: i64,
    pub state: String,
    pub objectives: Vec<OutlineObjectiveView>,
    pub model: Option<String>,
    pub generated_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ChapterSummaryView {
    pub id: i64,
    pub kind: String,
    pub objective: Option<String>,
    pub state: String,
    pub title: Option<String>,
    pub revision: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ChapterView {
    pub id: i64,
    pub kind: String,
    pub objective: String,
    pub title: String,
    pub content: Content,
    pub authorship: String,
    pub model: Option<String>,
    pub generated_at: Option<Timestamp>,
    pub edited_at: Option<Timestamp>,
    pub revision: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShowPage {
    pub filters: KnowledgeFilters,
    pub remaining: u64,
    pub pending_count: u64,
    pub navigation: Navigation,
    pub topic: TopicSummary,
    pub paths: Vec<Vec<TopicLink>>,
    pub resources: Vec<ResourceView>,
    pub pagination: Pagination,
    pub title_matches: TitleMatches,
    pub ai_configured: bool,
    pub outline: Option<OutlineView>,
    pub chapters: Vec<ChapterSummaryView>,
    pub chapter: Option<ChapterView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct KnowledgeExcerpt {
    pub pipeline_id: i64,
    pub extraction_id: i64,
    pub company: Option<String>,
    pub title: Option<String>,
    pub evaluated_at: Timestamp,
    pub intent: String,
    pub heading: Option<String>,
    pub quote: String,
    pub version: Option<String>,
    pub group: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Suggestion {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub counts: TopicCounts,
    pub excerpts: Vec<KnowledgeExcerpt>,
    pub decisions: Vec<&'static str>,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Dispute {
    pub topic_id: i64,
    pub topic_name: String,
    pub topic_category: String,
    pub pipeline_id: i64,
    pub extraction_id: i64,
    pub company: Option<String>,
    pub title: Option<String>,
    pub evaluated_at: Timestamp,
    pub intent: String,
    pub excerpts: Vec<KnowledgeExcerpt>,
    pub decisions: Vec<&'static str>,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct MergeTarget {
    pub id: i64,
    pub name: String,
    pub category: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SuggestionsPage {
    pub filters: KnowledgeFilters,
    pub remaining: u64,
    pub pending_count: u64,
    pub navigation: Navigation,
    pub suggestions: Vec<Suggestion>,
    pub disputes: Vec<Dispute>,
    pub merge_targets: Vec<MergeTarget>,
    pub pagination: Pagination,
    pub dispute_pagination: Pagination,
    pub server_now: i64,
    pub next_expiry: Option<i64>,
    pub cleanup_snapshot: String,
}

pub(crate) struct NormalizedFilters {
    display: KnowledgeFilters,
    q_key: Option<String>,
    category: Option<String>,
    company_key: Option<String>,
    role_key: Option<String>,
    scope: KnowledgeScope,
}

impl NormalizedFilters {
    fn from_query(query: &KnowledgeQuery) -> Self {
        let q = query.q.as_deref().unwrap_or_default().trim().to_string();
        let category = query.category.as_deref().unwrap_or_default().trim().to_string();
        let company = query.company.as_deref().unwrap_or_default().trim().to_string();
        let role = query.role.as_deref().unwrap_or_default().trim().to_string();
        let q_key = non_empty(key(&q));
        let category = non_empty(category);
        let company_key = non_empty(key(&company));
        let role_key = non_empty(key(&role));
        Self {
            display: KnowledgeFilters {
                q,
                category: category.clone().unwrap_or_default(),
                company,
                role,
                scope: query.scope,
            },
            q_key,
            category,
            company_key,
            role_key,
            scope: query.scope,
        }
    }
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

#[derive(db::FromRow)]
struct TopicCountRow {
    id: i64,
    name: String,
    category: String,
    postings: i64,
    companies: i64,
    required: i64,
    alternative: i64,
    preferred: i64,
    responsibility: i64,
}

#[derive(db::FromRow, Default)]
struct TopicStatsRow {
    postings: i64,
    companies: i64,
    required: i64,
    alternative: i64,
    preferred: i64,
    responsibility: i64,
}

#[derive(db::FromRow)]
struct EvidenceLinkRow {
    pipeline_id: i64,
    passages: db::Json<Vec<serde_json::Value>>,
    effective_intent: String,
    company: Option<String>,
    title: Option<String>,
    evaluated_at: Timestamp,
    job_title: Option<String>,
    job_description: Option<String>,
}

#[derive(db::FromRow)]
struct SourceLinkRow {
    topic_id: i64,
    topic_name: String,
    topic_category: String,
    pipeline_id: i64,
    extraction_id: i64,
    scan_id: i64,
    passages: db::Json<Vec<serde_json::Value>>,
    effective_intent: String,
    company: Option<String>,
    title: Option<String>,
    company_key: Option<String>,
    evaluated_at: Timestamp,
    payload: Option<serde_json::Value>,
    scan_created_at: i64,
}

#[derive(db::FromRow)]
struct TopicBasicRow {
    id: i64,
    name: String,
    category: String,
}

#[derive(db::FromRow)]
struct NavigationRow {
    id: i64,
    name: String,
    category_id: i64,
    category: String,
    postings: i64,
}

#[derive(db::FromRow)]
struct RelationRow {
    parent_id: i64,
    child_id: i64,
}

#[derive(db::FromRow)]
struct ResourceRow {
    id: i64,
    kind: String,
    title: String,
    url: String,
}

#[derive(db::FromRow)]
pub(crate) struct ChapterReadRow {
    pub(crate) id: i64,
    pub(crate) topic_id: i64,
    pub(crate) kind: String,
    pub(crate) objective: String,
    pub(crate) objective_key: String,
    pub(crate) state: String,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) content: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) generated_at: Option<Timestamp>,
    pub(crate) title: Option<String>,
    pub(crate) authorship: String,
    pub(crate) edited_at: Option<Timestamp>,
    pub(crate) revision: i64,
}

pub(crate) const CHAPTER_READ_COLUMNS: [&str; 14] = [
    "id",
    "topic_id",
    "kind",
    "objective",
    "objective_key",
    "state",
    "started_at",
    "content",
    "model",
    "generated_at",
    "title",
    "authorship",
    "edited_at",
    "revision",
];

pub(crate) fn canonical_authorship(value: &str) -> Option<&'static str> {
    match ChapterAuthorship::parse(value)? {
        ChapterAuthorship::Manual => Some("manual"),
        ChapterAuthorship::Generated => Some("generated"),
        ChapterAuthorship::EditedGenerated | ChapterAuthorship::Edited => Some("edited_generated"),
    }
}

pub(crate) fn lesson_metadata_valid(row: &ChapterReadRow) -> bool {
    let Some(title) = row.title.as_deref() else {
        return false;
    };
    if title.trim().is_empty() || row.revision < 1 {
        return false;
    }
    let Some(authorship) = canonical_authorship(&row.authorship) else {
        return false;
    };
    let model_valid = row.model.as_deref().is_some_and(|model| !model.trim().is_empty());
    match authorship {
        "manual" => row.model.is_none() && row.generated_at.is_none() && row.edited_at.is_none(),
        "generated" => model_valid && row.generated_at.is_some() && row.edited_at.is_none(),
        "edited_generated" => model_valid && row.generated_at.is_some() && row.edited_at.is_some(),
        _ => false,
    }
}

pub(crate) fn chapter_row_state(row: &ChapterReadRow, cutoff: Timestamp) -> &'static str {
    let kind = ChapterKind::parse(&row.kind);
    let content_valid = row
        .content
        .as_deref()
        .and_then(|content| handbook::parse_stored(content, &row.kind))
        .is_some();
    let metadata_valid = match kind {
        Some(ChapterKind::Lesson) => lesson_metadata_valid(row),
        Some(ChapterKind::Outline) => row.revision >= 1,
        None => false,
    };
    display_chapter_state(row, content_valid && metadata_valid, cutoff, kind)
}

fn apply_topic_filters(mut query: db::Builder, filters: &NormalizedFilters) -> db::Builder {
    if let Some(category) = &filters.category {
        let category_id = db::table("knowledge_categories")
            .select(["id"])
            .filter(db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")))
            .filter(db::col("knowledge_categories.name").eq(category));
        query = query.filter(db::exists(category_id));
    }
    if let Some(q_key) = &filters.q_key {
        let aliases = db::table("knowledge_topic_aliases")
            .select(["id"])
            .filter(db::col("knowledge_topic_aliases.topic_id").eq(db::col("knowledge_topics.id")))
            .filter(db::raw!("instr(knowledge_topic_aliases.key, {q_key}) > 0"));
        let name_match = db::raw!("instr(lower(knowledge_topics.name), {q_key}) > 0");
        query = query.filter(name_match | db::exists(aliases));
    }
    query
}

fn live_links() -> db::Builder {
    db::table("knowledge_topic_pipeline")
        .join(
            "knowledge_topics",
            db::col("knowledge_topics.id").eq(db::col("knowledge_topic_pipeline.topic_id")),
        )
        .join(
            "knowledge_categories",
            db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
        )
        .join(
            "knowledge_extractions",
            db::col("knowledge_extractions.id").eq(db::col("knowledge_topic_pipeline.extraction_id")),
        )
        .join(
            "pipelines",
            db::col("pipelines.id").eq(db::col("knowledge_topic_pipeline.pipeline_id")),
        )
        .join(
            "scans",
            db::col("scans.id").eq(db::col("knowledge_extractions.scan_id")),
        )
        .filter(db::col("pipelines.status").eq("evaluated"))
        .filter(db::col("knowledge_extractions.pipeline_id").eq(db::col("knowledge_topic_pipeline.pipeline_id")))
        .filter(db::col("knowledge_extractions.scan_id").eq(db::col("scans.id")))
        .filter(db::col("scans.pipeline_id").eq(db::col("knowledge_topic_pipeline.pipeline_id")))
        .filter(db::col("knowledge_extractions.contract").eq(EXTRACTION_CONTRACT))
        .filter(db::col("knowledge_topics.archived_at").is_null())
        .filter(db::col("knowledge_topic_pipeline.matched").eq(true))
}

fn sqlite_json() -> bool {
    db::default_connection().is_ok_and(|connection| connection.driver() == db::Driver::Sqlite)
}

fn source_links(filters: &NormalizedFilters) -> db::Builder {
    let mut query = live_links();
    if let Some(company_key) = &filters.company_key {
        query = query.filter(db::col("knowledge_extractions.company_key").eq(company_key));
    }
    if let Some(role_key) = &filters.role_key {
        query = query.filter(db::raw!("instr(knowledge_extractions.title_key, {role_key}) > 0"));
    }
    query
}

fn title_only_passages() -> db::Raw {
    db::raw!(
        "exists (select 1 from json_each(knowledge_topic_pipeline.passages) as passage \
         where json_extract(passage.value, '$.field') = 'title' \
         and json_extract(passage.value, '$.intent') = 'mention') \
         and not exists (select 1 from json_each(knowledge_topic_pipeline.passages) as passage \
         where json_extract(passage.value, '$.field') = 'description') \
         and not exists (select 1 from json_each(knowledge_topic_pipeline.passages) as passage \
         where json_extract(passage.value, '$.intent') in ('excluded', 'review'))"
    )
}

fn title_only_evidence() -> db::Condition {
    db::raw!("knowledge_topic_pipeline.intent = 'mention'") & title_only_passages()
}

fn demand_links(filters: &NormalizedFilters) -> db::Builder {
    let mut query = source_links(filters)
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .filter(db::raw!(
            "coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent) in ('required', 'alternative', 'preferred', 'responsibility')"
        ));
    if sqlite_json() {
        query = query.filter(!title_only_evidence());
    }
    query
}

fn title_only_links(filters: &NormalizedFilters, topic_id: Option<i64>) -> db::Builder {
    let mut query = apply_topic_filters(source_links(filters), filters)
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .filter(db::col("knowledge_topic_pipeline.intent").eq("mention"))
        .filter(db::raw!(
            "coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent) not in ('excluded', 'review')"
        ))
        .filter(title_only_passages());
    if let Some(topic_id) = topic_id {
        query = query.filter(db::col("knowledge_topic_pipeline.topic_id").eq(topic_id));
    }
    query
}

pub(crate) async fn title_matches(
    topic_id: i64,
    filters: &NormalizedFilters,
    page: u32,
) -> laravel::Result<TitleMatches> {
    let page = page.max(1);
    if !sqlite_json() {
        return Ok(TitleMatches {
            rows: Vec::new(),
            pagination: pagination(page, 0),
        });
    }
    let query = title_only_links(filters, Some(topic_id));
    let total = query.count().await?;
    let rows: Vec<TitleMatchRow> = query
        .select((
            "knowledge_topic_pipeline.pipeline_id",
            "knowledge_extractions.company",
            "knowledge_extractions.title",
            "scans.evaluated_at",
        ))
        .order_by(db::col("scans.evaluated_at").desc())
        .order_by(db::col("knowledge_topic_pipeline.pipeline_id").asc())
        .for_page(page as u64, PAGE_SIZE as u64)
        .get()
        .await?;
    Ok(TitleMatches {
        rows,
        pagination: pagination(page, total),
    })
}

fn scoped_demand_links(filters: &NormalizedFilters, topic_id: Option<i64>) -> db::Builder {
    let mut query = apply_topic_filters(demand_links(filters), filters);
    if let Some(topic_id) = topic_id {
        query = query.filter(db::col("knowledge_topic_pipeline.topic_id").eq(topic_id));
    }
    query
}

fn eligible_links(filters: &NormalizedFilters, topic_id: Option<i64>) -> db::Builder {
    scoped_demand_links(filters, topic_id).select((
        "knowledge_topic_pipeline.topic_id",
        "knowledge_topic_pipeline.pipeline_id",
        "knowledge_topic_pipeline.passages",
        db::raw!("coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent)")
            .alias("effective_intent"),
        "knowledge_extractions.company",
        "knowledge_extractions.title",
        "knowledge_extractions.company_key",
        "scans.evaluated_at",
        db::raw!("json_extract(pipelines.payload, '$.title')").alias("job_title"),
        db::raw!("json_extract(pipelines.payload, '$.description')").alias("job_description"),
    ))
}

pub(crate) fn review_links() -> db::Builder {
    let cleared = db::table("knowledge_cleared_scans")
        .select(["scan_id"])
        .filter(db::col("knowledge_cleared_scans.scan_id").eq(db::col("scans.id")));
    let pending = db::col("knowledge_topics.status").eq("pending")
        & db::col("knowledge_topic_pipeline.decision").is_null()
        & db::raw!(
            "coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent) not in ('excluded', 'mention')"
        );
    let accepted = db::col("knowledge_topics.status").eq("accepted")
        & db::col("knowledge_topic_pipeline.decision").is_null()
        & db::col("knowledge_topic_pipeline.intent").eq("review");
    live_links().filter(!db::exists(cleared)).filter(pending | accepted)
}

pub(crate) fn active_review_links(now: i64) -> db::Builder {
    let cutoff = now - RETENTION_SECONDS;
    review_links().filter(db::raw!("unixepoch(scans.created_at, 'auto') > {cutoff}"))
}

/// A narrow projection of every active review link, used to recompute the
/// Clear All change detector inside the write transaction. The tuple is the
/// same `(status, topic_id, pipeline_id, extraction_id, scan_id, deadline)`
/// shape the page derives its snapshot from, independent of pagination,
/// search and the moving clock.
#[derive(db::FromRow)]
pub(crate) struct ReviewIdentityRow {
    pub(crate) status: String,
    pub(crate) topic_id: i64,
    pub(crate) pipeline_id: i64,
    pub(crate) extraction_id: i64,
    pub(crate) scan_id: i64,
    pub(crate) scan_created_at: i64,
}

pub(crate) async fn review_identities(now: i64) -> laravel::Result<Vec<ReviewIdentityRow>> {
    active_review_links(now)
        .select((
            "knowledge_topics.status",
            "knowledge_topic_pipeline.topic_id",
            "knowledge_topic_pipeline.pipeline_id",
            "knowledge_topic_pipeline.extraction_id",
            "scans.id as scan_id",
            db::raw!("unixepoch(scans.created_at, 'auto')").alias("scan_created_at"),
        ))
        .get()
        .await
}

/// Hash the sorted, serialized review tuples with the shared body hash. The
/// set must be identical to the one the page snapshot was derived from.
pub(crate) fn cleanup_snapshot_hash(tuples: impl IntoIterator<Item = (String, i64, i64, i64, i64, i64)>) -> String {
    let mut serialized: Vec<String> = tuples
        .into_iter()
        .map(|(status, topic_id, pipeline_id, extraction_id, scan_id, deadline)| {
            format!("{status}:{topic_id}:{pipeline_id}:{extraction_id}:{scan_id}:{deadline}")
        })
        .collect();
    serialized.sort_unstable();
    body_hash(&serialized.join("\n"))
}

fn review_source_links(now: i64) -> db::Builder {
    let selections: Vec<db::Selection> = vec![
        "knowledge_topics.id as topic_id".into(),
        "knowledge_topics.name as topic_name".into(),
        "knowledge_categories.name as topic_category".into(),
        "knowledge_topic_pipeline.pipeline_id".into(),
        "knowledge_topic_pipeline.extraction_id".into(),
        "scans.id as scan_id".into(),
        "knowledge_topic_pipeline.passages".into(),
        db::raw!("coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent)")
            .alias("effective_intent"),
        "knowledge_extractions.company".into(),
        "knowledge_extractions.title".into(),
        "knowledge_extractions.company_key".into(),
        "scans.evaluated_at".into(),
        db::raw!("unixepoch(scans.created_at, 'auto')").alias("scan_created_at"),
        "pipelines.payload".into(),
    ];
    active_review_links(now).select(selections)
}

fn pending_sources(now: i64) -> db::Builder {
    review_source_links(now)
        .filter(db::col("knowledge_topics.status").eq("pending"))
        .order_by(db::col("scans.evaluated_at").desc())
        .order_by(db::col("knowledge_topic_pipeline.pipeline_id").asc())
}

fn dispute_links(now: i64) -> db::Builder {
    review_source_links(now)
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .order_by(db::col("scans.evaluated_at").desc())
        .order_by(db::col("knowledge_topic_pipeline.pipeline_id").asc())
        .order_by(db::col("knowledge_topic_pipeline.topic_id").asc())
}

async fn remaining() -> laravel::Result<u64> {
    crate::actions::knowledge::indexable_pipelines().count().await
}

pub(crate) async fn pending_count() -> laravel::Result<u64> {
    let now = laravel::now().timestamp().as_second();
    let pending = review_source_links(now)
        .filter(db::col("knowledge_topics.status").eq("pending"))
        .select(["knowledge_topics.id"])
        .distinct()
        .count()
        .await?;
    let disputes = dispute_links(now).count().await?;
    Ok(pending + disputes)
}

async fn navigation(filters: &NormalizedFilters) -> laravel::Result<Navigation> {
    let eligible = demand_links(filters).select((
        "knowledge_topic_pipeline.topic_id",
        "knowledge_topic_pipeline.pipeline_id",
    ));
    let rows: Vec<NavigationRow> = db::table("knowledge_topics")
        .join(
            "knowledge_categories",
            db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
        )
        .left_join(
            db::sub(eligible, "e"),
            db::col("e.topic_id").eq(db::col("knowledge_topics.id")),
        )
        .select((
            "knowledge_topics.id",
            "knowledge_topics.name",
            db::raw!("knowledge_categories.id").alias("category_id"),
            db::raw!("knowledge_categories.name").alias("category"),
            db::raw!("count(e.pipeline_id)").alias("postings"),
        ))
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .filter(db::col("knowledge_topics.archived_at").is_null())
        .group_by([
            "knowledge_topics.id",
            "knowledge_topics.name",
            "knowledge_categories.id",
            "knowledge_categories.name",
        ])
        .order_by(db::raw!("count(e.pipeline_id)").desc())
        .order_by(db::raw!("lower(knowledge_topics.name)").asc())
        .order_by(db::col("knowledge_topics.id").asc())
        .get()
        .await?;
    let mut categories: Vec<(i64, NavigationCategory)> = Vec::new();
    for row in rows {
        let topic = NavigationTopic {
            id: row.id,
            name: row.name,
            postings: row.postings.max(0) as u64,
        };
        if let Some((_, category)) = categories.iter_mut().find(|(id, _)| *id == row.category_id) {
            category.topics.push(topic);
        } else {
            categories.push((
                row.category_id,
                NavigationCategory {
                    name: row.category,
                    topics: vec![topic],
                },
            ));
        }
    }
    categories.sort_by_key(|(id, _)| *id);
    let categories = categories.into_iter().map(|(_, category)| category).collect();
    Ok(Navigation { categories })
}

pub(crate) async fn navigation_for(query: &KnowledgeQuery) -> laravel::Result<(KnowledgeFilters, Navigation)> {
    let filters = NormalizedFilters::from_query(query);
    let navigation = navigation(&filters).await?;
    Ok((filters.display, navigation))
}

pub async fn category_names() -> laravel::Result<Vec<String>> {
    KnowledgeCategory::query()
        .order_by(KnowledgeCategory::id.asc())
        .pluck(KnowledgeCategory::name)
        .await
}

pub async fn topic_visible(topic_id: i64) -> laravel::Result<bool> {
    db::table("knowledge_topics")
        .filter(db::col("id").eq(topic_id))
        .filter(db::col("status").eq("accepted"))
        .filter(db::col("archived_at").is_null())
        .exists()
        .await
}

fn pagination(page: u32, total: u64) -> Pagination {
    let last_page = total.div_ceil(PAGE_SIZE as u64).max(1);
    Pagination {
        page,
        per_page: PAGE_SIZE,
        total,
        last_page,
    }
}

fn page_slice<T>(items: Vec<T>, page: u32) -> Vec<T> {
    let start = (page.saturating_sub(1) as usize).saturating_mul(PAGE_SIZE);
    items.into_iter().skip(start).take(PAGE_SIZE).collect()
}

pub async fn index(query: &KnowledgeQuery) -> laravel::Result<IndexPage> {
    let filters = NormalizedFilters::from_query(query);
    let page = query.page.max(1);
    let remaining = remaining().await?;
    let pending_count = pending_count().await?;
    let navigation = navigation(&filters).await?;
    let categories = category_names().await?;

    let eligible = eligible_links(&filters, None);
    let mut index = db::table("knowledge_topics")
        .join(
            "knowledge_categories",
            db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
        )
        .left_join(
            db::sub(eligible, "e"),
            db::col("e.topic_id").eq(db::col("knowledge_topics.id")),
        )
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .filter(db::col("knowledge_topics.archived_at").is_null());
    index = apply_topic_filters(index, &filters);
    let include_empty =
        filters.scope == KnowledgeScope::All && filters.company_key.is_none() && filters.role_key.is_none();
    let mut grouped = index
        .select((
            "knowledge_topics.id",
            "knowledge_topics.name",
            db::raw!("knowledge_categories.name").alias("category"),
            db::raw!("count(e.pipeline_id)").alias("postings"),
            db::raw!(
                "count(distinct case when e.company_key is not null and e.company_key <> '' then e.company_key end)"
            )
            .alias("companies"),
            db::raw!("coalesce(sum(case when e.effective_intent = 'required' then 1 else 0 end), 0)").alias("required"),
            db::raw!("coalesce(sum(case when e.effective_intent = 'alternative' then 1 else 0 end), 0)")
                .alias("alternative"),
            db::raw!("coalesce(sum(case when e.effective_intent = 'preferred' then 1 else 0 end), 0)")
                .alias("preferred"),
            db::raw!("coalesce(sum(case when e.effective_intent = 'responsibility' then 1 else 0 end), 0)")
                .alias("responsibility"),
        ))
        .group_by([
            "knowledge_topics.id",
            "knowledge_topics.name",
            "knowledge_categories.name",
        ])
        .order_by(db::raw!("count(e.pipeline_id)").desc())
        .order_by(db::col("knowledge_topics.name").asc())
        .order_by(db::col("knowledge_topics.id").asc());
    if !include_empty {
        grouped = grouped.having(db::raw!("count(e.pipeline_id) > 0"));
    }
    let total = grouped.count().await?;
    let rows: Vec<TopicCountRow> = grouped.for_page(page as u64, PAGE_SIZE as u64).get().await?;
    let topics = rows
        .into_iter()
        .map(|row| TopicSummary {
            id: row.id,
            name: row.name,
            category: row.category,
            counts: TopicCounts {
                postings: row.postings as u64,
                companies: row.companies as u64,
                required: row.required as u64,
                alternative: row.alternative as u64,
                preferred: row.preferred as u64,
                responsibility: row.responsibility as u64,
            },
        })
        .collect();

    Ok(IndexPage {
        filters: filters.display,
        remaining,
        pending_count,
        navigation,
        categories,
        topics,
        pagination: pagination(page, total),
    })
}

fn project_passages(
    passages: &[serde_json::Value],
    job_title: Option<&str>,
    job_description: Option<&str>,
) -> Vec<EvidencePassage> {
    passages
        .iter()
        .filter_map(|value| serde_json::from_value::<Passage>(value.clone()).ok())
        .map(|passage| {
            let text = match passage.field {
                Field::Title => job_title,
                Field::Description => job_description,
            };
            let slice = |range: Option<Range<usize>>| {
                range.and_then(|range| text.and_then(|text| text.get(range).map(str::to_string)))
            };
            EvidencePassage {
                heading: slice(passage.heading),
                quote: passage.excerpt,
                version: passage.version,
                group: slice(passage.group),
            }
        })
        .collect()
}

fn payload_texts(payload: Option<&serde_json::Value>) -> (Option<&str>, Option<&str>) {
    let text = |key: &str| {
        payload
            .and_then(|payload| payload.get(key))
            .and_then(serde_json::Value::as_str)
    };
    (text("title"), text("description"))
}

fn excerpts_for(
    pipeline_id: i64,
    extraction_id: i64,
    company: Option<&str>,
    title: Option<&str>,
    evaluated_at: Timestamp,
    intent: &str,
    passages: &[EvidencePassage],
) -> Vec<KnowledgeExcerpt> {
    passages
        .iter()
        .map(|passage| KnowledgeExcerpt {
            pipeline_id,
            extraction_id,
            company: company.map(str::to_string),
            title: title.map(str::to_string),
            evaluated_at,
            intent: intent.to_string(),
            heading: passage.heading.clone(),
            quote: passage.quote.clone(),
            version: passage.version.clone(),
            group: passage.group.clone(),
        })
        .collect()
}

fn counts_from_links(rows: impl Iterator<Item = (String, Option<String>)>) -> TopicCounts {
    let mut counts = TopicCounts::default();
    let mut companies = HashSet::new();
    for (intent, company_key) in rows {
        counts.postings += 1;
        match intent.as_str() {
            "required" => counts.required += 1,
            "alternative" => counts.alternative += 1,
            "preferred" => counts.preferred += 1,
            "responsibility" => counts.responsibility += 1,
            _ => {}
        }
        if let Some(company_key) = company_key
            && !company_key.is_empty()
        {
            companies.insert(company_key.clone());
        }
    }
    counts.companies = companies.len() as u64;
    counts
}

async fn link_counts(filters: &NormalizedFilters, topic_id: i64) -> laravel::Result<TopicCounts> {
    let row = scoped_demand_links(filters, Some(topic_id))
        .select((
            db::raw!("count(knowledge_topic_pipeline.pipeline_id)").alias("postings"),
            db::raw!(
                "count(distinct case when knowledge_extractions.company_key is not null and knowledge_extractions.company_key <> '' then knowledge_extractions.company_key end)"
            )
            .alias("companies"),
            db::raw!("coalesce(sum(case when coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent) = 'required' then 1 else 0 end), 0)")
                .alias("required"),
            db::raw!("coalesce(sum(case when coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent) = 'alternative' then 1 else 0 end), 0)")
                .alias("alternative"),
            db::raw!("coalesce(sum(case when coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent) = 'preferred' then 1 else 0 end), 0)")
                .alias("preferred"),
            db::raw!("coalesce(sum(case when coalesce(nullif(knowledge_topic_pipeline.decision, ''), knowledge_topic_pipeline.intent) = 'responsibility' then 1 else 0 end), 0)")
                .alias("responsibility"),
        ))
        .first::<TopicStatsRow>()
        .await?
        .unwrap_or_default();
    Ok(TopicCounts {
        postings: row.postings.max(0) as u64,
        companies: row.companies.max(0) as u64,
        required: row.required.max(0) as u64,
        alternative: row.alternative.max(0) as u64,
        preferred: row.preferred.max(0) as u64,
        responsibility: row.responsibility.max(0) as u64,
    })
}

fn evidence_from_link(row: EvidenceLinkRow) -> EvidenceRow {
    let passages = project_passages(
        &row.passages.0,
        row.job_title.as_deref(),
        row.job_description.as_deref(),
    );
    EvidenceRow {
        pipeline_id: row.pipeline_id,
        company: row.company,
        title: row.title,
        evaluated_at: row.evaluated_at,
        intent: row.effective_intent,
        passages,
    }
}

fn evidence_links(filters: &NormalizedFilters, topic_id: i64) -> db::Builder {
    eligible_links(filters, Some(topic_id))
        .order_by(db::col("scans.evaluated_at").desc())
        .order_by(db::col("knowledge_topic_pipeline.pipeline_id").asc())
}

pub async fn evidence_total(topic_id: i64, query: &KnowledgeQuery) -> laravel::Result<u64> {
    let filters = NormalizedFilters::from_query(query);
    Ok(link_counts(&filters, topic_id).await?.postings)
}

pub async fn show_evidence(
    topic_id: i64,
    query: &KnowledgeQuery,
    per_page: u64,
) -> laravel::Result<CursorPaginator<EvidenceRow>> {
    let filters = NormalizedFilters::from_query(query);
    let page = evidence_links(&filters, topic_id)
        .cursor_paginate::<EvidenceLinkRow>(per_page)
        .await?;
    Ok(page.map(evidence_from_link))
}

pub async fn show_evidence_page(
    topic_id: i64,
    query: &KnowledgeQuery,
    page: u32,
    total: u64,
) -> laravel::Result<Paginator<EvidenceRow>> {
    let filters = NormalizedFilters::from_query(query);
    let page = page.max(1);
    let items: Vec<EvidenceRow> = evidence_links(&filters, topic_id)
        .for_page(page as u64, PAGE_SIZE as u64)
        .get::<EvidenceLinkRow>()
        .await?
        .into_iter()
        .map(evidence_from_link)
        .collect();
    Ok(Paginator::new(items, total, PAGE_SIZE as u64, page as u64))
}

pub async fn show(topic_id: i64, query: &KnowledgeQuery) -> laravel::Result<Option<ShowPage>> {
    let filters = NormalizedFilters::from_query(query);
    let page = query.page.max(1);
    let Some(topic) = db::table("knowledge_topics")
        .join(
            "knowledge_categories",
            db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
        )
        .select((
            "knowledge_topics.id",
            "knowledge_topics.name",
            db::raw!("knowledge_categories.name").alias("category"),
        ))
        .filter(db::col("knowledge_topics.id").eq(topic_id))
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .filter(db::col("knowledge_topics.archived_at").is_null())
        .first::<TopicBasicRow>()
        .await?
    else {
        return Ok(None);
    };
    let remaining = remaining().await?;
    let pending_count = pending_count().await?;
    let navigation = navigation(&filters).await?;
    let counts = link_counts(&filters, topic_id).await?;
    let total = counts.postings;
    let title_matches = title_matches(topic_id, &filters, query.title_page).await?;
    let paths = paths_for(topic_id).await?;
    let resources: Vec<ResourceView> = db::table("knowledge_resources")
        .select(["id", "kind", "title", "url"])
        .filter(db::col("topic_id").eq(topic_id))
        .order_by(db::col("id").asc())
        .get::<ResourceRow>()
        .await?
        .into_iter()
        .map(|row| ResourceView {
            id: row.id,
            kind: row.kind,
            title: row.title,
            url: row.url,
        })
        .collect();

    let rows: Vec<ChapterReadRow> = db::table("knowledge_chapters")
        .select(CHAPTER_READ_COLUMNS)
        .filter(db::col("topic_id").eq(topic_id))
        .filter(db::col("archived_at").is_null())
        .order_by(db::col("id").asc())
        .get()
        .await?;
    let Some(views) = chapter_views(query.chapter, rows)? else {
        return Ok(None);
    };
    let ai = laravel::config().section::<Ai>().clone();
    let ai_configured = AiClient::new(&ai).is_ok();

    Ok(Some(ShowPage {
        filters: filters.display,
        remaining,
        pending_count,
        navigation,
        topic: TopicSummary {
            id: topic.id,
            name: topic.name,
            category: topic.category,
            counts,
        },
        paths,
        resources,
        pagination: pagination(page, total),
        title_matches,
        ai_configured,
        outline: views.outline,
        chapters: views.chapters,
        chapter: views.chapter,
    }))
}

struct ChapterViews {
    outline: Option<OutlineView>,
    chapters: Vec<ChapterSummaryView>,
    chapter: Option<ChapterView>,
}

pub(crate) fn chapter_view(requested: i64, rows: Vec<ChapterReadRow>) -> laravel::Result<Option<ChapterView>> {
    Ok(chapter_views(Some(requested), rows)?.and_then(|views| views.chapter))
}

fn chapter_views(requested: Option<i64>, rows: Vec<ChapterReadRow>) -> laravel::Result<Option<ChapterViews>> {
    let cutoff = laravel::now().minus(CLAIM_EXPIRY_SECONDS.seconds()).timestamp();
    let parsed: Vec<Option<Content>> = rows
        .iter()
        .map(|row| {
            row.content
                .as_deref()
                .and_then(|content| handbook::parse_stored(content, &row.kind))
        })
        .collect();

    let mut ready_lessons: HashMap<String, i64> = HashMap::new();
    for (row, content) in rows.iter().zip(&parsed) {
        if row.kind == ChapterKind::Lesson.as_str()
            && row.state == "ready"
            && matches!(content, Some(Content::Lesson(_)))
            && lesson_metadata_valid(row)
        {
            ready_lessons.insert(row.objective_key.clone(), row.id);
        }
    }

    let mut chapters = Vec::new();
    let mut outline: Option<OutlineView> = None;
    let mut selected: Option<ChapterView> = None;
    for (index, row) in rows.iter().enumerate() {
        let kind = ChapterKind::parse(&row.kind);
        let metadata_valid = match kind {
            Some(ChapterKind::Lesson) => lesson_metadata_valid(row),
            Some(ChapterKind::Outline) => row.revision >= 1,
            None => false,
        };
        let valid = parsed[index].is_some() && metadata_valid;
        let state = display_chapter_state(row, valid, cutoff, kind);
        if let Some(kind) = kind {
            chapters.push(ChapterSummaryView {
                id: row.id,
                kind: kind.as_str().to_string(),
                objective: (kind == ChapterKind::Lesson).then(|| row.objective.clone()),
                state: state.to_string(),
                title: (kind == ChapterKind::Lesson).then(|| {
                    row.title
                        .clone()
                        .filter(|title| !title.trim().is_empty())
                        .unwrap_or_else(|| row.objective.clone())
                }),
                revision: row.revision,
            });
        }

        if kind == Some(ChapterKind::Outline) && outline.is_none() {
            let (objectives, model, generated_at) = match (&parsed[index], row.state.as_str()) {
                (Some(Content::Outline(content)), "ready") if valid => {
                    let objectives = content
                        .objectives
                        .iter()
                        .map(|objective| OutlineObjectiveView {
                            objective: objective.clone(),
                            chapter_id: ready_lessons.get(&key(objective)).copied(),
                        })
                        .collect();
                    (objectives, row.model.clone(), row.generated_at)
                }
                _ => (Vec::new(), None, None),
            };
            outline = Some(OutlineView {
                id: row.id,
                state: state.to_string(),
                objectives,
                model,
                generated_at,
            });
        }

        if Some(row.id) == requested {
            if kind != Some(ChapterKind::Lesson) || row.state != "ready" || !valid {
                return Ok(None);
            }
            let Some(content @ Content::Lesson(_)) = parsed[index].clone() else {
                return Ok(None);
            };
            let Some(title) = row.title.clone() else {
                return Ok(None);
            };
            let Some(authorship) = canonical_authorship(&row.authorship) else {
                return Ok(None);
            };
            selected = Some(ChapterView {
                id: row.id,
                kind: ChapterKind::Lesson.as_str().to_string(),
                objective: row.objective.clone(),
                title,
                content,
                authorship: authorship.to_string(),
                model: row.model.clone(),
                generated_at: row.generated_at,
                edited_at: row.edited_at,
                revision: row.revision,
            });
        }
    }

    if requested.is_some() && selected.is_none() {
        return Ok(None);
    }
    Ok(Some(ChapterViews {
        outline,
        chapters,
        chapter: selected,
    }))
}

fn display_chapter_state(
    row: &ChapterReadRow,
    valid: bool,
    cutoff: Timestamp,
    kind: Option<ChapterKind>,
) -> &'static str {
    if kind.is_none() {
        return "failed";
    }
    match row.state.as_str() {
        "ready" if valid => "ready",
        "ready" => "failed",
        "failed" => "failed",
        "pending" if row.started_at.is_none_or(|started| started <= cutoff) => "retryable",
        "pending" => "pending",
        _ => "failed",
    }
}

async fn paths_for(topic_id: i64) -> laravel::Result<Vec<Vec<TopicLink>>> {
    let topics: Vec<TopicBasicRow> = db::table("knowledge_topics")
        .join(
            "knowledge_categories",
            db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
        )
        .select((
            "knowledge_topics.id",
            "knowledge_topics.name",
            db::raw!("knowledge_categories.name").alias("category"),
        ))
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .filter(db::col("knowledge_topics.archived_at").is_null())
        .get()
        .await?;
    let names: HashMap<i64, String> = topics.into_iter().map(|topic| (topic.id, topic.name)).collect();
    let relations: Vec<RelationRow> = db::table("knowledge_topic_relations")
        .select(["parent_id", "child_id"])
        .order_by(db::col("parent_id").asc())
        .get()
        .await?;
    let mut parents: HashMap<i64, Vec<i64>> = HashMap::new();
    for relation in relations {
        if names.contains_key(&relation.parent_id) && names.contains_key(&relation.child_id) {
            parents.entry(relation.child_id).or_default().push(relation.parent_id);
        }
    }
    for list in parents.values_mut() {
        list.sort_by(|a, b| names.get(a).cmp(&names.get(b)).then_with(|| a.cmp(b)));
    }
    let mut paths = Vec::new();
    let mut trail = vec![topic_id];
    collect_paths(topic_id, &names, &parents, &mut trail, &mut paths);
    paths.sort_by(|a, b| {
        a.iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>()
            .cmp(&b.iter().map(|node| node.name.as_str()).collect::<Vec<_>>())
    });
    Ok(paths)
}

fn collect_paths(
    topic_id: i64,
    names: &HashMap<i64, String>,
    parents: &HashMap<i64, Vec<i64>>,
    trail: &mut Vec<i64>,
    out: &mut Vec<Vec<TopicLink>>,
) {
    let Some(parent_ids) = parents.get(&topic_id) else {
        if trail.len() > 1 {
            out.push(
                trail
                    .iter()
                    .rev()
                    .filter_map(|id| {
                        names.get(id).map(|name| TopicLink {
                            id: *id,
                            name: name.clone(),
                        })
                    })
                    .collect(),
            );
        }
        return;
    };
    for &parent_id in parent_ids {
        if trail.contains(&parent_id) {
            continue;
        }
        trail.push(parent_id);
        collect_paths(parent_id, names, parents, trail, out);
        trail.pop();
    }
}

pub async fn suggestions(query: &KnowledgeQuery) -> laravel::Result<SuggestionsPage> {
    let filters = NormalizedFilters::from_query(query);
    let server_now = laravel::now().timestamp().as_second();
    let remaining = remaining().await?;
    let navigation = navigation(&filters).await?;

    let pending_rows: Vec<SourceLinkRow> = pending_sources(server_now).get().await?;
    let dispute_rows: Vec<SourceLinkRow> = dispute_links(server_now).get().await?;

    let mut next_expiry: Option<i64> = None;
    for row in pending_rows.iter().chain(dispute_rows.iter()) {
        let deadline = row.scan_created_at + RETENTION_SECONDS;
        next_expiry = Some(next_expiry.map_or(deadline, |current| current.min(deadline)));
    }

    let cleanup_snapshot = cleanup_snapshot_hash(
        pending_rows
            .iter()
            .map(|row| {
                (
                    "pending".to_string(),
                    row.topic_id,
                    row.pipeline_id,
                    row.extraction_id,
                    row.scan_id,
                    row.scan_created_at + RETENTION_SECONDS,
                )
            })
            .chain(dispute_rows.iter().map(|row| {
                (
                    "accepted".to_string(),
                    row.topic_id,
                    row.pipeline_id,
                    row.extraction_id,
                    row.scan_id,
                    row.scan_created_at + RETENTION_SECONDS,
                )
            })),
    );

    let pending_topics: HashMap<i64, (String, String)> = pending_rows
        .iter()
        .map(|row| (row.topic_id, (row.topic_name.clone(), row.topic_category.clone())))
        .collect();
    let mut by_topic: HashMap<i64, Vec<&SourceLinkRow>> = HashMap::new();
    for row in &pending_rows {
        by_topic.entry(row.topic_id).or_default().push(row);
    }
    let mut suggestions = Vec::new();
    for (topic_id, rows) in by_topic {
        let (name, category) = pending_topics.get(&topic_id).cloned().unwrap_or_default();
        let counts = counts_from_links(
            rows.iter()
                .map(|row| (row.effective_intent.clone(), row.company_key.clone())),
        );
        let expires_at = rows
            .iter()
            .map(|row| row.scan_created_at + RETENTION_SECONDS)
            .max()
            .unwrap_or(server_now);
        let mut excerpts = Vec::new();
        for row in rows {
            let (job_title, job_description) = payload_texts(row.payload.as_ref());
            let passages = project_passages(&row.passages.0, job_title, job_description);
            excerpts.extend(excerpts_for(
                row.pipeline_id,
                row.extraction_id,
                row.company.as_deref(),
                row.title.as_deref(),
                row.evaluated_at,
                &row.effective_intent,
                &passages,
            ));
        }
        suggestions.push(Suggestion {
            id: topic_id,
            name,
            category,
            counts,
            excerpts,
            decisions: DECISIONS.to_vec(),
            expires_at,
        });
    }
    suggestions.sort_by(|a, b| {
        b.counts
            .postings
            .cmp(&a.counts.postings)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let suggestions_total = suggestions.len() as u64;
    let suggestions_last_page = suggestions_total.div_ceil(PAGE_SIZE as u64).max(1);
    let page = query.page.max(1).min(suggestions_last_page as u32);
    let suggestions = page_slice(suggestions, page);

    let mut disputes = Vec::new();
    for row in dispute_rows {
        let (job_title, job_description) = payload_texts(row.payload.as_ref());
        let passages = project_passages(&row.passages.0, job_title, job_description);
        let excerpts = excerpts_for(
            row.pipeline_id,
            row.extraction_id,
            row.company.as_deref(),
            row.title.as_deref(),
            row.evaluated_at,
            &row.effective_intent,
            &passages,
        );
        disputes.push(Dispute {
            topic_id: row.topic_id,
            topic_name: row.topic_name,
            topic_category: row.topic_category,
            pipeline_id: row.pipeline_id,
            extraction_id: row.extraction_id,
            company: row.company,
            title: row.title,
            evaluated_at: row.evaluated_at,
            intent: row.effective_intent,
            excerpts,
            decisions: MATCH_DECISIONS.to_vec(),
            expires_at: row.scan_created_at + RETENTION_SECONDS,
        });
    }
    let disputes_total = disputes.len() as u64;
    let disputes_last_page = disputes_total.div_ceil(PAGE_SIZE as u64).max(1);
    let dispute_page = query.dispute_page.max(1).min(disputes_last_page as u32);
    let disputes = page_slice(disputes, dispute_page);

    let pending_count = suggestions_total + disputes_total;

    let mut targets = db::table("knowledge_topics")
        .join(
            "knowledge_categories",
            db::col("knowledge_categories.id").eq(db::col("knowledge_topics.category_id")),
        )
        .select((
            "knowledge_topics.id",
            "knowledge_topics.name",
            db::raw!("knowledge_categories.name").alias("category"),
        ))
        .filter(db::col("knowledge_topics.status").eq("accepted"))
        .filter(db::col("knowledge_topics.archived_at").is_null());
    targets = apply_topic_filters(targets, &filters);
    let merge_targets: Vec<MergeTarget> = targets
        .order_by(db::col("knowledge_topics.name").asc())
        .order_by(db::col("knowledge_topics.id").asc())
        .get::<TopicBasicRow>()
        .await?
        .into_iter()
        .map(|row| MergeTarget {
            id: row.id,
            name: row.name,
            category: row.category,
        })
        .collect();

    Ok(SuggestionsPage {
        filters: filters.display,
        remaining,
        pending_count,
        navigation,
        suggestions,
        disputes,
        merge_targets,
        pagination: pagination(page, suggestions_total),
        dispute_pagination: pagination(dispute_page, disputes_total),
        server_now,
        next_expiry,
        cleanup_snapshot,
    })
}
