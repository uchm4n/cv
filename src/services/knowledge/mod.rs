use std::collections::HashMap;
use std::hash::Hash;

use laravel::db;
use unicode_normalization::UnicodeNormalization;

use crate::models::{JobPayload, KnowledgeCategory, KnowledgeTopic, KnowledgeTopicAlias, KnowledgeTopicRelation};

mod context;
pub mod extraction;
pub mod handbook;
pub mod observations;
mod tokens;
pub(crate) use context::default_category;
pub use context::{
    CATEGORIES, aggregate_intent, classify, classify_anchors, push_passage, same_passage, select_passages,
};
pub use extraction::{EXTRACTION_CONTRACT, Prepared, fingerprint, prepare};
pub use observations::ground;
pub(crate) use tokens::tokenizable_spelling;
pub use tokens::{Field, Mention};

pub fn enabled() -> laravel::Result<bool> {
    Ok(db::default_connection()?.driver() == db::Driver::Sqlite)
}

pub fn key(text: &str) -> String {
    text.nfc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .nfc()
        .collect()
}

/// The matching rules every legacy category label implied before the
/// managed catalog: technical categories recognized versions, and
/// Professional skills carried an implicit responsibility rule. Frozen in
/// the migration and reused for v2 import and newly discovered subjects.
pub(crate) fn legacy_rules(category: &str) -> (bool, bool) {
    let recognize_versions = matches!(
        category,
        "Languages" | "Frameworks and runtimes" | "Databases" | "Infrastructure"
    );
    let professional = category == "Professional skills";
    (recognize_versions, professional)
}

#[derive(Default)]
pub struct Catalog {
    topics: HashMap<i64, KnowledgeTopic>,
    aliases: HashMap<String, i64>,
    index: tokens::Index,
    categories: HashMap<i64, KnowledgeCategory>,
    fallback_category_id: Option<i64>,
    revision: i64,
}

impl Catalog {
    pub async fn load() -> laravel::Result<Self> {
        if !enabled()? {
            return Ok(Self::default());
        }
        let categories = KnowledgeCategory::all().await?;
        let revision = db::table("knowledge_catalog_state")
            .value("revision")
            .await?
            .unwrap_or_default();
        let fallback_category_id = db::table("knowledge_catalog_state")
            .value("fallback_category_id")
            .await?;
        let topics = KnowledgeTopic::all().await?;
        let relations = KnowledgeTopicRelation::all().await?;
        validate_paths(
            topics.iter().map(|topic| topic.id),
            relations.iter().map(|edge| (edge.parent_id, edge.child_id)),
        )?;
        let topics = topics.into_iter().map(|topic| (topic.id, topic)).collect();
        let alias_rows = KnowledgeTopicAlias::all().await?;
        let index = tokens::build_index(&alias_rows, &topics);
        let aliases = alias_rows
            .into_iter()
            .map(|alias| (alias.key, alias.topic_id))
            .collect();
        let categories = categories.into_iter().map(|category| (category.id, category)).collect();
        Ok(Self {
            topics,
            aliases,
            index,
            categories,
            fallback_category_id,
            revision,
        })
    }

    pub fn lookup(&self, spelling: &str) -> Option<&KnowledgeTopic> {
        self.topics.get(self.aliases.get(&key(spelling))?)
    }

    pub fn mentions(&self, job: &JobPayload) -> Vec<Mention> {
        tokens::mentions(self, job)
    }

    pub fn category_name(&self, id: i64) -> Option<&str> {
        self.categories.get(&id).map(|category| category.name.as_str())
    }

    pub fn source_category_id(&self, label: &str) -> i64 {
        let normalized = key(label);
        let fallback = self.fallback_category_id.unwrap_or_default();
        if normalized.is_empty() || normalized == "other" {
            return fallback;
        }
        self.categories
            .values()
            .find(|category| {
                category
                    .source_label
                    .as_deref()
                    .is_some_and(|source| key(source) == normalized)
            })
            .map_or(fallback, |category| category.id)
    }

    pub fn revision(&self) -> i64 {
        self.revision
    }
}

pub(crate) fn validate_paths<T: Copy + Eq + Hash>(
    topics: impl Iterator<Item = T>,
    edges: impl Iterator<Item = (T, T)>,
) -> laravel::Result<()> {
    let missing = || laravel::Error::new(500, std::io::Error::other("Unknown topic in knowledge path"));
    let mut nodes: HashMap<_, _> = topics.map(|id| (id, (0usize, Vec::new()))).collect();
    for (parent, child) in edges {
        nodes.get_mut(&parent).ok_or_else(missing)?.1.push(child);
        nodes.get_mut(&child).ok_or_else(missing)?.0 += 1;
    }

    // A shared child becomes a root only after all its parents have been removed.
    let mut roots: Vec<_> = nodes
        .iter()
        .filter_map(|(&id, (count, _))| (*count == 0).then_some(id))
        .collect();
    while let Some(root) = roots.pop() {
        let (_, children) = nodes.remove(&root).unwrap();
        for child in children {
            let (count, _) = nodes.get_mut(&child).unwrap();
            *count -= 1;
            if *count == 0 {
                roots.push(child);
            }
        }
    }
    if !nodes.is_empty() {
        return Err(laravel::Error::new(
            500,
            std::io::Error::other("Cycle in knowledge paths"),
        ));
    }
    Ok(())
}
