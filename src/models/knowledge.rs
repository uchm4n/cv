use std::ops::Range;

use laravel::Enum;
use laravel::db;
use laravel::model::{BelongsTo, BelongsToMany, join_row, model};
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::models::{Pipeline, Scan};
use crate::services::knowledge::Field;
use crate::services::knowledge::handbook::{self, Content};

#[model]
pub struct KnowledgeTopic {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub status: TopicStatus,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to_many(foreign_join_key = "topic_id", related_join_key = "pipeline_id")]
    pub pipelines: BelongsToMany<Pipeline, TopicEvidence>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum TopicStatus {
    Accepted,
    Pending,
    Dismissed,
}

#[model(table = "knowledge_topic_aliases")]
pub struct KnowledgeTopicAlias {
    pub id: i64,
    pub key: String,
    pub topic_id: i64,
    pub spelling: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[model]
pub struct KnowledgeTopicRelation {
    pub id: i64,
    pub parent_id: i64,
    pub child_id: i64,
    pub position: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[model]
pub struct KnowledgeResource {
    pub id: i64,
    pub topic_id: i64,
    pub kind: String,
    pub title: String,
    pub url: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[model]
pub struct KnowledgeChapter {
    pub id: i64,
    pub topic_id: i64,
    pub kind: ChapterKind,
    pub objective: String,
    pub objective_key: String,
    pub state: ChapterState,
    pub attempt: i64,
    pub started_at: Option<Timestamp>,
    pub content: Option<db::Json<Content>>,
    pub model: Option<String>,
    pub generated_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub topic: BelongsTo<KnowledgeTopic>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum ChapterKind {
    Outline,
    Lesson,
}

impl ChapterKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outline => "outline",
            Self::Lesson => "lesson",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "outline" => Some(Self::Outline),
            "lesson" => Some(Self::Lesson),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum ChapterState {
    Pending,
    Ready,
    Failed,
}

impl ChapterState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "ready" => Some(Self::Ready),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

impl KnowledgeChapter {
    pub fn parsed_content(&self) -> Option<Content> {
        let content = self.content.as_ref()?.0.clone();
        let matches_kind = matches!(
            (&self.kind, &content),
            (ChapterKind::Outline, Content::Outline(_)) | (ChapterKind::Lesson, Content::Lesson(_))
        );
        (matches_kind && handbook::validate(&content).is_ok()).then_some(content)
    }
}

#[model]
pub struct KnowledgeExtraction {
    pub id: i64,
    pub pipeline_id: i64,
    pub scan_id: i64,
    pub fingerprint: String,
    pub contract: i64,
    pub observations: Option<serde_json::Value>,
    pub complete: bool,
    pub company: Option<String>,
    pub company_key: Option<String>,
    pub title: Option<String>,
    pub title_key: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub pipeline: BelongsTo<Pipeline>,
    #[belongs_to]
    pub scan: BelongsTo<Scan>,
}

#[join_row(table = "knowledge_topic_pipeline")]
pub struct TopicEvidence {
    pub extraction_id: i64,
    pub intent: String,
    pub passages: db::Json<Vec<serde_json::Value>>,
    pub decision: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Required,
    Alternative,
    Preferred,
    Responsibility,
    Review,
    Mention,
    Excluded,
}

impl Intent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Alternative => "alternative",
            Self::Preferred => "preferred",
            Self::Responsibility => "responsibility",
            Self::Review => "review",
            Self::Mention => "mention",
            Self::Excluded => "excluded",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub term: String,
    pub category: String,
    pub intent: Intent,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passage {
    pub field: Field,
    pub excerpt: String,
    pub span: Range<usize>,
    pub intent: Intent,
    pub heading: Option<Range<usize>>,
    pub version: Option<String>,
    pub group: Option<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub term: String,
    pub category: String,
    pub intent: Intent,
    pub passages: Vec<Passage>,
}
