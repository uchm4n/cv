use laravel::prelude::*;

use crate::actions::knowledge_chapters;
use crate::http::handlers::admin::ensure_knowledge_access;
use crate::http::handlers::admin::requests::knowledge::SaveLesson;
use crate::models::User;

fn lesson_redirect(topic_id: i64, id: i64, status: &str) -> Redirect {
    Redirect::to(format!(
        "/admin/knowledge-vault/topics/{topic_id}?chapter={id}#handbook-chapter-heading"
    ))
    .with("status", status)
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<SaveLesson>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let topic_id = form.topic_id;
    let id = knowledge_chapters::save_lesson(None, form).await?;
    Ok(lesson_redirect(topic_id, id, "Lesson created."))
}

pub async fn update(
    Params(chapter_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<SaveLesson>,
) -> laravel::Result<Redirect> {
    ensure_knowledge_access(&user)?;
    let topic_id = form.topic_id;
    let id = knowledge_chapters::save_lesson(Some(chapter_id), form).await?;
    Ok(lesson_redirect(topic_id, id, "Lesson saved."))
}
