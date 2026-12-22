use laravel::db::{Driver, Transaction};

/// Remember which still-recent scans contributed cleared suggestions, so an
/// early "Clear All" cannot be replayed by local indexing, reindexing or
/// rescoring before the scan's original 72-hour deadline. Empty on upgrade.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx.driver() != Driver::Sqlite {
        return Ok(());
    }
    tx.schema()
        .create("knowledge_cleared_scans", |table| {
            table
                .foreign_id("scan_id")
                .primary()
                .constrained()
                .cascade_on_delete();
        })
        .await
}
