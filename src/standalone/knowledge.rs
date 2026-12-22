use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};

use super::StandaloneError;
use super::backup::{PipelineRecord, Records, ScanRecord, boolean, collect, int, opt_text, text};
use crate::models::{ChapterAuthorship, JobPayload, Observation, PageType, Passage};
use crate::services::knowledge::handbook::{self, Content};
use crate::services::knowledge::{
    CATEGORIES, EXTRACTION_CONTRACT, Field, aggregate_intent, fingerprint, ground, key, legacy_rules, same_passage,
    validate_paths,
};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<KnowledgeCategoryRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_category_id: Option<i64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeCategoryRecord {
    pub id: i64,
    pub name: String,
    pub source_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeTopicSettings {
    pub seed_key: Option<String>,
    pub recognize_versions: bool,
    pub professional: bool,
    pub case_sensitive: bool,
    pub require_review: bool,
    pub archived_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeTopicRecord {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<KnowledgeTopicSettings>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<bool>,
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
    pub model: Option<String>,
    pub generated_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorship: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
}

pub fn validate(records: &Records, version: u32) -> Result<Option<KnowledgeCounts>, StandaloneError> {
    match version {
        1 => {
            require(records.knowledge.is_none())?;
            Ok(None)
        }
        2 | 3 => {
            let vault = records.knowledge.as_ref().ok_or(StandaloneError::InvalidArchive)?;
            validate_vault(records, vault, version).map(Some)
        }
        _ => Err(StandaloneError::InvalidArchive),
    }
}

fn validate_vault(
    records: &Records,
    vault: &KnowledgeRecords,
    version: u32,
) -> Result<KnowledgeCounts, StandaloneError> {
    let mut pipelines: HashMap<i64, &PipelineRecord> = HashMap::new();
    for pipeline in &records.pipelines {
        pipelines.insert(pipeline.id, pipeline);
    }
    let mut scans: HashMap<i64, &ScanRecord> = HashMap::new();
    for scan in &records.scans {
        scans.insert(scan.id, scan);
    }

    let mut category_names = HashSet::new();
    match version {
        2 => {
            require(vault.categories.is_none())?;
            require(vault.fallback_category_id.is_none())?;
        }
        3 => {
            let categories = vault.categories.as_ref().ok_or(StandaloneError::InvalidArchive)?;
            let mut category_ids = HashSet::new();
            let mut category_keys = HashSet::new();
            let mut source_labels = HashSet::new();
            for category in categories {
                require(category.id > 0 && category_ids.insert(category.id))?;
                require(!category.name.trim().is_empty() && category.name == category.name.trim())?;
                require(category.name.chars().count() <= 64)?;
                let normalized = key(&category.name);
                require(!normalized.is_empty() && category_keys.insert(normalized))?;
                if let Some(source_label) = &category.source_label {
                    require(CATEGORIES.contains(&source_label.as_str()))?;
                    require(source_labels.insert(source_label.as_str()))?;
                }
                category_names.insert(category.name.as_str());
            }
            let fallback = vault.fallback_category_id.ok_or(StandaloneError::InvalidArchive)?;
            require(category_ids.contains(&fallback))?;
        }
        _ => return Err(StandaloneError::InvalidArchive),
    }

    let mut topics: HashMap<i64, &KnowledgeTopicRecord> = HashMap::new();
    let mut seeds = HashSet::new();
    let builtin_seeds = builtin_seed_keys();
    for topic in &vault.topics {
        require(topic.id > 0 && !topics.contains_key(&topic.id))?;
        require(!topic.name.trim().is_empty())?;
        require(matches!(topic.status.as_str(), "accepted" | "pending" | "dismissed"))?;
        match version {
            2 => {
                require(CATEGORIES.contains(&topic.category.as_str()))?;
                require(topic.settings.is_none())?;
            }
            3 => {
                require(topic.name == topic.name.trim() && topic.name.chars().count() <= 96)?;
                require(category_names.contains(topic.category.as_str()))?;
                let settings = topic.settings.as_ref().ok_or(StandaloneError::InvalidArchive)?;
                if let Some(archived_at) = &settings.archived_at {
                    require(!archived_at.trim().is_empty())?;
                    require(topic.status == "accepted")?;
                }
                if let Some(seed_key) = &settings.seed_key {
                    require(builtin_seeds.contains(seed_key.as_str()))?;
                    require(seeds.insert(seed_key.as_str()))?;
                }
            }
            _ => return Err(StandaloneError::InvalidArchive),
        }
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
        if version == 3 {
            require(alias.spelling == alias.spelling.trim() && alias.spelling.chars().count() <= 96)?;
        }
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
        match version {
            2 => require(link.matched.is_none())?,
            3 => {
                let matched = link.matched.ok_or(StandaloneError::InvalidArchive)?;
                if !matched {
                    require(link.decision.is_some())?;
                }
            }
            _ => return Err(StandaloneError::InvalidArchive),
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
        require(!chapter.created_at.trim().is_empty())?;
        require(!chapter.updated_at.trim().is_empty())?;
        match version {
            2 => {
                require(chapter.authorship.is_none())?;
                require(chapter.title.is_none())?;
                require(chapter.archived_at.is_none())?;
                require(chapter.edited_at.is_none())?;
                require_generated_attribution(&chapter.model, &chapter.generated_at)?;
            }
            3 => {
                let authorship = chapter
                    .authorship
                    .as_deref()
                    .and_then(ChapterAuthorship::parse)
                    .ok_or(StandaloneError::InvalidArchive)?;
                if let Some(archived_at) = &chapter.archived_at {
                    require(!archived_at.trim().is_empty())?;
                }
                if let Some(edited_at) = &chapter.edited_at {
                    require(!edited_at.trim().is_empty())?;
                }
                match (chapter.kind.as_str(), authorship) {
                    ("outline", ChapterAuthorship::Generated) => {
                        require(chapter.archived_at.is_none())?;
                        require(chapter.title.is_none())?;
                        require_generated_attribution(&chapter.model, &chapter.generated_at)?;
                        require(chapter.edited_at.is_none())?;
                    }
                    ("lesson", ChapterAuthorship::Generated) => {
                        require_lesson_title(&chapter.title)?;
                        require_generated_attribution(&chapter.model, &chapter.generated_at)?;
                        require(chapter.edited_at.is_none())?;
                    }
                    ("lesson", ChapterAuthorship::Manual) => {
                        require_lesson_title(&chapter.title)?;
                        require(chapter.model.is_none() && chapter.generated_at.is_none())?;
                        require(chapter.edited_at.is_none())?;
                    }
                    ("lesson", ChapterAuthorship::EditedGenerated | ChapterAuthorship::Edited) => {
                        require_lesson_title(&chapter.title)?;
                        require_generated_attribution(&chapter.model, &chapter.generated_at)?;
                        let edited_at = chapter.edited_at.as_deref().ok_or(StandaloneError::InvalidArchive)?;
                        require(!edited_at.trim().is_empty())?;
                    }
                    _ => return Err(StandaloneError::InvalidArchive),
                }
            }
            _ => return Err(StandaloneError::InvalidArchive),
        }
        require(chapter_identities.insert((chapter.topic_id, chapter.content.kind(), chapter.objective_key.clone())))?;
    }

    Ok(KnowledgeCounts {
        topics: vault.topics.len() as u64,
        aliases: vault.aliases.len() as u64,
        relations: vault.relations.len() as u64,
        extractions: vault.extractions.len() as u64,
        links: vault.links.len() as u64,
        chapters: vault.chapters.len() as u64,
        categories: vault.categories.as_ref().map(|categories| categories.len() as u64),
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
        require(!heading.is_empty() && text.get(heading.clone()).is_some())?;
    }
    if let Some(group) = &passage.group {
        require(!group.is_empty() && text.get(group.clone()).is_some())?;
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

fn require_generated_attribution(model: &Option<String>, generated_at: &Option<String>) -> Result<(), StandaloneError> {
    let model = model.as_deref().ok_or(StandaloneError::InvalidArchive)?;
    let generated_at = generated_at.as_deref().ok_or(StandaloneError::InvalidArchive)?;
    require(!model.trim().is_empty() && !generated_at.trim().is_empty())
}

fn require_lesson_title(title: &Option<String>) -> Result<(), StandaloneError> {
    let title = title.as_deref().ok_or(StandaloneError::InvalidArchive)?;
    require(!title.is_empty() && title == title.trim() && title.chars().count() <= 160)
}

fn builtin_seed_keys() -> HashSet<String> {
    #[derive(Deserialize)]
    struct SeedCategory {
        #[serde(default)]
        topics: Vec<SeedTopic>,
    }
    #[derive(Deserialize)]
    struct SeedTopic {
        key: String,
    }
    let categories: Vec<SeedCategory> =
        serde_json::from_str(include_str!("../services/knowledge/catalog-v1.json")).expect("shipped catalog parses");
    categories
        .into_iter()
        .flat_map(|category| category.topics)
        .map(|topic| topic.key)
        .collect()
}

fn require(condition: bool) -> Result<(), StandaloneError> {
    if condition {
        Ok(())
    } else {
        Err(StandaloneError::InvalidArchive)
    }
}

struct RawExtraction {
    id: i64,
    pipeline_id: i64,
    scan_id: i64,
    fingerprint: String,
    contract: i64,
    observations: Value,
    complete: bool,
    company: Option<String>,
    company_key: Option<String>,
    title: Option<String>,
    title_key: Option<String>,
    payload: Value,
}

struct RawLink {
    topic_id: i64,
    pipeline_id: i64,
    extraction_id: i64,
    intent: String,
    passages: Value,
    decision: Value,
    matched: Value,
}

struct RawChapter {
    id: i64,
    topic_id: i64,
    kind: String,
    objective: String,
    objective_key: String,
    content: Value,
    model: Value,
    generated_at: Value,
    created_at: Value,
    updated_at: Value,
    authorship: Value,
    title: Value,
    archived_at: Value,
    edited_at: Value,
}

pub fn export(conn: &Connection) -> Result<KnowledgeRecords, StandaloneError> {
    let categories = collect(
        conn,
        "SELECT id, name, source_label FROM knowledge_categories ORDER BY id",
        |row| {
            Ok(KnowledgeCategoryRecord {
                id: int(&row.get(0)?),
                name: text(&row.get(1)?),
                source_label: opt_text(&row.get(2)?),
            })
        },
    )?;
    let fallback_category_id: i64 = conn
        .query_row(
            "SELECT fallback_category_id FROM knowledge_catalog_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|_| StandaloneError::ExportFailed)?;
    let topics = collect(
        conn,
        "SELECT t.id, t.name, c.name, t.status, t.seed_key, t.recognize_versions, t.professional, \
                t.case_sensitive, t.require_review, t.archived_at \
         FROM knowledge_topics t \
         JOIN knowledge_categories c ON c.id = t.category_id \
         ORDER BY t.id",
        |row| {
            Ok(KnowledgeTopicRecord {
                id: int(&row.get(0)?),
                name: text(&row.get(1)?),
                category: text(&row.get(2)?),
                status: text(&row.get(3)?),
                settings: Some(KnowledgeTopicSettings {
                    seed_key: opt_text(&row.get(4)?),
                    recognize_versions: boolean(&row.get(5)?),
                    professional: boolean(&row.get(6)?),
                    case_sensitive: boolean(&row.get(7)?),
                    require_review: boolean(&row.get(8)?),
                    archived_at: opt_text(&row.get(9)?),
                }),
            })
        },
    )?;
    let topic_ids: HashSet<i64> = topics.iter().map(|topic| topic.id).collect();

    let aliases = collect(
        conn,
        "SELECT a.id, a.topic_id, a.key, a.spelling \
         FROM knowledge_topic_aliases a JOIN knowledge_topics t ON t.id = a.topic_id \
         ORDER BY a.id",
        |row| {
            Ok(KnowledgeAliasRecord {
                id: int(&row.get(0)?),
                topic_id: int(&row.get(1)?),
                key: text(&row.get(2)?),
                spelling: text(&row.get(3)?),
            })
        },
    )?;

    let relations = collect(
        conn,
        "SELECT r.parent_id, r.child_id, r.position \
         FROM knowledge_topic_relations r \
         JOIN knowledge_topics p ON p.id = r.parent_id AND p.status = 'accepted' \
         JOIN knowledge_topics c ON c.id = r.child_id AND c.status = 'accepted' \
         ORDER BY r.parent_id, r.position, r.id",
        |row| {
            Ok(KnowledgeRelationRecord {
                parent_id: int(&row.get(0)?),
                child_id: int(&row.get(1)?),
                position: int(&row.get(2)?),
            })
        },
    )?;

    let raw_extractions: Vec<RawExtraction> = collect(
        conn,
        "SELECT e.id, e.pipeline_id, e.scan_id, e.fingerprint, e.contract, e.observations, e.complete, \
                e.company, e.company_key, e.title, e.title_key, p.payload \
         FROM knowledge_extractions e \
         JOIN pipelines p ON p.id = e.pipeline_id \
         JOIN scans s ON s.id = e.scan_id AND s.pipeline_id = p.id \
         WHERE p.status = 'evaluated' \
         ORDER BY e.id",
        |row| {
            Ok(RawExtraction {
                id: int(&row.get(0)?),
                pipeline_id: int(&row.get(1)?),
                scan_id: int(&row.get(2)?),
                fingerprint: text(&row.get(3)?),
                contract: int(&row.get(4)?),
                observations: row.get(5)?,
                complete: boolean(&row.get(6)?),
                company: opt_text(&row.get(7)?),
                company_key: opt_text(&row.get(8)?),
                title: opt_text(&row.get(9)?),
                title_key: opt_text(&row.get(10)?),
                payload: row.get(11)?,
            })
        },
    )?;
    let mut extractions = Vec::new();
    let mut exported_pipelines: HashMap<i64, JobPayload> = HashMap::new();
    let mut extraction_pipelines: HashMap<i64, i64> = HashMap::new();
    for raw in raw_extractions {
        if raw.contract != EXTRACTION_CONTRACT {
            continue;
        }
        if raw.id <= 0 {
            return Err(StandaloneError::ExportFailed);
        }
        let payload: Option<serde_json::Value> = match &raw.payload {
            Value::Null => None,
            other => Some(serde_json::from_str(&text(other)).map_err(|_| StandaloneError::ExportFailed)?),
        };
        let (job, title, company) = saved_job(payload.as_ref()).map_err(|_| StandaloneError::ExportFailed)?;
        let observations: Option<Vec<Observation>> = match &raw.observations {
            Value::Null => None,
            other => serde_json::from_str::<Option<Vec<Observation>>>(&text(other))
                .map_err(|_| StandaloneError::ExportFailed)?,
        };
        let record = KnowledgeExtractionRecord {
            id: raw.id,
            pipeline_id: raw.pipeline_id,
            scan_id: raw.scan_id,
            fingerprint: raw.fingerprint,
            contract: raw.contract,
            observations,
            complete: raw.complete,
            company: raw.company,
            company_key: raw.company_key,
            title: raw.title,
            title_key: raw.title_key,
        };
        if record.fingerprint != fingerprint(&job)
            || record.title != title
            || record.title_key != normalized_key(title.as_deref())
            || record.company != company
            || record.company_key != normalized_key(company.as_deref())
            || validate_observations(&job, &record).is_err()
        {
            return Err(StandaloneError::ExportFailed);
        }
        exported_pipelines.insert(record.pipeline_id, job);
        extraction_pipelines.insert(record.id, record.pipeline_id);
        extractions.push(record);
    }

    let raw_links: Vec<RawLink> = collect(
        conn,
        "SELECT topic_id, pipeline_id, extraction_id, intent, passages, decision, matched \
         FROM knowledge_topic_pipeline ORDER BY pipeline_id, topic_id",
        |row| {
            Ok(RawLink {
                topic_id: int(&row.get(0)?),
                pipeline_id: int(&row.get(1)?),
                extraction_id: int(&row.get(2)?),
                intent: text(&row.get(3)?),
                passages: row.get(4)?,
                decision: row.get(5)?,
                matched: row.get(6)?,
            })
        },
    )?;
    let mut links = Vec::new();
    let mut seen_links = HashSet::new();
    for raw in raw_links {
        let Some(extraction_pipeline) = extraction_pipelines.get(&raw.extraction_id) else {
            continue;
        };
        if !topic_ids.contains(&raw.topic_id) {
            continue;
        }
        if *extraction_pipeline != raw.pipeline_id {
            return Err(StandaloneError::ExportFailed);
        }
        let job = exported_pipelines
            .get(&raw.pipeline_id)
            .ok_or(StandaloneError::ExportFailed)?;
        let passages: Vec<Passage> = match &raw.passages {
            Value::Null => return Err(StandaloneError::ExportFailed),
            other => serde_json::from_str(&text(other)).map_err(|_| StandaloneError::ExportFailed)?,
        };
        if passages.is_empty()
            || passages.len() > 5
            || !INTENTS.contains(&raw.intent.as_str())
            || raw.intent != aggregate_intent(&passages).as_str()
        {
            return Err(StandaloneError::ExportFailed);
        }
        let decision = opt_text(&raw.decision).filter(|value| !value.is_empty());
        if decision
            .as_ref()
            .is_some_and(|decision| !DECISIONS.contains(&decision.as_str()))
        {
            return Err(StandaloneError::ExportFailed);
        }
        for (index, passage) in passages.iter().enumerate() {
            if validate_passage(job, passage).is_err()
                || passages[..index].iter().any(|earlier| same_passage(earlier, passage))
            {
                return Err(StandaloneError::ExportFailed);
            }
        }
        if !seen_links.insert((raw.topic_id, raw.pipeline_id)) {
            return Err(StandaloneError::ExportFailed);
        }
        links.push(KnowledgeLinkRecord {
            topic_id: raw.topic_id,
            pipeline_id: raw.pipeline_id,
            extraction_id: raw.extraction_id,
            intent: raw.intent,
            passages,
            decision,
            matched: Some(boolean(&raw.matched)),
        });
    }

    let raw_chapters: Vec<RawChapter> = collect(
        conn,
        "SELECT c.id, c.topic_id, c.kind, c.objective, c.objective_key, c.content, c.model, \
                c.generated_at, c.created_at, c.updated_at, c.authorship, c.title, c.archived_at, c.edited_at \
         FROM knowledge_chapters c \
         JOIN knowledge_topics t ON t.id = c.topic_id AND t.status = 'accepted' \
         WHERE c.state = 'ready' \
         ORDER BY c.id",
        |row| {
            Ok(RawChapter {
                id: int(&row.get(0)?),
                topic_id: int(&row.get(1)?),
                kind: text(&row.get(2)?),
                objective: text(&row.get(3)?),
                objective_key: text(&row.get(4)?),
                content: row.get(5)?,
                model: row.get(6)?,
                generated_at: row.get(7)?,
                created_at: row.get(8)?,
                updated_at: row.get(9)?,
                authorship: row.get(10)?,
                title: row.get(11)?,
                archived_at: row.get(12)?,
                edited_at: row.get(13)?,
            })
        },
    )?;
    let mut chapters = Vec::new();
    for raw in raw_chapters {
        if raw.id <= 0 {
            return Err(StandaloneError::ExportFailed);
        }
        let content_raw = match &raw.content {
            Value::Null => return Err(StandaloneError::ExportFailed),
            other => text(other),
        };
        let content = handbook::parse_stored(&content_raw, &raw.kind).ok_or(StandaloneError::ExportFailed)?;
        let valid_objective = match raw.kind.as_str() {
            "outline" => raw.objective.is_empty() && raw.objective_key.is_empty(),
            "lesson" => {
                let objective = raw.objective.trim();
                raw.objective == objective
                    && !objective.is_empty()
                    && objective.chars().count() <= 160
                    && !raw.objective_key.is_empty()
                    && key(objective) == raw.objective_key
            }
            _ => false,
        };
        if !valid_objective {
            return Err(StandaloneError::ExportFailed);
        }
        let authorship = ChapterAuthorship::parse(&text(&raw.authorship)).ok_or(StandaloneError::ExportFailed)?;
        let model = opt_text(&raw.model).filter(|value| !value.trim().is_empty());
        let generated_at = opt_text(&raw.generated_at).filter(|value| !value.trim().is_empty());
        let edited_at = opt_text(&raw.edited_at).filter(|value| !value.trim().is_empty());
        match authorship {
            ChapterAuthorship::Generated => {
                if model.is_none() || generated_at.is_none() || edited_at.is_some() {
                    return Err(StandaloneError::ExportFailed);
                }
            }
            ChapterAuthorship::Manual => {
                if model.is_some() || generated_at.is_some() || edited_at.is_some() {
                    return Err(StandaloneError::ExportFailed);
                }
            }
            ChapterAuthorship::EditedGenerated | ChapterAuthorship::Edited => {
                if model.is_none() || generated_at.is_none() || edited_at.is_none() {
                    return Err(StandaloneError::ExportFailed);
                }
            }
        }
        let created_at = opt_text(&raw.created_at)
            .filter(|value| !value.trim().is_empty())
            .ok_or(StandaloneError::ExportFailed)?;
        let updated_at = opt_text(&raw.updated_at)
            .filter(|value| !value.trim().is_empty())
            .ok_or(StandaloneError::ExportFailed)?;
        chapters.push(KnowledgeChapterRecord {
            id: raw.id,
            topic_id: raw.topic_id,
            kind: raw.kind,
            objective: raw.objective,
            objective_key: raw.objective_key,
            content,
            model,
            generated_at,
            created_at,
            updated_at,
            authorship: Some(authorship.as_str().to_string()),
            title: opt_text(&raw.title),
            archived_at: opt_text(&raw.archived_at),
            edited_at,
        });
    }

    Ok(KnowledgeRecords {
        topics,
        aliases,
        relations,
        extractions,
        links,
        chapters,
        categories: Some(categories),
        fallback_category_id: Some(fallback_category_id),
    })
}

struct CatalogTopic {
    id: i64,
    name: String,
    category: String,
    status: String,
}

pub fn import(
    tx: &Transaction<'_>,
    vault: &KnowledgeRecords,
    pipelines: &HashMap<i64, i64>,
    scans: &HashMap<i64, i64>,
    version: u32,
) -> Result<(), StandaloneError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let mut topic_map: HashMap<i64, i64> = HashMap::new();
    let mut topic_status: HashMap<i64, String> = HashMap::new();

    match version {
        3 => import_managed_catalog(tx, vault, now, &mut topic_map, &mut topic_status)?,
        2 => {
            let existing_topics: Vec<CatalogTopic> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT t.id, t.name, c.name, t.status FROM knowledge_topics t \
                 JOIN knowledge_categories c ON c.id = t.category_id ORDER BY t.id",
                    )
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok(CatalogTopic {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            category: row.get(2)?,
                            status: row.get(3)?,
                        })
                    })
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|_| StandaloneError::RestoreFailed)?
            };
            let fallback_category_id: i64 = tx
                .query_row(
                    "SELECT fallback_category_id FROM knowledge_catalog_state WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .map_err(|_| StandaloneError::RestoreFailed)?;
            let categories_by_source: Vec<(i64, Option<String>)> = {
                let mut stmt = tx
                    .prepare("SELECT id, source_label FROM knowledge_categories ORDER BY id")
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|_| StandaloneError::RestoreFailed)?
            };
            let category_id = |label: &str| -> Result<i64, StandaloneError> {
                let normalized = key(label);
                if normalized.is_empty() || normalized == "other" {
                    return Ok(fallback_category_id);
                }
                Ok(categories_by_source
                    .iter()
                    .find(|(_, source_label)| source_label.as_deref().is_some_and(|source| key(source) == normalized))
                    .map_or(fallback_category_id, |(id, _)| *id))
            };
            let mut topics_by_key: HashMap<String, CatalogTopic> = existing_topics
                .into_iter()
                .map(|topic| (key(&topic.name), topic))
                .collect();
            topic_status = topics_by_key
                .values()
                .map(|topic| (topic.id, topic.status.clone()))
                .collect();

            let existing_aliases: Vec<(i64, String, i64, String)> = {
                let mut stmt = tx
                    .prepare("SELECT id, key, topic_id, spelling FROM knowledge_topic_aliases ORDER BY id")
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|_| StandaloneError::RestoreFailed)?
            };
            let mut aliases_by_key: HashMap<String, (i64, i64, String)> = existing_aliases
                .into_iter()
                .map(|(id, alias_key, topic_id, spelling)| (alias_key, (id, topic_id, spelling)))
                .collect();

            let existing_relations: Vec<(i64, i64, i64)> = {
                let mut stmt = tx
                    .prepare("SELECT parent_id, child_id, position FROM knowledge_topic_relations ORDER BY id")
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|_| StandaloneError::RestoreFailed)?
            };
            let mut relation_pairs: HashSet<(i64, i64)> = HashSet::new();
            let mut used_positions: HashMap<i64, HashSet<i64>> = HashMap::new();
            for (parent_id, child_id, position) in existing_relations {
                relation_pairs.insert((parent_id, child_id));
                used_positions.entry(parent_id).or_default().insert(position);
            }

            for topic in &vault.topics {
                let canonical = key(&topic.name);
                if canonical.is_empty() || !CATEGORIES.contains(&topic.category.as_str()) {
                    return Err(StandaloneError::InvalidArchive);
                }
                if let Some(seed) = topics_by_key.get(&canonical) {
                    if topic.name != seed.name || topic.status != "accepted" || seed.status != "accepted" {
                        return Err(StandaloneError::InvalidArchive);
                    }
                    if topic.category != seed.category {
                        tx.execute(
                            "UPDATE knowledge_topics SET category_id = ?1 WHERE id = ?2",
                            rusqlite::params![category_id(&topic.category)?, seed.id],
                        )
                        .map_err(|_| StandaloneError::RestoreFailed)?;
                    }
                    topic_map.insert(topic.id, seed.id);
                } else {
                    let (recognize_versions, professional) = legacy_rules(&topic.category);
                    tx.execute(
                "INSERT INTO knowledge_topics (name, category_id, status, recognize_versions, professional, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                rusqlite::params![
                    topic.name,
                    category_id(&topic.category)?,
                    topic.status,
                    recognize_versions,
                    professional,
                    now
                ],
            )
            .map_err(|_| StandaloneError::RestoreFailed)?;
                    let id = tx.last_insert_rowid();
                    topic_map.insert(topic.id, id);
                    topic_status.insert(id, topic.status.clone());
                    topics_by_key.insert(
                        canonical,
                        CatalogTopic {
                            id,
                            name: topic.name.clone(),
                            category: topic.category.clone(),
                            status: topic.status.clone(),
                        },
                    );
                }
            }

            for alias in &vault.aliases {
                let topic_id = *topic_map.get(&alias.topic_id).ok_or(StandaloneError::InvalidArchive)?;
                if alias.key.is_empty() || key(&alias.spelling) != alias.key {
                    return Err(StandaloneError::InvalidArchive);
                }
                if let Some((_, existing_topic, _)) = aliases_by_key.get(&alias.key) {
                    if *existing_topic != topic_id {
                        return Err(StandaloneError::InvalidArchive);
                    }
                    continue;
                }
                tx.execute(
                    "INSERT INTO knowledge_topic_aliases (key, topic_id, spelling, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
                    rusqlite::params![alias.key, topic_id, alias.spelling, now],
                )
                .map_err(|_| StandaloneError::RestoreFailed)?;
                let id = tx.last_insert_rowid();
                aliases_by_key.insert(alias.key.clone(), (id, topic_id, alias.spelling.clone()));
            }

            for relation in &vault.relations {
                if relation.position < 0 {
                    return Err(StandaloneError::InvalidArchive);
                }
                let parent = *topic_map
                    .get(&relation.parent_id)
                    .ok_or(StandaloneError::InvalidArchive)?;
                let child = *topic_map
                    .get(&relation.child_id)
                    .ok_or(StandaloneError::InvalidArchive)?;
                if topic_status.get(&parent).map(String::as_str) != Some("accepted")
                    || topic_status.get(&child).map(String::as_str) != Some("accepted")
                {
                    return Err(StandaloneError::InvalidArchive);
                }
                if relation_pairs.contains(&(parent, child)) {
                    continue;
                }
                let positions = used_positions.entry(parent).or_default();
                let mut position = relation.position;
                while positions.contains(&position) {
                    position = position.checked_add(1).ok_or(StandaloneError::InvalidArchive)?;
                }
                tx.execute(
                    "INSERT INTO knowledge_topic_relations (parent_id, child_id, position, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
                    rusqlite::params![parent, child, position, now],
                )
                .map_err(|_| StandaloneError::RestoreFailed)?;
                positions.insert(position);
                relation_pairs.insert((parent, child));
            }
            let final_topics: Vec<i64> = {
                let mut stmt = tx
                    .prepare("SELECT id FROM knowledge_topics ORDER BY id")
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                let rows = stmt
                    .query_map([], |row| row.get(0))
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|_| StandaloneError::RestoreFailed)?
            };
            let final_relations: Vec<(i64, i64)> = {
                let mut stmt = tx
                    .prepare("SELECT parent_id, child_id FROM knowledge_topic_relations ORDER BY id")
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .map_err(|_| StandaloneError::RestoreFailed)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|_| StandaloneError::RestoreFailed)?
            };
            validate_paths(final_topics.into_iter(), final_relations.into_iter())
                .map_err(|_| StandaloneError::InvalidArchive)?;
        }
        _ => return Err(StandaloneError::InvalidArchive),
    }

    let mut extraction_map: HashMap<i64, i64> = HashMap::new();
    let mut extraction_pipeline: HashMap<i64, i64> = HashMap::new();
    for extraction in &vault.extractions {
        let pipeline_id = *pipelines
            .get(&extraction.pipeline_id)
            .ok_or(StandaloneError::InvalidArchive)?;
        let scan_id = *scans.get(&extraction.scan_id).ok_or(StandaloneError::InvalidArchive)?;
        let scan_pipeline: i64 = tx
            .query_row("SELECT pipeline_id FROM scans WHERE id = ?1", [scan_id], |row| {
                row.get(0)
            })
            .map_err(|_| StandaloneError::InvalidArchive)?;
        if scan_pipeline != pipeline_id {
            return Err(StandaloneError::InvalidArchive);
        }
        let observations = extraction
            .observations
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| StandaloneError::RestoreFailed)?;
        tx.execute(
            "INSERT INTO knowledge_extractions \
             (pipeline_id, scan_id, fingerprint, contract, observations, complete, company, company_key, title, title_key, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
            rusqlite::params![
                pipeline_id,
                scan_id,
                extraction.fingerprint,
                extraction.contract,
                observations,
                extraction.complete,
                extraction.company,
                extraction.company_key,
                extraction.title,
                extraction.title_key,
                now
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        let id = tx.last_insert_rowid();
        extraction_map.insert(extraction.id, id);
        extraction_pipeline.insert(extraction.id, pipeline_id);
    }

    for link in &vault.links {
        let topic_id = *topic_map.get(&link.topic_id).ok_or(StandaloneError::InvalidArchive)?;
        let pipeline_id = *pipelines
            .get(&link.pipeline_id)
            .ok_or(StandaloneError::InvalidArchive)?;
        let extraction_id = *extraction_map
            .get(&link.extraction_id)
            .ok_or(StandaloneError::InvalidArchive)?;
        if extraction_pipeline.get(&link.extraction_id).copied() != Some(pipeline_id) {
            return Err(StandaloneError::InvalidArchive);
        }
        let passages = serde_json::to_string(&link.passages).map_err(|_| StandaloneError::RestoreFailed)?;
        let matched = link.matched.unwrap_or(true);
        tx.execute(
            "INSERT INTO knowledge_topic_pipeline \
             (topic_id, pipeline_id, extraction_id, intent, passages, decision, matched, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            rusqlite::params![
                topic_id,
                pipeline_id,
                extraction_id,
                link.intent,
                passages,
                link.decision,
                matched,
                now
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    for chapter in &vault.chapters {
        let topic_id = *topic_map
            .get(&chapter.topic_id)
            .ok_or(StandaloneError::InvalidArchive)?;
        if topic_status.get(&topic_id).map(String::as_str) != Some("accepted") {
            return Err(StandaloneError::InvalidArchive);
        }
        let content = serde_json::to_string(&chapter.content).map_err(|_| StandaloneError::RestoreFailed)?;
        let title = if version == 3 {
            chapter.title.clone()
        } else {
            (chapter.kind == "lesson").then(|| chapter.objective.clone())
        };
        let authorship = if version == 3 {
            chapter.authorship.clone().ok_or(StandaloneError::InvalidArchive)?
        } else {
            "generated".to_string()
        };
        let archived_at = if version == 3 {
            chapter.archived_at.clone()
        } else {
            None
        };
        let edited_at = if version == 3 { chapter.edited_at.clone() } else { None };
        tx.execute(
            "INSERT INTO knowledge_chapters \
             (topic_id, kind, objective, objective_key, state, attempt, started_at, content, model, generated_at, \
              title, authorship, revision, archived_at, edited_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, 'ready', 1, NULL, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                topic_id,
                chapter.kind,
                chapter.objective,
                chapter.objective_key,
                content,
                chapter.model,
                chapter
                    .generated_at
                    .as_deref()
                    .map(timestamp_value)
                    .unwrap_or(Value::Null),
                title,
                authorship,
                archived_at,
                edited_at,
                timestamp_value(&chapter.created_at),
                timestamp_value(&chapter.updated_at)
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }
    Ok(())
}

type SeededResource = (String, String, String, Value, Value);
type SeededResources = HashMap<String, Vec<SeededResource>>;

fn capture_seeded_resources(tx: &Transaction<'_>) -> Result<SeededResources, StandaloneError> {
    let mut stmt = tx
        .prepare(
            "SELECT t.seed_key, r.kind, r.title, r.url, r.created_at, r.updated_at \
             FROM knowledge_resources r JOIN knowledge_topics t ON t.id = r.topic_id \
             WHERE t.seed_key IS NOT NULL ORDER BY t.seed_key, r.id",
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Value>(4)?,
                row.get::<_, Value>(5)?,
            ))
        })
        .map_err(|_| StandaloneError::RestoreFailed)?;
    let mut resources: SeededResources = HashMap::new();
    for row in rows {
        let (seed_key, kind, title, url, created_at, updated_at) = row.map_err(|_| StandaloneError::RestoreFailed)?;
        resources
            .entry(seed_key)
            .or_default()
            .push((kind, title, url, created_at, updated_at));
    }
    Ok(resources)
}

fn import_managed_catalog(
    tx: &Transaction<'_>,
    vault: &KnowledgeRecords,
    now: i64,
    topic_map: &mut HashMap<i64, i64>,
    topic_status: &mut HashMap<i64, String>,
) -> Result<(), StandaloneError> {
    let categories = vault.categories.as_ref().ok_or(StandaloneError::InvalidArchive)?;
    let fallback_archive = vault.fallback_category_id.ok_or(StandaloneError::InvalidArchive)?;
    let seeded_resources = capture_seeded_resources(tx)?;

    // Only the staged Vault is replaced; pipelines, scans, profiles and
    // staging owner/security rows stay. Clear in foreign-key dependency order.
    for table in [
        "knowledge_chapters",
        "knowledge_topic_pipeline",
        "knowledge_extractions",
        "knowledge_resources",
        "knowledge_topic_relations",
        "knowledge_topic_aliases",
        "knowledge_catalog_state",
        "knowledge_topics",
        "knowledge_categories",
    ] {
        tx.execute(&format!("DELETE FROM {table}"), [])
            .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    let mut category_map: HashMap<i64, i64> = HashMap::new();
    let mut category_names: HashMap<String, i64> = HashMap::new();
    for category in categories {
        tx.execute(
            "INSERT INTO knowledge_categories (name, key, source_label, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params![category.name, key(&category.name), category.source_label, now],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        let id = tx.last_insert_rowid();
        category_map.insert(category.id, id);
        category_names.insert(category.name.clone(), id);
    }
    let fallback = *category_map
        .get(&fallback_archive)
        .ok_or(StandaloneError::InvalidArchive)?;
    // Catalog revision and reindex cursors are local counters, reset on restore.
    tx.execute(
        "INSERT INTO knowledge_catalog_state \
         (id, fallback_category_id, revision, run_id, after_id, through_id, run_revision) \
         VALUES (1, ?1, 1, 0, 0, NULL, NULL)",
        [fallback],
    )
    .map_err(|_| StandaloneError::RestoreFailed)?;

    for topic in &vault.topics {
        let category_id = *category_names
            .get(&topic.category)
            .ok_or(StandaloneError::InvalidArchive)?;
        let settings = topic.settings.as_ref().ok_or(StandaloneError::InvalidArchive)?;
        tx.execute(
            "INSERT INTO knowledge_topics \
             (name, category_id, status, seed_key, archived_at, recognize_versions, professional, \
              case_sensitive, require_review, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            rusqlite::params![
                topic.name,
                category_id,
                topic.status,
                settings.seed_key,
                settings.archived_at,
                settings.recognize_versions,
                settings.professional,
                settings.case_sensitive,
                settings.require_review,
                now
            ],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
        let id = tx.last_insert_rowid();
        topic_map.insert(topic.id, id);
        topic_status.insert(id, topic.status.clone());
        if let Some(seed_key) = settings.seed_key.as_deref()
            && let Some(resources) = seeded_resources.get(seed_key)
        {
            for (kind, title, url, created_at, updated_at) in resources {
                tx.execute(
                    "INSERT INTO knowledge_resources \
                     (topic_id, kind, title, url, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    rusqlite::params![id, kind, title, url, created_at, updated_at],
                )
                .map_err(|_| StandaloneError::RestoreFailed)?;
            }
        }
    }

    for alias in &vault.aliases {
        let topic_id = *topic_map.get(&alias.topic_id).ok_or(StandaloneError::InvalidArchive)?;
        if alias.key.is_empty() || key(&alias.spelling) != alias.key {
            return Err(StandaloneError::InvalidArchive);
        }
        tx.execute(
            "INSERT INTO knowledge_topic_aliases (key, topic_id, spelling, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params![alias.key, topic_id, alias.spelling, now],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    for relation in &vault.relations {
        if relation.position < 0 {
            return Err(StandaloneError::InvalidArchive);
        }
        let parent = *topic_map
            .get(&relation.parent_id)
            .ok_or(StandaloneError::InvalidArchive)?;
        let child = *topic_map
            .get(&relation.child_id)
            .ok_or(StandaloneError::InvalidArchive)?;
        if topic_status.get(&parent).map(String::as_str) != Some("accepted")
            || topic_status.get(&child).map(String::as_str) != Some("accepted")
        {
            return Err(StandaloneError::InvalidArchive);
        }
        tx.execute(
            "INSERT INTO knowledge_topic_relations (parent_id, child_id, position, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params![parent, child, relation.position, now],
        )
        .map_err(|_| StandaloneError::RestoreFailed)?;
    }

    let final_topics: Vec<i64> = {
        let mut stmt = tx
            .prepare("SELECT id FROM knowledge_topics ORDER BY id")
            .map_err(|_| StandaloneError::RestoreFailed)?;
        let rows = stmt
            .query_map([], |row| row.get(0))
            .map_err(|_| StandaloneError::RestoreFailed)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|_| StandaloneError::RestoreFailed)?
    };
    let final_relations: Vec<(i64, i64)> = {
        let mut stmt = tx
            .prepare("SELECT parent_id, child_id FROM knowledge_topic_relations ORDER BY id")
            .map_err(|_| StandaloneError::RestoreFailed)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|_| StandaloneError::RestoreFailed)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|_| StandaloneError::RestoreFailed)?
    };
    validate_paths(final_topics.into_iter(), final_relations.into_iter())
        .map_err(|_| StandaloneError::InvalidArchive)?;
    Ok(())
}

fn timestamp_value(value: &str) -> Value {
    value
        .parse::<i64>()
        .map(Value::Integer)
        .unwrap_or_else(|_| Value::Text(value.to_string()))
}
