use laravel::db;
use laravel::model::create;
use laravel::prelude::*;

use crate::actions::assistant::{self, recover_stale};
use crate::http::handlers::admin::requests::assistant::{AssistantHistoryQuery, SendAssistantMessage};
use crate::jobs::RunAssistantTurn;
use crate::models::{AssistantMessage, AssistantRole, AssistantStatus, User};
use crate::services::assistant::turn::fail_message;
use crate::support::assistant::AssistantMessageView;

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<AssistantHistoryQuery>,
) -> laravel::Result<Json<assistant::AssistantHistory>> {
    if query.from >= query.to {
        return Err(laravel::abort(400));
    }

    Ok(Json(
        assistant::history(user.id, query.from, query.to, query.before).await?,
    ))
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<SendAssistantMessage>,
) -> laravel::Result<Json<serde_json::Value>> {
    recover_stale(user.id).await?;

    let started = db::transaction(async |_| {
        let _user_id: Option<u64> = db::table("users")
            .filter(db::col("id").eq(user.id))
            .lock_for_update()
            .value("id")
            .await?;

        let streaming = AssistantMessage::query()
            .filter(AssistantMessage::user_id.eq(user.id))
            .filter(AssistantMessage::status.eq(AssistantStatus::Streaming))
            .exists()
            .await?;

        if streaming {
            return Ok(None);
        }

        let user_message = create!(AssistantMessage {
            user_id: user.id,
            role: AssistantRole::User,
            status: AssistantStatus::Complete,
            content: form.message,
            activities: db::Json(Vec::new()),
            results: db::Json(Vec::new()),
        })
        .await?;
        let assistant = create!(AssistantMessage {
            user_id: user.id,
            role: AssistantRole::Assistant,
            activities: db::Json(Vec::new()),
            results: db::Json(Vec::new()),
        })
        .await?;

        Ok(Some((user_message, assistant)))
    })
    .await?;

    let Some((user_message, assistant)) = started else {
        return Err(laravel::abort(409));
    };

    if let Err(error) = (RunAssistantTurn {
        message_id: assistant.id,
        ai_revision: crate::services::job_scan::ai::current_ai_pin(),
    })
    .dispatch()
    .await
    {
        let _ = fail_message(&assistant, &error.to_string()).await;

        return Err(error);
    }

    Ok(Json(serde_json::json!({
        "user_message": AssistantMessageView::from(&user_message),
        "assistant_message": AssistantMessageView::from(&assistant),
    })))
}
