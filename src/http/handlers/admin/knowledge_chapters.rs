use laravel::http::{Json, StatusCode};
use laravel::prelude::*;
use laravel::validation::{InvalidInput, Sometimes};

use crate::actions::knowledge_chapters::{self, ChapterResult};
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::StoreKnowledgeChapter;
use crate::models::User;

pub async fn store(
    Params(topic_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<StoreKnowledgeChapter>,
) -> laravel::Result<Response> {
    ensure_knowledge_access(&user)?;

    let objective = match form.kind.as_str() {
        "outline" => {
            if !form.objective.is_missing() {
                return Err(field_error("objective", "Outline requests do not take an objective."));
            }
            None
        }
        "lesson" => match form.objective {
            Sometimes::Present(value) => match knowledge_chapters::normalize_objective(value.as_deref()) {
                Ok(Some(objective)) => Some(objective),
                Ok(None) => return Err(field_error("objective", "Enter a learning objective.")),
                Err(message) => return Err(field_error("objective", message)),
            },
            Sometimes::Missing => return Err(field_error("objective", "Enter a learning objective.")),
        },
        _ => return Err(field_error("kind", "Choose outline or lesson.")),
    };

    let (status, body) = match knowledge_chapters::request(topic_id, objective.as_deref()).await? {
        ChapterResult::Ready(id) => (StatusCode::OK, serde_json::json!({ "id": id })),
        ChapterResult::Archived(id) => (
            StatusCode::CONFLICT,
            serde_json::json!({
                "archived": true,
                "message": "This objective is archived. Restore it from Archive before generating it again.",
                "restore_url": format!(
                    "/admin/knowledge-vault/settings?section=archive&chapter_id={id}#chapter-{id}"
                ),
            }),
        ),
        ChapterResult::Busy => (
            StatusCode::CONFLICT,
            serde_json::json!({ "message": "This chapter is already being generated. Refresh and try again." }),
        ),
        ChapterResult::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "message": "AI generation is unavailable. Configure an AI provider and try again." }),
        ),
        ChapterResult::Failed => (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({ "message": "The chapter could not be generated. Try again." }),
        ),
    };

    Ok(Json(body).into_response().with_status(status))
}

fn field_error(field: &str, message: &str) -> laravel::Error {
    let mut errors = InvalidInput::new();
    errors.add(field, message);
    errors.into()
}
