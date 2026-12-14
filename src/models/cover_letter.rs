use laravel::db;
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::models::{Cv, Pipeline};

#[model]
pub struct CoverLetter {
    pub id: u64,
    pub pipeline_id: i64,
    pub cv_id: u64,
    pub full_name: String,
    pub role: String,
    pub location: String,
    pub linkedin_url: String,
    pub github_url: String,
    pub content: db::Json<CoverLetterContent>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[belongs_to]
    pub pipeline: BelongsTo<Pipeline>,
    #[belongs_to]
    pub cv: BelongsTo<Cv>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CoverLetterContent {
    pub greeting: String,
    pub opening: String,
    pub highlights: Vec<String>,
    pub body: Vec<String>,
    pub closing: String,
}
