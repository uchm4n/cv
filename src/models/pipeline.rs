use laravel::Enum;
use laravel::model::{BelongsTo, BelongsToMany, HasOne, model};
use laravel::time::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::models::{KnowledgeTopic, Scan, ScanSource, TopicEvidence};

#[model]
pub struct Pipeline {
    pub id: i64,
    pub url: String,
    pub original_url: String,
    pub source_url: Option<String>,
    pub status: PipelineStatus,
    pub payload: Option<serde_json::Value>,
    pub error: Option<String>,
    pub applied_at: Option<Timestamp>,
    pub fetched_at: Option<Timestamp>,
    pub source_id: Option<i64>,
    pub evaluated_at: Option<Timestamp>,
    pub evaluation_started_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[has_one(foreign_key = "pipeline_id")]
    pub scan: HasOne<Option<Scan>>,
    #[belongs_to]
    pub source: BelongsTo<Option<ScanSource>>,
    #[belongs_to_many(foreign_join_key = "pipeline_id", related_join_key = "topic_id")]
    pub topics: BelongsToMany<KnowledgeTopic, TopicEvidence>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Enum, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStatus {
    Fetched,
    Evaluated,
    Skipped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PageType {
    Job,
    Listing,
    NotJob,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobPayload {
    pub title: Option<String>,
    pub company: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub employment_type: Option<String>,
    pub salary: Option<String>,
    pub posted_at: Option<String>,
    pub apply_url: Option<String>,
    pub page_type: PageType,
    pub raw_text: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
