use std::collections::{HashMap, HashSet};

use laravel::db::{self, values};
use laravel::model::{create, joined};

use crate::models::{
    Finding, Intent, JobPayload, KnowledgeExtraction, KnowledgeTopic, KnowledgeTopicAlias, Observation, PageType,
    Passage, Pipeline, PipelineStatus, Scan, TopicEvidence, TopicStatus,
};
use crate::services::knowledge::extraction::{self, EXTRACTION_CONTRACT};
use crate::services::knowledge::{
    Catalog, aggregate_intent, classify, classify_anchors, ground, key, push_passage, select_passages,
};

const INDEX_BATCH_LIMIT: u64 = 100;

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

pub async fn replace(
    catalog: &Catalog,
    pipeline: &Pipeline,
    scan: &Scan,
    job: &JobPayload,
    observations: Option<&[Observation]>,
    complete: bool,
) -> laravel::Result<()> {
    let (observations, complete) = validate_observations(job, observations, complete)?;
    let plans = prepare_findings(classify(catalog, job, observations.as_deref().unwrap_or(&[])));
    let stored_observations = observations.map(serde_json::to_value).transpose()?;
    write_replacement(pipeline, scan, job, plans, stored_observations, complete).await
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
    write_replacement(pipeline, scan, job, plans, None, complete).await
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

async fn eligible_for_indexing(limit: u64) -> laravel::Result<Vec<i64>> {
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

async fn write_replacement(
    pipeline: &Pipeline,
    scan: &Scan,
    job: &JobPayload,
    plans: Vec<FindingPlan>,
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

        let decisions = current_decisions(pipeline_id).await?;
        if let Some(old) = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline_id)).await? {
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
            if topic.status == TopicStatus::Dismissed {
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

async fn current_decisions(pipeline_id: i64) -> laravel::Result<HashMap<i64, String>> {
    let rows: Vec<(i64, String)> = db::table("knowledge_topic_pipeline")
        .select(["topic_id", "decision"])
        .filter(db::col("pipeline_id").eq(pipeline_id))
        .filter(db::col("decision").is_not_null())
        .get()
        .await?;

    Ok(rows.into_iter().collect())
}

async fn resolve_topic(term: &str, category: &str, intent: Intent) -> laravel::Result<Option<KnowledgeTopic>> {
    let alias_key = key(term);
    if let Some(alias) = KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq(&alias_key)).await? {
        return KnowledgeTopic::find(alias.topic_id).await;
    }
    if intent == Intent::Mention {
        return Ok(None);
    }

    let name = term.trim();
    if name.is_empty() {
        return Ok(None);
    }
    let category = if category.trim().is_empty() { "Other" } else { category };
    let topic = create!(KnowledgeTopic {
        name: name.to_string(),
        category: category.to_string(),
        status: TopicStatus::Pending,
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
    KnowledgeTopic::find(alias.topic_id).await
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
