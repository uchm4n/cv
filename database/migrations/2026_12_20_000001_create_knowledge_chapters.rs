use laravel::db::{self, Driver, Transaction, col};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx.driver() != Driver::Sqlite {
        return Ok(());
    }

    tx.schema()
        .create("knowledge_chapters", |table| {
            table.id();
            table
                .foreign_id("topic_id")
                .references("knowledge_topics")
                .cascade_on_delete();
            table.text("kind");
            table.text("objective");
            table.text("objective_key");
            table.text("state");
            table.integer("attempt");
            table.timestamp("started_at").nullable();
            table.json("content").nullable();
            table.text("model").nullable();
            table.timestamp("generated_at").nullable();
            table.timestamps();
            table.check("chapter_kind", col("kind").is_in(["outline", "lesson"]));
            table.check("chapter_state", col("state").is_in(["pending", "ready", "failed"]));
            table.check(
                "chapter_outline_key",
                db::raw!("kind != 'outline' OR objective_key = ''"),
            );
            table.unique(["topic_id", "kind", "objective_key"]);
            table.index(["topic_id"]);
        })
        .await
}
