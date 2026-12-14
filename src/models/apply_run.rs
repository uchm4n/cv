use laravel::Enum;
use laravel::db;
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;
use laravel::workflow::RunId;
use serde::{Deserialize, Serialize};

use crate::models::{Pipeline, User};

#[model]
pub struct ApplyRun {
    pub id: i64,
    pub user_id: u64,
    pub pipeline_id: i64,
    pub workflow_run_id: Option<RunId>,
    #[default]
    pub status: ApplyRunStatus,
    pub phase: i64,
    pub current_url: Option<String>,
    pub target_id: Option<String>,
    #[default]
    pub application_started: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    pub steps: db::Json<Vec<ApplyRunStep>>,
    pub finished_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,
    #[belongs_to]
    pub pipeline: BelongsTo<Pipeline>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum ApplyRunStatus {
    #[default]
    Queued,
    Running,
    NeedsHuman,
    Ready,
    Failed,
    Cancelled,
}

impl ApplyRunStatus {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::NeedsHuman)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyRunStep {
    pub step: String,
    pub at: i64,
    pub url: Option<String>,
}
