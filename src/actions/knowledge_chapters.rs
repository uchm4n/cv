use std::collections::HashSet;

use laravel::db::{self, values};
use laravel::time::{Dates, Timestamp, ToSpan};
use laravel::validation::InvalidInput;

use crate::config::services::Ai as AiConfig;
use crate::models::{ChapterKind, ChapterState};
use crate::services::ai::{AiClient, AiError};
use crate::services::knowledge::handbook::{self, Content};
use crate::services::knowledge::key;

pub const CLAIM_EXPIRY_SECONDS: i64 = 240;
pub const MAX_OBJECTIVE_CHARS: usize = 160;
const MAX_TITLES: usize = 12;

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
                .select(["id", "state", "attempt", "started_at", "content", "archived_at"])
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
                        if row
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
}

async fn saved_titles(topic_id: i64) -> laravel::Result<Vec<String>> {
    let rows: Vec<TitleRow> = db::table("knowledge_chapters")
        .select(["kind", "objective", "content"])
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
            push(&row.objective);
        }
    }
    Ok(titles)
}
