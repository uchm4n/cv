use std::collections::{HashMap, HashSet};

use laravel::Enum;
use laravel::db::{self, values};
use laravel::model::{create, joined};
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::actions::knowledge_catalog::{advance_revision, category_id_for_name, invalid};
use crate::models::{
    Finding, Intent, JobPayload, KnowledgeCategory, KnowledgeExtraction, KnowledgeTopic, KnowledgeTopicAlias,
    Observation, PageType, Passage, Pipeline, PipelineStatus, Scan, TopicEvidence, TopicStatus,
};
use crate::services::knowledge::extraction::{self, EXTRACTION_CONTRACT};
use crate::services::knowledge::{
    Catalog, aggregate_intent, classify, classify_anchors, ground, key, push_passage, select_passages,
};

const INDEX_BATCH_LIMIT: u64 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Review<'a> {
    Accept(Option<&'a str>),
    Merge(i64),
    Dismiss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Required,
    Alternative,
    Preferred,
    Responsibility,
    Excluded,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Alternative => "alternative",
            Self::Preferred => "preferred",
            Self::Responsibility => "responsibility",
            Self::Excluded => "excluded",
        }
    }
}

#[derive(Debug)]
pub struct StaleReview;

impl std::fmt::Display for StaleReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This review no longer matches the current state.")
    }
}

impl std::error::Error for StaleReview {}

pub fn is_stale_review(error: &laravel::Error) -> bool {
    error.downcast_ref::<StaleReview>().is_some()
}

fn stale_review() -> laravel::Error {
    laravel::Error::new(422, StaleReview)
}

#[derive(db::FromRow)]
struct PipelineLink {
    pipeline_id: i64,
    passages: db::Json<Vec<serde_json::Value>>,
    decision: Option<String>,
}

#[derive(db::FromRow)]
struct ReplacementLink {
    topic_id: i64,
    intent: String,
    passages: db::Json<Vec<serde_json::Value>>,
    decision: Option<String>,
    matched: i64,
    created_at: Timestamp,
    updated_at: Timestamp,
    archived: i64,
}

struct FindingPlan {
    term: String,
    category: String,
    intent: Intent,
    passages: Vec<Passage>,
}

struct LinkPlan {
    topic_id: i64,
    intent: Intent,
    passages: Vec<Passage>,
    decision: Option<String>,
}

enum Classification {
    Hints(Option<Vec<Observation>>),
    Anchors(Vec<Observation>),
}

pub async fn replace(
    catalog: &Catalog,
    pipeline: &Pipeline,
    scan: &Scan,
    job: &JobPayload,
    observations: Option<&[Observation]>,
    complete: bool,
) -> laravel::Result<()> {
    if !crate::services::knowledge::enabled()? {
        return Ok(());
    }
    let (observations, complete) = validate_observations(job, observations, complete)?;
    let plans = prepare_findings(classify(catalog, job, observations.as_deref().unwrap_or(&[])));
    let stored_observations = observations.as_ref().map(serde_json::to_value).transpose()?;
    Box::pin(write_replacement(
        catalog.revision(),
        pipeline,
        scan,
        job,
        plans,
        Classification::Hints(observations),
        stored_observations,
        complete,
    ))
    .await
}

fn validate_observations(
    job: &JobPayload,
    observations: Option<&[Observation]>,
    complete: bool,
) -> laravel::Result<(Option<Vec<Observation>>, bool)> {
    let Some(observations) = observations else {
        return Ok((None, false));
    };
    let value = serde_json::to_value(observations)?;
    let (validated, valid_complete) = ground(job, Some(&value));
    Ok((validated, complete && valid_complete))
}

async fn replace_local(
    catalog: &Catalog,
    pipeline: &Pipeline,
    scan: &Scan,
    job: &JobPayload,
    anchors: &[Observation],
    complete: bool,
) -> laravel::Result<()> {
    let plans = prepare_findings(classify_anchors(catalog, job, anchors));
    Box::pin(write_replacement(
        catalog.revision(),
        pipeline,
        scan,
        job,
        plans,
        Classification::Anchors(anchors.to_vec()),
        None,
        complete,
    ))
    .await
}

pub(crate) async fn index_current(
    catalog: &Catalog,
    pipeline: &Pipeline,
    scan: &Scan,
    job: &JobPayload,
    observations: Option<&[Observation]>,
    complete: bool,
) -> laravel::Result<()> {
    match replace(catalog, pipeline, scan, job, observations, complete).await {
        Ok(()) => Ok(()),
        Err(error) if recoverable_indexing_error(&error) => {
            if let Some(old) =
                KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline.id)).await?
            {
                old.delete().await?;
            }
            tracing::warn!(
                pipeline_id = pipeline.id,
                scan_id = scan.id,
                status = error.status().as_u16(),
                error_type = error.type_name(),
                "knowledge indexing failed; left job for local repair"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub async fn index_batch() -> laravel::Result<usize> {
    if !crate::services::knowledge::enabled()? {
        return Ok(0);
    }
    let catalog = Catalog::load().await?;
    let ids = eligible_for_indexing(INDEX_BATCH_LIMIT).await?;
    let mut indexed = 0;
    for pipeline_id in ids {
        if index_saved_job(&catalog, pipeline_id).await? {
            indexed += 1;
        }
    }
    Ok(indexed)
}

pub async fn review(topic_id: i64, decision: Review<'_>) -> laravel::Result<()> {
    db::transaction_with_attempts(3, async move |_| match decision {
        Review::Accept(category) => accept_topic(topic_id, category).await,
        Review::Dismiss => dismiss_topic(topic_id).await,
        Review::Merge(target_id) => merge_topic(topic_id, target_id).await,
    })
    .await
}

async fn accept_topic(topic_id: i64, category: Option<&str>) -> laravel::Result<()> {
    let Some(topic) = KnowledgeTopic::find(topic_id).await? else {
        return Err(stale_review());
    };
    if topic.archived_at.is_some() {
        return Err(stale_review());
    }
    match topic.status {
        TopicStatus::Accepted => Ok(()),
        TopicStatus::Dismissed => Err(stale_review()),
        TopicStatus::Pending => {
            let category_id = match category {
                Some(name) => category_id_for_name(name)
                    .await?
                    .ok_or_else(|| invalid("category", "Choose a valid category."))?,
                None => topic.category_id,
            };
            let updated = db::table("knowledge_topics")
                .filter(db::col("id").eq(topic_id))
                .filter(db::col("status").eq("pending"))
                .update(values! {
                    status: "accepted",
                    category_id: category_id,
                    updated_at: laravel::now(),
                })
                .await?;
            if updated == 1 {
                advance_revision(None).await?;
                return Ok(());
            }
            match KnowledgeTopic::find(topic_id).await? {
                Some(current) if current.status == TopicStatus::Accepted => Ok(()),
                _ => Err(stale_review()),
            }
        }
    }
}

async fn dismiss_topic(topic_id: i64) -> laravel::Result<()> {
    let Some(topic) = KnowledgeTopic::find(topic_id).await? else {
        return Err(stale_review());
    };
    if topic.archived_at.is_some() {
        return Err(stale_review());
    }
    match topic.status {
        TopicStatus::Accepted => Err(stale_review()),
        TopicStatus::Dismissed => {
            let deleted = db::table("knowledge_topic_pipeline")
                .filter(db::col("topic_id").eq(topic_id))
                .delete()
                .await?;
            if deleted > 0 {
                advance_revision(None).await?;
            }
            Ok(())
        }
        TopicStatus::Pending => {
            let updated = db::table("knowledge_topics")
                .filter(db::col("id").eq(topic_id))
                .filter(db::col("status").eq("pending"))
                .update(values! {
                    status: "dismissed",
                    updated_at: laravel::now(),
                })
                .await?;
            if updated == 1 {
                db::table("knowledge_topic_pipeline")
                    .filter(db::col("topic_id").eq(topic_id))
                    .delete()
                    .await?;
                advance_revision(None).await?;
                return Ok(());
            }
            match KnowledgeTopic::find(topic_id).await? {
                Some(current) if current.status == TopicStatus::Dismissed => {
                    let deleted = db::table("knowledge_topic_pipeline")
                        .filter(db::col("topic_id").eq(topic_id))
                        .delete()
                        .await?;
                    if deleted > 0 {
                        advance_revision(None).await?;
                    }
                    Ok(())
                }
                _ => Err(stale_review()),
            }
        }
    }
}

async fn merge_topic(topic_id: i64, target_id: i64) -> laravel::Result<()> {
    merge_topic_rows(topic_id, target_id, TopicStatus::Pending).await?;
    advance_revision(None).await?;
    Ok(())
}

pub(crate) async fn merge_topic_rows(topic_id: i64, target_id: i64, source_status: TopicStatus) -> laravel::Result<()> {
    if topic_id == target_id {
        return Err(stale_review());
    }
    let source_status_name = match source_status {
        TopicStatus::Accepted => "accepted",
        TopicStatus::Pending => "pending",
        TopicStatus::Dismissed => "dismissed",
    };
    let Some(source) = KnowledgeTopic::find(topic_id).await? else {
        return Err(stale_review());
    };
    if source.status != source_status || source.archived_at.is_some() {
        return Err(stale_review());
    }
    let Some(target) = KnowledgeTopic::find(target_id).await? else {
        return Err(stale_review());
    };
    if target.status != TopicStatus::Accepted || target.archived_at.is_some() {
        return Err(stale_review());
    }

    let claimed = db::table("knowledge_topics")
        .filter(db::col("id").eq(topic_id))
        .filter(db::col("status").eq(source_status_name))
        .update(values! {
            status: "accepted",
            updated_at: laravel::now(),
        })
        .await?;
    if claimed != 1 {
        return Err(stale_review());
    }

    let now = laravel::now();
    db::table("knowledge_topic_aliases")
        .filter(db::col("topic_id").eq(topic_id))
        .update(values! {
            topic_id: target_id,
            updated_at: now.clone(),
        })
        .await?;

    let source_links = load_links(topic_id).await?;
    let target_links = load_links(target_id).await?;
    let target_by_pipeline: HashMap<i64, PipelineLink> =
        target_links.into_iter().map(|link| (link.pipeline_id, link)).collect();

    for source_link in source_links {
        if let Some(target_link) = target_by_pipeline.get(&source_link.pipeline_id) {
            let mut passages: Vec<Passage> = target_link
                .passages
                .0
                .iter()
                .cloned()
                .map(serde_json::from_value)
                .collect::<Result<_, _>>()?;
            let source_passages: Vec<Passage> = source_link
                .passages
                .0
                .iter()
                .cloned()
                .map(serde_json::from_value)
                .collect::<Result<_, _>>()?;
            for passage in source_passages {
                push_passage(&mut passages, passage);
            }
            let intent = aggregate_intent(&passages);
            let passages = select_passages(passages, intent);
            let stored: Vec<serde_json::Value> = passages
                .into_iter()
                .map(serde_json::to_value)
                .collect::<Result<_, _>>()?;
            let decision = target_link.decision.clone().or_else(|| source_link.decision.clone());
            db::table("knowledge_topic_pipeline")
                .filter(db::col("topic_id").eq(target_id))
                .filter(db::col("pipeline_id").eq(source_link.pipeline_id))
                .update(values! {
                    intent: intent.as_str(),
                    passages: db::Json(stored),
                    decision: decision,
                    matched: true,
                    updated_at: now.clone(),
                })
                .await?;
            db::table("knowledge_topic_pipeline")
                .filter(db::col("topic_id").eq(topic_id))
                .filter(db::col("pipeline_id").eq(source_link.pipeline_id))
                .delete()
                .await?;
        } else {
            db::table("knowledge_topic_pipeline")
                .filter(db::col("topic_id").eq(topic_id))
                .filter(db::col("pipeline_id").eq(source_link.pipeline_id))
                .update(values! {
                    topic_id: target_id,
                    updated_at: now.clone(),
                })
                .await?;
        }
    }

    db::table("knowledge_topics")
        .filter(db::col("id").eq(topic_id))
        .delete()
        .await?;
    Ok(())
}

async fn load_links(topic_id: i64) -> laravel::Result<Vec<PipelineLink>> {
    db::table("knowledge_topic_pipeline")
        .select(["pipeline_id", "passages", "decision"])
        .filter(db::col("topic_id").eq(topic_id))
        .order_by(db::col("pipeline_id").asc())
        .get()
        .await
}

pub async fn resolve(topic_id: i64, pipeline_id: i64, extraction_id: i64, decision: Decision) -> laravel::Result<()> {
    db::transaction_with_attempts(3, async move |_| {
        let Some(extraction) =
            KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline_id)).await?
        else {
            return Err(stale_review());
        };
        if extraction.id != extraction_id {
            return Err(stale_review());
        }
        let Some(topic) = KnowledgeTopic::find(topic_id).await? else {
            return Err(stale_review());
        };
        if topic.status != TopicStatus::Accepted || topic.archived_at.is_some() {
            return Err(stale_review());
        }
        let updated = db::table("knowledge_topic_pipeline")
            .filter(db::col("topic_id").eq(topic_id))
            .filter(db::col("pipeline_id").eq(pipeline_id))
            .filter(db::col("extraction_id").eq(extraction_id))
            .filter(db::col("decision").is_null())
            .filter(db::col("intent").eq("review"))
            .filter(db::col("matched").eq(true))
            .update(values! {
                decision: decision.as_str(),
                updated_at: laravel::now(),
            })
            .await?;
        if updated != 1 {
            return Err(stale_review());
        }
        Ok(())
    })
    .await
}

pub(crate) fn indexable_pipelines() -> db::Builder<Pipeline> {
    let scan = db::table("scans")
        .select(["id"])
        .filter(db::col("scans.pipeline_id").eq(db::col("pipelines.id")));
    let extraction = db::table("knowledge_extractions")
        .select(["id"])
        .filter(db::col("knowledge_extractions.pipeline_id").eq(db::col("pipelines.id")))
        .filter(db::col("knowledge_extractions.contract").eq(EXTRACTION_CONTRACT));
    Pipeline::query()
        .filter(Pipeline::status.eq(PipelineStatus::Evaluated))
        .filter(db::exists(scan))
        .filter(!db::exists(extraction))
}

async fn eligible_for_indexing(limit: u64) -> laravel::Result<Vec<i64>> {
    indexable_pipelines()
        .order_by(Pipeline::id.asc())
        .limit(limit)
        .pluck(Pipeline::id)
        .await
}

async fn index_saved_job(catalog: &Catalog, pipeline_id: i64) -> laravel::Result<bool> {
    let result = db::transaction(async |_| {
        let Some(pipeline) = Pipeline::find(pipeline_id).await? else {
            return Ok(false);
        };
        if pipeline.status != PipelineStatus::Evaluated {
            return Ok(false);
        }
        let Some(scan) = Scan::first_where(Scan::pipeline_id.eq(pipeline_id)).await? else {
            return Ok(false);
        };
        let existing = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline_id)).await?;
        if existing
            .as_ref()
            .is_some_and(|extraction| extraction.contract == EXTRACTION_CONTRACT)
        {
            return Ok(false);
        }
        let job = saved_job(&pipeline)?;
        let (observations, complete) = match &existing {
            Some(extraction) => match &extraction.observations {
                Some(value) => {
                    let (validated, valid_complete) = ground(&job, Some(value));
                    (validated, extraction.complete && valid_complete)
                }
                None => (None, false),
            },
            None => (None, false),
        };
        if let Some(observations) = &observations {
            replace(catalog, &pipeline, &scan, &job, Some(observations), complete).await?;
        } else {
            let anchors = local_anchors(&scan, &job);
            replace_local(catalog, &pipeline, &scan, &job, &anchors, false).await?;
        }
        Ok(true)
    })
    .await;

    match result {
        Ok(indexed) => Ok(indexed),
        Err(error) => {
            tracing::warn!(
                pipeline_id,
                status = error.status().as_u16(),
                error_type = error.type_name(),
                "saved job indexing failed"
            );
            Err(index_retry_error())
        }
    }
}

fn empty_job() -> JobPayload {
    JobPayload {
        title: None,
        company: None,
        location: None,
        description: None,
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    }
}

fn saved_job(pipeline: &Pipeline) -> laravel::Result<JobPayload> {
    match &pipeline.payload {
        None | Some(serde_json::Value::Null) => Ok(empty_job()),
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| index_retry_error()),
    }
}

fn local_anchors(scan: &Scan, job: &JobPayload) -> Vec<Observation> {
    let title = job.title.as_deref().unwrap_or_default();
    let description = job.description.as_deref().unwrap_or_default();
    let mut seen = HashSet::new();
    let mut anchors = Vec::new();
    for requirement in &scan.evaluation.0.requirements {
        let phrase = requirement.requirement.trim();
        if phrase.is_empty() || !seen.insert(phrase.to_string()) {
            continue;
        }
        if !title.contains(phrase) && !description.contains(phrase) {
            continue;
        }
        anchors.push(Observation {
            term: phrase.to_string(),
            category: "Other".into(),
            intent: Intent::Mention,
            evidence: phrase.to_string(),
        });
    }
    anchors
}

fn recoverable_indexing_error(error: &laravel::Error) -> bool {
    error.downcast_ref::<db::DatabaseError>().is_some() && !db::is_lost_connection(error)
}

fn index_retry_error() -> laravel::Error {
    laravel::Error::new(
        500,
        std::io::Error::other("Saved job data could not be indexed; retry indexing."),
    )
}

#[allow(clippy::too_many_arguments)]
async fn write_replacement(
    expected_revision: i64,
    pipeline: &Pipeline,
    scan: &Scan,
    job: &JobPayload,
    plans: Vec<FindingPlan>,
    classification: Classification,
    stored_observations: Option<serde_json::Value>,
    complete: bool,
) -> laravel::Result<()> {
    let fingerprint = extraction::fingerprint(job);
    let (company, company_key) = normalized_identity(job.company.as_deref());
    let (title, title_key) = normalized_identity(job.title.as_deref());
    let pipeline_id = pipeline.id;
    let scan_id = scan.id;
    let scan_pipeline_id = scan.pipeline_id;
    let job_title = job.title.clone();
    let job_description = job.description.clone();
    let job = job.clone();

    db::transaction(async move |_| {
        let current = Pipeline::query()
            .with(Pipeline::scan)
            .find(pipeline_id)
            .await?
            .ok_or_else(|| invalid_state("pipeline is no longer available"))?;
        if current.status != PipelineStatus::Evaluated {
            return Err(invalid_state("pipeline is not evaluated"));
        }
        if scan_pipeline_id != pipeline_id {
            return Err(invalid_state("scan does not belong to pipeline"));
        }
        if current.scan.as_ref().map(|current| current.id) != Some(scan_id) {
            return Err(invalid_state("scan is not current for pipeline"));
        }
        let saved = match &current.payload {
            None | Some(serde_json::Value::Null) => empty_job(),
            Some(value) => serde_json::from_value::<JobPayload>(value.clone())
                .map_err(|_| invalid_state("pipeline payload is unreadable"))?,
        };
        if saved.title != job_title || saved.description != job_description {
            return Err(invalid_state("saved job does not match the supplied inputs"));
        }

        let current_revision: i64 = db::table("knowledge_catalog_state")
            .filter(db::col("id").eq(1))
            .value("revision")
            .await?
            .unwrap_or_default();
        let plans = if current_revision == expected_revision {
            plans
        } else {
            let catalog = Box::pin(Catalog::load()).await?;
            let findings = match &classification {
                Classification::Hints(observations) => classify(&catalog, &job, observations.as_deref().unwrap_or(&[])),
                Classification::Anchors(anchors) => classify_anchors(&catalog, &job, anchors),
            };
            prepare_findings(findings)
        };

        let old = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline_id)).await?;
        let repeated = old.as_ref().is_some_and(|old| old.fingerprint == fingerprint);
        let previous_links = if repeated {
            load_replacement_links(pipeline_id).await?
        } else {
            Vec::new()
        };
        let decisions: HashMap<i64, String> = previous_links
            .iter()
            .filter_map(|link| link.decision.as_ref().map(|decision| (link.topic_id, decision.clone())))
            .collect();
        if let Some(old) = old {
            old.delete().await?;
        }

        let extraction = create!(KnowledgeExtraction {
            pipeline_id,
            scan_id,
            fingerprint,
            contract: EXTRACTION_CONTRACT,
            observations: stored_observations,
            complete,
            company,
            company_key,
            title,
            title_key,
        })
        .await?;

        let mut links: Vec<LinkPlan> = Vec::new();
        let mut by_topic: HashMap<i64, usize> = HashMap::new();
        for plan in plans {
            let Some(topic) = resolve_topic(&plan.term, &plan.category, plan.intent).await? else {
                continue;
            };
            if topic.status == TopicStatus::Dismissed || topic.archived_at.is_some() {
                continue;
            }
            if let Some(&index) = by_topic.get(&topic.id) {
                merge_link(&mut links[index], &plan);
            } else {
                by_topic.insert(topic.id, links.len());
                links.push(LinkPlan {
                    topic_id: topic.id,
                    intent: plan.intent,
                    passages: plan.passages,
                    decision: decisions.get(&topic.id).cloned(),
                });
            }
        }

        let mut linked_topics = HashSet::new();
        for mut link in links {
            link.passages = select_passages(link.passages, link.intent);
            let passages = link
                .passages
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?;
            let topic = KnowledgeTopic::find_or_fail(link.topic_id).await?;
            let evidence = joined!(TopicEvidence {
                extraction_id: extraction.id,
                intent: link.intent.as_str(),
                passages: db::Json(passages),
                decision: link.decision,
            });
            pipeline.topics().attach((topic, evidence)).await?;
            linked_topics.insert(link.topic_id);
        }

        for previous in previous_links {
            if linked_topics.contains(&previous.topic_id) {
                continue;
            }
            let archived = previous.archived != 0;
            if !archived && previous.decision.is_none() {
                continue;
            }
            let matched = archived && previous.matched != 0;
            db::table("knowledge_topic_pipeline")
                .insert(values! {
                    topic_id: previous.topic_id,
                    pipeline_id: pipeline_id,
                    extraction_id: extraction.id,
                    intent: previous.intent,
                    passages: previous.passages,
                    decision: previous.decision,
                    matched: matched,
                    created_at: previous.created_at,
                    updated_at: previous.updated_at,
                })
                .await?;
        }

        Ok(())
    })
    .await
}

fn invalid_state(message: &str) -> laravel::Error {
    laravel::Error::new(409, std::io::Error::other(message))
}

fn normalized_identity(value: Option<&str>) -> (Option<String>, Option<String>) {
    let original = value.map(str::to_string);
    let normalized = value.map(key).filter(|value| !value.is_empty());
    (original, normalized)
}

async fn load_replacement_links(pipeline_id: i64) -> laravel::Result<Vec<ReplacementLink>> {
    db::table("knowledge_topic_pipeline")
        .join(
            "knowledge_topics",
            db::col("knowledge_topics.id").eq(db::col("knowledge_topic_pipeline.topic_id")),
        )
        .select((
            "knowledge_topic_pipeline.topic_id",
            "knowledge_topic_pipeline.intent",
            "knowledge_topic_pipeline.passages",
            "knowledge_topic_pipeline.decision",
            "knowledge_topic_pipeline.matched",
            "knowledge_topic_pipeline.created_at",
            "knowledge_topic_pipeline.updated_at",
            db::raw!("case when knowledge_topics.archived_at is not null then 1 else 0 end").alias("archived"),
        ))
        .filter(db::col("knowledge_topic_pipeline.pipeline_id").eq(pipeline_id))
        .order_by(db::col("knowledge_topic_pipeline.topic_id").asc())
        .get()
        .await
}

async fn resolve_topic(term: &str, category: &str, intent: Intent) -> laravel::Result<Option<KnowledgeTopic>> {
    let alias_key = key(term);
    if let Some(alias) = KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq(&alias_key)).await? {
        return Ok(KnowledgeTopic::find(alias.topic_id)
            .await?
            .filter(|topic| topic.archived_at.is_none()));
    }
    if intent == Intent::Mention {
        return Ok(None);
    }

    let name = term.trim();
    if name.is_empty() {
        return Ok(None);
    }
    let category = if category.trim().is_empty() { "Other" } else { category };
    let category_id = resolve_source_category_id(category).await?;
    let (recognize_versions, professional) = crate::services::knowledge::legacy_rules(category);
    let topic = create!(KnowledgeTopic {
        name: name.to_string(),
        category_id,
        status: TopicStatus::Pending,
        recognize_versions,
        professional,
    })
    .await?;
    let inserted = db::table("knowledge_topic_aliases")
        .insert_or_ignore(values! {
            key: &alias_key,
            topic_id: topic.id,
            spelling: name,
            created_at: laravel::now(),
            updated_at: laravel::now(),
        })
        .await?;
    if inserted > 0 {
        return Ok(Some(topic));
    }

    topic.delete().await?;
    let Some(alias) = KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq(&alias_key)).await? else {
        return Ok(None);
    };
    Ok(KnowledgeTopic::find(alias.topic_id)
        .await?
        .filter(|topic| topic.archived_at.is_none()))
}

/// Resolve a default or provider category label through its original
/// built-in label; unknown, Other and removed labels use the current
/// fallback category.
async fn resolve_source_category_id(label: &str) -> laravel::Result<i64> {
    let normalized = key(label);
    let fallback: i64 = db::table("knowledge_catalog_state")
        .filter(db::col("id").eq(1))
        .value("fallback_category_id")
        .await?
        .ok_or_else(|| laravel::abort(422))?;
    if normalized.is_empty() || normalized == "other" {
        return Ok(fallback);
    }
    let categories = KnowledgeCategory::all().await?;
    Ok(categories
        .into_iter()
        .find(|category| {
            category
                .source_label
                .as_deref()
                .is_some_and(|source| key(source) == normalized)
        })
        .map_or(fallback, |category| category.id))
}

fn prepare_findings(findings: Vec<Finding>) -> Vec<FindingPlan> {
    findings
        .into_iter()
        .filter(|finding| finding.intent != Intent::Excluded)
        .filter_map(|finding| {
            let mut passages = Vec::new();
            for passage in finding.passages {
                if passage.intent == Intent::Excluded && finding.intent != Intent::Review {
                    continue;
                }
                push_passage(&mut passages, passage);
            }
            (!passages.is_empty()).then_some(FindingPlan {
                term: finding.term,
                category: finding.category,
                intent: finding.intent,
                passages,
            })
        })
        .collect()
}

fn merge_link(link: &mut LinkPlan, plan: &FindingPlan) {
    for passage in &plan.passages {
        push_passage(&mut link.passages, passage.clone());
    }
    link.intent = aggregate_intent(&link.passages);
}
