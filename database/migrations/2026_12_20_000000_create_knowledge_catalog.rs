use std::collections::{HashMap, HashSet};

use laravel::db::{self, Driver, Transaction, col, values};
use serde::Deserialize;
use url::Url;

use crate::services::knowledge::{key, validate_paths};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx.driver() != Driver::Sqlite {
        return Ok(());
    }

    let categories: Vec<Category> = serde_json::from_str(include_str!("../../src/services/knowledge/catalog-v1.json"))?;
    validate(&categories)?;
    let reviewed_urls: Vec<_> = categories
        .iter()
        .flat_map(|category| &category.topics)
        .flat_map(|topic| &topic.resources)
        .map(|resource| resource.url.as_str())
        .collect();

    tx.schema()
        .create("knowledge_topics", |table| {
            table.id();
            table.text("name");
            table.text("category");
            table.text("status");
            table.timestamps();
            table.check(
                "topic_status",
                col("status").is_in(["accepted", "pending", "dismissed"]),
            );
            table.index(["status", "category", "id"]);
        })
        .await?;

    tx.schema()
        .create("knowledge_topic_aliases", |table| {
            table.id();
            table.text("key").unique();
            table
                .foreign_id("topic_id")
                .references("knowledge_topics")
                .cascade_on_delete();
            table.text("spelling");
            table.timestamps();
            table.index(["topic_id"]);
        })
        .await?;

    tx.schema()
        .create("knowledge_topic_relations", |table| {
            table.id();
            table
                .foreign_id("parent_id")
                .references("knowledge_topics")
                .cascade_on_delete();
            table
                .foreign_id("child_id")
                .references("knowledge_topics")
                .cascade_on_delete();
            table.integer("position");
            table.timestamps();
            table.unique(["parent_id", "child_id"]);
            table.index(["child_id"]);
        })
        .await?;

    tx.schema()
        .create("knowledge_resources", |table| {
            table.id();
            table
                .foreign_id("topic_id")
                .references("knowledge_topics")
                .cascade_on_delete();
            table.text("kind");
            table.text("title");
            table.text("url");
            table.timestamps();
            table.check("reviewed_resource_url", col("url").is_in(reviewed_urls));
            table.unique(["topic_id", "url"]);
        })
        .await?;

    tx.schema()
        .create("knowledge_extractions", |table| {
            table.id();
            table
                .foreign_id("pipeline_id")
                .unique()
                .constrained()
                .cascade_on_delete();
            table.foreign_id("scan_id").unique().constrained().cascade_on_delete();
            table.text("fingerprint");
            table.integer("contract");
            table.json("observations").nullable();
            table.boolean("complete");
            table.text("company").nullable();
            table.text("company_key").nullable();
            table.text("title").nullable();
            table.text("title_key").nullable();
            table.timestamps();
            table.index(["contract", "fingerprint"]);
        })
        .await?;

    tx.schema()
        .create("knowledge_topic_pipeline", |table| {
            table
                .foreign_id("topic_id")
                .references("knowledge_topics")
                .cascade_on_delete();
            table.foreign_id("pipeline_id").constrained().cascade_on_delete();
            table
                .foreign_id("extraction_id")
                .references("knowledge_extractions")
                .cascade_on_delete();
            table.text("intent");
            table.json("passages");
            table.text("decision").nullable();
            table.timestamps();
            table.check(
                "passages_array",
                db::raw!("json_valid(passages) AND json_type(passages) = 'array'"),
            );
            table.unique(["topic_id", "pipeline_id"]);
            table.index(["pipeline_id"]);
            table.index(["extraction_id"]);
        })
        .await?;

    seed(&categories).await
}

#[derive(Deserialize)]
struct Category {
    category: String,
    topics: Vec<Topic>,
}

#[derive(Deserialize)]
struct Topic {
    key: String,
    name: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    children: Vec<String>,
    #[serde(default)]
    resources: Vec<Resource>,
}

impl Topic {
    fn spellings(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.name).chain(&self.aliases)
    }
}

#[derive(Deserialize)]
struct Resource {
    kind: String,
    title: String,
    url: String,
}

async fn seed(categories: &[Category]) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    let mut ids = HashMap::new();
    for category in categories {
        for topic in &category.topics {
            let id = db::table("knowledge_topics")
                .insert_get_id(values! {
                    name: &topic.name, category: &category.category, status: "accepted", created_at: now, updated_at: now,
                }, "id")
                .await?;
            ids.insert(&topic.key, id);
        }
    }

    for topic in categories.iter().flat_map(|category| &category.topics) {
        let id = ids[&topic.key];
        for spelling in topic.spellings() {
            db::table("knowledge_topic_aliases")
                .insert(
                    values! { key: key(spelling), topic_id: id, spelling: spelling, created_at: now, updated_at: now },
                )
                .await?;
        }
        for (position, child) in topic.children.iter().enumerate() {
            db::table("knowledge_topic_relations")
                .insert(values! {
                    parent_id: id, child_id: ids[child], position: position, created_at: now, updated_at: now,
                })
                .await?;
        }
        for resource in &topic.resources {
            db::table("knowledge_resources")
                .insert(values! {
                    topic_id: id, kind: &resource.kind, title: &resource.title, url: &resource.url,
                    created_at: now, updated_at: now,
                })
                .await?;
        }
    }
    Ok(())
}

fn validate(categories: &[Category]) -> laravel::Result<()> {
    let topics = categories.iter().flat_map(|category| &category.topics);
    let mut keys = HashSet::new();
    for topic in topics.clone() {
        if topic.key != key(&topic.name) {
            return Err(laravel::Error::new(
                500,
                std::io::Error::other("Invalid canonical topic key"),
            ));
        }
        for spelling in topic.spellings() {
            let normalized = key(spelling);
            if normalized.is_empty() || !keys.insert(normalized) {
                return Err(laravel::Error::new(
                    500,
                    std::io::Error::other("Empty or duplicate topic key"),
                ));
            }
        }
        for resource in &topic.resources {
            if !Url::parse(&resource.url).is_ok_and(|url| {
                url.scheme() == "https" && url.has_host() && url.username().is_empty() && url.password().is_none()
            }) {
                return Err(laravel::Error::new(
                    500,
                    std::io::Error::other("Invalid knowledge resource URL"),
                ));
            }
        }
    }
    validate_paths(
        topics.clone().map(|topic| &topic.key),
        topics.flat_map(|topic| topic.children.iter().map(|child| (&topic.key, child))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knowledge_catalog_validates_seed_before_writing() {
        let mut seed: Vec<Category> = serde_json::from_str(
            r#"[{"category":"Languages","topics":[
                {"key":"a","name":"A","children":["b"]},
                {"key":"b","name":"B","aliases":["Café"]}
            ]}]"#,
        )
        .unwrap();
        validate(&seed).unwrap();
        seed[0].topics[0].aliases.push(" CAFE\u{301} ".into());
        assert!(validate(&seed).is_err());
        seed[0].topics[0].aliases.clear();
        for child in ["a", "missing"] {
            seed[0].topics[0].children = vec![child.into()];
            assert!(validate(&seed).is_err());
        }
    }

    #[test]
    fn knowledge_catalog_rejects_insecure_resource_destinations() {
        let mut seed: Vec<Category> = serde_json::from_str(
            r#"[{"category":"Languages","topics":[
                {"key":"a","name":"A","resources":[{"kind":"Docs","title":"A","url":"https://example.org/"}]}
            ]}]"#,
        )
        .unwrap();
        validate(&seed).unwrap();
        for url in [
            "http://example.org/",
            "https://user:pass@example.org/",
            "https://user@example.org/",
            "https://",
        ] {
            seed[0].topics[0].resources[0].url = url.into();
            assert!(validate(&seed).is_err());
        }
    }
}
