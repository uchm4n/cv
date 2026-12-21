use std::collections::HashMap;

use laravel::db::{self, Driver, Transaction, col, values};
use serde::Deserialize;

use crate::services::knowledge::{key, legacy_rules, CATEGORIES};

/// Convert the Vault schema in place: stable category IDs, per-topic
/// matching settings, and per-chapter authorship metadata. Every existing
/// row survives with its ID and timestamps; only native SQLite alterations
/// touch the populated `knowledge_topics` parent so nothing cascades.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx.driver() != Driver::Sqlite {
        return Ok(());
    }

    // Categories: stable IDs, unique names, normalized keys, and the
    // original built-in label.
    tx.schema()
        .create("knowledge_categories", |table| {
            table.id();
            table.text("name").unique();
            table.text("key").unique();
            table.text("source_label").nullable().unique();
            table.timestamps();
        })
        .await?;
    tx.schema()
        .create("knowledge_catalog_state", |table| {
            table.id();
            table
                .foreign_id("fallback_category_id")
                .references("knowledge_categories")
                .restrict_on_delete();
            table.integer("revision").default(1);
            table.integer("run_id").default(0);
            table.integer("after_id").default(0);
            table.integer("through_id").nullable();
            table.integer("run_revision").nullable();
        })
        .await?;

    // Seed the seven labels in their original order and select the
    // fallback (Other) by name.
    let now = laravel::now().timestamp();
    let mut category_ids: HashMap<String, i64> = HashMap::new();
    for label in CATEGORIES {
        let id = db::table("knowledge_categories")
            .insert_get_id(
                values! {
                    name: label, key: key(label), source_label: label, created_at: now, updated_at: now,
                },
                "id",
            )
            .await?;
        category_ids.insert(label.to_string(), id);
    }
    let fallback = category_ids["Other"];
    db::table("knowledge_catalog_state")
        .insert(values! {
            id: 1,
            fallback_category_id: fallback,
            revision: 1,
            run_id: 0,
            after_id: 0,
            through_id: None::<i64>,
            run_revision: None::<i64>,
        })
        .await?;

    // Map every existing category label before the column disappears.
    // Labels resolve by exact name, then by the original built-in label;
    // additional distinct valid labels are preserved as custom categories.
    // A label that collides with an existing category's key under another
    // name is ambiguous and aborts the migration.
    let labels: Vec<String> = db::table("knowledge_topics")
        .select(["category"])
        .distinct()
        .order_by(col("category").asc())
        .pluck(col("category"))
        .await?;
    for label in &labels {
        if category_ids.contains_key(label) || label.trim().is_empty() {
            continue;
        }
        if let Some(id) = db::table("knowledge_categories")
            .select(["id"])
            .filter(col("source_label").eq(label))
            .value("id")
            .await?
        {
            category_ids.insert(label.clone(), id);
            continue;
        }
        let normalized = key(label);
        if db::table("knowledge_categories")
            .filter(col("key").eq(&normalized))
            .exists()
            .await?
        {
            return Err(abort(format!(
                "Cannot map knowledge category {label:?}: its normalized key collides with an existing category"
            )));
        }
        let id = db::table("knowledge_categories")
            .insert_get_id(
                values! {
                    name: label, key: normalized, source_label: None::<String>, created_at: now, updated_at: now,
                },
                "id",
            )
            .await?;
        category_ids.insert(label.clone(), id);
    }

    // Native in-place alterations only: rebuilding the populated parent
    // would cascade deletes into every child table.
    db::query!(
        "ALTER TABLE knowledge_topics ADD COLUMN category_id INTEGER NULL REFERENCES knowledge_categories(id) ON DELETE RESTRICT"
    )
    .statement()
    .await?;
    db::query!("ALTER TABLE knowledge_topics ADD COLUMN seed_key TEXT NULL")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_topics ADD COLUMN archived_at DATETIME NULL")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_topics ADD COLUMN recognize_versions INTEGER NOT NULL DEFAULT 0")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_topics ADD COLUMN professional INTEGER NOT NULL DEFAULT 0")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_topics ADD COLUMN case_sensitive INTEGER NOT NULL DEFAULT 0")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_topics ADD COLUMN require_review INTEGER NOT NULL DEFAULT 0")
        .statement()
        .await?;

    // Backfill every status: the mapped category, the frozen legacy
    // matching rules from the pre-upgrade label, and built-in identities
    // from the exact canonical seed names.
    let seed_keys = seed_keys()?;
    let topics: Vec<(i64, String, String)> = db::table("knowledge_topics")
        .select(["id", "name", "category"])
        .get()
        .await?;
    for (id, name, label) in &topics {
        let category_id = category_ids
            .get(label)
            .copied()
            .ok_or_else(|| abort(format!("Cannot map knowledge category {label:?}")))?;
        let (recognize_versions, professional) = legacy_rules(label);
        db::table("knowledge_topics")
            .filter(col("id").eq(*id))
            .update(values! {
                category_id: category_id,
                recognize_versions: recognize_versions,
                professional: professional,
                seed_key: seed_keys.get(name.as_str()).cloned(),
            })
            .await?;
    }

    // Built-in identities are unique: a duplicate canonical seed name
    // would silently split one subject, so refuse it.
    let duplicate_seeds: Option<i64> = db::query!(
        "SELECT COUNT(*) FROM knowledge_topics WHERE seed_key IS NOT NULL \
         GROUP BY seed_key HAVING COUNT(*) > 1 LIMIT 1"
    )
    .scalar()
    .await?;
    if duplicate_seeds.is_some() {
        return Err(abort(
            "Duplicate built-in knowledge subjects cannot be migrated".into(),
        ));
    }

    // Every topic resolves to exactly one category, by its stored label.
    let unmapped: Option<i64> = db::query!(
        "SELECT COUNT(*) FROM knowledge_topics t \
         LEFT JOIN knowledge_categories c ON c.id = t.category_id \
         WHERE c.id IS NULL OR (t.category != c.name AND t.category != c.source_label)"
    )
    .scalar()
    .await?;
    if unmapped != Some(0) {
        return Err(abort(
            "Knowledge topics could not be mapped to categories".into(),
        ));
    }

    // Null and unknown category references are impossible from here on.
    db::query!(
        "CREATE TRIGGER knowledge_topics_require_category_insert \
         BEFORE INSERT ON knowledge_topics \
         FOR EACH ROW WHEN NEW.category_id IS NULL \
         BEGIN SELECT RAISE(ABORT, 'knowledge_topics.category_id may not be null'); END"
    )
    .statement()
    .await?;
    db::query!(
        "CREATE TRIGGER knowledge_topics_require_category_update \
         BEFORE UPDATE OF category_id ON knowledge_topics \
         FOR EACH ROW WHEN NEW.category_id IS NULL \
         BEGIN SELECT RAISE(ABORT, 'knowledge_topics.category_id may not be null'); END"
    )
    .statement()
    .await?;
    db::query!(
        "CREATE UNIQUE INDEX knowledge_topics_seed_key_unique ON knowledge_topics (seed_key) \
         WHERE seed_key IS NOT NULL"
    )
    .statement()
    .await?;

    db::query!("ALTER TABLE knowledge_topic_pipeline ADD COLUMN matched INTEGER NOT NULL DEFAULT 1")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_chapters ADD COLUMN title TEXT NULL")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_chapters ADD COLUMN edited_at DATETIME NULL")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_chapters ADD COLUMN archived_at DATETIME NULL")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_chapters ADD COLUMN authorship TEXT NOT NULL DEFAULT 'generated'")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_chapters ADD COLUMN revision INTEGER NOT NULL DEFAULT 1")
        .statement()
        .await?;
    // Lesson titles come from objectives; outlines stay untitled.
    db::query!("UPDATE knowledge_chapters SET title = objective WHERE kind = 'lesson'")
        .statement()
        .await?;

    // Retire the label-based category storage.
    db::query!("DROP INDEX knowledge_topics_status_category_id_index")
        .statement()
        .await?;
    db::query!("ALTER TABLE knowledge_topics DROP COLUMN category")
        .statement()
        .await?;
    db::query!(
        "CREATE INDEX knowledge_topics_status_archived_at_category_id_id_index \
         ON knowledge_topics (status, archived_at, category_id, id)"
    )
    .statement()
    .await?;

    let violations = tx.query("PRAGMA foreign_key_check").select().await?;
    if !violations.is_empty() {
        return Err(abort("Knowledge Vault migration left foreign key violations".into()));
    }
    Ok(())
}

fn abort(message: String) -> laravel::Error {
    laravel::Error::new(500, std::io::Error::other(message))
}

#[derive(Deserialize)]
struct SeedCategory {
    #[serde(default)]
    topics: Vec<SeedTopic>,
}

#[derive(Deserialize)]
struct SeedTopic {
    key: String,
    name: String,
}

/// Canonical seed identities by exact name, from the shipped catalog.
fn seed_keys() -> laravel::Result<HashMap<String, String>> {
    let categories: Vec<SeedCategory> =
        serde_json::from_str(include_str!("../../src/services/knowledge/catalog-v1.json"))?;
    let mut keys = HashMap::new();
    for category in categories {
        for topic in category.topics {
            keys.insert(topic.name, topic.key);
        }
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_keys_cover_every_shipped_topic_by_exact_name() {
        let keys = seed_keys().expect("seed keys");
        assert_eq!(keys.len(), 25);
        assert_eq!(keys["Rust"], "rust");
        assert_eq!(keys["Go"], "go");
        assert_eq!(keys["C#"], "c#");
        assert_eq!(keys["Mentoring"], "mentoring");
        assert_eq!(keys["Async programming"], "async programming");
    }
}
