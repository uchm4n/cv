use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("pipelines", |table| {
            table.id();
            table.text("url").unique();
            table.text("original_url");
            table.text("source_url").nullable();
            table.string("status").index();
            table.json("payload").nullable();
            table.text("error").nullable();
            table.timestamp("fetched_at").nullable();
            table.timestamps();
        })
        .await
}
