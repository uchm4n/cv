use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("pipelines", |table| {
            table.timestamp("applied_at").nullable();
        })
        .await
}
