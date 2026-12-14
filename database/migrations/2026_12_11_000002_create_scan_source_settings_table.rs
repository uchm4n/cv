use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("scan_source_settings", |table| {
            table.id();
            table.foreign_id("scan_source_id").constrained().cascade_on_delete();
            table.boolean("start_folded").default(false);
            table.timestamps();

            table.unique(["scan_source_id"]);
        })
        .await
}
