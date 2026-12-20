use std::collections::HashMap;

use laravel::db::{self, values};
use laravel::model::{create, joined};

use crate::models::{
    Finding, Intent, JobPayload, KnowledgeExtraction, KnowledgeTopic, KnowledgeTopicAlias, Observation, Passage,
    Pipeline, PipelineStatus, Scan, TopicEvidence, TopicStatus,
};
use crate::services::knowledge::extraction::{self, EXTRACTION_CONTRACT};
use crate::services::knowledge::{Catalog, classify, key};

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
    let plans = prepare_findings(classify(catalog, job, observations.unwrap_or(&[])));
    let stored_observations = observations.map(serde_json::to_value).transpose()?;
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
        let payload = current
            .payload
            .as_ref()
            .ok_or_else(|| invalid_state("pipeline has no saved payload"))?;
        let saved = serde_json::from_value::<JobPayload>(payload.clone())
            .map_err(|_| invalid_state("pipeline payload is unreadable"))?;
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
            let Some(topic) = resolve_topic(&plan.term, &plan.category).await? else {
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

async fn resolve_topic(term: &str, category: &str) -> laravel::Result<Option<KnowledgeTopic>> {
    let alias_key = key(term);
    if let Some(alias) = KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq(&alias_key)).await? {
        return KnowledgeTopic::find(alias.topic_id).await;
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
                if passages.iter().any(|existing| same_passage(existing, &passage)) {
                    continue;
                }
                passages.push(passage);
            }
            let passages = select_passages(passages, finding.intent);
            (!passages.is_empty()).then_some(FindingPlan {
                term: finding.term,
                category: finding.category,
                intent: finding.intent,
                passages,
            })
        })
        .collect()
}

fn same_passage(left: &Passage, right: &Passage) -> bool {
    left.field == right.field
        && left.span == right.span
        && left.version == right.version
        && left.intent == right.intent
        && left.group == right.group
}

fn select_passages(passages: Vec<Passage>, intent: Intent) -> Vec<Passage> {
    if passages.len() <= 5 {
        return passages;
    }

    let priority = |passage_intent: Intent| -> u8 {
        if passage_intent == intent {
            0
        } else {
            match passage_intent {
                Intent::Required => 1,
                Intent::Alternative => 2,
                Intent::Preferred => 3,
                Intent::Responsibility => 4,
                Intent::Review => 5,
                Intent::Excluded => 6,
                Intent::Mention => 7,
            }
        }
    };
    let mut order: Vec<usize> = (0..passages.len()).collect();
    order.sort_by_key(|&index| (priority(passages[index].intent), index));
    let mut selected: Vec<usize> = Vec::new();
    let mut seen_intents: Vec<Intent> = Vec::new();
    for &index in &order {
        let passage_intent = passages[index].intent;
        if selected.len() < 5 && !seen_intents.contains(&passage_intent) {
            seen_intents.push(passage_intent);
            selected.push(index);
        }
    }
    for index in order {
        if selected.len() == 5 {
            break;
        }
        if !selected.contains(&index) {
            selected.push(index);
        }
    }
    selected.sort_unstable();
    selected.into_iter().map(|index| passages[index].clone()).collect()
}

fn merge_link(link: &mut LinkPlan, plan: &FindingPlan) {
    link.intent = merge_intent(link.intent, plan.intent);
    for passage in &plan.passages {
        if !link.passages.iter().any(|existing| same_passage(existing, passage)) {
            link.passages.push(passage.clone());
        }
    }
    link.passages = select_passages(std::mem::take(&mut link.passages), link.intent);
}

fn merge_intent(left: Intent, right: Intent) -> Intent {
    if left == right {
        return left;
    }
    if left == Intent::Review || right == Intent::Review {
        return Intent::Review;
    }
    let rank = |intent: Intent| match intent {
        Intent::Required => 0,
        Intent::Alternative => 1,
        Intent::Preferred => 2,
        Intent::Responsibility => 3,
        Intent::Excluded => 4,
        Intent::Mention => 5,
        Intent::Review => 6,
    };
    if rank(left) <= rank(right) { left } else { right }
}
