use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::StandaloneError;
use super::backup::{PipelineRecord, Records, ScanRecord};
use crate::models::{JobPayload, Observation, PageType, Passage};
use crate::services::knowledge::handbook::{self, Content};
use crate::services::knowledge::{
    EXTRACTION_CONTRACT, Field, aggregate_intent, fingerprint, ground, key, same_passage, validate_paths,
};

const CATEGORIES: &[&str] = &[
    "Languages",
    "Frameworks and runtimes",
    "Databases",
    "Infrastructure",
    "Engineering practices",
    "Professional skills",
    "Other",
];

const INTENTS: &[&str] = &[
    "required",
    "alternative",
    "preferred",
    "responsibility",
    "review",
    "mention",
    "excluded",
];

const DECISIONS: &[&str] = &["required", "alternative", "preferred", "responsibility", "excluded"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeRecords {
    pub topics: Vec<KnowledgeTopicRecord>,
    pub aliases: Vec<KnowledgeAliasRecord>,
    pub relations: Vec<KnowledgeRelationRecord>,
    pub extractions: Vec<KnowledgeExtractionRecord>,
    pub links: Vec<KnowledgeLinkRecord>,
    pub chapters: Vec<KnowledgeChapterRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeCounts {
    pub topics: u64,
    pub aliases: u64,
    pub relations: u64,
    pub extractions: u64,
    pub links: u64,
    pub chapters: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeTopicRecord {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeAliasRecord {
    pub id: i64,
    pub topic_id: i64,
    pub key: String,
    pub spelling: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeRelationRecord {
    pub parent_id: i64,
    pub child_id: i64,
    pub position: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeExtractionRecord {
    pub id: i64,
    pub pipeline_id: i64,
    pub scan_id: i64,
    pub fingerprint: String,
    pub contract: i64,
    pub observations: Option<Vec<Observation>>,
    pub complete: bool,
    pub company: Option<String>,
    pub company_key: Option<String>,
    pub title: Option<String>,
    pub title_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeLinkRecord {
    pub topic_id: i64,
    pub pipeline_id: i64,
    pub extraction_id: i64,
    pub intent: String,
    pub passages: Vec<Passage>,
    pub decision: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeChapterRecord {
    pub id: i64,
    pub topic_id: i64,
    pub kind: String,
    pub objective: String,
    pub objective_key: String,
    pub content: Content,
    pub model: String,
    pub generated_at: String,
    pub created_at: String,
    pub updated_at: String,
}

pub fn validate(records: &Records, version: u32) -> Result<Option<KnowledgeCounts>, StandaloneError> {
    match version {
        1 => {
            require(records.knowledge.is_none())?;
            Ok(None)
        }
        2 => {
            let vault = records.knowledge.as_ref().ok_or(StandaloneError::InvalidArchive)?;
            validate_vault(records, vault).map(Some)
        }
        _ => Err(StandaloneError::InvalidArchive),
    }
}

fn validate_vault(records: &Records, vault: &KnowledgeRecords) -> Result<KnowledgeCounts, StandaloneError> {
    let mut pipelines: HashMap<i64, &PipelineRecord> = HashMap::new();
    for pipeline in &records.pipelines {
        pipelines.insert(pipeline.id, pipeline);
    }
    let mut scans: HashMap<i64, &ScanRecord> = HashMap::new();
    for scan in &records.scans {
        scans.insert(scan.id, scan);
    }

    let mut topics: HashMap<i64, &KnowledgeTopicRecord> = HashMap::new();
    for topic in &vault.topics {
        require(topic.id > 0 && !topics.contains_key(&topic.id))?;
        require(!topic.name.trim().is_empty())?;
        require(matches!(topic.status.as_str(), "accepted" | "pending" | "dismissed"))?;
        require(CATEGORIES.contains(&topic.category.as_str()))?;
        topics.insert(topic.id, topic);
    }

    let mut alias_ids = HashSet::new();
    let mut alias_keys = HashSet::new();
    let mut canonical_aliases = HashSet::new();
    for alias in &vault.aliases {
        require(alias.id > 0 && alias_ids.insert(alias.id))?;
        let Some(topic) = topics.get(&alias.topic_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        let normalized = key(&alias.spelling);
        require(!normalized.is_empty() && alias.key == normalized)?;
        require(alias_keys.insert(alias.key.clone()))?;
        if alias.key == key(&topic.name) {
            canonical_aliases.insert(alias.topic_id);
        }
    }
    for (&topic_id, topic) in &topics {
        require(!key(&topic.name).is_empty())?;
        require(canonical_aliases.contains(&topic_id))?;
    }

    let mut relation_pairs = HashSet::new();
    let mut relation_positions: HashMap<i64, HashSet<i64>> = HashMap::new();
    for relation in &vault.relations {
        let Some(parent) = topics.get(&relation.parent_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        let Some(child) = topics.get(&relation.child_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        require(parent.status == "accepted" && child.status == "accepted")?;
        require(relation.parent_id != relation.child_id)?;
        require(relation.position >= 0)?;
        require(relation_pairs.insert((relation.parent_id, relation.child_id)))?;
        require(
            relation_positions
                .entry(relation.parent_id)
                .or_default()
                .insert(relation.position),
        )?;
    }
    validate_paths(
        topics.keys().copied(),
        vault
            .relations
            .iter()
            .map(|relation| (relation.parent_id, relation.child_id)),
    )
    .map_err(|_| StandaloneError::InvalidArchive)?;

    let mut extraction_ids = HashSet::new();
    let mut extraction_pipelines = HashSet::new();
    let mut extraction_scans = HashSet::new();
    let mut extractions: HashMap<i64, &KnowledgeExtractionRecord> = HashMap::new();
    for extraction in &vault.extractions {
        require(extraction.id > 0 && extraction_ids.insert(extraction.id))?;
        require(extraction_pipelines.insert(extraction.pipeline_id))?;
        require(extraction_scans.insert(extraction.scan_id))?;
        let Some(pipeline) = pipelines.get(&extraction.pipeline_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        require(pipeline.status == "evaluated")?;
        let Some(scan) = scans.get(&extraction.scan_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        require(scan.pipeline_id == extraction.pipeline_id)?;
        require(extraction.contract == EXTRACTION_CONTRACT)?;
        let (job, title, company) = saved_job(pipeline.payload.as_ref())?;
        require(extraction.fingerprint == fingerprint(&job))?;
        require(extraction.title == title && extraction.title_key == normalized_key(title.as_deref()))?;
        require(extraction.company == company && extraction.company_key == normalized_key(company.as_deref()))?;
        validate_observations(&job, extraction)?;
        extractions.insert(extraction.id, extraction);
    }

    let mut link_pairs = HashSet::new();
    for link in &vault.links {
        require(topics.contains_key(&link.topic_id))?;
        let Some(pipeline) = pipelines.get(&link.pipeline_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        let Some(extraction) = extractions.get(&link.extraction_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        require(extraction.pipeline_id == link.pipeline_id)?;
        require(link_pairs.insert((link.topic_id, link.pipeline_id)))?;
        require(INTENTS.contains(&link.intent.as_str()))?;
        require(link.intent == aggregate_intent(&link.passages).as_str())?;
        if let Some(decision) = &link.decision {
            require(DECISIONS.contains(&decision.as_str()))?;
        }
        require(!link.passages.is_empty() && link.passages.len() <= 5)?;
        let (job, _, _) = saved_job(pipeline.payload.as_ref())?;
        for (index, passage) in link.passages.iter().enumerate() {
            validate_passage(&job, passage)?;
            for earlier in &link.passages[..index] {
                require(!same_passage(earlier, passage))?;
            }
        }
    }

    let mut chapter_ids = HashSet::new();
    let mut chapter_identities = HashSet::new();
    for chapter in &vault.chapters {
        require(chapter.id > 0 && chapter_ids.insert(chapter.id))?;
        let Some(topic) = topics.get(&chapter.topic_id) else {
            return Err(StandaloneError::InvalidArchive);
        };
        require(topic.status == "accepted")?;
        require(chapter.kind == chapter.content.kind())?;
        match chapter.kind.as_str() {
            "outline" => {
                require(chapter.objective.is_empty())?;
                require(chapter.objective_key.is_empty())?;
            }
            "lesson" => {
                require(chapter.objective == chapter.objective.trim())?;
                require(!chapter.objective.is_empty())?;
                require(chapter.objective.chars().count() <= 160)?;
                let normalized = key(&chapter.objective);
                require(!normalized.is_empty() && chapter.objective_key == normalized)?;
            }
            _ => return Err(StandaloneError::InvalidArchive),
        }
        require(handbook::validate(&chapter.content).is_ok())?;
        require(!chapter.model.trim().is_empty())?;
        require(!chapter.generated_at.trim().is_empty())?;
        require(!chapter.created_at.trim().is_empty())?;
        require(!chapter.updated_at.trim().is_empty())?;
        require(chapter_identities.insert((chapter.topic_id, chapter.content.kind(), chapter.objective_key.clone())))?;
    }

    Ok(KnowledgeCounts {
        topics: vault.topics.len() as u64,
        aliases: vault.aliases.len() as u64,
        relations: vault.relations.len() as u64,
        extractions: vault.extractions.len() as u64,
        links: vault.links.len() as u64,
        chapters: vault.chapters.len() as u64,
    })
}

fn validate_observations(job: &JobPayload, extraction: &KnowledgeExtractionRecord) -> Result<(), StandaloneError> {
    if extraction.complete {
        require(extraction.observations.is_some())?;
    }
    let Some(observations) = &extraction.observations else {
        return Ok(());
    };
    let value = serde_json::to_value(observations).map_err(|_| StandaloneError::InvalidArchive)?;
    let (validated, complete) = ground(job, Some(&value));
    require(complete)?;
    require(validated.as_deref() == Some(observations.as_slice()))?;
    Ok(())
}

fn validate_passage(job: &JobPayload, passage: &Passage) -> Result<(), StandaloneError> {
    let text = match passage.field {
        Field::Title => job.title.as_deref(),
        Field::Description => job.description.as_deref(),
    }
    .ok_or(StandaloneError::InvalidArchive)?;
    require(passage.span.start < passage.span.end)?;
    let source = text.get(passage.span.clone()).ok_or(StandaloneError::InvalidArchive)?;
    require(passage.excerpt == source)?;
    if let Some(heading) = &passage.heading {
        require(text.get(heading.clone()).is_some())?;
    }
    if let Some(group) = &passage.group {
        require(text.get(group.clone()).is_some())?;
    }
    Ok(())
}

fn saved_job(
    payload: Option<&serde_json::Value>,
) -> Result<(JobPayload, Option<String>, Option<String>), StandaloneError> {
    let title = payload_string(payload, "title")?;
    let description = payload_string(payload, "description")?;
    let company = payload_string(payload, "company")?;
    let job = JobPayload {
        title: title.clone(),
        company: None,
        location: None,
        description,
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    };
    Ok((job, title, company))
}

fn payload_string(payload: Option<&serde_json::Value>, field: &str) -> Result<Option<String>, StandaloneError> {
    let Some(payload) = payload else {
        return Ok(None);
    };
    match payload {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Object(map) => match map.get(field) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(StandaloneError::InvalidArchive),
        },
        _ => Err(StandaloneError::InvalidArchive),
    }
}

fn normalized_key(value: Option<&str>) -> Option<String> {
    value.map(key).filter(|value| !value.is_empty())
}

fn require(condition: bool) -> Result<(), StandaloneError> {
    if condition {
        Ok(())
    } else {
        Err(StandaloneError::InvalidArchive)
    }
}
