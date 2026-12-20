use laravel::db::{self, Driver, Transaction, col, values};

use crate::services::knowledge::default_category;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx.driver() != Driver::Sqlite {
        return Ok(());
    }

    let topics: Vec<(i64, String)> = db::table("knowledge_topics")
        .select(["id", "name"])
        .filter(col("category").eq("Other"))
        .filter(col("status").is_in(["pending", "accepted"]))
        .get()
        .await?;
    for (id, name) in topics {
        if let Some(category) = default_category(&name) {
            db::table("knowledge_topics")
                .filter(col("id").eq(id))
                .update(values! { category: category })
                .await?;
        }
    }
    Ok(())
}
