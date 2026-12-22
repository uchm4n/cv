use std::collections::HashSet;

use laravel::db::{self, values};
use laravel::time::{Dates, Timestamp, ToSpan};
use laravel::validation::{InvalidInput, Sometimes};

use crate::config::services::Ai as AiConfig;
use crate::http::handlers::admin::requests::knowledge::SaveLesson;
use crate::models::{ChapterKind, ChapterState};
use crate::services::ai::{AiClient, AiError};
use crate::services::knowledge::handbook::{self, Content, Lesson};
use crate::services::knowledge::key;

pub const CLAIM_EXPIRY_SECONDS: i64 = 240;
pub const MAX_OBJECTIVE_CHARS: usize = 160;
const MAX_TITLES: usize = 12;

fn field_error(field: &str, message: &str) -> laravel::Error {
    InvalidInput::new().with(field, message).into()
}

fn is_unique_violation(error: &laravel::Error) -> bool {
    let message = error.to_string().to_lowercase();
    message.contains("unique constraint") || message.contains("unique violation") || message.contains("duplicate key")
}

fn normalize_title(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a title.");
    }
    if trimmed.chars().count() > MAX_OBJECTIVE_CHARS {
        return Err("Titles must be at most 160 characters.");
    }
    Ok(trimmed.to_string())
}

fn validate_lesson(lesson: &Lesson) -> laravel::Result<()> {
    match handbook::validate(&Content::Lesson(lesson.clone())) {
        Ok(()) => Ok(()),
        Err(error) => {
            let message = match error {
                AiError::InvalidResponse(message) => message,
                other => other.to_string(),
            };
            Err(field_error(&lesson_error_field(&message), &message))
        }
    }
}

fn lesson_error_field(message: &str) -> String {
    if let Some(rest) = message.strip_prefix("lesson examples[")
        && let Some((index, tail)) = rest.split_once("].")
    {
        let property = tail.split_whitespace().next().unwrap_or_default();
        if matches!(property, "explanation" | "code") {
            return format!("vault_lesson.examples.{index}.{property}");
        }
    }
    if message.contains("examples") && message.contains("between") {
        return "vault_lesson.examples".to_string();
    }
    for field in ["explanation", "exercise", "solution"] {
        let prefix = format!("lesson {field} ");
        if message.starts_with(&prefix) {
            return format!("vault_lesson.{field}");
        }
    }
    "vault_lesson".to_string()
}

#[derive(db::FromRow)]
struct LessonRow {
    id: i64,
    topic_id: i64,
    kind: String,
    objective: String,
    objective_key: String,
    state: String,
    attempt: i64,
    started_at: Option<Timestamp>,
    content: Option<String>,
    title: Option<String>,
    edited_at: Option<Timestamp>,
    archived_at: Option<Timestamp>,
    authorship: String,
    revision: i64,
}

const LESSON_ROW_COLUMNS: [&str; 14] = [
    "id",
    "topic_id",
    "kind",
    "objective",
    "objective_key",
    "state",
    "attempt",
    "started_at",
    "content",
    "title",
    "edited_at",
    "archived_at",
    "authorship",
    "revision",
];

#[derive(db::FromRow)]
struct LessonTopicRow {
    status: String,
    archived_at: Option<Timestamp>,
}

enum ExistingLesson {
    Archived,
    Ready,
    Busy,
    Reclaimable,
    Invalid,
}

fn classify_existing(row: &LessonRow, cutoff: Timestamp) -> ExistingLesson {
    if row.archived_at.is_some() {
        return ExistingLesson::Archived;
    }
    match ChapterState::parse(&row.state) {
        Some(ChapterState::Ready) => ExistingLesson::Ready,
        Some(ChapterState::Pending) if row.started_at.is_some_and(|started| started > cutoff) => ExistingLesson::Busy,
        Some(ChapterState::Pending) | Some(ChapterState::Failed) => ExistingLesson::Reclaimable,
        None => ExistingLesson::Invalid,
    }
}

pub async fn save_lesson(id: Option<i64>, input: SaveLesson) -> laravel::Result<i64> {
    if !crate::services::knowledge::enabled()? {
        return Err(laravel::abort(404));
    }
    let SaveLesson {
        topic_id,
        title: raw_title,
        objective: raw_objective,
        revision,
        vault_lesson,
    } = input;
    let title = normalize_title(&raw_title).map_err(|message| field_error("title", message))?;
    let lesson: Lesson = vault_lesson.into();
    validate_lesson(&lesson)?;
    let supplied_objective = match &raw_objective {
        Sometimes::Present(Some(value)) => Some(
            normalize_objective(Some(value.as_str()))
                .map_err(|message| field_error("objective", message))?
                .expect("present objective"),
        ),
        Sometimes::Missing | Sometimes::Present(None) => None,
    };

    match id {
        None => {
            let objective = supplied_objective.unwrap_or_else(|| title.clone());
            let objective_key = key(&objective);
            db::transaction_with_attempts(5, async move |_| {
                let Some(topic) = db::table("knowledge_topics")
                    .select(["status", "archived_at"])
                    .filter(db::col("id").eq(topic_id))
                    .first::<LessonTopicRow>()
                    .await?
                else {
                    return Err(laravel::abort(404));
                };
                if topic.status != "accepted" || topic.archived_at.is_some() {
                    return Err(laravel::abort(404));
                }
                let now = laravel::now();
                let now_ts = now.timestamp();
                let cutoff = now.minus(CLAIM_EXPIRY_SECONDS.seconds()).timestamp();
                for _ in 0..3 {
                    if let Some(row) = db::table("knowledge_chapters")
                        .select(LESSON_ROW_COLUMNS)
                        .filter(db::col("topic_id").eq(topic_id))
                        .filter(db::col("kind").eq("lesson"))
                        .filter(db::col("objective_key").eq(&objective_key))
                        .first::<LessonRow>()
                        .await?
                    {
                        match classify_existing(&row, cutoff) {
                            ExistingLesson::Archived => {
                                return Err(field_error(
                                    "objective",
                                    "This objective is archived. Restore it from Archive before writing it again.",
                                ));
                            }
                            ExistingLesson::Ready => {
                                return Err(field_error(
                                    "objective",
                                    "A lesson for this objective already exists on this subject.",
                                ));
                            }
                            ExistingLesson::Busy => {
                                return Err(field_error(
                                    "objective",
                                    "This objective is being generated. Wait for it to finish and try again.",
                                ));
                            }
                            ExistingLesson::Invalid => {
                                return Err(field_error("objective", "This lesson changed. Refresh and try again."));
                            }
                            ExistingLesson::Reclaimable => {
                                let mut update = db::table("knowledge_chapters")
                                    .filter(db::col("id").eq(row.id))
                                    .filter(db::col("state").eq(&row.state))
                                    .filter(db::col("attempt").eq(row.attempt))
                                    .filter(db::col("revision").eq(row.revision))
                                    .filter(db::col("archived_at").is_null());
                                if row.state == "pending" {
                                    update = update.filter(db::any([
                                        db::col("started_at").is_null(),
                                        db::col("started_at").le(cutoff),
                                    ]));
                                }
                                let updated = update
                                    .update(values! {
                                        objective: &objective,
                                        objective_key: &objective_key,
                                        state: "ready",
                                        attempt: row.attempt + 1,
                                        started_at: None::<Timestamp>,
                                        content: Some(db::Json(Content::Lesson(lesson.clone()))),
                                        model: None::<String>,
                                        generated_at: None::<Timestamp>,
                                        title: Some(&title),
                                        edited_at: None::<Timestamp>,
                                        authorship: "manual",
                                        revision: row.revision + 1,
                                        updated_at: now_ts,
                                    })
                                    .await?;
                                if updated == 1 {
                                    return Ok(row.id);
                                }
                                return Err(field_error("objective", "This lesson changed. Refresh and try again."));
                            }
                        }
                    }
                    let inserted = db::table("knowledge_chapters")
                        .insert_or_ignore(values! {
                            topic_id: topic_id,
                            kind: "lesson",
                            objective: &objective,
                            objective_key: &objective_key,
                            state: "ready",
                            attempt: 1,
                            started_at: None::<Timestamp>,
                            content: Some(db::Json(Content::Lesson(lesson.clone()))),
                            model: None::<String>,
                            generated_at: None::<Timestamp>,
                            title: Some(&title),
                            edited_at: None::<Timestamp>,
                            archived_at: None::<Timestamp>,
                            authorship: "manual",
                            revision: 1,
                            created_at: now_ts,
                            updated_at: now_ts,
                        })
                        .await?;
                    if inserted == 1 {
                        let Some(id) = db::table("knowledge_chapters")
                            .filter(db::col("topic_id").eq(topic_id))
                            .filter(db::col("kind").eq("lesson"))
                            .filter(db::col("objective_key").eq(&objective_key))
                            .value("id")
                            .await?
                        else {
                            return Err(field_error("objective", "This lesson changed. Refresh and try again."));
                        };
                        return Ok(id);
                    }
                }
                Err(field_error("objective", "This lesson changed. Refresh and try again."))
            })
            .await
        }
        Some(chapter_id) => {
            let revision = revision.ok_or_else(|| field_error("revision", "Refresh and try again."))?;
            let requested_objective = supplied_objective;
            db::transaction_with_attempts(3, async move |_| {
                let Some(source) = db::table("knowledge_chapters")
                    .select(LESSON_ROW_COLUMNS)
                    .filter(db::col("id").eq(chapter_id))
                    .first::<LessonRow>()
                    .await?
                else {
                    return Err(laravel::abort(404));
                };
                if source.kind != "lesson" {
                    return Err(field_error("revision", "Only ready lessons can be edited."));
                }
                if source.archived_at.is_some() {
                    return Err(field_error(
                        "revision",
                        "This lesson is archived. Restore it before editing.",
                    ));
                }
                if source.state != "ready" {
                    return Err(field_error("revision", "Only ready lessons can be edited."));
                }
                let Some(topic) = db::table("knowledge_topics")
                    .select(["status", "archived_at"])
                    .filter(db::col("id").eq(source.topic_id))
                    .first::<LessonTopicRow>()
                    .await?
                else {
                    return Err(field_error("revision", "Restore the parent subject first."));
                };
                if topic.status != "accepted" || topic.archived_at.is_some() {
                    return Err(field_error("revision", "Restore the parent subject first."));
                }
                if source.revision != revision {
                    return Err(field_error(
                        "revision",
                        "The lesson changed. Refresh and try again.",
                    ));
                }
                if let Some(requested) = &requested_objective
                    && requested != &source.objective
                {
                    return Err(field_error(
                        "objective",
                        "The learning objective cannot change. Rename the title or move the lesson instead.",
                    ));
                }
                let Some(destination) = db::table("knowledge_topics")
                    .select(["status", "archived_at"])
                    .filter(db::col("id").eq(topic_id))
                    .first::<LessonTopicRow>()
                    .await?
                else {
                    return Err(laravel::abort(404));
                };
                if destination.status != "accepted" || destination.archived_at.is_some() {
                    return Err(laravel::abort(404));
                }
                let now = laravel::now();
                let now_ts = now.timestamp();
                let cutoff = now.minus(CLAIM_EXPIRY_SECONDS.seconds()).timestamp();
                if topic_id != source.topic_id
                    && let Some(existing) = db::table("knowledge_chapters")
                        .select(LESSON_ROW_COLUMNS)
                        .filter(db::col("topic_id").eq(topic_id))
                        .filter(db::col("kind").eq("lesson"))
                        .filter(db::col("objective_key").eq(&source.objective_key))
                        .first::<LessonRow>()
                        .await?
                {
                    match classify_existing(&existing, cutoff) {
                        ExistingLesson::Archived => {
                            return Err(field_error(
                                "objective",
                                "This objective is archived on the destination subject. Restore it from Archive before moving it.",
                            ));
                        }
                        ExistingLesson::Ready => {
                            return Err(field_error(
                                "objective",
                                "A lesson for this objective already exists on the destination subject.",
                            ));
                        }
                        ExistingLesson::Busy => {
                            return Err(field_error(
                                "objective",
                                "This objective is being generated on the destination subject. Wait for it to finish and try again.",
                            ));
                        }
                        ExistingLesson::Invalid => {
                            return Err(field_error(
                                "objective",
                                "This destination lesson changed. Refresh and try again.",
                            ));
                        }
                        ExistingLesson::Reclaimable => {
                            let mut delete = db::table("knowledge_chapters")
                                .filter(db::col("id").eq(existing.id))
                                .filter(db::col("topic_id").eq(topic_id))
                                .filter(db::col("kind").eq("lesson"))
                                .filter(db::col("objective_key").eq(&source.objective_key))
                                .filter(db::col("state").eq(&existing.state))
                                .filter(db::col("attempt").eq(existing.attempt))
                                .filter(db::col("revision").eq(existing.revision))
                                .filter(db::col("archived_at").is_null());
                            if existing.state == "pending" {
                                delete = delete.filter(db::any([
                                    db::col("started_at").is_null(),
                                    db::col("started_at").le(cutoff),
                                ]));
                            }
                            let deleted = delete.delete().await?;
                            if deleted != 1 {
                                return Err(field_error(
                                    "objective",
                                    "This destination lesson changed. Refresh and try again.",
                                ));
                            }
                        }
                    }
                }
                let new_content = Content::Lesson(lesson.clone());
                let current_content = source
                    .content
                    .as_deref()
                    .and_then(|raw| handbook::parse_stored(raw, "lesson"));
                let title_changed = source.title.as_deref() != Some(title.as_str());
                let content_changed = current_content.as_ref() != Some(&new_content);
                let changed = title_changed || content_changed;
                let (next_authorship, next_edited_at) = if changed {
                    match source.authorship.as_str() {
                        "manual" => ("manual".to_string(), source.edited_at),
                        "generated" => ("edited_generated".to_string(), Some(now_ts)),
                        "edited_generated" | "edited" => (source.authorship.clone(), Some(now_ts)),
                        _ => (source.authorship.clone(), Some(now_ts)),
                    }
                } else {
                    (source.authorship.clone(), source.edited_at)
                };
                let query = db::table("knowledge_chapters")
                    .filter(db::col("id").eq(source.id))
                    .filter(db::col("kind").eq("lesson"))
                    .filter(db::col("topic_id").eq(source.topic_id))
                    .filter(db::col("state").eq("ready"))
                    .filter(db::col("archived_at").is_null())
                    .filter(db::col("revision").eq(source.revision))
                    .filter(live_topic(source.topic_id))
                    .filter(live_topic(topic_id));
                let result = if !changed {
                    query
                        .update(values! {
                            topic_id: topic_id,
                            revision: source.revision + 1,
                            updated_at: now_ts,
                        })
                        .await
                } else if content_changed {
                    query
                        .update(values! {
                            topic_id: topic_id,
                            title: Some(&title),
                            content: Some(db::Json(new_content)),
                            authorship: &next_authorship,
                            edited_at: next_edited_at,
                            revision: source.revision + 1,
                            updated_at: now_ts,
                        })
                        .await
                } else {
                    query
                        .update(values! {
                            topic_id: topic_id,
                            title: Some(&title),
                            authorship: &next_authorship,
                            edited_at: next_edited_at,
                            revision: source.revision + 1,
                            updated_at: now_ts,
                        })
                        .await
                };
                match result {
                    Ok(1) => Ok(source.id),
                    Ok(_) => Err(field_error(
                        "revision",
                        "The lesson changed. Refresh and try again.",
                    )),
                    Err(error) if is_unique_violation(&error) => Err(field_error(
                        "objective",
                        "A lesson for this objective already exists on the destination subject.",
                    )),
                    Err(error) => Err(error),
                }
            })
            .await
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChapterResult {
    Ready(i64),
    Archived(i64),
    Busy,
    Unavailable,
    Failed,
}

pub fn normalize_objective(objective: Option<&str>) -> Result<Option<String>, &'static str> {
    let Some(raw) = objective else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a learning objective.");
    }
    if trimmed.chars().count() > MAX_OBJECTIVE_CHARS {
        return Err("Objectives must be at most 160 characters.");
    }
    Ok(Some(trimmed.to_string()))
}

pub async fn request(topic_id: i64, objective: Option<&str>) -> laravel::Result<ChapterResult> {
    if !crate::services::knowledge::enabled()? {
        return Err(laravel::abort(404));
    }
    let objective = normalize_objective(objective).map_err(|message| {
        let mut errors = InvalidInput::new();
        errors.add("objective", message);
        laravel::Error::from(errors)
    })?;
    let kind = if objective.is_some() {
        ChapterKind::Lesson
    } else {
        ChapterKind::Outline
    };
    let objective_key = objective.as_deref().map(key).unwrap_or_default();
    let objective_text = objective.as_deref().unwrap_or_default().to_string();

    let (id, attempt, topic_name) = match claim(topic_id, kind, objective_text, objective_key).await? {
        ClaimOutcome::Ready(id) => return Ok(ChapterResult::Ready(id)),
        ClaimOutcome::Archived(id) => return Ok(ChapterResult::Archived(id)),
        ClaimOutcome::Busy => return Ok(ChapterResult::Busy),
        ClaimOutcome::Claimed {
            id,
            attempt,
            topic_name,
        } => (id, attempt, topic_name),
    };

    let ai_config = laravel::config().section::<AiConfig>().clone();
    let client = match AiClient::new(&ai_config) {
        Ok(client) => client,
        Err(_) => {
            finish_failed(id, attempt).await?;
            return Ok(ChapterResult::Unavailable);
        }
    };

    let titles = match saved_titles(topic_id).await {
        Ok(titles) => titles,
        Err(error) => {
            finish_failed(id, attempt).await?;
            return Err(error);
        }
    };
    match handbook::generate(&client, &topic_name, objective.as_deref(), &titles).await {
        Ok(content) => {
            if handbook::validate(&content).is_err() {
                finish_failed(id, attempt).await?;
                return Ok(ChapterResult::Failed);
            }
            let model = client.model().to_string();
            let generated_at = laravel::now().timestamp();
            let updated = finish_ready(id, attempt, &content, &model, generated_at).await?;
            if updated == 1 {
                Ok(ChapterResult::Ready(id))
            } else if chapter_is_archived(id).await? {
                Ok(ChapterResult::Archived(id))
            } else {
                Ok(ChapterResult::Failed)
            }
        }
        Err(AiError::MissingKey) => {
            finish_failed(id, attempt).await?;
            Ok(ChapterResult::Unavailable)
        }
        Err(_) => {
            finish_failed(id, attempt).await?;
            Ok(ChapterResult::Failed)
        }
    }
}

enum ClaimOutcome {
    Ready(i64),
    Archived(i64),
    Busy,
    Claimed { id: i64, attempt: i64, topic_name: String },
}

#[derive(db::FromRow)]
struct ClaimRow {
    id: i64,
    state: String,
    attempt: i64,
    started_at: Option<Timestamp>,
    content: Option<String>,
    archived_at: Option<Timestamp>,
    authorship: String,
}

#[derive(db::FromRow)]
struct TopicNameRow {
    name: String,
}

async fn claim(
    topic_id: i64,
    kind: ChapterKind,
    objective: String,
    objective_key: String,
) -> laravel::Result<ClaimOutcome> {
    let kind_value = kind.as_str();
    let objective_value = objective.as_str();
    let key_value = objective_key.as_str();
    let title = (kind == ChapterKind::Lesson).then(|| objective.clone());
    db::transaction_with_attempts(5, async move |_| {
        let Some(topic) = db::table("knowledge_topics")
            .select(["name"])
            .filter(db::col("id").eq(topic_id))
            .filter(db::col("status").eq("accepted"))
            .filter(db::col("archived_at").is_null())
            .first::<TopicNameRow>()
            .await?
        else {
            return Err(laravel::abort(404));
        };

        for _ in 0..3 {
            let now = laravel::now();
            let now_ts = now.timestamp();
            let cutoff = now.minus(CLAIM_EXPIRY_SECONDS.seconds()).timestamp();
            if let Some(row) = db::table("knowledge_chapters")
                .select([
                    "id",
                    "state",
                    "attempt",
                    "started_at",
                    "content",
                    "archived_at",
                    "authorship",
                ])
                .filter(db::col("topic_id").eq(topic_id))
                .filter(db::col("kind").eq(kind_value))
                .filter(db::col("objective_key").eq(key_value))
                .first::<ClaimRow>()
                .await?
            {
                if row.archived_at.is_some() {
                    return Ok(ClaimOutcome::Archived(row.id));
                }
                match ChapterState::parse(&row.state) {
                    Some(ChapterState::Ready) => {
                        if row.authorship != "generated"
                            || row
                                .content
                                .as_deref()
                                .and_then(|raw| handbook::parse_stored(raw, kind_value))
                                .is_some()
                        {
                            return Ok(ClaimOutcome::Ready(row.id));
                        }
                    }
                    Some(ChapterState::Pending) => {
                        if row.started_at.is_some_and(|started| started > cutoff) {
                            return Ok(ClaimOutcome::Busy);
                        }
                    }
                    Some(ChapterState::Failed) | None => {}
                }
                return reclaim(row, &topic.name, now_ts, cutoff).await;
            }

            let inserted = db::table("knowledge_chapters")
                .insert_or_ignore(values! {
                    topic_id: topic_id,
                    kind: kind_value,
                    objective: objective_value,
                    objective_key: key_value,
                    state: "pending",
                    attempt: 1,
                    started_at: now_ts,
                    content: None::<db::Json<Content>>,
                    model: None::<String>,
                    generated_at: None::<Timestamp>,
                    title: title.clone(),
                    created_at: now_ts,
                    updated_at: now_ts,
                })
                .await?;
            if inserted == 1 {
                let Some(id) = db::table("knowledge_chapters")
                    .filter(db::col("topic_id").eq(topic_id))
                    .filter(db::col("kind").eq(kind_value))
                    .filter(db::col("objective_key").eq(key_value))
                    .value("id")
                    .await?
                else {
                    return Ok(ClaimOutcome::Busy);
                };
                return Ok(ClaimOutcome::Claimed {
                    id,
                    attempt: 1,
                    topic_name: topic.name,
                });
            }
        }
        Ok(ClaimOutcome::Busy)
    })
    .await
}

async fn reclaim(
    row: ClaimRow,
    topic_name: &str,
    now_ts: Timestamp,
    cutoff: Timestamp,
) -> laravel::Result<ClaimOutcome> {
    let next_attempt = row.attempt + 1;
    let mut update = db::table("knowledge_chapters")
        .filter(db::col("id").eq(row.id))
        .filter(db::col("state").eq(&row.state))
        .filter(db::col("attempt").eq(row.attempt))
        .filter(db::col("archived_at").is_null());
    if row.state == "pending" {
        update = update.filter(db::any([
            db::col("started_at").is_null(),
            db::col("started_at").le(cutoff),
        ]));
    }
    let updated = update
        .update(values! {
            state: "pending",
            attempt: next_attempt,
            started_at: now_ts,
            content: None::<db::Json<Content>>,
            model: None::<String>,
            generated_at: None::<Timestamp>,
            updated_at: now_ts,
        })
        .await?;
    if updated == 1 {
        Ok(ClaimOutcome::Claimed {
            id: row.id,
            attempt: next_attempt,
            topic_name: topic_name.to_string(),
        })
    } else {
        Ok(ClaimOutcome::Busy)
    }
}

async fn finish_ready(
    id: i64,
    attempt: i64,
    content: &Content,
    model: &str,
    generated_at: Timestamp,
) -> laravel::Result<u64> {
    db::table("knowledge_chapters")
        .filter(db::col("id").eq(id))
        .filter(db::col("attempt").eq(attempt))
        .filter(db::col("state").eq("pending"))
        .filter(db::col("archived_at").is_null())
        .filter(live_parent_exists())
        .update(values! {
            state: "ready",
            content: db::Json((*content).clone()),
            model: model,
            generated_at: generated_at,
            updated_at: laravel::now().timestamp(),
        })
        .await
}

async fn finish_failed(id: i64, attempt: i64) -> laravel::Result<u64> {
    db::table("knowledge_chapters")
        .filter(db::col("id").eq(id))
        .filter(db::col("attempt").eq(attempt))
        .filter(db::col("state").eq("pending"))
        .filter(db::col("archived_at").is_null())
        .filter(live_parent_exists())
        .update(values! {
            state: "failed",
            content: None::<db::Json<Content>>,
            model: None::<String>,
            generated_at: None::<Timestamp>,
            updated_at: laravel::now().timestamp(),
        })
        .await
}

fn live_parent_exists() -> db::Condition {
    db::exists(
        db::table("knowledge_topics")
            .select(["id"])
            .filter(db::col("knowledge_topics.id").eq(db::col("knowledge_chapters.topic_id")))
            .filter(db::col("knowledge_topics.status").eq("accepted"))
            .filter(db::col("knowledge_topics.archived_at").is_null()),
    )
}

fn live_topic(topic_id: i64) -> db::Condition {
    db::exists(
        db::table("knowledge_topics")
            .select(["id"])
            .filter(db::col("id").eq(topic_id))
            .filter(db::col("status").eq("accepted"))
            .filter(db::col("archived_at").is_null()),
    )
}

async fn chapter_is_archived(id: i64) -> laravel::Result<bool> {
    let flag: Option<i64> = db::table("knowledge_chapters")
        .join(
            "knowledge_topics",
            db::col("knowledge_topics.id").eq(db::col("knowledge_chapters.topic_id")),
        )
        .filter(db::col("knowledge_chapters.id").eq(id))
        .select([db::raw!(
            "case when knowledge_chapters.archived_at is not null or knowledge_topics.archived_at is not null then 1 else 0 end"
        )
        .alias("archived")])
        .value("archived")
        .await?;
    Ok(flag == Some(1))
}

#[derive(db::FromRow)]
struct TitleRow {
    kind: String,
    objective: String,
    content: Option<String>,
    title: Option<String>,
}

async fn saved_titles(topic_id: i64) -> laravel::Result<Vec<String>> {
    let rows: Vec<TitleRow> = db::table("knowledge_chapters")
        .select(["kind", "objective", "content", "title"])
        .filter(db::col("topic_id").eq(topic_id))
        .filter(db::col("state").eq("ready"))
        .filter(db::col("archived_at").is_null())
        .order_by(db::col("id").asc())
        .get()
        .await?;

    let mut titles = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |title: &str| {
        if titles.len() >= MAX_TITLES {
            return;
        }
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        let normalized = key(title);
        if normalized.is_empty() || !seen.insert(normalized) {
            return;
        }
        titles.push(title.to_string());
    };

    for row in rows.iter().filter(|row| row.kind == "outline") {
        let Some(Content::Outline(outline)) = row
            .content
            .as_deref()
            .and_then(|raw| handbook::parse_stored(raw, "outline"))
        else {
            continue;
        };
        for objective in outline.objectives {
            push(&objective);
        }
    }
    for row in rows.iter().filter(|row| row.kind == "lesson") {
        if row
            .content
            .as_deref()
            .and_then(|raw| handbook::parse_stored(raw, "lesson"))
            .is_some()
        {
            push(row.title.as_deref().unwrap_or(&row.objective));
        }
    }
    Ok(titles)
}
