use laravel::db;
use laravel::model::update;
use serde_json::Value;

use crate::models::{AssistantMessage, AssistantStatus};
use crate::services::assistant::state::AssistantTurnState;

pub async fn persist_progress(
    message: &AssistantMessage,
    state: &AssistantTurnState,
) -> laravel::Result<AssistantMessage> {
    let mut message = message.clone();
    let id = message.id;
    let content = state.text.clone();
    let reasoning = (!state.reasoning.is_empty()).then(|| state.reasoning.clone());
    let activities = db::Json(state.activities.clone());
    let results = db::Json(state.results.clone());

    update!(message {
        content,
        reasoning,
        activities,
        results
    })
    .await?;

    AssistantMessage::find_or_fail(id).await
}

pub async fn finish_message(
    message: &AssistantMessage,
    state: &AssistantTurnState,
    model: &str,
) -> laravel::Result<AssistantMessage> {
    let mut message = message.clone();
    let id = message.id;
    let content = state.text.clone();
    let reasoning = (!state.reasoning.is_empty()).then(|| state.reasoning.clone());
    let activities = db::Json(state.activities.clone());
    let results = db::Json(state.results.clone());
    let model = Some(model.to_string());
    let error = None::<String>;

    update!(message {
        status: AssistantStatus::Complete,
        content,
        reasoning,
        activities,
        results,
        model,
        error,
    })
    .await?;

    AssistantMessage::find_or_fail(id).await
}

pub async fn fail_message(message: &AssistantMessage, error: &str) -> laravel::Result<AssistantMessage> {
    let mut message = message.clone();
    let id = message.id;
    let error = Some(error.to_string());

    update!(message {
        status: AssistantStatus::Failed,
        error,
    })
    .await?;

    AssistantMessage::find_or_fail(id).await
}

pub async fn abandon_turn(
    message: &AssistantMessage,
    state: &AssistantTurnState,
    error: &str,
) -> laravel::Result<AssistantMessage> {
    let _ = persist_progress(message, state).await;

    fail_message(message, error).await
}

pub fn parse_tool_output(output: &Value) -> (Value, Option<String>) {
    match output {
        Value::String(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(parsed) => {
                let error = (parsed.get("kind").and_then(Value::as_str) == Some("error"))
                    .then(|| parsed.get("message").and_then(Value::as_str).map(str::to_string))
                    .flatten();

                (parsed, error)
            }
            Err(_) => {
                let error = raw.strip_prefix("Error: ").unwrap_or(raw).to_string();

                (Value::String(raw.clone()), Some(error))
            }
        },
        other => (other.clone(), None),
    }
}
