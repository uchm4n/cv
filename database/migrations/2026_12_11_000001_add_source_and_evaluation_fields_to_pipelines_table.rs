use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("pipelines", |table| {
            table
                .foreign_id("source_id")
                .nullable()
                .references("scan_sources")
                .cascade_on_delete();
            table.index(["source_id"]);
            table.timestamp("evaluated_at").nullable();
            table.timestamp("evaluation_started_at").nullable();
        })
        .await?;

    tx.query(
        "UPDATE pipelines SET evaluated_at = (SELECT evaluated_at FROM scans WHERE scans.pipeline_id = pipelines.id) \
         WHERE EXISTS (SELECT 1 FROM scans WHERE scans.pipeline_id = pipelines.id)",
    )
    .statement()
    .await?;

    Ok(())
}
