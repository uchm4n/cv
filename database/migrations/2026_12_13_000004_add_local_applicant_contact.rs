use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("local_workspaces", |table| {
            table.string("contact_name").nullable();
            table.string("contact_email").nullable();
            table.string("contact_phone").nullable();
        })
        .await
}
