use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{AssistantMessage, AssistantRole, AssistantStatus};
use crate::support::pipelines::PipelineCard;
use crate::support::scan_runs::ScanRunCard;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssistantActivity {
    pub tool: String,
    pub input: Value,
    pub output: Option<Value>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssistantResult {
    Pipelines { items: Vec<PipelineCard> },
    Pipeline { item: PipelineCard },
    ScanRun { run: ScanRunCard },
    TailoredCv { cv_id: u64, label: String, active: bool },
    Error { message: String },
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum AssistantFrame {
    ReasoningDelta {
        message_id: i64,
        delta: String,
    },
    TextDelta {
        message_id: i64,
        delta: String,
    },
    ToolStart {
        message_id: i64,
        tool: String,
        input: Value,
    },
    ToolEnd {
        message_id: i64,
        tool: String,
        output: Value,
        error: Option<String>,
    },
    Result {
        message_id: i64,
        result: AssistantResult,
    },
    Done {
        message_id: i64,
    },
    Failed {
        message_id: i64,
        error: String,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct AssistantMessageView {
    pub id: i64,
    pub role: AssistantRole,
    pub status: AssistantStatus,
    pub content: String,
    pub reasoning: Option<String>,
    pub activities: Vec<AssistantActivity>,
    pub results: Vec<AssistantResult>,
    pub error: Option<String>,
    pub created_at: Timestamp,
}

impl From<&AssistantMessage> for AssistantMessageView {
    fn from(message: &AssistantMessage) -> Self {
        Self {
            id: message.id,
            role: message.role,
            status: message.status,
            content: message.content.clone(),
            reasoning: message.reasoning.clone(),
            activities: message.activities.0.clone(),
            results: message.results.0.clone(),
            error: message.error.clone(),
            created_at: message.created_at,
        }
    }
}
