use laravel::time::{Dates, Timestamp, ToSpan};
use serde::Serialize;

use crate::models::{AssistantMessage, AssistantStatus};
use crate::services::assistant::turn::fail_message;
use crate::services::realtime::broadcast_assistant;
use crate::support::assistant::{AssistantFrame, AssistantMessageView};

pub const HISTORY_PAGE_SIZE: usize = 30;

#[derive(Debug, Serialize)]
pub struct AssistantHistory {
    pub messages: Vec<AssistantMessageView>,
    pub has_more: bool,
}

pub async fn history(
    user_id: u64,
    from: Timestamp,
    to: Timestamp,
    before: Option<i64>,
) -> laravel::Result<AssistantHistory> {
    let mut messages = AssistantMessage::query()
        .filter(AssistantMessage::user_id.eq(user_id))
        .filter(AssistantMessage::created_at.ge(from) & AssistantMessage::created_at.lt(to))
        .when_some(before, |query, before| query.filter(AssistantMessage::id.lt(before)))
        .order_by(AssistantMessage::id.desc())
        .limit((HISTORY_PAGE_SIZE + 1) as u64)
        .get()
        .await?;

    let has_more = messages.len() > HISTORY_PAGE_SIZE;
    messages.truncate(HISTORY_PAGE_SIZE);
    let messages = messages.iter().rev().map(AssistantMessageView::from).collect();

    Ok(AssistantHistory { messages, has_more })
}

pub async fn recover_stale(user_id: u64) -> laravel::Result<()> {
    let cutoff = laravel::now().minus(15.minutes()).timestamp();
    let stale = AssistantMessage::query()
        .filter(AssistantMessage::user_id.eq(user_id))
        .filter(AssistantMessage::status.eq(AssistantStatus::Streaming))
        .filter(AssistantMessage::updated_at.lt(cutoff))
        .get()
        .await?;

    for message in stale {
        let error = "Assistant turn was stale and has been marked failed.";
        let failed = fail_message(&message, error).await?;
        broadcast_assistant(
            message.user_id,
            AssistantFrame::Failed {
                message_id: failed.id,
                error: error.into(),
            },
        )
        .await;
    }

    Ok(())
}
