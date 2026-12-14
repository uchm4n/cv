use laravel::Enum;
use laravel::db;
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::models::{Cv, User};

#[model]
pub struct ScanRun {
    pub id: i64,
    pub user_id: u64,
    pub cv_id: u64,
    #[default]
    pub status: ScanRunStatus,
    pub input: db::Json<Vec<String>>,
    #[default]
    pub force: bool,
    #[default]
    pub max_jobs: i64,
    #[default]
    pub evaluated: i64,
    #[default]
    pub skipped: i64,
    #[default]
    pub failed: i64,
    #[default]
    pub duplicates: i64,
    pub error: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,
    #[belongs_to]
    pub cv: BelongsTo<Cv>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum ScanRunStatus {
    #[default]
    Queued,
    Running,
    Completed,
    Failed,
}
