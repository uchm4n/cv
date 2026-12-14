use laravel::Enum;
use laravel::db;
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::models::User;
use crate::support::assistant::{AssistantActivity, AssistantResult};

#[model]
pub struct AssistantMessage {
    pub id: i64,
    pub user_id: u64,
    pub role: AssistantRole,
    #[default]
    pub status: AssistantStatus,
    #[default]
    pub content: String,
    pub reasoning: Option<String>,
    #[default]
    pub activities: db::Json<Vec<AssistantActivity>>,
    #[default]
    pub results: db::Json<Vec<AssistantResult>>,
    pub model: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum AssistantRole {
    User,
    Assistant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum AssistantStatus {
    #[default]
    Streaming,
    Complete,
    Failed,
}
