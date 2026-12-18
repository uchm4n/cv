use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("scan_sources", |table| {
            table.string("fetch_claim_token").nullable();
        })
        .await
}
