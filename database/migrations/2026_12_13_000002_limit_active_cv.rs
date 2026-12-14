use laravel::db::{Driver, Transaction};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let active_ids = tx
        .query("SELECT id FROM cvs WHERE status = 1 ORDER BY id")
        .select_as::<u64>()
        .await?;
    if active_ids.len() > 1 {
        let ids = active_ids.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
        return Err(laravel::Error::new(
            500,
            std::io::Error::other(format!(
                "Multiple active CVs found (IDs: {ids}). Keep only one active, disable the others, then rerun migrations."
            )),
        ));
    }
    match tx.driver() {
        Driver::Postgres | Driver::Sqlite => {
            tx.query("CREATE UNIQUE INDEX cvs_one_active ON cvs(status) WHERE status = 1")
                .statement()
                .await?;
        }
        _ => {
            return Err(laravel::Error::new(
                500,
                std::io::Error::other("The one-active-CV index requires SQLite or PostgreSQL."),
            ));
        }
    }
    Ok(())
}
