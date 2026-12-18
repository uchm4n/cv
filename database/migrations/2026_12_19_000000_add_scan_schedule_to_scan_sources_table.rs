use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("scan_sources", |table| {
            table.integer("scan_interval_seconds").default(300);
            table.timestamp("next_fetch_at").nullable();
            table.timestamp("fetching_since").nullable();
        })
        .await
}
