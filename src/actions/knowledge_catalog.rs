use laravel::db::{self, values};
use laravel::validation::InvalidInput;
use serde::{Deserialize, Serialize};

use crate::models::{KnowledgeTopic, TopicStatus};
use crate::services::knowledge::key;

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
        if topic.status != TopicStatus::Accepted {
            return Err(laravel::abort(404));
        }
        if topic.category_id == category_id {
            return Ok(());
        }
        let updated = db::table("knowledge_topics")
            .filter(db::col("id").eq(topic_id))
            .filter(db::col("status").eq("accepted"))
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
