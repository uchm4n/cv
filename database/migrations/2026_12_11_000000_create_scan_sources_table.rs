use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("scan_sources", |table| {
            table.id();
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.text("url");
            table.boolean("enabled").default(true);
            table.string("kind").nullable();
            table.boolean("needs_browser").default(false);
            table.json("mapping").nullable();
            table.string("body_hash").nullable();
            table.text("favicon_path").nullable();
            table.string("favicon_type").nullable();
            table.timestamp("favicon_attempted_at").nullable();
            table.timestamp("last_fetched_at").nullable();
            table.text("last_error").nullable();
            table.timestamps();

            table.unique(["user_id", "url"]);
        })
        .await
}
