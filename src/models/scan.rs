use laravel::Enum;
use laravel::db;
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::models::{Cv, Pipeline};

#[model]
pub struct Scan {
    pub id: i64,
    pub pipeline_id: i64,
    pub cv_id: u64,
    pub score: f64,
    pub decision: Decision,
    pub archetype: String,
    pub confidence: Confidence,
    pub summary: String,
    pub evaluation: db::Json<Evaluation>,
    pub model: String,
    pub evaluated_at: Timestamp,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[belongs_to]
    pub pipeline: BelongsTo<Pipeline>,
    #[belongs_to]
    pub cv: BelongsTo<Cv>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Enum, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Apply,
    Consider,
    ResearchFirst,
    Skip,
}

impl Decision {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Consider => "consider",
            Self::ResearchFirst => "research first",
            Self::Skip => "skip",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Enum, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Supported,
    Partial,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Importance {
    Critical,
    High,
    Meaningful,
    Preferred,
    LowSignal,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    Strong,
    Partial,
    Missing,
    Na,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DimensionEvaluation {
    pub name: String,
    pub score: Option<f32>,
    pub reason: String,
    pub evidence: Evidence,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RequirementMatch {
    pub requirement: String,
    pub importance: Importance,
    #[serde(rename = "match")]
    pub matched: Match,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Evaluation {
    pub score: f64,
    pub decision: Decision,
    pub archetype: String,
    pub confidence: Confidence,
    pub summary: String,
    pub dimensions: Vec<DimensionEvaluation>,
    pub strengths: Vec<String>,
    pub gaps: Vec<String>,
    pub red_flags: Vec<String>,
    pub requirements: Vec<RequirementMatch>,
    pub next_action: String,
}
