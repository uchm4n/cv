use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("assistant_messages", |table| {
            table.id();
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.string("role");
            table.string("status").default("streaming").index();
            table.text("content").default("");
            table.text("reasoning").nullable();
            table.json("activities").default("[]");
            table.json("results").default("[]");
            table.string("model").nullable();
            table.text("error").nullable();
            table.timestamps();

            table.index(["user_id", "id"]);
        })
        .await
}
