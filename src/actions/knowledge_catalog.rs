use std::collections::HashSet;

use laravel::db::{self, values};
use laravel::errors::Status;
use laravel::time::Timestamp;
use laravel::validation::InvalidInput;
use serde::{Deserialize, Serialize};

use crate::models::{KnowledgeTopic, TopicStatus};
use crate::services::knowledge::{key, tokenizable_spelling};

const MAX_SUBJECT_CHARS: usize = 96;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CategoryInput {
    pub name: String,
    pub make_fallback: bool,
    pub revision: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteCategory {
    pub destination_id: Option<i64>,
    pub revision: i64,
    pub confirmed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubjectInput {
    pub name: String,
    pub category_id: i64,
    pub aliases: Vec<String>,
    pub keep_old_name: bool,
    pub recognize_versions: bool,
    pub case_sensitive: bool,
    pub require_review: bool,
    pub revision: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReclaimInput {
    pub target_id: Option<i64>,
    pub revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictOwner {
    pub id: i64,
    pub name: String,
    pub state: String,
    pub action: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, thiserror::Error, Status)]
#[error("{message}")]
#[status(422)]
pub struct SpellingConflict {
    pub field: String,
    pub message: String,
    pub owner: ConflictOwner,
}

#[derive(db::FromRow)]
struct AliasRow {
    id: i64,
    key: String,
    spelling: String,
}

#[derive(db::FromRow)]
struct OwnerRow {
    id: i64,
    name: String,
    status: String,
    archived_at: Option<Timestamp>,
}

#[derive(db::FromRow)]
struct TopicRow {
    id: i64,
    name: String,
    status: String,
    archived_at: Option<Timestamp>,
}

pub(crate) async fn advance_revision(expected: Option<i64>) -> laravel::Result<()> {
    let mut query = db::table("knowledge_catalog_state").filter(db::col("id").eq(1));
    if let Some(expected) = expected {
        query = query.filter(db::col("revision").eq(expected));
    }
    let updated = query.update(values! { revision: db::col("revision") + 1 }).await?;
    if updated != 1 {
        return Err(invalid("revision", "The catalog changed. Refresh and try again."));
    }
    Ok(())
}

pub async fn save_category(id: Option<i64>, input: CategoryInput) -> laravel::Result<i64> {
    db::transaction_with_attempts(3, async move |_| {
        advance_revision(Some(input.revision)).await?;

        let name = input.name.trim();
        let length = name.chars().count();
        if length == 0 {
            return Err(invalid("name", "Enter a category name."));
        }
        if length > 64 {
            return Err(invalid("name", "Use 64 characters or fewer."));
        }
        if let Some(id) = id
            && !db::table("knowledge_categories")
                .filter(db::col("id").eq(id))
                .exists()
                .await?
        {
            return Err(laravel::abort(404));
        }

        let normalized = key(name);
        let mut duplicate = db::table("knowledge_categories")
            .select(["id"])
            .filter(db::col("key").eq(&normalized));
        if let Some(id) = id {
            duplicate = duplicate.filter(db::col("id").ne(id));
        }
        if duplicate.exists().await? {
            return Err(invalid("name", "A category with this name already exists."));
        }

        let now = laravel::now();
        let saved_id = match id {
            None => {
                let result = db::table("knowledge_categories")
                    .insert_get_id(
                        values! {
                            name: name,
                            key: normalized,
                            source_label: None::<String>,
                            created_at: now.clone(),
                            updated_at: now,
                        },
                        "id",
                    )
                    .await;
                match result {
                    Ok(id) => id,
                    Err(error) if is_unique_violation(&error) => {
                        return Err(invalid("name", "A category with this name already exists."));
                    }
                    Err(error) => return Err(error),
                }
            }
            Some(id) => {
                let result = db::table("knowledge_categories")
                    .filter(db::col("id").eq(id))
                    .update(values! {
                        name: name,
                        key: normalized,
                        updated_at: now,
                    })
                    .await;
                match result {
                    Ok(0) => return Err(laravel::abort(404)),
                    Ok(_) => id,
                    Err(error) if is_unique_violation(&error) => {
                        return Err(invalid("name", "A category with this name already exists."));
                    }
                    Err(error) => return Err(error),
                }
            }
        };

        if input.make_fallback {
            db::table("knowledge_catalog_state")
                .filter(db::col("id").eq(1))
                .update(values! { fallback_category_id: saved_id })
                .await?;
        }
        Ok(saved_id)
    })
    .await
}

pub async fn save_subject(id: Option<i64>, input: SubjectInput) -> laravel::Result<i64> {
    db::transaction_with_attempts(3, async move |_| {
        advance_revision(Some(input.revision)).await?;

        let name = input.name.trim().to_string();
        validate_subject_name(&name)?;
        if !db::table("knowledge_categories")
            .filter(db::col("id").eq(input.category_id))
            .exists()
            .await?
        {
            return Err(invalid("category_id", "Choose a current category."));
        }

        let existing = match id {
            Some(id) => {
                let Some(row) = db::table("knowledge_topics")
                    .select(["id", "name", "status", "archived_at"])
                    .filter(db::col("id").eq(id))
                    .first::<TopicRow>()
                    .await?
                else {
                    return Err(laravel::abort(404));
                };
                if row.status != "accepted" {
                    return Err(invalid(
                        "name",
                        "Only accepted subjects can be edited. Reclaim a dismissed suggestion first.",
                    ));
                }
                if row.archived_at.is_some() {
                    return Err(invalid("name", "Restore this archived subject before editing it."));
                }
                Some(row)
            }
            None => None,
        };

        let mut explicit = Vec::new();
        let mut explicit_keys = HashSet::new();
        for raw in &input.aliases {
            let spelling = raw.trim().to_string();
            if spelling.is_empty() {
                return Err(invalid("aliases", "Remove blank aliases or enter a spelling."));
            }
            if spelling.chars().count() > MAX_SUBJECT_CHARS {
                return Err(invalid("aliases", "Use 96 characters or fewer for each alias."));
            }
            if !tokenizable_spelling(&spelling) {
                return Err(invalid(
                    "aliases",
                    "Some aliases cannot be matched. Use words and supported punctuation.",
                ));
            }
            let alias_key = key(&spelling);
            if !explicit_keys.insert(alias_key.clone()) {
                return Err(invalid("aliases", "Remove duplicate aliases."));
            }
            explicit.push((alias_key, spelling));
        }

        let new_key = key(&name);
        let mut final_spellings = vec![(new_key.clone(), name.clone())];
        if let Some(existing) = &existing {
            let old_key = key(&existing.name);
            if input.keep_old_name && old_key != new_key {
                final_spellings.push((old_key, existing.name.clone()));
            }
        }
        for (alias_key, spelling) in explicit {
            if !final_spellings.iter().any(|(key, _)| key == &alias_key) {
                final_spellings.push((alias_key, spelling));
            }
        }

        for (spelling_key, spelling) in &final_spellings {
            let mut query = db::table("knowledge_topic_aliases")
                .join(
                    "knowledge_topics",
                    db::col("knowledge_topics.id").eq(db::col("knowledge_topic_aliases.topic_id")),
                )
                .select((
                    "knowledge_topics.id",
                    "knowledge_topics.name",
                    "knowledge_topics.status",
                    "knowledge_topics.archived_at",
                ))
                .filter(db::col("knowledge_topic_aliases.key").eq(spelling_key));
            if let Some(existing) = &existing {
                query = query.filter(db::col("knowledge_topics.id").ne(existing.id));
            }
            if let Some(owner) = query.first::<OwnerRow>().await? {
                let field = if spelling_key == &new_key { "name" } else { "aliases" };
                let conflict = SpellingConflict {
                    field: field.to_string(),
                    message: conflict_message(spelling, &owner),
                    owner: conflict_owner(&owner),
                };
                return Err(conflict.into());
            }
        }

        let now = laravel::now();
        let saved_id = match &existing {
            None => {
                db::table("knowledge_topics")
                    .insert_get_id(
                        values! {
                            name: &name,
                            category_id: input.category_id,
                            status: "accepted",
                            seed_key: None::<String>,
                            archived_at: None::<Timestamp>,
                            recognize_versions: input.recognize_versions,
                            professional: false,
                            case_sensitive: input.case_sensitive,
                            require_review: input.require_review,
                            created_at: now.clone(),
                            updated_at: now.clone(),
                        },
                        "id",
                    )
                    .await?
            }
            Some(existing) => {
                let result = db::table("knowledge_topics")
                    .filter(db::col("id").eq(existing.id))
                    .update(values! {
                        name: &name,
                        category_id: input.category_id,
                        recognize_versions: input.recognize_versions,
                        case_sensitive: input.case_sensitive,
                        require_review: input.require_review,
                        updated_at: now.clone(),
                    })
                    .await?;
                if result == 0 {
                    return Err(laravel::abort(404));
                }
                existing.id
            }
        };

        let existing_aliases: Vec<AliasRow> = db::table("knowledge_topic_aliases")
            .select(["id", "key", "spelling"])
            .filter(db::col("topic_id").eq(saved_id))
            .order_by(db::col("id").asc())
            .get()
            .await?;
        let mut remaining = final_spellings;
        for row in existing_aliases {
            if let Some(position) = remaining.iter().position(|(key, _)| key == &row.key) {
                let (_, spelling) = remaining.remove(position);
                if spelling != row.spelling {
                    let result = db::table("knowledge_topic_aliases")
                        .filter(db::col("id").eq(row.id))
                        .update(values! {
                            spelling: &spelling,
                            updated_at: now.clone(),
                        })
                        .await;
                    match result {
                        Ok(0) => return Err(laravel::abort(404)),
                        Ok(_) => {}
                        Err(error) if is_unique_violation(&error) => {
                            return Err(invalid(
                                field_for_spelling(&row.key, &new_key),
                                unique_spelling_message(),
                            ));
                        }
                        Err(error) => return Err(error),
                    }
                }
            } else {
                db::table("knowledge_topic_aliases")
                    .filter(db::col("id").eq(row.id))
                    .delete()
                    .await?;
            }
        }
        for (alias_key, spelling) in remaining {
            let result = db::table("knowledge_topic_aliases")
                .insert(values! {
                    key: &alias_key,
                    topic_id: saved_id,
                    spelling: &spelling,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .await;
            match result {
                Ok(_) => {}
                Err(error) if is_unique_violation(&error) => {
                    return Err(invalid(
                        field_for_spelling(&alias_key, &new_key),
                        unique_spelling_message(),
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(saved_id)
    })
    .await
}

pub async fn reclaim(id: i64, input: ReclaimInput) -> laravel::Result<i64> {
    db::transaction_with_attempts(3, async move |_| {
        advance_revision(Some(input.revision)).await?;
        let Some(source) = db::table("knowledge_topics")
            .select(["id", "name", "status", "archived_at"])
            .filter(db::col("id").eq(id))
            .first::<TopicRow>()
            .await?
        else {
            return Err(invalid(
                "revision",
                "This suggestion is no longer available. Refresh and try again.",
            ));
        };
        if source.status != "dismissed" {
            return Err(invalid(
                "revision",
                "Only dismissed suggestions can be reclaimed. Refresh and try again.",
            ));
        }
        if source.archived_at.is_some() {
            return Err(invalid(
                "revision",
                "Restore this archived record before reclaiming it.",
            ));
        }
        let Some(target_id) = input.target_id else {
            let updated = db::table("knowledge_topics")
                .filter(db::col("id").eq(id))
                .filter(db::col("status").eq("dismissed"))
                .update(values! {
                    status: "accepted",
                    updated_at: laravel::now(),
                })
                .await?;
            if updated != 1 {
                return Err(invalid(
                    "revision",
                    "This suggestion has already been handled. Refresh and try again.",
                ));
            }
            return Ok(id);
        };
        if target_id == id {
            return Err(invalid("target_id", "Choose a different subject."));
        }
        let Some(target) = db::table("knowledge_topics")
            .select(["id", "name", "status", "archived_at"])
            .filter(db::col("id").eq(target_id))
            .first::<TopicRow>()
            .await?
        else {
            return Err(invalid("target_id", "Choose an active subject to merge into."));
        };
        if target.status != "accepted" {
            return Err(invalid("target_id", "Choose an active subject to merge into."));
        }
        if target.archived_at.is_some() {
            return Err(invalid(
                "target_id",
                "Restore the archived subject before merging into it.",
            ));
        }
        match crate::actions::knowledge::merge_topic_rows(id, target_id, TopicStatus::Dismissed).await {
            Ok(()) => Ok(target_id),
            Err(error) if crate::actions::knowledge::is_stale_review(&error) => Err(invalid(
                "revision",
                "This suggestion has already been handled. Refresh and try again.",
            )),
            Err(error) => Err(error),
        }
    })
    .await
}

fn validate_subject_name(name: &str) -> laravel::Result<()> {
    if name.is_empty() {
        return Err(invalid("name", "Enter a subject name."));
    }
    if name.chars().count() > MAX_SUBJECT_CHARS {
        return Err(invalid("name", "Use 96 characters or fewer."));
    }
    if !tokenizable_spelling(name) {
        return Err(invalid(
            "name",
            "Use words and supported punctuation so this spelling can be matched.",
        ));
    }
    Ok(())
}

fn conflict_owner(owner: &OwnerRow) -> ConflictOwner {
    let (state, action) = if owner.archived_at.is_some() {
        ("archived", "restore")
    } else {
        match owner.status.as_str() {
            "pending" => ("pending", "review"),
            "dismissed" => ("dismissed", "reclaim"),
            _ => ("accepted", "edit"),
        }
    };
    ConflictOwner {
        id: owner.id,
        name: owner.name.clone(),
        state: state.to_string(),
        action: action.to_string(),
    }
}

fn conflict_message(spelling: &str, owner: &OwnerRow) -> String {
    if owner.archived_at.is_some() {
        return format!(
            "{spelling} is reserved by the archived subject {}. Restore that subject to free this spelling.",
            owner.name
        );
    }
    match owner.status.as_str() {
        "pending" => format!(
            "{spelling} is reserved by the pending suggestion {}. Review that suggestion to free this spelling.",
            owner.name
        ),
        "dismissed" => format!(
            "{spelling} belongs to the dismissed suggestion {}. Reclaim that suggestion or merge it into this subject.",
            owner.name
        ),
        _ => format!(
            "{spelling} is already used by {}. Edit that subject to free this spelling.",
            owner.name
        ),
    }
}

fn field_for_spelling(alias_key: &str, canonical_key: &str) -> &'static str {
    if alias_key == canonical_key { "name" } else { "aliases" }
}

fn unique_spelling_message() -> &'static str {
    "That spelling is already used by another subject. Refresh and try again."
}

pub async fn delete_category(id: i64, input: DeleteCategory) -> laravel::Result<()> {
    db::transaction_with_attempts(3, async move |_| {
        advance_revision(Some(input.revision)).await?;
        if !input.confirmed {
            return Err(invalid("confirmed", "Confirm that you want to delete this category."));
        }
        if !db::table("knowledge_categories")
            .filter(db::col("id").eq(id))
            .exists()
            .await?
        {
            return Err(laravel::abort(404));
        }
        let fallback: Option<i64> = db::table("knowledge_catalog_state")
            .filter(db::col("id").eq(1))
            .value("fallback_category_id")
            .await?;
        if fallback == Some(id) {
            let message = "Choose another fallback category before deleting this one.";
            return Err(InvalidInput::new()
                .with("fallback", message)
                .with("category", message)
                .into());
        }
        if let Some(destination_id) = input.destination_id {
            if destination_id == id {
                return Err(invalid("destination_id", "Choose a different category."));
            }
            if !db::table("knowledge_categories")
                .filter(db::col("id").eq(destination_id))
                .exists()
                .await?
            {
                return Err(invalid("destination_id", "Choose an existing category."));
            }
        }

        let member_count = db::table("knowledge_topics")
            .filter(db::col("category_id").eq(id))
            .count()
            .await?;
        if member_count > 0 {
            let Some(destination_id) = input.destination_id else {
                return Err(invalid(
                    "destination_id",
                    "Choose a category to move these subjects to.",
                ));
            };
            db::table("knowledge_topics")
                .filter(db::col("category_id").eq(id))
                .update(values! {
                    category_id: destination_id,
                    updated_at: laravel::now(),
                })
                .await?;
            let remaining = db::table("knowledge_topics")
                .filter(db::col("category_id").eq(id))
                .count()
                .await?;
            if remaining != 0 {
                return Err(laravel::Error::new(
                    409,
                    std::io::Error::other("Category subjects could not be reassigned"),
                ));
            }
        }

        let deleted = db::table("knowledge_categories")
            .filter(db::col("id").eq(id))
            .delete()
            .await?;
        if deleted == 0 {
            return Err(laravel::abort(404));
        }
        Ok(())
    })
    .await
}

pub async fn move_topic(topic_id: i64, category: &str) -> laravel::Result<()> {
    let category = category.trim().to_string();
    db::transaction_with_attempts(3, async move |_| {
        let Some(category_id) = category_id_for_name(&category).await? else {
            return Err(invalid("category", "Choose a valid category."));
        };
        let Some(topic) = KnowledgeTopic::find(topic_id).await? else {
            return Err(laravel::abort(404));
        };
        if topic.status != TopicStatus::Accepted || topic.archived_at.is_some() {
            return Err(laravel::abort(404));
        }
        if topic.category_id == category_id {
            return Ok(());
        }
        let updated = db::table("knowledge_topics")
            .filter(db::col("id").eq(topic_id))
            .filter(db::col("status").eq("accepted"))
            .filter(db::col("archived_at").is_null())
            .update(values! {
                category_id: category_id,
                updated_at: laravel::now(),
            })
            .await?;
        if updated == 0 {
            return Err(laravel::abort(404));
        }
        advance_revision(None).await?;
        Ok(())
    })
    .await
}

pub(crate) async fn category_id_for_name(name: &str) -> laravel::Result<Option<i64>> {
    db::table("knowledge_categories")
        .select(["id"])
        .filter(db::col("name").eq(name.trim()))
        .value("id")
        .await
}

pub(crate) fn invalid(field: &str, message: &str) -> laravel::Error {
    InvalidInput::new().with(field, message).into()
}

fn is_unique_violation(error: &laravel::Error) -> bool {
    let message = error.to_string().to_lowercase();
    message.contains("unique constraint") || message.contains("unique violation") || message.contains("duplicate key")
}
