use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("local_workspaces", |table| {
            table.id();
            table.foreign_id("user_id").unique().constrained().cascade_on_delete();
            table.boolean("password_enabled").default(false);
            table.integer("session_epoch").default(0);
            table.string("onboarding_step").default("welcome");
            table.timestamps();
        })
        .await
}
