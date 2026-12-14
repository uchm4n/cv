use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("scan_source_settings", |table| {
            table.timestamp("pinned_at").nullable();
        })
        .await
}
